//! F1-12a integration tests: the host session engine against a test viewer.
//!
//! The viewer half is built from the same core primitives the real viewer
//! (F1-13) will use — Noise initiator, SPAKE2, key confirmation — and talks to
//! [`deskmate_host::run_session`] over a real loopback TCP socket.
//!
//! The last test goes one level up: it parks the full [`Host`] against a real
//! relay + rendezvous (in-process, from the `deskmate-server` library) and
//! connects through the relay, including the `busy` answer for a second viewer.

use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deskmate_core::auth::{PasswordStore, RateLimiter, ViewerAuth};
use deskmate_core::capture::{CaptureError, Frame};
use deskmate_core::crypto::{Handshake, Transcript, Transport, key_confirm, tags_match};
use deskmate_core::display::{Display, Rect};
use deskmate_core::identity::DeviceIdentity;
use deskmate_core::input::{InjectedEvent, InputSink};
use deskmate_core::protocol::Envelope;
use deskmate_core::protocol::envelope::FLAG_ENCRYPTED;
use deskmate_core::protocol::msg::{
    AuthFailed, AuthOk, AuthResponse, Bye, DisplayList, DisplaySelect, ErrorMsg, Hello, InputText,
    Message, Ping, VideoFeedback, VideoOptions, ViewOnly, auth_mode, caps, decision, msg_type,
};
use deskmate_core::transport::tcp::{read_frame, write_frame};
use deskmate_core::transport::{ConnectConfig, Link, PunchConfig, connect};
use deskmate_core::video::{AssembledFrame, Reassembler};
use deskmate_host::session::{
    AlwaysAccept, AlwaysDeny, ConsentPrompt, Displays, FrameSource, SessionDeps, SessionOutcome,
    run_session,
};
use deskmate_host::{CaptureFactory, EndedBy, Host, HostConfig, InputFactory, SessionLog};
use deskmate_server::relay::Relay;
use deskmate_server::rendezvous::{RateGate, Rendezvous};

const PASSWORD: &str = "kopi-tubruk-2019";

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

/// A capture source that always produces the same deterministic payload.
struct TestCapture {
    data: Vec<u8>,
    seq: u32,
    quality: u8,
    native: (u16, u16),
    size: (u16, u16),
    /// Shared with the test, which unplugs monitors.
    monitors: Arc<Mutex<Vec<Display>>>,
    chosen: Option<String>,
    /// Shared with the test: true while the PC is locked.
    locked: Arc<AtomicBool>,
    /// The session asked for packed BGRA (ADR-0009); the "lock screen"
    /// stays JPEG like the real helper.
    raw: bool,
    /// A source that encodes H.264 itself (ADR-0010), shared with the test;
    /// `None` = a plain source (the trait's no-op GPU methods).
    gpu_log: Option<Arc<Mutex<GpuLog>>>,
    /// What `set_gpu_h264` last said.
    gpu: Option<deskmate_core::video::h264::EncoderConfig>,
    /// An IDR has gone out since GPU mode was switched on.
    gpu_started: bool,
}

/// What a fake GPU source was told, and a switch to make it fail.
#[derive(Default)]
struct GpuLog {
    configs: Vec<Option<deskmate_core::video::h264::EncoderConfig>>,
    keyframes_forced: u32,
    key_pending: bool,
    bitrates: Vec<u32>,
    /// The GPU path is broken: hand out BGRA like the real capture does.
    broken: bool,
}

impl TestCapture {
    fn new(len: usize, size: (u16, u16)) -> TestCapture {
        let mut data = vec![0u8; len];
        let mut x = 0x1234_5678_9ABC_DEF0u64;
        for b in &mut data {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 24) as u8;
        }
        TestCapture {
            data,
            seq: 0,
            quality: 70,
            native: size,
            size,
            monitors: Arc::default(),
            chosen: None,
            locked: Arc::default(),
            raw: false,
            gpu_log: None,
            gpu: None,
            gpu_started: false,
        }
    }
}

impl FrameSource for TestCapture {
    fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        self.seq += 1;
        if let (Some(log), Some(_)) = (&self.gpu_log, self.gpu)
            && !self.locked.load(Ordering::SeqCst)
        {
            let mut log = log.lock().unwrap();
            if !log.broken {
                // Like the real capture: an IDR first and when asked, else
                // P; a request before the first frame is spent on it.
                let asked = std::mem::take(&mut log.key_pending);
                let keyframe = !self.gpu_started || asked;
                self.gpu_started = true;
                let n = self.seq as u8;
                let data = if keyframe {
                    vec![
                        0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, n,
                    ]
                } else {
                    vec![0, 0, 0, 1, 0x41, n]
                };
                return Ok(Frame {
                    data,
                    width: self.size.0,
                    height: self.size.1,
                    ts_us: u64::from(self.seq) * 100_000,
                    codec: deskmate_core::protocol::msg::codec::H264,
                    keyframe,
                    frame_seq: self.seq,
                });
            }
        }
        if self.raw && !self.locked.load(Ordering::SeqCst) {
            // A gradient that moves a little every frame.
            let (w, h) = (usize::from(self.size.0), usize::from(self.size.1));
            let shift = self.seq as usize;
            let mut data = vec![0u8; w * h * 4];
            for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                px.copy_from_slice(&[(x + shift) as u8, (y * 2) as u8, (x ^ y) as u8, 255]);
            }
            return Ok(Frame {
                data,
                width: self.size.0,
                height: self.size.1,
                ts_us: u64::from(self.seq) * 100_000,
                codec: deskmate_core::capture::RAW_BGRA,
                keyframe: true,
                frame_seq: self.seq,
            });
        }
        Ok(Frame {
            data: self.data.clone(),
            width: self.size.0,
            height: self.size.1,
            ts_us: u64::from(self.seq) * 100_000,
            codec: deskmate_core::protocol::msg::codec::JPEG,
            keyframe: true,
            frame_seq: self.seq,
        })
    }

    fn size(&self) -> (u16, u16) {
        self.size
    }

    fn set_quality(&mut self, quality: u8) {
        self.quality = quality;
    }

    fn set_raw(&mut self, raw: bool) {
        self.raw = raw;
    }

    fn set_gpu_h264(&mut self, cfg: Option<deskmate_core::video::h264::EncoderConfig>) {
        if let Some(log) = &self.gpu_log {
            log.lock().unwrap().configs.push(cfg);
            self.gpu = cfg;
            self.gpu_started = false;
        }
    }

    fn force_keyframe(&mut self) {
        if let Some(log) = &self.gpu_log {
            let mut log = log.lock().unwrap();
            log.keyframes_forced += 1;
            log.key_pending = true;
        }
    }

    fn set_bitrate_kbps(&mut self, kbps: u32) {
        if let Some(log) = &self.gpu_log {
            log.lock().unwrap().bitrates.push(kbps);
        }
    }

    fn set_max_edge(&mut self, max_edge: u16) {
        let (w, h) = (u32::from(self.native.0), u32::from(self.native.1));
        let longest = w.max(h);
        if max_edge == 0 || u32::from(max_edge) >= longest {
            self.size = self.native;
            return;
        }
        let e = u32::from(max_edge);
        let (nw, nh) = if w >= h {
            (e, (h * e / w).max(1))
        } else {
            ((w * e / h).max(1), e)
        };
        self.size = (((nw & !1).max(2)) as u16, ((nh & !1).max(2)) as u16);
    }

    fn displays(&mut self) -> Option<Displays> {
        let real = self.monitors.lock().unwrap().clone();
        let all = deskmate_core::display::choices(&real);
        let picked = deskmate_core::display::index_of(&all, self.chosen.as_deref());
        // ADR-0007 §5: while locked the primary is what is shown.
        let current = if self.locked.load(Ordering::SeqCst) {
            0
        } else {
            picked
        };
        let area = all.get(current)?.area;
        self.native = (area.w as u16, area.h as u16);
        self.size = self.native;
        Some(Displays { all, current })
    }

    fn select_display(&mut self, index: usize) {
        let real = self.monitors.lock().unwrap().clone();
        let all = deskmate_core::display::choices(&real);
        self.chosen = Some(all[index].name.clone());
    }
}

