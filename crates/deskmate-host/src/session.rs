//! Host-side session engine (F1-12a): handshake, consent, stream, teardown.
//!
//! One [`run_session`] call owns one connected viewer for its whole life:
//!
//! ```text
//! HELLO (Noise m1) → AUTH_CHALLENGE (m2) → AUTH_RESPONSE (m3)
//!   → [CONSENT_REQUEST / CONSENT_RESPONSE] → AUTH_OK
//!   → VIDEO_CONFIG → VIDEO_FRAME… ⇄ INPUT_* / VIDEO_FEEDBACK / KEYFRAME_REQUEST / PING
//!   → BYE (either side, or the local Stop flag)
//! ```
//!
//! Everything after `AUTH_RESPONSE` is encrypted with the Noise transport cipher
//! (`flags.bit0 = 1`), including `CONSENT_*`, `AUTH_OK` and `AUTH_FAILED`.
//!
//! The socket is read by a small reader thread that feeds a channel, so the
//! main loop can poll with a 5 ms budget **without** ever timing out in the
//! middle of a frame (a half-read frame would desynchronise the stream).

use std::io::Read;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deskmate_core::ErrorCode;
use deskmate_core::auth::{HostAuth, RateLimiter, Verdict, auth_mode_for};
use deskmate_core::capture::{CaptureError, Frame};
use deskmate_core::crypto::{Handshake, Transcript, Transport, key_confirm, tags_match};
use deskmate_core::display::{ALL_DISPLAYS, Display, Rect};
use deskmate_core::identity::DeviceIdentity;
use deskmate_core::input::{InputPipeline, InputSink};
use deskmate_core::protocol::ENVELOPE_LEN;
use deskmate_core::protocol::Envelope;
use deskmate_core::protocol::envelope::FLAG_ENCRYPTED;
use deskmate_core::protocol::msg::codec;
use deskmate_core::protocol::msg::{
    AuthChallenge, AuthFailed, AuthOk, Bye, ConsentRequest, ConsentResponse, DisplayEntry,
    DisplayList, ErrorMsg, Message, Ping, Pong, auth_mode, caps, decision, msg_type,
};
use deskmate_core::transport::tcp::write_frame;
use deskmate_core::video::h264::EncoderConfig;
use deskmate_core::video::{KeyframeGate, QualityChange, QualityController, fragment_frame};

use crate::video::VideoPipeline;

/// Timeout for each handshake step (§4.2).
pub const HANDSHAKE_STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Consent dialog budget (§4.2).
pub const CONSENT_TIMEOUT: Duration = Duration::from_secs(30);
/// A session with no inbound message for this long is closed with `BYE{timeout}`.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the host PINGs the viewer.
pub const PING_INTERVAL: Duration = Duration::from_secs(5);
/// How long the main loop waits for an inbound message before doing housework.
pub const READ_POLL: Duration = Duration::from_millis(5);
/// How often a session looks for plugged, unplugged or rearranged displays.
const DISPLAY_POLL: Duration = Duration::from_secs(2);

/// Where the host takes frames from.
pub trait FrameSource {
    /// Next encoded frame, or `CaptureError::Timeout` when nothing changed.
    fn next_frame(&mut self) -> Result<Frame, CaptureError>;
    /// Output size in pixels.
    fn size(&self) -> (u16, u16);
    /// Change the JPEG quality for the following frames.
    fn set_quality(&mut self, _quality: u8) {}
    /// Hand out packed BGRA frames (`codec = capture::RAW_BGRA`) instead of
    /// JPEG where the source can; the session encodes them as H.264
    /// (ADR-0009). The lock-screen helper keeps sending JPEG.
    fn set_raw(&mut self, _raw: bool) {}
    /// Encode H.264 in the source itself where it can (ADR-0010: the GPU
    /// path of the DXGI capture), with `cfg`'s rates; `None` = off. Such a
    /// source hands out `codec = 0` access units, or packed BGRA again when
    /// it cannot (the session then encodes on the CPU). Sources that cannot
    /// keep the default no-op.
    fn set_gpu_h264(&mut self, _cfg: Option<EncoderConfig>) {}
    /// The source's own encoder: make the next frame an IDR.
    fn force_keyframe(&mut self) {}
    /// The source's own encoder: new bitrate target, no IDR.
    fn set_bitrate_kbps(&mut self, _kbps: u32) {}
    /// Limit the streamed resolution to a longest edge in pixels (0 = native).
    fn set_max_edge(&mut self, _max_edge: u16) {}
    /// Let go of the screen; the next `next_frame` starts afresh and reports the
    /// whole picture. Called when another source takes over (lock screen).
    fn suspend(&mut self) {}
    /// The displays to choose from and the one being shown; `None` when the
    /// source cannot tell. Also notices displays that came or went, so the
    /// session calls it now and then.
    fn displays(&mut self) -> Option<Displays> {
        None
    }
    /// Show display `index` of the last [`FrameSource::displays`] from now on.
    fn select_display(&mut self, _index: usize) {}
    /// While `on`, show the primary display whatever the viewer picked; the
    /// choice is remembered and applies again when this is turned off
    /// (ADR-0007 §5: the lock screen lives on the primary).
    fn lock_to_primary(&mut self, _on: bool) {}
}

/// What [`FrameSource::displays`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Displays {
    /// Never empty; primary display first.
    pub all: Vec<Display>,
    /// Index into `all`.
    pub current: usize,
}

impl Displays {
    /// Where input belongs; `None` = the primary display.
    fn input_area(&self) -> Option<Rect> {
        self.all
            .get(self.current)
            .filter(|d| !d.primary)
            .map(|d| d.area)
    }

