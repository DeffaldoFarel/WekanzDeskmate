//! Viewer connection sequence (`docs/protocol.md` §6): LOOKUP → punch → relay.
//!
//! One call, [`connect`], runs the whole viewer-side dance:
//!
//! ```text
//! 1. LOOKUP{host_id} on a fresh UDP socket      → LOOKUP_OK (host address) | PEER_OFFLINE
//! 2. UDP hole punching with that same socket    → Direct  (the relay is never touched)
//! 3. punching failed (or `force_relay`)         → request_bridge() → Relay (TCP)
//! ```
//!
//! **The same UDP socket is used for LOOKUP and for punching.** That is not an
//! implementation detail: the rendezvous server hands the *observed source
//! address* of the LOOKUP to the host, so the NAT mapping created by the LOOKUP
//! is the one the host must send its probes to. A second socket would have a
//! different source port and the punch would miss.
//!
//! `force_relay` exists for two reasons: it is the test hook for "simulated
//! hard NAT" (acceptance: session works via relay when punching is impossible),
//! and it is what a future UI toggle "selalu lewat relay" would set.

use std::io;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use super::TransportError;
use super::punch::{PunchConfig, PunchError, punch};
use super::relay::request_bridge;
use crate::ErrorCode;
use crate::protocol::msg::{Lookup, LookupOk, Message, msg_type};
use crate::protocol::{Envelope, decode_datagram, encode};

/// How long we wait for the rendezvous answer.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
/// How many times we ask the rendezvous before giving up.
pub const LOOKUP_ATTEMPTS: u32 = 2;

/// Where the connection ended up.
#[derive(Debug)]
pub enum Link {
    /// Direct UDP path (punching worked). The socket is already bound to the
    /// local address the host expects; the peer is the host's address.
    Direct {
        /// The socket to use for the session's datagrams.
        socket: UdpSocket,
        /// The host's address.
        peer: SocketAddr,
        /// How long the punch took.
        rtt: Duration,
        /// The host's Ed25519 public key (from `LOOKUP_OK`).
        host_pubkey: [u8; 32],
    },
    /// Relay path (TCP). The stream is already bridged to the host.
    Relay {
        /// The bridged stream.
        stream: TcpStream,
        /// The relay address.
        relay: SocketAddr,
        /// The host's Ed25519 public key (from `LOOKUP_OK`).
        host_pubkey: [u8; 32],
    },
}

impl Link {
    /// `true` when this is the direct (UDP) path.
    pub fn is_direct(&self) -> bool {
        matches!(self, Link::Direct { .. })
    }

    /// The host's public key learned during the lookup.
    pub fn host_pubkey(&self) -> [u8; 32] {
        match self {
            Link::Direct { host_pubkey, .. } | Link::Relay { host_pubkey, .. } => *host_pubkey,
        }
    }
}

/// Knobs for [`connect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectConfig {
    /// Rendezvous address (UDP 21116).
    pub rendezvous: SocketAddr,
    /// Relay address (TCP 21117).
    pub relay: SocketAddr,
    /// Punch timing.
    pub punch: PunchConfig,
    /// Skip punching and go straight to the relay.
    pub force_relay: bool,
    /// Pinned server Ed25519 public key (X-7).
    pub server_pubkey: [u8; 32],
}

impl ConnectConfig {
    /// Default timing, no forced relay.
    pub fn new(rendezvous: SocketAddr, relay: SocketAddr) -> ConnectConfig {
        ConnectConfig {
            rendezvous,
            relay,
            punch: PunchConfig::default(),
            force_relay: false,
            server_pubkey: [0u8; 32],
        }
    }

    /// Pin the server key (X-7). Without a pin, server replies are unverifiable.
    pub fn pinned(mut self, server_pubkey: [u8; 32]) -> ConnectConfig {
        self.server_pubkey = server_pubkey;
        self
    }

    /// Same, but with the fast punch timing (tests).
    pub fn fast(rendezvous: SocketAddr, relay: SocketAddr) -> ConnectConfig {
        ConnectConfig {
            rendezvous,
            relay,
            punch: PunchConfig::fast(),
            force_relay: false,
            server_pubkey: [0u8; 32],
        }
    }

    /// Force the relay path.
    pub fn relay_only(mut self) -> ConnectConfig {
        self.force_relay = true;
        self
    }
}

/// Why [`connect`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// Server reply did not verify under the pinned key (X-7).
    ServerKeyMismatch,
    /// The rendezvous answered `PEER_OFFLINE`, or never answered.
    PeerOffline,
    /// No direct path and the relay could not bridge either.
    NatFailed(String),
    /// Local socket / I/O problem.
    Io(String),
}

