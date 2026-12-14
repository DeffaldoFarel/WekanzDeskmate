//! UDP hole punching (`docs/protocol.md` §6, §7.2).
//!
//! Both peers send each other `PING` datagrams and answer with `PONG`. If either
//! side receives a valid punch datagram from the peer's address, the path works
//! and the NAT mappings on both sides are open for the session that follows.
//!
//! ```text
//! viewer ── PING(nonce_v) ──▶ host          viewer ◀── PING(nonce_h) ── host
//! viewer ◀── PONG(nonce_v) ── host          viewer ── PONG(nonce_h) ──▶ host
//! ```
//!
//! The exchange is **symmetric**: [`punch`] is the same function on both sides,
//! which is what makes it work when the two peers start at the same time (the
//! rendezvous server pokes both with `PEER_ADDR`).
//!
//! Punch datagrams are plain `PING`/`PONG` envelopes with `session_id = 0` and
//! `flags = 0`: there is no session yet, and a probe carries nothing secret
//! (a random nonce and a timestamp). Once the session starts, the same socket
//! carries Noise-encrypted `VIDEO_FRAME` datagrams.
//!
//! The clock is passed in (`Instant`) so the timeouts are testable without
//! waiting for real seconds.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::TransportError;
use crate::protocol::msg::{Message, Ping, Pong, msg_type};
use crate::protocol::{Envelope, decode_datagram, encode};

/// How many probes we send before giving up.
pub const PUNCH_ATTEMPTS: u32 = 3;
/// Time between probes.
pub const PUNCH_INTERVAL: Duration = Duration::from_secs(2);
/// Hard ceiling for the whole punch phase: `attempts × interval` = 6 s.
pub const PUNCH_TOTAL: Duration = Duration::from_secs(6);

/// Knobs for [`punch`]. Defaults are the numbers from the protocol doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PunchConfig {
    /// Probes to send.
    pub attempts: u32,
    /// Spacing between probes; also the total budget (`attempts × interval`).
    pub interval: Duration,
}

impl Default for PunchConfig {
    fn default() -> PunchConfig {
        PunchConfig {
            attempts: PUNCH_ATTEMPTS,
            interval: PUNCH_INTERVAL,
        }
    }
}

impl PunchConfig {
    /// Fast config for tests: 3 × 100 ms = 300 ms budget.
    pub fn fast() -> PunchConfig {
        PunchConfig {
            attempts: 3,
            interval: Duration::from_millis(100),
        }
    }

    /// Total time this config can spend.
    pub fn total(&self) -> Duration {
        self.interval * self.attempts
    }
}

/// A successful punch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PunchOutcome {
    /// The peer's address (as observed on the wire, not as dialled).
    pub peer: SocketAddr,
    /// Time from the first probe to the first answer.
    pub rtt: Duration,
    /// How many probes were sent.
    pub attempts_used: u32,
}

/// Why the punch failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PunchError {
    /// No valid punch datagram arrived within the budget.
    Timeout {
        /// Probes sent.
        attempts: u32,
    },
    /// The socket refused to send/receive.
    Io(String),
}

impl PunchError {
    /// Reason code for the log / fallback decision.
    pub fn code(&self) -> crate::ErrorCode {
        crate::ErrorCode::NatFailed
    }
}

impl std::fmt::Display for PunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PunchError::Timeout { attempts } => {
                write!(f, "no punch answer after {attempts} probes")
            }
            PunchError::Io(m) => write!(f, "punch socket error: {m}"),
        }
    }
}

impl std::error::Error for PunchError {}

fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}

fn random_nonce() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes)
    } else {
        // Fallback for the impossible case: still a distinct value per call.
        now_us() as u64
    }
}

/// Build a `PING` datagram for `nonce`.
pub fn ping_datagram(nonce: u64) -> Vec<u8> {
    let message = Message::Ping(Ping {
        nonce,
        ts_us: now_us(),
    });
    datagram_for(&message)
}

/// Build a `PONG` datagram answering `nonce`.
pub fn pong_datagram(nonce: u64, ts_us: i64) -> Vec<u8> {
    let message = Message::Pong(Pong { nonce, ts_us });
    datagram_for(&message)
}

