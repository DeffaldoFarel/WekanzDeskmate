//! Noise XX handshake and transport cipher (ADR-0002 §2, F1-3).
//!
//! Suite: `Noise_XX_25519_ChaChaPoly_BLAKE2s` via `snow`.
//!
//! # How the three handshake messages map to the protocol
//!
//! XX is a three-message pattern:
//!
//! ```text
//! viewer → host : e                       carried in HELLO
//! host → viewer : e, ee, s, es            carried in AUTH_CHALLENGE
//! viewer → host : s, se                   carried in AUTH_RESPONSE
//! ```
//!
//! The envelope payload of those three messages is the **Noise handshake
//! message**, and the protocol payload (`Hello`, `AuthChallenge`,
//! `AuthResponse`) travels *inside* it as the Noise payload:
//!
//! ```text
//! HELLO payload = noise_write(postcard(Hello))
//! ```
//!
//! From `AUTH_OK` onwards the Noise transport cipher wraps the payload instead
//! ([`Transport::encrypt`] / [`Transport::decrypt`]) and `flags.bit0` is 1.
//!
//! # Static keys
//!
//! The Noise static key is the X25519 key derived from the Ed25519 identity
//! ([`DeviceIdentity::x25519_secret`]). After the handshake both sides can
//! check `remote_static()` against the peer's advertised Ed25519 key —
//! [`crate::identity::x25519_public_from_ed25519`] does that conversion.
//! A mismatch means the peer signed one key and handshook with another: reject.

use snow::{Builder, HandshakeState, TransportState};

use crate::identity::DeviceIdentity;
use crate::protocol::msg::NOISE_TAG_LEN;

/// The exact Noise protocol name. Changing it is a protocol break.
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

/// Largest message the Noise spec allows; read/write buffers are sized for it.
pub const MAX_NOISE_MSG: usize = 65_535;

/// What went wrong inside the Noise layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoiseError {
    /// The parameter string or a builder setting was rejected.
    Params(String),
    /// A handshake step failed (wrong order, bad token, auth failure).
    Handshake(String),
    /// The handshake is not finished yet.
    NotFinished,
    /// Decryption or authentication of a transport message failed.
    Decrypt,
    /// Encryption failed (message too large for the Noise framing).
    Encrypt(String),
}

impl NoiseError {
    /// Reason code for the wire / logs. A failed decrypt is a protocol error;
    /// the rest are local/configuration problems.
    pub fn code(&self) -> crate::ErrorCode {
        match self {
            NoiseError::Decrypt => crate::ErrorCode::ProtocolError,
            NoiseError::Handshake(_) => crate::ErrorCode::AuthFailed,
            _ => crate::ErrorCode::Internal,
        }
    }
}

impl std::fmt::Display for NoiseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoiseError::Params(m) => write!(f, "noise params: {m}"),
            NoiseError::Handshake(m) => write!(f, "noise handshake failed: {m}"),
            NoiseError::NotFinished => f.write_str("noise handshake is not finished"),
            NoiseError::Decrypt => f.write_str("noise decrypt failed"),
            NoiseError::Encrypt(m) => write!(f, "noise encrypt failed: {m}"),
        }
    }
}

impl std::error::Error for NoiseError {}

fn params() -> Result<snow::params::NoiseParams, NoiseError> {
    NOISE_PARAMS
        .parse()
        .map_err(|e: snow::Error| NoiseError::Params(e.to_string()))
}

/// A Noise XX handshake in progress.
///
/// `Handshake` is consumed by [`Handshake::finish`] — there is no way back from
/// a finished handshake to the handshake state.
pub struct Handshake {
    state: HandshakeState,
}

impl Handshake {
    /// Viewer side (`HELLO` first).
    pub fn initiator(identity: &DeviceIdentity) -> Result<Handshake, NoiseError> {
        // The builder borrows the secret key for its own lifetime, so it is
        // created here and consumed by `build_initiator` before returning.
        let secret = identity.x25519_secret();
        let state = Builder::new(params()?)
            .local_private_key(&secret)
            .map_err(|e| NoiseError::Params(e.to_string()))?
            .build_initiator()
            .map_err(|e| NoiseError::Params(e.to_string()))?;
        Ok(Handshake { state })
    }

