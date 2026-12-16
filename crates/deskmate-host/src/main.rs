//! `deskmate-host` — the Wekanz Deskmate host (F1-12).
//!
//! * no arguments → the Win32 window + tray (F1-12b): ID, status, Set Password,
//!   Stop, Autostart, Quit.
//! * `--headless` → the same engine without a window (logs to the console).
//! * `--id`, `--set-password`, `--clear-password`, `--version`, `--help` → one
//!   shot commands.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use deskmate_core::auth::PasswordStore;
use deskmate_core::identity::DeviceIdentity;

use deskmate_host::capture::{DxgiSource, FailedSource};
#[cfg(windows)]
use deskmate_host::capture::{HelperBridge, HybridCapture, HybridInput};
use deskmate_host::ui::{WindowConsent, run_window_ui};
use deskmate_host::{
    AlwaysAccept, CaptureFactory, ConsentPrompt, Host, HostConfig, InputFactory, SessionLog,
    VERSION,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A GUI-subsystem exe owns no console. CLI runs (any argument: --headless,
    // --id, --set-password, ...) borrow the terminal they were started from.
    #[cfg(windows)]
    if !args.is_empty() {
        attach_parent_console();
    }
    init_logger(args.is_empty());
    match run(&args) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("deskmate-host: {e}");
            std::process::exit(1);
        }
    }
}

fn usage() -> String {
    format!(
        "deskmate-host {VERSION} — Wekanz Deskmate host\n\
\n\
USAGE:\n\
  deskmate-host                            open the host window (ID, Set Password, Stop, tray)\n\
  deskmate-host --headless [OPTIONS]       run without a window (console/log only)\n\
  deskmate-host --helper-serve <port> <hex>  internal lock-screen helper (host-spawned)\n\
  deskmate-host --id                       print the 9-digit device ID\n\
  deskmate-host --set-password <pw>        store the unattended password (DPAPI)\n\
  deskmate-host --clear-password           forget the stored password\n\
\n\
OPTIONS:\n\
  --rendezvous <ip:port>   rendezvous server (default: from config / build)\n\
  --relay <ip:port>        relay server (default: same host, relay port)\n\
  --fps <n>                stream rate (default 30)\n\
  --quality <n>            JPEG quality 25..85 (default 70)\n\
  --consent                show the 30 s consent dialog after a correct password\n\
  --local-port <n>         port advertised in LOOKUP_OK (default 21116)\n\
  --log-file <path>        session logbook (default: next to the identity)\n\
  --version                print the version\n\
  -h, --help               this text\n"
    )
}

fn identity_path() -> Result<PathBuf, String> {
    deskmate_core::identity::default_identity_path()
        .ok_or_else(|| "cannot resolve the identity path (no HOME/APPDATA)".to_owned())
}

fn parse_addr(text: &str) -> Result<SocketAddr, String> {
    text.to_socket_addrs()
        .map_err(|e| format!("bad address {text:?}: {e}"))?
        .next()
        .ok_or_else(|| format!("bad address {text:?}: no result"))
}

fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return run_host(&[], true);
    }
    match args[0].as_str() {
        "--help" | "-h" => {
            print!("{}", usage());
            Ok(())
        }
        "--version" => {
            println!("deskmate-host {VERSION}");
            Ok(())
        }
        "--id" => {
            let identity =
                DeviceIdentity::load_or_create(&identity_path()?).map_err(|e| e.to_string())?;
            println!("{}", identity.device_id());
            Ok(())
        }
        "--set-password" => {
            let pw = args
                .get(1)
                .ok_or_else(|| "--set-password needs a password".to_owned())?;
            if pw.is_empty() {
                return Err("the password may not be empty".to_owned());
            }
            let store = PasswordStore::default_store()
                .ok_or_else(|| "no password store available".to_owned())?;
            store
                .set(pw)
                .map_err(|e| format!("cannot store the password: {e}"))?;
            println!("password stored");
            Ok(())
        }
        "--clear-password" => {
            let store = PasswordStore::default_store()
                .ok_or_else(|| "no password store available".to_owned())?;
            store
                .clear()
                .map_err(|e| format!("cannot clear the password: {e}"))?;
            println!("password cleared");
            Ok(())
        }
        #[cfg(windows)]
        "--helper-serve" => run_helper_serve(&args[1..]),
        "--headless" => run_host(&args[1..], false),
        // A run option as the first argument: the whole slice goes to the parser.
        "--rendezvous" | "--relay" | "--fps" | "--quality" | "--consent" | "--local-port"
        | "--log-file" => run_host(args, true),
        other => Err(format!("unknown option {other} (try --help)")),
    }
}

