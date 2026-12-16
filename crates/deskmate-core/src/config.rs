//! Server address configuration (X-6, X-7, ADR-0001).
//!
//! This module is the ONLY place in code allowed to name a server host
//! (AGENTS.md rule 5, ADR-0001 "Konfigurasi server tidak di-hardcode").
//!
//! # Resolution ladder
//!
//! Every field resolves independently, highest priority first:
//!
//! 1. runtime env — `DESKMATE_SERVER` (`host` or `host:port`),
//!    `DESKMATE_SERVER_PUBKEY` (64 hex chars), `DESKMATE_RELAY_PORT`
//! 2. user config file — `[server]` table in `config.toml`
//! 3. build-time default — `DESKMATE_DEFAULT_SERVER`,
//!    `DESKMATE_DEFAULT_SERVER_PUBKEY`, `DESKMATE_DEFAULT_RELAY_PORT`
//! 4. fallback — [`FALLBACK_HOST`] / [`DEFAULT_RENDEZVOUS_PORT`] /
//!    [`DEFAULT_RELAY_PORT`]
//!
//! There is no step 5: the server can never tell a client to switch address
//! (ADR-0001), so nothing here is ever filled in from the network.
//!
//! [`resolve`] is pure — all inputs arrive as parameters, so the whole ladder
//! is unit-testable without touching process env or the filesystem. Only
//! [`resolve_from_process`] reads them.

use crate::error::ErrorCode;

/// Fallback host used when nothing else is configured.
pub const FALLBACK_HOST: &str = "deskmate.wekanz.id";

/// Default rendezvous port (UDP + TCP).
pub const DEFAULT_RENDEZVOUS_PORT: u16 = 21116;

/// Default relay port (TCP).
pub const DEFAULT_RELAY_PORT: u16 = 21117;

/// Env var: `host` or `host:port` (rendezvous address override).
pub const ENV_SERVER: &str = "DESKMATE_SERVER";
/// Env var: pinned server public key, 64 hex characters.
pub const ENV_SERVER_PUBKEY: &str = "DESKMATE_SERVER_PUBKEY";
/// Env var: relay port override.
pub const ENV_RELAY_PORT: &str = "DESKMATE_RELAY_PORT";

/// Build-time default server address (`option_env!` — None unless set at compile time).
pub const BUILD_DEFAULT_SERVER: Option<&str> = option_env!("DESKMATE_DEFAULT_SERVER");
/// Build-time default pinned server key.
pub const BUILD_DEFAULT_SERVER_PUBKEY: Option<&str> = option_env!("DESKMATE_DEFAULT_SERVER_PUBKEY");
/// Build-time default relay port.
pub const BUILD_DEFAULT_RELAY_PORT: Option<&str> = option_env!("DESKMATE_DEFAULT_RELAY_PORT");

/// Length of a server public key in bytes.
pub const PUBKEY_LEN: usize = 32;

/// Resolved, validated server connection settings.
///
/// `server_pubkey` is mandatory (X-7): a client never connects without a
/// pinned key, so there is no `Option` here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// Lowercased hostname or IPv4/IPv6 literal (no brackets, no scheme).
    pub host: String,
    /// Rendezvous port (UDP + TCP).
    pub rendezvous_port: u16,
    /// Relay port (TCP).
    pub relay_port: u16,
    /// Pinned server public key (32 bytes).
    pub server_pubkey: [u8; PUBKEY_LEN],
}

impl ServerConfig {
    /// Lowercase hex of the pinned key.
    pub fn pubkey_hex(&self) -> String {
        let mut out = String::with_capacity(PUBKEY_LEN * 2);
        for byte in self.server_pubkey {
            out.push(char::from_digit((byte >> 4) as u32, 16).unwrap_or('0'));
            out.push(char::from_digit((byte & 0x0f) as u32, 16).unwrap_or('0'));
        }
        out
    }

