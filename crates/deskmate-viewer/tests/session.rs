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
use deskmate_viewer::{ViewerError, ViewerSession};

const PASSWORD: &str = "kopi-tubruk-2019";
const FRAME_LEN: usize = 3_000;

struct TestCapture {
    data: Vec<u8>,
    seq: u32,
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
        TestCapture { data, seq: 0 }
    }
}

impl FrameSource for TestCapture {
    fn next_frame(
        &mut self,
    ) -> Result<deskmate_core::capture::Frame, deskmate_core::capture::CaptureError> {
        self.seq += 1;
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
