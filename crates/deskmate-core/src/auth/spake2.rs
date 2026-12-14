//! Password proof with SPAKE2 (ADR-0002 §3, F1-4).
//!
//! The host stores the password (DPAPI, [`super::password_store`]). It never
//! goes on the wire: both sides run SPAKE2 with the same password and identities
//! and end up with the same session key **iff** the passwords match. A wrong
//! password produces a different key, which then fails the key confirmation
//! (`AUTH_FAILED{auth_failed}`).
//!
//! # Roles
//!
//! SPAKE2's `A`/`B` roles map to viewer/host. The host speaks first (it sends
//! `AUTH_CHALLENGE` with `spake2_msg_host`), so the host is `B` and the viewer
//! is `A`:
//!
//! ```text
//! host   : start_b(password, id_a=viewer_id, id_b=host_id) → msg_host  (AUTH_CHALLENGE)
//! viewer : start_a(password, id_a=viewer_id, id_b=host_id) → msg_viewer (AUTH_RESPONSE)
//!          finish(msg_host) → key
//! host   : finish(msg_viewer) → key
//! ```
//!
//! # Identities
//!
//! `id_a` is the viewer's 9-digit device ID and `id_b` the host's. Both sides
//! know both before the exchange (viewer dials the host's ID, host reads
//! `viewer_id` from `HELLO`), and binding them into SPAKE2 stops a message from
//! being replayed against a different pair of devices.
//!
//! # Session key
//!
//! The raw SPAKE2 key is domain-separated and hashed to 32 bytes:
//! `session_key = BLAKE2s-256("deskmate-session-key-v1" ‖ spake2_key)`. That
//! value feeds `crypto::key_confirm` (§4.1).

use blake2::Blake2s256;
use blake2::digest::Digest;
use spake2::{Ed25519Group, Identity, Password, Spake2};

/// Domain separator for the session-key derivation.
pub const SESSION_KEY_DOMAIN: &[u8] = b"deskmate-session-key-v1";
/// Session key length.
pub const SESSION_KEY_LEN: usize = 32;

/// Something went wrong proving the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// SPAKE2 rejected a message (wrong length, not a group element, …).
    Spake2(String),
    /// The password was empty — there is nothing to prove; use consent only.
    EmptyPassword,
    /// The two `finish` outputs disagreed: the peer does not know the password.
    WrongPassword,
}

