//! `deskmate-viewer` — CLI viewer (F1-13).
//!
//! ```text
//! deskmate-viewer --connect 123456789 --password 'kopi-tubruk'
//! ```
//!
//! LOOKUP → (relay) → handshake → frames: prints `fps`, `latensi p95`, `bytes`
//! every second, writes the newest frame to `frame.jpg` (and with `--h264
//! <file>` the H.264 stream as raw Annex-B, ADR-0009), and ends with `BYE`
//! when Ctrl-C is pressed (or after `--frames N` / `--duration S`).

use std::collections::VecDeque;
use std::io::Write;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use deskmate_core::identity::DeviceIdentity;
use deskmate_core::protocol::msg::{DisplayEntry, codec};
use deskmate_core::transport::{ConnectConfig, Link, PunchConfig, connect};
use deskmate_viewer::{CLIENT_CAPS, CLIENT_CAPS_H264, VERSION, ViewerError, ViewerSession};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("deskmate-viewer: {e}");
            std::process::exit(1);
        }
    }
}

fn usage() -> String {
    format!(
        "deskmate-viewer {VERSION} — Wekanz Deskmate viewer (CLI)\n\
\n\
USAGE:\n\
  deskmate-viewer --connect <id> --password <pw> [OPTIONS]\n\
\n\
REQUIRED:\n\
  --connect <id>           9-digit host device ID\n\
  --password <pw>          host password (or env DESKMATE_PASSWORD)\n\
\n\
OPTIONS:\n\
  --rendezvous <ip:port>   rendezvous server (default: from config / build)\n\
  --relay <ip:port>        relay server (default: same host, relay port)\n\
  --type <text>            type this text on the host once the session opens\n\
  --enter                  press Enter after --type\n\
  --display <n|all>      show display n of the host (1 = primary), or\n\
                           `all` for one picture around every monitor\n\
  --click <x> <y>          move the mouse to pixel (x, y) of that display and\n\
                           left-click once\n\
  --out <path>             where to write the newest frame (default frame.jpg)\n\
  --max-edge <n>           ask the host to scale the picture to this longest\n\
                           edge in pixels (e.g. 1920 for 1080p; VIDEO_OPTIONS)\n\
  --h264 <path>            ask the host for H.264 (ADR-0009) and write the\n\
                           stream to this file as raw Annex-B (plays with\n\
                           `ffplay -f h264 <path>`); JPEG frames (lock\n\
                           screen, fallback) still go to --out\n\
  --save-every <n>         write the frame every n-th frame (default 15; 1 = all)\n\
  --frames <n>             stop after n assembled frames\n\
  --duration <secs>        stop after this many seconds\n\
  --punch                  try hole punching first (default: relay first, the\n\
                           host parks on the relay only for now)\n\
  --identity <path>        viewer identity file\n\
  --version                print the version\n\
  -h, --help               this text\n"
    )
}

struct Options {
    host_id: [u8; 9],
    password: String,
    rendezvous: SocketAddr,
    relay: SocketAddr,
    server_pubkey: [u8; 32],
    out: PathBuf,
    h264: Option<PathBuf>,
    max_edge: Option<u16>,
    save_every: u64,
    max_frames: Option<u64>,
    max_duration: Option<Duration>,
    punch: bool,
    identity: Option<PathBuf>,
    type_text: Option<String>,
    enter: bool,
    click: Option<(i32, i32)>,
    display: Option<DisplayChoice>,
}

/// `--display`: a 1-based number, or `all` (the synthetic entry, ADR-0008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayChoice {
    Number(u8),
    All,
}

fn parse_display(text: &str) -> Result<DisplayChoice, String> {
    if text == "all" {
        return Ok(DisplayChoice::All);
    }
    match text.parse() {
        Ok(n) if n >= 1 => Ok(DisplayChoice::Number(n)),
        _ => Err("--display must be 1..255 or `all`".to_owned()),
    }
}

fn parse_addr(text: &str) -> Result<SocketAddr, String> {
    text.to_socket_addrs()
        .map_err(|e| format!("bad address {text:?}: {e}"))?
        .next()
        .ok_or_else(|| format!("bad address {text:?}: no result"))
}

