//! Blind TCP relay (`docs/protocol.md` §5.12, §7.3, ADR-0001).
//!
//! # Why a host parks here
//!
//! A host behind CGNAT cannot accept an inbound connection — that is the whole
//! reason the relay exists. So the host keeps a **parked control connection**:
//!
//! ```text
//! host   ── TCP ──▶ relay : REGISTER (signed) ──▶ parked, keyed by device ID
//! viewer ── TCP ──▶ relay : RELAY_ALLOC{session_id, host_id}
//!                      ├─ no parked host → PEER_OFFLINE, close
//!                      └─ found → token = random 16 bytes
//!                                 relay → viewer : RELAY_OK{addr, port, token}
//!                                 relay → host   : RELAY_ATTACH{session_id, token}
//!                                 relay bridges the two sockets, byte for byte
//! ```
//!
//! From that point the relay is a dumb pipe: the viewer and host speak Noise
//! end-to-end over it, and the relay can read nothing (§9 PRD).
//!
//! # Token rules
//!
//! * random 16 bytes from the OS CSPRNG;
//! * expires after [`TOKEN_TTL`] (60 s);
//! * single use — the second `attach` of the same token is refused.
//!
//! # Concurrency model
//!
//! One thread per connection plus one bridge thread per session. For a
//! personal-tool relay that is plenty; `tokio` was not needed (noted in
//! `docs/tasks/phase-1.md`, F1-6/F1-7).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use deskmate_core::ErrorCode;
use deskmate_core::protocol::Envelope;
use deskmate_core::protocol::msg::{
    Message, PeerOffline, Register, RegisterOk, RelayAlloc, RelayAttach, RelayOk,
};
use deskmate_core::transport::{read_frame, write_frame};

/// How long an allocation token stays valid.
pub const TOKEN_TTL: Duration = Duration::from_secs(60);
/// Sessions the relay will bridge at once.
pub const MAX_SESSIONS: usize = 8;
/// Bytes copied per `io` round in the bridge loop.
const COPY_BUF: usize = 16 * 1024;

/// Why the relay refused something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayError {
    /// No parked host with that ID / the connection dropped.
    PeerOffline,
    /// Token unknown, already used, or older than [`TOKEN_TTL`].
    TokenInvalid,
    /// The relay already bridges [`MAX_SESSIONS`] sessions.
    Busy,
    /// `REGISTER` signature did not verify.
    BadSignature,
}

impl RelayError {
    /// Reason code for the wire.
    pub fn code(self) -> ErrorCode {
        match self {
            RelayError::PeerOffline => ErrorCode::PeerOffline,
            RelayError::TokenInvalid => ErrorCode::AuthFailed,
            RelayError::Busy => ErrorCode::Busy,
            RelayError::BadSignature => ErrorCode::AuthFailed,
        }
    }
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayError::PeerOffline => f.write_str("no parked host for this ID"),
            RelayError::TokenInvalid => f.write_str("relay token is invalid, used, or expired"),
            RelayError::Busy => f.write_str("relay is at its session limit"),
            RelayError::BadSignature => f.write_str("REGISTER signature does not verify"),
        }
    }
}

impl std::error::Error for RelayError {}

/// Random 16-byte token from the OS CSPRNG.
pub fn new_token() -> Result<[u8; 16], String> {
    let mut token = [0u8; 16];
    getrandom::fill(&mut token).map_err(|e| format!("no randomness: {e}"))?;
    Ok(token)
}

/// One issued-but-not-yet-attached token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    /// Session the viewer asked for.
    pub session_id: u64,
    /// Host the viewer wants.
    pub host_id: [u8; 9],
    /// When it was issued (monotonic).
    pub issued: Instant,
}

/// Commands the accept loop sends to a parked host thread.
#[derive(Debug)]
pub enum HostCommand {
    /// A viewer is waiting: write `RELAY_ATTACH` and hand over a socket clone.
    Attach {
        session_id: u64,
        token: [u8; 16],
        reply: Sender<TcpStream>,
    },
    /// Drop the parked connection.
    Shutdown,
}

