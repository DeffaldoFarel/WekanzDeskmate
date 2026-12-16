//! Host orchestration (F1-12a): registration, relay parking, one session at a
//! time, local Stop.
//!
//! ```text
//!   ┌─────────────┐  REGISTER (UDP) + heartbeat   ┌────────────┐
//!   │  Host.serve │ ─────────────────────────────▶│ rendezvous │
//!   │             │  TCP park → REGISTER → RELAY_ATTACH ─────▶ relay
//!   └─────┬───────┘                              └────────────┘
//!         │ RELAY_ATTACH → spawn session thread → run_session_with(...)
//!         │ then park again immediately (so a 2nd viewer gets `busy`)
//! ```
//!
//! The host re-parks *right after* handing a stream to a session: the relay's
//! slot is consumed by the attach, and re-parking is what lets a second viewer
//! reach the host and be told `AUTH_FAILED{busy}` (H-6) instead of `PEER_OFFLINE`.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use deskmate_core::auth::{PasswordStore, RateLimiter};
use deskmate_core::identity::DeviceIdentity;
use deskmate_core::input::InputSink;
use deskmate_core::protocol::msg::{Message, Register, msg_type};
use deskmate_core::protocol::{Envelope, PROTOCOL_VERSION};
use deskmate_core::transport::tcp::{read_frame, write_frame};

use crate::logbook::{SessionEntry, SessionLog};
use crate::rendezvous::{Heartbeat, RendezvousClient};
use crate::session::{ConsentPrompt, FrameSource, Incoming, SessionDeps, spawn_reader};

/// How long the host waits for `REGISTER_OK` from the relay.
pub const RELAY_ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// A parked relay stream together with its reader.
type Parked = (
    TcpStream,
    std::sync::mpsc::Receiver<Incoming>,
    JoinHandle<()>,
);

/// Settings for one host run.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Rendezvous server address (UDP).
    pub rendezvous: SocketAddr,
    /// Relay address (TCP).
    pub relay: SocketAddr,
    /// Port advertised in `LOOKUP_OK`.
    pub local_port: u16,
    /// Registration TTL, seconds.
    pub ttl_s: u16,
    /// Frames per second to stream.
    pub fps: u8,
    /// Initial JPEG quality.
    pub quality: u8,
    /// Show a consent dialog after a correct password.
    pub require_consent: bool,
    /// Display size reported in `AUTH_OK`.
    pub display: (u16, u16),
    /// Idle budget per session.
    pub idle_timeout: Duration,
    /// Handshake step budget per session.
    pub handshake_timeout: Duration,
    /// Pinned server Ed25519 public key (X-7): REGISTER_OK / relay replies
    /// must verify under it.
    pub server_pubkey: [u8; 32],
    /// File with the viewer IDs allowed to connect (H-7); `None` = anyone with
    /// the password. Re-read for every session, so edits apply immediately.
    pub allowlist_path: Option<std::path::PathBuf>,
}

impl HostConfig {
    /// Defaults that fit v1 (protocol timers from §10).
    pub fn new(rendezvous: SocketAddr, relay: SocketAddr) -> HostConfig {
        HostConfig {
            rendezvous,
            relay,
            local_port: 21116,
            ttl_s: 90,
            // 30 fps is the default now that the session paces on a fixed
            // cadence (F1-13 measured 30 fps at 2560x1440 with this default).
            fps: 30,
            quality: 70,
            require_consent: false,
            display: (1920, 1080),
            idle_timeout: crate::session::IDLE_TIMEOUT,
            handshake_timeout: crate::session::HANDSHAKE_STEP_TIMEOUT,
            server_pubkey: [0u8; 32],
            allowlist_path: None,
        }
    }
}

/// Builds the capture source for one session.
pub type CaptureFactory = Arc<dyn Fn() -> Box<dyn FrameSource + Send> + Send + Sync>;
/// Builds the input sink for one session.
pub type InputFactory = Arc<dyn Fn() -> Box<dyn InputSink + Send> + Send + Sync>;