    /// Masked form for logs and `--check-config`: first 4 + last 4 hex chars.
    pub fn pubkey_masked(&self) -> String {
        let hex = self.pubkey_hex();
        format!("{}…{}", &hex[..4], &hex[hex.len() - 4..])
    }
}

/// Invalid or missing configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// Always [`ErrorCode::ConfigInvalid`] today; kept typed for future codes.
    pub code: ErrorCode,
    /// Operator-facing explanation (English, see AGENTS.md).
    pub message: String,
}

impl ConfigError {
    fn invalid(message: impl Into<String>) -> ConfigError {
        ConfigError {
            code: ErrorCode::ConfigInvalid,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ConfigError {}

/// All configuration inputs, passed explicitly so [`resolve`] stays pure.
///
/// `file` is the raw `config.toml` text (`None` = no file / unreadable).
#[derive(Debug, Default, Clone, Copy)]
pub struct Sources<'a> {
    pub env_server: Option<&'a str>,
    pub env_server_pubkey: Option<&'a str>,
    pub env_relay_port: Option<&'a str>,
    pub file: Option<&'a str>,
    pub build_server: Option<&'a str>,
    pub build_server_pubkey: Option<&'a str>,
    pub build_relay_port: Option<&'a str>,
}

/// `[server]` table of `config.toml`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileServer {
    host: Option<String>,
    rendezvous_port: Option<u16>,
    relay_port: Option<u16>,
    server_pubkey: Option<String>,
}

/// Whole `config.toml` (unknown top-level tables are tolerated for forwards compat).
#[derive(Debug, Default, serde::Deserialize)]
struct ConfigFile {
    #[serde(default)]
    server: FileServer,
}

/// Resolve the ladder into a validated [`ServerConfig`].
///
/// Pure: reads no env, no files, no clock.
pub fn resolve(src: &Sources<'_>) -> Result<ServerConfig, ConfigError> {
    let file = match src.file {
        Some(text) if !text.trim().is_empty() => {
            let parsed: ConfigFile = toml::from_str(text)
                .map_err(|e| ConfigError::invalid(format!("config.toml is not valid: {e}")))?;
            parsed.server
        }
        _ => FileServer::default(),
    };

    let env_addr = parse_into(src.env_server, "DESKMATE_SERVER")?;
    let build_addr = parse_into(src.build_server, "DESKMATE_DEFAULT_SERVER")?;

    // Host — env → file → build default → fallback.
    let file_host = file.host.as_deref().and_then(non_empty);
    let host: String = if let Some(h) = env_addr.0.as_deref() {
        h.to_owned()
    } else if let Some(h) = file_host {
        h.to_owned()
    } else if let Some(h) = build_addr.0.as_deref() {
        h.to_owned()
    } else {
        FALLBACK_HOST.to_owned()
    };
    validate_host(&host)?;

    // Rendezvous port — env `host:port` → file → build `host:port` → default.
    let rendezvous_port = match (env_addr.1, file.rendezvous_port, build_addr.1) {
        (Some(p), _, _) => p,
        (None, Some(p), _) => p,
        (None, None, Some(p)) => p,
        (None, None, None) => DEFAULT_RENDEZVOUS_PORT,
    };

    // Relay port — env → file → build → default.
    let relay_port = match src.env_relay_port.and_then(non_empty) {
        Some(raw) => parse_port(raw, ENV_RELAY_PORT)?,
        None => match file.relay_port {
            Some(p) => p,
            None => match src.build_relay_port.and_then(non_empty) {
                Some(raw) => parse_port(raw, "DESKMATE_DEFAULT_RELAY_PORT")?,
                None => DEFAULT_RELAY_PORT,
            },
        },
    };

    // Pinned key — env → file → build default. Mandatory (X-7).
    let pubkey_raw = src
        .env_server_pubkey
        .and_then(non_empty)
        .or_else(|| file.server_pubkey.as_deref().and_then(non_empty))
        .or_else(|| src.build_server_pubkey.and_then(non_empty))
        .ok_or_else(|| {
            ConfigError::invalid(format!(
                "server_pubkey is missing: set {ENV_SERVER_PUBKEY} (64 hex chars) or \
                 [server] server_pubkey in config.toml; a client never connects unpinned (X-7)"
            ))
        })?;
    let server_pubkey = parse_pubkey(pubkey_raw)?;

    Ok(ServerConfig {
        host,
        rendezvous_port,
        relay_port,
        server_pubkey,
    })
}

/// Read the process environment and the user config file, then [`resolve`].
///
/// The only place in the crate that touches `std::env` / the filesystem for
/// configuration. A missing or unreadable config file is not an error.
pub fn resolve_from_process() -> Result<ServerConfig, ConfigError> {
    let file = default_config_path().and_then(|path| std::fs::read_to_string(path).ok());
    resolve_with_local_config(file.as_deref())
}

/// Resolve settings with config text from local storage chosen by the caller
/// (for example, Android's app-private files directory). Runtime env and
/// build defaults keep the same priority as in [`resolve_from_process`].
pub fn resolve_with_local_config(file: Option<&str>) -> Result<ServerConfig, ConfigError> {
    let env_server = std::env::var(ENV_SERVER).ok();
    let env_server_pubkey = std::env::var(ENV_SERVER_PUBKEY).ok();
    let env_relay_port = std::env::var(ENV_RELAY_PORT).ok();

    resolve(&Sources {
        env_server: env_server.as_deref(),
        env_server_pubkey: env_server_pubkey.as_deref(),
        env_relay_port: env_relay_port.as_deref(),
        file,
        build_server: BUILD_DEFAULT_SERVER,
        build_server_pubkey: BUILD_DEFAULT_SERVER_PUBKEY,
        build_relay_port: BUILD_DEFAULT_RELAY_PORT,
    })
}

/// Where the user config file lives.
///
/// Windows: `%APPDATA%\Wekanz\Deskmate\config.toml`.
/// Elsewhere (dev on Linux/macOS): `$XDG_CONFIG_HOME/wekanz-deskmate/config.toml`
/// or `$HOME/.config/wekanz-deskmate/config.toml`.
pub fn default_config_path() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA")?;
        Some(
            std::path::PathBuf::from(appdata)
                .join("Wekanz")
                .join("Deskmate")
                .join("config.toml"),
        )
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
            })?;
        Some(base.join("wekanz-deskmate").join("config.toml"))
    }
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Parse `host`, `host:port` or `[ipv6]` / `[ipv6]:port`.
fn parse_into(
    value: Option<&str>,
    label: &str,
) -> Result<(Option<String>, Option<u16>), ConfigError> {
    match value.and_then(non_empty) {
        None => Ok((None, None)),
        Some(raw) => {
            let (host, port) = parse_addr(raw, label)?;
            Ok((Some(host), port))
        }
    }
}