    fn to_message(&self) -> DisplayList {
        let edge = |v: i32| v.clamp(0, i32::from(u16::MAX)) as u16;
        DisplayList {
            displays: self
                .all
                .iter()
                .take(usize::from(u8::MAX))
                .map(|d| {
                    let mut flags = 0u8;
                    if d.primary {
                        flags |= DisplayEntry::PRIMARY;
                    }
                    if d.name == ALL_DISPLAYS {
                        flags |= DisplayEntry::ALL;
                    }
                    DisplayEntry {
                        width: edge(d.area.w),
                        height: edge(d.area.h),
                        x: d.area.x,
                        y: d.area.y,
                        flags,
                    }
                })
                .collect(),
            current: u8::try_from(self.current).unwrap_or(0),
        }
    }

    /// Number of real displays (the synthetic "all displays" entry is not a
    /// display of its own).
    fn real_count(&self) -> usize {
        self.all.iter().filter(|d| d.name != ALL_DISPLAYS).count()
    }

    /// One log line for a change of the shown display. The synthetic "all
    /// displays" entry is called by its name, never "display N".
    fn shown_line(&self) -> String {
        match self.all.get(self.current) {
            Some(d) if d.name == ALL_DISPLAYS => {
                "all displays are shown (one picture around every monitor)".to_owned()
            }
            Some(_) => format!(
                "display {} of {} is shown",
                self.current + 1,
                self.real_count()
            ),
            None => "no display is shown".to_owned(),
        }
    }

    /// Log label of the entry at `index`: "display N" for a real display,
    /// "all displays" for the synthetic entry.
    fn select_label(&self, index: usize) -> String {
        match self.all.get(index) {
            Some(d) if d.name == ALL_DISPLAYS => "all displays".to_owned(),
            _ => format!("display {}", index + 1),
        }
    }
}

/// The human at the host answering a `CONSENT_REQUEST` (H-4).
pub trait ConsentPrompt: Send + Sync {
    /// Show the dialog and wait; `true` = accept. `timeout` is the budget.
    fn ask(&self, viewer_id: &str, timeout: Duration) -> bool;
}

/// A prompt that always accepts (tests, or `--yes-to-all` dev runs).
#[derive(Debug, Default, Clone, Copy)]
pub struct AlwaysAccept;
impl ConsentPrompt for AlwaysAccept {
    fn ask(&self, _viewer_id: &str, _timeout: Duration) -> bool {
        true
    }
}

/// A prompt that always denies (tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct AlwaysDeny;
impl ConsentPrompt for AlwaysDeny {
    fn ask(&self, _viewer_id: &str, _timeout: Duration) -> bool {
        false
    }
}

/// Everything one session needs from the host.
pub struct SessionDeps<'a> {
    /// Host identity (Ed25519 key + Noise static key).
    pub identity: &'a DeviceIdentity,
    /// Host device ID (9 ASCII digits).
    pub host_id: [u8; 9],
    /// Password from the store; `None`/empty means the host refuses sessions.
    pub password: Option<String>,
    /// Ask the human after a correct password.
    pub require_consent: bool,
    /// Password attempt limiter (H-4/X-4). Locked per use only: the session
    /// must NOT hold the lock for its whole life, or the next viewer's session
    /// thread would block on it forever (that is exactly the `busy` path).
    pub rate_limiter: Arc<Mutex<RateLimiter>>,
    /// Consent prompt implementation.
    pub consent: &'a dyn ConsentPrompt,
    /// Screen capture source.
    pub capture: Box<dyn FrameSource + Send>,
    /// Where input events go (`WindowsInput` or the test `RecordingSink`).
    /// Taken by the session when the handshake succeeds.
    pub input: Option<Box<dyn InputSink + Send>>,
    /// Primary display size for `AUTH_OK`.
    pub display: (u16, u16),
    /// Frames per second to send.
    pub fps: u8,
    /// Initial JPEG quality.
    pub quality: u8,
    /// Another session is already running → answer `AUTH_FAILED{busy}` (H-6).
    pub busy: bool,
    /// Idle budget; tests shorten it.
    pub idle_timeout: Duration,
    /// Handshake step budget; tests shorten it.
    pub handshake_timeout: Duration,
    /// Viewer IDs allowed to connect (H-7); checked once the Noise handshake
    /// has proven which key the viewer holds.
    pub allowlist: crate::allowlist::Allowlist,
}

/// Who ended an established session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndedBy {
    /// The viewer sent `BYE{code}`.
    ViewerBye(u8),
    /// The local Stop button / `stop` flag.
    HostStopped,
    /// No inbound message for the idle budget.
    IdleTimeout,
    /// The socket closed.
    Closed,
}

/// What one session did, for the log and the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOutcome {
    /// The viewer authenticated and the stream ran.
    Accepted {
        /// Viewer device ID (9 digits).
        viewer_id: String,
        /// `HELLO.client_version`.
        client: String,
        /// `auth_mode` that was used.
        auth_mode: u8,
        /// Frames sent before the session ended.
        frames_sent: u64,
        /// Who ended it.
        ended: EndedBy,
    },
    /// Password / rate limit / no password configured.
    AuthFailed {
        /// Viewer device ID, when known.
        viewer_id: String,
        /// `ErrorCode` as u8.
        code: u8,
        /// Attempts left (0 when locked out).
        attempts_left: u8,
    },
    /// Another session was active.
    Busy {
        /// Viewer device ID.
        viewer_id: String,
    },
    /// The human said no (or the dialog timed out).
    Rejected {
        /// Viewer device ID.
        viewer_id: String,
    },
    /// The viewer's (proven) ID is not in the host's allowlist (H-7).
    NotAllowed {
        /// Viewer device ID, derived from its proven public key.
        viewer_id: String,
    },
    /// The viewer's protocol range does not include ours.
    VersionMismatch {
        /// Viewer device ID.
        viewer_id: String,
    },
    /// Dropped before the session was established.
    Closed {
        /// Viewer device ID when known.
        viewer_id: String,
        /// Short reason.
        detail: String,
    },
}