impl AuthError {
    /// Reason code for the wire / logs.
    pub fn code(&self) -> crate::ErrorCode {
        match self {
            AuthError::WrongPassword => crate::ErrorCode::AuthFailed,
            AuthError::Spake2(_) => crate::ErrorCode::ProtocolError,
            AuthError::EmptyPassword => crate::ErrorCode::ConfigInvalid,
        }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Spake2(m) => write!(f, "spake2: {m}"),
            AuthError::EmptyPassword => f.write_str("password is empty — use consent-only mode"),
            AuthError::WrongPassword => f.write_str("password does not match"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Hash the raw SPAKE2 key into the 32-byte session key.
pub fn derive_session_key(spake2_key: &[u8]) -> [u8; SESSION_KEY_LEN] {
    let mut hasher = Blake2s256::new();
    hasher.update(SESSION_KEY_DOMAIN);
    hasher.update(spake2_key);
    let digest = hasher.finalize();
    let mut out = [0u8; SESSION_KEY_LEN];
    out.copy_from_slice(&digest);
    out
}

fn identities(host_id: &[u8; 9], viewer_id: &[u8; 9]) -> (Identity, Identity) {
    // SPAKE2 identities are ordered: A = viewer (initiator), B = host.
    (Identity::new(viewer_id), Identity::new(host_id))
}

/// Host side of the SPAKE2 exchange (`B`).
pub struct HostAuth {
    state: Spake2<Ed25519Group>,
}

impl HostAuth {
    /// Begin the host side; the returned bytes go into `AUTH_CHALLENGE.spake2_msg_host`.
    pub fn start(
        password: &str,
        host_id: &[u8; 9],
        viewer_id: &[u8; 9],
    ) -> Result<(HostAuth, Vec<u8>), AuthError> {
        if password.is_empty() {
            return Err(AuthError::EmptyPassword);
        }
        let (id_a, id_b) = identities(host_id, viewer_id);
        let (state, msg) = Spake2::<Ed25519Group>::start_b(&Password::new(password), &id_a, &id_b);
        Ok((HostAuth { state }, msg))
    }

    /// Consume `AUTH_RESPONSE.spake2_msg_viewer` and derive the session key.
    ///
    /// Succeeds even for a wrong password (SPAKE2 cannot tell locally) — the
    /// mismatch only shows up when the key confirmation tags differ.
    pub fn finish(self, msg_viewer: &[u8]) -> Result<[u8; SESSION_KEY_LEN], AuthError> {
        let key = self
            .state
            .finish(msg_viewer)
            .map_err(|e| AuthError::Spake2(format!("{e:?}")))?;
        Ok(derive_session_key(&key))
    }
}

/// Viewer side of the SPAKE2 exchange (`A`).
pub struct ViewerAuth {
    state: Spake2<Ed25519Group>,
}

impl ViewerAuth {
    /// Begin the viewer side; the returned bytes go into `AUTH_RESPONSE.spake2_msg_viewer`.
    pub fn start(
        password: &str,
        host_id: &[u8; 9],
        viewer_id: &[u8; 9],
    ) -> Result<(ViewerAuth, Vec<u8>), AuthError> {
        if password.is_empty() {
            return Err(AuthError::EmptyPassword);
        }
        let (id_a, id_b) = identities(host_id, viewer_id);
        let (state, msg) = Spake2::<Ed25519Group>::start_a(&Password::new(password), &id_a, &id_b);
        Ok((ViewerAuth { state }, msg))
    }

    /// Consume `AUTH_CHALLENGE.spake2_msg_host` and derive the session key.
    pub fn finish(self, msg_host: &[u8]) -> Result<[u8; SESSION_KEY_LEN], AuthError> {
        let key = self
            .state
            .finish(msg_host)
            .map_err(|e| AuthError::Spake2(format!("{e:?}")))?;
        Ok(derive_session_key(&key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_ID: [u8; 9] = *b"100000001";
    const VIEWER_ID: [u8; 9] = *b"200000002";
    const PASSWORD: &str = "kopi-tubruk-2019";

    /// Run the exchange, returning `(viewer_key, host_key)`.
    fn exchange(
        host_pw: &str,
        viewer_pw: &str,
    ) -> (Result<[u8; 32], AuthError>, Result<[u8; 32], AuthError>) {
        let (host, msg_host) = HostAuth::start(host_pw, &HOST_ID, &VIEWER_ID).unwrap();
        let (viewer, msg_viewer) = ViewerAuth::start(viewer_pw, &HOST_ID, &VIEWER_ID).unwrap();
        let viewer_key = viewer.finish(&msg_host);
        let host_key = host.finish(&msg_viewer);
        (viewer_key, host_key)
    }

    #[test]
    fn matching_passwords_yield_the_same_session_key() {
        let (v, h) = exchange(PASSWORD, PASSWORD);
        let v = v.unwrap();
        let h = h.unwrap();
        assert_eq!(v, h);
        assert_eq!(v.len(), 32);
        assert_ne!(v, [0u8; 32]);
    }

    #[test]
    fn messages_are_not_the_password() {
        let (_, msg_host) = HostAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        let (_, msg_viewer) = ViewerAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        for msg in [&msg_host, &msg_viewer] {
            assert!(
                !msg.windows(PASSWORD.len())
                    .any(|w| w == PASSWORD.as_bytes())
            );
            assert!(msg.len() >= 32, "spake2 message is {} bytes", msg.len());
        }
    }

    #[test]
    fn wrong_password_yields_different_keys() {
        let (v, h) = exchange(PASSWORD, "salah-password");
        let v = v.unwrap();
        let h = h.unwrap();
        assert_ne!(v, h, "wrong password must not produce the same key");
    }

    #[test]
    fn wrong_password_also_differs_the_other_way_round() {
        let (v, h) = exchange("salah-password", PASSWORD);
        assert_ne!(v.unwrap(), h.unwrap());
    }

    #[test]
    fn keys_differ_per_session_even_with_the_same_password() {
        let (v1, h1) = exchange(PASSWORD, PASSWORD);
        let (v2, h2) = exchange(PASSWORD, PASSWORD);
        assert_eq!(v1.unwrap(), h1.unwrap());
        assert_eq!(v2.unwrap(), h2.unwrap());
        let (_v1, _) = exchange(PASSWORD, PASSWORD);
        assert_ne!(
            exchange(PASSWORD, PASSWORD).0.unwrap(),
            exchange(PASSWORD, PASSWORD).0.unwrap(),
            "fresh ephemeral per handshake"
        );
    }

    #[test]
    fn identities_are_bound_into_the_key() {
        // Same password, but the host believes it is talking to another viewer.
        let (host, msg_host) = HostAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        let other_viewer = *b"299999999";
        let (viewer, msg_viewer) = ViewerAuth::start(PASSWORD, &HOST_ID, &other_viewer).unwrap();
        let v = viewer.finish(&msg_host).unwrap();
        let h = host.finish(&msg_viewer).unwrap();
        assert_ne!(v, h, "SPAKE2 must bind both identities");
    }

    #[test]
    fn empty_password_is_refused() {
        let err = match HostAuth::start("", &HOST_ID, &VIEWER_ID) {
            Ok(_) => panic!("empty password accepted by host"),
            Err(e) => e,
        };
        assert_eq!(err, AuthError::EmptyPassword);
        assert_eq!(err.code(), crate::ErrorCode::ConfigInvalid);
        let err = match ViewerAuth::start("", &HOST_ID, &VIEWER_ID) {
            Ok(_) => panic!("empty password accepted by viewer"),
            Err(e) => e,
        };
        assert_eq!(err, AuthError::EmptyPassword);
    }

    #[test]
    fn malformed_message_is_an_error_not_a_panic() {
        let (host, _msg_host) = HostAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        assert!(matches!(host.finish(&[1, 2, 3]), Err(AuthError::Spake2(_))));

        let (viewer, _msg_viewer) = ViewerAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        assert!(matches!(viewer.finish(&[]), Err(AuthError::Spake2(_))));
    }

    #[test]
    fn session_key_is_domain_separated() {
        let key = derive_session_key(b"raw-spake2-key");
        assert_ne!(key, derive_session_key(b"raw-spake2-key-2"));
        // Not a bare hash of the raw key.
        let bare = Blake2s256::digest(b"raw-spake2-key");
        assert_ne!(&key[..], &bare[..]);
        assert_eq!(derive_session_key(b"x"), derive_session_key(b"x"));
    }

    #[test]
    fn message_sizes_are_documented() {
        let (_, msg_host) = HostAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        let (_, msg_viewer) = ViewerAuth::start(PASSWORD, &HOST_ID, &VIEWER_ID).unwrap();
        println!(
            "spake2 msg_host = {} bytes, msg_viewer = {} bytes",
            msg_host.len(),
            msg_viewer.len()
        );
        // Ed25519Group SPAKE2 messages are 33 bytes on this side of the crate
        // (compressed point + nothing else) — assert a sane ceiling.
        assert!(msg_host.len() <= 64);
        assert!(msg_viewer.len() <= 64);
    }
}