fn parse_id(text: &str) -> Result<[u8; 9], String> {
    if text.len() != 9 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("host ID harus 9 digit angka, dapat {text:?}"));
    }
    let mut id = [0u8; 9];
    id.copy_from_slice(text.as_bytes());
    Ok(id)
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let server = deskmate_core::config::resolve_from_process().map_err(|e| e.to_string())?;
    let mut rendezvous = format!("{}:{}", server.host, server.rendezvous_port);
    let mut relay = format!("{}:{}", server.host, server.relay_port);
    let mut host_id: Option<[u8; 9]> = None;
    let mut password: Option<String> = std::env::var("DESKMATE_PASSWORD").ok();
    let mut out = PathBuf::from("frame.jpg");
    let mut h264: Option<PathBuf> = None;
    let mut max_edge: Option<u16> = None;
    let mut save_every = 15u64;
    let mut max_frames = None;
    let mut max_duration = None;
    let mut punch = false;
    let mut identity = None;
    let mut type_text: Option<String> = None;
    let mut enter = false;
    let mut click: Option<(i32, i32)> = None;
    let mut display: Option<DisplayChoice> = None;

    let mut i = 0;
    while i < args.len() {
        let next = |i: usize, name: &str| -> Result<String, String> {
            args.get(i + 1)
                .cloned()
                .ok_or_else(|| format!("{name} butuh nilai"))
        };
        match args[i].as_str() {
            "--connect" => {
                host_id = Some(parse_id(&next(i, "--connect")?)?);
                i += 2;
            }
            "--password" => {
                password = Some(next(i, "--password")?);
                i += 2;
            }
            "--rendezvous" => {
                rendezvous = next(i, "--rendezvous")?;
                i += 2;
            }
            "--relay" => {
                relay = next(i, "--relay")?;
                i += 2;
            }
            "--out" => {
                out = PathBuf::from(next(i, "--out")?);
                i += 2;
            }
            "--h264" => {
                h264 = Some(PathBuf::from(next(i, "--h264")?));
                i += 2;
            }
            "--max-edge" => {
                let n: u16 = next(i, "--max-edge")?
                    .parse()
                    .map_err(|_| "bad --max-edge".to_owned())?;
                max_edge = Some(n);
                i += 2;
            }
            "--save-every" => {
                save_every = next(i, "--save-every")?
                    .parse()
                    .map_err(|_| "bad --save-every".to_owned())?;
                i += 2;
            }
            "--frames" => {
                let n: u64 = next(i, "--frames")?
                    .parse()
                    .map_err(|_| "bad --frames".to_owned())?;
                max_frames = Some(n);
                i += 2;
            }
            "--duration" => {
                let s: u64 = next(i, "--duration")?
                    .parse()
                    .map_err(|_| "bad --duration".to_owned())?;
                max_duration = Some(Duration::from_secs(s));
                i += 2;
            }
            "--punch" => {
                punch = true;
                i += 1;
            }
            "--type" => {
                type_text = Some(next(i, "--type")?);
                i += 2;
            }
            "--enter" => {
                enter = true;
                i += 1;
            }
            "--click" => {
                let xs = next(i, "--click")?;
                let ys = args
                    .get(i + 2)
                    .cloned()
                    .ok_or_else(|| "--click butuh dua angka".to_owned())?;
                let x: i32 = xs.parse().map_err(|_| "bad --click x".to_owned())?;
                let y: i32 = ys.parse().map_err(|_| "bad --click y".to_owned())?;
                click = Some((x, y));
                i += 3;
            }
            "--display" => {
                display = Some(parse_display(&next(i, "--display")?)?);
                i += 2;
            }
            "--identity" => {
                identity = Some(PathBuf::from(next(i, "--identity")?));
                i += 2;
            }
            other => return Err(format!("unknown option {other} (try --help)")),
        }
    }

    let host_id = host_id.ok_or_else(|| "--connect <id> is required".to_owned())?;
    let password = password
        .ok_or_else(|| "--password <pw> (or env DESKMATE_PASSWORD) is required".to_owned())?;
    if password.is_empty() {
        return Err("the password cannot be empty".to_owned());
    }
    Ok(Options {
        host_id,
        password,
        rendezvous: parse_addr(&rendezvous)?,
        relay: parse_addr(&relay)?,
        server_pubkey: server.server_pubkey,
        out,
        h264,
        max_edge,
        save_every: save_every.max(1),
        max_frames,
        max_duration,
        punch,
        identity,
        type_text,
        enter,
        click,
        display,
    })
}

