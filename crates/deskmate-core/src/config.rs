//! Server address configuration.
//!
//! This module is the ONLY place in code allowed to name a server host
//! (see AGENTS.md rule 5, ADR-0001 "Konfigurasi server tidak di-hardcode").
//! Resolution ladder, highest priority first:
//!
//! 1. runtime env `DESKMATE_SERVER`
//! 2. user config file (`config.toml`)
//! 3. build-time default (`DESKMATE_DEFAULT_SERVER`)
//! 4. fallback constant below

/// Fallback host used when nothing else is configured (F0-3 builds the ladder).
pub const FALLBACK_HOST: &str = "deskmate.wekanz.id";

/// Default rendezvous port (UDP + TCP).
pub const DEFAULT_RENDEZVOUS_PORT: u16 = 21116;

/// Default relay port (TCP).
pub const DEFAULT_RELAY_PORT: u16 = 21117;

#[cfg(test)]
mod tests {
    use super::*;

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
}