/// The host: identity, config, password store, logbook, and the run loop.
pub struct Host {
    identity: Arc<DeviceIdentity>,
    host_id: [u8; 9],
    config: HostConfig,
    store: PasswordStore,
    log: SessionLog,
    consent: Arc<dyn ConsentPrompt>,
    capture: CaptureFactory,
    input: InputFactory,
    limiter: Arc<Mutex<RateLimiter>>,
    /// Set by the Stop button: ends the *current* session with `BYE{rejected}`.
    stop: Arc<AtomicBool>,
    /// Set by Quit: ends `serve()`.
    quit: Arc<AtomicBool>,
    /// `true` while a session is running (H-6).
    busy: Arc<AtomicBool>,
}

impl Host {
    /// Assemble a host. `identity` is shared (it is not `Clone` on purpose).
    pub fn new(
        identity: Arc<DeviceIdentity>,
        config: HostConfig,
        store: PasswordStore,
        log: SessionLog,
        consent: Arc<dyn ConsentPrompt>,
        capture: CaptureFactory,
        input: InputFactory,
    ) -> Host {
        let id_text = identity.device_id();
        let mut host_id = [0u8; 9];
        host_id.copy_from_slice(id_text.as_bytes());
        Host {
            identity,
            host_id,
            config,
            store,
            log,
            consent,
            capture,
            input,
            limiter: Arc::new(Mutex::new(RateLimiter::new())),
            stop: Arc::new(AtomicBool::new(false)),
            quit: Arc::new(AtomicBool::new(false)),
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The 9-digit device ID.
    pub fn id(&self) -> String {
        self.identity.device_id()
    }

    /// Where the allowlist file lives (none for hosts without one).
    pub fn allowlist_path(&self) -> Option<std::path::PathBuf> {
        self.config.allowlist_path.clone()
    }

    /// Viewer IDs from the logbook, newest first (for the allowlist editor).
    pub fn recent_viewer_ids(&self, limit: usize) -> Vec<String> {
        crate::logbook::recent_viewers(&self.log.read_all().unwrap_or_default(), limit)
    }

    /// The 9-digit device ID as ASCII bytes.
    pub fn host_id(&self) -> [u8; 9] {
        self.host_id
    }

    /// Handle the UI's Stop button should set.
    pub fn stop_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Handle Quit should set.
    pub fn quit_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.quit)
    }

