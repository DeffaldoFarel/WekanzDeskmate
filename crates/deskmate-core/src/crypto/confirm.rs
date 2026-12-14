//! Transcript hashing and key confirmation (`docs/protocol.md` §4.1).
//!
//! After the Noise XX handshake both peers hold a shared secret derived from
//! the password (SPAKE2, F1-4). Each side proves it knows that secret by
//! sending a confirmation tag over the *transcript* — every handshake payload
//! in order — so a MITM that changed anything (a replayed `HELLO`, a swapped
//! `AUTH_CHALLENGE`) makes the two transcripts differ and the tags disagree.
//!
//! ```text
//! transcript   = HELLO ‖ AUTH_CHALLENGE ‖ AUTH_RESPONSE   (wire payload bytes)
//! transcript_h = BLAKE2s-256(transcript)
//! key_confirm  = keyed-BLAKE2s-256(key = session key, data = transcript_h)
//! ```
//!
//! Which messages are in the transcript depends on the sender, because
//! `key_confirm_viewer` travels inside `AUTH_RESPONSE` and cannot cover itself:
//!
//! | Confirmation | Transcript covered |
//! |---|---|
//! | `AUTH_RESPONSE.key_confirm_viewer` | `HELLO ‖ AUTH_CHALLENGE` |
//! | `AUTH_OK.key_confirm_host` | `HELLO ‖ AUTH_CHALLENGE ‖ AUTH_RESPONSE` |
//!
//! Both sides just push each handshake payload as it is sent or received and
//! call [`key_confirm`] at the right moment; the host pushes `AUTH_RESPONSE`
//! before computing its own tag.
//!
//! "Wire payload bytes" are the Noise handshake messages as they appear in the
//! envelope payload (see [`super::noise`]) — i.e. exactly what an attacker
//! could tamper with.
//!
//! In F1-3 the session key is supplied by the caller (tests use a constant);
//! F1-4 feeds the SPAKE2 output into [`key_confirm`].

use blake2::digest::{Digest, KeyInit, Mac};
use blake2::{Blake2s256, Blake2sMac256};

/// Length of a key confirmation tag.
pub const CONFIRM_LEN: usize = 32;
/// Length of the transcript hash.
pub const TRANSCRIPT_HASH_LEN: usize = 32;
/// Length of the session key fed into the MAC.
pub const SESSION_KEY_LEN: usize = 32;

/// Accumulates the handshake payloads in wire order.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    data: Vec<u8>,
}

impl Transcript {
    /// Empty transcript.
    pub fn new() -> Transcript {
        Transcript { data: Vec::new() }
    }

    /// Append one handshake payload (the envelope payload as sent).
    pub fn push(&mut self, payload: &[u8]) {
        self.data.extend_from_slice(payload);
    }

    /// Raw concatenation — only for tests and logs; prefer [`Transcript::hash`].
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// `BLAKE2s-256` over the concatenated payloads.
    pub fn hash(&self) -> [u8; TRANSCRIPT_HASH_LEN] {
        let digest = Blake2s256::digest(&self.data);
        let mut out = [0u8; TRANSCRIPT_HASH_LEN];
        out.copy_from_slice(&digest);
        out
    }
}

/// `keyed-BLAKE2s-256(key = session_key, data = transcript_hash)`.
///
/// Both peers compute this over an identical transcript and the same session
/// key; a mismatch is an authentication failure (`auth_failed`).
pub fn key_confirm(
    session_key: &[u8; SESSION_KEY_LEN],
    transcript: &Transcript,
) -> [u8; CONFIRM_LEN] {
    key_confirm_hash(session_key, &transcript.hash())
}

/// Same as [`key_confirm`] but over an already-hashed transcript.
pub fn key_confirm_hash(
    session_key: &[u8; SESSION_KEY_LEN],
    transcript_hash: &[u8; TRANSCRIPT_HASH_LEN],
) -> [u8; CONFIRM_LEN] {
    // `new_from_slice` accepts any key length for BLAKE2s (it is a keyed hash,
    // not an HMAC); 32 bytes is the natural size.
    let mut mac = <Blake2sMac256 as KeyInit>::new_from_slice(session_key)
        .expect("BLAKE2s accepts any key length");
    mac.update(transcript_hash);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; CONFIRM_LEN];
    out.copy_from_slice(&tag);
    out
}