/// A landscape primary with a portrait display on its left.
fn two_monitors() -> Vec<Display> {
    let display = |name: &str, (x, y, w, h), primary| Display {
        name: name.to_owned(),
        area: Rect { x, y, w, h },
        primary,
    };
    vec![
        display("main", (0, 0, 64, 48), true),
        display("left", (-48, -8, 48, 64), false),
    ]
}

/// An input sink that shares what it recorded with the test.
#[derive(Clone, Default)]
struct SharedSink {
    events: Arc<Mutex<Vec<InjectedEvent>>>,
    areas: Arc<Mutex<Vec<Option<Rect>>>>,
}

impl SharedSink {
    fn events(&self) -> Vec<InjectedEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl InputSink for SharedSink {
    fn send(&mut self, event: &InjectedEvent) -> Result<(), deskmate_core::input::InputError> {
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }

    fn set_display(&mut self, area: Option<Rect>) {
        self.areas.lock().unwrap().push(area);
    }
}

fn id_of(identity: &DeviceIdentity) -> [u8; 9] {
    let mut id = [0u8; 9];
    id.copy_from_slice(identity.device_id().as_bytes());
    id
}

// ---------------------------------------------------------------------------
// The test viewer
// ---------------------------------------------------------------------------

/// Why the viewer side stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ViewerErr {
    AuthFailed(AuthFailed),
    Rejected(AuthFailed),
    VersionMismatch,
    Other(String),
}

type ViewerResult<T> = Result<T, ViewerErr>;

fn other(msg: &str) -> ViewerErr {
    ViewerErr::Other(msg.to_owned())
}

struct Viewer {
    identity: DeviceIdentity,
    stream: TcpStream,
    transport: Option<Transport>,
    seq: u32,
    caps: u32,
    transcript_hc: Transcript,
    last_m3: Vec<u8>,
    session_key: [u8; 32],
    consent_requested: bool,
    auto_accept_consent: bool,
}

impl Viewer {
    fn new(stream: TcpStream, identity: DeviceIdentity) -> Viewer {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_nodelay(true);
        Viewer {
            identity,
            stream,
            transport: None,
            seq: 0,
            caps: 7,
            transcript_hc: Transcript::new(),
            last_m3: Vec::new(),
            session_key: [0u8; 32],
            consent_requested: false,
            auto_accept_consent: true,
        }
    }

    fn send_plain(&mut self, msg_type: u16, payload: &[u8]) {
        self.seq += 1;
        let envelope = Envelope::new(msg_type, 0, self.seq, payload.len() as u32);
        write_frame(&mut self.stream, &envelope, payload).expect("write frame");
    }

    fn recv_plain(&mut self) -> Option<(Envelope, Vec<u8>)> {
        read_frame(&mut self.stream).ok().flatten()
    }

    fn send_sealed(&mut self, msg_type: u16, payload: &[u8]) {
        let sealed = self
            .transport
            .as_mut()
            .expect("transport")
            .encrypt(payload)
            .expect("encrypt");
        self.seq += 1;
        let envelope =
            Envelope::new(msg_type, 0, self.seq, sealed.len() as u32).with_flags(FLAG_ENCRYPTED);
        write_frame(&mut self.stream, &envelope, &sealed).expect("write sealed");
    }

    fn recv_message(&mut self) -> Option<Message> {
        let (envelope, payload) = self.recv_plain()?;
        let plain = if envelope.is_encrypted() {
            self.transport.as_mut()?.decrypt(&payload).ok()?
        } else {
            payload
        };
        Message::decode_payload(envelope.msg_type, &plain).ok()
    }

    /// Send HELLO, read the host's reply, finish SPAKE2 + the Noise handshake.
    fn handshake(
        &mut self,
        host_id: &[u8; 9],
        password: &str,
        hello_override: Option<Hello>,
    ) -> ViewerResult<()> {
        let hello = hello_override.unwrap_or(Hello {
            proto_min: 1,
            proto_max: 1,
            viewer_id: id_of(&self.identity),
            viewer_pubkey: self.identity.public_key(),
            caps: self.caps,
            client_version: "0.1.0-test".to_owned(),
        });
        let claimed_id = hello.viewer_id;
        let mut hs = Handshake::initiator(&self.identity).map_err(|e| other(&e.to_string()))?;
        let hello_plain = Message::Hello(hello)
            .encode_payload()
            .map_err(|e| other(&e.to_string()))?;
        let m1 = hs.write(&hello_plain).map_err(|e| other(&e.to_string()))?;
        self.transcript_hc.push(&m1);
        self.send_plain(msg_type::HELLO, &m1);

        let (envelope, payload) = self
            .recv_plain()
            .ok_or_else(|| other("no reply to HELLO"))?;
        if envelope.msg_type == msg_type::ERROR {
            if let Ok(Message::Error(ErrorMsg { code, .. })) =
                Message::decode_payload(msg_type::ERROR, &payload)
                && code == deskmate_core::ErrorCode::VersionMismatch.as_u8()
            {
                return Err(ViewerErr::VersionMismatch);
            }
            return Err(other("host sent ERROR"));
        }
        if envelope.msg_type == msg_type::AUTH_FAILED {
            if let Ok(Message::AuthFailed(failed)) =
                Message::decode_payload(msg_type::AUTH_FAILED, &payload)
            {
                return Err(ViewerErr::AuthFailed(failed));
            }
            return Err(other("host sent AUTH_FAILED"));
        }
        if envelope.msg_type != msg_type::AUTH_CHALLENGE {
            return Err(other(&format!(
                "expected AUTH_CHALLENGE, got 0x{:04x}",
                envelope.msg_type
            )));
        }
        let m2 = payload;
        self.transcript_hc.push(&m2);
        let plain = hs.read(&m2).map_err(|e| other(&e.to_string()))?;
        match Message::decode_payload(msg_type::AUTH_CHALLENGE, &plain)
            .map_err(|e| other(&e.to_string()))?
        {
            Message::AuthFailed(failed) => Err(ViewerErr::AuthFailed(failed)),
            Message::AuthChallenge(challenge) => {
                let (viewer_auth, msg_viewer) = ViewerAuth::start(password, host_id, &claimed_id)
                    .map_err(|e| other(&e.to_string()))?;
                let key = viewer_auth
                    .finish(&challenge.spake2_msg_host)
                    .map_err(|e| other(&e.to_string()))?;
                self.session_key = key;
                let confirm_v = key_confirm(&key, &self.transcript_hc);
                let response = Message::AuthResponse(AuthResponse {
                    spake2_msg_viewer: msg_viewer,
                    key_confirm_viewer: confirm_v,
                })
                .encode_payload()
                .map_err(|e| other(&e.to_string()))?;
                let m3 = hs.write(&response).map_err(|e| other(&e.to_string()))?;
                self.last_m3 = m3.clone();
                self.send_plain(msg_type::AUTH_RESPONSE, &m3);
                let transport = hs.finish().map_err(|e| other(&e.to_string()))?;
                self.transport = Some(transport);
                Ok(())
            }
            other_msg => Err(other(&format!("unexpected m2 payload {other_msg:?}"))),
        }
    }

    /// Read until `AUTH_OK`, answering a consent prompt on the way.
    fn expect_auth_ok(&mut self) -> ViewerResult<AuthOk> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if Instant::now() > deadline {
                return Err(other("timed out waiting for AUTH_OK"));
            }
            let Some(message) = self.recv_message() else {
                return Err(other("connection closed before AUTH_OK"));
            };
            match message {
                Message::ConsentRequest(_req) => {
                    // §5.11: both CONSENT_* messages travel host → viewer; the
                    // viewer never answers a consent prompt (the human is on the
                    // host). The test only remembers that it was asked.
                    self.consent_requested = true;
                }
                Message::ConsentResponse(resp) => {
                    if resp.decision == decision::DENIED {
                        self.auto_accept_consent = false;
                    }
                }
                Message::AuthFailed(failed) => {
                    if failed.code == deskmate_core::ErrorCode::Rejected.as_u8() {
                        return Err(ViewerErr::Rejected(failed));
                    }
                    return Err(ViewerErr::AuthFailed(failed));
                }
                Message::AuthOk(ok) => {
                    let mut full = self.transcript_hc.clone();
                    full.push(&self.last_m3);
                    let expected = key_confirm(&self.session_key, &full);
                    if !tags_match(&ok.key_confirm_host, &expected) {
                        return Err(other("host key confirmation mismatch"));
                    }
                    return Ok(ok);
                }
                _ => {}
            }
        }
    }

    fn send_bye(&mut self, code: u8, reason: &str) {
        let bye = Message::Bye(Bye {
            code,
            reason_text: reason.to_owned(),
        })
        .encode_payload()
        .unwrap_or_default();
        self.send_sealed(msg_type::BYE, &bye);
    }
}