fn parse_addr(raw: &str, label: &str) -> Result<(String, Option<u16>), ConfigError> {
    let trimmed = raw.trim();

    if let Some(rest) = trimmed.strip_prefix('[') {
        let (inside, tail) = rest
            .split_once(']')
            .ok_or_else(|| ConfigError::invalid(format!("{label}: unterminated '['")))?;
        if inside.is_empty() {
            return Err(ConfigError::invalid(format!("{label}: empty host")));
        }
        let port = match tail.trim() {
            "" => None,
            t if t.starts_with(':') => Some(parse_port(&t[1..], label)?),
            t => {
                return Err(ConfigError::invalid(format!(
                    "{label}: unexpected trailing text after ']': {t}"
                )));
            }
        };
        return Ok((inside.to_ascii_lowercase(), port));
    }

    let colons = trimmed.matches(':').count();
    match colons {
        0 => Ok((trimmed.to_ascii_lowercase(), None)),
        1 => {
            let (host, port) = trimmed
                .split_once(':')
                .ok_or_else(|| ConfigError::invalid(format!("{label}: malformed address")))?;
            Ok((host.to_ascii_lowercase(), Some(parse_port(port, label)?)))
        }
        _ => Err(ConfigError::invalid(format!(
            "{label}: IPv6 addresses must be bracketed, e.g. [::1]:21116"
        ))),
    }
}