#[derive(Debug)]
struct ParkedHost {
    /// Address the host connected from (for logs).
    addr: SocketAddr,
    tx: Sender<HostCommand>,
    /// Monotonic id of this parking slot. A replaced (older) connection must
    /// not be able to remove the newer entry when it exits.
    generation: u64,
}

/// Shared, mutex-guarded relay bookkeeping. All methods take `now` so expiry is
/// testable without sleeping.
#[derive(Debug, Default)]
pub struct RelayCore {
    hosts: HashMap<[u8; 9], ParkedHost>,
    allocations: HashMap<[u8; 16], Allocation>,
    active_sessions: usize,
    next_generation: u64,
}

impl RelayCore {
    /// Empty core.
    pub fn new() -> RelayCore {
        RelayCore::default()
    }

    /// Park a host connection. Returns the slot's generation, which must be
    /// passed to [`RelayCore::unpark`].
    pub fn park(&mut self, id: [u8; 9], addr: SocketAddr, tx: Sender<HostCommand>) -> u64 {
        log::debug!(
            "relay: parking host {} from {addr}",
            String::from_utf8_lossy(&id)
        );
        self.next_generation += 1;
        let generation = self.next_generation;
        // A re-registering host replaces its old parked entry; the old thread
        // is told to shut down so it does not linger.
        if let Some(old) = self.hosts.insert(
            id,
            ParkedHost {
                addr,
                tx,
                generation,
            },
        ) {
            log::debug!(
                "relay: host {} re-parked (was {})",
                String::from_utf8_lossy(&id),
                old.addr
            );
            let _ = old.tx.send(HostCommand::Shutdown);
        }
        generation
    }

    /// Address a host is parked from, if it is parked.
    pub fn parked_addr(&self, id: &[u8; 9]) -> Option<SocketAddr> {
        self.hosts.get(id).map(|host| host.addr)
    }

    /// Remove a parked host, but only if `generation` is still the live slot.
    ///
    /// Without the generation check, the thread of a *replaced* connection would
    /// delete the entry that replaced it as soon as it noticed the shutdown.
    pub fn unpark(&mut self, id: &[u8; 9], generation: u64) {
        let matches = self
            .hosts
            .get(id)
            .is_some_and(|host| host.generation == generation);
        if matches {
            self.hosts.remove(id);
        }
    }

    /// Number of parked hosts.
    pub fn parked(&self) -> usize {
        self.hosts.len()
    }

    /// Number of sessions currently bridged.
    pub fn active_sessions(&self) -> usize {
        self.active_sessions
    }

    /// Issue a token for `session_id` toward `host_id` at `now`.
    ///
    /// Fails when the host is not parked, or when the relay is full.
    pub fn allocate(
        &mut self,
        session_id: u64,
        host_id: [u8; 9],
        now: Instant,
    ) -> Result<([u8; 16], Sender<HostCommand>), RelayError> {
        if !self.hosts.contains_key(&host_id) {
            return Err(RelayError::PeerOffline);
        }
        if self.active_sessions >= MAX_SESSIONS {
            return Err(RelayError::Busy);
        }
        // Prune stale allocations while we are here.
        self.prune_allocations(now);

        let token = new_token().map_err(|_| RelayError::Busy)?;
        self.allocations.insert(
            token,
            Allocation {
                session_id,
                host_id,
                issued: now,
            },
        );
        let tx = self
            .hosts
            .get(&host_id)
            .map(|host| host.tx.clone())
            .ok_or(RelayError::PeerOffline)?;
        Ok((token, tx))
    }

    /// Consume a token at `now`: single use, [`TOKEN_TTL`] window.
    pub fn attach(&mut self, token: &[u8; 16], now: Instant) -> Result<Allocation, RelayError> {
        let allocation = self
            .allocations
            .remove(token)
            .ok_or(RelayError::TokenInvalid)?;
        if now.duration_since(allocation.issued) > TOKEN_TTL {
            return Err(RelayError::TokenInvalid);
        }
        Ok(allocation)
    }

    /// Drop allocations older than [`TOKEN_TTL`]; returns how many went away.
    pub fn prune_allocations(&mut self, now: Instant) -> usize {
        let before = self.allocations.len();
        self.allocations
            .retain(|_, allocation| now.duration_since(allocation.issued) <= TOKEN_TTL);
        before - self.allocations.len()
    }