    /// The flag behind [`Host::is_busy`]. Sessions set it; the UI tests flip
    /// it to drive the H-10 indicator without a real viewer.
    #[doc(hidden)]
    pub fn busy_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.busy)
    }

    /// Is a session running?
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    /// Has a password been set?
    pub fn has_password(&self) -> bool {
        self.store.has()
    }

    /// The store the host reads the password from.
    pub fn store(&self) -> &PasswordStore {
        &self.store
    }

    /// Run until Quit: register, heartbeat, park, spawn sessions.
    pub fn serve(&self) -> io::Result<()> {
        let mut client =
            RendezvousClient::new(self.config.rendezvous, self.host_id, self.config.ttl_s)?
                .pinned(self.config.server_pubkey);
        // A failed first registration is NOT fatal: the host window stays up,
        // and the heartbeat thread keeps retrying every 30 s.
        let heartbeat_s = match client.register(&self.identity, self.config.local_port) {
            Ok(ok) => ok.heartbeat_s,
            Err(e) => {
                log::warn!("first registration failed ({e}); the heartbeat will retry");
                30
            }
        };
        let heartbeat_every = Duration::from_secs(u64::from(heartbeat_s.max(1)));
        let heartbeat = Heartbeat::spawn(
            client,
            Arc::clone(&self.identity),
            self.config.local_port,
            heartbeat_every,
        );
        log::info!(
            "host {} registered (heartbeat {} s), parking on {}",
            self.id(),
            heartbeat_every.as_secs(),
            self.config.relay
        );
        if !self.has_password() {
            log::warn!("no password set: viewers will be refused until one is set");
        }

        while !self.quit.load(Ordering::Relaxed) {
            match self.park_once() {
                Ok(Some((stream, rx, reader))) => {
                    self.spawn_session(stream, rx, reader);
                    // Loop around and park again straight away: that is what
                    // lets a second viewer get `busy` instead of `offline`.
                }
                Ok(None) => break, // quit while parked
                Err(e) => {
                    log::warn!("parking failed: {e}");
                    sleep_interruptible(&self.quit, Duration::from_millis(500));
                }
            }
        }
        heartbeat.stop();
        log::info!("host {} stopped", self.id());
        Ok(())
    }

    /// Connect to the relay, `REGISTER`, wait for `RELAY_ATTACH`.
    ///
    /// Returns `Ok(None)` when Quit was set while waiting.
    fn park_once(&self) -> Result<Option<Parked>, String> {
        let mut stream = TcpStream::connect(self.config.relay).map_err(|e| e.to_string())?;
        let _ = stream.set_nodelay(true);
        enable_keepalive(&stream);

        let register = Message::Register(Register::signed(
            &self.identity,
            self.host_id,
            self.config.local_port,
            self.config.ttl_s,
        ));
        let payload = register.encode_payload().map_err(|e| e.to_string())?;
        let envelope = Envelope::new(msg_type::REGISTER, 0, 1, payload.len() as u32);
        write_frame(&mut stream, &envelope, &payload).map_err(|e| e.to_string())?;

        let reader = stream.try_clone().map_err(|e| e.to_string())?;
        let (rx, join) = spawn_reader(reader);

        let mut acked = false;
        let deadline = Instant::now() + RELAY_ACK_TIMEOUT;
        loop {
            if self.quit.load(Ordering::Relaxed) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                drop(rx);
                let _ = join.join();
                return Ok(None);
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Incoming::Frame(env, payload)) => {
                    match Message::decode_payload(env.msg_type, &payload) {
                        Ok(Message::RegisterOk(ok)) if ok.verify(&self.config.server_pubkey) => {
                            acked = true
                        }
                        Ok(Message::RegisterOk(_)) => {
                            return Err(
                                "relay REGISTER_OK failed pin verification (server_key_mismatch)"
                                    .to_owned(),
                            );
                        }
                        Ok(Message::RelayAttach(attach))
                            if attach.verify(&self.config.server_pubkey) =>
                        {
                            return Ok(Some((stream, rx, join)));
                        }
                        Ok(Message::RelayAttach(_)) => {
                            return Err(
                                "relay RELAY_ATTACH failed pin verification (server_key_mismatch)"
                                    .to_owned(),
                            );
                        }
                        Ok(Message::Error(err)) => {
                            return Err(format!("relay error {} {}", err.code, err.detail));
                        }
                        _ => {}
                    }
                }
                Ok(Incoming::Idle) => {}
                Ok(Incoming::Closed) | Ok(Incoming::Failed(_)) => {
                    return Err("relay closed the parking stream".to_owned());
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !acked && Instant::now() >= deadline {
                        return Err("relay did not answer REGISTER".to_owned());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("relay reader gone".to_owned());
                }
            }
        }
    }

    /// Hand an attached stream to a session thread.
    fn spawn_session(
        &self,
        stream: TcpStream,
        rx: std::sync::mpsc::Receiver<Incoming>,
        reader: JoinHandle<()>,
    ) {
        let was_busy = self.busy.swap(true, Ordering::SeqCst);
        log::debug!("relay attach handed to a session thread (was_busy={was_busy})");
        if !was_busy {
            // A new session starts with a clean Stop flag.
            self.stop.store(false, Ordering::SeqCst);
        }

        let identity = Arc::clone(&self.identity);
        let host_id = self.host_id;
        let password = self.store.get().ok().flatten();
        let require_consent = self.config.require_consent;
        let display = self.config.display;
        let fps = self.config.fps;
        let quality = self.config.quality;
        let idle_timeout = self.config.idle_timeout;
        let handshake_timeout = self.config.handshake_timeout;
        let allowlist = self.config.allowlist_path.as_deref().map_or_else(
            crate::allowlist::Allowlist::open,
            crate::allowlist::Allowlist::load,
        );
        let consent = Arc::clone(&self.consent);
        let capture = (self.capture)();
        let input = (self.input)();
        let limiter = Arc::clone(&self.limiter);
        let busy = Arc::clone(&self.busy);
        let stop = Arc::clone(&self.stop);
        let log = SessionLog::new(self.log.path().to_path_buf());

        let spawned = thread::Builder::new()
            .name("deskmate-session".to_owned())
            .spawn(move || {
                let mut deps = SessionDeps {
                    identity: &identity,
                    host_id,
                    password,
                    require_consent,
                    rate_limiter: Arc::clone(&limiter),
                    consent: consent.as_ref(),
                    capture,
                    input: Some(input),
                    display,
                    fps,
                    quality,
                    busy: was_busy,
                    idle_timeout,
                    handshake_timeout,
                    allowlist,
                };
                let outcome =
                    crate::session::run_session_with(stream, rx, reader, &mut deps, &stop);
                if !was_busy {
                    busy.store(false, Ordering::SeqCst);
                }
                let entry = SessionEntry::now(
                    &outcome.viewer_id(),
                    outcome.result_token(),
                    &outcome.detail(),
                )
                .with_client(&outcome.client());
                if let Err(e) = log.append(&entry) {
                    log::warn!("session log append failed: {e}");
                }
                log::info!(
                    "session {} -> {} ({})",
                    outcome.viewer_id(),
                    outcome.result_token(),
                    outcome.detail()
                );
            });
        if let Err(e) = spawned {
            log::error!("could not spawn the session thread: {e}");
            if !was_busy {
                self.busy.store(false, Ordering::SeqCst);
            }
        }
    }
}

