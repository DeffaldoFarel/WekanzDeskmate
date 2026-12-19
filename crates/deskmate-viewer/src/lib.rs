//! Viewer-side session client (F1-13).
//!
//! The counterpart of `deskmate_host::run_session`: Noise XX initiator → SPAKE2
//! viewer → key confirmation → wait for `AUTH_OK` → read `VIDEO_CONFIG` and
//! `VIDEO_FRAME` fragments, reassemble MJPEG frames, answer the host's `PING`,
//! send `PING` + `VIDEO_FEEDBACK`, and end with `BYE`.
//!
//! What the CLI (`main.rs`) adds on top: frame dumping, fps/latency/bytes
//! statistics, and Ctrl-C → `BYE`.
//!
//! # Timeouts
//!
//! The caller's budget bounds only the wait for a frame to *start*: the first
//! byte is read with `SO_RCVTIMEO`, so an idle socket surfaces as
//! `WouldBlock`/`TimedOut` → "nothing this round" (`Ok(None)`). Once that
//! first byte is in, the rest of the frame is read blocking — abandoning a
//! frame halfway would drop the bytes already consumed and desynchronise the
//! stream (`codec: bad envelope magic`).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deskmate_core::ErrorCode;
use deskmate_core::auth::ViewerAuth;
use deskmate_core::crypto::{Handshake, Transcript, Transport, key_confirm, tags_match};
use deskmate_core::identity::{DeviceIdentity, fingerprint};
use deskmate_core::input::{key_flag, key_state};
use deskmate_core::protocol::Envelope;
use deskmate_core::protocol::envelope::{FLAG_ENCRYPTED, PROTOCOL_VERSION};
use deskmate_core::protocol::msg::{
    AuthFailed, AuthResponse, Bye, DisplayList, DisplaySelect, ErrorMsg, Hello, InputKey,
    InputMouse, InputText, Message, Ping, Pong, VideoConfig, VideoOptions, ViewOnly, auth_mode,
    codec, decision, mouse_kind, msg_type,
};
use deskmate_core::transport::TransportError;
use deskmate_core::transport::tcp::{read_frame_after_first, write_frame};
use deskmate_core::video::{AssembledFrame, FeedbackTracker, GateStats, H264Gate, Reassembler};

/// Crate version, from the package metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Budget for one handshake frame (HELLO → AUTH_CHALLENGE → AUTH_RESPONSE).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget to wait for `AUTH_OK` after `AUTH_RESPONSE` — must cover the 30 s
/// consent dialog plus a margin (§10).
pub const AUTH_OK_TIMEOUT: Duration = Duration::from_secs(40);
/// How often we PING the host (for RTT).
pub const PING_INTERVAL: Duration = Duration::from_secs(1);
/// How often we report `VIDEO_FEEDBACK` to the host.
pub const FEEDBACK_INTERVAL: Duration = Duration::from_secs(1);
/// The client capabilities we advertise in `HELLO`.
pub const CLIENT_CAPS: u32 = deskmate_core::protocol::msg::caps::INPUT_MOUSE
    | deskmate_core::protocol::msg::caps::INPUT_KEY
    | deskmate_core::protocol::msg::caps::INPUT_TEXT
    | deskmate_core::protocol::msg::caps::DISPLAYS;
/// [`CLIENT_CAPS`] plus H.264 (ADR-0009), for a client that decodes it.
pub const CLIENT_CAPS_H264: u32 = CLIENT_CAPS | deskmate_core::protocol::msg::caps::H264;

/// Why the viewer could not open or continue a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerError {
    /// `AUTH_FAILED{code, attempts_left, lockout_s}` — wrong password
    /// (`auth_failed`), `busy`, or `rate_limited`.
    Refused {
        /// `ErrorCode` value.
        code: u8,
        /// Attempts left before a lockout (0 when locked out).
        attempts_left: u8,
        /// Seconds until the next attempt is allowed (0 = not locked out).
        lockout_s: u16,
    },
    /// The human at the host said no (consent denied / dialog timed out).
    Rejected,
    /// No protocol version in common.
    VersionMismatch,
    /// The host closed the connection or sent `BYE`.
    Closed {
        /// `BYE.code` when a BYE arrived, else 0.
        code: u8,
        /// `BYE.reason_text` or a short description.
        reason: String,
    },
    /// Nothing arrived in time.
    Timeout,
    /// Socket error.
    Io(String),
    /// Malformed / unexpected message from the host.
    Protocol(String),
    /// The host's identity does not match what the lookup said.
    WrongHost {
        /// What we expected (hex, first 8 bytes) or `"fingerprint"`.
        expected: String,
        /// What the host proved.
        got: String,
    },
}