fn parse_port(raw: &str, label: &str) -> Result<u16, ConfigError> {
    let port: u16 = raw
        .trim()
        .parse()
        .map_err(|_| ConfigError::invalid(format!("{label}: port is not a number: {raw:?}")))?;
    if port == 0 {
        return Err(ConfigError::invalid(format!(
            "{label}: port must be 1..=65535"
        )));
    }
    Ok(port)
}

fn validate_host(host: &str) -> Result<(), ConfigError> {
    if host.is_empty() {
        return Err(ConfigError::invalid("host is empty"));
    }
    if host.len() > 253 {
        return Err(ConfigError::invalid("host is longer than 253 characters"));
    }
    if host.contains("://") {
        return Err(ConfigError::invalid(format!(
            "host must not include a scheme: {host:?}"
        )));
    }
    if host.contains('/') || host.contains('@') {
        return Err(ConfigError::invalid(format!(
            "host must be a bare hostname or IP: {host:?}"
        )));
    }
    if host.chars().any(|c| c.is_whitespace()) {
        return Err(ConfigError::invalid(format!(
            "host must not contain whitespace: {host:?}"
        )));
    }
    Ok(())
}

/// Exactly 64 hex characters → 32 bytes. Nothing else is accepted.
fn parse_pubkey(raw: &str) -> Result<[u8; PUBKEY_LEN], ConfigError> {
    let hex = raw.trim();
    if hex.len() != PUBKEY_LEN * 2 {
        return Err(ConfigError::invalid(format!(
            "server_pubkey must be {} hex characters, got {}",
            PUBKEY_LEN * 2,
            hex.len()
        )));
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; PUBKEY_LEN];
    for i in 0..PUBKEY_LEN {
        let hi = hex_val(bytes[i * 2])
            .ok_or_else(|| ConfigError::invalid("server_pubkey contains a non-hex character"))?;
        let lo = hex_val(bytes[i * 2 + 1])
            .ok_or_else(|| ConfigError::invalid("server_pubkey contains a non-hex character"))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const KEY_UPPER: &str = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";

    /// Sources with a valid key and nothing else — the "bare minimum" case.
    fn minimal() -> Sources<'static> {
        Sources {
            env_server_pubkey: Some(KEY_A),
            ..Default::default()
        }
    }

    #[test]
    fn fallback_host_is_set() {
        assert!(!FALLBACK_HOST.is_empty());
        assert!(!FALLBACK_HOST.contains("://"));
    }

    #[test]
    fn default_ports_match_adr_0001() {
        assert_eq!(DEFAULT_RENDEZVOUS_PORT, 21116);
        assert_eq!(DEFAULT_RELAY_PORT, 21117);
    }

    #[test]
    fn fallback_used_when_nothing_else_configured() {
        let cfg = resolve(&minimal()).unwrap();
        assert_eq!(cfg.host, FALLBACK_HOST);
        assert_eq!(cfg.rendezvous_port, DEFAULT_RENDEZVOUS_PORT);
        assert_eq!(cfg.relay_port, DEFAULT_RELAY_PORT);
        assert_eq!(cfg.server_pubkey, [0xaa; PUBKEY_LEN]);
    }

    #[test]
    fn env_beats_file() {
        let file = "[server]\nhost = \"file.example\"\nrendezvous_port = 30000\n";
        let src = Sources {
            env_server: Some("env.example:2200"),
            file: Some(file),
            ..minimal()
        };
        let cfg = resolve(&src).unwrap();
        assert_eq!(cfg.host, "env.example");
        assert_eq!(cfg.rendezvous_port, 2200);
    }

    #[test]
    fn env_host_without_port_keeps_file_port() {
        let file = "[server]\nrendezvous_port = 30000\n";
        let src = Sources {
            env_server: Some("env.example"),
            file: Some(file),
            ..minimal()
        };
        let cfg = resolve(&src).unwrap();
        assert_eq!(cfg.host, "env.example");
        assert_eq!(cfg.rendezvous_port, 30000);
    }

    #[test]
    fn file_beats_build_default() {
        let file = "[server]\nhost = \"file.example\"\nrendezvous_port = 30000\nrelay_port = 30001\nserver_pubkey = \""
            .to_owned()
            + KEY_B
            + "\"\n";
        let src = Sources {
            file: Some(&file),
            build_server: Some("build.example:2200"),
            build_server_pubkey: Some(KEY_A),
            build_relay_port: Some("2201"),
            ..Default::default()
        };
        let cfg = resolve(&src).unwrap();
        assert_eq!(cfg.host, "file.example");
        assert_eq!(cfg.rendezvous_port, 30000);
        assert_eq!(cfg.relay_port, 30001);
        assert_eq!(cfg.server_pubkey, [0xbb; PUBKEY_LEN]);
    }

    #[test]
    fn build_default_beats_fallback() {
        let src = Sources {
            build_server: Some("build.example:2200"),
            build_server_pubkey: Some(KEY_A),
            build_relay_port: Some("2201"),
            ..Default::default()
        };
        let cfg = resolve(&src).unwrap();
        assert_eq!(cfg.host, "build.example");
        assert_eq!(cfg.rendezvous_port, 2200);
        assert_eq!(cfg.relay_port, 2201);
    }

    #[test]
    fn env_relay_port_is_honoured_and_beats_file() {
        let file = "[server]\nrelay_port = 30001\n";
        let src = Sources {
            env_relay_port: Some("40000"),
            file: Some(file),
            ..minimal()
        };
        assert_eq!(resolve(&src).unwrap().relay_port, 40000);
    }

    #[test]
    fn empty_env_values_are_treated_as_unset() {
        let file = "[server]\nhost = \"file.example\"\n";
        let src = Sources {
            env_server: Some("   "),
            env_server_pubkey: Some(""),
            env_relay_port: Some(" "),
            file: Some(file),
            ..Default::default()
        };
        // key comes only from the file? no file key here -> must error, proving
        // the blank env pubkey did not satisfy the pin.
        let err = resolve(&src).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(
            err.message.contains("server_pubkey is missing"),
            "{}",
            err.message
        );
    }

    #[test]
    fn host_is_lowercased() {
        let src = Sources {
            env_server: Some("DeskMate.Wekanz.ID:21116"),
            ..minimal()
        };
        assert_eq!(resolve(&src).unwrap().host, "deskmate.wekanz.id");
    }

    #[test]
    fn ipv4_and_bracketed_ipv6_parse() {
        let v4 = resolve(&Sources {
            env_server: Some("127.0.0.1:21116"),
            ..minimal()
        })
        .unwrap();
        assert_eq!((v4.host.as_str(), v4.rendezvous_port), ("127.0.0.1", 21116));

        let v6 = resolve(&Sources {
            env_server: Some("[::1]:21116"),
            ..minimal()
        })
        .unwrap();
        assert_eq!((v6.host.as_str(), v6.rendezvous_port), ("::1", 21116));
    }

    #[test]
    fn bare_ipv6_is_rejected() {
        let err = resolve(&Sources {
            env_server: Some("::1"),
            ..minimal()
        })
        .unwrap_err();
        assert!(err.message.contains("bracketed"), "{}", err.message);
    }

    #[test]
    fn bad_pubkey_forms_are_rejected() {
        let short = "abc";
        let nonhex = "z".repeat(64);
        for bad in [short, nonhex.as_str()] {
            let err = resolve(&Sources {
                env_server_pubkey: Some(bad),
                ..Default::default()
            })
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid, "input {bad:?}");
        }
    }

    #[test]
    fn uppercase_hex_pubkey_is_accepted() {
        let cfg = resolve(&Sources {
            env_server_pubkey: Some(KEY_UPPER),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cfg.server_pubkey[0], 0x01);
        assert_eq!(cfg.server_pubkey[1], 0x23);
        assert_eq!(cfg.pubkey_hex(), KEY_UPPER.to_ascii_lowercase());
    }

    #[test]
    fn missing_pubkey_is_an_error() {
        let err = resolve(&Sources::default()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(err.message.contains("server_pubkey is missing"));
    }

    #[test]
    fn empty_host_in_file_falls_through_to_fallback() {
        let file = format!("[server]\nhost = \"\"\nserver_pubkey = \"{KEY_A}\"\n");
        // An explicitly blank host counts as unset, not as an error (ADR: ladder
        // treats blank = absent). Fallback then applies.
        let cfg = resolve(&Sources {
            file: Some(&file),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cfg.host, FALLBACK_HOST);
    }

    #[test]
    fn invalid_host_shapes_are_rejected() {
        for bad in ["https://x.example", "host/path", "user@host", "two words"] {
            let err = resolve(&Sources {
                env_server: Some(bad),
                ..minimal()
            })
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid, "input {bad:?}");
        }
    }

    #[test]
    fn zero_and_non_numeric_ports_are_rejected() {
        let zero = resolve(&Sources {
            env_server: Some("x.example:0"),
            ..minimal()
        })
        .unwrap_err();
        assert!(zero.message.contains("port"), "{}", zero.message);

        let junk = resolve(&Sources {
            env_server: Some("x.example:abc"),
            ..minimal()
        })
        .unwrap_err();
        assert!(junk.message.contains("not a number"), "{}", junk.message);

        let big = resolve(&Sources {
            env_server: Some("x.example:70000"),
            ..minimal()
        })
        .unwrap_err();
        assert!(big.message.contains("port"), "{}", big.message);
    }

    #[test]
    fn malformed_toml_is_reported_as_config_invalid() {
        let err = resolve(&Sources {
            file: Some("[server\nhost = "),
            ..minimal()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(err.message.contains("config.toml"), "{}", err.message);
    }

    #[test]
    fn unknown_key_in_server_table_is_rejected() {
        let file = format!("[server]\nhostt = \"typo.example\"\nserver_pubkey = \"{KEY_A}\"\n");
        let err = resolve(&Sources {
            file: Some(&file),
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.message.contains("config.toml"), "{}", err.message);
    }

    #[test]
    fn unknown_top_level_section_is_tolerated() {
        let file = format!(
            "[ui]\ntheme = \"dark\"\n\n[server]\nhost = \"ok.example\"\nserver_pubkey = \"{KEY_A}\"\n"
        );
        let cfg = resolve(&Sources {
            file: Some(&file),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cfg.host, "ok.example");
    }

    #[test]
    fn blank_file_is_ignored() {
        let cfg = resolve(&Sources {
            file: Some("\n  \n"),
            ..minimal()
        })
        .unwrap();
        assert_eq!(cfg.host, FALLBACK_HOST);
    }

    #[test]
    fn pubkey_masked_hides_the_middle() {
        let cfg = resolve(&minimal()).unwrap();
        let masked = cfg.pubkey_masked();
        assert_eq!(masked, "aaaa…aaaa");
        assert!(!masked.contains("aaaaaaaaaa"));
    }

    #[test]
    fn error_displays_code_and_message() {
        let err = ConfigError::invalid("boom");
        assert_eq!(err.to_string(), "config_invalid: boom");
    }
}