/// Probe an idle parked relay connection so a NAT mapping does not expire
/// silently between viewers (the relay would keep a dead socket and the next
/// viewer would time out).
#[cfg(windows)]
fn enable_keepalive(stream: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{
        SIO_KEEPALIVE_VALS, SOCKET, WSAIoctl, tcp_keepalive,
    };

    let ka = tcp_keepalive {
        onoff: 1,
        keepalivetime: 15_000,
        keepaliveinterval: 3_000,
    };
    let mut bytes: u32 = 0;
    // SAFETY: `ka` is a valid `tcp_keepalive` for the given length; WSAIoctl
    // only reads it and writes the byte count into `bytes`; no pointer is
    // retained after the call.
    unsafe {
        WSAIoctl(
            SOCKET(stream.as_raw_socket() as usize),
            SIO_KEEPALIVE_VALS,
            Some(&ka as *const _ as *const core::ffi::c_void),
            std::mem::size_of::<tcp_keepalive>() as u32,
            None,
            0,
            &mut bytes,
            None,
            None,
        );
    }
}

#[cfg(not(windows))]
fn enable_keepalive(_stream: &TcpStream) {}

fn sleep_interruptible(flag: &AtomicBool, total: Duration) {
    let mut slept = Duration::ZERO;
    while slept < total && !flag.load(Ordering::Relaxed) {
        let slice = Duration::from_millis(25).min(total - slept);
        thread::sleep(slice);
        slept += slice;
    }
}

/// The protocol version this host speaks, for logs/tests.
pub fn protocol_version() -> u16 {
    u16::from(PROTOCOL_VERSION)
}

/// Read the relay's `REGISTER_OK` from a raw stream (helper for tests that park
/// by hand).
pub fn read_one_frame(stream: &mut TcpStream) -> Option<(Envelope, Vec<u8>)> {
    match read_frame(stream) {
        Ok(Some(pair)) => Some(pair),
        _ => None,
    }
}