impl ViewerError {
    /// A short one-line description for logs/UI.
    pub fn describe(&self) -> String {
        match self {
            ViewerError::Refused {
                code,
                attempts_left,
                lockout_s,
            } => describe_refusal(*code, *attempts_left, *lockout_s),
            ViewerError::Rejected => "the host denied the request (rejected)".to_owned(),
            ViewerError::VersionMismatch => "protocol version mismatch".to_owned(),
            ViewerError::Closed { code, reason } => {
                format!("the host closed the session (code {code}): {reason}")
            }
            ViewerError::Timeout => "the host did not respond (timeout)".to_owned(),
            ViewerError::Io(e) => format!("network error: {e}"),
            ViewerError::Protocol(e) => format!("unexpected protocol message: {e}"),
            ViewerError::WrongHost { expected, got } => {
                format!("host identity mismatch: expected {expected}, got {got}")
            }
        }
    }

    /// Process exit code: 0 ok, 2 refused/rejected, 3 offline/timeout, 1 other.
    pub fn exit_code(&self) -> i32 {
        match self {
            ViewerError::Refused { .. } | ViewerError::Rejected => 2,
            ViewerError::Timeout | ViewerError::Closed { .. } => 3,
            ViewerError::VersionMismatch | ViewerError::WrongHost { .. } => 1,
            ViewerError::Io(_) | ViewerError::Protocol(_) => 1,
        }
    }
}

impl std::fmt::Display for ViewerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl std::error::Error for ViewerError {}

fn describe_refusal(code: u8, attempts_left: u8, lockout_s: u16) -> String {
    match code {
        c if c == ErrorCode::AuthFailed.as_u8() => {
            if attempts_left == 0 {
                "auth_failed — wrong password, no attempts left".to_owned()
            } else {
                format!("auth_failed — wrong password, {attempts_left} attempts left")
            }
        }
        c if c == ErrorCode::Busy.as_u8() => "busy — the host is in another session".to_owned(),
        c if c == ErrorCode::RateLimited.as_u8() => {
            format!("rate_limited — try again in {lockout_s} s")
        }
        c if c == ErrorCode::Rejected.as_u8() => "rejected — denied by the host".to_owned(),
        c if c == ErrorCode::VersionMismatch.as_u8() => "version_mismatch".to_owned(),
        other => {
            format!("refused (code {other}, {attempts_left} attempts left, lockout {lockout_s} s)")
        }
    }
}

/// `ErrorCode` → viewer error for an `AUTH_FAILED` payload.
fn from_auth_failed(failed: AuthFailed) -> ViewerError {
    match failed.code {
        c if c == ErrorCode::Rejected.as_u8() => ViewerError::Rejected,
        c if c == ErrorCode::VersionMismatch.as_u8() => ViewerError::VersionMismatch,
        c if c == ErrorCode::AuthFailed.as_u8()
            && failed.attempts_left == 0
            && failed.lockout_s == 0 =>
        {
            // The host had no password configured: same visible result as a
            // refusal with zero attempts.
            ViewerError::Refused {
                code: c,
                attempts_left: 0,
                lockout_s: 0,
            }
        }
        c => ViewerError::Refused {
            code: c,
            attempts_left: failed.attempts_left,
            lockout_s: failed.lockout_s,
        },
    }
}

fn io_error(e: impl std::fmt::Display) -> ViewerError {
    ViewerError::Io(e.to_string())
}

fn protocol(e: impl std::fmt::Display) -> ViewerError {
    ViewerError::Protocol(e.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `SystemTime` as microseconds since the epoch (for `PING.ts_us`).
fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}

fn id_bytes(id_text: &str) -> [u8; 9] {
    let mut id = [0u8; 9];
    let bytes = id_text.as_bytes();
    let n = bytes.len().min(9);
    id[..n].copy_from_slice(&bytes[..n]);
    id
}

/// One raw frame in.
enum Frame {
    Some(Envelope, Vec<u8>),
    Timeout,
    Closed,
}

fn read_frame_timeout(stream: &mut TcpStream, timeout: Duration) -> Result<Frame, ViewerError> {
    // The budget bounds only the wait for a frame to START. Once the first
    // byte is in, the rest of the frame is read without a timeout: giving up
    // mid-frame would drop the bytes already consumed and leave the next read
    // starting inside a payload (symptom: "codec: bad envelope magic").
    stream
        .set_read_timeout(Some(timeout.max(Duration::from_millis(1))))
        .map_err(io_error)?;
    let mut first = [0u8; 1];
    let n = loop {
        match stream.read(&mut first) {
            Ok(n) => break n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Ok(Frame::Timeout);
            }
            Err(e) => return Err(ViewerError::Io(e.to_string())),
        }
    };
    if n == 0 {
        return Ok(Frame::Closed);
    }
    stream.set_read_timeout(None).map_err(io_error)?;
    match read_frame_after_first(stream, first[0]) {
        Ok((envelope, payload)) => Ok(Frame::Some(envelope, payload)),
        Err(e) => Err(viewer_error_from_transport(e)),
    }
}

fn viewer_error_from_transport(e: TransportError) -> ViewerError {
    ViewerError::Io(e.to_string())
}

