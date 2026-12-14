//! Password-based authentication for the unattended host (F1-4).
//!
//! * [`spake2`] — the password proof (roles, identities, session key).
//! * [`password_store`] — where the host keeps the password (DPAPI on Windows).
//! * [`rate_limit`] — 5 failures per minute per ID, then a 60 s lockout.
//!
//! # End-to-end shape (F1-12 wires this to the network)
//!
//! ```text
//! host                                     viewer
//!   │  password = store.get()                │
//!   │  HostAuth::start()  → msg_host         │
//!   │── AUTH_CHALLENGE(msg_host) ──────────▶ │
//!   │                                        │  ViewerAuth::start() → msg_viewer
//!   │                                        │  key_v = ViewerAuth::finish(msg_host)
//!   │◀────────── AUTH_RESPONSE(msg_viewer) ──│
//!   │  key_h = HostAuth::finish(msg_viewer)  │
//!   │  compare key_confirm(key_h, t) vs      │
//!   │          key_confirm_viewer            │
//!   │  equal → AUTH_OK, else AUTH_FAILED     │
//! ```
//!
//! `AUTH_FAILED.code` is `auth_failed` for a password mismatch and `rate_limited`
//! (with `lockout_s`) when [`RateLimiter`] refuses the attempt. The limiter is
//! driven by the host before `HostAuth::start` is called.
//!
//! Transcript scope (§4.1): the viewer's `key_confirm_viewer` covers
//! `HELLO ‖ AUTH_CHALLENGE`; the host's `key_confirm_host` (in `AUTH_OK`)
//! covers `HELLO ‖ AUTH_CHALLENGE ‖ AUTH_RESPONSE`.

pub mod password_store;
pub mod rate_limit;
pub mod spake2;

pub use password_store::{PasswordError, PasswordStore};
pub use rate_limit::{LOCKOUT_SECS, MAX_ATTEMPTS, RateLimiter, Verdict, WINDOW_SECS};
pub use spake2::{AuthError, HostAuth, SESSION_KEY_LEN, ViewerAuth, derive_session_key};

use crate::protocol::msg::auth_mode;

