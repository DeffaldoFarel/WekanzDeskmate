//! Cryptography for the session channel (ADR-0002).
//!
//! * [`noise`] — Noise XX handshake + transport cipher (`Noise_XX_25519_ChaChaPoly_BLAKE2s`).
//! * [`confirm`] — transcript hashing and key confirmation (§4.1).
//!
//! Password-based authentication (SPAKE2) lands in F1-4 as `crypto::spake2`.

pub mod confirm;
pub mod noise;

pub use confirm::{CONFIRM_LEN, Transcript, key_confirm, tags_match};
pub use noise::{Handshake, NOISE_PARAMS, NoiseError, Transport};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;
    use crate::protocol::envelope::{FLAG_ENCRYPTED, FLAG_FRAGMENTED};
    use crate::protocol::msg::{AuthChallenge, AuthResponse, Hello, Ping, auth_mode, msg_type};
    use crate::protocol::{Envelope, Message};

    const SEED_VIEWER: [u8; 32] = [0x11; 32];
    const SEED_HOST: [u8; 32] = [0x22; 32];
    /// Stand-in for the SPAKE2 output that F1-4 will supply.
    const SESSION_KEY: [u8; 32] = [0x5a; 32];

    fn viewer() -> DeviceIdentity {
        DeviceIdentity::from_seed(&SEED_VIEWER)
    }

    fn host() -> DeviceIdentity {
        DeviceIdentity::from_seed(&SEED_HOST)
    }

    /// An envelope whose payload is raw bytes (a Noise handshake message or a
    /// transport ciphertext) — not a postcard-encoded `Message`.
    fn frame(msg_type: u16, session_id: u64, seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
        let envelope =
            Envelope::new(msg_type, session_id, seq, payload.len() as u32).with_flags(flags);
        crate::protocol::encode(&envelope, payload)
    }

    /// Split a frame into `(msg_type, flags, payload)`.
    fn split(frame: &[u8]) -> (u16, u8, Vec<u8>) {
        let (envelope, payload) = crate::protocol::decode(frame).unwrap();
        (envelope.msg_type, envelope.flags, payload.to_vec())
    }

    #[test]
    fn handshake_three_messages_wire_format_transcript_and_transport() {
        let viewer_id = viewer();
        let host_id = host();

        let mut vh = Handshake::initiator(&viewer_id).unwrap();
        let mut hh = Handshake::responder(&host_id).unwrap();

        // ---- message 1: HELLO (envelope payload = Noise msg 1) -----------
        let hello = Message::Hello(Hello {
            proto_min: 1,
            proto_max: 1,
            viewer_id: *b"000000001",
            viewer_pubkey: viewer_id.public_key(),
            caps: 7,
            client_version: "0.1.3".to_owned(),
        });
        let hello_payload = hello.encode_payload().unwrap();
        let n1 = vh.write(&hello_payload).unwrap();
        // XX message 1 = ephemeral key (32) + payload in clear.
        assert_eq!(n1.len(), 32 + hello_payload.len());

        let frame1 = frame(msg_type::HELLO, 0, 1, &n1, 0);
        let (t1, f1, p1) = split(&frame1);
        assert_eq!(t1, msg_type::HELLO);
        assert_eq!(f1, 0, "handshake envelope flag bit0 stays 0 (§2)");
        assert_eq!(p1, n1, "envelope payload is exactly the Noise message");

        let inner = hh.read(&p1).unwrap();
        assert_eq!(inner, hello_payload);
        let parsed_hello = match Message::decode_payload(msg_type::HELLO, &inner).unwrap() {
            Message::Hello(h) => h,
            other => panic!("expected Hello, got {other:?}"),
        };
        assert_eq!(parsed_hello.viewer_pubkey, viewer_id.public_key());

        // ---- message 2: AUTH_CHALLENGE -----------------------------------
        let challenge = Message::AuthChallenge(AuthChallenge {
            session_id: 0x1234_5678,
            auth_mode: auth_mode::PASSWORD_ONLY,
            spake2_msg_host: vec![1, 2, 3],
            attempts_left: 5,
            lockout_s: 0,
            host_fingerprint: host_id.host_fingerprint(),
        });
        let challenge_payload = challenge.encode_payload().unwrap();
        let n2 = hh.write(&challenge_payload).unwrap();
        assert!(
            !n2.windows(challenge_payload.len())
                .any(|w| w == challenge_payload),
            "AUTH_CHALLENGE payload leaked in clear"
        );
        let frame2 = frame(msg_type::AUTH_CHALLENGE, 0x1234_5678, 1, &n2, 0);
        let (t2, _, p2) = split(&frame2);
        assert_eq!(t2, msg_type::AUTH_CHALLENGE);
        assert_eq!(vh.read(&p2).unwrap(), challenge_payload);

        // ---- message 3: AUTH_RESPONSE ------------------------------------
        let response = Message::AuthResponse(AuthResponse {
            spake2_msg_viewer: vec![4, 5, 6],
            key_confirm_viewer: [0x33; 32],
        });
        let response_payload = response.encode_payload().unwrap();
        let n3 = vh.write(&response_payload).unwrap();
        let frame3 = frame(msg_type::AUTH_RESPONSE, 0x1234_5678, 2, &n3, 0);
        let (t3, _, p3) = split(&frame3);
        assert_eq!(t3, msg_type::AUTH_RESPONSE);
        assert_eq!(hh.read(&p3).unwrap(), response_payload);

        // ---- transcript + key confirmation (both sides, same input) ------
        let mut t_viewer = Transcript::new();
        for m in [&n1, &n2, &n3] {
            t_viewer.push(m);
        }
        let mut t_host = Transcript::new();
        for m in [&n1, &n2, &n3] {
            t_host.push(m);
        }
        assert_eq!(t_viewer.hash(), t_host.hash());
        let c_viewer = key_confirm(&SESSION_KEY, &t_viewer);
        let c_host = key_confirm(&SESSION_KEY, &t_host);
        assert!(tags_match(&c_viewer, &c_host));

        // Tampered HELLO → different transcript → confirmation fails.
        let mut n1_bad = n1.clone();
        n1_bad[5] ^= 0x01;
        let mut t_tampered = Transcript::new();
        for m in [&n1_bad, &n2, &n3] {
            t_tampered.push(m);
        }
        assert!(!tags_match(
            &c_viewer,
            &key_confirm(&SESSION_KEY, &t_tampered)
        ));

        // ---- transport mode ------------------------------------------------
        let mut vt = vh.finish().unwrap();
        let mut ht = hh.finish().unwrap();
        assert_eq!(vt.remote_static(), Some(host_id.x25519_public()));
        assert_eq!(ht.remote_static(), Some(viewer_id.x25519_public()));

        let ping = Message::Ping(Ping {
            nonce: 42,
            ts_us: 1,
        });
        let ping_payload = ping.encode_payload().unwrap();
        let ct = vt.encrypt(&ping_payload).unwrap();
        // After AUTH_OK the payload is the transport ciphertext and bit0 = 1.
        let frame4 = frame(msg_type::PING, 0x1234_5678, 3, &ct, FLAG_ENCRYPTED);
        let (t4, f4, p4) = split(&frame4);
        assert_eq!(t4, msg_type::PING);
        assert_eq!(f4, FLAG_ENCRYPTED);
        assert_eq!(ht.decrypt(&p4).unwrap(), ping_payload);

        // A plaintext PING (bit0 = 0) must be rejected by policy: §2 says every
        // payload after AUTH_OK is encrypted.
        assert!(!crate::protocol::msg::may_be_plaintext(t4));
    }

    #[test]
    fn hello_frame_payload_stays_small() {
        let viewer_id = viewer();
        let mut vh = Handshake::initiator(&viewer_id).unwrap();
        let hello = Message::Hello(Hello {
            proto_min: 1,
            proto_max: 1,
            viewer_id: *b"000000001",
            viewer_pubkey: viewer_id.public_key(),
            caps: 7,
            client_version: "0.1.3".to_owned(),
        });
        let payload = hello.encode_payload().unwrap();
        let n1 = vh.write(&payload).unwrap();
        let f = frame(msg_type::HELLO, 0, 1, &n1, 0);
        println!(
            "HELLO frame = {} bytes (payload {} + envelope 24)",
            f.len(),
            n1.len()
        );
        assert!(f.len() < 128, "HELLO frame is {} bytes", f.len());
    }

    #[test]
    fn fragmented_flag_does_not_disturb_the_cipher() {
        // bit1 (fragmented) is orthogonal to encryption; make sure the flag
        // round-trips together with bit0.
        let (mut vt, mut ht, _) = handshake_pair();
        let ct = vt.encrypt(b"chunk").unwrap();
        let f = frame(
            msg_type::VIDEO_FRAME,
            7,
            1,
            &ct,
            FLAG_ENCRYPTED | FLAG_FRAGMENTED,
        );
        let (_, flags, payload) = split(&f);
        assert!(flags & FLAG_ENCRYPTED != 0);
        assert!(flags & FLAG_FRAGMENTED != 0);
        assert_eq!(ht.decrypt(&payload).unwrap(), b"chunk");
    }

    /// A plain viewer/host transport pair for tests that do not care about the
    /// handshake messages themselves.
    fn handshake_pair() -> (Transport, Transport, u64) {
        let v = viewer();
        let h = host();
        let mut vh = Handshake::initiator(&v).unwrap();
        let mut hh = Handshake::responder(&h).unwrap();
        let n1 = vh.write(b"hello").unwrap();
        let _ = hh.read(&n1).unwrap();
        let n2 = hh.write(b"challenge").unwrap();
        let _ = vh.read(&n2).unwrap();
        let n3 = vh.write(b"response").unwrap();
        let _ = hh.read(&n3).unwrap();
        (vh.finish().unwrap(), hh.finish().unwrap(), 0)
    }
}