impl SessionOutcome {
    /// The viewer id, if we learned it.
    pub fn viewer_id(&self) -> String {
        match self {
            SessionOutcome::Accepted { viewer_id, .. }
            | SessionOutcome::AuthFailed { viewer_id, .. }
            | SessionOutcome::Busy { viewer_id }
            | SessionOutcome::Rejected { viewer_id }
            | SessionOutcome::NotAllowed { viewer_id }
            | SessionOutcome::VersionMismatch { viewer_id }
            | SessionOutcome::Closed { viewer_id, .. } => viewer_id.clone(),
        }
    }

    /// The `result=` token for the logbook.
    pub fn result_token(&self) -> &'static str {
        match self {
            SessionOutcome::Accepted { .. } => "accepted",
            SessionOutcome::AuthFailed { .. } => "auth_failed",
            SessionOutcome::Busy { .. } => "busy",
            SessionOutcome::Rejected { .. } => "rejected",
            SessionOutcome::NotAllowed { .. } => "rejected",
            SessionOutcome::VersionMismatch { .. } => "version_mismatch",
            SessionOutcome::Closed { .. } => "closed",
        }
    }

    /// A short `detail=` string (never a secret).
    pub fn detail(&self) -> String {
        match self {
            SessionOutcome::Accepted {
                auth_mode, ended, ..
            } => format!(
                "{} / {}",
                match *auth_mode {
                    auth_mode::PASSWORD_ONLY => "password_only",
                    auth_mode::PASSWORD_CONSENT => "password+consent",
                    _ => "consent_only",
                },
                match ended {
                    EndedBy::ViewerBye(c) => format!("bye {c}"),
                    EndedBy::HostStopped => "stopped by host".to_owned(),
                    EndedBy::IdleTimeout => "idle timeout".to_owned(),
                    EndedBy::Closed => "closed".to_owned(),
                }
            ),
            SessionOutcome::AuthFailed {
                code,
                attempts_left,
                ..
            } => format!("code {code} attempts_left {attempts_left}"),
            SessionOutcome::Busy { .. } => "another session is active".to_owned(),
            SessionOutcome::Rejected { .. } => "consent denied".to_owned(),
            SessionOutcome::NotAllowed { .. } => "not in allowlist".to_owned(),
            SessionOutcome::VersionMismatch { .. } => "protocol version mismatch".to_owned(),
            SessionOutcome::Closed { detail, .. } => detail.clone(),
        }
    }

    /// `HELLO.client_version`, when the session got that far.
    pub fn client(&self) -> String {
        match self {
            SessionOutcome::Accepted { client, .. } => client.clone(),
            _ => "-".to_owned(),
        }
    }
}

/// Frames arrive from the reader thread.
#[derive(Debug)]
pub enum Incoming {
    Frame(Envelope, Vec<u8>),
    /// Nothing arrived within the reader's poll window. The reader sends this so
    /// it can notice that the session dropped the channel (its stop signal) —
    /// on Windows a blocked `recv` is not woken by `shutdown()` on another
    /// thread, so the read loop must be allowed to time out on its own.
    Idle,
    Closed,
    Failed(String),
}

/// How long the reader blocks in one `read` before looking at its stop signal.
const READER_POLL: Duration = Duration::from_millis(100);

/// Take one complete frame out of `buf`, if there is one.
fn take_frame(buf: &mut Vec<u8>) -> Result<Option<(Envelope, Vec<u8>)>, String> {
    if buf.len() < ENVELOPE_LEN {
        return Ok(None);
    }
    let envelope = Envelope::parse_header(&buf[..ENVELOPE_LEN]).map_err(|e| e.to_string())?;
    let total = ENVELOPE_LEN + envelope.payload_len as usize;
    if buf.len() < total {
        return Ok(None);
    }
    let payload = buf[ENVELOPE_LEN..total].to_vec();
    buf.drain(..total);
    Ok(Some((envelope, payload)))
}

pub fn spawn_reader(mut reader: TcpStream) -> (Receiver<Incoming>, thread::JoinHandle<()>) {
    let local = reader.local_addr().ok();
    let (tx, rx): (Sender<Incoming>, Receiver<Incoming>) = mpsc::channel();
    let join = thread::Builder::new()
        .name("deskmate-session-reader".to_owned())
        .spawn(move || {
            let _ = reader.set_read_timeout(Some(READER_POLL));
            let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
            let mut chunk = [0u8; 16 * 1024];
            loop {
                // 1. Drain every complete frame already buffered.
                loop {
                    match take_frame(&mut buf) {
                        Ok(Some((envelope, payload))) => {
                            if tx.send(Incoming::Frame(envelope, payload)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(Incoming::Failed(e));
                            return;
                        }
                    }
                }
                // 2. Read more bytes (or time out and check the stop signal).
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        let _ = tx.send(Incoming::Closed);
                        return;
                    }
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        // The channel is the stop signal: a dropped receiver
                        // makes this send fail and ends the thread.
                        if tx.send(Incoming::Idle).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.send(Incoming::Failed(e.to_string()));
                        return;
                    }
                }
            }
        })
        .expect("spawn reader thread");
    let _ = local;
    (rx, join)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_session_id() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        let v = u64::from_le_bytes(bytes);
        if v != 0 {
            return v;
        }
    }
    now_unix() | 1
}

/// Writer half: sequence numbers + optional transport cipher.
struct Out {
    stream: TcpStream,
    seq: u32,
    session_id: u64,
}

impl Out {
    fn new(stream: TcpStream) -> Out {
        Out {
            stream,
            seq: 0,
            session_id: 0,
        }
    }

    /// Send a plaintext frame (handshake messages 1–3).
    fn plain(&mut self, msg_type: u16, payload: &[u8]) -> std::io::Result<()> {
        self.seq = self.seq.wrapping_add(1);
        let envelope = Envelope::new(msg_type, self.session_id, self.seq, payload.len() as u32);
        self.write(&envelope, payload)
    }