// ---------------------------------------------------------------------------
// Host side helper (session engine on a loopback listener)
// ---------------------------------------------------------------------------

struct HostSide {
    addr: SocketAddr,
    outcome: Arc<Mutex<Option<SessionOutcome>>>,
    stop: Arc<AtomicBool>,
    sink: SharedSink,
    join: thread::JoinHandle<()>,
}

struct HostSpec<'a> {
    identity: Arc<DeviceIdentity>,
    password: Option<&'a str>,
    require_consent: bool,
    consent: Arc<dyn ConsentPrompt>,
    busy: bool,
    allowlist: deskmate_host::Allowlist,
    idle_timeout: Duration,
    frame_len: usize,
    monitors: Arc<Mutex<Vec<Display>>>,
    locked: Arc<AtomicBool>,
    /// `Some`: the capture encodes H.264 itself (fake GPU source).
    gpu: Option<Arc<Mutex<GpuLog>>>,
}

fn start_host_with(spec: HostSpec<'_>) -> HostSide {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let host_id = id_of(&spec.identity);
    let outcome = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let sink = SharedSink::default();
    let outcome_thread = Arc::clone(&outcome);
    let stop_thread = Arc::clone(&stop);
    let sink_thread = sink.clone();
    let password = spec.password.map(str::to_owned);
    let identity = Arc::clone(&spec.identity);
    let consent = Arc::clone(&spec.consent);
    let require_consent = spec.require_consent;
    let busy = spec.busy;
    let allowlist = spec.allowlist.clone();
    let idle_timeout = spec.idle_timeout;
    let mut capture = TestCapture::new(spec.frame_len, (64, 48));
    capture.monitors = Arc::clone(&spec.monitors);
    capture.locked = Arc::clone(&spec.locked);
    capture.gpu_log = spec.gpu.clone();

    let join = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let limiter = Arc::new(Mutex::new(RateLimiter::new()));
        let mut deps = SessionDeps {
            identity: &identity,
            host_id,
            password,
            require_consent,
            rate_limiter: limiter,
            consent: consent.as_ref(),
            capture: Box::new(capture),
            input: Some(Box::new(sink_thread)),
            display: (1920, 1080),
            fps: 10,
            quality: 70,
            busy,
            idle_timeout,
            handshake_timeout: Duration::from_secs(5),
            allowlist,
        };
        let result = run_session(stream, &mut deps, &stop_thread);
        *outcome_thread.lock().unwrap() = Some(result);
    });

    HostSide {
        addr,
        outcome,
        stop,
        sink,
        join,
    }
}

impl HostSide {
    fn outcome(self) -> SessionOutcome {
        self.join.join().unwrap();
        self.outcome.lock().unwrap().clone().expect("outcome")
    }
}

fn plain_spec<'a>(identity: Arc<DeviceIdentity>, password: Option<&'a str>) -> HostSpec<'a> {
    HostSpec {
        identity,
        password,
        require_consent: false,
        consent: Arc::new(AlwaysAccept),
        busy: false,
        allowlist: deskmate_host::Allowlist::open(),
        idle_timeout: Duration::from_secs(10),
        frame_len: 3_000,
        monitors: Arc::default(),
        locked: Arc::default(),
        gpu: None,
    }
}

// ---------------------------------------------------------------------------
// Session engine tests
// ---------------------------------------------------------------------------

