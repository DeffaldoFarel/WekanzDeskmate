//! 24-byte wire envelope (`docs/protocol.md` §2).
//!
//! ```text
//!  offset  size  field          tipe        catatan
//!  0       4     magic          [u8;4]      "DSMT"
//!  4       1     version        u8          1
//!  5       2     msg_type       u16         big-endian
//!  7       1     flags          u8          bit0=encrypted, bit1=fragmented, ...
//!  8       8     session_id     u64         big-endian
//!  16      4     seq            u32         big-endian
//!  20      4     payload_len    u32         big-endian
//! ```
//!
//! The envelope is always written big-endian and is **not** postcard-encoded:
//! a peer must be able to read it before knowing what the payload contains.

use super::CodecError;

/// Envelope magic, ASCII `DSMT`.
pub const MAGIC: [u8; 4] = *b"DSMT";
/// Header size in bytes, always.
pub const ENVELOPE_LEN: usize = 24;
/// Protocol version this crate speaks.
pub const PROTOCOL_VERSION: u8 = 1;
/// Hard cap on `payload_len` (anti-DoS).
pub const MAX_PAYLOAD_LEN: u32 = 1024 * 1024;

/// Payload is encrypted (Noise transport). Required after `AUTH_OK`.
pub const FLAG_ENCRYPTED: u8 = 1 << 0;
/// Payload is one fragment of a larger message.
pub const FLAG_FRAGMENTED: u8 = 1 << 1;
/// Receiver should ack this frame.
pub const FLAG_ACK_REQUESTED: u8 = 1 << 2;
/// Payload is an `ERROR` frame.
pub const FLAG_HAS_ERROR: u8 = 1 << 3;

/// The fixed 24-byte header in front of every message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Envelope {
    /// Protocol version (normally [`PROTOCOL_VERSION`]).
    pub version: u8,
    /// `msg_type` from `docs/protocol.md` §3.
    pub msg_type: u16,
    /// Bitmask of `FLAG_*`.
    pub flags: u8,
    /// Session this frame belongs to; `0` before the host assigns one.
    pub session_id: u64,
    /// Per-direction sequence number, starts at 1.
    pub seq: u32,
    /// Payload length in bytes.
    pub payload_len: u32,
}

impl Envelope {
    /// Fresh envelope for `msg_type`, plaintext (`flags = 0`).
    pub fn new(msg_type: u16, session_id: u64, seq: u32, payload_len: u32) -> Envelope {
        Envelope {
            version: PROTOCOL_VERSION,
            msg_type,
            flags: 0,
            session_id,
            seq,
            payload_len,
        }
    }

    /// Same envelope with the given flags (builder style).
    pub fn with_flags(mut self, flags: u8) -> Envelope {
        self.flags = flags;
        self
    }

    /// `true` when `FLAG_ENCRYPTED` is set.
    pub fn is_encrypted(&self) -> bool {
        self.flags & FLAG_ENCRYPTED != 0
    }

    /// `true` when `FLAG_FRAGMENTED` is set.
    pub fn is_fragmented(&self) -> bool {
        self.flags & FLAG_FRAGMENTED != 0
    }

    /// Serialize to the wire (24 bytes, big-endian fields).
    pub fn encode(&self) -> [u8; ENVELOPE_LEN] {
        let mut out = [0u8; ENVELOPE_LEN];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = self.version;
        out[5..7].copy_from_slice(&self.msg_type.to_be_bytes());
        out[7] = self.flags;
        out[8..16].copy_from_slice(&self.session_id.to_be_bytes());
        out[16..20].copy_from_slice(&self.seq.to_be_bytes());
        out[20..24].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    /// Parse the header only. Does not touch payload bytes.
    ///
    /// Checks magic, version and the payload cap; those are properties of the
    /// header, so a bad header fails here rather than at the framing layer.
    pub fn parse_header(input: &[u8]) -> Result<Envelope, CodecError> {
        if input.len() < ENVELOPE_LEN {
            return Err(CodecError::Truncated {
                need: ENVELOPE_LEN,
                got: input.len(),
            });
        }
        if input[0..4] != MAGIC {
            return Err(CodecError::BadMagic);
        }
        let version = input[4];
        if version != PROTOCOL_VERSION {
            return Err(CodecError::VersionMismatch { got: version });
        }
        let msg_type = u16::from_be_bytes([input[5], input[6]]);
        let flags = input[7];
        let mut sid = [0u8; 8];
        sid.copy_from_slice(&input[8..16]);
        let session_id = u64::from_be_bytes(sid);
        let mut seq_bytes = [0u8; 4];
        seq_bytes.copy_from_slice(&input[16..20]);
        let seq = u32::from_be_bytes(seq_bytes);
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&input[20..24]);
        let payload_len = u32::from_be_bytes(len_bytes);
        if payload_len > MAX_PAYLOAD_LEN {
            return Err(CodecError::PayloadTooLarge { len: payload_len });
        }
        Ok(Envelope {
            version,
            msg_type,
            flags,
            session_id,
            seq,
            payload_len,
        })
    }
}

/// Serialize one frame: envelope + payload.
pub fn encode(envelope: &Envelope, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ENVELOPE_LEN + payload.len());
    let mut header = *envelope;
    header.payload_len = payload.len() as u32;
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    out
}

/// Parse a frame out of a stream, returning the payload slice.
///
/// Tolerates trailing bytes (TCP framing reads the next frame from them);
/// use [`decode_datagram`] for UDP where one datagram must be exactly one frame.
pub fn decode(input: &[u8]) -> Result<(Envelope, &[u8]), CodecError> {
    let envelope = Envelope::parse_header(input)?;
    let start = ENVELOPE_LEN;
    let end = start + envelope.payload_len as usize;
    if input.len() < end {
        return Err(CodecError::Truncated {
            need: end,
            got: input.len(),
        });
    }
    Ok((envelope, &input[start..end]))
}