/// Constant-time comparison of two tags (lengths must match).
pub fn tags_match(a: &[u8; CONFIRM_LEN], b: &[u8; CONFIRM_LEN]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: [u8; 32] = [0xaa; 32];
    const KEY_B: [u8; 32] = [0xbb; 32];

    fn transcript() -> Transcript {
        let mut t = Transcript::new();
        t.push(b"hello-frame");
        t.push(b"challenge-frame");
        t.push(b"response-frame");
        t
    }

    #[test]
    fn transcript_hash_is_32_bytes_and_order_sensitive() {
        let t = transcript();
        assert_eq!(t.hash().len(), 32);

        let mut reversed = Transcript::new();
        reversed.push(b"response-frame");
        reversed.push(b"challenge-frame");
        reversed.push(b"hello-frame");
        assert_ne!(t.hash(), reversed.hash());
    }

    #[test]
    fn transcript_hash_is_deterministic() {
        assert_eq!(transcript().hash(), transcript().hash());
    }

    #[test]
    fn transcript_hash_matches_blake2s_of_the_concatenation() {
        let t = transcript();
        let manual = Blake2s256::digest(b"hello-framechallenge-frameresponse-frame");
        assert_eq!(&t.hash()[..], &manual[..]);
        assert_eq!(t.bytes(), b"hello-framechallenge-frameresponse-frame");
    }

    #[test]
    fn same_key_and_transcript_give_the_same_tag() {
        let t = transcript();
        assert_eq!(key_confirm(&KEY_A, &t), key_confirm(&KEY_A, &t));
        assert!(tags_match(
            &key_confirm(&KEY_A, &t),
            &key_confirm(&KEY_A, &t)
        ));
    }

    #[test]
    fn different_key_gives_a_different_tag() {
        let t = transcript();
        let a = key_confirm(&KEY_A, &t);
        let b = key_confirm(&KEY_B, &t);
        assert_ne!(a, b);
        assert!(!tags_match(&a, &b));
    }

    #[test]
    fn changed_transcript_gives_a_different_tag() {
        // "Transcript diubah (HELLO beda) → key confirmation gagal."
        let mut other = Transcript::new();
        other.push(b"hello-frame-EDITED");
        other.push(b"challenge-frame");
        other.push(b"response-frame");

        let a = key_confirm(&KEY_A, &transcript());
        let b = key_confirm(&KEY_A, &other);
        assert_ne!(a, b);
        assert!(!tags_match(&a, &b));
    }

    #[test]
    fn dropping_a_frame_gives_a_different_tag() {
        let mut short = Transcript::new();
        short.push(b"hello-frame");
        short.push(b"challenge-frame");
        assert_ne!(
            key_confirm(&KEY_A, &transcript()),
            key_confirm(&KEY_A, &short)
        );
    }

    #[test]
    fn tag_is_domain_separated_from_the_plain_hash() {
        // The tag must not simply be BLAKE2s(transcript_hash).
        let t = transcript();
        let tag = key_confirm(&KEY_A, &t);
        assert_ne!(tag, t.hash());
    }

    #[test]
    fn key_is_not_confused_with_data() {
        // Swapping key and transcript must not produce the same tag.
        let t = transcript();
        let a = key_confirm(&KEY_A, &t);
        let mut swapped = Transcript::new();
        swapped.push(&t.hash());
        let b = key_confirm(&KEY_A, &swapped);
        assert_ne!(a, b);
    }

    #[test]
    fn empty_transcript_is_still_usable() {
        let empty = Transcript::new();
        let tag = key_confirm(&KEY_A, &empty);
        assert_eq!(tag.len(), 32);
        assert_ne!(tag, [0u8; 32]);
    }

    #[test]
    fn tags_match_is_strict() {
        let tag = key_confirm(&KEY_A, &transcript());
        let mut flipped = tag;
        flipped[31] ^= 0x01;
        assert!(tags_match(&tag, &tag));
        assert!(!tags_match(&tag, &flipped));
    }

    #[test]
    fn pinned_tag_vector_locks_the_construction() {
        // Locks key_confirm to one value so a silent change (different keying,
        // different hash, swapped arguments) fails immediately.
        //
        // Cross-checked against Python's hashlib:
        //   hashlib.blake2s(b"hello-framechallenge-frameresponse-frame").digest()
        //   → hashlib.blake2s(<that>, key=b"\xaa"*32).hexdigest()
        let tag = key_confirm(&KEY_A, &transcript());
        let hex: String = tag.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ed7bd6dddd864439ebd7533b251467ab0b9146d3d10bcd110819510f8037ac1a"
        );
    }
}
