//! `deskmate-server` — rendezvous + relay for Wekanz Deskmate (ADR-0001).
//!
//! Fase 1: rendezvous UDP 21116 (`REGISTER`, `LOOKUP`). Relay TCP 21117 ada di
//! F1-7.

use std::net::UdpSocket;
use std::process::ExitCode;

use deskmate_core::config::{self, ServerConfig};
use deskmate_server::RateGate;
use log::LevelFilter;

const USAGE: &str = "\
deskmate-server — rendezvous + relay for Wekanz Deskmate

USAGE:
    deskmate-server [OPTIONS]

OPTIONS:
    --version       Print the version and exit
    --check-config  Resolve the server config, print it (pubkey masked), exit
    --bind ADDR     UDP address for rendezvous (default 0.0.0.0:21116)
    --relay-bind ADDR  TCP address for the relay (default 0.0.0.0:21117)
    --identity PATH   Server Ed25519 seed file (64 hex); required to serve
    -h, --help      Print this help

ENV:
    DESKMATE_LOG                  log level: error|warn|info|debug|trace (default: info)
    DESKMATE_SERVER               host or host:port (overrides rendezvous)
    DESKMATE_SERVER_PUBKEY        64 hex — the pinned server public key (X-7)
    DESKMATE_RELAY_PORT           relay port (default 21117)
    DESKMATE_SERVER_SEED          server Ed25519 seed (64 hex); alternative to --identity
";

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Run {
        bind: String,
        relay_bind: String,
        identity: Option<String>,
    },
    Version,
    Help,
    CheckConfig,
}

/// Default bind address for the rendezvous service.
const DEFAULT_BIND: &str = "0.0.0.0:21116";
/// Default bind address for the relay.
const DEFAULT_RELAY_BIND: &str = "0.0.0.0:21117";

fn parse_args(args: &[String]) -> Result<Action, String> {
    let mut bind = DEFAULT_BIND.to_owned();
    let mut relay_bind = DEFAULT_RELAY_BIND.to_owned();
    let mut identity: Option<String> = None;
    let mut iter = args.iter().map(String::as_str);

    while let Some(arg) = iter.next() {
        match arg {
            "--version" | "-V" if args.len() == 1 => return Ok(Action::Version),
            "--help" | "-h" if args.len() == 1 => return Ok(Action::Help),
            "--check-config" if args.len() == 1 => return Ok(Action::CheckConfig),
            "--bind" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--bind needs an address argument".to_owned())?;
                if value.trim().is_empty() {
                    return Err("--bind needs an address argument".to_owned());
                }
                bind = value.to_owned();
            }
            "--identity" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--identity needs a path argument".to_owned())?;
                if value.trim().is_empty() {
                    return Err("--identity needs a path argument".to_owned());
                }
                identity = Some(value.to_owned());
            }
            "--relay-bind" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--relay-bind needs an address argument".to_owned())?;
                if value.trim().is_empty() {
                    return Err("--relay-bind needs an address argument".to_owned());
                }
                relay_bind = value.to_owned();
            }
            other => return Err(format!("unknown argument: {other:?}")),
        }
    }
    Ok(Action::Run {
        bind,
        relay_bind,
        identity,
    })
}

/// `DESKMATE_LOG` → level filter. Unknown values fall back to `info` rather
/// than aborting: a typo in a log level must never stop the server.
fn parse_log_level(raw: Option<&str>) -> LevelFilter {
    let Some(text) = raw.map(str::trim).filter(|t| !t.is_empty()) else {
        return LevelFilter::Info;
    };
    text.to_ascii_lowercase()
        .parse()
        .unwrap_or(LevelFilter::Info)
}

fn init_logging() {
    let level = parse_log_level(std::env::var("DESKMATE_LOG").ok().as_deref());
    env_logger::Builder::new()
        .filter_level(level)
        .format_timestamp_secs()
        .init();
}

/// Human-readable config report. The pinned key is always masked (X-7: a
/// secret never lands in a terminal log or a pasted screenshot).
fn format_config(config: &ServerConfig) -> String {
    format!(
        "config ok\n  host             : {host}\n  rendezvous_port  : {rendezvous} (udp+tcp)\n  relay_port       : {relay} (tcp)\n  server_pubkey    : {key} (pinned)\n",
        host = config.host,
        rendezvous = config.rendezvous_port,
        relay = config.relay_port,
        key = config.pubkey_masked(),
    )
}