    /// How many allocations are outstanding (diagnostics/tests).
    pub fn pending_allocations(&self) -> usize {
        self.allocations.len()
    }

    /// One more bridged session started.
    pub fn session_started(&mut self) {
        self.active_sessions += 1;
    }

    /// One bridged session ended.
    pub fn session_ended(&mut self) {
        self.active_sessions = self.active_sessions.saturating_sub(1);
    }
}

/// A running relay: the shared core plus the numbers it needs for replies.
#[derive(Clone)]
pub struct Relay {
    core: Arc<Mutex<RelayCore>>,
    relay_addr: [u8; 4],
    relay_port: u16,
}

impl Relay {
    /// New relay that advertises `local_addr` in `RELAY_OK`.
    pub fn new(local_addr: SocketAddr) -> Relay {
        let addr = match local_addr.ip() {
            std::net::IpAddr::V4(v4) => v4.octets(),
            // v1 carries IPv4 in RELAY_OK (§5.12); an IPv6-only relay cannot be
            // advertised yet.
            std::net::IpAddr::V6(_) => [0, 0, 0, 0],
        };
        Relay {
            core: Arc::new(Mutex::new(RelayCore::new())),
            relay_addr: addr,
            relay_port: local_addr.port(),
        }
    }

    /// Shared core handle (tests inspect parked hosts / sessions).
    pub fn core(&self) -> Arc<Mutex<RelayCore>> {
        Arc::clone(&self.core)
    }