    /// Send a message encrypted with the session transport.
    fn sealed(
        &mut self,
        msg_type: u16,
        payload: &[u8],
        transport: &mut Transport,
    ) -> std::io::Result<()> {
        let sealed = transport
            .encrypt(payload)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.seq = self.seq.wrapping_add(1);
        let envelope = Envelope::new(msg_type, self.session_id, self.seq, sealed.len() as u32)
            .with_flags(FLAG_ENCRYPTED);
        self.write(&envelope, &sealed)
    }

    fn write(&mut self, envelope: &Envelope, payload: &[u8]) -> std::io::Result<()> {
        write_frame(&mut self.stream, envelope, payload)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
}

/// Run one host session on `stream` until it ends.
///
/// Returns what happened; the caller (the host) logs it. The `stop` flag is read
/// in the main loop, so a local Stop is honoured within one loop tick
/// (`BYE{rejected}` then close — well under the 1 s budget, H-8).
pub fn run_session(stream: TcpStream, deps: &mut SessionDeps, stop: &AtomicBool) -> SessionOutcome {
    let reader = match stream.try_clone() {
        Ok(clone) => clone,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: "unknown".to_owned(),
                detail: format!("clone socket: {e}"),
            };
        }
    };
    let (rx, join) = spawn_reader(reader);
    run_session_with(stream, rx, join, deps, stop)
}

/// Same as [`run_session`], but with a reader that is already running.
///
/// The host parks a stream and reads its frames through [`spawn_reader`] (to
/// wait for `RELAY_ATTACH`); from then on that same reader — same socket, same
/// channel — feeds the session, so no byte is ever read by two readers.
pub fn run_session_with(
    stream: TcpStream,
    rx: Receiver<Incoming>,
    reader_thread: thread::JoinHandle<()>,
    deps: &mut SessionDeps,
    stop: &AtomicBool,
) -> SessionOutcome {
    let mut viewer_id = "unknown".to_owned();
    let mut client = "-".to_owned();

    let _ = stream.set_nodelay(true);
    log::trace!("session on local {:?}", stream.local_addr().ok());
    let mut out = Out::new(stream);

    let outcome = run_inner(&mut out, &rx, deps, stop, &mut viewer_id, &mut client);

    // A refusal frame (AUTH_FAILED / ERROR) must reach the viewer: closing a
    // socket that still has unread inbound bytes makes Windows send an RST,
    // which can discard the last write. A short grace is enough.
    if !matches!(outcome, SessionOutcome::Accepted { .. }) {
        thread::sleep(Duration::from_millis(25));
    }

    // Make sure the reader thread can finish: close both directions.
    let _ = out.stream.shutdown(Shutdown::Both);
    drop(rx);
    let _ = reader_thread.join();

    outcome
}