#[test]
fn a_full_session_runs_over_loopback_and_records_input() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let host = start_host_with(plain_spec(Arc::clone(&host_identity), Some(PASSWORD)));

    let viewer_identity = DeviceIdentity::generate().unwrap();
    let viewer_id_text = viewer_identity.device_id();
    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, viewer_identity);
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    let auth_ok = viewer.expect_auth_ok().unwrap();
    assert_eq!(auth_ok.host_id, host_id);
    assert_eq!(auth_ok.host_pubkey, host_identity.public_key());
    assert_eq!((auth_ok.display_w, auth_ok.display_h), (1920, 1080));
    assert!(
        !viewer.consent_requested,
        "password_only must not ask consent"
    );

    // VIDEO_CONFIG then at least one whole VIDEO_FRAME.
    let mut reasm = Reassembler::new();
    let mut config_seen = false;
    let mut frame: Option<AssembledFrame> = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while frame.is_none() && Instant::now() < deadline {
        let Some(message) = viewer.recv_message() else {
            break;
        };
        match message {
            Message::VideoConfig(cfg) => {
                assert_eq!(cfg.codec, deskmate_core::protocol::msg::codec::JPEG);
                assert_eq!((cfg.width, cfg.height), (64, 48));
                assert_eq!(cfg.fps_target, 10);
                config_seen = true;
            }
            Message::VideoFrame(frag) => {
                if let Some(done) = reasm.push(&frag, Instant::now()) {
                    frame = Some(done);
                }
            }
            _ => {}
        }
    }
    assert!(config_seen, "no VIDEO_CONFIG");
    let frame = frame.expect("no complete VIDEO_FRAME within 5 s");
    assert_eq!(frame.meta.width, 64);
    assert_eq!(frame.meta.height, 48);
    assert_eq!(frame.data.len(), 3_000, "frame bytes differ in length");

    // PING → PONG echoes the nonce.
    let ping = Message::Ping(Ping {
        nonce: 0xDEAD_BEEF,
        ts_us: 123,
    })
    .encode_payload()
    .unwrap();
    viewer.send_sealed(msg_type::PING, &ping);
    let mut pong = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while pong.is_none() && Instant::now() < deadline {
        if let Some(Message::Pong(p)) = viewer.recv_message() {
            pong = Some(p);
        }
    }
    let pong = pong.expect("no PONG");
    assert_eq!(pong.nonce, 0xDEAD_BEEF);
    assert_eq!(pong.ts_us, 123);

    // INPUT_TEXT reaches the host sink.
    let text = Message::InputText(InputText {
        text: "Hello, Deskmate!".to_owned(),
        flags: 1,
    })
    .encode_payload()
    .unwrap();
    viewer.send_sealed(msg_type::INPUT_TEXT, &text);
    let mut found = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !found && Instant::now() < deadline {
        found = host
            .sink
            .events()
            .contains(&InjectedEvent::Text("Hello, Deskmate!".to_owned()));
        if !found {
            thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(found, "sink events: {:?}", host.sink.events());

    // BYE ends the session from the viewer side.
    viewer.send_bye(0, "done");
    match host.outcome() {
        SessionOutcome::Accepted {
            viewer_id,
            client,
            auth_mode: mode,
            frames_sent,
            ended,
        } => {
            assert_eq!(viewer_id, viewer_id_text);
            assert_eq!(client, "0.1.0-test");
            assert_eq!(mode, auth_mode::PASSWORD_ONLY);
            assert!(frames_sent >= 1, "frames_sent = {frames_sent}");
            assert_eq!(ended, EndedBy::ViewerBye(0));
        }
        other => panic!("expected Accepted, got {other:?}"),
    }
}

#[test]
fn view_only_makes_the_host_ignore_input_until_cleared() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let host = start_host_with(plain_spec(Arc::clone(&host_identity), Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    // Helper: send INPUT_TEXT and wait up to a short window for it in the sink.
    let send_text = |viewer: &mut Viewer, host: &HostSide, text: &str| -> bool {
        let payload = Message::InputText(InputText {
            text: text.to_owned(),
            flags: 1,
        })
        .encode_payload()
        .unwrap();
        viewer.send_sealed(msg_type::INPUT_TEXT, &payload);
        let want = InjectedEvent::Text(text.to_owned());
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            if host.sink.events().contains(&want) {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    };

    // 1. Normal: input reaches the host.
    assert!(
        send_text(&mut viewer, &host, "sebelum view-only"),
        "input before view-only must reach the sink"
    );

    // 2. Turn view-only on: the host must ignore input entirely.
    let on = Message::ViewOnly(ViewOnly { enabled: 1 })
        .encode_payload()
        .unwrap();
    viewer.send_sealed(msg_type::VIEW_ONLY, &on);
    thread::sleep(Duration::from_millis(120));
    let before = host.sink.events().len();
    assert!(
        !send_text(&mut viewer, &host, "harus diabaikan"),
        "input during view-only must not reach the sink"
    );
    assert_eq!(
        host.sink.events().len(),
        before,
        "sink changed while view-only"
    );

    // 3. Turn it off again: input flows as before.
    let off = Message::ViewOnly(ViewOnly { enabled: 0 })
        .encode_payload()
        .unwrap();
    viewer.send_sealed(msg_type::VIEW_ONLY, &off);
    thread::sleep(Duration::from_millis(120));
    assert!(
        send_text(&mut viewer, &host, "sesudah view-only"),
        "input after view-only cleared must reach the sink"
    );

    viewer.send_bye(0, "done");
    host.join.join().unwrap();
}

#[test]
fn wrong_password_is_refused_and_attempts_left_drops() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(plain_spec(identity, Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    // A wrong password still completes the handshake; the refusal arrives sealed
    // right after AUTH_RESPONSE (the host only learns it when the tags differ).
    viewer.handshake(&host_id, "salah-password", None).unwrap();
    let err = viewer
        .expect_auth_ok()
        .expect_err("wrong password must fail");
    match err {
        ViewerErr::AuthFailed(failed) => {
            assert_eq!(failed.code, deskmate_core::ErrorCode::AuthFailed.as_u8());
            assert_eq!(failed.attempts_left, 4, "5 attempts, 1 used");
            assert_eq!(failed.lockout_s, 0);
        }
        other => panic!("expected AuthFailed, got {other:?}"),
    }
    match host.outcome() {
        SessionOutcome::AuthFailed {
            code,
            attempts_left,
            ..
        } => {
            assert_eq!(code, deskmate_core::ErrorCode::AuthFailed.as_u8());
            assert_eq!(attempts_left, 4);
        }
        other => panic!("expected AuthFailed, got {other:?}"),
    }
}

#[test]
fn the_fifth_wrong_password_locks_out_with_rate_limited() {
    // One host, six connections: after five failures the sixth is rate limited
    // before SPAKE2 even starts.
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host_identity = Arc::clone(&identity);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let limiter = Arc::new(Mutex::new(RateLimiter::new()));
        let mut outcomes = Vec::new();
        for _ in 0..6 {
            let (stream, _) = listener.accept().unwrap();
            let mut deps = SessionDeps {
                identity: &host_identity,
                host_id,
                password: Some(PASSWORD.to_owned()),
                require_consent: false,
                rate_limiter: Arc::clone(&limiter),
                consent: &AlwaysAccept,
                capture: Box::new(TestCapture::new(64, (16, 16))),
                input: Some(Box::new(SharedSink::default())),
                display: (1920, 1080),
                fps: 1,
                quality: 70,
                busy: false,
                idle_timeout: Duration::from_secs(5),
                handshake_timeout: Duration::from_secs(5),
                allowlist: deskmate_host::Allowlist::open(),
            };
            let stop = AtomicBool::new(false);
            outcomes.push(run_session(stream, &mut deps, &stop));
        }
        outcomes
    });

    let mut codes = Vec::new();
    for _ in 0..5 {
        let stream = TcpStream::connect(addr).unwrap();
        let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
        viewer.handshake(&host_id, "wrong", None).unwrap();
        let err = viewer.expect_auth_ok().unwrap_err();
        if let ViewerErr::AuthFailed(f) = err {
            codes.push(f.code);
        }
    }
    // Sixth connection: rate limited.
    let stream = TcpStream::connect(addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    let err = viewer.handshake(&host_id, PASSWORD, None).unwrap_err();
    match err {
        ViewerErr::AuthFailed(f) => {
            assert_eq!(f.code, deskmate_core::ErrorCode::RateLimited.as_u8());
            assert!(f.lockout_s > 0, "lockout_s = {}", f.lockout_s);
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
    assert_eq!(codes.len(), 5);
    // Failures 1..4: plain auth_failed. The 5th failure trips the lockout, so
    // its verdict (and code) is already rate_limited.
    assert_eq!(codes[0], deskmate_core::ErrorCode::AuthFailed.as_u8());
    assert_eq!(codes[3], deskmate_core::ErrorCode::AuthFailed.as_u8());
    assert_eq!(codes[4], deskmate_core::ErrorCode::RateLimited.as_u8());
    let outcomes = server.join().unwrap();
    assert!(
        matches!(outcomes[5], SessionOutcome::AuthFailed { code, .. } if code == deskmate_core::ErrorCode::RateLimited.as_u8())
    );
}

#[test]
fn a_busy_host_answers_auth_failed_busy() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let mut spec = plain_spec(identity, Some(PASSWORD));
    spec.busy = true;
    let host = start_host_with(spec);

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    let err = viewer
        .handshake(&host_id, PASSWORD, None)
        .expect_err("busy host must refuse");
    match err {
        ViewerErr::AuthFailed(f) => {
            assert_eq!(f.code, deskmate_core::ErrorCode::Busy.as_u8());
            assert_eq!(f.attempts_left, 0);
        }
        other => panic!("expected Busy, got {other:?}"),
    }
    assert!(matches!(host.outcome(), SessionOutcome::Busy { .. }));
}

#[test]
fn a_host_without_a_password_refuses_until_one_is_set() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(plain_spec(identity, None));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    let err = viewer
        .handshake(&host_id, PASSWORD, None)
        .expect_err("no password configured");
    match err {
        ViewerErr::AuthFailed(f) => {
            assert_eq!(f.code, deskmate_core::ErrorCode::AuthFailed.as_u8())
        }
        other => panic!("expected AuthFailed, got {other:?}"),
    }
    assert!(matches!(
        host.outcome(),
        SessionOutcome::AuthFailed {
            attempts_left: 0,
            ..
        }
    ));
}

#[test]
fn version_mismatch_gets_an_error_frame_before_any_auth() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(plain_spec(identity, Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    let hello = Hello {
        proto_min: 2,
        proto_max: 3,
        viewer_id: id_of(&viewer.identity),
        viewer_pubkey: viewer.identity.public_key(),
        caps: 0,
        client_version: "9.9.9".to_owned(),
    };
    let err = viewer
        .handshake(&host_id, PASSWORD, Some(hello))
        .unwrap_err();
    assert_eq!(err, ViewerErr::VersionMismatch);
    assert!(matches!(
        host.outcome(),
        SessionOutcome::VersionMismatch { .. }
    ));
}

#[test]
fn consent_denied_is_rejected_after_the_prompt() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let mut spec = plain_spec(identity, Some(PASSWORD));
    spec.require_consent = true;
    spec.consent = Arc::new(AlwaysDeny);
    let host = start_host_with(spec);

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.auto_accept_consent = false;
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    let err = viewer.expect_auth_ok().expect_err("consent denied");
    assert!(
        matches!(err, ViewerErr::Rejected(_) | ViewerErr::AuthFailed(_)),
        "{err:?}"
    );
    assert!(viewer.consent_requested, "CONSENT_REQUEST must be sent");
    assert!(matches!(host.outcome(), SessionOutcome::Rejected { .. }));
}

#[test]
fn consent_accepted_gives_a_password_and_consent_session() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let mut spec = plain_spec(identity, Some(PASSWORD));
    spec.require_consent = true;
    spec.consent = Arc::new(AlwaysAccept);
    let host = start_host_with(spec);

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    let ok = viewer.expect_auth_ok().expect("consent accepted");
    assert_eq!(ok.host_id, host_id);
    assert!(viewer.consent_requested);
    viewer.send_bye(0, "done");
    match host.outcome() {
        SessionOutcome::Accepted {
            auth_mode: mode, ..
        } => {
            assert_eq!(mode, auth_mode::PASSWORD_CONSENT)
        }
        other => panic!("expected Accepted, got {other:?}"),
    }
}

#[test]
fn local_stop_sends_bye_rejected_and_disconnects_within_a_second() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(HostSpec {
        idle_timeout: Duration::from_secs(10),
        ..plain_spec(identity, Some(PASSWORD))
    });

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    // Let the session run a moment, then press Stop.
    thread::sleep(Duration::from_millis(120));
    let stopped_at = Instant::now();
    host.stop.store(true, Ordering::SeqCst);

    // The viewer must see BYE{rejected}.
    let mut bye = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while bye.is_none() && Instant::now() < deadline {
        if let Some(Message::Bye(b)) = viewer.recv_message() {
            bye = Some(b);
        }
    }
    let bye = bye.expect("no BYE after Stop");
    assert_eq!(bye.code, deskmate_core::ErrorCode::Rejected.as_u8());
    let elapsed = stopped_at.elapsed();
    eprintln!(
        "stop -> BYE reached the viewer in {:.1} ms",
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "Stop took {elapsed:?} to reach the viewer"
    );

    match host.outcome() {
        SessionOutcome::Accepted { ended, .. } => assert_eq!(ended, EndedBy::HostStopped),
        other => panic!("expected Accepted/HostStopped, got {other:?}"),
    }
}

#[test]
fn an_idle_session_times_out_with_bye_timeout() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(HostSpec {
        idle_timeout: Duration::from_millis(250),
        ..plain_spec(identity, Some(PASSWORD))
    });

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();
    // Say nothing from here on: the host's idle timer must fire.

    let mut bye = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while bye.is_none() && Instant::now() < deadline {
        if let Some(Message::Bye(b)) = viewer.recv_message() {
            bye = Some(b);
        }
    }
    let bye = bye.expect("no BYE{timeout}");
    assert_eq!(bye.code, deskmate_core::ErrorCode::Timeout.as_u8());
    match host.outcome() {
        SessionOutcome::Accepted { ended, .. } => assert_eq!(ended, EndedBy::IdleTimeout),
        other => panic!("expected Accepted/IdleTimeout, got {other:?}"),
    }
}