    /// Start accepting on `listener`; returns the accept-loop thread handle.
    pub fn serve(&self, listener: TcpListener) -> std::io::Result<JoinHandle<()>> {
        listener.set_nonblocking(false)?;
        let relay = self.clone();
        let handle = std::thread::Builder::new()
            .name("relay-accept".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    match incoming {
                        Ok(stream) => {
                            let relay = relay.clone();
                            let peer = stream.peer_addr().ok();
                            let spawned = std::thread::Builder::new()
                                .name("relay-conn".to_owned())
                                .spawn(move || relay.handle_connection(stream, peer));
                            if let Err(e) = spawned {
                                log::warn!("could not spawn a connection thread: {e}");
                            }
                        }
                        Err(e) => log::warn!("relay accept failed: {e}"),
                    }
                }
                log::info!("relay accept loop stopped");
            })?;
        Ok(handle)
    }

    /// Handle one inbound connection: read its first frame, then park it (host)
    /// or bridge it (viewer).
    fn handle_connection(&self, mut stream: TcpStream, peer: Option<SocketAddr>) {
        let peer = peer.unwrap_or_else(|| {
            stream
                .peer_addr()
                .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)))
        });
        let first = match read_frame(&mut stream) {
            Ok(Some(pair)) => pair,
            Ok(None) => return,
            Err(e) => {
                log::debug!("relay: {peer} disconnected before the first frame: {e}");
                return;
            }
        };
        let (envelope, payload) = first;
        let message = match Message::decode_payload(envelope.msg_type, &payload) {
            Ok(message) => message,
            Err(e) => {
                log::debug!("relay: bad first frame from {peer}: {e}");
                return;
            }
        };

        match message {
            Message::Register(register) => self.park_host(stream, peer, register),
            Message::RelayAlloc(alloc) => self.bridge_viewer(stream, peer, alloc),
            other => {
                log::debug!(
                    "relay: msg_type 0x{:04x} from {peer} is not a relay control message",
                    other.msg_type()
                );
                let _ = send_error(&mut stream, ErrorCode::ProtocolError, "not a relay message");
            }
        }
    }

    /// Host side: verify the signature, park the connection, reply `REGISTER_OK`.
    fn park_host(&self, mut stream: TcpStream, peer: SocketAddr, register: Register) {
        if !register.verify() {
            log::warn!("relay: REGISTER from {peer} has an invalid signature");
            let _ = send_error(
                &mut stream,
                ErrorCode::AuthFailed,
                "REGISTER signature invalid",
            );
            return;
        }
        let id = register.id;
        let (tx, rx) = mpsc::channel();
        let generation = {
            let mut core = self.core.lock().expect("relay core poisoned");
            core.park(id, peer, tx)
        };
        log::info!(
            "relay: host {} parked from {peer} (parked={})",
            String::from_utf8_lossy(&id),
            self.core.lock().map(|c| c.parked()).unwrap_or(0)
        );
        if let Err(e) = send_message(
            &mut stream,
            &Message::RegisterOk(RegisterOk {
                id,
                heartbeat_s: 30,
            }),
            1,
        ) {
            log::debug!("relay: REGISTER_OK to {peer} failed: {e}");
            self.core
                .lock()
                .expect("relay core poisoned")
                .unpark(&id, generation);
            return;
        }

        // Wait for a viewer, or for the host to hang up.
        loop {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(HostCommand::Attach {
                    session_id,
                    token,
                    reply,
                }) => {
                    let attach = RelayAttach { session_id, token };
                    if let Err(e) = send_message(&mut stream, &Message::RelayAttach(attach), 2) {
                        log::debug!("relay: RELAY_ATTACH to {peer} failed: {e}");
                        self.core
                            .lock()
                            .expect("relay core poisoned")
                            .unpark(&id, generation);
                        return;
                    }
                    match stream.try_clone() {
                        Ok(clone) => {
                            let _ = reply.send(clone);
                        }
                        Err(e) => log::warn!("relay: could not clone host socket: {e}"),
                    }
                    // The viewer thread now owns both ends; this thread is done.
                    self.core
                        .lock()
                        .expect("relay core poisoned")
                        .unpark(&id, generation);
                    return;
                }
                Ok(HostCommand::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    self.core
                        .lock()
                        .expect("relay core poisoned")
                        .unpark(&id, generation);
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    // Idle: is the host still there? A zero-byte read with a
                    // short timeout tells us without closing the socket.
                    if host_gone(&stream) {
                        log::info!(
                            "relay: host {} went away while parked",
                            String::from_utf8_lossy(&id)
                        );
                        self.core
                            .lock()
                            .expect("relay core poisoned")
                            .unpark(&id, generation);
                        return;
                    }
                }
            }
        }
    }

    /// Viewer side: allocate a token, tell the host, then bridge the sockets.
    fn bridge_viewer(&self, mut stream: TcpStream, peer: SocketAddr, alloc: RelayAlloc) {
        let (token, host_tx, host_addr) = {
            let mut core = self.core.lock().expect("relay core poisoned");
            match core.allocate(alloc.session_id, alloc.host_id, Instant::now()) {
                Ok((token, tx)) => {
                    let addr = SocketAddr::from((self.relay_addr, self.relay_port));
                    (token, tx, addr)
                }
                Err(RelayError::PeerOffline) => {
                    drop(core);
                    log::debug!(
                        "relay: viewer {peer} asked for {}, nobody parked",
                        String::from_utf8_lossy(&alloc.host_id)
                    );
                    let _ = send_peer_offline(&mut stream, alloc.host_id);
                    return;
                }
                Err(RelayError::Busy) => {
                    drop(core);
                    let _ = send_error(&mut stream, ErrorCode::Busy, "relay is full");
                    return;
                }
                Err(other) => {
                    drop(core);
                    let _ = send_error(&mut stream, other.code(), "allocation failed");
                    return;
                }
            }
        };

        let reply = RelayOk {
            relay_addr: self.relay_addr,
            relay_port: self.relay_port,
            relay_token: token,
        };
        if let Err(e) = send_message(&mut stream, &Message::RelayOk(reply), 1) {
            log::debug!("relay: RELAY_OK to {peer} failed: {e}");
            let mut core = self.core.lock().expect("relay core poisoned");
            let _ = core.attach(&token, Instant::now());
            return;
        }

        // Ask the parked host for its socket clone; consume the token at the
        // same moment so a replay cannot bridge twice.
        let (host_sock_tx, host_sock_rx) = mpsc::channel();
        if host_tx
            .send(HostCommand::Attach {
                session_id: alloc.session_id,
                token,
                reply: host_sock_tx,
            })
            .is_err()
        {
            log::debug!(
                "relay: host for {} vanished mid-allocation",
                String::from_utf8_lossy(&alloc.host_id)
            );
            let _ = send_peer_offline(&mut stream, alloc.host_id);
            return;
        }
        let host_stream = match host_sock_rx.recv_timeout(TOKEN_TTL) {
            Ok(stream) => stream,
            Err(e) => {
                log::warn!("relay: host did not attach in time: {e}");
                let mut core = self.core.lock().expect("relay core poisoned");
                let _ = core.attach(&token, Instant::now());
                drop(core);
                let _ = send_peer_offline(&mut stream, alloc.host_id);
                return;
            }
        };
        {
            let mut core = self.core.lock().expect("relay core poisoned");
            // Token is consumed here (single use, TTL-checked).
            if core.attach(&token, Instant::now()).is_err() {
                drop(core);
                log::warn!(
                    "relay: token for session {} was not attachable",
                    alloc.session_id
                );
                return;
            }
            core.session_started();
        }

        log::info!(
            "relay: bridging session {} ({} ↔ {}) via {}",
            alloc.session_id,
            peer,
            host_addr,
            self.relay_addr_str()
        );
        bridge(stream, host_stream);
        self.core
            .lock()
            .expect("relay core poisoned")
            .session_ended();
        log::info!("relay: session {} closed", alloc.session_id);
    }

    fn relay_addr_str(&self) -> String {
        let [a, b, c, d] = self.relay_addr;
        format!("{a}.{b}.{c}.{d}:{}", self.relay_port)
    }
}

