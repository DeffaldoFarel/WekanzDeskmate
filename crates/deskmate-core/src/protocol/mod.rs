//! Wire protocol v1 codec: envelope, message bodies, framing helpers.
//!
//! Normative reference: `docs/protocol.md`. If code and doc disagree, the doc
//! wins until an ADR changes it.
//!
//! Serialization: payload bodies use `postcard` (ADR-0002). Two exceptions are
//! laid out byte-for-byte as the doc specifies so sizes are deterministic:
//!
//! * the 24-byte envelope ([`envelope`]), and
//! * the 22-byte `VIDEO_FRAME` header ([`VideoFrame`]).

pub mod envelope;
pub mod msg;

use std::fmt;

use crate::error::ErrorCode;

pub use envelope::{
    ENVELOPE_LEN, Envelope, MAX_PAYLOAD_LEN, PROTOCOL_VERSION, decode, decode_datagram, encode,
};
pub use msg::{Message, VideoFrame, msg_type};

/// Build one full frame (envelope + encoded payload) from a message.
///
/// `flags` is applied as given; `payload_len` is filled in from the payload.
pub fn encode_message(
    message: &Message,
    session_id: u64,
    seq: u32,
    flags: u8,
) -> Result<Vec<u8>, CodecError> {
    let payload = message.encode_payload()?;
    let envelope =
        Envelope::new(message.msg_type(), session_id, seq, payload.len() as u32).with_flags(flags);
    Ok(encode(&envelope, &payload))
}

/// Parse one full frame into its envelope and message.
pub fn decode_message(input: &[u8]) -> Result<(Envelope, Message), CodecError> {
    let (envelope, payload) = decode(input)?;
    let message = Message::decode_payload(envelope.msg_type, payload)?;
    Ok((envelope, message))
}

/// Anything that can go wrong turning bytes into a message, or back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    /// Wrong magic. Per `docs/protocol.md` §2 the peer closes **without** replying.
    BadMagic,
    /// Envelope version is not one we speak.
    VersionMismatch {
        /// Version found in the header.
        got: u8,
    },
    /// Declared payload length above the 1 MiB hard limit.
    PayloadTooLarge {
        /// Declared length in bytes.
        len: u32,
    },
    /// Not enough bytes for a header or a complete payload.
    Truncated {
        /// Bytes needed.
        need: usize,
        /// Bytes available.
        got: usize,
    },
    /// Payload does not decode, or its length does not match the declared size.
    Malformed(String),
    /// `msg_type` is not in the v1 table.
    UnknownMessage(u16),
}

impl CodecError {
    /// The reason code to put on the wire / in the log.
    pub fn code(&self) -> ErrorCode {
        match self {
            CodecError::VersionMismatch { .. } => ErrorCode::VersionMismatch,
            _ => ErrorCode::ProtocolError,
        }
    }

    /// `true` when the peer should be closed silently (no `ERROR` frame):
    /// a port scanner or wrong-protocol client must not learn we are here.
    pub fn is_silent(&self) -> bool {
        matches!(self, CodecError::BadMagic)
    }
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::BadMagic => f.write_str("bad envelope magic"),
            CodecError::VersionMismatch { got } => {
                write!(f, "unsupported protocol version {got}")
            }
            CodecError::PayloadTooLarge { len } => {
                write!(
                    f,
                    "payload_len {len} exceeds the {} byte limit",
                    MAX_PAYLOAD_LEN
                )
            }
            CodecError::Truncated { need, got } => {
                write!(f, "truncated: need {need} bytes, got {got}")
            }
            CodecError::Malformed(why) => write!(f, "malformed payload: {why}"),
            CodecError::UnknownMessage(t) => write!(f, "unknown msg_type 0x{t:04x}"),
        }
    }
}

impl std::error::Error for CodecError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ping() -> Message {
        Message::Ping(msg::Ping {
            nonce: 0x0102_0304_0506_0708,
            ts_us: 1_700_000_000_000_000,
        })
    }

    #[test]
    fn frame_round_trip_with_flags() {
        let message = sample_ping();
        let frame = encode_message(&message, 0xabc, 7, envelope::FLAG_ENCRYPTED).unwrap();
        let (env, decoded) = decode_message(&frame).unwrap();
        assert_eq!(env.session_id, 0xabc);
        assert_eq!(env.seq, 7);
        assert!(env.is_encrypted());
        assert_eq!(env.msg_type, msg_type::PING);
        assert_eq!(decoded, message);
    }

    #[test]
    fn bad_magic_frame_is_silent() {
        let mut frame = encode_message(&sample_ping(), 0, 1, 0).unwrap();
        frame[0] = b'X';
        let err = decode_message(&frame).unwrap_err();
        assert!(err.is_silent());
        assert_eq!(err.code(), ErrorCode::ProtocolError);
    }

    #[test]
    fn frame_with_unknown_msg_type_is_rejected() {
        let payload = Message::Ping(msg::Ping { nonce: 1, ts_us: 2 })
            .encode_payload()
            .unwrap();
        let env = Envelope::new(0x0999, 0, 1, payload.len() as u32);
        let frame = encode(&env, &payload);
        assert_eq!(
            decode_message(&frame),
            Err(CodecError::UnknownMessage(0x0999))
        );
    }

    #[test]
    fn bad_magic_is_silent_and_protocol_error() {
        let err = CodecError::BadMagic;
        assert!(err.is_silent());
        assert_eq!(err.code(), ErrorCode::ProtocolError);
    }

    #[test]
    fn version_mismatch_carries_its_own_code() {
        let err = CodecError::VersionMismatch { got: 99 };
        assert!(!err.is_silent());
        assert_eq!(err.code(), ErrorCode::VersionMismatch);
        assert_eq!(err.to_string(), "unsupported protocol version 99");
    }

    #[test]
    fn other_errors_map_to_protocol_error() {
        assert_eq!(
            CodecError::PayloadTooLarge { len: 2 << 20 }.code(),
            ErrorCode::ProtocolError
        );
        assert_eq!(
            CodecError::Truncated { need: 24, got: 3 }.code(),
            ErrorCode::ProtocolError
        );
        assert_eq!(
            CodecError::Malformed("x".into()).code(),
            ErrorCode::ProtocolError
        );
        assert_eq!(
            CodecError::UnknownMessage(0x0999).code(),
            ErrorCode::ProtocolError
        );
    }
}