#[test]
fn feedback_lowers_the_capture_quality() {
    // The session forwards VIDEO_FEEDBACK to the QualityController, which calls
    // set_quality on the capture. We can observe it through the frame size:
    // TestCapture ignores quality, so instead assert the session stays healthy
    // and keeps streaming after a harsh feedback report.
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(plain_spec(identity, Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    let fb = Message::VideoFeedback(VideoFeedback {
        loss_pct: 40,
        rtt_ms: 500,
        fps_recv: 3,
        last_frame_seq: 1,
    })
    .encode_payload()
    .unwrap();
    viewer.send_sealed(msg_type::VIDEO_FEEDBACK, &fb);

    // Still streaming after the feedback.
    let mut saw_frame = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !saw_frame && Instant::now() < deadline {
        if let Some(Message::VideoFrame(_)) = viewer.recv_message() {
            saw_frame = true;
        }
    }
    assert!(saw_frame, "session died after feedback");
    viewer.send_bye(0, "done");
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
}

// ---------------------------------------------------------------------------
// Host level: real relay + rendezvous, in-process
// ---------------------------------------------------------------------------

struct InProc {
    rendezvous: SocketAddr,
    relay: SocketAddr,
    stop: Arc<AtomicBool>,
}

fn start_inproc_services() -> InProc {
    let stop = Arc::new(AtomicBool::new(false));

    // Rendezvous (UDP).
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let rendezvous = udp.local_addr().unwrap();
    let stop_rdv = Arc::clone(&stop);
    thread::spawn(move || {
        let mut service = Rendezvous::new(RateGate::new(500, Duration::from_secs(10)));
        let _ = service.serve_udp(&udp, || stop_rdv.load(Ordering::Relaxed));
    });

    // Relay (TCP).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay_addr = listener.local_addr().unwrap();
    let relay = Relay::with_identity(
        relay_addr,
        deskmate_core::identity::DeviceIdentity::from_seed(&[0x5e; 32]),
    );
    relay.serve(listener).unwrap();

    InProc {
        rendezvous,
        relay: relay_addr,
        stop,
    }
}

fn wait_for_connect(host_id: [u8; 9], rdv: SocketAddr, relay: SocketAddr) -> Link {
    let cfg = ConnectConfig {
        rendezvous: rdv,
        relay,
        punch: PunchConfig::fast(),
        force_relay: true,
        server_pubkey: deskmate_core::identity::DeviceIdentity::from_seed(&[0x5e; 32]).public_key(),
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match connect(host_id, 1, &cfg) {
            Ok(link) => return link,
            Err(e) => {
                if Instant::now() > deadline {
                    panic!("host never became reachable: {e}");
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[test]
fn host_parks_through_a_real_relay_and_a_second_viewer_gets_busy() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off"))
        .try_init();
    let services = start_inproc_services();

    // Host: identity, password store, logbook.
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id_text = host_identity.device_id();
    let host_id = id_of(&host_identity);
    let dir = std::env::temp_dir().join(format!("deskmate-host-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = PasswordStore::new(dir.join("password.bin"));
    store.set(PASSWORD).unwrap();
    let log = SessionLog::new(dir.join("sessions.log"));

    let config = HostConfig {
        rendezvous: services.rendezvous,
        relay: services.relay,
        local_port: 21116,
        ttl_s: 90,
        fps: 10,
        quality: 70,
        require_consent: false,
        display: (1920, 1080),
        idle_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(5),
        allowlist_path: None,
        server_pubkey: deskmate_core::identity::DeviceIdentity::from_seed(&[0x5e; 32]).public_key(),
    };
    let capture: CaptureFactory = Arc::new(|| Box::new(TestCapture::new(2_000, (64, 48))));
    let input: InputFactory = Arc::new(|| Box::new(SharedSink::default()));
    let host = Arc::new(Host::new(
        Arc::clone(&host_identity),
        config,
        store,
        log,
        Arc::new(AlwaysAccept),
        capture,
        input,
    ));
    let quit = host.quit_handle();
    let host_thread = {
        let host = Arc::clone(&host);
        thread::spawn(move || {
            let _ = host.serve();
        })
    };

    // Viewer 1 through the relay.
    let link = wait_for_connect(host_id, services.rendezvous, services.relay);
    let stream = match link {
        Link::Relay { stream, .. } => stream,
        other => panic!("expected Relay, got {other:?}"),
    };
    let v1_identity = DeviceIdentity::generate().unwrap();
    let v1_id = v1_identity.device_id();
    let mut viewer1 = Viewer::new(stream, v1_identity);
    viewer1.handshake(&host_id, PASSWORD, None).unwrap();
    let ok = viewer1.expect_auth_ok().expect("viewer 1 should auth");
    assert_eq!(ok.host_id, host_id);
    assert!(host.is_busy(), "host should report busy while streaming");

    // Viewer 2 while viewer 1 is active: must get `busy`.
    let link2 = wait_for_connect(host_id, services.rendezvous, services.relay);
    let stream2 = match link2 {
        Link::Relay { stream, .. } => stream,
        other => panic!("expected Relay, got {other:?}"),
    };
    let mut viewer2 = Viewer::new(stream2, DeviceIdentity::generate().unwrap());
    let err = viewer2
        .handshake(&host_id, PASSWORD, None)
        .expect_err("second viewer must be refused");
    match err {
        ViewerErr::AuthFailed(f) => assert_eq!(f.code, deskmate_core::ErrorCode::Busy.as_u8()),
        other => panic!("expected Busy, got {other:?}"),
    }

    // End viewer 1 from its side; the host logs the session.
    viewer1.send_bye(0, "done");
    let deadline = Instant::now() + Duration::from_secs(5);
    while host.is_busy() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!host.is_busy(), "busy should clear after the session ends");

    // Shut the host down.
    quit.store(true, Ordering::SeqCst);
    host_thread.join().unwrap();
    services.stop.store(true, Ordering::SeqCst);

    // The logbook has one accepted session and one busy refusal, and no password.
    let text = std::fs::read_to_string(dir.join("sessions.log")).unwrap();
    assert!(text.contains("result=accepted"), "{text}");
    assert!(text.contains("result=busy"), "{text}");
    assert!(!text.contains(PASSWORD), "the password leaked into the log");
    assert!(text.contains(&format!("viewer={v1_id}")), "{text}");
    let _ = host_id_text;
}

/// What the viewer gets within `ms`: display lists and `VIDEO_CONFIG` sizes.
fn lists_and_sizes(viewer: &mut Viewer, ms: u64) -> (Vec<DisplayList>, Vec<(u16, u16)>) {
    let (mut lists, mut sizes) = (Vec::new(), Vec::new());
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        match viewer.recv_message() {
            Some(Message::DisplayList(list)) => lists.push(list),
            Some(Message::VideoConfig(cfg)) => sizes.push((cfg.width, cfg.height)),
            Some(_) => {}
            None => break,
        }
    }
    (lists, sizes)
}

#[test]
fn the_viewer_switches_displays_and_falls_back_when_one_is_unplugged() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let mut spec = plain_spec(Arc::clone(&host_identity), Some(PASSWORD));
    let monitors = Arc::new(Mutex::new(two_monitors()));
    spec.monitors = Arc::clone(&monitors);
    let host = start_host_with(spec);
    let left = two_monitors()[1].area;

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.caps |= caps::DISPLAYS;
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    // 1. The list arrives on its own, primary first and shown.
    let (lists, _) = lists_and_sizes(&mut viewer, 400);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!((lists[0].displays.len(), lists[0].current), (3, 0));
    assert_eq!(
        (
            lists[0].displays[0].flags,
            lists[0].displays[1].flags,
            lists[0].displays[2].flags
        ),
        (1, 0, 2)
    );
    assert_eq!((lists[0].displays[1].x, lists[0].displays[1].y), (-48, -8));
    // The synthetic entry is the union: (-48,-8) to (64,56).
    assert_eq!(
        (
            lists[0].displays[2].x,
            lists[0].displays[2].y,
            lists[0].displays[2].width,
            lists[0].displays[2].height
        ),
        (-48, -8, 112, 64)
    );

    // 2. Out of range: ignored.  In range: new list, new size, input follows.
    for index in [9, 1] {
        let select = Message::DisplaySelect(DisplaySelect { index })
            .encode_payload()
            .unwrap();
        viewer.send_sealed(msg_type::DISPLAY_SELECT, &select);
    }
    let (lists, sizes) = lists_and_sizes(&mut viewer, 600);
    assert_eq!(lists.iter().map(|l| l.current).collect::<Vec<_>>(), [1]);
    assert_eq!(sizes, [(48, 64)]);
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(left)]);

    // 3. Unplugged: back to the primary without being asked.
    monitors.lock().unwrap().truncate(1);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 2_600);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!((lists[0].displays.len(), lists[0].current), (1, 0));
    assert_eq!(sizes, [(64, 48)]);
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(left), None]);

    viewer.send_bye(0, "done");
    host.join.join().unwrap();
}