/// Load the server signing identity (X-7): --identity file (64 hex seed,
/// optionally whitespace/newline terminated) or DESKMATE_SERVER_SEED.
/// The seed is a secret: it is never logged.
fn load_server_identity(
    path: Option<&str>,
) -> Result<deskmate_core::identity::DeviceIdentity, String> {
    let seed_hex = match path {
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("tidak bisa baca --identity {p}: {e}"))?,
        None => std::env::var("DESKMATE_SERVER_SEED")
            .map_err(|_| "a server identity is required: use --identity PATH or env DESKMATE_SERVER_SEED (64 hex)".to_owned())?,
    };
    let seed_text = seed_hex.trim();
    if seed_text.len() != 64 {
        return Err(format!(
            "server seed harus tepat 64 karakter hex, dapat {} (X-7)",
            seed_text.len()
        ));
    }
    let mut seed = [0u8; 32];
    for i in 0..32 {
        seed[i] = u8::from_str_radix(&seed_text[2 * i..2 * i + 2], 16)
            .map_err(|_| format!("server seed bukan hex valid di posisi {}", 2 * i))?;
    }
    Ok(deskmate_core::identity::DeviceIdentity::from_seed(&seed))
}

fn serve(bind: &str, relay_bind: &str, identity_path: Option<&str>) -> ExitCode {
    let identity = match load_server_identity(identity_path) {
        Ok(identity) => identity,
        Err(e) => {
            eprintln!("server identity: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Relay first: a failed TCP bind should stop us before we advertise a
    // rendezvous service that could never bridge anything.
    let relay_listener = match std::net::TcpListener::bind(relay_bind) {
        Ok(listener) => listener,
        Err(e) => {
            log::error!("gagal bind relay {relay_bind}: {e}");
            eprintln!("bind error (relay): {relay_bind}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let relay_addr = match relay_listener.local_addr() {
        Ok(addr) => addr,
        Err(_) => relay_bind
            .parse()
            .unwrap_or_else(|_| "0.0.0.0:21117".parse().expect("valid default")),
    };
    // DeviceIdentity has no Clone: rebuild an equal identity from its file text.
    let relay_identity =
        deskmate_core::identity::DeviceIdentity::from_file_text(&identity.to_file_text())
            .expect("identity just loaded must round-trip");
    let relay = deskmate_server::Relay::with_identity(relay_addr, relay_identity);
    if let Err(e) = relay.serve(relay_listener) {
        log::error!("relay gagal start: {e}");
        eprintln!("relay error: {e}");
        return ExitCode::FAILURE;
    }
    log::info!(
        "relay mendengarkan di {relay_addr} (tcp) — token ttl {} s, max {} sesi",
        deskmate_server::relay::TOKEN_TTL.as_secs(),
        deskmate_server::relay::MAX_SESSIONS
    );

    let socket = match UdpSocket::bind(bind) {
        Ok(socket) => socket,
        Err(e) => {
            log::error!("gagal bind {bind}: {e}");
            eprintln!("bind error: {bind}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let local = socket
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| bind.to_owned());
    log::info!("rendezvous mendengarkan di {local} (udp)");

    let mut service =
        deskmate_server::Rendezvous::with_identity(RateGate::default_gate(), identity);
    match service.serve_udp(&socket, || false) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("loop rendezvous berhenti: {e}");
            eprintln!("server error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let action = match parse_args(&args) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    init_logging();
    log::debug!(
        "deskmate-server {} mulai (args={args:?})",
        deskmate_server::VERSION
    );

    match action {
        Action::Version => {
            println!("deskmate-server {}", deskmate_server::VERSION);
            ExitCode::SUCCESS
        }
        Action::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Action::CheckConfig => match config::resolve_from_process() {
            Ok(config) => {
                log::debug!(
                    "config ter-resolve: host={} rendezvous={} relay={}",
                    config.host,
                    config.rendezvous_port,
                    config.relay_port
                );
                print!("{}", format_config(&config));
                ExitCode::SUCCESS
            }
            Err(error) => {
                log::error!("konfigurasi tidak valid: {error}");
                eprintln!("config error: {error}");
                ExitCode::FAILURE
            }
        },
        Action::Run {
            bind,
            relay_bind,
            identity,
        } => serve(&bind, &relay_bind, identity.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn no_args_runs_on_the_default_binds() {
        assert_eq!(
            parse_args(&[]),
            Ok(Action::Run {
                bind: DEFAULT_BIND.to_owned(),
                relay_bind: DEFAULT_RELAY_BIND.to_owned(),
                identity: None,
            })
        );
    }

    #[test]
    fn custom_binds_are_accepted() {
        assert_eq!(
            parse_args(&args(&["--bind", "127.0.0.1:21116"])),
            Ok(Action::Run {
                bind: "127.0.0.1:21116".to_owned(),
                relay_bind: DEFAULT_RELAY_BIND.to_owned(),
                identity: None,
            })
        );
        assert_eq!(
            parse_args(&args(&[
                "--bind",
                "127.0.0.1:21116",
                "--relay-bind",
                "127.0.0.1:21117",
            ])),
            Ok(Action::Run {
                bind: "127.0.0.1:21116".to_owned(),
                relay_bind: "127.0.0.1:21117".to_owned(),
                identity: None,
            })
        );
    }

    #[test]
    fn relay_bind_alone_is_accepted() {
        assert_eq!(
            parse_args(&args(&["--relay-bind", "0.0.0.0:22000"])),
            Ok(Action::Run {
                bind: DEFAULT_BIND.to_owned(),
                relay_bind: "0.0.0.0:22000".to_owned(),
                identity: None,
            })
        );
    }

    #[test]
    fn bind_without_a_value_is_an_error() {
        assert!(parse_args(&args(&["--bind"])).is_err());
        assert!(parse_args(&args(&["--bind", "  "])).is_err());
        assert!(parse_args(&args(&["--relay-bind"])).is_err());
        assert!(parse_args(&args(&["--relay-bind", "  "])).is_err());
    }

    #[test]
    fn version_and_help_flags() {
        assert_eq!(parse_args(&args(&["--version"])), Ok(Action::Version));
        assert_eq!(parse_args(&args(&["-V"])), Ok(Action::Version));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Action::Help));
        assert_eq!(parse_args(&args(&["-h"])), Ok(Action::Help));
        assert_eq!(
            parse_args(&args(&["--check-config"])),
            Ok(Action::CheckConfig)
        );
    }

    #[test]
    fn unknown_args_are_rejected() {
        assert!(parse_args(&args(&["--nope"])).is_err());
        assert!(parse_args(&args(&["--version", "extra"])).is_err());
        assert!(parse_args(&args(&["check-config"])).is_err());
    }

    #[test]
    fn log_level_defaults_to_info() {
        assert_eq!(parse_log_level(None), LevelFilter::Info);
        assert_eq!(parse_log_level(Some("")), LevelFilter::Info);
        assert_eq!(parse_log_level(Some("   ")), LevelFilter::Info);
    }

    #[test]
    fn log_level_parses_case_insensitively() {
        assert_eq!(parse_log_level(Some("debug")), LevelFilter::Debug);
        assert_eq!(parse_log_level(Some("DEBUG")), LevelFilter::Debug);
        assert_eq!(parse_log_level(Some(" warn ")), LevelFilter::Warn);
        assert_eq!(parse_log_level(Some("error")), LevelFilter::Error);
        assert_eq!(parse_log_level(Some("trace")), LevelFilter::Trace);
        assert_eq!(parse_log_level(Some("off")), LevelFilter::Off);
    }

    #[test]
    fn unknown_log_level_falls_back_to_info() {
        assert_eq!(parse_log_level(Some("verbose")), LevelFilter::Info);
        assert_eq!(parse_log_level(Some("deskmate=debug")), LevelFilter::Info);
    }

    #[test]
    fn config_report_masks_the_pinned_key() {
        let config = ServerConfig {
            host: "host.example".to_owned(),
            rendezvous_port: 21116,
            relay_port: 21117,
            server_pubkey: [0xde; 32],
        };
        let report = format_config(&config);
        assert!(report.contains("host.example"));
        assert!(report.contains("21116"));
        assert!(report.contains("21117"));
        assert!(report.contains("dede…dede"));
        // The full 64-char hex must never show up.
        assert!(!report.contains(&"de".repeat(32)));
        assert!(report.contains("pinned"));
    }
}