fn run_inner(
    out: &mut Out,
    rx: &Receiver<Incoming>,
    deps: &mut SessionDeps,
    stop: &AtomicBool,
    viewer_id: &mut String,
    client: &mut String,
) -> SessionOutcome {
    // ------------------------------------------------------------------ HELLO
    let handshake_timeout = deps.handshake_timeout;
    let (hello_env, m1) = match recv_until(rx, handshake_timeout) {
        Some(Incoming::Frame(env, payload)) => (env, payload),
        Some(Incoming::Closed) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: "closed before HELLO".to_owned(),
            };
        }
        Some(Incoming::Failed(e)) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("read failed: {e}"),
            };
        }
        // recv_until skips Idle ticks; treat it like a timeout just in case.
        Some(Incoming::Idle) | None => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: "no HELLO within the handshake budget".to_owned(),
            };
        }
    };
    if hello_env.msg_type != msg_type::HELLO {
        return SessionOutcome::Closed {
            viewer_id: viewer_id.clone(),
            detail: format!("expected HELLO, got 0x{:04x}", hello_env.msg_type),
        };
    }

    let mut handshake = match Handshake::responder(deps.identity) {
        Ok(h) => h,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("noise init: {e}"),
            };
        }
    };
    let hello_plain = match handshake.read(&m1) {
        Ok(bytes) => bytes,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("HELLO decrypt: {e}"),
            };
        }
    };
    let hello = match Message::decode_payload(msg_type::HELLO, &hello_plain) {
        Ok(Message::Hello(h)) => h,
        _ => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: "HELLO payload malformed".to_owned(),
            };
        }
    };
    if let Ok(s) = std::str::from_utf8(&hello.viewer_id) {
        *viewer_id = s.to_owned();
    }
    *client = hello.client_version.clone();
    log::debug!("HELLO from {viewer_id} ({client})");

    // -------------------------------------------------------------- version
    let ours = deskmate_core::protocol::PROTOCOL_VERSION as u16;
    if hello.proto_min > ours || hello.proto_max < ours {
        let _ = send_error(out, ErrorCode::VersionMismatch, "protocol version mismatch");
        return SessionOutcome::VersionMismatch {
            viewer_id: viewer_id.clone(),
        };
    }

    // ----------------------------------------------------------------- busy
    if deps.busy {
        log::info!("refusing {viewer_id}: busy");
        // Pre-SPAKE2 refusals travel as a plain AUTH_FAILED frame: the m2 payload
        // is reserved for postcard(AuthChallenge) only (see send_auth_failed).
        let _ = send_auth_failed(out, ErrorCode::Busy, 0, 0);
        return SessionOutcome::Busy {
            viewer_id: viewer_id.clone(),
        };
    }

    // -------------------------------------------------------- password set?
    let password = deps.password.clone().filter(|p| !p.is_empty());
    let Some(password) = password else {
        // v1 has no key for consent-only sessions (protocol §4 ambiguity), so a
        // host without a password refuses: the UI tells the user to set one.
        let _ = send_auth_failed(out, ErrorCode::AuthFailed, 0, 0);
        return SessionOutcome::AuthFailed {
            viewer_id: viewer_id.clone(),
            code: ErrorCode::AuthFailed.as_u8(),
            attempts_left: 0,
        };
    };

    // ----------------------------------------------------------- rate limit
    let now_s = now_unix();
    // The limiter is keyed by the HOST id: the lockout protects this host from
    // password guessing, no matter which viewer identity the attacker uses.
    let limiter_key = String::from_utf8_lossy(&deps.host_id).to_string();
    let verdict = deps
        .rate_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .check(&limiter_key, now_s);
    if let Verdict::Locked { lockout_s } = verdict {
        let _ = send_auth_failed(out, ErrorCode::RateLimited, 0, lockout_s);
        return SessionOutcome::AuthFailed {
            viewer_id: viewer_id.clone(),
            code: ErrorCode::RateLimited.as_u8(),
            attempts_left: 0,
        };
    }

    // ------------------------------------------------------ AUTH_CHALLENGE
    let mode = auth_mode_for(true, deps.require_consent);
    let (host_auth, msg_host) = match HostAuth::start(&password, &deps.host_id, &hello.viewer_id) {
        Ok(pair) => pair,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("spake2 start: {e}"),
            };
        }
    };
    let session_id = random_session_id();
    out.session_id = session_id;
    let attempts_left = match verdict {
        Verdict::Allowed { attempts_left } => attempts_left,
        Verdict::Locked { .. } => 0,
    };
    let challenge = AuthChallenge {
        session_id,
        auth_mode: mode,
        spake2_msg_host: msg_host,
        attempts_left,
        lockout_s: 0,
        host_fingerprint: deps.identity.host_fingerprint(),
    };
    let challenge_payload = match Message::AuthChallenge(challenge).encode_payload() {
        Ok(p) => p,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("encode challenge: {e}"),
            };
        }
    };
    let m2 = match handshake.write(&challenge_payload) {
        Ok(m) => m,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("noise m2: {e}"),
            };
        }
    };
    if let Err(e) = out.plain(msg_type::AUTH_CHALLENGE, &m2) {
        return SessionOutcome::Closed {
            viewer_id: viewer_id.clone(),
            detail: format!("send AUTH_CHALLENGE: {e}"),
        };
    }

    // ------------------------------------------------------- AUTH_RESPONSE
    let m3 = match recv_until(rx, handshake_timeout) {
        Some(Incoming::Frame(env, payload)) if env.msg_type == msg_type::AUTH_RESPONSE => payload,
        Some(Incoming::Frame(env, _)) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("expected AUTH_RESPONSE, got 0x{:04x}", env.msg_type),
            };
        }
        Some(Incoming::Closed) | Some(Incoming::Failed(_)) | Some(Incoming::Idle) | None => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: "viewer left before AUTH_RESPONSE".to_owned(),
            };
        }
    };
    let response_plain = match handshake.read(&m3) {
        Ok(bytes) => bytes,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("AUTH_RESPONSE decrypt: {e}"),
            };
        }
    };
    let response = match Message::decode_payload(msg_type::AUTH_RESPONSE, &response_plain) {
        Ok(Message::AuthResponse(r)) => r,
        _ => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: "AUTH_RESPONSE payload malformed".to_owned(),
            };
        }
    };

    // In Noise XX the initiator's static key only travels in message 3, so the
    // remote_static() check can only happen now (§4: the Noise static must be
    // the X25519 image of the Ed25519 key in HELLO).
    let expected_static = deskmate_core::identity::x25519_public_from_ed25519(&hello.viewer_pubkey);
    if expected_static.is_none() || handshake.remote_static() != expected_static {
        let payload = Message::AuthFailed(AuthFailed {
            code: ErrorCode::AuthFailed.as_u8(),
            attempts_left: 0,
            lockout_s: 0,
        })
        .encode_payload()
        .unwrap_or_default();
        if let Ok(mut transport) = handshake.finish() {
            let _ = out.sealed(msg_type::AUTH_FAILED, &payload, &mut transport);
        }
        return SessionOutcome::AuthFailed {
            viewer_id: viewer_id.clone(),
            code: ErrorCode::AuthFailed.as_u8(),
            attempts_left: 0,
        };
    }

    // ------------------------------------------------------------ allowlist
    // H-7. The ID is derived from the key Noise just proved the viewer owns,
    // not taken from HELLO (which any peer can fill with someone else's ID).
    // Checked before the password is verified: an unlisted viewer learns
    // nothing about the password, and does not burn the rate-limit budget.
    let proven_id = deskmate_core::device_id::device_id_from_pubkey(&hello.viewer_pubkey);
    // From here on every outcome, log line and consent prompt names the proven
    // ID; the HELLO text is only a claim and is not trusted any further.
    *viewer_id = proven_id.clone();
    if !deps.allowlist.permits(&proven_id) {
        log::info!("refusing {proven_id}: not in the allowlist");
        let payload = Message::AuthFailed(AuthFailed {
            code: ErrorCode::Rejected.as_u8(),
            attempts_left: 0,
            lockout_s: 0,
        })
        .encode_payload()
        .unwrap_or_default();
        if let Ok(mut transport) = handshake.finish() {
            let _ = out.sealed(msg_type::AUTH_FAILED, &payload, &mut transport);
        }
        return SessionOutcome::NotAllowed {
            viewer_id: viewer_id.clone(),
        };
    }

    let host_key = match host_auth.finish(&response.spake2_msg_viewer) {
        Ok(k) => k,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("spake2 finish: {e}"),
            };
        }
    };

    let mut transport = match handshake.finish() {
        Ok(t) => t,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("noise finish: {e}"),
            };
        }
    };

    // Transcript H‖C‖R (for our own tag) and H‖C (for checking theirs).
    let mut transcript_hc = Transcript::new();
    transcript_hc.push(&m1);
    transcript_hc.push(&m2);
    let expected_viewer_tag = key_confirm(&host_key, &transcript_hc);
    let mut transcript_full = transcript_hc.clone();
    transcript_full.push(&m3);
    let host_tag = key_confirm(&host_key, &transcript_full);

    if !tags_match(&response.key_confirm_viewer, &expected_viewer_tag) {
        // Wrong password (SPAKE2 could not tell locally).
        let verdict = deps
            .rate_limiter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_failure(&limiter_key, now_s);
        let (attempts_left, lockout_s, code) = match verdict {
            Verdict::Allowed { attempts_left } => (attempts_left, 0, ErrorCode::AuthFailed.as_u8()),
            Verdict::Locked { lockout_s } => (0, lockout_s, ErrorCode::RateLimited.as_u8()),
        };
        let payload = Message::AuthFailed(AuthFailed {
            code,
            attempts_left,
            lockout_s,
        })
        .encode_payload()
        .unwrap_or_default();
        let _ = out.sealed(msg_type::AUTH_FAILED, &payload, &mut transport);
        return SessionOutcome::AuthFailed {
            viewer_id: viewer_id.clone(),
            code,
            attempts_left,
        };
    }
    deps.rate_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_success(&limiter_key);

    // ---------------------------------------------------------------- consent
    if mode == auth_mode::PASSWORD_CONSENT {
        let req = Message::ConsentRequest(ConsentRequest {
            timeout_s: CONSENT_TIMEOUT.as_secs() as u16,
        })
        .encode_payload()
        .unwrap_or_default();
        let _ = out.sealed(msg_type::CONSENT_REQUEST, &req, &mut transport);
        let accepted = deps.consent.ask(viewer_id, CONSENT_TIMEOUT);
        let resp = Message::ConsentResponse(ConsentResponse {
            decision: if accepted {
                decision::ACCEPTED
            } else {
                decision::DENIED
            },
        })
        .encode_payload()
        .unwrap_or_default();
        let _ = out.sealed(msg_type::CONSENT_RESPONSE, &resp, &mut transport);
        if !accepted {
            let failed = Message::AuthFailed(AuthFailed {
                code: ErrorCode::Rejected.as_u8(),
                attempts_left,
                lockout_s: 0,
            })
            .encode_payload()
            .unwrap_or_default();
            let _ = out.sealed(msg_type::AUTH_FAILED, &failed, &mut transport);
            return SessionOutcome::Rejected {
                viewer_id: viewer_id.clone(),
            };
        }
    }

    // ------------------------------------------------------------- AUTH_OK
    let auth_ok = AuthOk {
        key_confirm_host: host_tag,
        host_id: deps.host_id,
        host_pubkey: deps.identity.public_key(),
        display_w: deps.display.0,
        display_h: deps.display.1,
    };
    let payload = match Message::AuthOk(auth_ok).encode_payload() {
        Ok(p) => p,
        Err(e) => {
            return SessionOutcome::Closed {
                viewer_id: viewer_id.clone(),
                detail: format!("encode AUTH_OK: {e}"),
            };
        }
    };
    if let Err(e) = out.sealed(msg_type::AUTH_OK, &payload, &mut transport) {
        return SessionOutcome::Closed {
            viewer_id: viewer_id.clone(),
            detail: format!("send AUTH_OK: {e}"),
        };
    }

    // ------------------------------------------------------------- streaming
    let (w, h) = deps.capture.size();
    let mut controller = QualityController::new(
        deps.quality,
        deskmate_core::video::estimate_bitrate_kbps(w, h, deps.fps, deps.quality),
    );
    // ADR-0009: H.264 when the viewer takes it, MJPEG otherwise.
    let mut video = VideoPipeline::new(hello.caps & caps::H264 != 0, deps.fps, deps.quality);
    let mut raw_on = video.wants_raw();
    deps.capture.set_raw(raw_on);
    deps.capture.set_gpu_h264(video.source_h264());
    // What the viewer was last told: codec and size. Any change is preceded
    // by a new VIDEO_CONFIG.
    let mut announced = (codec::JPEG, w, h);
    send_video_config(out, &mut transport, &video, announced);

    let mut input = InputPipeline::new(
        deps.input
            .take()
            .expect("the session takes the input sink after AUTH_OK"),
    );
    let mut gate = KeyframeGate::default();
    let mut view_only = false;
    // Input accounting for the end-of-session log line (counts and the last
    // error text only: never coordinates or keys).
    let mut input_seen = 0u32;
    let mut input_failed = 0u32;
    let mut input_ignored = 0u32;
    let mut input_last_error = String::new();
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(deps.fps.max(1)));
    let mut next_frame_at = Instant::now();
    let mut ping_at = Instant::now() + PING_INTERVAL;
    let mut last_rx = Instant::now();
    let mut frames_sent = 0u64;
    let mut ping_nonce = 0u64;
    let lists_displays = hello.caps & caps::DISPLAYS != 0;
    let mut displays: Option<Displays> = None;
    let mut displays_at = Instant::now();

    let ended = loop {
        if stop.load(Ordering::Relaxed) {
            let bye = Message::Bye(Bye {
                code: ErrorCode::Rejected.as_u8(),
                reason_text: "stopped by host".to_owned(),
            })
            .encode_payload()
            .unwrap_or_default();
            let _ = out.sealed(msg_type::BYE, &bye, &mut transport);
            let _ = input.on_bye();
            // Give the writer a moment: the BYE must be on the wire before the
            // socket disappears (H-8: viewer sees BYE and disconnects < 1 s).
            thread::sleep(Duration::from_millis(20));
            break EndedBy::HostStopped;
        }

        // 1. Inbound messages (non-blocking poll).
        match rx.recv_timeout(READ_POLL) {
            Ok(Incoming::Frame(env, payload)) => {
                last_rx = Instant::now();
                let plain = if env.is_encrypted() {
                    match transport.decrypt(&payload) {
                        Ok(p) => p,
                        Err(e) => {
                            log::debug!("decrypt failed from {viewer_id}: {e}");
                            continue;
                        }
                    }
                } else {
                    payload
                };
                match Message::decode_payload(env.msg_type, &plain) {
                    Ok(Message::Ping(ping)) => {
                        let pong = Message::Pong(Pong {
                            nonce: ping.nonce,
                            ts_us: ping.ts_us,
                        })
                        .encode_payload()
                        .unwrap_or_default();
                        let _ = out.sealed(msg_type::PONG, &pong, &mut transport);
                    }
                    Ok(Message::Bye(bye)) => {
                        log::info!("viewer {viewer_id} sent BYE (code {})", bye.code);
                        let _ = input.on_bye();
                        break EndedBy::ViewerBye(bye.code);
                    }
                    Ok(Message::InputMouse(m)) => {
                        input_seen += 1;
                        if view_only {
                            input_ignored += 1;
                            log::debug!("input mouse ignored: view-only");
                        } else {
                            log::debug!(
                                "input mouse: kind={} buttons={} x={} y={}",
                                m.kind,
                                m.buttons,
                                m.x,
                                m.y
                            );
                            if let Err(e) = input.on_mouse(&m) {
                                input_failed += 1;
                                input_last_error = e.to_string();
                            }
                        }
                    }
                    Ok(Message::InputKey(k)) => {
                        if view_only {
                            log::debug!("input key ignored: view-only");
                        } else if let Err(e) = input.on_key(&k) {
                            log::debug!("input key ignored: {e}");
                        }
                    }
                    Ok(Message::InputText(t)) => {
                        if view_only {
                            log::debug!("input text ignored: view-only");
                        } else {
                            log::debug!("input text: {} bytes", t.text.len());
                            if let Err(e) = input.on_text(&t) {
                                log::debug!("input text ignored: {e}");
                            }
                        }
                    }
                    Ok(Message::ViewOnly(v)) => {
                        view_only = v.enabled != 0;
                        log::info!("viewer {viewer_id} set view_only={view_only}");
                    }
                    Ok(Message::VideoFeedback(fb)) => {
                        if let QualityChange::Lowered { quality, .. }
                        | QualityChange::Raised { quality, .. } =
                            controller.on_feedback(&fb, Instant::now())
                        {
                            deps.capture.set_quality(quality);
                            video.set_quality(quality);
                            deps.capture.set_bitrate_kbps(video.bitrate_kbps());
                        }
                    }
                    Ok(Message::KeyframeRequest(req)) => {
                        gate.on_request(&req);
                    }
                    Ok(Message::VideoOptions(opt)) => {
                        // F2-12: the viewer picks a lower resolution / quality.
                        let before = deps.capture.size();
                        deps.capture.set_max_edge(opt.max_edge);
                        if (25..=85).contains(&opt.quality) {
                            deps.capture.set_quality(opt.quality);
                            video.set_quality(opt.quality);
                            deps.capture.set_bitrate_kbps(video.bitrate_kbps());
                        }
                        let (w, h) = deps.capture.size();
                        log::info!(
                            "viewer {viewer_id} set video options: max_edge={} quality={} -> {w}x{h}",
                            opt.max_edge,
                            opt.quality
                        );
                        if (w, h) != before {
                            announced = (announced.0, w, h);
                            send_video_config(out, &mut transport, &video, announced);
                        }
                    }
                    Ok(Message::DisplaySelect(select)) => {
                        // Only an index of the list the viewer was given.
                        let index = usize::from(select.index);
                        if displays.as_ref().is_some_and(|d| index < d.all.len()) {
                            let label = displays
                                .as_ref()
                                .map(|d| d.select_label(index))
                                .unwrap_or_else(|| format!("display {}", index + 1));
                            log::info!("viewer {viewer_id} selected {label}");
                            deps.capture.select_display(index);
                            // The answer is a DISPLAY_LIST with the new
                            // current right away, not on the next poll.
                            let now = deps.capture.displays();
                            if now.is_some() && now != displays {
                                displays = now;
                                if let Some(d) = &displays {
                                    input.sink_mut().set_display(d.input_area());
                                    log::info!("{}", d.shown_line());
                                    if lists_displays
                                        && let Ok(body) =
                                            Message::DisplayList(d.to_message()).encode_payload()
                                    {
                                        let _ = out.sealed(
                                            msg_type::DISPLAY_LIST,
                                            &body,
                                            &mut transport,
                                        );
                                    }
                                }
                            }
                            displays_at = Instant::now() + DISPLAY_POLL;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => log::debug!("unknown payload from {viewer_id}: {e}"),
                }
            }
            Ok(Incoming::Idle) => {}
            Ok(Incoming::Closed) => {
                let _ = input.on_bye();
                break EndedBy::Closed;
            }
            Ok(Incoming::Failed(e)) => {
                log::debug!("session read failed: {e}");
                let _ = input.on_bye();
                break EndedBy::Closed;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let _ = input.on_bye();
                break EndedBy::Closed;
            }
        }

        if last_rx.elapsed() > deps.idle_timeout {
            let bye = Message::Bye(Bye {
                code: ErrorCode::Timeout.as_u8(),
                reason_text: "idle timeout".to_owned(),
            })
            .encode_payload()
            .unwrap_or_default();
            let _ = out.sealed(msg_type::BYE, &bye, &mut transport);
            let _ = input.on_bye();
            break EndedBy::IdleTimeout;
        }

        // 2. Displays: the viewer's choice, and monitors that came or went.
        if Instant::now() >= displays_at {
            displays_at = Instant::now() + DISPLAY_POLL;
            let now = deps.capture.displays();
            if now.is_some() && now != displays {
                displays = now;
                if let Some(d) = &displays {
                    input.sink_mut().set_display(d.input_area());
                    log::info!("{}", d.shown_line());
                    if lists_displays
                        && let Ok(body) = Message::DisplayList(d.to_message()).encode_payload()
                    {
                        let _ = out.sealed(msg_type::DISPLAY_LIST, &body, &mut transport);
                    }
                }
            }
        }

        // 3. Outbound video.
        if Instant::now() >= next_frame_at {
            // Fixed cadence: the next deadline is `previous + interval`, not
            // `now + interval`, so the capture/encode time is taken out of the
            // period instead of stretching it (target 30 fps gave ~21 fps when
            // the deadline was reset after the work). If we fell a whole slot
            // behind, skip it instead of bursting to catch up.
            next_frame_at += frame_interval;
            if next_frame_at <= Instant::now() {
                next_frame_at = Instant::now() + frame_interval;
            }
            // A pending KEYFRAME_REQUEST: the next JPEG frame is one anyway
            // (F1-10), the next H.264 frame is made an IDR — by the source
            // itself when it encodes (ADR-0010).
            if gate.take() {
                video.request_keyframe();
            }
            if video.source_keyframe_due() {
                deps.capture.force_keyframe();
            }
            match deps.capture.next_frame() {
                Ok(captured) => {
                    let frames = video.process(captured);
                    if raw_on && !video.wants_raw() {
                        // The encoder failed: let the source encode JPEG.
                        raw_on = false;
                        deps.capture.set_raw(false);
                        deps.capture.set_gpu_h264(None);
                    }
                    for frame in frames {
                        // Another codec, display, the lock screen, a new desktop
                        // resolution.
                        let now = (frame.codec, frame.width, frame.height);
                        if now != announced {
                            announced = now;
                            send_video_config(out, &mut transport, &video, announced);
                        }
                        match fragment_frame(&frame) {
                            Ok(fragments) => {
                                for frag in fragments {
                                    let body = Message::VideoFrame(frag).encode_payload();
                                    match body {
                                        Ok(body) => {
                                            if out
                                                .sealed(
                                                    msg_type::VIDEO_FRAME,
                                                    &body,
                                                    &mut transport,
                                                )
                                                .is_err()
                                            {
                                                break;
                                            }
                                        }
                                        Err(e) => log::debug!("fragment encode: {e}"),
                                    }
                                }
                                frames_sent += 1;
                            }
                            Err(e) => log::debug!("fragment: {e}"),
                        }
                    }
                }
                Err(CaptureError::Timeout) => {}
                Err(e) => log::debug!("capture: {e}"),
            }
        }

        // 4. Host PING.
        if Instant::now() >= ping_at {
            ping_at = Instant::now() + PING_INTERVAL;
            ping_nonce = ping_nonce.wrapping_add(1);
            let ping = Message::Ping(Ping {
                nonce: ping_nonce,
                ts_us: 0,
            })
            .encode_payload()
            .unwrap_or_default();
            let _ = out.sealed(msg_type::PING, &ping, &mut transport);
        }
    };

    log::info!(
        "session with {viewer_id}: {input_seen} mouse events, {input_ignored} ignored (view-only), {input_failed} failed{}",
        if input_last_error.is_empty() {
            String::new()
        } else {
            format!(" (last error: {input_last_error})")
        }
    );
    log::info!("session with {viewer_id} ended: {ended:?} after {frames_sent} frames");
    SessionOutcome::Accepted {
        viewer_id: viewer_id.clone(),
        client: client.clone(),
        auth_mode: mode,
        frames_sent,
        ended,
    }
}

fn send_video_config(
    out: &mut Out,
    transport: &mut Transport,
    video: &VideoPipeline,
    (codec, w, h): (u8, u16, u16),
) {
    let config = video.config(codec, w, h);
    if let Ok(payload) = Message::VideoConfig(config).encode_payload() {
        let _ = out.sealed(msg_type::VIDEO_CONFIG, &payload, transport);
    }
}

fn send_error(out: &mut Out, code: ErrorCode, detail: &str) -> std::io::Result<()> {
    let msg = Message::Error(ErrorMsg {
        code: code.as_u8(),
        detail: detail.to_owned(),
    });
    let payload = msg.encode_payload().unwrap_or_default();
    out.plain(msg_type::ERROR, &payload)
}

/// Send a plaintext `AUTH_FAILED` frame (busy, locked, no password).
///
/// These refusals happen *before* SPAKE2, so there is no Noise m2 to carry them:
/// the m2 payload is `postcard(AuthChallenge)` and nothing else. The frame holds
/// no secret (code, attempts_left, lockout_s), and the viewer closes on reading it.
fn send_auth_failed(
    out: &mut Out,
    code: ErrorCode,
    attempts_left: u8,
    lockout_s: u16,
) -> std::io::Result<()> {
    let payload = Message::AuthFailed(AuthFailed {
        code: code.as_u8(),
        attempts_left,
        lockout_s,
    })
    .encode_payload()
    .unwrap_or_default();
    out.plain(msg_type::AUTH_FAILED, &payload)
}

/// Receive an item within `timeout`, skipping the reader's `Idle` ticks.
fn recv_until(rx: &Receiver<Incoming>, timeout: Duration) -> Option<Incoming> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        match rx.recv_timeout(left) {
            Ok(Incoming::Idle) => continue,
            Ok(item) => return Some(item),
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_monitors_with_all() -> Displays {
        let display = |name: &str, x, y, w, h, primary| Display {
            name: name.to_owned(),
            area: Rect { x, y, w, h },
            primary,
        };
        let real = vec![
            display("main", 0, 0, 64, 48, true),
            display("left", -48, -8, 48, 64, false),
        ];
        Displays {
            all: deskmate_core::display::choices(&real),
            current: 0,
        }
    }

    #[test]
    fn the_all_entry_is_never_called_display_three() {
        let mut displays = two_monitors_with_all();
        assert_eq!(displays.real_count(), 2);
        assert_eq!(displays.shown_line(), "display 1 of 2 is shown");
        displays.current = 1;
        assert_eq!(displays.shown_line(), "display 2 of 2 is shown");
        displays.current = 2;
        assert_eq!(
            displays.shown_line(),
            "all displays are shown (one picture around every monitor)"
        );
        assert_eq!(displays.select_label(0), "display 1");
        assert_eq!(displays.select_label(1), "display 2");
        assert_eq!(displays.select_label(2), "all displays");
    }
}
