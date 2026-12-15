//! Host side of the rendezvous protocol (F1-6/F1-12): `REGISTER` + heartbeat.
//!
//! The host keeps one UDP socket to the rendezvous server and re-registers every
//! `heartbeat_s`. The server learns the host's public address from the *source*
//! of the datagram (that is what `LOOKUP` hands to viewers), so the socket must
//! stay open and unchanged for the whole run.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use deskmate_core::identity::DeviceIdentity;
use deskmate_core::protocol::msg::{Message, Register, RegisterOk, msg_type};
use deskmate_core::protocol::{Envelope, decode_datagram, encode};

/// How long `register()` waits for `REGISTER_OK`.
pub const REGISTER_REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// How often we retry `REGISTER` inside one call.
pub const REGISTER_ATTEMPTS: u32 = 3;

/// Why registration failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RdvError {
    /// No `REGISTER_OK` came back (server unreachable, wrong key, dropped).
    Timeout,
    /// The server answered with `ERROR{code, detail}`.
    Rejected(String),
    /// Local socket problem.
    Io(String),
    /// REGISTER_OK failed pin verification (X-7).
    ServerKeyMismatch,
}

impl std::fmt::Display for RdvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RdvError::Timeout => f.write_str("rendezvous did not answer REGISTER"),
            RdvError::Rejected(m) => write!(f, "rendezvous rejected the registration: {m}"),
            RdvError::Io(m) => write!(f, "rendezvous i/o: {m}"),
            RdvError::ServerKeyMismatch => {
                f.write_str("rendezvous reply failed pin verification (server_key_mismatch)")
            }
        }
    }
}

impl std::error::Error for RdvError {}

/// A host's registration channel.
pub struct RendezvousClient {
    socket: UdpSocket,
    server: SocketAddr,
    id: [u8; 9],
    ttl_s: u16,
    seq: u32,
    /// Pinned server key (X-7); REGISTER_OK must verify under it.
    server_pubkey: [u8; 32],
}