/// Parse exactly one datagram; trailing bytes are an error.
///
/// UDP: one datagram = one envelope + one payload, nothing more.
pub fn decode_datagram(input: &[u8]) -> Result<(Envelope, &[u8]), CodecError> {
    let (envelope, payload) = decode(input)?;
    if ENVELOPE_LEN + envelope.payload_len as usize != input.len() {
        return Err(CodecError::Malformed(format!(
            "datagram carries {} trailing bytes",
            input.len() - ENVELOPE_LEN - envelope.payload_len as usize
        )));
    }
    Ok((envelope, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Envelope {
        Envelope {
            version: PROTOCOL_VERSION,
            msg_type: 0x0101,
            flags: FLAG_ENCRYPTED,
            session_id: 0x1122_3344_5566_7788,
            seq: 7,
            payload_len: 5,
        }
    }

    #[test]
    fn envelope_is_24_bytes() {
        assert_eq!(ENVELOPE_LEN, 24);
        assert_eq!(sample().encode().len(), ENVELOPE_LEN);
    }

    #[test]
    fn header_layout_is_big_endian() {
        let bytes = sample().encode();
        assert_eq!(&bytes[0..4], b"DSMT");
        assert_eq!(bytes[4], 1);
        assert_eq!(&bytes[5..7], &[0x01, 0x01]);
        assert_eq!(bytes[7], FLAG_ENCRYPTED);
        assert_eq!(
            &bytes[8..16],
            &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]
        );
        assert_eq!(&bytes[16..20], &[0, 0, 0, 7]);
        assert_eq!(&bytes[20..24], &[0, 0, 0, 5]);
    }

    #[test]
    fn header_round_trip() {
        let original = sample();
        let parsed = Envelope::parse_header(&original.encode()).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn flags_helpers() {
        let e = Envelope::new(0x0202, 0, 1, 0);
        assert!(!e.is_encrypted());
        assert!(!e.is_fragmented());
        let e = e.with_flags(FLAG_ENCRYPTED | FLAG_FRAGMENTED);
        assert!(e.is_encrypted());
        assert!(e.is_fragmented());
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut bytes = sample().encode();
        bytes[0..4].copy_from_slice(b"NOPE");
        assert_eq!(Envelope::parse_header(&bytes), Err(CodecError::BadMagic));
    }

    #[test]
    fn unknown_version_is_rejected() {
        let mut bytes = sample().encode();
        bytes[4] = 99;
        assert_eq!(
            Envelope::parse_header(&bytes),
            Err(CodecError::VersionMismatch { got: 99 })
        );
    }

    #[test]
    fn payload_length_over_one_mib_is_rejected() {
        let mut bytes = sample().encode();
        bytes[20..24].copy_from_slice(&(2 * 1024 * 1024u32).to_be_bytes());
        assert_eq!(
            Envelope::parse_header(&bytes),
            Err(CodecError::PayloadTooLarge {
                len: 2 * 1024 * 1024
            })
        );
    }

    #[test]
    fn exactly_one_mib_is_allowed() {
        let mut bytes = sample().encode();
        bytes[20..24].copy_from_slice(&MAX_PAYLOAD_LEN.to_be_bytes());
        assert!(Envelope::parse_header(&bytes).is_ok());
    }

    #[test]
    fn short_header_is_truncated() {
        let bytes = sample().encode();
        assert_eq!(
            Envelope::parse_header(&bytes[..10]),
            Err(CodecError::Truncated { need: 24, got: 10 })
        );
    }

    #[test]
    fn encode_sets_payload_len_from_the_slice() {
        let env = Envelope::new(0x0101, 0, 1, 999);
        let frame = encode(&env, &[1, 2, 3]);
        assert_eq!(&frame[20..24], &[0, 0, 0, 3]);
        let (parsed, payload) = decode(&frame).unwrap();
        assert_eq!(parsed.payload_len, 3);
        assert_eq!(payload, &[1, 2, 3]);
    }

    #[test]
    fn decode_tolerates_trailing_bytes_for_stream_framing() {
        let env = Envelope::new(0x0101, 0, 1, 0);
        let mut frame = encode(&env, &[9, 8, 7]);
        frame.extend_from_slice(b"next-frame-bytes");
        let (parsed, payload) = decode(&frame).unwrap();
        assert_eq!(parsed.payload_len, 3);
        assert_eq!(payload, &[9, 8, 7]);
    }

    #[test]
    fn decode_reports_truncated_payload() {
        let env = Envelope::new(0x0101, 0, 1, 0);
        let mut frame = encode(&env, &[1, 2, 3, 4]);
        frame.pop();
        assert_eq!(
            decode(&frame),
            Err(CodecError::Truncated { need: 28, got: 27 })
        );
    }

    #[test]
    fn datagram_must_not_carry_trailing_bytes() {
        let env = Envelope::new(0x0202, 0, 1, 2);
        let mut frame = encode(&env, &[1, 2]);
        assert!(decode_datagram(&frame).is_ok());
        frame.push(0);
        assert!(matches!(
            decode_datagram(&frame),
            Err(CodecError::Malformed(_))
        ));
    }

    #[test]
    fn empty_payload_frame_is_valid() {
        let env = Envelope::new(0x0401, 42, 1, 0);
        let frame = encode(&env, &[]);
        assert_eq!(frame.len(), ENVELOPE_LEN);
        let (parsed, payload) = decode_datagram(&frame).unwrap();
        assert_eq!(parsed.session_id, 42);
        assert!(payload.is_empty());
    }
}
