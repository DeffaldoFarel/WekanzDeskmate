//! `flutter_rust_bridge` API surface (F2-2).
//!
//! Thin wrapper over `deskmate-viewer` + `deskmate-core::config`: Dart never
//! touches the wire protocol. All server-address resolution and pubkey pinning
//! stays inside the core `config` module (AGENTS rule 5/6).

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

use flutter_rust_bridge::frb;

use deskmate_core::config as core_config;
use deskmate_core::identity::DeviceIdentity;
use deskmate_core::protocol::msg::DisplayEntry;
use deskmate_core::transport::connect::{ConnectConfig, Link, connect};
use deskmate_core::transport::punch::PunchConfig;
use deskmate_viewer::{CLIENT_CAPS, CLIENT_CAPS_H264, ViewerError, ViewerSession};

/// Version reported to the host for logs only.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Server endpoint resolved by the core config ladder, for display in the UI.
pub struct MobileServerConfig {
    /// Hostname or IP (never includes a scheme).
    pub host: String,
    /// Rendezvous (UDP) port.
    pub rendezvous_port: u16,
    /// Relay (TCP) port.
    pub relay_port: u16,
    /// Pinned server Ed25519 public key, 64 lowercase hex chars.
    pub server_pubkey_hex: String,
}

/// Resolve the server endpoint: runtime env → local config text → build
/// default → fallback. `local_config_toml` is the contents of the app's
/// private `config.toml`, or `None` when the file does not exist yet.
pub fn resolve_server_config(
    local_config_toml: Option<String>,
) -> Result<MobileServerConfig, String> {
    let cfg = core_config::resolve_with_local_config(local_config_toml.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(MobileServerConfig {
        host: cfg.host,
        rendezvous_port: cfg.rendezvous_port,
        relay_port: cfg.relay_port,
        server_pubkey_hex: hex(&cfg.server_pubkey),
    })
}

/// One assembled video frame: a JPEG picture (`codec = 3`) or one H.264
/// access unit in Annex-B (`codec = 0`, ADR-0009).
pub struct MobileFrame {
    /// The whole encoded frame.
    pub data: Vec<u8>,
    /// `codec` value of the frame: 0 = H.264, 3 = JPEG.
    pub codec: u8,
    /// An H.264 IDR (always true for JPEG).
    pub keyframe: bool,
    /// Host timestamp, microseconds (H.264 presentation time).
    pub ts_us: u64,
    /// Frame width in pixels.
    pub width: u16,
    /// Frame height in pixels.
    pub height: u16,
    /// Host frame sequence number.
    pub frame_seq: u32,
}

/// One display of the host (V-13).
pub struct MobileDisplay {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// The host's primary display.
    pub primary: bool,
    /// The synthetic "all displays" entry: one picture around every
    /// monitor (ADR-0008). Height/width are the union of the real displays.
    pub all: bool,
}

/// Session quality counters for the debug overlay.
pub struct MobileStats {
    /// Whole frames received.
    pub frames: u64,
    /// Encoded bytes received.
    pub bytes: u64,
    /// `VIDEO_FRAME` fragments received.
    pub fragments: u64,
    /// Fragments dropped by reassembly.
    pub dropped: u64,
    /// Last round-trip time in milliseconds, when a PING has been answered.
    pub rtt_last_ms: Option<f64>,
    /// 95th percentile RTT in milliseconds.
    pub rtt_p95_ms: Option<f64>,
    /// Host display width.
    pub width: u16,
    /// Host display height.
    pub height: u16,
    /// The host's displays, primary first. Empty for a host that is too old to
    /// list them.
    pub displays: Vec<MobileDisplay>,
    /// Index of the display being shown.
    pub current_display: u8,
    /// Codec of the stream from the last `VIDEO_CONFIG` (0 = H.264,
    /// 3 = JPEG; 255 before the first one).
    pub codec: u8,
    /// H.264 frames received.
    pub h264_frames: u64,
    /// `KEYFRAME_REQUEST`s sent after a gap in the H.264 stream.
    pub keyframe_requests: u64,
}

/// An open, authenticated viewer session.
#[frb(opaque)]
pub struct MobileViewer {
    session: ViewerSession,
}

impl MobileViewer {
    /// Host display size in pixels.
    pub fn display_size(&self) -> (u16, u16) {
        self.session.display()
    }

    /// Current counters + RTT.
    pub fn stats(&self) -> MobileStats {
        let s = self.session.stats();
        let (width, height) = self.session.display();
        let list = self.session.displays();
        MobileStats {
            frames: s.frames,
            bytes: s.bytes,
            fragments: s.fragments,
            dropped: s.dropped,
            rtt_last_ms: self.session.rtt_last_ms(),
            rtt_p95_ms: self.session.rtt_p95_ms(),
            width,
            height,
            displays: list
                .displays
                .iter()
                .map(|d| MobileDisplay {
                    width: d.width,
                    height: d.height,
                    primary: d.flags & DisplayEntry::PRIMARY != 0,
                    all: d.flags & DisplayEntry::ALL != 0,
                })
                .collect(),
            current_display: list.current,
            codec: self.session.video_config().map_or(u8::MAX, |c| c.codec),
            h264_frames: s.h264_frames,
            keyframe_requests: s.keyframe_requests,
        }
    }

    /// Keepalive work: PING + VIDEO_FEEDBACK cadence. Call about once a second.
    pub fn tick(&mut self) -> Result<(), String> {
        self.session.tick(Instant::now()).map_err(viewer_error)
    }

    /// Wait up to `wait_ms` for the next whole frame (`None` on timeout).
    pub fn next_frame(&mut self, wait_ms: u32) -> Result<Option<MobileFrame>, String> {
        let wait = Duration::from_millis(u64::from(wait_ms));
        match self.session.next_frame(wait).map_err(viewer_error)? {
            Some(frame) => Ok(Some(MobileFrame {
                data: frame.data,
                codec: frame.meta.codec,
                keyframe: frame.meta.keyframe,
                ts_us: frame.meta.ts_us,
                width: frame.meta.width,
                height: frame.meta.height,
                frame_seq: frame.meta.frame_seq,
            })),
            None => Ok(None),
        }
    }

    /// Type text on the host (`INPUT_TEXT`); `enter` presses Enter afterwards.
    pub fn send_text(&mut self, text: String, enter: bool) -> Result<(), String> {
        self.session.send_text(&text, enter).map_err(viewer_error)
    }

    /// Move to normalised coordinates (0..=65535) and optionally left-click.
    pub fn send_click(&mut self, nx: u16, ny: u16, click: bool) -> Result<(), String> {
        self.session.send_click(nx, ny, click).map_err(viewer_error)
    }

    /// Move to normalised coordinates (0..=65535) without a click — drag.
    pub fn send_move(&mut self, nx: u16, ny: u16) -> Result<(), String> {
        self.session.send_move(nx, ny).map_err(viewer_error)
    }

    /// Press (`true`) or release (`false`) the left mouse button.
    pub fn send_button(&mut self, down: bool) -> Result<(), String> {
        self.session.send_button(down).map_err(viewer_error)
    }

    /// Move the pointer relatively (trackpad mode), in host pixels.
    pub fn send_move_rel(&mut self, dx: i32, dy: i32) -> Result<(), String> {
        self.session.send_move_rel(dx, dy).map_err(viewer_error)
    }

    /// Wheel scroll in multiples of 120.
    pub fn send_scroll(&mut self, vertical: i32, horizontal: i32) -> Result<(), String> {
        self.session
            .send_scroll(vertical, horizontal)
            .map_err(viewer_error)
    }

    /// Press or release one key by HID usage id; `modifiers` is the modifier
    /// mask (bit0 Ctrl, bit1 Alt, bit2 Shift, bit3 Win).
    pub fn send_key(&mut self, hid_usage: u16, modifiers: u8, down: bool) -> Result<(), String> {
        self.session
            .send_key(hid_usage, modifiers, down)
            .map_err(viewer_error)
    }

    /// One-shot chord, e.g. Ctrl+C (`send_combo(0x06, 0x01)`) or Alt+Tab
    /// (`send_combo(0x2B, 0x02)`).
    pub fn send_combo(&mut self, hid_usage: u16, modifiers: u8) -> Result<(), String> {
        self.session
            .send_combo(hid_usage, modifiers)
            .map_err(viewer_error)
    }

    /// Ask the host to ignore (`true`) or accept (`false`) input (V-11).
    pub fn send_view_only(&mut self, enabled: bool) -> Result<(), String> {
        self.session.send_view_only(enabled).map_err(viewer_error)
    }

    /// Ask the host for a lower stream resolution / different JPEG quality
    /// (F2-12). `max_edge` 0 = native; `quality` 0 = keep the host default.
    pub fn set_video_options(&mut self, max_edge: u16, quality: u8) -> Result<(), String> {
        self.session
            .set_video_options(max_edge, quality)
            .map_err(viewer_error)
    }

    /// Show display `index` of [`MobileStats::displays`].
    pub fn select_display(&mut self, index: u8) -> Result<(), String> {
        self.session.select_display(index).map_err(viewer_error)
    }

    /// Ask the host for an H.264 keyframe (after the decoder was restarted).
    pub fn request_keyframe(&mut self) -> Result<(), String> {
        self.session.request_keyframe().map_err(viewer_error)
    }

    /// Send `BYE` and half-close the session.
    pub fn close(&mut self) -> Result<(), String> {
        self.session.close(0, "bye").map_err(viewer_error)
    }
}

/// This phone's own 9-digit device ID (the one a host owner puts on the
/// allowlist). Creates the identity file on first use, like `connect_viewer`.
pub fn device_id(identity_path: String) -> Result<String, String> {
    DeviceIdentity::load_or_create(Path::new(&identity_path))
        .map(|i| i.device_id())
        .map_err(|e| e.to_string())
}

/// This phone's device ID for a seed supplied by the caller (64 hex chars).
///
/// The Android app keeps the seed encrypted by an Android Keystore AES key
/// and passes it in memory, never as a plaintext file.
pub fn device_id_from_seed(seed_hex: String) -> Result<String, String> {
    let identity = DeviceIdentity::from_seed_hex(&seed_hex).map_err(|e| e.to_string())?;
    Ok(identity.device_id())
}

/// Connect to `host_id` (9 digits) with the unattended password.
///
/// `identity_path` is a file in the app's private storage; it is created on
/// first use. The server endpoint and pinned pubkey come from the core config
/// ladder; `local_config_toml` is the app's optional `config.toml` text.
/// `h264`: announce H.264 (ADR-0009); only when the app can decode it.
pub fn connect_viewer(
    identity_path: String,
    host_id: String,
    password: String,
    local_config_toml: Option<String>,
    h264: bool,
) -> Result<MobileViewer, String> {
    let identity =
        DeviceIdentity::load_or_create(Path::new(&identity_path)).map_err(|e| e.to_string())?;
    connect_with_identity(identity, host_id, password, local_config_toml, h264)
}

/// Like [`connect_viewer`], but the identity seed (64 hex chars) is supplied
/// in memory instead of an identity file — what the Android app does after
/// decrypting it from Android Keystore storage.
pub fn connect_viewer_with_seed(
    seed_hex: String,
    host_id: String,
    password: String,
    local_config_toml: Option<String>,
    h264: bool,
) -> Result<MobileViewer, String> {
    let identity = DeviceIdentity::from_seed_hex(&seed_hex).map_err(|e| e.to_string())?;
    connect_with_identity(identity, host_id, password, local_config_toml, h264)
}

fn connect_with_identity(
    identity: DeviceIdentity,
    host_id: String,
    password: String,
    local_config_toml: Option<String>,
    h264: bool,
) -> Result<MobileViewer, String> {
    let cfg = core_config::resolve_with_local_config(local_config_toml.as_deref())
        .map_err(|e| e.to_string())?;
    let host_id = parse_host_id(&host_id)?;

    let rendezvous = resolve_addr(&cfg.host, cfg.rendezvous_port)?;
    let relay = resolve_addr(&cfg.host, cfg.relay_port)?;

    let connect_config = ConnectConfig {
        rendezvous,
        relay,
        punch: PunchConfig::fast(),
        force_relay: true,
        server_pubkey: cfg.server_pubkey,
    };
    let session_id: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        | 1;

    let link = connect(host_id, session_id, &connect_config).map_err(|e| e.to_string())?;
    let (stream, host_pubkey) = match link {
        Link::Relay {
            stream,
            host_pubkey,
            ..
        } => (stream, host_pubkey),
        Link::Direct { .. } => {
            return Err("host is not reachable over the relay path".to_owned());
        }
    };

    let caps = if h264 { CLIENT_CAPS_H264 } else { CLIENT_CAPS };
    let session = ViewerSession::open_with_caps(
        stream,
        &identity,
        host_id,
        &password,
        Some(host_pubkey),
        CLIENT_VERSION,
        caps,
    )
    .map_err(viewer_error)?;

    Ok(MobileViewer { session })
}

fn viewer_error(e: ViewerError) -> String {
    e.describe()
}

fn parse_host_id(text: &str) -> Result<[u8; 9], String> {
    let trimmed = text.trim();
    if trimmed.len() != 9 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err("host ID must be exactly 9 digits".to_owned());
    }
    let mut out = [0u8; 9];
    out.copy_from_slice(trimmed.as_bytes());
    Ok(out)
}

fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {host}:{port}: {e}"))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| format!("no address for {host}:{port}"))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use deskmate_core::auth::RateLimiter;
    use deskmate_core::capture::{CaptureError, Frame};
    use deskmate_core::display::{Display, Rect};
    use deskmate_core::input::RecordingSink;
    use deskmate_core::protocol::msg::codec;
    use deskmate_host::session::{AlwaysAccept, Displays, FrameSource, SessionDeps, run_session};

    const FRAME_LEN: usize = 1024;

    #[test]
    fn the_device_id_is_nine_digits_and_stable_across_calls() {
        let dir = std::env::temp_dir().join(format!("deskmate-mobile-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity.key").to_string_lossy().into_owned();
        let first = device_id(path.clone()).unwrap();
        assert_eq!(first.len(), 9);
        assert!(first.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(device_id(path).unwrap(), first, "same file, same ID");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn the_device_id_from_a_seed_matches_the_file_identity() {
        let dir = std::env::temp_dir().join(format!("deskmate-mobile-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity.key");
        let identity = DeviceIdentity::generate().unwrap();
        identity.save(&path).unwrap();
        let file_id = device_id(path.to_string_lossy().into_owned()).unwrap();
        // The seed text is the second line of the identity file.
        let text = std::fs::read_to_string(&path).unwrap();
        let seed_hex = text.lines().nth(1).unwrap().trim().to_owned();
        assert_eq!(device_id_from_seed(seed_hex).unwrap(), file_id);
        assert!(device_id_from_seed("zz".to_owned()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct TestCapture {
        seq: u32,
        display: usize,
        /// The session asked for packed BGRA (H.264 viewer).
        raw: bool,
    }

    impl FrameSource for TestCapture {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            self.seq += 1;
            if self.raw {
                let shift = self.seq as usize;
                let mut data = vec![0u8; 64 * 48 * 4];
                for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *px = [(i % 64 + shift) as u8, (i / 64 * 4) as u8, 90, 255];
                }
                return Ok(Frame {
                    data,
                    width: 64,
                    height: 48,
                    ts_us: u64::from(self.seq) * 100_000,
                    codec: deskmate_core::capture::RAW_BGRA,
                    keyframe: true,
                    frame_seq: self.seq,
                });
            }
            Ok(Frame {
                data: vec![0xAB; FRAME_LEN],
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

        fn displays(&mut self) -> Option<Displays> {
            let real = vec![
                Display {
                    name: "main".to_owned(),
                    area: Rect {
                        x: 0,
                        y: 0,
                        w: 64,
                        h: 48,
                    },
                    primary: true,
                },
                Display {
                    name: "left".to_owned(),
                    area: Rect {
                        x: -48,
                        y: 0,
                        w: 48,
                        h: 64,
                    },
                    primary: false,
                },
            ];
            Some(Displays {
                all: deskmate_core::display::choices(&real),
                current: self.display,
            })
        }

        fn select_display(&mut self, index: usize) {
            self.display = index;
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

    fn start_host(
        password: &str,
    ) -> (SocketAddr, [u8; 9], thread::JoinHandle<()>, Arc<AtomicBool>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let identity = Arc::new(DeviceIdentity::generate().unwrap());
        let host_id = id_of(&identity);
        let password = password.to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let join = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let limiter = Arc::new(Mutex::new(RateLimiter::new()));
            let mut deps = SessionDeps {
                identity: &identity,
                host_id,
                password: Some(password),
                require_consent: false,
                rate_limiter: limiter,
                consent: &AlwaysAccept,
                capture: Box::new(TestCapture {
                    seq: 0,
                    display: 0,
                    raw: false,
                }),
                input: Some(Box::new(RecordingSink::new())),
                display: (64, 48),
                fps: 10,
                quality: 70,
                busy: false,
                idle_timeout: Duration::from_secs(10),
                handshake_timeout: Duration::from_secs(5),
                allowlist: deskmate_host::Allowlist::open(),
            };
            let _ = run_session(stream, &mut deps, &stop_thread);
        });
        (addr, host_id, join, stop)
    }

    #[test]
    fn host_id_must_be_nine_ascii_digits() {
        assert_eq!(parse_host_id(" 104678989 ").unwrap(), *b"104678989");
        assert!(parse_host_id("10467898").is_err());
        assert!(parse_host_id("1046789890").is_err());
        assert!(parse_host_id("10467898x").is_err());
        assert!(parse_host_id("").is_err());
    }

    #[test]
    fn server_config_comes_from_the_local_toml() {
        // Runtime env outranks the local file by design (config ladder); skip
        // in a shell that exports DESKMATE_* instead of testing env precedence.
        if std::env::var_os("DESKMATE_SERVER").is_some()
            || std::env::var_os("DESKMATE_SERVER_PUBKEY").is_some()
        {
            return;
        }
        let key_hex = "a".repeat(64);
        let toml = format!(
            "[server]\nhost = \"203.0.113.7\"\nserver_pubkey = \"{key_hex}\"\nrelay_port = 21117\n"
        );
        let cfg = resolve_server_config(Some(toml)).unwrap();
        assert_eq!(cfg.server_pubkey_hex, key_hex);
        assert_eq!(cfg.relay_port, 21117);
        assert!(cfg.rendezvous_port > 0);
    }

    #[test]
    fn viewer_api_receives_a_frame_sends_input_and_closes() {
        let (addr, host_id, join, _stop) = start_host("kopi-tubruk-2019");
        let identity = DeviceIdentity::generate().unwrap();
        let stream = std::net::TcpStream::connect(addr).unwrap();
        let session = ViewerSession::open(
            stream,
            &identity,
            host_id,
            "kopi-tubruk-2019",
            None,
            CLIENT_VERSION,
        )
        .unwrap();
        let mut viewer = MobileViewer { session };

        assert_eq!(viewer.display_size(), (64, 48));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while got.is_none() && Instant::now() < deadline {
            viewer.tick().unwrap();
            got = viewer.next_frame(100).unwrap();
        }
        let frame = got.expect("no frame within 5 s");
        assert_eq!(frame.width, 64);
        assert_eq!(frame.height, 48);
        assert_eq!(frame.data.len(), FRAME_LEN);
        assert!(frame.frame_seq >= 1);
        assert_eq!(frame.codec, codec::JPEG, "no H.264 without asking for it");
        assert!(frame.keyframe);

        viewer.send_text("halo".to_owned(), false).unwrap();
        viewer.send_click(1000, 2000, true).unwrap();
        viewer.send_move(32768, 16384).unwrap();
        viewer.send_button(true).unwrap();
        viewer.send_button(false).unwrap();
        viewer.send_key(0x2B, 0, true).unwrap();
        viewer.send_key(0x2B, 0, false).unwrap();
        viewer.send_combo(0x06, 0x01).unwrap();
        viewer.send_view_only(true).unwrap();
        viewer.send_view_only(false).unwrap();
        viewer.send_move_rel(12, -8).unwrap();
        viewer.send_scroll(-120, 0).unwrap();

        let stats = viewer.stats();
        assert!(stats.frames >= 1);
        assert_eq!(stats.codec, codec::JPEG);
        assert_eq!(stats.h264_frames, 0);
        viewer.request_keyframe().unwrap();
        assert_eq!(stats.width, 64);
        assert_eq!(stats.height, 48);
        assert_eq!((stats.displays.len(), stats.current_display), (3, 0));
        assert!(stats.displays[0].primary && !stats.displays[0].all);
        assert!(!stats.displays[1].primary && !stats.displays[1].all);
        assert!(stats.displays[2].all && !stats.displays[2].primary);
        assert_eq!(
            (stats.displays[1].width, stats.displays[1].height),
            (48, 64)
        );
        // The union of (-48..0, 0..64) and (0..64, 0..48) is 112x64.
        assert_eq!(
            (stats.displays[2].width, stats.displays[2].height),
            (112, 64)
        );

        viewer.select_display(1).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while viewer.stats().current_display != 1 && Instant::now() < deadline {
            viewer.next_frame(50).unwrap();
        }
        assert_eq!(viewer.stats().current_display, 1);

        // The synthetic entry is selectable like any other.
        viewer.select_display(2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while viewer.stats().current_display != 2 && Instant::now() < deadline {
            viewer.next_frame(50).unwrap();
        }
        assert_eq!(viewer.stats().current_display, 2);

        viewer.close().unwrap();
        join.join().unwrap();
    }

    #[test]
    fn an_h264_viewer_gets_h264_frames_with_codec_and_keyframe() {
        #[cfg(windows)]
        let available = {
            use deskmate_core::video::h264::{EncoderConfig, H264Encoder};
            H264Encoder::new(EncoderConfig::new(64, 48, 10)).is_ok()
        };
        #[cfg(not(windows))]
        let available = false;

        let (addr, host_id, join, _stop) = start_host("kopi-tubruk-2019");
        let stream = std::net::TcpStream::connect(addr).unwrap();
        let session = ViewerSession::open_with_caps(
            stream,
            &DeviceIdentity::generate().unwrap(),
            host_id,
            "kopi-tubruk-2019",
            None,
            CLIENT_VERSION,
            CLIENT_CAPS_H264,
        )
        .unwrap();
        let mut viewer = MobileViewer { session };

        let mut frames = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < deadline {
            viewer.tick().unwrap();
            if let Some(f) = viewer.next_frame(100).unwrap() {
                frames.push(f);
            }
        }
        assert!(frames.len() >= 3, "only {} frames", frames.len());
        if available {
            assert!(frames.iter().all(|f| f.codec == codec::H264));
            assert!(frames[0].keyframe, "the stream starts with an IDR");
            assert!(frames.windows(2).all(|w| w[1].ts_us > w[0].ts_us));
            let stats = viewer.stats();
            assert_eq!(stats.codec, codec::H264);
            assert_eq!(stats.h264_frames, frames.len() as u64);
        } else {
            assert!(frames.iter().all(|f| f.codec == codec::JPEG));
        }
        viewer.request_keyframe().unwrap();
        viewer.close().unwrap();
        join.join().unwrap();
    }
}