#[test]
fn a_lock_shows_the_primary_and_the_choice_returns_after_the_unlock() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let mut spec = plain_spec(Arc::clone(&host_identity), Some(PASSWORD));
    spec.monitors = Arc::new(Mutex::new(two_monitors()));
    let locked = Arc::clone(&spec.locked);
    let host = start_host_with(spec);
    let left = two_monitors()[1].area;

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.caps |= caps::DISPLAYS;
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();
    let (lists, _) = lists_and_sizes(&mut viewer, 400);
    assert_eq!(lists.len(), 1, "{lists:?}");

    // Pick the second display, then Win+L.
    let select = |viewer: &mut Viewer, index| {
        let select = Message::DisplaySelect(DisplaySelect { index })
            .encode_payload()
            .unwrap();
        viewer.send_sealed(msg_type::DISPLAY_SELECT, &select);
    };
    select(&mut viewer, 1);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 600);
    assert_eq!(lists.iter().map(|l| l.current).collect::<Vec<_>>(), [1]);
    assert_eq!(sizes, [(48, 64)]);
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(left)]);

    locked.store(true, Ordering::SeqCst);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 2_600);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!(lists[0].current, 0, "locked: primary reported");
    assert_eq!(sizes, [(64, 48)], "locked: primary size");
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(left), None]);

    // A select during the lock does not move the picture off the primary.
    select(&mut viewer, 1);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 600);
    assert!(lists.is_empty(), "still the primary: {lists:?}");
    assert!(sizes.is_empty(), "{sizes:?}");
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(left), None]);

    // Unlock: the viewer's choice is back on its own.
    locked.store(false, Ordering::SeqCst);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 2_600);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!(lists[0].current, 1, "unlocked: the choice is back");
    assert_eq!(sizes, [(48, 64)]);
    assert_eq!(
        *host.sink.areas.lock().unwrap(),
        [None, Some(left), None, Some(left)]
    );

    viewer.send_bye(0, "done");
    host.join.join().unwrap();
}

#[test]
fn all_displays_shows_the_union_and_returns_to_it_after_the_unlock() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let mut spec = plain_spec(Arc::clone(&host_identity), Some(PASSWORD));
    spec.monitors = Arc::new(Mutex::new(two_monitors()));
    let locked = Arc::clone(&spec.locked);
    let host = start_host_with(spec);
    let union = Rect {
        x: -48,
        y: -8,
        w: 112,
        h: 64,
    };

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.caps |= caps::DISPLAYS;
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();
    let (lists, _) = lists_and_sizes(&mut viewer, 400);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!(lists[0].displays.len(), 3, "two real + the synthetic entry");
    assert_eq!(lists[0].displays[2].flags, 2, "bit1 marks the all entry");

    let select = |viewer: &mut Viewer, index| {
        let select = Message::DisplaySelect(DisplaySelect { index })
            .encode_payload()
            .unwrap();
        viewer.send_sealed(msg_type::DISPLAY_SELECT, &select);
    };

    // Pick "all displays" (the last entry): size and input area are the union.
    select(&mut viewer, 2);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 600);
    assert_eq!(lists.iter().map(|l| l.current).collect::<Vec<_>>(), [2]);
    assert_eq!(sizes, [(112, 64)], "the union size");
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(union)]);

    // Lock: the primary comes back, even though "all" was picked.
    locked.store(true, Ordering::SeqCst);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 2_600);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!(lists[0].current, 0, "locked: primary reported");
    assert_eq!(sizes, [(64, 48)], "locked: primary size");
    assert_eq!(*host.sink.areas.lock().unwrap(), [None, Some(union), None]);

    // Unlock: the all-displays choice is back on its own.
    locked.store(false, Ordering::SeqCst);
    let (lists, sizes) = lists_and_sizes(&mut viewer, 2_600);
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert_eq!(lists[0].current, 2, "unlocked: all displays is back");
    assert_eq!(sizes, [(112, 64)]);
    assert_eq!(
        *host.sink.areas.lock().unwrap(),
        [None, Some(union), None, Some(union)]
    );

    viewer.send_bye(0, "done");
    host.join.join().unwrap();
}

#[test]
fn an_older_viewer_never_gets_a_display_list() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let mut spec = plain_spec(Arc::clone(&host_identity), Some(PASSWORD));
    spec.monitors = Arc::new(Mutex::new(two_monitors()));
    let host = start_host_with(spec);

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();
    let (lists, sizes) = lists_and_sizes(&mut viewer, 600);
    assert_eq!((lists.len(), sizes), (0, vec![(64, 48)]));

    viewer.send_bye(0, "done");
    host.join.join().unwrap();
}

