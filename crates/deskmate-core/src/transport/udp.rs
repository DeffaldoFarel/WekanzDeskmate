//! UDP datagrams: one datagram = one envelope + one payload (F1-5).
//!
//! `docs/protocol.md` §5.2, §7.2: a datagram is at most [`MAX_DATAGRAM`] (1200)
//! bytes, which is what keeps the video path under a typical 1500-byte MTU
//! (no IP fragmentation, no reassembly storm).
//!
//! * [`encode_datagram`] refuses anything over the limit — the caller logs and
//!   drops, it is never sent.
//! * [`decode_datagram`] refuses oversized datagrams before parsing and
//!   requires one datagram to be exactly one frame (no trailing bytes).

use super::{MAX_DATAGRAM, TransportError};
use crate::protocol::{Envelope, decode_datagram as decode_frame};

/// Serialize one datagram, enforcing the 1200-byte ceiling.
///
/// Returns [`TransportError::DatagramTooLarge`] (and logs at debug) instead of
/// producing a datagram that would be fragmented at the IP layer.
pub fn encode_datagram(envelope: &Envelope, payload: &[u8]) -> Result<Vec<u8>, TransportError> {
    let frame = crate::protocol::encode(envelope, payload);
    if frame.len() > MAX_DATAGRAM {
        log::debug!(
            "datagram of {} bytes exceeds the {}-byte ceiling — dropped",
            frame.len(),
            MAX_DATAGRAM
        );
        return Err(TransportError::DatagramTooLarge { len: frame.len() });
    }
    Ok(frame)
}

/// Parse one datagram. Oversized input is refused before any parsing work.
pub fn decode_datagram(datagram: &[u8]) -> Result<(Envelope, Vec<u8>), TransportError> {
    if datagram.is_empty() {
        return Err(TransportError::DatagramEmpty);
    }
    if datagram.len() > MAX_DATAGRAM {
        log::debug!(
            "received datagram of {} bytes exceeds the {}-byte ceiling — dropped",
            datagram.len(),
            MAX_DATAGRAM
        );
        return Err(TransportError::DatagramTooLarge {
            len: datagram.len(),
        });
    }
    let (envelope, payload) = decode_frame(datagram).map_err(TransportError::Codec)?;
    Ok((envelope, payload.to_vec()))
}