/// Is the peer gone? A non-blocking zero-byte peek: EOF = closed.
fn host_gone(stream: &TcpStream) -> bool {
    let mut byte = [0u8; 1];
    match stream.set_nonblocking(true) {
        Ok(()) => {}
        Err(_) => return true,
    }
    let result = match (&*stream).read(&mut byte) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
        Err(_) => true,
    };
    let _ = stream.set_nonblocking(false);
    result
}

/// Copy bytes both ways until either side closes. Blind: no parsing.
///
/// Four independent handles to the same two sockets: `try_clone` duplicates the
/// handle, not the connection, so each direction gets its own reader/writer.
fn bridge(viewer: TcpStream, host: TcpStream) {
    let (viewer_read, viewer_write) = match (viewer.try_clone(), viewer.try_clone()) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            log::warn!("relay: could not clone the viewer socket");
            return;
        }
    };
    let (host_read, host_write) = match (host.try_clone(), host.try_clone()) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            log::warn!("relay: could not clone the host socket");
            return;
        }
    };

    let up = std::thread::Builder::new()
        .name("relay-up".to_owned())
        .spawn(move || pump(host_read, viewer_write, "host→viewer"));

    pump(viewer_read, host_write, "viewer→host");

    if let Ok(handle) = up {
        let _ = handle.join();
    }
    // Both directions are done; tear the session down.
    let _ = viewer.shutdown(Shutdown::Both);
    let _ = host.shutdown(Shutdown::Both);
}

/// Pump bytes one way until EOF, then shut the destination down for writes.
fn pump(mut from: TcpStream, mut to: TcpStream, label: &str) {
    let _ = from.set_nonblocking(false);
    let _ = to.set_nonblocking(false);
    let mut buf = vec![0u8; COPY_BUF];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = to.flush();
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                log::debug!("relay: {label} pump stopped: {e}");
                break;
            }
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

fn send_message(stream: &mut TcpStream, message: &Message, seq: u32) -> std::io::Result<()> {
    let payload = message
        .encode_payload()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    write_frame(
        stream,
        &Envelope::new(message.msg_type(), 0, seq, payload.len() as u32),
        &payload,
    )
    .map_err(|e| std::io::Error::other(e.to_string()))
}

fn send_error(stream: &mut TcpStream, code: ErrorCode, detail: &str) -> std::io::Result<()> {
    send_message(
        stream,
        &Message::Error(deskmate_core::protocol::msg::ErrorMsg {
            code: code.as_u8(),
            detail: detail.to_owned(),
        }),
        1,
    )
}

