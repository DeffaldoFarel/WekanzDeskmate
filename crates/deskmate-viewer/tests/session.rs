//! F1-13 integration tests: the viewer client against a real host session
//! (`deskmate_host::run_session`) over a loopback TCP socket.
//!
//! The host half reuses the F1-12a session engine, so these tests exercise
//! both sides of the wire protocol together (Noise, SPAKE2, consent, frames,
//! PING/PONG, BYE).

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deskmate_core::ErrorCode;
use deskmate_core::auth::RateLimiter;
use deskmate_core::identity::DeviceIdentity;
use deskmate_core::input::RecordingSink;
use deskmate_core::protocol::msg::codec;
use deskmate_host::EndedBy;
use deskmate_host::session::{
    AlwaysAccept, AlwaysDeny, ConsentPrompt, FrameSource, SessionDeps, SessionOutcome, run_session,
};
use deskmate_viewer::{CLIENT_CAPS_H264, ViewerError, ViewerSession};

const PASSWORD: &str = "kopi-tubruk-2019";
const FRAME_LEN: usize = 3_000;

struct TestCapture {
    data: Vec<u8>,
    seq: u32,
    /// The session asked for packed BGRA (H.264 viewer, ADR-0009).
    raw: bool,
}

impl TestCapture {
    fn new(len: usize) -> TestCapture {
        let mut data = vec![0u8; len];
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for b in &mut data {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 32) as u8;
        }
        TestCapture {
            data,
            seq: 0,
            raw: false,
        }
    }
}

impl FrameSource for TestCapture {
    fn next_frame(
        &mut self,
    ) -> Result<deskmate_core::capture::Frame, deskmate_core::capture::CaptureError> {
        self.seq += 1;
        if self.raw {
            // A gradient that moves a little every frame.
            let shift = self.seq as usize;
            let mut data = vec![0u8; 64 * 48 * 4];
            for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i % 64, i / 64);
                *px = [(x + shift) as u8, (y * 4) as u8, (x ^ y) as u8, 255];
            }
            return Ok(deskmate_core::capture::Frame {
                data,
                width: 64,
                height: 48,
                ts_us: u64::from(self.seq) * 100_000,
                codec: deskmate_core::capture::RAW_BGRA,
                keyframe: true,
                frame_seq: self.seq,
            });
        }
        Ok(deskmate_core::capture::Frame {
            data: self.data.clone(),
            width: 64,
            height: 48,
            ts_us: u64::from(self.seq) * 100_000,
            codec: codec::JPEG,
            keyframe: true,
            frame_seq: self.seq,
        })
    }

    fn size(&self) -> (u16, u16) {
        (64, 48)
    }

    fn set_raw(&mut self, raw: bool) {
        self.raw = raw;
    }
}

fn id_of(identity: &DeviceIdentity) -> [u8; 9] {
    let mut id = [0u8; 9];
    id.copy_from_slice(identity.device_id().as_bytes());
    id
}

struct HostSide {
    addr: std::net::SocketAddr,
    outcome: Arc<Mutex<Option<SessionOutcome>>>,
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<()>,
}

struct HostSpec<'a> {
    identity: Arc<DeviceIdentity>,
    password: Option<&'a str>,
    require_consent: bool,
    consent: Arc<dyn ConsentPrompt>,
    busy: bool,
    idle_timeout: Duration,
}

fn start_host(spec: HostSpec<'_>) -> HostSide {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let host_id = id_of(&spec.identity);
    let outcome = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let outcome_thread = Arc::clone(&outcome);
    let stop_thread = Arc::clone(&stop);
    let password = spec.password.map(str::to_owned);
    let identity = Arc::clone(&spec.identity);
    let consent = Arc::clone(&spec.consent);
    let require_consent = spec.require_consent;
    let busy = spec.busy;
    let idle_timeout = spec.idle_timeout;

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
            capture: Box::new(TestCapture::new(FRAME_LEN)),
            input: Some(Box::new(RecordingSink::new())),
            display: (1920, 1080),
            fps: 10,
            quality: 70,
            busy,
            idle_timeout,
            handshake_timeout: Duration::from_secs(5),
            allowlist: deskmate_host::Allowlist::open(),
        };
        let result = run_session(stream, &mut deps, &stop_thread);
        *outcome_thread.lock().unwrap() = Some(result);
    });

    HostSide {
        addr,
        outcome,
        stop,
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
        idle_timeout: Duration::from_secs(10),
    }
}

fn open_viewer(
    addr: std::net::SocketAddr,
    host_id: [u8; 9],
    password: &str,
) -> Result<ViewerSession, ViewerError> {
    let stream = TcpStream::connect(addr).unwrap();
    ViewerSession::open(
        stream,
        &DeviceIdentity::generate().unwrap(),
        host_id,
        password,
        None,
        "0.1.0-test",
    )
}