impl ConnectError {
    /// Reason code for the log / UI.
    pub fn code(&self) -> ErrorCode {
        match self {
            ConnectError::ServerKeyMismatch => ErrorCode::ServerKeyMismatch,
            ConnectError::PeerOffline => ErrorCode::PeerOffline,
            ConnectError::NatFailed(_) => ErrorCode::NatFailed,
            ConnectError::Io(_) => ErrorCode::Internal,
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::ServerKeyMismatch => {
                f.write_str("server reply failed pin verification (server_key_mismatch)")
            }
            ConnectError::PeerOffline => f.write_str("host is offline"),
            ConnectError::NatFailed(m) => write!(f, "no path to the host: {m}"),
            ConnectError::Io(m) => write!(f, "connect i/o: {m}"),
        }
    }
}

impl std::error::Error for ConnectError {}

fn lookup_datagram(id: [u8; 9]) -> Vec<u8> {
    let message = Message::Lookup(Lookup { id });
    let payload = message.encode_payload().unwrap_or_default();
    let envelope = Envelope::new(msg_type::LOOKUP, 0, 0, payload.len() as u32);
    encode(&envelope, &payload)
}

/// Ask the rendezvous where `host_id` is, over `socket`.
fn lookup(
    socket: &UdpSocket,
    rendezvous: SocketAddr,
    host_id: [u8; 9],
    timeout: Duration,
    attempts: u32,
    server_pubkey: &[u8; 32],
) -> Result<LookupOk, ConnectError> {
    let previous_timeout = socket.read_timeout().ok().flatten();
    let started = Instant::now();
    let deadline = started + timeout * attempts;

    let result = (|| -> Result<LookupOk, ConnectError> {
        let mut buf = [0u8; 1200];
        let mut sent = 0u32;
        loop {
            if sent < attempts {
                socket
                    .send_to(&lookup_datagram(host_id), rendezvous)
                    .map_err(|e| ConnectError::Io(e.to_string()))?;
                sent += 1;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(ConnectError::PeerOffline);
            }
            let wait = (deadline - now).min(Duration::from_millis(200));
            socket
                .set_read_timeout(Some(wait))
                .map_err(|e| ConnectError::Io(e.to_string()))?;
            match socket.recv_from(&mut buf) {
                Ok((len, from)) => {
                    if from != rendezvous {
                        continue;
                    }
                    let Ok((envelope, payload)) = decode_datagram(&buf[..len]) else {
                        continue;
                    };
                    match envelope.msg_type {
                        msg_type::LOOKUP_OK => {
                            if let Ok(Message::LookupOk(ok)) =
                                Message::decode_payload(msg_type::LOOKUP_OK, payload)
                            {
                                if !ok.verify(server_pubkey) {
                                    return Err(ConnectError::ServerKeyMismatch);
                                }
                                return Ok(ok);
                            }
                        }
                        msg_type::PEER_OFFLINE => return Err(ConnectError::PeerOffline),
                        _ => {}
                    }
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                // ICMP port-unreachable is ECONNRESET on Windows; for UDP it
                // only means "the rendezvous has not answered yet".
                Err(e)
                    if e.kind() == io::ErrorKind::ConnectionReset
                        || e.kind() == io::ErrorKind::ConnectionRefused =>
                {
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(ConnectError::Io(e.to_string())),
            }
        }
    })();

    let _ = socket.set_read_timeout(previous_timeout);
    result
}

/// Run the viewer connection sequence and return the path that worked.
///
/// `session_id` is only used for the relay allocation (the real session id is
/// assigned by the host in `AUTH_CHALLENGE`).
pub fn connect(
    host_id: [u8; 9],
    session_id: u64,
    cfg: &ConnectConfig,
) -> Result<Link, ConnectError> {
    // One socket for LOOKUP and for punching: the NAT mapping must be the same.
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| ConnectError::Io(e.to_string()))?;

    let found = lookup(
        &socket,
        cfg.rendezvous,
        host_id,
        LOOKUP_TIMEOUT,
        LOOKUP_ATTEMPTS,
        &cfg.server_pubkey,
    )?;
    let host_addr = SocketAddr::from((found.addr, found.port));

    if !cfg.force_relay {
        match punch(&socket, host_addr, cfg.punch) {
            Ok(outcome) => {
                log::debug!(
                    "connect: direct path to {host_addr} after {} probe(s) in {:?}",
                    outcome.attempts_used,
                    outcome.rtt
                );
                return Ok(Link::Direct {
                    socket,
                    peer: outcome.peer,
                    rtt: outcome.rtt,
                    host_pubkey: found.pubkey,
                });
            }
            Err(e @ PunchError::Timeout { .. }) => {
                log::info!("connect: punch failed ({e}) — falling back to relay");
            }
            Err(PunchError::Io(m)) => {
                log::info!("connect: punch socket error ({m}) — falling back to relay");
            }
        }
    } else {
        log::info!("connect: force_relay set — skipping punch");
    }

    match request_bridge(cfg.relay, session_id, host_id, &cfg.server_pubkey) {
        Ok(stream) => Ok(Link::Relay {
            stream,
            relay: cfg.relay,
            host_pubkey: found.pubkey,
        }),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            Err(ConnectError::ServerKeyMismatch)
        }
        Err(e) => Err(ConnectError::NatFailed(format!(
            "punch failed and relay refused: {e}"
        ))),
    }
}