fn datagram_for(message: &Message) -> Vec<u8> {
    let payload = message.encode_payload().unwrap_or_default();
    let envelope = Envelope::new(message.msg_type(), 0, 0, payload.len() as u32);
    encode(&envelope, &payload)
}

/// What an incoming datagram means during the punch phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// The peer is probing us: answer with a `PONG` echoing `nonce`.
    Ping {
        /// Nonce to echo.
        nonce: u64,
        /// Timestamp the peer put in the PING.
        ts_us: i64,
    },
    /// The peer answered one of our probes.
    Pong {
        /// Nonce we sent.
        nonce: u64,
    },
    /// Not a punch datagram (or malformed) — ignore it.
    NotOurs,
}

/// Classify a datagram received during the punch phase.
pub fn classify(datagram: &[u8]) -> Probe {
    let Ok((envelope, payload)) = decode_datagram(datagram) else {
        return Probe::NotOurs;
    };
    match envelope.msg_type {
        msg_type::PING => match Message::decode_payload(msg_type::PING, payload) {
            Ok(Message::Ping(ping)) => Probe::Ping {
                nonce: ping.nonce,
                ts_us: ping.ts_us,
            },
            _ => Probe::NotOurs,
        },
        msg_type::PONG => match Message::decode_payload(msg_type::PONG, payload) {
            Ok(Message::Pong(pong)) => Probe::Pong { nonce: pong.nonce },
            _ => Probe::NotOurs,
        },
        _ => Probe::NotOurs,
    }
}