#[test]
fn the_viewer_authenticates_receives_frames_and_leaves_with_bye() {
    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let host = start_host(plain_spec(Arc::clone(&host_identity), Some(PASSWORD)));

    let mut session = open_viewer(host.addr, host_id, PASSWORD).expect("viewer should auth");
    assert_eq!(session.display(), (1920, 1080));
    assert_eq!(session.host_id(), host_id);
    assert_eq!(session.host_pubkey(), host_identity.public_key());

    // First whole frame within 5 s.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut frame = None;
    while frame.is_none() && Instant::now() < deadline {
        session.tick(Instant::now()).ok();
        if let Some(done) = session.next_frame(Duration::from_millis(100)).unwrap() {
            frame = Some(done);
        }
    }
    let frame = frame.expect("no whole frame within 5 s");
    assert_eq!(frame.meta.width, 64);
    assert_eq!(frame.meta.height, 48);
    assert_eq!(frame.data.len(), FRAME_LEN);
    assert!(frame.meta.keyframe);
    let cfg = session.video_config().expect("VIDEO_CONFIG");
    assert_eq!((cfg.width, cfg.height), (64, 48));
    assert_eq!(cfg.fps_target, 10);
    assert!(session.stats().frames >= 1);
    assert!(session.stats().bytes >= FRAME_LEN as u64);

    session.close(0, "done").unwrap();
    match host.outcome() {
        SessionOutcome::Accepted {
            ended,
            auth_mode,
            frames_sent,
            ..
        } => {
            assert_eq!(ended, EndedBy::ViewerBye(0));
            assert_eq!(
                auth_mode,
                deskmate_core::protocol::msg::auth_mode::PASSWORD_ONLY
            );
            assert!(frames_sent >= 1);
        }
        other => panic!("expected Accepted, got {other:?}"),
    }
}

#[test]
fn a_wrong_password_is_refused_quickly_and_cleanly() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host(plain_spec(identity, Some(PASSWORD)));

    let started = Instant::now();
    let err = match open_viewer(host.addr, host_id, "salah-password") {
        Err(e) => e,
        Ok(_) => panic!("wrong password must not open a session"),
    };
    let elapsed = started.elapsed();
    match &err {
        ViewerError::Refused {
            code,
            attempts_left,
            lockout_s,
        } => {
            assert_eq!(*code, ErrorCode::AuthFailed.as_u8());
            assert_eq!(*attempts_left, 4);
            assert_eq!(*lockout_s, 0);
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(err.describe().contains("auth_failed"), "{}", err.describe());
    assert_eq!(err.exit_code(), 2);
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    assert!(matches!(host.outcome(), SessionOutcome::AuthFailed { .. }));
}

#[test]
fn a_busy_host_is_reported_as_busy() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let mut spec = plain_spec(identity, Some(PASSWORD));
    spec.busy = true;
    let host = start_host(spec);

    let err = open_viewer(host.addr, host_id, PASSWORD)
        .err()
        .expect("busy host must refuse");
    match &err {
        ViewerError::Refused { code, .. } => assert_eq!(*code, ErrorCode::Busy.as_u8()),
        other => panic!("expected Refused(busy), got {other:?}"),
    }
    assert!(err.describe().contains("busy"));
    assert!(matches!(host.outcome(), SessionOutcome::Busy { .. }));
}

#[test]
fn consent_denied_shows_up_as_rejected() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let mut spec = plain_spec(identity, Some(PASSWORD));
    spec.require_consent = true;
    spec.consent = Arc::new(AlwaysDeny);
    let host = start_host(spec);

    let err = open_viewer(host.addr, host_id, PASSWORD)
        .err()
        .expect("denied consent");
    assert_eq!(err, ViewerError::Rejected);
    assert_eq!(err.exit_code(), 2);
    assert!(matches!(host.outcome(), SessionOutcome::Rejected { .. }));
}

#[test]
fn consent_accepted_opens_a_password_and_consent_session() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let mut spec = plain_spec(identity, Some(PASSWORD));
    spec.require_consent = true;
    spec.consent = Arc::new(AlwaysAccept);
    let host = start_host(spec);

    let mut session = open_viewer(host.addr, host_id, PASSWORD).expect("consent accepted");
    session.close(0, "done").unwrap();
    match host.outcome() {
        SessionOutcome::Accepted { auth_mode, .. } => {
            assert_eq!(
                auth_mode,
                deskmate_core::protocol::msg::auth_mode::PASSWORD_CONSENT
            )
        }
        other => panic!("expected Accepted, got {other:?}"),
    }
}