/// Send a plaintext (pre-transport) frame.
fn send_plain(
    stream: &mut TcpStream,
    seq: &mut u32,
    msg_type: u16,
    payload: &[u8],
) -> Result<(), ViewerError> {
    *seq = seq.wrapping_add(1);
    let envelope = Envelope::new(msg_type, 0, *seq, payload.len() as u32);
    write_frame(stream, &envelope, payload).map_err(io_error)
}

/// Raw counters + the last frame the session assembled.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionStats {
    /// Whole frames assembled.
    pub frames: u64,
    /// Bytes of assembled frame payloads.
    pub bytes: u64,
    /// `VIDEO_FRAME` fragments received.
    pub fragments: u64,
    /// `VIDEO_FRAME` fragments the reassembler dropped (stale/evicted).
    pub dropped: u64,
    /// H.264 frames handed out.
    pub h264_frames: u64,
    /// H.264 IDR frames handed out.
    pub h264_keyframes: u64,
    /// JPEG frames handed out.
    pub jpeg_frames: u64,
    /// `KEYFRAME_REQUEST`s sent after a gap.
    pub keyframe_requests: u64,
}

/// An authenticated session with the host.
pub struct ViewerSession {
    stream: TcpStream,
    transport: Transport,
    seq: u32,
    session_id: u64,
    host_id: [u8; 9],
    host_pubkey: [u8; 32],
    display: (u16, u16),
    reasm: Reassembler,
    tracker: FeedbackTracker,
    /// Holds H.264 back after a gap until the next IDR (ADR-0009).
    gate: H264Gate,
    config: Option<VideoConfig>,
    displays: DisplayList,
    stats: SessionStats,
    ping_nonce: u64,
    ping_sent: Option<(u64, Instant)>,
    last_ping_at: Option<Instant>,
    last_feedback_at: Option<Instant>,
    rtt_last_ms: Option<u16>,
    rtt_samples_ms: VecDeque<u16>,
}

impl ViewerSession {
    /// Run the handshake on a connected stream. On `Ok` the session is
    /// authenticated; on `Err` the stream is dropped by the caller.
    ///
    /// `expected_host_pubkey` is the key the rendezvous `LOOKUP_OK` carried —
    /// pass `Some` from a real `connect()`, and the `AUTH_OK` key (and
    /// fingerprint) must match, or the session is refused (`WrongHost`).
    pub fn open(
        stream: TcpStream,
        identity: &DeviceIdentity,
        host_id: [u8; 9],
        password: &str,
        expected_host_pubkey: Option<[u8; 32]>,
        client_version: &str,
    ) -> Result<ViewerSession, ViewerError> {
        ViewerSession::open_with_caps(
            stream,
            identity,
            host_id,
            password,
            expected_host_pubkey,
            client_version,
            CLIENT_CAPS,
        )
    }