/// Which `auth_mode` the host announces in `AUTH_CHALLENGE` (`docs/protocol.md` §4).
///
/// * no password set → consent only (a human must approve on the host);
/// * password set, consent not required → password only (unattended, H-3);
/// * password set, consent required → password + consent (H-4).
pub fn auth_mode_for(password_set: bool, require_consent: bool) -> u8 {
    if !password_set {
        auth_mode::CONSENT_ONLY
    } else if require_consent {
        auth_mode::PASSWORD_CONSENT
    } else {
        auth_mode::PASSWORD_ONLY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Transcript, key_confirm, tags_match};
    use crate::protocol::Message;
    use crate::protocol::msg::{AuthChallenge, AuthResponse, Hello, auth_mode};

    const HOST_ID: [u8; 9] = *b"100000001";
    const VIEWER_ID: [u8; 9] = *b"200000002";
    const PASSWORD: &str = "kopi-tubruk-2019";

    /// Result of one full `AUTH_CHALLENGE`/`AUTH_RESPONSE` exchange, at the
    /// crypto level (no sockets). F1-12 sends exactly these bytes over the wire.
    struct Exchange {
        viewer_key: [u8; 32],
        host_key: [u8; 32],
        /// Tag the viewer puts in `AUTH_RESPONSE.key_confirm_viewer`.
        viewer_confirm: [u8; 32],
        /// What the host computes to check that tag (from its own key).
        host_expected_for_viewer: [u8; 32],
        /// Tag the host puts in `AUTH_OK.key_confirm_host`.
        host_confirm: [u8; 32],
        /// What the viewer computes to check `AUTH_OK.key_confirm_host`.
        viewer_expected_for_host: [u8; 32],
    }

    impl Exchange {
        /// Did the host accept the viewer's proof? (what AUTH_OK vs AUTH_FAILED turns on)
        fn host_accepts_viewer(&self) -> bool {
            tags_match(&self.viewer_confirm, &self.host_expected_for_viewer)
        }

        /// Did the viewer accept the host's proof?
        fn viewer_accepts_host(&self) -> bool {
            tags_match(&self.host_confirm, &self.viewer_expected_for_host)
        }
    }

    fn exchange(host_password: &str, viewer_password: &str) -> Exchange {
        // HELLO (payload stands in for the real framed message).
        let hello_payload = Message::Hello(Hello {
            proto_min: 1,
            proto_max: 1,
            viewer_id: VIEWER_ID,
            viewer_pubkey: [0x11; 32],
            caps: 7,
            client_version: "0.1.4".to_owned(),
        })
        .encode_payload()
        .unwrap();

        // --- host: AUTH_CHALLENGE with its SPAKE2 message ------------------
        let (host_auth, msg_host) = HostAuth::start(host_password, &HOST_ID, &VIEWER_ID).unwrap();
        let challenge_payload = Message::AuthChallenge(AuthChallenge {
            session_id: 0xabc,
            auth_mode: auth_mode::PASSWORD_ONLY,
            spake2_msg_host: msg_host.clone(),
            attempts_left: 5,
            lockout_s: 0,
            host_fingerprint: [0x22; 16],
        })
        .encode_payload()
        .unwrap();

        // --- viewer: start → finish(msg_host) → key_v, tag over H‖C -------
        let (viewer_auth, msg_viewer) =
            ViewerAuth::start(viewer_password, &HOST_ID, &VIEWER_ID).unwrap();
        let viewer_key = viewer_auth.finish(&msg_host).unwrap();
        let mut viewer_transcript = Transcript::new();
        viewer_transcript.push(&hello_payload);
        viewer_transcript.push(&challenge_payload);
        let viewer_confirm = key_confirm(&viewer_key, &viewer_transcript);

        // --- host: finish(msg_viewer) → key_h, check the viewer's tag -----
        let host_key = host_auth.finish(&msg_viewer).unwrap();
        let mut host_transcript = Transcript::new();
        host_transcript.push(&hello_payload);
        host_transcript.push(&challenge_payload);
        let host_expected_for_viewer = key_confirm(&host_key, &host_transcript);

        // AUTH_RESPONSE payload (what the host can now hash) → host's own tag.
        let response_payload = Message::AuthResponse(AuthResponse {
            spake2_msg_viewer: msg_viewer.clone(),
            key_confirm_viewer: viewer_confirm,
        })
        .encode_payload()
        .unwrap();
        let mut host_transcript_full = host_transcript.clone();
        host_transcript_full.push(&response_payload);
        let host_confirm = key_confirm(&host_key, &host_transcript_full);

        // The viewer, after sending AUTH_RESPONSE, hashes the same three payloads.
        let mut viewer_transcript_full = viewer_transcript.clone();
        viewer_transcript_full.push(&response_payload);
        let viewer_expected_for_host = key_confirm(&viewer_key, &viewer_transcript_full);

        Exchange {
            viewer_key,
            host_key,
            viewer_confirm,
            host_expected_for_viewer,
            host_confirm,
            viewer_expected_for_host,
        }
    }

    #[test]
    fn correct_password_is_accepted_by_both_sides() {
        let ex = exchange(PASSWORD, PASSWORD);
        assert_eq!(ex.viewer_key, ex.host_key);
        assert!(
            ex.host_accepts_viewer(),
            "host must accept the viewer's tag"
        );
        assert!(
            ex.viewer_accepts_host(),
            "viewer must accept the host's tag"
        );
    }

    #[test]
    fn wrong_viewer_password_is_rejected_by_the_host() {
        let ex = exchange(PASSWORD, "wrong-password");
        assert_ne!(ex.viewer_key, ex.host_key);
        assert!(
            !ex.host_accepts_viewer(),
            "a wrong password must not pass the host's key confirmation"
        );
        // And symmetrically the viewer would not accept the host either.
        assert!(!ex.viewer_accepts_host());
    }

    #[test]
    fn wrong_host_password_is_rejected_too() {
        let ex = exchange("wrong-password", PASSWORD);
        assert!(!ex.host_accepts_viewer());
        assert!(!ex.viewer_accepts_host());
    }

    #[test]
    fn viewer_and_host_tags_are_different_values() {
        // The two confirmations cover different transcripts; they must not be
        // interchangeable (a replayed AUTH_OK tag must not validate as viewer).
        let ex = exchange(PASSWORD, PASSWORD);
        assert_ne!(ex.viewer_confirm, ex.host_confirm);
    }

    #[test]
    fn auth_mode_selection() {
        assert_eq!(auth_mode_for(false, false), auth_mode::CONSENT_ONLY);
        assert_eq!(auth_mode_for(false, true), auth_mode::CONSENT_ONLY);
        assert_eq!(auth_mode_for(true, false), auth_mode::PASSWORD_ONLY);
        assert_eq!(auth_mode_for(true, true), auth_mode::PASSWORD_CONSENT);
    }

    #[test]
    fn limiter_blocks_the_sixth_attempt_end_to_end() {
        let id = std::str::from_utf8(&HOST_ID).unwrap();
        let mut limiter = RateLimiter::new();
        let mut now = 1_000u64;
        let mut last = Verdict::Allowed { attempts_left: 5 };

        for _ in 0..5 {
            assert!(limiter.check(id, now).is_allowed());
            // Wrong password → the host would answer AUTH_FAILED{auth_failed}.
            let ex = exchange(PASSWORD, "guess");
            assert!(!ex.host_accepts_viewer());
            last = limiter.record_failure(id, now);
            now += 1;
        }
        assert_eq!(last, Verdict::Locked { lockout_s: 60 });
        assert_eq!(limiter.check(id, now), Verdict::Locked { lockout_s: 59 });

        // 60 s after the lockout started: allowed again, and the real password works.
        now += 60;
        assert!(limiter.check(id, now).is_allowed());
        let ex = exchange(PASSWORD, PASSWORD);
        assert!(ex.host_accepts_viewer());
        limiter.record_success(id);
        assert_eq!(limiter.tracked_ids(), 0);
    }

    #[test]
    fn the_password_from_the_store_is_the_one_spake2_accepts() {
        let dir =
            std::env::temp_dir().join(format!("deskmate-auth-test-{}-mod", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("password.bin");
        let store = PasswordStore::new(&path);
        store.set(PASSWORD).unwrap();

        let stored = store.get().unwrap().unwrap();
        let ex = exchange(&stored, PASSWORD);
        assert!(ex.host_accepts_viewer());

        // And a different stored password does not.
        let ex_bad = exchange("something-else", PASSWORD);
        assert!(!ex_bad.host_accepts_viewer());
        let _ = std::fs::remove_dir_all(dir);
    }
}
