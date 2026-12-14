//! `deskmate-server` — rendezvous + relay untuk Wekanz Deskmate (ADR-0001).
//!
//! Fase 1: rendezvous UDP 21116 (`REGISTER`, `LOOKUP`). Relay TCP 21117 ada di
//! F1-7.

use std::net::UdpSocket;
use std::process::ExitCode;

use deskmate_core::config::{self, ServerConfig};
use deskmate_server::{RateGate, Rendezvous};
use log::LevelFilter;

const USAGE: &str = "\
deskmate-server — rendezvous + relay untuk Wekanz Deskmate

USAGE:
    deskmate-server [OPTIONS]

OPTIONS:
    --version       Cetak versi lalu keluar
    --check-config  Resolve konfigurasi server, cetak (pubkey ter-mask), keluar
    --bind ADDR     Alamat UDP untuk rendezvous (default 0.0.0.0:21116)
    -h, --help      Cetak bantuan ini

ENV:
    DESKMATE_LOG                  level log: error|warn|info|debug|trace (default: info)
    DESKMATE_SERVER               host atau host:port (override rendezvous)
    DESKMATE_SERVER_PUBKEY        64 hex — kunci publik server yang dipin (X-7)
    DESKMATE_RELAY_PORT           port relay (default 21117)
";

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Run { bind: String },
    Version,
    Help,
    CheckConfig,
}

/// Default bind address for the rendezvous service.
const DEFAULT_BIND: &str = "0.0.0.0:21116";

fn parse_args(args: &[String]) -> Result<Action, String> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => Ok(Action::Run {
            bind: DEFAULT_BIND.to_owned(),
        }),
        ["--version"] | ["-V"] => Ok(Action::Version),
        ["--help"] | ["-h"] => Ok(Action::Help),
        ["--check-config"] => Ok(Action::CheckConfig),
        ["--bind", addr] if !addr.trim().is_empty() => Ok(Action::Run {
            bind: (*addr).to_owned(),
        }),
        ["--bind"] => Err("--bind butuh argumen alamat".to_owned()),
        other => Err(format!("argumen tidak dikenal: {other:?}")),
    }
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

fn serve(bind: &str) -> ExitCode {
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
    log::info!("rendezvous mendengarkan di {local} (udp) — relay tcp menyusul di F1-7");

    let mut service = Rendezvous::new(RateGate::default_gate());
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
        Action::Run { bind } => serve(&bind),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn no_args_runs_on_the_default_bind() {
        assert_eq!(
            parse_args(&[]),
            Ok(Action::Run {
                bind: DEFAULT_BIND.to_owned()
            })
        );
    }

    #[test]
    fn custom_bind_is_accepted() {
        assert_eq!(
            parse_args(&args(&["--bind", "127.0.0.1:21116"])),
            Ok(Action::Run {
                bind: "127.0.0.1:21116".to_owned()
            })
        );
    }

    #[test]
    fn bind_without_a_value_is_an_error() {
        assert!(parse_args(&args(&["--bind"])).is_err());
        assert!(parse_args(&args(&["--bind", "  "])).is_err());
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