/// The largest `VIDEO_FRAME` fragment that fits in one datagram
/// (1200 − 24 envelope − 22 frame header − 16 Noise tag).
pub const MAX_VIDEO_FRAGMENT: usize = MAX_DATAGRAM - crate::protocol::ENVELOPE_LEN - 22 - 16;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::msg::{NOISE_TAG_LEN, VideoFrame, codec, msg_type};

    fn env(msg_type: u16, session_id: u64, seq: u32, len: u32) -> Envelope {
        Envelope::new(msg_type, session_id, seq, len)
    }

    fn video_datagram_frame(chunk: &[u8]) -> Vec<u8> {
        VideoFrame {
            frame_seq: 1,
            ts_us: 2,
            codec: codec::JPEG,
            flags: 1,
            width: 1920,
            height: 1080,
            frag_index: 0,
            frag_count: 1,
            chunk: chunk.to_vec(),
        }
        .encode_body()
    }

    #[test]
    fn small_datagram_round_trips() {
        let envelope = env(msg_type::VIDEO_FRAME, 7, 1, 0);
        let raw = encode_datagram(&envelope, b"hello").unwrap();
        let (got_env, payload) = decode_datagram(&raw).unwrap();
        assert_eq!(got_env.msg_type, msg_type::VIDEO_FRAME);
        assert_eq!(got_env.session_id, 7);
        assert_eq!(payload, b"hello");
    }

    #[test]
    fn empty_payload_is_fine() {
        let raw = encode_datagram(&env(msg_type::PING, 1, 1, 0), &[]).unwrap();
        assert_eq!(raw.len(), crate::protocol::ENVELOPE_LEN);
        let (envelope, payload) = decode_datagram(&raw).unwrap();
        assert_eq!(envelope.payload_len, 0);
        assert!(payload.is_empty());
    }

    #[test]
    fn max_video_fragment_fits_exactly_in_1200_bytes() {
        // 24 envelope + 22 header + 16 Noise tag + 1138 chunk = 1200.
        assert_eq!(MAX_VIDEO_FRAGMENT, 1138);
        let chunk = vec![0xabu8; MAX_VIDEO_FRAGMENT];
        let frame_body = video_datagram_frame(&chunk);
        assert_eq!(frame_body.len(), 22 + MAX_VIDEO_FRAGMENT);

        // Encrypted payload = chunk + tag (what the wire carries after AUTH_OK).
        // For the size check, put the frame body (header+chunk) as payload;
        // the Noise tag is accounted for in MAX_VIDEO_FRAGMENT.
        let envelope = env(msg_type::VIDEO_FRAME, 1, 1, 0)
            .with_flags(crate::protocol::envelope::FLAG_ENCRYPTED);
        let raw = encode_datagram(&envelope, &frame_body).unwrap();
        assert_eq!(raw.len(), 24 + 22 + MAX_VIDEO_FRAGMENT);
        assert!(raw.len() <= MAX_DATAGRAM);
        eprintln!(
            "datagram = 24 envelope + {} frame body = {} bytes (limit {})",
            frame_body.len(),
            raw.len(),
            MAX_DATAGRAM
        );
        let (_e, payload) = decode_datagram(&raw).unwrap();
        assert_eq!(payload.len(), 22 + MAX_VIDEO_FRAGMENT);
    }

    #[test]
    fn datagram_one_byte_over_the_limit_is_refused() {
        // 1200 − 24 envelope = 1176 max payload; 1177 makes the datagram 1201.
        let payload = vec![0u8; MAX_DATAGRAM - crate::protocol::ENVELOPE_LEN + 1];
        let err = encode_datagram(&env(msg_type::VIDEO_FRAME, 1, 1, 0), &payload).unwrap_err();
        assert!(
            matches!(err, TransportError::DatagramTooLarge { len } if len == 1201),
            "{err:?}"
        );
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);

        // Exactly at the ceiling is fine.
        let payload = vec![0u8; MAX_DATAGRAM - crate::protocol::ENVELOPE_LEN];
        let raw = encode_datagram(&env(msg_type::VIDEO_FRAME, 1, 1, 0), &payload).unwrap();
        assert_eq!(raw.len(), 1200);
        assert!(decode_datagram(&raw).is_ok());
    }

    #[test]
    fn oversized_inbound_datagram_is_refused_before_parsing() {
        let junk = vec![0u8; 1201];
        let err = decode_datagram(&junk).unwrap_err();
        assert!(matches!(
            err,
            TransportError::DatagramTooLarge { len: 1201 }
        ));
        // Even with valid content but oversize, it is refused.
        let mut big = encode_datagram(&env(msg_type::PING, 1, 1, 0), &vec![0u8; 1150]).unwrap();
        assert!(big.len() <= MAX_DATAGRAM);
        big.extend_from_slice(&[0u8; 100]);
        let err = decode_datagram(&big).unwrap_err();
        assert!(matches!(err, TransportError::DatagramTooLarge { .. }));
    }

    #[test]
    fn empty_datagram_is_refused() {
        assert_eq!(
            decode_datagram(&[]).unwrap_err(),
            TransportError::DatagramEmpty
        );
    }

    #[test]
    fn trailing_bytes_in_a_datagram_are_refused() {
        let mut raw = encode_datagram(&env(msg_type::VIDEO_FRAME, 1, 1, 0), b"abcd").unwrap();
        raw.push(0);
        let err = decode_datagram(&raw).unwrap_err();
        assert!(matches!(err, TransportError::Codec(_)), "{err:?}");
    }

    #[test]
    fn bad_magic_is_refused() {
        let mut raw = encode_datagram(&env(msg_type::VIDEO_FRAME, 1, 1, 0), b"abcd").unwrap();
        raw[0] = b'Z';
        let err = decode_datagram(&raw).unwrap_err();
        assert!(matches!(
            err,
            TransportError::Codec(crate::protocol::CodecError::BadMagic)
        ));
    }

    #[test]
    fn noise_tag_budget_matches_the_protocol_constant() {
        // 24 + 22 + 16 + 1138 = 1200 — the same numbers the protocol doc states.
        assert_eq!(NOISE_TAG_LEN, 16);
        assert_eq!(
            crate::protocol::ENVELOPE_LEN + 22 + NOISE_TAG_LEN + MAX_VIDEO_FRAGMENT,
            MAX_DATAGRAM
        );
    }

    #[test]
    fn encoded_datagram_is_the_same_bytes_as_a_stream_frame() {
        // A datagram and a stream frame of the same message are byte-identical;
        // only the transport differs.
        let envelope = env(msg_type::VIDEO_FRAME, 9, 4, 0);
        let stream_frame = crate::protocol::encode(&envelope, b"abc");
        let datagram = encode_datagram(&envelope, b"abc").unwrap();
        assert_eq!(stream_frame, datagram);
    }
}
