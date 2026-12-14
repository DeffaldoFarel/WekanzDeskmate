//! `deskmate-server` — rendezvous + relay (ADR-0001).
//!
//! Fase 0: argument parsing, logging and `--check-config` only. The UDP/TCP
//! listeners land in Fase 1.

use std::process::ExitCode;

use deskmate_core::config::{self, ServerConfig};
use log::LevelFilter;

const USAGE: &str = "\
deskmate-server — rendezvous + relay untuk Wekanz Deskmate

USAGE:
    deskmate-server [OPTIONS]

OPTIONS:
    --version       Cetak versi lalu keluar
    --check-config  Resolve konfigurasi server, cetak (pubkey ter-mask), keluar
    -h, --help      Cetak bantuan ini

ENV:
    DESKMATE_LOG                  level log: error|warn|info|debug|trace (default: info)
    DESKMATE_SERVER               host atau host:port (override rendezvous)
    DESKMATE_SERVER_PUBKEY        64 hex — kunci publik server yang dipin (X-7)
    DESKMATE_RELAY_PORT           port relay (default 21117)
";

/// What the command line asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Run,
    Version,
    Help,
    CheckConfig,
}

fn parse_args(args: &[String]) -> Result<Action, String> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => Ok(Action::Run),
        ["--version"] | ["-V"] => Ok(Action::Version),
        ["--help"] | ["-h"] => Ok(Action::Help),
        ["--check-config"] => Ok(Action::CheckConfig),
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
        deskmate_core::VERSION
    );

    match action {
        Action::Version => {
            println!("deskmate-server {}", deskmate_core::VERSION);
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
        Action::Run => {
            log::info!("belum ada listener di Fase 0 (lihat docs/tasks/phase-0.md)");
            println!(
                "deskmate-server {} — belum ada listener di Fase 0",
                deskmate_core::VERSION
            );
            ExitCode::SUCCESS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn no_args_runs() {
        assert_eq!(parse_args(&[]), Ok(Action::Run));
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