#[test]
fn a_local_stop_reaches_the_viewer_as_bye_with_reason() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host(plain_spec(identity, Some(PASSWORD)));

    let mut session = open_viewer(host.addr, host_id, PASSWORD).expect("auth");
    // Let the session start, then press Stop on the host.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_frame = false;
    while !saw_frame && Instant::now() < deadline {
        if session
            .next_frame(Duration::from_millis(100))
            .unwrap()
            .is_some()
        {
            saw_frame = true;
        }
    }
    let stopped_at = Instant::now();
    host.stop.store(true, Ordering::SeqCst);

    let mut bye = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while bye.is_none() && Instant::now() < deadline {
        match session.next_frame(Duration::from_millis(100)) {
            Ok(_) => {}
            Err(e) => {
                bye = Some(e);
            }
        }
    }
    let err = bye.expect("viewer should be told about the stop");
    match &err {
        ViewerError::Closed { code, reason } => {
            assert_eq!(*code, ErrorCode::Rejected.as_u8());
            assert!(reason.contains("stopped"), "{reason}");
        }
        other => panic!("expected Closed, got {other:?}"),
    }
    assert!(stopped_at.elapsed() < Duration::from_secs(1));
    assert!(matches!(
        host.outcome(),
        SessionOutcome::Accepted {
            ended: EndedBy::HostStopped,
            ..
        }
    ));
}

#[test]
fn ping_measures_a_round_trip_and_feedback_is_sent() {
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&identity);
    let host = start_host(plain_spec(identity, Some(PASSWORD)));

    let mut session = open_viewer(host.addr, host_id, PASSWORD).expect("auth");
    let deadline = Instant::now() + Duration::from_secs(3);
    while session.rtt_last_ms().is_none() && Instant::now() < deadline {
        session.tick(Instant::now()).unwrap();
        let _ = session.next_frame(Duration::from_millis(100)).unwrap();
    }
    let rtt = session
        .rtt_last_ms()
        .expect("PING/PONG round trip measured");
    assert!((0.0..1000.0).contains(&rtt), "rtt = {rtt} ms");
    assert!(session.rtt_p95_ms().is_some());
    session.close(0, "done").unwrap();
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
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
fn an_h264_viewer_gets_a_stream_that_starts_with_an_idr() {
    use deskmate_core::video::h264;

    let host_identity = Arc::new(DeviceIdentity::generate().unwrap());
    let host_id = id_of(&host_identity);
    let host = start_host(plain_spec(Arc::clone(&host_identity), Some(PASSWORD)));

    let stream = TcpStream::connect(host.addr).unwrap();
    let mut session = ViewerSession::open_with_caps(
        stream,
        &DeviceIdentity::generate().unwrap(),
        host_id,
        PASSWORD,
        None,
        "0.1.0-test",
        CLIENT_CAPS_H264,
    )
    .expect("viewer should auth");

    let mut frames = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline {
        session.tick(Instant::now()).ok();
        if let Some(done) = session.next_frame(Duration::from_millis(100)).unwrap() {
            frames.push(done);
        }
    }
    assert!(frames.len() >= 5, "only {} frames", frames.len());
    let stats = session.stats();
    if !h264_available() {
        eprintln!("no H.264 encoder here: checking the MJPEG fallback only");
        assert!(frames.iter().all(|f| f.meta.codec == codec::JPEG));
        assert_eq!(stats.jpeg_frames, frames.len() as u64);
    } else {
        assert!(frames.iter().all(|f| f.meta.codec == codec::H264));
        assert!(frames[0].meta.keyframe, "the stream starts with an IDR");
        assert!(h264::is_idr(&frames[0].data));
        assert!(h264::has_parameter_sets(&frames[0].data));
        assert_eq!(stats.h264_frames, frames.len() as u64);
        assert!(stats.h264_keyframes >= 1);
        assert_eq!(stats.jpeg_frames, 0);
        assert_eq!(session.video_config().map(|c| c.codec), Some(codec::H264));
        // The access units back to back are one valid Annex-B stream.
        let stream: Vec<u8> = frames.iter().flat_map(|f| f.data.clone()).collect();
        let nals = h264::nal_units(&stream);
        assert!(nals.len() >= frames.len(), "{} NAL units", nals.len());
    }
    assert_eq!(stats.keyframe_requests, 0, "no loss over loopback TCP");
    assert_eq!(session.gate_stats().dropped_waiting_idr, 0);

    session.close(0, "done").unwrap();
    assert!(matches!(host.outcome(), SessionOutcome::Accepted { .. }));
}