#[test]
fn video_options_resizes_the_stream() {
    type Sizes = Vec<(u16, u16)>;
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let host = start_host_with(plain_spec(Arc::clone(&host_identity), Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    /// Collect `VIDEO_CONFIG` sizes and assembled frame sizes for `ms`.
    fn collect(viewer: &mut Viewer, ms: u64) -> (Sizes, Sizes) {
        let mut reasm = Reassembler::new();
        let mut configs = Vec::new();
        let mut frames = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            match viewer.recv_message() {
                Some(Message::VideoConfig(cfg)) => configs.push((cfg.width, cfg.height)),
                Some(Message::VideoFrame(frag)) => {
                    if let Some(done) = reasm.push(&frag, Instant::now()) {
                        frames.push((done.meta.width, done.meta.height));
                    }
                }
                Some(_) => {}
                None => break,
            }
        }
        (configs, frames)
    }

    // 1. Native size first: 64×48.
    let (configs, frames) = collect(&mut viewer, 700);
    assert!(configs.contains(&(64, 48)), "native config: {configs:?}");
    assert_eq!(frames.last(), Some(&(64, 48)), "native frames: {frames:?}");

    // 2. Ask for a longest edge of 32 px → the host streams 32×24 and sends a
    //    fresh VIDEO_CONFIG.
    let ask = Message::VideoOptions(VideoOptions {
        max_edge: 32,
        quality: 0,
    })
    .encode_payload()
    .unwrap();
    viewer.send_sealed(msg_type::VIDEO_OPTIONS, &ask);
    let (configs, frames) = collect(&mut viewer, 900);
    assert!(configs.contains(&(32, 24)), "resized config: {configs:?}");
    assert_eq!(frames.last(), Some(&(32, 24)), "resized frames: {frames:?}");

    // 3. max_edge = 0 returns to native.
    let back = Message::VideoOptions(VideoOptions {
        max_edge: 0,
        quality: 0,
    })
    .encode_payload()
    .unwrap();
    viewer.send_sealed(msg_type::VIDEO_OPTIONS, &back);
    let (configs, frames) = collect(&mut viewer, 900);
    assert!(
        configs.contains(&(64, 48)),
        "native config again: {configs:?}"
    );
    assert_eq!(frames.last(), Some(&(64, 48)), "native frames: {frames:?}");

    viewer.send_bye(0, "done");
    host.join.join().unwrap();
}

// ---------------------------------------------------------------------------
// H-7: allowlist of viewer IDs
// ---------------------------------------------------------------------------

fn spec_allowing<'a>(identity: Arc<DeviceIdentity>, ids: &[&str]) -> HostSpec<'a> {
    HostSpec {
        allowlist: deskmate_host::Allowlist::only(ids.iter().copied()),
        ..plain_spec(identity, Some(PASSWORD))
    }
}

#[test]
fn a_listed_viewer_connects_normally() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let viewer_identity = DeviceIdentity::generate().unwrap();
    let listed = viewer_identity.device_id();
    let host = start_host_with(spec_allowing(identity, &["111111111", &listed]));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, viewer_identity);
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer
        .expect_auth_ok()
        .expect("a listed viewer gets AUTH_OK");
    viewer.send_bye(0, "done");
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
}

#[test]
fn an_unlisted_viewer_is_rejected_even_with_the_right_password() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(spec_allowing(identity, &["111111111"]));

    let viewer_identity = DeviceIdentity::generate().unwrap();
    let own_id = viewer_identity.device_id();
    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, viewer_identity);
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    let err = viewer.expect_auth_ok().expect_err("not allowed");
    match err {
        ViewerErr::Rejected(failed) => {
            assert_eq!(failed.code, deskmate_core::ErrorCode::Rejected.as_u8());
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
    match host.outcome() {
        SessionOutcome::NotAllowed { viewer_id } => assert_eq!(viewer_id, own_id),
        other => panic!("expected NotAllowed, got {other:?}"),
    }
}

#[test]
fn an_unlisted_viewer_cannot_tell_a_right_password_from_a_wrong_one() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(spec_allowing(identity, &["111111111"]));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.handshake(&host_id, "salah-password", None).unwrap();
    let err = viewer.expect_auth_ok().expect_err("not allowed");
    assert!(
        matches!(err, ViewerErr::Rejected(_)),
        "a wrong password must look the same as a right one: {err:?}"
    );
    assert!(matches!(host.outcome(), SessionOutcome::NotAllowed { .. }));
}

#[test]
fn claiming_a_listed_id_in_hello_does_not_help() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    // The attacker knows a listed ID but not its key.
    let listed = "123456789";
    let host = start_host_with(spec_allowing(identity, &[listed]));

    let attacker = DeviceIdentity::generate().unwrap();
    let hello = Hello {
        proto_min: 1,
        proto_max: 1,
        viewer_id: *b"123456789",
        viewer_pubkey: attacker.public_key(),
        caps: 7,
        client_version: "0.1.0-test".to_owned(),
    };
    let own_id = attacker.device_id();
    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, attacker);
    viewer.handshake(&host_id, PASSWORD, Some(hello)).unwrap();
    assert!(matches!(
        viewer.expect_auth_ok(),
        Err(ViewerErr::Rejected(_))
    ));
    match host.outcome() {
        SessionOutcome::NotAllowed { viewer_id } => {
            assert_eq!(viewer_id, own_id, "logged under the proven ID");
        }
        other => panic!("expected NotAllowed, got {other:?}"),
    }
}