    /// Host side (`AUTH_CHALLENGE` after `HELLO`).
    pub fn responder(identity: &DeviceIdentity) -> Result<Handshake, NoiseError> {
        let secret = identity.x25519_secret();
        let state = Builder::new(params()?)
            .local_private_key(&secret)
            .map_err(|e| NoiseError::Params(e.to_string()))?
            .build_responder()
            .map_err(|e| NoiseError::Params(e.to_string()))?;
        Ok(Handshake { state })
    }

    /// True when the initiator writes / the responder reads the next message.
    /// After the third message the handshake is finished on both sides.
    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Whose turn is it to write the next handshake message.
    pub fn is_my_turn(&self) -> bool {
        self.state.is_my_turn()
    }

    /// Produce the next handshake message, carrying `payload` inside it.
    pub fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let n = self
            .state
            .write_message(payload, &mut buf)
            .map_err(|e| NoiseError::Handshake(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Consume the peer's handshake message, returning the payload it carried.
    pub fn read(&mut self, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let n = self
            .state
            .read_message(message, &mut buf)
            .map_err(|e| match e {
                snow::Error::Decrypt => NoiseError::Decrypt,
                other => NoiseError::Handshake(other.to_string()),
            })?;
        buf.truncate(n);
        Ok(buf)
    }

    /// The peer's static X25519 public key, once it has been transmitted
    /// (after `AUTH_CHALLENGE` on the viewer, after `AUTH_RESPONSE` on the host).
    pub fn remote_static(&self) -> Option<[u8; 32]> {
        self.state.get_remote_static().and_then(|slice| {
            let mut out = [0u8; 32];
            if slice.len() == 32 {
                out.copy_from_slice(slice);
                Some(out)
            } else {
                None
            }
        })
    }

    /// Noise's own transcript hash (`h`) — equal on both sides after the
    /// handshake. Useful for debugging; key confirmation uses [`super::confirm`].
    pub fn handshake_hash(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(self.state.get_handshake_hash());
        out
    }

    /// Switch to transport mode. Fails if the handshake is not complete.
    pub fn finish(self) -> Result<Transport, NoiseError> {
        if !self.state.is_handshake_finished() {
            return Err(NoiseError::NotFinished);
        }
        let state = self
            .state
            .into_transport_mode()
            .map_err(|e| NoiseError::Handshake(e.to_string()))?;
        Ok(Transport { state })
    }
}

/// The Noise transport cipher — one per direction inside one session.
///
/// Each direction has its own nonce counter, so a transport must be used for
/// one connection only (re-keying is out of scope for v1).
pub struct Transport {
    state: TransportState,
}

impl Transport {
    /// Encrypt a payload: `len(plaintext) + 16` bytes out.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut buf = vec![0u8; plaintext.len() + NOISE_TAG_LEN];
        let n = self
            .state
            .write_message(plaintext, &mut buf)
            .map_err(|e| NoiseError::Encrypt(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Decrypt a payload. A tampered ciphertext fails with [`NoiseError::Decrypt`].
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if ciphertext.len() < NOISE_TAG_LEN {
            return Err(NoiseError::Decrypt);
        }
        let mut buf = vec![0u8; ciphertext.len()];
        let n = self
            .state
            .read_message(ciphertext, &mut buf)
            .map_err(|_| NoiseError::Decrypt)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// The peer's static X25519 public key (still available after `finish`).
    pub fn remote_static(&self) -> Option<[u8; 32]> {
        self.state.get_remote_static().and_then(|slice| {
            let mut out = [0u8; 32];
            if slice.len() == 32 {
                out.copy_from_slice(slice);
                Some(out)
            } else {
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED_VIEWER: [u8; 32] = [0x11; 32];
    const SEED_HOST: [u8; 32] = [0x22; 32];
    const SEED_MALLORY: [u8; 32] = [0x33; 32];

    fn viewer() -> DeviceIdentity {
        DeviceIdentity::from_seed(&SEED_VIEWER)
    }

    fn host() -> DeviceIdentity {
        DeviceIdentity::from_seed(&SEED_HOST)
    }

    /// Run a complete XX handshake, returning both transport states plus the
    /// three wire messages.
    fn handshake() -> (Transport, Transport, Vec<Vec<u8>>) {
        let v = viewer();
        let h = host();
        let mut viewer_hs = Handshake::initiator(&v).unwrap();
        let mut host_hs = Handshake::responder(&h).unwrap();

        let m1 = viewer_hs.write(b"hello").unwrap();
        let p1 = host_hs.read(&m1).unwrap();
        assert_eq!(p1, b"hello");

        let m2 = host_hs.write(b"challenge").unwrap();
        let p2 = viewer_hs.read(&m2).unwrap();
        assert_eq!(p2, b"challenge");

        let m3 = viewer_hs.write(b"response").unwrap();
        let p3 = host_hs.read(&m3).unwrap();
        assert_eq!(p3, b"response");

        assert!(viewer_hs.is_finished());
        assert!(host_hs.is_finished());
        let vt = viewer_hs.finish().unwrap();
        let ht = host_hs.finish().unwrap();
        (vt, ht, vec![m1, m2, m3])
    }

    #[test]
    fn params_string_is_the_adr_one() {
        assert_eq!(NOISE_PARAMS, "Noise_XX_25519_ChaChaPoly_BLAKE2s");
        assert!(NOISE_PARAMS.parse::<snow::params::NoiseParams>().is_ok());
    }

    #[test]
    fn xx_handshake_completes_and_payloads_round_trip() {
        let (mut vt, mut ht, msgs) = handshake();
        // XX: 3 messages, each at least an ephemeral key (32 bytes).
        assert_eq!(msgs.len(), 3);
        assert!(msgs[0].len() >= 32 + 5);
        // Message 2 carries e + s + payload + tag; message 3 carries s + payload + tag.
        assert!(msgs[1].len() >= 32 + 32 + 16 + 9);
        assert!(msgs[2].len() >= 32 + 16 + 8);

        let ct = vt.encrypt(b"ping from viewer").unwrap();
        assert_eq!(ct.len(), b"ping from viewer".len() + NOISE_TAG_LEN);
        assert_ne!(ct, b"ping from viewer");
        let pt = ht.decrypt(&ct).unwrap();
        assert_eq!(pt, b"ping from viewer");

        let ct2 = ht.encrypt(b"pong from host").unwrap();
        assert_eq!(vt.decrypt(&ct2).unwrap(), b"pong from host");
    }

    #[test]
    fn remote_static_matches_the_peers_ed25519_identity() {
        let v = viewer();
        let h = host();
        let mut viewer_hs = Handshake::initiator(&v).unwrap();
        let mut host_hs = Handshake::responder(&h).unwrap();

        let m1 = viewer_hs.write(b"hello").unwrap();
        let _ = host_hs.read(&m1).unwrap();
        let m2 = host_hs.write(b"challenge").unwrap();
        let _ = viewer_hs.read(&m2).unwrap();
        let m3 = viewer_hs.write(b"response").unwrap();
        let _ = host_hs.read(&m3).unwrap();

        // Host learns the viewer's static key from msg 3; viewer learns the
        // host's from msg 2.
        assert_eq!(host_hs.remote_static(), Some(v.x25519_public()));
        assert_eq!(viewer_hs.remote_static(), Some(h.x25519_public()));

        // And that X25519 key converts back from the Ed25519 public key.
        assert_eq!(
            crate::identity::x25519_public_from_ed25519(&v.public_key()),
            Some(v.x25519_public())
        );
        assert_eq!(
            crate::identity::x25519_public_from_ed25519(&h.public_key()),
            Some(h.x25519_public())
        );
    }

    #[test]
    fn remote_static_survives_into_transport_mode() {
        let (vt, ht, _) = handshake();
        assert_eq!(vt.remote_static(), Some(host().x25519_public()));
        assert_eq!(ht.remote_static(), Some(viewer().x25519_public()));
    }

    #[test]
    fn handshake_hash_is_equal_on_both_sides_and_differs_per_run() {
        let v = viewer();
        let h = host();

        let mut viewer_hs = Handshake::initiator(&v).unwrap();
        let mut host_hs = Handshake::responder(&h).unwrap();
        let m1 = viewer_hs.write(b"hello").unwrap();
        let _ = host_hs.read(&m1).unwrap();
        let m2 = host_hs.write(b"challenge").unwrap();
        let _ = viewer_hs.read(&m2).unwrap();
        let m3 = viewer_hs.write(b"response").unwrap();
        let _ = host_hs.read(&m3).unwrap();
        assert_eq!(viewer_hs.handshake_hash(), host_hs.handshake_hash());

        // A second handshake between the same identities uses fresh ephemerals
        // → different transcript hash.
        let (a, b) = (
            Handshake::initiator(&v).unwrap(),
            Handshake::responder(&h).unwrap(),
        );
        drop((a, b));
        let mut viewer_hs2 = Handshake::initiator(&v).unwrap();
        let mut host_hs2 = Handshake::responder(&h).unwrap();
        let m1b = viewer_hs2.write(b"hello").unwrap();
        let _ = host_hs2.read(&m1b).unwrap();
        let m2b = host_hs2.write(b"challenge").unwrap();
        let _ = viewer_hs2.read(&m2b).unwrap();
        let m3b = viewer_hs2.write(b"response").unwrap();
        let _ = host_hs2.read(&m3b).unwrap();
        assert_ne!(viewer_hs.handshake_hash(), viewer_hs2.handshake_hash());
        assert_ne!(m1, m1b, "ephemeral keys must be fresh per handshake");
    }

    #[test]
    fn tampered_transport_ciphertext_is_rejected() {
        let (mut vt, mut ht, _) = handshake();
        let mut ct = vt.encrypt(b"secret payload").unwrap();
        let mid = ct.len() / 2;
        ct[mid] ^= 0x01;
        assert_eq!(ht.decrypt(&ct), Err(NoiseError::Decrypt));
        assert_eq!(NoiseError::Decrypt.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn truncated_ciphertext_is_rejected() {
        let (mut vt, mut ht, _) = handshake();
        let ct = vt.encrypt(b"secret payload").unwrap();
        assert_eq!(
            ht.decrypt(&ct[..NOISE_TAG_LEN - 1]),
            Err(NoiseError::Decrypt)
        );
        assert_eq!(ht.decrypt(&ct[..ct.len() - 1]), Err(NoiseError::Decrypt));
    }

    #[test]
    fn replayed_message_is_rejected() {
        let (mut vt, mut ht, _) = handshake();
        let ct = vt.encrypt(b"once").unwrap();
        assert_eq!(ht.decrypt(&ct).unwrap(), b"once");
        // Same ciphertext again: the nonce advanced, so authentication fails.
        assert_eq!(ht.decrypt(&ct), Err(NoiseError::Decrypt));
    }

    #[test]
    fn direction_keys_are_separate() {
        // Each direction has its own key: a transport cannot decrypt what it
        // itself just encrypted (the host encrypts, then tries to read it).
        let (mut vt, mut ht, _) = handshake();
        let ct = ht.encrypt(b"x").unwrap();
        assert_eq!(ht.decrypt(&ct), Err(NoiseError::Decrypt));
        // The peer, however, reads it fine.
        assert_eq!(vt.decrypt(&ct).unwrap(), b"x");
    }

    #[test]
    fn third_party_cannot_read_a_session() {
        let (mut vt, mut ht, _) = handshake();
        let ct = vt.encrypt(b"private").unwrap();

        // Mallory runs her own initiator against a fresh host responder and
        // tries to decrypt the ciphertext with her transport state.
        let m = DeviceIdentity::from_seed(&SEED_MALLORY);
        let mut mallory_hs = Handshake::initiator(&m).unwrap();
        let mut host2_hs = Handshake::responder(&host()).unwrap();
        let m1 = mallory_hs.write(b"hello").unwrap();
        let _ = host2_hs.read(&m1).unwrap();
        let m2 = host2_hs.write(b"challenge").unwrap();
        let _ = mallory_hs.read(&m2).unwrap();
        let m3 = mallory_hs.write(b"response").unwrap();
        let _ = host2_hs.read(&m3).unwrap();
        let mut mallory_t = mallory_hs.finish().unwrap();
        assert_eq!(mallory_t.decrypt(&ct), Err(NoiseError::Decrypt));
        // And the real host still reads it fine.
        assert_eq!(ht.decrypt(&ct).unwrap(), b"private");
    }

    #[test]
    fn wrong_handshake_order_is_rejected() {
        let v = viewer();
        let h = host();
        let mut viewer_hs = Handshake::initiator(&v).unwrap();
        let mut host_hs = Handshake::responder(&h).unwrap();

        let m1 = viewer_hs.write(b"hello").unwrap();
        // Responder reading message 1 twice: the second must fail.
        let _ = host_hs.read(&m1).unwrap();
        assert!(host_hs.read(&m1).is_err());
    }

    #[test]
    fn corrupted_handshake_message_is_rejected() {
        let v = viewer();
        let h = host();
        let mut viewer_hs = Handshake::initiator(&v).unwrap();
        let mut host_hs = Handshake::responder(&h).unwrap();
        let m1 = viewer_hs.write(b"hello").unwrap();
        let _ = host_hs.read(&m1).unwrap();
        let mut m2 = host_hs.write(b"challenge").unwrap();
        let last = m2.len() - 1;
        m2[last] ^= 0xff; // break the tag
        let err = viewer_hs.read(&m2).unwrap_err();
        assert_eq!(err, NoiseError::Decrypt);
        // A tampered handshake message is a protocol violation, not a bad password.
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn finish_before_completion_fails() {
        let mut viewer_hs = Handshake::initiator(&viewer()).unwrap();
        let _ = viewer_hs.write(b"hello").unwrap();
        // After message 1 the handshake is not finished.
        assert!(!viewer_hs.is_finished());
        let err = match viewer_hs.finish() {
            Ok(_) => panic!("finish succeeded before the handshake completed"),
            Err(e) => e,
        };
        assert_eq!(err, NoiseError::NotFinished);
    }

    #[test]
    fn empty_payloads_are_allowed() {
        let v = viewer();
        let h = host();
        let mut viewer_hs = Handshake::initiator(&v).unwrap();
        let mut host_hs = Handshake::responder(&h).unwrap();
        let m1 = viewer_hs.write(&[]).unwrap();
        assert_eq!(host_hs.read(&m1).unwrap(), Vec::<u8>::new());
        let m2 = host_hs.write(&[]).unwrap();
        assert_eq!(viewer_hs.read(&m2).unwrap(), Vec::<u8>::new());
        let m3 = viewer_hs.write(&[]).unwrap();
        assert_eq!(host_hs.read(&m3).unwrap(), Vec::<u8>::new());
        let mut vt = viewer_hs.finish().unwrap();
        let mut ht = host_hs.finish().unwrap();
        let ct = vt.encrypt(&[]).unwrap();
        assert_eq!(ct.len(), NOISE_TAG_LEN);
        assert_eq!(ht.decrypt(&ct).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn transport_message_with_payload_within_datagram_budget() {
        // §5.2: 24 envelope + 22 header + 16 tag + 1138 chunk = 1200.
        let (mut vt, mut ht, _) = handshake();
        let chunk = vec![0x5a; 1138];
        let ct = vt.encrypt(&chunk).unwrap();
        assert_eq!(ct.len(), 1138 + NOISE_TAG_LEN);
        assert_eq!(ct.len() + 24 + 22, 1200);
        assert_eq!(ht.decrypt(&ct).unwrap(), chunk);
    }
}