/// Run the symmetric punch exchange on `socket` toward `peer`.
///
/// Sends up to `cfg.attempts` probes spaced `cfg.interval` apart, answering any
/// peer probe with a `PONG` as it arrives. Returns as soon as a valid punch
/// datagram arrives from `peer` (a `PONG` for one of our nonces, or the peer's
/// own `PING` — receiving it proves the path works).
///
/// The socket's read timeout is restored to its previous value before
/// returning, so the caller can keep using the socket for the session.
pub fn punch(
    socket: &UdpSocket,
    peer: SocketAddr,
    cfg: PunchConfig,
) -> Result<PunchOutcome, PunchError> {
    let previous_timeout = socket.read_timeout().ok().flatten();
    let started = Instant::now();
    let deadline = started + cfg.total();
    let our_nonce = random_nonce();

    let result = (|| -> Result<PunchOutcome, PunchError> {
        let mut buf = [0u8; 512];
        let mut attempts_used = 0u32;

        while attempts_used < cfg.attempts && Instant::now() < deadline {
            attempts_used += 1;
            let probe = ping_datagram(our_nonce);
            socket
                .send_to(&probe, peer)
                .map_err(|e| PunchError::Io(e.to_string()))?;

            // Wait until the next probe is due (or the budget ends), handling
            // whatever arrives in between.
            let round_end = (started + cfg.interval * attempts_used).min(deadline);
            loop {
                let now = Instant::now();
                if now >= round_end {
                    break;
                }
                let wait = (round_end - now).min(Duration::from_millis(50));
                socket
                    .set_read_timeout(Some(wait))
                    .map_err(|e| PunchError::Io(e.to_string()))?;

                match socket.recv_from(&mut buf) {
                    Ok((len, from)) => {
                        if from != peer {
                            continue;
                        }
                        match classify(&buf[..len]) {
                            Probe::Ping { nonce, ts_us } => {
                                // Answer so the peer's side succeeds too.
                                let pong = pong_datagram(nonce, ts_us);
                                let _ = socket.send_to(&pong, peer);
                            }
                            Probe::Pong { nonce } => {
                                if nonce == our_nonce {
                                    return Ok(PunchOutcome {
                                        peer: from,
                                        rtt: started.elapsed(),
                                        attempts_used,
                                    });
                                }
                            }
                            Probe::NotOurs => {}
                        }
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    // Windows reports ICMP port-unreachable as ECONNRESET on the
                    // next `recv` from a UDP socket. For UDP that only means "no
                    // answer yet" — keep probing instead of failing the punch.
                    Err(e)
                        if e.kind() == io::ErrorKind::ConnectionReset
                            || e.kind() == io::ErrorKind::ConnectionRefused =>
                    {
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(PunchError::Io(e.to_string())),
                }
            }
        }
        Err(PunchError::Timeout {
            attempts: attempts_used,
        })
    })();

    let _ = socket.set_read_timeout(previous_timeout);
    result
}

/// Answer probes on `socket` without sending our own — for a host that only
/// needs to reply (used when the host has no viewer address to dial).
///
/// Returns **as soon as the first probe is answered**, with the peer's address.
/// Staying in the loop would swallow the first session datagram that arrives
/// right after the punch (the viewer starts talking immediately), so the socket
/// is handed straight back to the caller.
///
/// Gives up after `timeout`, or when `stop` returns `true`.
pub fn answer_probes(
    socket: &UdpSocket,
    timeout: Duration,
    mut stop: impl FnMut() -> bool,
) -> Result<Option<PunchOutcome>, PunchError> {
    let started = Instant::now();
    let previous_timeout = socket.read_timeout().ok().flatten();
    let mut buf = [0u8; 512];

    while started.elapsed() < timeout && !stop() {
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .map_err(|e| PunchError::Io(e.to_string()))?;
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                if let Probe::Ping { nonce, ts_us } = classify(&buf[..len]) {
                    let pong = pong_datagram(nonce, ts_us);
                    let _ = socket.send_to(&pong, from);
                    let _ = socket.set_read_timeout(previous_timeout);
                    return Ok(Some(PunchOutcome {
                        peer: from,
                        rtt: started.elapsed(),
                        attempts_used: 1,
                    }));
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            // ICMP port-unreachable shows up as ECONNRESET on Windows; for UDP
            // that is just "nothing answered yet".
            Err(e)
                if e.kind() == io::ErrorKind::ConnectionReset
                    || e.kind() == io::ErrorKind::ConnectionRefused =>
            {
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = socket.set_read_timeout(previous_timeout);
                return Err(PunchError::Io(e.to_string()));
            }
        }
    }
    let _ = socket.set_read_timeout(previous_timeout);
    Ok(None)
}

/// Map a punch failure onto the transport error type so callers can treat it
/// like any other transport problem.
impl From<PunchError> for TransportError {
    fn from(e: PunchError) -> TransportError {
        TransportError::Io {
            kind: io::ErrorKind::TimedOut,
            detail: e.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::thread;

    fn loopback_socket() -> UdpSocket {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
    }

    fn addr_of(socket: &UdpSocket) -> SocketAddr {
        socket.local_addr().unwrap()
    }

    #[test]
    fn default_budget_is_six_seconds() {
        assert_eq!(PUNCH_ATTEMPTS, 3);
        assert_eq!(PUNCH_INTERVAL, Duration::from_secs(2));
        assert_eq!(PUNCH_TOTAL, Duration::from_secs(6));
        assert_eq!(PunchConfig::default().total(), PUNCH_TOTAL);
    }

    #[test]
    fn ping_and_pong_are_recognised() {
        let ping = ping_datagram(42);
        assert_eq!(
            classify(&ping),
            Probe::Ping {
                nonce: 42,
                ts_us: match classify(&ping) {
                    Probe::Ping { ts_us, .. } => ts_us,
                    _ => unreachable!(),
                }
            }
        );
        let pong = pong_datagram(42, 7);
        assert_eq!(classify(&pong), Probe::Pong { nonce: 42 });
    }

    #[test]
    fn other_datagrams_are_not_ours() {
        assert_eq!(classify(b"junk"), Probe::NotOurs);
        assert_eq!(classify(&[]), Probe::NotOurs);
        // A valid envelope with a different message type.
        let payload = Message::Lookup(crate::protocol::msg::Lookup { id: *b"123456789" })
            .encode_payload()
            .unwrap();
        let env = Envelope::new(msg_type::LOOKUP, 0, 1, payload.len() as u32);
        assert_eq!(classify(&encode(&env, &payload)), Probe::NotOurs);
    }

    #[test]
    fn punch_datagrams_are_small() {
        let ping = ping_datagram(0);
        assert!(ping.len() < 64, "punch probe is {} bytes", ping.len());
    }

    #[test]
    fn two_peers_punching_simultaneously_both_succeed() {
        let a = loopback_socket();
        let b = loopback_socket();
        let (addr_a, addr_b) = (addr_of(&a), addr_of(&b));

        let a_thread = thread::spawn(move || punch(&a, addr_b, PunchConfig::fast()));
        let b_thread = thread::spawn(move || punch(&b, addr_a, PunchConfig::fast()));

        let ra = a_thread.join().unwrap().expect("a should punch through");
        let rb = b_thread.join().unwrap().expect("b should punch through");
        assert_eq!(ra.peer, addr_b);
        assert_eq!(rb.peer, addr_a);
        assert!(ra.attempts_used <= PUNCH_ATTEMPTS);
        assert!(rb.attempts_used <= PUNCH_ATTEMPTS);
    }

    #[test]
    fn a_responder_answers_a_probe_without_probing_itself() {
        let viewer = loopback_socket();
        let host = loopback_socket();
        let host_addr = addr_of(&host);

        let host_thread = thread::spawn(move || {
            answer_probes(&host, Duration::from_millis(800), || false).unwrap()
        });
        // Give the responder a moment to start listening.
        thread::sleep(Duration::from_millis(50));

        let outcome = punch(&viewer, host_addr, PunchConfig::fast()).expect("viewer punches");
        assert_eq!(outcome.peer, host_addr);

        let answered = host_thread.join().unwrap();
        let answered = answered.expect("host should have heard a probe");
        assert_eq!(answered.peer, addr_of(&viewer));
    }

    #[test]
    fn punch_times_out_when_nobody_answers() {
        let a = loopback_socket();
        // A socket bound to a port nobody is listening on: point at a closed
        // loopback port by binding and dropping a socket.
        let dead = {
            let s = loopback_socket();
            let addr = addr_of(&s);
            drop(s);
            addr
        };

        let started = Instant::now();
        let err = punch(&a, dead, PunchConfig::fast()).unwrap_err();
        let elapsed = started.elapsed();

        assert!(
            matches!(err, PunchError::Timeout { attempts: 3 }),
            "expected Timeout after 3 probes, got {err:?}"
        );
        assert_eq!(err.code(), crate::ErrorCode::NatFailed);
        // Budget respected (3 × 100 ms, with a little scheduling slack).
        assert!(
            elapsed >= Duration::from_millis(280) && elapsed < Duration::from_millis(900),
            "punch took {elapsed:?}"
        );
    }

    #[test]
    fn punch_ignores_traffic_from_other_addresses() {
        let a = loopback_socket();
        let b = loopback_socket();
        let noise = loopback_socket();
        let (addr_a, addr_b, _noise_addr) = (addr_of(&a), addr_of(&b), addr_of(&noise));

        // `noise` keeps sending junk and even a forged PONG from the wrong addr.
        let noise_thread = thread::spawn(move || {
            for _ in 0..20 {
                let _ = noise.send_to(&pong_datagram(0, 0), addr_a);
                let _ = noise.send_to(b"junk", addr_a);
                thread::sleep(Duration::from_millis(10));
            }
        });
        // `b` never answers, so `a` must time out despite the noise.
        let err = punch(&a, addr_b, PunchConfig::fast()).unwrap_err();
        assert!(matches!(err, PunchError::Timeout { .. }), "{err:?}");
        noise_thread.join().unwrap();
    }

    #[test]
    fn punch_restores_the_socket_timeout() {
        let a = loopback_socket();
        a.set_read_timeout(Some(Duration::from_millis(123)))
            .unwrap();
        let dead = {
            let s = loopback_socket();
            let addr = addr_of(&s);
            drop(s);
            addr
        };
        let _ = punch(&a, dead, PunchConfig::fast());
        assert_eq!(a.read_timeout().unwrap(), Some(Duration::from_millis(123)));
    }

    #[test]
    fn punch_reports_attempts_used() {
        let a = loopback_socket();
        let b = loopback_socket();
        let addr_b = addr_of(&b);
        let b_thread = thread::spawn(move || {
            // Answer only the second probe: the first is dropped on purpose.
            let mut buf = [0u8; 512];
            b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            // first probe: swallow it
            let _ = b.recv_from(&mut buf);
            // second probe: answer
            if let Ok((len, from)) = b.recv_from(&mut buf)
                && let Probe::Ping { nonce, ts_us } = classify(&buf[..len])
            {
                let _ = b.send_to(&pong_datagram(nonce, ts_us), from);
            }
        });
        thread::sleep(Duration::from_millis(20));
        let outcome = punch(&a, addr_b, PunchConfig::fast()).unwrap();
        assert_eq!(outcome.attempts_used, 2);
        b_thread.join().unwrap();
    }
}