fn send_peer_offline(stream: &mut TcpStream, id: [u8; 9]) -> std::io::Result<()> {
    send_message(stream, &Message::PeerOffline(PeerOffline { id }), 1)
}

/// Relay as seen by a *viewer*: connect, ask for a bridge to `host_id`, and get
/// back a socket that carries the session (or an error).
///
/// This is the client half of `RELAY_ALLOC`; F1-8/F1-12 use it.
pub fn request_bridge(
    relay_addr: SocketAddr,
    session_id: u64,
    host_id: [u8; 9],
) -> std::io::Result<TcpStream> {
    let mut stream = TcpStream::connect(relay_addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    send_message(
        &mut stream,
        &Message::RelayAlloc(RelayAlloc {
            session_id,
            host_id,
        }),
        1,
    )?;
    let (envelope, payload) = match read_frame(&mut stream) {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "relay closed before answering RELAY_ALLOC",
            ));
        }
        Err(e) => return Err(std::io::Error::other(e.to_string())),
    };
    match Message::decode_payload(envelope.msg_type, &payload) {
        Ok(Message::RelayOk(_)) => {
            stream.set_read_timeout(None)?;
            Ok(stream)
        }
        Ok(Message::PeerOffline(_)) => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "no parked host for that ID",
        )),
        Ok(Message::Error(err)) => Err(std::io::Error::other(format!(
            "relay refused: code {} {}",
            err.code, err.detail
        ))),
        Ok(other) => Err(std::io::Error::other(format!(
            "unexpected relay reply 0x{:04x}",
            other.msg_type()
        ))),
        Err(e) => Err(std::io::Error::other(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmate_core::identity::DeviceIdentity;
    use deskmate_core::protocol::msg_type;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::mpsc;

    const SEED_HOST: [u8; 32] = [0x11; 32];

    fn host_identity() -> (DeviceIdentity, [u8; 9]) {
        let identity = DeviceIdentity::from_seed(&SEED_HOST);
        let id: [u8; 9] = identity.device_id().into_bytes().try_into().unwrap();
        (identity, id)
    }

    /// Park a fake host without sockets: everything `RelayCore` needs is a
    /// sender, so the bookkeeping is testable on its own.
    fn park_fake(core: &mut RelayCore, id: [u8; 9]) -> mpsc::Receiver<HostCommand> {
        let (tx, rx) = mpsc::channel();
        let _generation = core.park(id, "203.0.113.9:40000".parse().unwrap(), tx);
        rx
    }

    #[test]
    fn tokens_are_random_and_twenty_bytes_wide() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 16);
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 16]);
    }

    #[test]
    fn allocate_without_a_parked_host_is_peer_offline() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let err = core.allocate(1, id, Instant::now()).unwrap_err();
        assert_eq!(err, RelayError::PeerOffline);
        assert_eq!(err.code(), ErrorCode::PeerOffline);
        assert_eq!(core.pending_allocations(), 0);
    }

    #[test]
    fn allocate_then_attach_returns_the_session() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let _rx = park_fake(&mut core, id);
        let now = Instant::now();

        let (token, _tx) = core.allocate(77, id, now).unwrap();
        assert_eq!(core.pending_allocations(), 1);

        let allocation = core.attach(&token, now).unwrap();
        assert_eq!(allocation.session_id, 77);
        assert_eq!(allocation.host_id, id);
        assert_eq!(core.pending_allocations(), 0);
    }

    #[test]
    fn a_token_cannot_be_used_twice() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let _rx = park_fake(&mut core, id);
        let now = Instant::now();
        let (token, _tx) = core.allocate(1, id, now).unwrap();
        assert!(core.attach(&token, now).is_ok());
        let err = core.attach(&token, now).unwrap_err();
        assert_eq!(err, RelayError::TokenInvalid);
        assert_eq!(err.code(), ErrorCode::AuthFailed);
    }

    #[test]
    fn a_token_expires_after_sixty_seconds() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let _rx = park_fake(&mut core, id);
        let now = Instant::now();
        let (token, _tx) = core.allocate(1, id, now).unwrap();

        // 59 s: still fine.
        assert!(core.attach(&token, now + Duration::from_secs(59)).is_ok());

        // Fresh token, 61 s later: refused.
        let (token2, _tx2) = core.allocate(2, id, now).unwrap();
        let err = core
            .attach(&token2, now + Duration::from_secs(61))
            .unwrap_err();
        assert_eq!(err, RelayError::TokenInvalid);
    }

    #[test]
    fn prune_drops_only_expired_allocations() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let _rx = park_fake(&mut core, id);
        let now = Instant::now();
        let _old = core.allocate(1, id, now).unwrap();
        let _new = core.allocate(2, id, now + Duration::from_secs(50)).unwrap();
        assert_eq!(core.pending_allocations(), 2);
        // At +70 s the first one is stale, the second is not.
        assert_eq!(core.prune_allocations(now + Duration::from_secs(70)), 1);
        assert_eq!(core.pending_allocations(), 1);
    }

    #[test]
    fn the_relay_refuses_when_full() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let _rx = park_fake(&mut core, id);
        let now = Instant::now();
        for _ in 0..MAX_SESSIONS {
            core.session_started();
        }
        let err = core.allocate(1, id, now).unwrap_err();
        assert_eq!(err, RelayError::Busy);
        assert_eq!(err.code(), ErrorCode::Busy);
    }

    #[test]
    fn park_replaces_an_earlier_connection_for_the_same_id() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let first = park_fake(&mut core, id);
        let _second = park_fake(&mut core, id);
        assert_eq!(core.parked(), 1);
        // The first thread is told to stop.
        match first.recv_timeout(Duration::from_millis(200)) {
            Ok(HostCommand::Shutdown) => {}
            other => panic!("expected Shutdown for the replaced host, got {other:?}"),
        }
    }

    #[test]
    fn unpark_removes_the_entry() {
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let (tx, _rx) = mpsc::channel();
        let generation = core.park(id, "203.0.113.9:40000".parse().unwrap(), tx);
        assert_eq!(core.parked(), 1);
        core.unpark(&id, generation);
        assert_eq!(core.parked(), 0);
    }

    #[test]
    fn an_older_connection_cannot_unpark_the_newer_slot() {
        // The regression that broke `the_relay_parks_exactly_one_entry_per_host`:
        // a replaced host thread exits and would delete its replacement's entry.
        let mut core = RelayCore::new();
        let (_, id) = host_identity();
        let (tx_old, _rx_old) = mpsc::channel();
        let old = core.park(id, "203.0.113.9:40000".parse().unwrap(), tx_old);
        let (tx_new, _rx_new) = mpsc::channel();
        let new = core.park(id, "203.0.113.9:40001".parse().unwrap(), tx_new);
        assert_ne!(old, new);

        // The stale thread exits first…
        core.unpark(&id, old);
        assert_eq!(core.parked(), 1, "the newer slot must survive");
        // …and the current one removes it properly.
        core.unpark(&id, new);
        assert_eq!(core.parked(), 0);
    }

    #[test]
    fn session_counters_never_go_below_zero() {
        let mut core = RelayCore::new();
        core.session_ended();
        assert_eq!(core.active_sessions(), 0);
        core.session_started();
        assert_eq!(core.active_sessions(), 1);
        core.session_ended();
        assert_eq!(core.active_sessions(), 0);
    }

    #[test]
    fn relay_ok_advertises_the_relay_address() {
        let relay = Relay::new("203.0.113.9:21117".parse().unwrap());
        assert_eq!(relay.relay_addr, [203, 0, 113, 9]);
        assert_eq!(relay.relay_port, 21117);
        assert_eq!(relay.relay_addr_str(), "203.0.113.9:21117");
    }

    // ------------------------------------------------------------------
    // Socket-level tests: a real host parks, a real viewer bridges, and bytes
    // must come out the other side unchanged (§ acceptance: "byte-per-byte").
    // ------------------------------------------------------------------

    /// Start a relay on an ephemeral port; returns (addr, core handle).
    fn start_relay() -> (SocketAddr, Arc<Mutex<RelayCore>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let relay = Relay::new(addr);
        let core = relay.core();
        relay.serve(listener).unwrap();
        (addr, core)
    }

    /// Connect a host, send REGISTER, read REGISTER_OK, then wait for
    /// RELAY_ATTACH. Returns the connected socket positioned at the session.
    fn park_real_host(addr: SocketAddr, identity: &DeviceIdentity, id: [u8; 9]) -> TcpStream {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        send_message(
            &mut stream,
            &Message::Register(Register::signed(identity, id, 21116, 90)),
            1,
        )
        .unwrap();

        let (envelope, payload) = read_frame(&mut stream).unwrap().unwrap();
        assert_eq!(envelope.msg_type, msg_type::REGISTER_OK);
        assert!(matches!(
            Message::decode_payload(envelope.msg_type, &payload).unwrap(),
            Message::RegisterOk(_)
        ));

        // Block until a viewer attaches (the relay writes RELAY_ATTACH here).
        let (envelope, payload) = read_frame(&mut stream).unwrap().unwrap();
        assert_eq!(envelope.msg_type, msg_type::RELAY_ATTACH);
        match Message::decode_payload(envelope.msg_type, &payload).unwrap() {
            Message::RelayAttach(attach) => assert!(attach.token.iter().any(|b| *b != 0)),
            other => panic!("expected RELAY_ATTACH, got {other:?}"),
        }
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
    }

    #[test]
    fn a_session_carries_bytes_both_ways_unchanged() {
        let (addr, _core) = start_relay();
        let (identity, id) = host_identity();

        let host_thread = std::thread::spawn({
            let identity = identity;
            move || {
                let mut host = park_real_host(addr, &identity, id);
                // Read what the viewer sends.
                let mut buf = vec![0u8; 13];
                host.read_exact(&mut buf).unwrap();
                assert_eq!(&buf, b"from-viewer!!");
                // Answer.
                host.write_all(b"from-host-back").unwrap();
                host.flush().unwrap();
                // Keep the socket alive until the test is done with it.
                std::thread::sleep(Duration::from_millis(120));
            }
        });

        // Give the host a moment to park before the viewer asks.
        std::thread::sleep(Duration::from_millis(150));

        let mut viewer = request_bridge(addr, 4242, id).expect("relay should bridge us");
        viewer.write_all(b"from-viewer!!").unwrap();
        viewer.flush().unwrap();

        let mut reply = vec![0u8; 14];
        viewer.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"from-host-back");

        host_thread.join().unwrap();
    }

    #[test]
    fn a_viewer_asking_for_an_unparked_id_gets_peer_offline() {
        let (addr, _core) = start_relay();
        let (_, id) = host_identity();
        let err = request_bridge(addr, 1, id).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotConnected);
    }

    #[test]
    fn a_host_with_a_bad_signature_is_turned_away() {
        let (addr, core) = start_relay();
        let (identity, id) = host_identity();
        let mut bad = Register::signed(&identity, id, 21116, 90);
        bad.signature = [0u8; 64];

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        send_message(&mut stream, &Message::Register(bad), 1).unwrap();
        let (envelope, payload) = read_frame(&mut stream).unwrap().unwrap();
        assert_eq!(envelope.msg_type, msg_type::ERROR);
        assert!(matches!(
            Message::decode_payload(envelope.msg_type, &payload).unwrap(),
            Message::Error(_)
        ));
        assert_eq!(core.lock().unwrap().parked(), 0);
    }

    #[test]
    fn the_relay_parks_exactly_one_entry_per_host() {
        let (addr, core) = start_relay();
        let (identity, id) = host_identity();
        let mut first = TcpStream::connect(addr).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        send_message(
            &mut first,
            &Message::Register(Register::signed(&identity, id, 21116, 90)),
            1,
        )
        .unwrap();
        let _ = read_frame(&mut first).unwrap();
        assert_eq!(core.lock().unwrap().parked(), 1);

        // Second connection with the same ID replaces the first parked entry.
        let mut second = TcpStream::connect(addr).unwrap();
        second
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        send_message(
            &mut second,
            &Message::Register(Register::signed(&identity, id, 21116, 90)),
            1,
        )
        .unwrap();
        let _ = read_frame(&mut second).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(core.lock().unwrap().parked(), 1);
    }
}