/// Options shared by the windowed and the headless run.
struct Options {
    rendezvous: SocketAddr,
    relay: SocketAddr,
    server_pubkey: [u8; 32],
    fps: u8,
    quality: u8,
    require_consent: bool,
    local_port: u16,
    log_file: Option<PathBuf>,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    // Defaults from the core config ladder (env → config.toml → build default).
    let server = deskmate_core::config::resolve_from_process().map_err(|e| e.to_string())?;
    let mut rendezvous = format!("{}:{}", server.host, server.rendezvous_port);
    let mut relay = format!("{}:{}", server.host, server.relay_port);
    let mut fps = 30u8;
    let mut quality = 70u8;
    let mut require_consent = false;
    let mut local_port = 21116u16;
    let mut log_file: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let next = |i: usize, name: &str| -> Result<String, String> {
            args.get(i + 1)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match args[i].as_str() {
            "--rendezvous" => {
                rendezvous = next(i, "--rendezvous")?;
                i += 2;
            }
            "--relay" => {
                relay = next(i, "--relay")?;
                i += 2;
            }
            "--fps" => {
                fps = next(i, "--fps")?
                    .parse()
                    .map_err(|_| "bad --fps".to_owned())?;
                i += 2;
            }
            "--quality" => {
                quality = next(i, "--quality")?
                    .parse()
                    .map_err(|_| "bad --quality".to_owned())?;
                i += 2;
            }
            "--local-port" => {
                local_port = next(i, "--local-port")?
                    .parse()
                    .map_err(|_| "bad --local-port".to_owned())?;
                i += 2;
            }
            "--log-file" => {
                log_file = Some(PathBuf::from(next(i, "--log-file")?));
                i += 2;
            }
            "--consent" => {
                require_consent = true;
                i += 1;
            }
            other => return Err(format!("unknown option {other} (try --help)")),
        }
    }

    Ok(Options {
        rendezvous: parse_addr(&rendezvous)?,
        relay: parse_addr(&relay)?,
        server_pubkey: server.server_pubkey,
        fps,
        quality,
        require_consent,
        local_port,
        log_file,
    })
}

/// One windowed host per session: a named mutex held for the process lifetime.
///
/// `false` = another copy already owns the mutex (the caller must exit).
#[cfg(windows)]
fn claim_single_instance() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::PCWSTR;

    let name: Vec<u16> = std::ffi::OsStr::new("Local\\WekanzDeskmateHost")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: NUL-terminated wide name alive for the call; no security attrs.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) };
    match handle {
        Ok(h) => {
            // SAFETY: GetLastError directly after a Win32 call is the documented
            // way to read CreateMutexW's "already exists" result.
            let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            if exists {
                // SAFETY: closes the handle we just opened; the mutex stays with
                // the first instance.
                let _ = unsafe { CloseHandle(h) };
                false
            } else {
                // HANDLE is a plain Copy wrapper (no Drop): not closing it keeps
                // the mutex held for the whole process lifetime.
                true
            }
        }
        // If the mutex cannot be created, start anyway rather than refuse to run.
        Err(_) => true,
    }
}