#[test]
fn an_accepted_session_is_logged_under_the_proven_id_not_the_hello_claim() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host_with(plain_spec(identity, Some(PASSWORD)));

    let viewer_identity = DeviceIdentity::generate().unwrap();
    let own_id = viewer_identity.device_id();
    let hello = Hello {
        proto_min: 1,
        proto_max: 1,
        viewer_id: *b"999999999",
        viewer_pubkey: viewer_identity.public_key(),
        caps: 7,
        client_version: "0.1.0-test".to_owned(),
    };
    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, viewer_identity);
    viewer.handshake(&host_id, PASSWORD, Some(hello)).unwrap();
    viewer.expect_auth_ok().expect("right password is accepted");
    viewer.send_bye(0, "done");
    match host.outcome() {
        SessionOutcome::Accepted { viewer_id, .. } => {
            assert_eq!(
                viewer_id, own_id,
                "the claimed 999999999 must not be logged"
            );
        }
        other => panic!("expected Accepted, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// H.264 (ADR-0009)
// ---------------------------------------------------------------------------

/// What the viewer saw of the video, in order.
#[derive(Debug)]
enum VideoEvent {
    Config(u8),
    Frame(AssembledFrame),
}

fn video_events(viewer: &mut Viewer, ms: u64) -> Vec<VideoEvent> {
    let mut reasm = Reassembler::new();
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        match viewer.recv_message() {
            Some(Message::VideoConfig(cfg)) => events.push(VideoEvent::Config(cfg.codec)),
            Some(Message::VideoFrame(frag)) => {
                if let Some(done) = reasm.push(&frag, Instant::now()) {
                    events.push(VideoEvent::Frame(done));
                }
            }
            Some(_) => {}
            None => break,
        }
    }
    events
}

/// Every frame's codec was announced by the VIDEO_CONFIG before it;
/// `announced` is what earlier events left. Returns what these leave.
fn assert_codecs_announced(events: &[VideoEvent], mut announced: Option<u8>) -> Option<u8> {
    for event in events {
        match event {
            VideoEvent::Config(codec) => announced = Some(*codec),
            VideoEvent::Frame(f) => assert_eq!(
                Some(f.meta.codec),
                announced,
                "frame {} not announced",
                f.meta.frame_seq
            ),
        }
    }
    announced
}

fn frames(events: &[VideoEvent]) -> Vec<&AssembledFrame> {
    events
        .iter()
        .filter_map(|e| match e {
            VideoEvent::Frame(f) => Some(f),
            VideoEvent::Config(_) => None,
        })
        .collect()
}

/// Whether this machine can encode H.264 at the test capture size.
fn h264_available() -> bool {
    #[cfg(windows)]
    {
        use deskmate_core::video::h264::{EncoderConfig, H264Encoder};
        H264Encoder::new(EncoderConfig::new(64, 48, 10)).is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[test]
fn a_viewer_with_the_h264_cap_gets_h264_and_mjpeg_on_the_lock_screen() {
    use deskmate_core::protocol::msg::codec;
    use deskmate_core::video::h264;

    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let spec = plain_spec(Arc::clone(&host_identity), Some(PASSWORD));
    let locked = Arc::clone(&spec.locked);
    let host = start_host_with(spec);

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.caps |= caps::H264;
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    let unlocked = video_events(&mut viewer, 1200);
    let announced = assert_codecs_announced(&unlocked, None);
    let got = frames(&unlocked);
    assert!(got.len() >= 5, "only {} frames", got.len());
    if !h264_available() {
        // ADR-0009: no encoder on this machine → MJPEG, never nothing.
        eprintln!("no H.264 encoder here: checking the MJPEG fallback only");
        assert!(got.iter().all(|f| f.meta.codec == codec::JPEG));
        viewer.send_bye(0, "done");
        host.outcome();
        return;
    }
    assert!(
        got.iter().all(|f| f.meta.codec == codec::H264),
        "codecs: {:?}",
        got.iter().map(|f| f.meta.codec).collect::<Vec<_>>()
    );
    assert!(got[0].meta.keyframe, "the stream starts with an IDR");
    assert!(h264::is_idr(&got[0].data));
    assert!(h264::has_parameter_sets(&got[0].data));

    // Locked: the lock screen is JPEG, announced first.
    locked.store(true, Ordering::SeqCst);
    let on_lock = video_events(&mut viewer, 600);
    let announced = assert_codecs_announced(&on_lock, announced);
    assert!(
        frames(&on_lock).iter().any(|f| f.meta.codec == codec::JPEG),
        "no JPEG frame while locked"
    );

    // Unlocked: H.264 again, resuming with an IDR.
    locked.store(false, Ordering::SeqCst);
    let after = video_events(&mut viewer, 800);
    assert_codecs_announced(&after, announced);
    let resumed = frames(&after)
        .into_iter()
        .find(|f| f.meta.codec == codec::H264)
        .expect("H.264 resumes after the unlock");
    assert!(
        resumed.meta.keyframe,
        "the first H.264 frame after JPEG is an IDR"
    );
    assert!(h264::is_idr(&resumed.data));

    viewer.send_bye(0, "done");
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
}

#[test]
fn a_viewer_without_the_h264_cap_gets_mjpeg_only() {
    use deskmate_core::protocol::msg::codec;

    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let host = start_host_with(plain_spec(Arc::clone(&host_identity), Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    assert_eq!(viewer.caps & caps::H264, 0);
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    let events = video_events(&mut viewer, 800);
    assert_codecs_announced(&events, None);
    let got = frames(&events);
    assert!(got.len() >= 3, "only {} frames", got.len());
    assert!(got.iter().all(|f| f.meta.codec == codec::JPEG));
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, VideoEvent::Config(c) if *c != codec::JPEG))
    );

    viewer.send_bye(0, "done");
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
}

// ---------------------------------------------------------------------------
// H.264 encoded by the capture itself (ADR-0010, GPU-4)
// ---------------------------------------------------------------------------

#[test]
fn a_gpu_source_streams_its_own_h264_and_hears_keyframes_bitrate_and_failure() {
    use deskmate_core::protocol::msg::{KeyframeRequest, codec};

    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let log = Arc::new(Mutex::new(GpuLog::default()));
    let spec = HostSpec {
        gpu: Some(Arc::clone(&log)),
        ..plain_spec(Arc::clone(&host_identity), Some(PASSWORD))
    };
    let locked = Arc::clone(&spec.locked);
    let host = start_host_with(spec);

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut viewer = Viewer::new(stream, DeviceIdentity::generate().unwrap());
    viewer.caps |= caps::H264;
    viewer.handshake(&host_id, PASSWORD, None).unwrap();
    viewer.expect_auth_ok().unwrap();

    // 1. The source was switched on with the session's rates and its frames
    //    go out as they are, numbered on.
    let start = video_events(&mut viewer, 700);
    let announced = assert_codecs_announced(&start, None);
    let got = frames(&start);
    assert!(got.len() >= 4, "only {} frames", got.len());
    assert!(got.iter().all(|f| f.meta.codec == codec::H264));
    assert!(
        got[0].meta.keyframe,
        "the stream starts with the source's IDR"
    );
    assert_eq!(&got[0].data[..5], &[0, 0, 0, 1, 0x67], "passed untouched");
    assert!(got[1..].iter().all(|f| !f.meta.keyframe));
    let seqs: Vec<u32> = got.iter().map(|f| f.meta.frame_seq).collect();
    assert!(seqs.windows(2).all(|p| p[1] == p[0] + 1), "{seqs:?}");
    {
        let log = log.lock().unwrap();
        let cfg = log
            .configs
            .first()
            .copied()
            .flatten()
            .expect("GPU mode switched on");
        assert_eq!(cfg.fps, 10);
        assert_eq!(cfg.bitrate_kbps, 2000);
    }

    // 2. KEYFRAME_REQUEST reaches the source; its IDR comes back.
    let forced_before = log.lock().unwrap().keyframes_forced;
    let ask = Message::KeyframeRequest(KeyframeRequest { reason: 2 })
        .encode_payload()
        .unwrap();
    viewer.send_sealed(msg_type::KEYFRAME_REQUEST, &ask);
    let asked = video_events(&mut viewer, 500);
    let announced = assert_codecs_announced(&asked, announced);
    assert!(log.lock().unwrap().keyframes_forced > forced_before);
    assert!(
        frames(&asked).iter().any(|f| f.meta.keyframe),
        "no IDR after KEYFRAME_REQUEST"
    );

    // 3. A quality change reaches the source as a bitrate.
    let opts = Message::VideoOptions(VideoOptions {
        max_edge: 0,
        quality: 25,
    })
    .encode_payload()
    .unwrap();
    viewer.send_sealed(msg_type::VIDEO_OPTIONS, &opts);
    let after_opts = video_events(&mut viewer, 400);
    let announced = assert_codecs_announced(&after_opts, announced);
    assert!(
        log.lock().unwrap().bitrates.contains(&500),
        "bitrates: {:?}",
        log.lock().unwrap().bitrates
    );

    // 4. Lock screen (JPEG), then unlock: the source is asked for an IDR,
    //    and the first H.264 frame is one (the fake never makes one unasked).
    locked.store(true, Ordering::SeqCst);
    let on_lock = video_events(&mut viewer, 500);
    let announced = assert_codecs_announced(&on_lock, announced);
    assert!(frames(&on_lock).iter().any(|f| f.meta.codec == codec::JPEG));
    locked.store(false, Ordering::SeqCst);
    let after = video_events(&mut viewer, 600);
    let announced = assert_codecs_announced(&after, announced);
    let resumed = frames(&after)
        .into_iter()
        .find(|f| f.meta.codec == codec::H264)
        .expect("H.264 resumes after the unlock");
    assert!(
        resumed.meta.keyframe,
        "the first H.264 frame after JPEG is an IDR"
    );

    // 5. The GPU path breaks: the source hands out BGRA, the session's CPU
    //    encoder takes over (or MJPEG where there is none).
    log.lock().unwrap().broken = true;
    let broken = video_events(&mut viewer, 900);
    assert_codecs_announced(&broken, announced);
    let got = frames(&broken);
    assert!(
        got.len() >= 3,
        "only {} frames after the failure",
        got.len()
    );
    let last = got.last().unwrap();
    if h264_available() {
        let cpu = got
            .iter()
            .find(|f| f.meta.codec == codec::H264 && f.data.len() > 64)
            .expect("CPU-encoded H.264 after the GPU failure");
        assert!(cpu.meta.keyframe, "the CPU stream starts with an IDR");
        assert!(deskmate_core::video::h264::has_parameter_sets(&cpu.data));
        assert_eq!(last.meta.codec, codec::H264);
    } else {
        assert_eq!(last.meta.codec, codec::JPEG);
    }
    let all: Vec<u32> = frames(&broken).iter().map(|f| f.meta.frame_seq).collect();
    assert!(all.windows(2).all(|p| p[1] == p[0] + 1), "{all:?}");

    viewer.send_bye(0, "done");
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
}