    /// [`ViewerSession::open`] announcing `caps` in `HELLO`; pass
    /// [`CLIENT_CAPS_H264`] to receive H.264 (the frames then carry
    /// `codec = 0` and are Annex-B access units).
    pub fn open_with_caps(
        stream: TcpStream,
        identity: &DeviceIdentity,
        host_id: [u8; 9],
        password: &str,
        expected_host_pubkey: Option<[u8; 32]>,
        client_version: &str,
        caps: u32,
    ) -> Result<ViewerSession, ViewerError> {
        let _ = stream.set_nodelay(true);
        let mut seq = 0u32;
        let viewer_id = id_bytes(&identity.device_id());

        // ---- HELLO (Noise message 1) -------------------------------------
        let mut handshake = Handshake::initiator(identity).map_err(protocol)?;
        let hello = Hello {
            proto_min: PROTOCOL_VERSION as u16,
            proto_max: PROTOCOL_VERSION as u16,
            viewer_id,
            viewer_pubkey: identity.public_key(),
            caps,
            client_version: client_version.to_owned(),
        };
        let hello_plain = Message::Hello(hello).encode_payload().map_err(protocol)?;
        let m1 = handshake.write(&hello_plain).map_err(protocol)?;
        let mut transcript = Transcript::new();
        transcript.push(&m1);
        let mut stream = stream;
        send_plain(&mut stream, &mut seq, msg_type::HELLO, &m1)?;

        // ---- AUTH_CHALLENGE (Noise message 2) ----------------------------
        let (envelope, payload) = match read_frame_timeout(&mut stream, HANDSHAKE_TIMEOUT)? {
            Frame::Some(envelope, payload) => (envelope, payload),
            Frame::Timeout => return Err(ViewerError::Timeout),
            Frame::Closed => {
                return Err(ViewerError::Closed {
                    code: 0,
                    reason: "the host closed the connection before answering HELLO".to_owned(),
                });
            }
        };
        match envelope.msg_type {
            msg_type::ERROR => {
                let err = Message::decode_payload(msg_type::ERROR, &payload).map_err(protocol)?;
                return Err(match err {
                    Message::Error(ErrorMsg { code, .. })
                        if code == ErrorCode::VersionMismatch.as_u8() =>
                    {
                        ViewerError::VersionMismatch
                    }
                    Message::Error(ErrorMsg { code, detail }) => {
                        ViewerError::Protocol(format!("host mengirim ERROR {code}: {detail}"))
                    }
                    _ => ViewerError::Protocol("unreadable ERROR message".to_owned()),
                });
            }
            msg_type::AUTH_FAILED => {
                // Pre-SPAKE2 refusal (busy / rate_limited / no password): a
                // plaintext frame (§4.2a).
                return Err(
                    match Message::decode_payload(msg_type::AUTH_FAILED, &payload)
                        .map_err(protocol)?
                    {
                        Message::AuthFailed(failed) => from_auth_failed(failed),
                        _ => ViewerError::Protocol("unreadable AUTH_FAILED message".to_owned()),
                    },
                );
            }
            msg_type::AUTH_CHALLENGE => {}
            other => {
                return Err(ViewerError::Protocol(format!(
                    "mengharapkan AUTH_CHALLENGE, dapat 0x{other:04x}"
                )));
            }
        }
        let m2 = payload;
        transcript.push(&m2);
        let challenge_plain = handshake.read(&m2).map_err(protocol)?;
        let (session_id, challenge) =
            match Message::decode_payload(msg_type::AUTH_CHALLENGE, &challenge_plain)
                .map_err(protocol)?
            {
                Message::AuthChallenge(c) => (c.session_id, c),
                Message::AuthFailed(failed) => return Err(from_auth_failed(failed)),
                _ => return Err(ViewerError::Protocol("unknown payload for m2".to_owned())),
            };

        // ---- AUTH_RESPONSE (Noise message 3) -----------------------------
        let (viewer_auth, msg_viewer) = ViewerAuth::start(password, &host_id, &viewer_id)
            .map_err(|e| ViewerError::Protocol(format!("spake2 start: {e}")))?;
        let session_key = viewer_auth
            .finish(&challenge.spake2_msg_host)
            .map_err(|e| ViewerError::Protocol(format!("spake2 finish: {e}")))?;
        let confirm_viewer = key_confirm(&session_key, &transcript);
        let response = Message::AuthResponse(AuthResponse {
            spake2_msg_viewer: msg_viewer,
            key_confirm_viewer: confirm_viewer,
        })
        .encode_payload()
        .map_err(protocol)?;
        let m3 = handshake.write(&response).map_err(protocol)?;
        send_plain(&mut stream, &mut seq, msg_type::AUTH_RESPONSE, &m3)?;
        let mut transport = handshake.finish().map_err(protocol)?;
        let mut transcript_full = transcript.clone();
        transcript_full.push(&m3);
        let expected_host_tag = key_confirm(&session_key, &transcript_full);

        // ---- wait for AUTH_OK (consent dialog may take up to 30 s) -------
        let deadline = Instant::now() + AUTH_OK_TIMEOUT;
        let auth_ok = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ViewerError::Timeout);
            }
            let (envelope, payload) = match read_frame_timeout(&mut stream, left)? {
                Frame::Some(envelope, payload) => (envelope, payload),
                Frame::Timeout => return Err(ViewerError::Timeout),
                Frame::Closed => {
                    return Err(ViewerError::Closed {
                        code: 0,
                        reason: "the host closed the connection before AUTH_OK".to_owned(),
                    });
                }
            };
            if !envelope.is_encrypted() {
                return Err(ViewerError::Protocol(
                    "pesan pasca-handshake tanpa enkripsi".to_owned(),
                ));
            }
            let plain = transport.decrypt(&payload).map_err(protocol)?;
            match Message::decode_payload(envelope.msg_type, &plain).map_err(protocol)? {
                Message::AuthOk(ok) => break ok,
                Message::ConsentRequest(_request) => {
                    log::info!("host meminta persetujuan pengguna (dialog 30 s)…");
                }
                Message::ConsentResponse(resp) => {
                    if resp.decision == decision::ACCEPTED {
                        log::info!("host menerima permintaan");
                    } else {
                        log::info!("host menolak permintaan");
                    }
                }
                Message::AuthFailed(failed) => return Err(from_auth_failed(failed)),
                Message::Error(ErrorMsg { code, detail }) => {
                    return Err(ViewerError::Protocol(format!(
                        "host ERROR {code}: {detail}"
                    )));
                }
                other => log::debug!("pesan tak dikenal sebelum AUTH_OK: {other:?}"),
            }
        };

        // ---- AUTH_OK checks ----------------------------------------------
        if !tags_match(&auth_ok.key_confirm_host, &expected_host_tag) {
            return Err(ViewerError::Protocol(
                "host key confirmation failed (password/SPAKE2 mismatch)".to_owned(),
            ));
        }
        if auth_ok.host_id != host_id {
            return Err(ViewerError::WrongHost {
                expected: String::from_utf8_lossy(&host_id).to_string(),
                got: String::from_utf8_lossy(&auth_ok.host_id).to_string(),
            });
        }
        let expected_fp = fingerprint(&auth_ok.host_pubkey);
        if expected_fp != challenge.host_fingerprint {
            return Err(ViewerError::WrongHost {
                expected: hex(&challenge.host_fingerprint),
                got: hex(&expected_fp),
            });
        }
        if let Some(expected) = expected_host_pubkey
            && auth_ok.host_pubkey != expected
        {
            return Err(ViewerError::WrongHost {
                expected: hex(&expected[..8]),
                got: hex(&auth_ok.host_pubkey[..8]),
            });
        }
        if challenge.auth_mode != auth_mode::PASSWORD_ONLY
            && challenge.auth_mode != auth_mode::PASSWORD_CONSENT
        {
            return Err(ViewerError::Protocol(
                "auth_mode is not supported by viewer v1".to_owned(),
            ));
        }

        Ok(ViewerSession {
            stream,
            transport,
            seq,
            session_id,
            host_id,
            host_pubkey: auth_ok.host_pubkey,
            display: (auth_ok.display_w, auth_ok.display_h),
            reasm: Reassembler::new(),
            tracker: FeedbackTracker::new(),
            gate: H264Gate::new(),
            config: None,
            displays: DisplayList::default(),
            stats: SessionStats::default(),
            ping_nonce: 0,
            ping_sent: None,
            last_ping_at: None,
            last_feedback_at: None,
            rtt_last_ms: None,
            rtt_samples_ms: VecDeque::with_capacity(256),
        })
    }

    /// The host's display size from `AUTH_OK`.
    pub fn display(&self) -> (u16, u16) {
        self.display
    }

    /// The host's displays and the one being shown (V-13). Empty until the host
    /// has sent its list; an older host never does.
    pub fn displays(&self) -> &DisplayList {
        &self.displays
    }

    /// The host's Ed25519 public key from `AUTH_OK`.
    pub fn host_pubkey(&self) -> [u8; 32] {
        self.host_pubkey
    }

    /// The host's 9-digit id.
    pub fn host_id(&self) -> [u8; 9] {
        self.host_id
    }

    /// `VIDEO_CONFIG` from the host, once it arrived.
    pub fn video_config(&self) -> Option<&VideoConfig> {
        self.config.as_ref()
    }

    /// Counters.
    pub fn stats(&self) -> SessionStats {
        self.stats
    }

    /// What the H.264 gate held back or asked for (ADR-0009).
    pub fn gate_stats(&self) -> GateStats {
        self.gate.stats()
    }

    /// Last measured round-trip time, milliseconds.
    pub fn rtt_last_ms(&self) -> Option<f64> {
        self.rtt_last_ms.map(f64::from)
    }

    /// 95th percentile of the RTT samples collected so far.
    pub fn rtt_p95_ms(&self) -> Option<f64> {
        if self.rtt_samples_ms.is_empty() {
            return None;
        }
        let mut sorted: Vec<u16> = self.rtt_samples_ms.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() as f64) * 0.95).ceil() as usize;
        let idx = idx.saturating_sub(1).min(sorted.len() - 1);
        Some(f64::from(sorted[idx]))
    }

    /// Send one sealed message.
    fn send_sealed(&mut self, msg_type: u16, payload: &[u8]) -> Result<(), ViewerError> {
        let sealed = self.transport.encrypt(payload).map_err(protocol)?;
        self.seq = self.seq.wrapping_add(1);
        let envelope = Envelope::new(msg_type, self.session_id, self.seq, sealed.len() as u32)
            .with_flags(FLAG_ENCRYPTED);
        write_frame(&mut self.stream, &envelope, &sealed).map_err(io_error)
    }

    /// Handle one inbound frame; returns a frame when it completed one.
    fn handle(
        &mut self,
        envelope: Envelope,
        payload: Vec<u8>,
    ) -> Result<Option<AssembledFrame>, ViewerError> {
        let plain = if envelope.is_encrypted() {
            self.transport.decrypt(&payload).map_err(protocol)?
        } else {
            return Err(ViewerError::Protocol(
                "unencrypted session message".to_owned(),
            ));
        };
        let message = Message::decode_payload(envelope.msg_type, &plain).map_err(protocol)?;
        match message {
            Message::VideoConfig(cfg) => {
                log::info!(
                    "VIDEO_CONFIG codec={} {}x{} fps={} bitrate={}k",
                    cfg.codec,
                    cfg.width,
                    cfg.height,
                    cfg.fps_target,
                    cfg.bitrate_kbps
                );
                self.config = Some(cfg);
                Ok(None)
            }
            Message::DisplayList(list) => {
                self.displays = list;
                Ok(None)
            }
            Message::VideoFrame(fragment) => {
                let now = Instant::now();
                self.stats.fragments += 1;
                self.tracker.on_fragment(fragment.frame_seq, now);
                if let Some(done) = self.reasm.push(&fragment, now) {
                    self.tracker.on_assembled(done.meta.frame_seq);
                    // ADR-0009: after a gap, H.264 waits for the next IDR.
                    let verdict = self.gate.on_frame(&done.meta, now);
                    if verdict.request_keyframe {
                        let ask = Message::KeyframeRequest(H264Gate::request())
                            .encode_payload()
                            .map_err(protocol)?;
                        self.send_sealed(msg_type::KEYFRAME_REQUEST, &ask)?;
                        self.stats.keyframe_requests += 1;
                    }
                    if !verdict.deliver {
                        return Ok(None);
                    }
                    self.stats.frames += 1;
                    self.stats.bytes += done.data.len() as u64;
                    if done.meta.codec == codec::H264 {
                        self.stats.h264_frames += 1;
                        if done.meta.keyframe {
                            self.stats.h264_keyframes += 1;
                        }
                    } else if done.meta.codec == codec::JPEG {
                        self.stats.jpeg_frames += 1;
                    }
                    Ok(Some(done))
                } else {
                    let dropped = self.reasm.stats().frames_evicted;
                    self.stats.dropped = dropped;
                    Ok(None)
                }
            }
            Message::Ping(ping) => {
                let pong = Message::Pong(Pong {
                    nonce: ping.nonce,
                    ts_us: ping.ts_us,
                })
                .encode_payload()
                .map_err(protocol)?;
                self.send_sealed(msg_type::PONG, &pong)?;
                Ok(None)
            }
            Message::Pong(pong) => {
                if let Some((nonce, sent_at)) = self.ping_sent
                    && nonce == pong.nonce
                {
                    let rtt = sent_at.elapsed();
                    let ms = rtt.as_secs_f64() * 1000.0;
                    self.rtt_last_ms = Some(ms.round().clamp(0.0, f64::from(u16::MAX)) as u16);
                    let rounded = ms.round().clamp(0.0, f64::from(u16::MAX)) as u16;
                    if self.rtt_samples_ms.len() == 256 {
                        self.rtt_samples_ms.pop_front();
                    }
                    self.rtt_samples_ms.push_back(rounded);
                    self.ping_sent = None;
                }
                Ok(None)
            }
            Message::Bye(bye) => Err(ViewerError::Closed {
                code: bye.code,
                reason: bye.reason_text,
            }),
            Message::Error(ErrorMsg { code, detail }) => Err(ViewerError::Protocol(format!(
                "host mengirim ERROR {code}: {detail}"
            ))),
            other => {
                log::debug!("pesan diabaikan: {:?}", std::mem::discriminant(&other));
                Ok(None)
            }
        }
    }

    /// Periodically send `PING` and `VIDEO_FEEDBACK`. Call it on every loop
    /// iteration; it does nothing until an interval has passed.
    pub fn tick(&mut self, now: Instant) -> Result<(), ViewerError> {
        let ping_due = self
            .last_ping_at
            .is_none_or(|at| now.duration_since(at) >= PING_INTERVAL);
        if ping_due && self.ping_sent.is_none() {
            self.ping_nonce = self.ping_nonce.wrapping_add(1);
            let ping = Message::Ping(Ping {
                nonce: self.ping_nonce,
                ts_us: now_us(),
            })
            .encode_payload()
            .map_err(protocol)?;
            self.send_sealed(msg_type::PING, &ping)?;
            self.ping_sent = Some((self.ping_nonce, now));
            self.last_ping_at = Some(now);
        }
        let feedback_due = self
            .last_feedback_at
            .is_none_or(|at| now.duration_since(at) >= FEEDBACK_INTERVAL);
        if feedback_due && self.config.is_some() {
            if let Some(feedback) = self.tracker.report(now, self.rtt_last_ms.unwrap_or(0)) {
                let payload = Message::VideoFeedback(feedback)
                    .encode_payload()
                    .map_err(protocol)?;
                self.send_sealed(msg_type::VIDEO_FEEDBACK, &payload)?;
            }
            self.last_feedback_at = Some(now);
        }
        Ok(())
    }

    /// Wait up to `wait` for the next whole frame. Returns it as soon as one is
    /// assembled; `Ok(None)` when the budget passed without one.
    pub fn next_frame(&mut self, wait: Duration) -> Result<Option<AssembledFrame>, ViewerError> {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            match read_frame_timeout(&mut self.stream, left)? {
                Frame::Timeout => return Ok(None),
                Frame::Closed => {
                    return Err(ViewerError::Closed {
                        code: 0,
                        reason: "host menutup koneksi".to_owned(),
                    });
                }
                Frame::Some(envelope, payload) => {
                    if let Some(frame) = self.handle(envelope, payload)? {
                        return Ok(Some(frame));
                    }
                }
            }
        }
    }

    /// Type text on the host (INPUT_TEXT). `enter` presses Enter at the end
    /// (flag bit1); flag bit0 means "type it", not paste.
    pub fn send_text(&mut self, text: &str, enter: bool) -> Result<(), ViewerError> {
        let message = Message::InputText(InputText {
            text: text.to_owned(),
            flags: 1 | (u8::from(enter) << 1),
        });
        let payload = message.encode_payload().map_err(protocol)?;
        self.send_sealed(msg_type::INPUT_TEXT, &payload)
    }

    /// Move the mouse to normalised coordinates (0..=65535 on each axis) and,
    /// with `click`, press and release the left button.
    pub fn send_click(&mut self, nx: u16, ny: u16, click: bool) -> Result<(), ViewerError> {
        self.send_move(nx, ny)?;
        if click {
            self.send_button(true)?;
            self.send_button(false)?;
        }
        Ok(())
    }

    /// Move the mouse to normalised coordinates (0..=65535) without pressing
    /// any button — the drag half of a touch gesture.
    pub fn send_move(&mut self, nx: u16, ny: u16) -> Result<(), ViewerError> {
        let mv = Message::InputMouse(InputMouse {
            kind: mouse_kind::MOVE_ABS,
            buttons: 0,
            x: i32::from(nx),
            y: i32::from(ny),
        });
        self.send_sealed(
            msg_type::INPUT_MOUSE,
            &mv.encode_payload().map_err(protocol)?,
        )
    }

    /// Move the pointer relatively by `dx`/`dy` host pixels (trackpad mode).
    pub fn send_move_rel(&mut self, dx: i32, dy: i32) -> Result<(), ViewerError> {
        let msg = Message::InputMouse(InputMouse {
            kind: mouse_kind::MOVE_REL,
            buttons: 0,
            x: dx,
            y: dy,
        });
        self.send_sealed(
            msg_type::INPUT_MOUSE,
            &msg.encode_payload().map_err(protocol)?,
        )
    }

    /// Wheel scroll: `vertical`/`horizontal` in multiples of 120.
    pub fn send_scroll(&mut self, vertical: i32, horizontal: i32) -> Result<(), ViewerError> {
        let msg = Message::InputMouse(InputMouse {
            kind: mouse_kind::SCROLL,
            buttons: 0,
            x: vertical,
            y: horizontal,
        });
        self.send_sealed(
            msg_type::INPUT_MOUSE,
            &msg.encode_payload().map_err(protocol)?,
        )
    }

    /// Press (`down`) or release the left mouse button. `BUTTON` carries the
    /// button state *after* the event: 1 = down, 0 = up.
    pub fn send_button(&mut self, down: bool) -> Result<(), ViewerError> {
        let ev = Message::InputMouse(InputMouse {
            kind: mouse_kind::BUTTON,
            buttons: u8::from(down),
            x: 0,
            y: 0,
        });
        self.send_sealed(
            msg_type::INPUT_MOUSE,
            &ev.encode_payload().map_err(protocol)?,
        )
    }

    /// Press (`down`) or release one key by HID usage id (page 0x07).
    ///
    /// `modifiers` is the modifier mask (bit0 Ctrl, bit1 Alt, bit2 Shift,
    /// bit3 Win) that the host applies while the key is held.
    pub fn send_key(
        &mut self,
        hid_usage: u16,
        modifiers: u8,
        down: bool,
    ) -> Result<(), ViewerError> {
        let msg = Message::InputKey(InputKey {
            hid_usage,
            modifiers,
            state: if down {
                key_state::PRESS
            } else {
                key_state::RELEASE
            },
            flags: 0,
        });
        self.send_sealed(
            msg_type::INPUT_KEY,
            &msg.encode_payload().map_err(protocol)?,
        )
    }

    /// One-shot chord (Ctrl+C, Alt+Tab): the modifiers are pressed only for
    /// that key and released with it (snapshot), leaving host state untouched.
    pub fn send_combo(&mut self, hid_usage: u16, modifiers: u8) -> Result<(), ViewerError> {
        let down = Message::InputKey(InputKey {
            hid_usage,
            modifiers,
            state: key_state::PRESS,
            flags: key_flag::SNAPSHOT,
        });
        let up = Message::InputKey(InputKey {
            hid_usage,
            modifiers: 0,
            state: key_state::RELEASE,
            flags: key_flag::SNAPSHOT,
        });
        self.send_sealed(
            msg_type::INPUT_KEY,
            &down.encode_payload().map_err(protocol)?,
        )?;
        self.send_sealed(msg_type::INPUT_KEY, &up.encode_payload().map_err(protocol)?)
    }

    /// Ask the host to ignore (`true`) or accept (`false`) input (V-11).
    /// The host applies it on receipt; no acknowledgement is sent back.
    pub fn send_view_only(&mut self, enabled: bool) -> Result<(), ViewerError> {
        let msg = Message::ViewOnly(ViewOnly {
            enabled: u8::from(enabled),
        });
        self.send_sealed(
            msg_type::VIEW_ONLY,
            &msg.encode_payload().map_err(protocol)?,
        )
    }

    /// Ask the host to stream at a smaller resolution / different quality
    /// (F2-12). `max_edge` is the longest edge in pixels (0 = native);
    /// `quality` is 25..=85 or 0 to keep the host's current setting.
    pub fn set_video_options(&mut self, max_edge: u16, quality: u8) -> Result<(), ViewerError> {
        let msg = Message::VideoOptions(VideoOptions { max_edge, quality });
        self.send_sealed(
            msg_type::VIDEO_OPTIONS,
            &msg.encode_payload().map_err(protocol)?,
        )
    }

    /// Ask the host to show display `index` of [`ViewerSession::displays`]. The
    /// answer is a new list. Absolute input is relative to the shown display.
    pub fn select_display(&mut self, index: u8) -> Result<(), ViewerError> {
        let msg = Message::DisplaySelect(DisplaySelect { index });
        self.send_sealed(
            msg_type::DISPLAY_SELECT,
            &msg.encode_payload().map_err(protocol)?,
        )
    }

    /// Ask the host for a keyframe now (`KEYFRAME_REQUEST{manual}`): what a
    /// client does after it had to restart its H.264 decoder (ADR-0009).
    pub fn request_keyframe(&mut self) -> Result<(), ViewerError> {
        let ask = Message::KeyframeRequest(deskmate_core::protocol::msg::KeyframeRequest {
            reason: deskmate_core::video::keyframe_reason::MANUAL,
        })
        .encode_payload()
        .map_err(protocol)?;
        self.send_sealed(msg_type::KEYFRAME_REQUEST, &ask)
    }

    /// Send `BYE` and half-close the stream (the host reads the BYE and closes).
    pub fn close(&mut self, code: u8, reason: &str) -> Result<(), ViewerError> {
        let bye = Message::Bye(Bye {
            code,
            reason_text: reason.to_owned(),
        })
        .encode_payload()
        .map_err(protocol)?;
        self.send_sealed(msg_type::BYE, &bye)?;
        let _ = self.stream.flush();
        let _ = self.stream.shutdown(Shutdown::Write);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame that consumes more than the caller's budget must be read to its
    /// end, not abandoned half-way: abandoning it dropped the bytes already
    /// consumed and the next read started inside a payload ("bad envelope
    /// magic"). Regression for the session dying after a few slow frames.
    #[test]
    fn a_slow_frame_is_not_abandoned_mid_frame() {
        use std::net::TcpListener;

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let sender = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let payload = vec![0xABu8; 64];
            let envelope = Envelope::new(0x0202, 7, 1, payload.len() as u32);
            let mut frame = envelope.encode().to_vec();
            frame.extend_from_slice(&payload);
            // Part of the frame, a stall well past the caller's 20 ms budget,
            // then the rest.
            s.write_all(&frame[..10]).unwrap();
            s.flush().unwrap();
            std::thread::sleep(Duration::from_millis(120));
            s.write_all(&frame[10..]).unwrap();
            s.flush().unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let mut client = TcpStream::connect(addr).unwrap();
        match read_frame_timeout(&mut client, Duration::from_millis(20)).unwrap() {
            Frame::Some(env, payload) => {
                assert_eq!(env.msg_type, 0x0202);
                assert_eq!(payload.len(), 64);
            }
            Frame::Timeout => panic!("frame was abandoned mid-frame"),
            Frame::Closed => panic!("stream closed unexpectedly"),
        }
        sender.join().unwrap();
    }

    #[test]
    fn refusal_descriptions_are_human_readable() {
        let wrong = describe_refusal(ErrorCode::AuthFailed.as_u8(), 4, 0);
        assert!(
            wrong.contains("auth_failed") && wrong.contains("4"),
            "{wrong}"
        );
        let busy = describe_refusal(ErrorCode::Busy.as_u8(), 0, 0);
        assert!(busy.contains("busy"), "{busy}");
        let limited = describe_refusal(ErrorCode::RateLimited.as_u8(), 0, 60);
        assert!(
            limited.contains("rate_limited") && limited.contains("60"),
            "{limited}"
        );
    }

    #[test]
    fn exit_codes_split_refusals_from_network_problems() {
        assert_eq!(
            ViewerError::Refused {
                code: 1,
                attempts_left: 0,
                lockout_s: 0
            }
            .exit_code(),
            2
        );
        assert_eq!(ViewerError::Rejected.exit_code(), 2);
        assert_eq!(ViewerError::Timeout.exit_code(), 3);
        assert_eq!(ViewerError::VersionMismatch.exit_code(), 1);
        assert_eq!(ViewerError::Protocol("x".into()).exit_code(), 1);
    }

    #[test]
    fn a_rejected_auth_failed_payload_maps_to_rejected() {
        let err = from_auth_failed(AuthFailed {
            code: ErrorCode::Rejected.as_u8(),
            attempts_left: 0,
            lockout_s: 0,
        });
        assert_eq!(err, ViewerError::Rejected);
    }

    #[test]
    fn ids_are_padded_to_nine_bytes() {
        assert_eq!(id_bytes("123456789"), *b"123456789");
        assert_eq!(id_bytes("123"), *b"123\0\0\0\0\0\0");
    }
}
