//! `deskmate-host` — headless host CLI (F1-12a).
//!
//! The Win32 window, tray icon and dialogs come in F1-12b; this binary already
//! runs a usable host: it loads the identity, prints the ID, sets the password
//! (DPAPI), registers with the rendezvous, parks on the relay and serves one
//! viewer at a time.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;

use deskmate_core::auth::PasswordStore;
use deskmate_core::identity::DeviceIdentity;

use deskmate_host::capture::{DxgiSource, FailedSource};
use deskmate_host::{
    AlwaysAccept, CaptureFactory, Host, HostConfig, InputFactory, SessionLog, VERSION,
};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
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
        "deskmate-host {VERSION} — Wekanz Deskmate host (headless)\n\
\n\
USAGE:\n\
  deskmate-host --id                       print the 9-digit device ID\n\
  deskmate-host --set-password <pw>        store the unattended password (DPAPI)\n\
  deskmate-host --clear-password           forget the stored password\n\
  deskmate-host [OPTIONS]                  run the host until Ctrl+C / --quit\n\
\n\
OPTIONS (run):\n\
  --rendezvous <ip:port>   rendezvous server (default: from config / build)\n\
  --relay <ip:port>        relay server (default: same host, relay port)\n\
  --fps <n>                stream rate (default 10)\n\
  --quality <n>            JPEG quality 25..85 (default 70)\n\
  --consent                show a consent prompt after a correct password\n\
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
        return run_host(&[]);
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
        other => run_host(&args[1..]).map_err(|e| format!("{other}: {e}")),
    }
}

fn run_host(args: &[String]) -> Result<(), String> {
    // Defaults from the core config ladder (env → config.toml → build default).
    let server = deskmate_core::config::resolve_from_process().map_err(|e| e.to_string())?;
    let mut rendezvous = format!("{}:{}", server.host, server.rendezvous_port);
    let mut relay = format!("{}:{}", server.host, server.relay_port);
    let mut fps = 10u8;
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

    let rendezvous = parse_addr(&rendezvous)?;
    let relay = parse_addr(&relay)?;
    let ident_path = identity_path()?;
    let identity = DeviceIdentity::load_or_create(&ident_path).map_err(|e| e.to_string())?;
    let id = identity.device_id();
    let store =
        PasswordStore::default_store().ok_or_else(|| "no password store available".to_owned())?;
    let log_path = log_file.unwrap_or_else(|| {
        ident_path
            .parent()
            .map(|p| p.join("sessions.log"))
            .unwrap_or_else(|| PathBuf::from("sessions.log"))
    });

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

    let config = HostConfig {
        rendezvous,
        relay,
        local_port,
        ttl_s: 90,
        fps,
        quality,
        require_consent,
        display: display_size(),
        ..HostConfig::new(rendezvous, relay)
    };

    let host = Host::new(
        Arc::new(identity),
        config,
        store,
        SessionLog::new(&log_path),
        Arc::new(AlwaysAccept),
        capture,
        input,
    );
    println!("deskmate-host {VERSION}");
    println!("ID       : {id}");
    println!("rendezvous: {rendezvous}   relay: {relay}");
    println!("log      : {}", log_path.display());
    if !host.has_password() {
        println!("password : (not set — viewers will be refused; run --set-password)");
    }
    host.serve().map_err(|e| e.to_string())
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