/// GUI-subsystem builds have no console; a CLI run borrows its terminal's.
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

    // SAFETY: plain console attach; no pointers, a missing parent is ignored.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn run_host(args: &[String], windowed: bool) -> Result<(), String> {
    // A second windowed host would park a second relay connection for the same
    // ID and the two copies steal each other's bridges (F2-13). One copy only.
    #[cfg(windows)]
    if windowed && !claim_single_instance() {
        // A second launch brings the running window to the front (U-1).
        if !deskmate_host::ui::signal_existing_window() {
            eprintln!("Wekanz Deskmate host is already running — check the system tray icon.");
        }
        return Ok(());
    }
    let _ = windowed;
    let options = parse_options(args)?;
    let ident_path = identity_path()?;
    let identity = DeviceIdentity::load_or_create(&ident_path).map_err(|e| e.to_string())?;
    let id = identity.device_id();
    let store =
        PasswordStore::default_store().ok_or_else(|| "no password store available".to_owned())?;
    let log_path = options.log_file.clone().unwrap_or_else(|| {
        ident_path
            .parent()
            .map(|p| p.join("sessions.log"))
            .unwrap_or_else(|| PathBuf::from("sessions.log"))
    });

    let allowlist_path = ident_path
        .parent()
        .map(|p| p.join(deskmate_host::allowlist::FILE_NAME))
        .unwrap_or_else(|| PathBuf::from(deskmate_host::allowlist::FILE_NAME));

    let display = display_size();
    #[cfg(windows)]
    let bridge = HelperBridge::new(display);
    #[cfg(windows)]
    let (capture, input): (CaptureFactory, InputFactory) = {
        let bridge_capture = bridge.clone();
        let capture: CaptureFactory = Arc::new(move || {
            let local: Box<dyn deskmate_host::FrameSource + Send> = match DxgiSource::open() {
                Ok(source) => Box::new(source),
                Err(e) => {
                    log::error!("cannot open DXGI capture: {e}");
                    Box::new(FailedSource {
                        error: e.to_string(),
                    })
                }
            };
            Box::new(HybridCapture::new(local, bridge_capture.clone()))
        });
        let bridge_input = bridge.clone();
        let input: InputFactory = Arc::new(move || {
            Box::new(HybridInput::new(make_input(), bridge_input.clone()))
                as Box<dyn deskmate_core::input::InputSink + Send>
        });
        (capture, input)
    };
    #[cfg(not(windows))]
    let (capture, input): (CaptureFactory, InputFactory) = {
        let capture: CaptureFactory = Arc::new(|| match DxgiSource::open() {
            Ok(source) => Box::new(source) as Box<dyn deskmate_host::FrameSource + Send>,
            Err(e) => {
                log::error!("cannot open DXGI capture: {e}");
                Box::new(FailedSource {
                    error: e.to_string(),
                })
            }
        });
        let input: InputFactory = Arc::new(make_input);
        (capture, input)
    };
    let config = HostConfig {
        rendezvous: options.rendezvous,
        relay: options.relay,
        server_pubkey: options.server_pubkey,
        local_port: options.local_port,
        ttl_s: 90,
        fps: options.fps,
        quality: options.quality,
        require_consent: options.require_consent,
        display,
        allowlist_path: Some(allowlist_path.clone()),
        ..HostConfig::new(options.rendezvous, options.relay)
    };
    // Windowed: the consent dialog is the Win32 window. Headless: accept.
    let consent: Arc<dyn ConsentPrompt> = if windowed {
        Arc::new(WindowConsent)
    } else {
        Arc::new(AlwaysAccept)
    };

    let host = Arc::new(Host::new(
        Arc::new(identity),
        config,
        store,
        SessionLog::new(&log_path),
        consent,
        capture,
        input,
    ));

    println!("deskmate-host {VERSION}");
    println!("ID        : {id}");
    println!(
        "rendezvous: {}   relay: {}",
        options.rendezvous, options.relay
    );
    println!("log       : {}", log_path.display());
    println!("allowlist : {}", allowlist_path.display());
    if !host.has_password() {
        println!("password  : (not set — viewers will be refused until one is set)");
    }

    if windowed {
        run_window_ui(Arc::clone(&host))?;
    }

    let result = host.serve().map_err(|e| e.to_string());
    // When serve() returns (Quit, or a fatal error), the window should go too.
    host.quit_handle().store(true, Ordering::SeqCst);
    #[cfg(windows)]
    bridge.shutdown();
    result
}

#[cfg(windows)]
fn run_helper_serve(args: &[String]) -> Result<(), String> {
    let port_text = args
        .first()
        .ok_or_else(|| "--helper-serve needs <port> <token-hex>".to_owned())?;
    let token_hex = args
        .get(1)
        .ok_or_else(|| "--helper-serve needs <port> <token-hex>".to_owned())?;
    let port: u16 = port_text
        .parse()
        .map_err(|_| format!("bad --helper-serve port {port_text:?}"))?;
    if token_hex.len() != 32 {
        return Err("--helper-serve token must be 32 hex chars".to_owned());
    }
    let mut token = [0u8; 16];
    for i in 0..16 {
        token[i] = u8::from_str_radix(&token_hex[2 * i..2 * i + 2], 16)
            .map_err(|_| "--helper-serve token is not hex".to_owned())?;
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("bind helper listener 127.0.0.1:{port}: {e}"))?;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    deskmate_core::helper_link::serve(listener, token, stop);
    Ok(())
}
#[cfg(windows)]
fn make_input() -> Box<dyn deskmate_core::input::InputSink + Send> {
    Box::new(deskmate_core::input::windows::WindowsInput::new())
}

#[cfg(not(windows))]
fn make_input() -> Box<dyn deskmate_core::input::InputSink + Send> {
    Box::new(deskmate_core::input::RecordingSink::new())
}

#[cfg(windows)]
fn display_size() -> (u16, u16) {
    let (w, h) = deskmate_core::input::windows::screen_size();
    (
        w.clamp(0, u16::MAX as i32) as u16,
        h.clamp(0, u16::MAX as i32) as u16,
    )
}

#[cfg(not(windows))]
fn display_size() -> (u16, u16) {
    (1920, 1080)
}

/// Log to stderr, or — for the windowed host, which owns no console — to
/// `host.log` next to the identity (truncated at each start, so it cannot
/// grow without bound). The log never holds passwords or screen content.
fn init_logger(windowed: bool) {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if windowed
        && let Ok(identity) = identity_path()
        && let Some(dir) = identity.parent()
        && let Ok(file) = std::fs::File::create(dir.join("host.log"))
    {
        builder.target(env_logger::Target::Pipe(Box::new(file)));
    }
    builder.init();
}