/// Switch to display `n` (1-based), or to `all`, and wait until the host
/// confirms it.
fn select_display(
    session: &mut ViewerSession,
    choice: DisplayChoice,
) -> Result<(u16, u16), String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut asked = false;
    while Instant::now() < deadline {
        let list = session.displays();
        let real = list
            .displays
            .iter()
            .filter(|d| d.flags & DisplayEntry::ALL == 0)
            .count();
        if !list.displays.is_empty() {
            let index = match choice {
                DisplayChoice::Number(n) => {
                    let Some(entry) = list.displays.get(usize::from(n - 1)) else {
                        return Err(format!("the host has {real} display(s), not {n}"));
                    };
                    if entry.flags & DisplayEntry::ALL != 0 {
                        return Err(format!(
                            "display {n} is the `all displays` picture; use --display all"
                        ));
                    }
                    n - 1
                }
                DisplayChoice::All => {
                    match list
                        .displays
                        .iter()
                        .position(|d| d.flags & DisplayEntry::ALL != 0)
                    {
                        Some(i) => i as u8,
                        None => {
                            return Err("the host has no `all displays` entry (needs 2+ monitors)"
                                .to_owned());
                        }
                    }
                }
            };
            let entry = &list.displays[usize::from(index)];
            if list.current == index {
                return Ok((entry.width, entry.height));
            }
            if !asked {
                asked = true;
                session.select_display(index).map_err(|e| e.to_string())?;
            }
        }
        session
            .next_frame(Duration::from_millis(50))
            .map_err(|e| e.to_string())?;
    }
    Err("the host did not switch displays (older version?)".to_owned())
}

fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{}", usage());
        return Ok(());
    }
    if args.iter().any(|a| a == "--version") {
        println!("deskmate-viewer {VERSION}");
        return Ok(());
    }
    let options = parse_options(args)?;

    let identity_path = options
        .identity
        .clone()
        .unwrap_or_else(default_viewer_identity_path);
    let identity = DeviceIdentity::load_or_create(&identity_path)
        .map_err(|e| format!("identitas viewer {}: {e}", identity_path.display()))?;
    let host_id_text = String::from_utf8_lossy(&options.host_id).to_string();
    println!("deskmate-viewer {VERSION}");
    println!("viewer ID : {}", identity.device_id());
    println!("host ID   : {host_id_text}");
    println!(
        "rendezvous: {}   relay: {}",
        options.rendezvous, options.relay
    );

    let cfg = ConnectConfig {
        rendezvous: options.rendezvous,
        relay: options.relay,
        server_pubkey: options.server_pubkey,
        punch: PunchConfig::fast(),
        force_relay: !options.punch,
    };
    let session_id: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        | 1;
    let (stream, host_pubkey, path_label) = match connect(options.host_id, session_id, &cfg) {
        Ok(Link::Relay {
            stream,
            host_pubkey,
            ..
        }) => (stream, host_pubkey, "relay"),
        Ok(Link::Direct { socket, .. }) => {
            drop(socket);
            return Err(
                "the P2P (UDP) path is not supported by the host yet (the host only parks on the relay); use --relay"
                    .to_owned(),
            );
        }
        Err(e) => {
            return Err(match &e {
                deskmate_core::transport::ConnectError::PeerOffline => format!(
                    "host {host_id_text} is not registered with the rendezvous server ({e}) — the host is offline or the ID is wrong"
                ),
                other => format!("lookup/relay failed: {other}"),
            });
        }
    };
    println!("jalur     : {path_label}");

    let caps = if options.h264.is_some() {
        CLIENT_CAPS_H264
    } else {
        CLIENT_CAPS
    };
    let mut session = match ViewerSession::open_with_caps(
        stream,
        &identity,
        options.host_id,
        &options.password,
        Some(host_pubkey),
        VERSION,
        caps,
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("deskmate-viewer: {e}");
            std::process::exit(e.exit_code());
        }
    };
    println!(
        "session   : open — host {}×{} px",
        session.display().0,
        session.display().1
    );

    if let Some(edge) = options.max_edge {
        // Quality 0 = leave it to the host.
        if let Err(e) = session.set_video_options(edge, 0) {
            eprintln!("deskmate-viewer: failed to send video options: {e}");
            std::process::exit(e.exit_code());
        }
        println!("video     : max edge {edge} px diminta");
    }
    let mut shown = session.display();
    if let Some(choice) = options.display {
        match select_display(&mut session, choice) {
            Ok(size) => {
                shown = size;
                match choice {
                    DisplayChoice::Number(n) => {
                        println!("display   : {n} ({}×{} px)", size.0, size.1)
                    }
                    DisplayChoice::All => {
                        println!("display   : all ({}×{} px)", size.0, size.1)
                    }
                }
            }
            Err(e) => {
                eprintln!("deskmate-viewer: {e}");
                std::process::exit(1);
            }
        }
    }

    // One-shot input actions (used by the F1-14 end-to-end input test).
    if let Some(text) = options.type_text.as_deref() {
        if let Err(e) = session.send_text(text, options.enter) {
            eprintln!("deskmate-viewer: failed to send text: {e}");
            std::process::exit(e.exit_code());
        }
        println!(
            "input     : mengetik {} karakter{}",
            text.chars().count(),
            if options.enter { " + Enter" } else { "" }
        );
    }
    if let Some((px, py)) = options.click {
        let (w, h) = shown;
        let w = i32::from(w.max(1));
        let h = i32::from(h.max(1));
        let nx = ((px.clamp(0, w - 1) as i64 * 65535) / i64::from((w - 1).max(1))) as u16;
        let ny = ((py.clamp(0, h - 1) as i64 * 65535) / i64::from((h - 1).max(1))) as u16;
        if let Err(e) = session.send_click(nx, ny, true) {
            eprintln!("deskmate-viewer: failed to send click: {e}");
            std::process::exit(e.exit_code());
        }
        println!("input     : klik di ({px}, {py}) px → normal ({nx}, {ny})");
    }

    // Ctrl-C → clean BYE.
    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&interrupted);
        let _ = ctrlc::set_handler(move || {
            flag.store(true, Ordering::SeqCst);
        });
    }

    let started = Instant::now();
    let mut window_start = started;
    let mut frames_in_window = 0u64;
    let mut frame_times: VecDeque<Instant> = VecDeque::with_capacity(256);
    let mut last_printed = Instant::now();
    let mut saved_once = false;
    let mut last_written_bytes = 0usize;
    let save_every = options.save_every;
    // Raw Annex-B: the access units back to back (ADR-0009).
    let mut h264_out = match &options.h264 {
        Some(path) => Some(std::io::BufWriter::new(
            std::fs::File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?,
        )),
        None => None,
    };
    let mut h264_bytes = 0u64;
    let mut window_bytes = 0u64;

    loop {
        if interrupted.load(Ordering::SeqCst) {
            break;
        }
        if let Some(limit) = options.max_frames
            && session.stats().frames >= limit
        {
            break;
        }
        if let Some(limit) = options.max_duration
            && started.elapsed() >= limit
        {
            break;
        }

        let next = match session.next_frame(Duration::from_millis(50)) {
            Ok(frame) => frame,
            Err(e) => {
                eprintln!("deskmate-viewer: {e}");
                std::process::exit(e.exit_code());
            }
        };
        if let Some(frame) = next {
            let now = Instant::now();
            frames_in_window += 1;
            if frame_times.len() == 256 {
                frame_times.pop_front();
            }
            frame_times.push_back(now);
            window_bytes += frame.data.len() as u64;
            if frame.meta.codec == codec::H264
                && let Some(file) = h264_out.as_mut()
            {
                file.write_all(&frame.data)
                    .map_err(|e| format!("write the H.264 stream: {e}"))?;
                h264_bytes += frame.data.len() as u64;
            }
            let save_now = frame.meta.codec == codec::JPEG
                && (!saved_once || frames_in_window.is_multiple_of(save_every) || save_every == 1);
            if save_now && (frame.data.len() != last_written_bytes || !saved_once) {
                write_frame(&options.out, &frame.data)?;
                last_written_bytes = frame.data.len();
                saved_once = true;
            }
            if session.stats().frames == 1
                && let Some(cfg) = session.video_config()
            {
                println!(
                    "video     : {}×{} codec={} fps_target={} (pertama kali frame tiba setelah {:.0} ms)",
                    cfg.width,
                    cfg.height,
                    cfg.codec,
                    cfg.fps_target,
                    started.elapsed().as_secs_f64() * 1000.0
                );
            }
        }

        let now = Instant::now();
        if let Err(e) = session.tick(now) {
            eprintln!("deskmate-viewer: {e}");
            std::process::exit(e.exit_code());
        }

        if now.duration_since(last_printed) >= Duration::from_secs(1) {
            let elapsed = now.duration_since(window_start).as_secs_f64().max(0.001);
            let fps = frames_in_window as f64 / elapsed;
            let p95 = session
                .rtt_p95_ms()
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".to_owned());
            let last = session
                .rtt_last_ms()
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".to_owned());
            let stats = session.stats();
            // Bitrate of this one-second window (the average is in the summary).
            let kbps = (window_bytes as f64 * 8.0) / (elapsed * 1000.0);
            let codec_now = session.video_config().map_or(0xFF, |c| c.codec);
            println!(
                "t={:.0}s fps={fps:.1} latensi p95={p95} ms last={last} ms bitrate={kbps:.0} kbit/s codec={codec_now} frame={} bytes={}",
                now.duration_since(started).as_secs_f64(),
                stats.frames,
                stats.bytes
            );
            window_bytes = 0;
            frames_in_window = 0;
            window_start = now;
            last_printed = now;
        }
    }

    // Clean end: BYE (so the host is not "busy" for 30 s).
    let bye = session.close(
        0,
        if interrupted.load(Ordering::SeqCst) {
            "viewer ctrl-c"
        } else {
            "viewer selesai"
        },
    );
    if let Err(e) = bye {
        eprintln!("deskmate-viewer: failed to send BYE: {e}");
    }

    if let Some(mut file) = h264_out.take() {
        file.flush()
            .map_err(|e| format!("write the H.264 stream: {e}"))?;
    }
    let stats = session.stats();
    let total = started.elapsed().as_secs_f64().max(0.001);
    let fps = stats.frames as f64 / total;
    let p95 = session
        .rtt_p95_ms()
        .map(|v| format!("{v:.1} ms"))
        .unwrap_or_else(|| "-".to_owned());
    let mut times: Vec<f64> = frame_times
        .iter()
        .map(|t| t.duration_since(started).as_secs_f64())
        .collect();
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    println!("--- ringkasan ---");
    println!("durasi    : {:.1} s", total);
    println!(
        "frame     : {} ({} byte, {:.1} KiB rata-rata)",
        stats.frames,
        stats.bytes,
        if stats.frames > 0 {
            stats.bytes as f64 / stats.frames as f64 / 1024.0
        } else {
            0.0
        }
    );
    println!(
        "bitrate   : {:.0} kbit/s rata-rata",
        stats.bytes as f64 * 8.0 / (total * 1000.0)
    );
    println!("fps rata  : {fps:.1}");
    let gate = session.gate_stats();
    println!(
        "codec     : {} H.264 ({} IDR), {} JPEG; {} KEYFRAME_REQUEST, {} frame ditahan menunggu IDR",
        stats.h264_frames,
        stats.h264_keyframes,
        stats.jpeg_frames,
        stats.keyframe_requests,
        gate.dropped_waiting_idr
    );
    println!("latensi p95: {p95}");
    println!(
        "fragments : {} received, {} dropped",
        stats.fragments, stats.dropped
    );
    if saved_once {
        println!("frame     : {}", options.out.display());
    } else {
        println!("frame     : (no frame was saved)");
    }
    if let Some(path) = &options.h264 {
        println!("h264      : {} ({h264_bytes} byte)", path.display());
    }
    Ok(())
}

fn write_frame(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("jpg.tmp");
    std::fs::write(&tmp, data).map_err(|e| format!("tulis {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

fn default_viewer_identity_path() -> PathBuf {
    match deskmate_core::identity::default_identity_path() {
        Some(host) => host.with_file_name("viewer-identity.bin"),
        None => PathBuf::from("viewer-identity.bin"),
    }
}

/// Keep `ViewerError` in the public error surface of the binary.
#[allow(dead_code)]
fn _error_is_display(e: ViewerError) -> String {
    e.to_string()
}