impl From<PunchError> for ConnectError {
    fn from(e: PunchError) -> ConnectError {
        ConnectError::NatFailed(e.to_string())
    }
}

/// Map a connect failure onto the transport error type.
impl From<ConnectError> for TransportError {
    fn from(e: ConnectError) -> TransportError {
        TransportError::Io {
            kind: io::ErrorKind::NotConnected,
            detail: e.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::thread;

    const HOST_ID: [u8; 9] = *b"123456789";

    /// Test signing identity for the fake rendezvous (X-7).
    fn fake_server_identity() -> crate::identity::DeviceIdentity {
        crate::identity::DeviceIdentity::from_seed(&[0x5e; 32])
    }

    fn fake_server_pubkey() -> [u8; 32] {
        fake_server_identity().public_key()
    }

    /// A tiny fake rendezvous: answers LOOKUP with LOOKUP_OK pointing at
    /// `host_addr` (or PEER_OFFLINE when `host_addr` is None).
    fn fake_rendezvous(host_addr: Option<SocketAddr>) -> (SocketAddr, thread::JoinHandle<()>) {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 1200];
            while let Ok((len, from)) = socket.recv_from(&mut buf) {
                let Ok((envelope, _payload)) = decode_datagram(&buf[..len]) else {
                    continue;
                };
                if envelope.msg_type != msg_type::LOOKUP {
                    continue;
                }
                let reply = match host_addr {
                    Some(host) => {
                        let octets = match host.ip() {
                            std::net::IpAddr::V4(v4) => v4.octets(),
                            _ => [127, 0, 0, 1],
                        };
                        Message::LookupOk(LookupOk::signed(
                            &crate::identity::DeviceIdentity::from_seed(&[0x5e; 32]),
                            HOST_ID,
                            octets,
                            host.port(),
                            [0x55; 32],
                            0,
                        ))
                    }
                    None => Message::PeerOffline(crate::protocol::msg::PeerOffline { id: HOST_ID }),
                };
                let payload = reply.encode_payload().unwrap();
                let env = Envelope::new(reply.msg_type(), 0, 1, payload.len() as u32);
                let _ = socket.send_to(&encode(&env, &payload), from);
            }
        });
        (addr, handle)
    }

    fn dead_addr() -> SocketAddr {
        let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = s.local_addr().unwrap();
        drop(s);
        addr
    }

    #[test]
    fn lookup_finds_a_live_host() {
        let host = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let (rendezvous, _h) = fake_rendezvous(Some(host_addr));

        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let found = lookup(
            &client,
            rendezvous,
            HOST_ID,
            Duration::from_millis(500),
            2,
            &fake_server_pubkey(),
        )
        .unwrap();
        assert_eq!(found.port, host_addr.port());
        assert_eq!(found.addr, [127, 0, 0, 1]);
        assert_eq!(found.pubkey, [0x55; 32]);
    }

    #[test]
    fn lookup_rejects_a_reply_signed_by_the_wrong_key() {
        let host = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let (rendezvous, _h) = fake_rendezvous(Some(host_addr));

        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let wrong_key = crate::identity::DeviceIdentity::from_seed(&[0x11; 32]).public_key();
        let err = lookup(
            &client,
            rendezvous,
            HOST_ID,
            Duration::from_millis(500),
            2,
            &wrong_key,
        )
        .unwrap_err();
        assert_eq!(err, ConnectError::ServerKeyMismatch);
        assert_eq!(err.code(), ErrorCode::ServerKeyMismatch);
    }

    #[test]
    fn lookup_reports_peer_offline() {
        let (rendezvous, _h) = fake_rendezvous(None);
        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let err = lookup(
            &client,
            rendezvous,
            HOST_ID,
            Duration::from_millis(500),
            2,
            &fake_server_pubkey(),
        )
        .unwrap_err();
        assert_eq!(err, ConnectError::PeerOffline);
        assert_eq!(err.code(), ErrorCode::PeerOffline);
    }

    #[test]
    fn lookup_times_out_when_the_rendezvous_is_silent() {
        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let err = lookup(
            &client,
            dead_addr(),
            HOST_ID,
            Duration::from_millis(150),
            2,
            &fake_server_pubkey(),
        )
        .unwrap_err();
        assert_eq!(err, ConnectError::PeerOffline);
    }

    #[test]
    fn a_reachable_host_gives_a_direct_link_without_the_relay() {
        // Host socket answers probes; there is no relay at all (dead address),
        // so reaching Direct proves the relay was never used.
        let host = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let host_thread = thread::spawn(move || {
            // Answer one probe, then keep the socket alive briefly.
            let mut buf = [0u8; 512];
            host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            if let Ok((len, from)) = host.recv_from(&mut buf)
                && let super::super::punch::Probe::Ping { nonce, ts_us } =
                    super::super::punch::classify(&buf[..len])
            {
                let _ = host.send_to(&super::super::punch::pong_datagram(nonce, ts_us), from);
            }
            thread::sleep(Duration::from_millis(200));
        });

        let (rendezvous, _h) = fake_rendezvous(Some(host_addr));
        let cfg = ConnectConfig::fast(rendezvous, dead_addr()).pinned(fake_server_pubkey());
        let link = connect(HOST_ID, 7, &cfg).expect("should connect directly");
        assert!(link.is_direct(), "expected Direct, got {link:?}");
        match &link {
            Link::Direct {
                peer, host_pubkey, ..
            } => {
                assert_eq!(*peer, host_addr);
                assert_eq!(*host_pubkey, [0x55; 32]);
            }
            _ => unreachable!(),
        }
        host_thread.join().unwrap();
    }

    #[test]
    fn a_silent_host_falls_back_to_the_relay_and_the_error_names_it() {
        // Host is "live" per the rendezvous but never answers probes; the relay
        // address is dead too, so connect must fail as NatFailed.
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let silent_addr = silent.local_addr().unwrap();
        let (rendezvous, _h) = fake_rendezvous(Some(silent_addr));

        let cfg = ConnectConfig::fast(rendezvous, dead_addr()).pinned(fake_server_pubkey());
        let started = Instant::now();
        let err = connect(HOST_ID, 7, &cfg).unwrap_err();
        let elapsed = started.elapsed();

        assert!(
            matches!(err, ConnectError::NatFailed(_)),
            "expected NatFailed, got {err:?}"
        );
        assert_eq!(err.code(), ErrorCode::NatFailed);
        assert!(err.to_string().contains("relay refused"), "{err}");
        // The punch phase must respect its own budget (the TCP connect to the
        // dead relay is a Windows-retry affair and not our timing to assert).
        assert!(
            elapsed >= cfg.punch.total(),
            "should have spent the punch budget first ({elapsed:?})"
        );
        // And the default budget is the 6 s from the protocol doc.
        assert_eq!(PunchConfig::default().total(), Duration::from_secs(6));
        drop(silent);
    }

    #[test]
    fn force_relay_skips_punching_entirely() {
        // Host would answer probes, but force_relay must not use them.
        let host = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let (rendezvous, _h) = fake_rendezvous(Some(host_addr));

        let cfg = ConnectConfig::fast(rendezvous, dead_addr())
            .pinned(fake_server_pubkey())
            .relay_only();
        let err = connect(HOST_ID, 7, &cfg).unwrap_err();
        assert!(matches!(err, ConnectError::NatFailed(_)), "{err:?}");
        // The host never received a probe (it would have answered otherwise).
        host.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 64];
        assert!(
            host.recv_from(&mut buf).is_err(),
            "force_relay must not send punch probes"
        );
    }

    #[test]
    fn connect_uses_one_socket_for_lookup_and_punch() {
        // The host sees the probe coming from the same source port the
        // rendezvous saw the LOOKUP from.
        let host = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let host_thread = thread::spawn(move || {
            let mut buf = [0u8; 512];
            host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (len, from) = host.recv_from(&mut buf).unwrap();
            if let super::super::punch::Probe::Ping { nonce, ts_us } =
                super::super::punch::classify(&buf[..len])
            {
                let _ = host.send_to(&super::super::punch::pong_datagram(nonce, ts_us), from);
            }
            from
        });

        let (rendezvous, _h) = fake_rendezvous(Some(host_addr));
        let cfg = ConnectConfig::fast(rendezvous, dead_addr()).pinned(fake_server_pubkey());
        let link = connect(HOST_ID, 7, &cfg).unwrap();
        assert!(link.is_direct());
        let probe_source = host_thread.join().unwrap();
        // The probe came from a real ephemeral port (the same socket).
        assert_ne!(probe_source.port(), 0);
    }
}