impl RendezvousClient {
    /// Bind an ephemeral UDP socket that will talk to `server`.
    pub fn new(server: SocketAddr, id: [u8; 9], ttl_s: u16) -> io::Result<RendezvousClient> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        Ok(RendezvousClient {
            socket,
            server,
            id,
            ttl_s,
            seq: 0,
            server_pubkey: [0u8; 32],
        })
    }

    /// Pin the server key (X-7): REGISTER_OK replies are verified against it.
    pub fn pinned(mut self, server_pubkey: [u8; 32]) -> RendezvousClient {
        self.server_pubkey = server_pubkey;
        self
    }

    /// The local address (source of the REGISTER, i.e. what the server sees).
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// The server this client registers with.
    pub fn server(&self) -> SocketAddr {
        self.server
    }

    /// Send a signed `REGISTER` and wait for `REGISTER_OK`.
    ///
    /// `local_port` is the port the host listens on (advertised in `LOOKUP_OK`).
    pub fn register(
        &mut self,
        identity: &DeviceIdentity,
        local_port: u16,
    ) -> Result<RegisterOk, RdvError> {
        let message =
            Message::Register(Register::signed(identity, self.id, local_port, self.ttl_s));
        let payload = message
            .encode_payload()
            .map_err(|e| RdvError::Io(e.to_string()))?;

        let deadline = std::time::Instant::now() + REGISTER_REPLY_TIMEOUT * REGISTER_ATTEMPTS;
        let mut buf = [0u8; 1200];
        let mut sent = 0u32;

        while std::time::Instant::now() < deadline {
            if sent < REGISTER_ATTEMPTS {
                self.seq = self.seq.wrapping_add(1);
                let envelope = Envelope::new(msg_type::REGISTER, 0, self.seq, payload.len() as u32);
                let datagram = encode(&envelope, &payload);
                self.socket
                    .send_to(&datagram, self.server)
                    .map_err(|e| RdvError::Io(e.to_string()))?;
                sent += 1;
            }
            let wait = deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(Duration::from_millis(300));
            self.socket
                .set_read_timeout(Some(wait.max(Duration::from_millis(1))))
                .map_err(|e| RdvError::Io(e.to_string()))?;
            match self.socket.recv_from(&mut buf) {
                Ok((len, from)) => {
                    if from != self.server {
                        continue;
                    }
                    let Ok((envelope, payload)) = decode_datagram(&buf[..len]) else {
                        continue;
                    };
                    if envelope.msg_type == msg_type::REGISTER_OK
                        && let Ok(Message::RegisterOk(ok)) =
                            Message::decode_payload(msg_type::REGISTER_OK, payload)
                    {
                        if !ok.verify(&self.server_pubkey) {
                            return Err(RdvError::ServerKeyMismatch);
                        }
                        return Ok(ok);
                    }
                    if envelope.msg_type == msg_type::ERROR
                        && let Ok(Message::Error(err)) =
                            Message::decode_payload(msg_type::ERROR, payload)
                    {
                        return Err(RdvError::Rejected(format!("{} {}", err.code, err.detail)));
                    }
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                // Windows reports ICMP port-unreachable as ECONNRESET on UDP.
                Err(e)
                    if e.kind() == io::ErrorKind::ConnectionReset
                        || e.kind() == io::ErrorKind::ConnectionRefused =>
                {
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(RdvError::Io(e.to_string())),
            }
        }
        Err(RdvError::Timeout)
    }
}

/// A background heartbeat: re-registers every `interval` until `stop`.
pub struct Heartbeat {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    beats: Arc<std::sync::atomic::AtomicU64>,
}

impl Heartbeat {
    /// Spawn the heartbeat thread. `local_port` is re-sent on every beat.
    pub fn spawn(
        mut client: RendezvousClient,
        identity: Arc<DeviceIdentity>,
        local_port: u16,
        interval: Duration,
    ) -> Heartbeat {
        let stop = Arc::new(AtomicBool::new(false));
        let beats = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let stop_thread = Arc::clone(&stop);
        let beats_thread = Arc::clone(&beats);
        let join = thread::Builder::new()
            .name("deskmate-heartbeat".to_owned())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match client.register(&identity, local_port) {
                        Ok(ok) => {
                            beats_thread.fetch_add(1, Ordering::Relaxed);
                            log::debug!("heartbeat ok (server heartbeat_s={})", ok.heartbeat_s);
                        }
                        Err(e) => log::warn!("heartbeat failed: {e}"),
                    }
                    // Sleep in small slices so stop() is honoured quickly.
                    let mut slept = Duration::ZERO;
                    while slept < interval && !stop_thread.load(Ordering::Relaxed) {
                        let slice = Duration::from_millis(50).min(interval - slept);
                        thread::sleep(slice);
                        slept += slice;
                    }
                }
            })
            .expect("spawn heartbeat thread");
        Heartbeat {
            stop,
            join: Some(join),
            beats,
        }
    }

    /// How many successful registrations so far.
    pub fn beats(&self) -> u64 {
        self.beats.load(Ordering::Relaxed)
    }

    /// Ask the thread to stop and wait for it.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmate_core::device_id::device_id_from_pubkey;

    fn host_id(identity: &DeviceIdentity) -> [u8; 9] {
        let mut id = [0u8; 9];
        id.copy_from_slice(identity.device_id().as_bytes());
        id
    }

    /// A tiny fake rendezvous that answers `REGISTER` with `REGISTER_OK`.
    fn fake_server(answer: Option<&'static str>) -> (SocketAddr, Arc<AtomicBool>, JoinHandle<()>) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let join = thread::spawn(move || {
            let mut buf = [0u8; 1200];
            while !stop_thread.load(Ordering::Relaxed) {
                match socket.recv_from(&mut buf) {
                    Ok((len, from)) => {
                        let Ok((envelope, _payload)) = decode_datagram(&buf[..len]) else {
                            continue;
                        };
                        if envelope.msg_type != msg_type::REGISTER {
                            continue;
                        }
                        let reply = match answer {
                            None => Message::RegisterOk(RegisterOk::signed(
                                &DeviceIdentity::from_seed(&[0x5e; 32]),
                                *b"123456789",
                                30,
                            )),
                            Some(detail) => {
                                Message::Error(deskmate_core::protocol::msg::ErrorMsg {
                                    code: deskmate_core::ErrorCode::RateLimited.as_u8(),
                                    detail: detail.to_owned(),
                                })
                            }
                        };
                        let payload = reply.encode_payload().unwrap();
                        let env = Envelope::new(reply.msg_type(), 0, 1, payload.len() as u32);
                        let _ = socket.send_to(&encode(&env, &payload), from);
                    }
                    Err(_) => continue,
                }
            }
        });
        (addr, stop, join)
    }

    #[test]
    fn register_gets_the_server_heartbeat_interval() {
        let identity = DeviceIdentity::generate().unwrap();
        let id = host_id(&identity);
        let (server, stop, join) = fake_server(None);

        let mut client = RendezvousClient::new(server, id, 90)
            .unwrap()
            .pinned(DeviceIdentity::from_seed(&[0x5e; 32]).public_key());
        let ok = client.register(&identity, 21116).unwrap();
        assert_eq!(ok.heartbeat_s, 30);
        assert_eq!(ok.id, *b"123456789");
        // The ID the client computed matches the one in the identity.
        assert_eq!(
            device_id_from_pubkey(&identity.public_key()),
            identity.device_id()
        );
        stop.store(true, Ordering::Relaxed);
        join.join().unwrap();
    }

    #[test]
    fn a_rejection_is_surfaced_not_swallowed() {
        let identity = DeviceIdentity::generate().unwrap();
        let (server, stop, join) = fake_server(Some("slow down"));
        let mut client = RendezvousClient::new(server, host_id(&identity), 90).unwrap();
        let err = client.register(&identity, 21116).unwrap_err();
        assert!(
            matches!(err, RdvError::Rejected(ref m) if m.contains("slow down")),
            "{err:?}"
        );
        stop.store(true, Ordering::Relaxed);
        join.join().unwrap();
    }

    #[test]
    fn a_silent_server_times_out() {
        let identity = DeviceIdentity::generate().unwrap();
        let dead = {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = s.local_addr().unwrap();
            drop(s);
            addr
        };
        let mut client = RendezvousClient::new(dead, host_id(&identity), 90).unwrap();
        let started = std::time::Instant::now();
        let err = client.register(&identity, 21116).unwrap_err();
        assert_eq!(err, RdvError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn the_heartbeat_thread_registers_more_than_once_and_stops() {
        let identity = DeviceIdentity::generate().unwrap();
        let (server, stop, join) = fake_server(None);
        let client = RendezvousClient::new(server, host_id(&identity), 90)
            .unwrap()
            .pinned(DeviceIdentity::from_seed(&[0x5e; 32]).public_key());
        let hb = Heartbeat::spawn(
            client,
            Arc::new(identity),
            21116,
            Duration::from_millis(120),
        );
        // Wait for at least two beats.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while hb.beats() < 2 && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(hb.beats() >= 2, "beats = {}", hb.beats());
        let started = std::time::Instant::now();
        hb.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stop() should be quick, took {:?}",
            started.elapsed()
        );
        stop.store(true, Ordering::Relaxed);
        join.join().unwrap();
    }
}
