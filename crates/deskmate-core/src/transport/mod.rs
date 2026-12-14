//! Transport layer: TCP framing for the reliable channel and UDP datagrams for
//! video (F1-5, `docs/protocol.md` §7).
//!
//! | Channel | Module | Framing |
//! |---|---|---|
//! | control (reliable) | [`tcp`] | `24-byte envelope ‖ payload_len bytes`, no delimiter |
//! | video (datagram) | [`udp`] | one datagram = one frame, ≤ 1200 bytes |
//!
//! Both use the same envelope codec ([`crate::protocol`]) — only the framing
//! and the failure model differ. TCP has no loss and ordered delivery, so a
//! broken frame is a protocol error; UDP can lose datagrams, so an oversized
//! datagram is simply dropped (logged at debug, never sent).

pub mod connect;
pub mod punch;
pub mod relay;
pub mod tcp;
pub mod udp;

use std::io;

pub use connect::{ConnectConfig, ConnectError, Link, connect};
pub use punch::{PunchConfig, PunchError, PunchOutcome, punch};
pub use relay::request_bridge;
pub use tcp::{FramedStream, SEQ_WINDOW, SeqWindow, read_frame, write_frame};
pub use udp::{decode_datagram, encode_datagram};

use crate::error::ErrorCode;
use crate::protocol::CodecError;
use crate::protocol::msg::MAX_DATAGRAM;

/// Anything the transport layer can fail with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// An I/O error from the socket or the stream (connection reset, broken
    /// pipe, …). The peer is gone: `peer_offline`.
    Io {
        /// `std::io::ErrorKind` as a stable value (ErrorKind is not `Clone`-friendly
        /// to compare across platforms; this is the subset we care about).
        kind: io::ErrorKind,
        /// Human-readable detail.
        detail: String,
    },
    /// The bytes were not a valid frame/payload.
    Codec(CodecError),
    /// A datagram (outbound or inbound) exceeds [`MAX_DATAGRAM`].
    DatagramTooLarge {
        /// Size in bytes.
        len: usize,
    },
    /// A zero-length datagram arrived.
    DatagramEmpty,
    /// A `seq` repeated inside the last [`SEQ_WINDOW`] frames.
    DuplicateSeq {
        /// The repeated sequence number.
        seq: u32,
    },
}

impl TransportError {
    /// Wrap an `io::Error`.
    pub fn io(e: &io::Error) -> TransportError {
        TransportError::Io {
            kind: e.kind(),
            detail: e.to_string(),
        }
    }

    /// Reason code for the wire / logs.
    pub fn code(&self) -> ErrorCode {
        match self {
            // The peer is gone or unreachable — that is what peer_offline means.
            TransportError::Io { .. } => ErrorCode::PeerOffline,
            TransportError::Codec(c) => c.code(),
            TransportError::DatagramTooLarge { .. }
            | TransportError::DatagramEmpty
            | TransportError::DuplicateSeq { .. } => ErrorCode::ProtocolError,
        }
    }

    /// `true` when the peer should be closed **without** replying (a wrong
    /// magic byte means this is not a Deskmate peer at all).
    pub fn is_silent(&self) -> bool {
        match self {
            TransportError::Codec(c) => c.is_silent(),
            _ => false,
        }
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Io { kind, detail } => write!(f, "transport i/o ({kind:?}): {detail}"),
            TransportError::Codec(c) => write!(f, "codec: {c}"),
            TransportError::DatagramTooLarge { len } => {
                write!(
                    f,
                    "datagram of {len} bytes exceeds the {MAX_DATAGRAM}-byte limit"
                )
            }
            TransportError::DatagramEmpty => f.write_str("empty datagram"),
            TransportError::DuplicateSeq { seq } => write!(f, "duplicate seq {seq}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<CodecError> for TransportError {
    fn from(e: CodecError) -> TransportError {
        TransportError::Codec(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_map_to_peer_offline() {
        let e = io::Error::new(io::ErrorKind::ConnectionReset, "reset by peer");
        let te = TransportError::io(&e);
        assert_eq!(te.code(), ErrorCode::PeerOffline);
        assert!(!te.is_silent());
        assert!(te.to_string().contains("reset by peer"));
    }

    #[test]
    fn protocol_errors_map_to_protocol_error() {
        assert_eq!(
            TransportError::DatagramTooLarge { len: 1300 }.code(),
            ErrorCode::ProtocolError
        );
        assert_eq!(
            TransportError::DatagramEmpty.code(),
            ErrorCode::ProtocolError
        );
        assert_eq!(
            TransportError::DuplicateSeq { seq: 3 }.code(),
            ErrorCode::ProtocolError
        );
    }

    #[test]
    fn codec_errors_keep_their_own_code_and_silence() {
        let silent = TransportError::from(CodecError::BadMagic);
        assert!(silent.is_silent());
        assert_eq!(silent.code(), ErrorCode::ProtocolError);

        let vm = TransportError::from(CodecError::VersionMismatch { got: 9 });
        assert!(!vm.is_silent());
        assert_eq!(vm.code(), ErrorCode::VersionMismatch);
    }

    #[test]
    fn max_datagram_constant_is_shared() {
        assert_eq!(MAX_DATAGRAM, 1200);
    }
}
