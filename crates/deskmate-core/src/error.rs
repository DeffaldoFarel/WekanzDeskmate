//! Stable error and reason codes (X-4).
//!
//! Numbers are wire values (`docs/protocol.md` §9) and must never be reused or
//! renumbered. Names are the snake_case strings used in logs and config errors.

use std::fmt;

/// Reason code carried in `ERROR`, `BYE`, `AUTH_FAILED`, `PEER_OFFLINE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ErrorCode {
    /// Unexpected failure.
    Internal = 0,
    /// Wrong password, or key confirmation mismatch.
    AuthFailed = 1,
    /// Host ID unknown or heartbeat expired.
    PeerOffline = 2,
    /// Hole punching failed and no relay was available.
    NatFailed = 3,
    /// A handshake step or session keepalive timed out.
    Timeout = 4,
    /// Host already has its one allowed session.
    Busy = 5,
    /// A human declined, or the consent dialog expired.
    Rejected = 6,
    /// No protocol version in common.
    VersionMismatch = 7,
    /// `server_pubkey` does not match the pinned value (X-7).
    ServerKeyMismatch = 8,
    /// Too many password attempts for this ID.
    RateLimited = 9,
    /// Envelope or payload was malformed.
    ProtocolError = 10,
    /// Local configuration is invalid or incomplete (never sent to a peer).
    ConfigInvalid = 11,
}

impl ErrorCode {
    /// Every variant, in wire order. Used by tests and by `--help` output.
    pub const ALL: [ErrorCode; 12] = [
        ErrorCode::Internal,
        ErrorCode::AuthFailed,
        ErrorCode::PeerOffline,
        ErrorCode::NatFailed,
        ErrorCode::Timeout,
        ErrorCode::Busy,
        ErrorCode::Rejected,
        ErrorCode::VersionMismatch,
        ErrorCode::ServerKeyMismatch,
        ErrorCode::RateLimited,
        ErrorCode::ProtocolError,
        ErrorCode::ConfigInvalid,
    ];

    /// Wire value (stable, see `docs/protocol.md` §9).
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// snake_case name used in logs, JSON and config errors.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Internal => "internal",
            ErrorCode::AuthFailed => "auth_failed",
            ErrorCode::PeerOffline => "peer_offline",
            ErrorCode::NatFailed => "nat_failed",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Busy => "busy",
            ErrorCode::Rejected => "rejected",
            ErrorCode::VersionMismatch => "version_mismatch",
            ErrorCode::ServerKeyMismatch => "server_key_mismatch",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::ProtocolError => "protocol_error",
            ErrorCode::ConfigInvalid => "config_invalid",
        }
    }

    /// Decode a wire value. Unknown numbers are rejected, never guessed.
    pub const fn from_u8(value: u8) -> Option<ErrorCode> {
        match value {
            0 => Some(ErrorCode::Internal),
            1 => Some(ErrorCode::AuthFailed),
            2 => Some(ErrorCode::PeerOffline),
            3 => Some(ErrorCode::NatFailed),
            4 => Some(ErrorCode::Timeout),
            5 => Some(ErrorCode::Busy),
            6 => Some(ErrorCode::Rejected),
            7 => Some(ErrorCode::VersionMismatch),
            8 => Some(ErrorCode::ServerKeyMismatch),
            9 => Some(ErrorCode::RateLimited),
            10 => Some(ErrorCode::ProtocolError),
            11 => Some(ErrorCode::ConfigInvalid),
            _ => None,
        }
    }

    /// Decode a snake_case name. Exact match only.
    pub fn parse(name: &str) -> Option<ErrorCode> {
        ErrorCode::ALL.into_iter().find(|c| c.as_str() == name)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for ErrorCode {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_values_are_stable() {
        // These numbers are baked into docs/protocol.md §9. Changing one is a
        // breaking protocol change — this test exists to make that impossible
        // to do by accident.
        assert_eq!(ErrorCode::Internal.as_u8(), 0);
        assert_eq!(ErrorCode::AuthFailed.as_u8(), 1);
        assert_eq!(ErrorCode::PeerOffline.as_u8(), 2);
        assert_eq!(ErrorCode::NatFailed.as_u8(), 3);
        assert_eq!(ErrorCode::Timeout.as_u8(), 4);
        assert_eq!(ErrorCode::Busy.as_u8(), 5);
        assert_eq!(ErrorCode::Rejected.as_u8(), 6);
        assert_eq!(ErrorCode::VersionMismatch.as_u8(), 7);
        assert_eq!(ErrorCode::ServerKeyMismatch.as_u8(), 8);
        assert_eq!(ErrorCode::RateLimited.as_u8(), 9);
        assert_eq!(ErrorCode::ProtocolError.as_u8(), 10);
        assert_eq!(ErrorCode::ConfigInvalid.as_u8(), 11);
    }

    #[test]
    fn u8_round_trip() {
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::from_u8(code.as_u8()), Some(code), "{code}");
        }
        assert_eq!(ErrorCode::from_u8(12), None);
        assert_eq!(ErrorCode::from_u8(255), None);
    }

    #[test]
    fn name_round_trip_and_uniqueness() {
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(code.as_str()), Some(code), "{code}");
        }
        let mut names: Vec<&str> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "duplicate as_str values");
    }

    #[test]
    fn parse_rejects_unknown_and_case_variants() {
        assert_eq!(ErrorCode::parse("AUTH_FAILED"), None);
        assert_eq!(ErrorCode::parse(" auth_failed"), None);
        assert_eq!(ErrorCode::parse("nope"), None);
        assert_eq!(ErrorCode::parse(""), None);
    }

    #[test]
    fn display_uses_snake_case_name() {
        assert_eq!(ErrorCode::AuthFailed.to_string(), "auth_failed");
        assert_eq!(format!("{}", ErrorCode::PeerOffline), "peer_offline");
    }
}
