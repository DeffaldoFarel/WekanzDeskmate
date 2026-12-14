//! Device ID derivation (H-1, F0-5).
//!
//! A device's public 9-digit ID is derived from its Ed25519 public key, so any
//! peer that knows the key can recompute the ID and check they match. The ID is
//! an identifier, not a secret.
//!
//! Wiring: `docs/protocol.md` §3 carries IDs as `[u8; 9]` (ASCII digits) and
//! §4 uses `SHA-256(pubkey)[0..16]` as `host_fingerprint` — the same hash is
//! used here so there is exactly one hash function in the identity layer.

use sha2::{Digest, Sha256};

/// Length of a device ID in ASCII digits.
pub const DEVICE_ID_LEN: usize = 9;

/// Modulus for the 9-digit space (`0..=999_999_999`).
pub const DEVICE_ID_MODULUS: u64 = 1_000_000_000;

/// Derive the 9-digit device ID from a device public key.
///
/// `SHA-256(pubkey)` → first 8 bytes as a big-endian `u64` → modulo `10^9` →
/// zero-padded to 9 ASCII digits.
///
/// Any non-empty slice is accepted (the contract takes `&[u8]`); a real caller
/// passes the 32-byte Ed25519 public key. An empty slice is a programming error
/// and trips `debug_assert!` in debug builds.
///
/// The function is deterministic, allocation-light and never panics in release.
///
/// # Collisions
///
/// With a `10^9` space, birthday collisions start around ~44 000 devices.
/// Irrelevant for an internal tool; the rendezvous server rejects a colliding
/// `REGISTER` (see `docs/protocol.md` §5.11), which is the backstop.
pub fn device_id_from_pubkey(pubkey: &[u8]) -> String {
    debug_assert!(
        !pubkey.is_empty(),
        "device_id_from_pubkey called with an empty public key"
    );

    let digest = Sha256::digest(pubkey);
    // `digest` is 32 bytes; 8 are plenty for a u64.
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&digest[..8]);
    let value = u64::from_be_bytes(prefix) % DEVICE_ID_MODULUS;

    format!("{value:0width$}", width = DEVICE_ID_LEN)
}

/// True when `candidate` could have come from [`device_id_from_pubkey`]:
/// exactly 9 ASCII digits.
///
/// Used when parsing untrusted input (`LOOKUP.id`, `HELLO.viewer_id`).
pub fn is_valid_device_id(candidate: &str) -> bool {
    candidate.len() == DEVICE_ID_LEN && candidate.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed 32-byte key so the expected ID below is a locked test vector.
    /// Changing the derivation must break this test on purpose.
    const KEY_A: [u8; 32] = [0xaa; 32];
    const KEY_B: [u8; 32] = [0xbb; 32];

    /// Pinned vector: SHA-256 of 32 bytes of 0xaa, first 8 BE bytes mod 1e9.
    const KEY_A_ID: &str = "079373600";
    const KEY_B_ID: &str = "638031716";

    #[test]
    fn known_key_gives_known_id() {
        assert_eq!(device_id_from_pubkey(&KEY_A), KEY_A_ID);
    }

    #[test]
    fn deterministic_across_calls() {
        let first = device_id_from_pubkey(&KEY_A);
        let second = device_id_from_pubkey(&KEY_A);
        assert_eq!(first, second);
        assert_eq!(device_id_from_pubkey(&KEY_B), device_id_from_pubkey(&KEY_B));
    }

    #[test]
    fn different_keys_give_different_ids() {
        assert_eq!(device_id_from_pubkey(&KEY_B), KEY_B_ID);
        assert_ne!(device_id_from_pubkey(&KEY_A), device_id_from_pubkey(&KEY_B));
    }

    #[test]
    fn always_nine_ascii_digits() {
        for seed in 0u8..=255 {
            let key = [seed; 32];
            let id = device_id_from_pubkey(&key);
            assert_eq!(id.len(), DEVICE_ID_LEN, "id {id:?} for seed {seed}");
            assert!(id.bytes().all(|b| b.is_ascii_digit()), "id {id:?}");
        }
    }

    #[test]
    fn small_values_are_zero_padded() {
        // key[0..2] = 0x0000, key[2..4] = seed BE, rest zero → seed 0 gives
        // 061709175 (pinned), so the padding path is exercised deterministically.
        let key = [0u8; 32];
        assert_eq!(device_id_from_pubkey(&key), "061709175");
        let id = device_id_from_pubkey(&key);
        assert_eq!(id.len(), DEVICE_ID_LEN);
        assert!(id.starts_with('0'));
    }

    #[test]
    fn id_hashes_key_bytes_not_the_hex_text() {
        // Guard against hashing the hex string instead of the raw key bytes.
        let hex_text = "a".repeat(64);
        assert_ne!(
            device_id_from_pubkey(&KEY_A),
            device_id_from_pubkey(hex_text.as_bytes())
        );
    }

    #[test]
    fn validator_accepts_only_nine_digits() {
        assert!(is_valid_device_id("708027029"));
        assert!(is_valid_device_id("000000000"));
        assert!(!is_valid_device_id("70802702")); // 8
        assert!(!is_valid_device_id("7080270290")); // 10
        assert!(!is_valid_device_id("70802702a"));
        assert!(!is_valid_device_id("7080 2702"));
        assert!(!is_valid_device_id(""));
        assert!(!is_valid_device_id("７０８０２７０２９")); // fullwidth digits
    }

    #[test]
    fn derived_id_passes_the_validator() {
        assert!(is_valid_device_id(&device_id_from_pubkey(&KEY_A)));
        assert!(is_valid_device_id(&device_id_from_pubkey(&KEY_B)));
    }
}
