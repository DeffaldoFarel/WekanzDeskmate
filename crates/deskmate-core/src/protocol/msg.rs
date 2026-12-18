//! Message bodies for protocol v1 (`docs/protocol.md` §3–§5, §9).
//!
//! 31 messages in five ranges:
//!
//! | range    | group                               |
//! |----------|-------------------------------------|
//! | `0x01xx` | handshake & auth                    |
//! | `0x02xx` | video                               |
//! | `0x03xx` | input                               |
//! | `0x04xx` | session (ping/pong/bye)             |
//! | `0x05xx` | server (rendezvous & relay)         |
//!
//! Field order below is wire order (`postcard` is positional). Never reorder
//! existing fields: append only, together with a protocol version bump.

use serde::{Deserialize, Serialize};

use super::CodecError;
use super::envelope::ENVELOPE_LEN;

/// `msg_type` values, straight from `docs/protocol.md` §3. Numbers are never
/// reused, even after a message is retired.
pub mod msg_type {
    // 0x01xx handshake & auth
    /// viewer → host: protocol range, identity, capabilities.
    pub const HELLO: u16 = 0x0101;
    /// host → viewer: SPAKE2 host message, auth mode, session id.
    pub const AUTH_CHALLENGE: u16 = 0x0102;
    /// viewer → host: SPAKE2 viewer message + key confirmation.
    pub const AUTH_RESPONSE: u16 = 0x0103;
    /// host → viewer: session opened.
    pub const AUTH_OK: u16 = 0x0104;
    pub const AUTH_FAILED: u16 = 0x0105;
    pub const CONSENT_REQUEST: u16 = 0x0106;
    pub const CONSENT_RESPONSE: u16 = 0x0107;
    pub const ERROR: u16 = 0x0108;

    // 0x02xx video
    pub const VIDEO_CONFIG: u16 = 0x0201;
    pub const VIDEO_FRAME: u16 = 0x0202;
    pub const VIDEO_FEEDBACK: u16 = 0x0203;
    pub const KEYFRAME_REQUEST: u16 = 0x0204;
    /// viewer → host: resolution / quality request (F2-12).
    pub const VIDEO_OPTIONS: u16 = 0x0205;
    /// host → viewer: the host's displays (ADR-0007; needs `caps::DISPLAYS`).
    pub const DISPLAY_LIST: u16 = 0x0206;
    /// viewer → host: stream this display.
    pub const DISPLAY_SELECT: u16 = 0x0207;

    // 0x03xx input
    pub const INPUT_MOUSE: u16 = 0x0301;
    pub const INPUT_KEY: u16 = 0x0302;
    pub const INPUT_TEXT: u16 = 0x0303;

    // 0x04xx session
    pub const PING: u16 = 0x0401;
    pub const PONG: u16 = 0x0402;
    pub const BYE: u16 = 0x0403;
    /// viewer → host: host must ignore input while enabled (V-11).
    pub const VIEW_ONLY: u16 = 0x0404;

    // 0x05xx server
    pub const REGISTER: u16 = 0x0501;
    pub const REGISTER_OK: u16 = 0x0502;
    pub const LOOKUP: u16 = 0x0503;
    pub const LOOKUP_OK: u16 = 0x0504;
    pub const PEER_ADDR: u16 = 0x0505;
    pub const RELAY_ALLOC: u16 = 0x0506;
    pub const RELAY_OK: u16 = 0x0507;
    pub const PEER_OFFLINE: u16 = 0x0508;
    /// server → host (F1-7): a viewer is waiting, attach to this relay session.
    pub const RELAY_ATTACH: u16 = 0x0509;
}

/// The full v1 `msg_type` table: `(number, name)`. The test below locks this
/// against `docs/protocol.md` §3 — adding a message means touching both.
pub const ALL_MSG_TYPES: [(u16, &str); 31] = [
    (msg_type::HELLO, "HELLO"),
    (msg_type::AUTH_CHALLENGE, "AUTH_CHALLENGE"),
    (msg_type::AUTH_RESPONSE, "AUTH_RESPONSE"),
    (msg_type::AUTH_OK, "AUTH_OK"),
    (msg_type::AUTH_FAILED, "AUTH_FAILED"),
    (msg_type::CONSENT_REQUEST, "CONSENT_REQUEST"),
    (msg_type::CONSENT_RESPONSE, "CONSENT_RESPONSE"),
    (msg_type::ERROR, "ERROR"),
    (msg_type::VIDEO_CONFIG, "VIDEO_CONFIG"),
    (msg_type::VIDEO_FRAME, "VIDEO_FRAME"),
    (msg_type::VIDEO_FEEDBACK, "VIDEO_FEEDBACK"),
    (msg_type::KEYFRAME_REQUEST, "KEYFRAME_REQUEST"),
    (msg_type::VIDEO_OPTIONS, "VIDEO_OPTIONS"),
    (msg_type::DISPLAY_LIST, "DISPLAY_LIST"),
    (msg_type::DISPLAY_SELECT, "DISPLAY_SELECT"),
    (msg_type::INPUT_MOUSE, "INPUT_MOUSE"),
    (msg_type::INPUT_KEY, "INPUT_KEY"),
    (msg_type::INPUT_TEXT, "INPUT_TEXT"),
    (msg_type::PING, "PING"),
    (msg_type::PONG, "PONG"),
    (msg_type::BYE, "BYE"),
    (msg_type::VIEW_ONLY, "VIEW_ONLY"),
    (msg_type::REGISTER, "REGISTER"),
    (msg_type::REGISTER_OK, "REGISTER_OK"),
    (msg_type::LOOKUP, "LOOKUP"),
    (msg_type::LOOKUP_OK, "LOOKUP_OK"),
    (msg_type::PEER_ADDR, "PEER_ADDR"),
    (msg_type::RELAY_ALLOC, "RELAY_ALLOC"),
    (msg_type::RELAY_OK, "RELAY_OK"),
    (msg_type::RELAY_ATTACH, "RELAY_ATTACH"),
    (msg_type::PEER_OFFLINE, "PEER_OFFLINE"),
];

/// `auth_mode` values in `AUTH_CHALLENGE` (§4).
pub mod auth_mode {
    /// Password only — unattended, no dialog on the host.
    pub const PASSWORD_ONLY: u8 = 0;
    /// Password + human consent dialog on the host.
    pub const PASSWORD_CONSENT: u8 = 1;
    /// No password set: consent dialog only.
    pub const CONSENT_ONLY: u8 = 2;
}

/// `CONSENT_RESPONSE.decision` values.
pub mod decision {
    pub const DENIED: u8 = 0;
    pub const ACCEPTED: u8 = 1;
}

/// `codec` values in `VIDEO_CONFIG` / `VIDEO_FRAME`.
pub mod codec {
    pub const H264: u8 = 0;
    pub const HEVC: u8 = 1;
    pub const AV1: u8 = 2;
    /// MJPEG — the Fase 1 codec, one keyframe per frame.
    pub const JPEG: u8 = 3;
}

/// `nat_type` values in `LOOKUP_OK`.
pub mod nat_type {
    pub const UNKNOWN: u8 = 0;
    pub const OPEN: u8 = 1;
    pub const CONE: u8 = 2;
    pub const SYMMETRIC: u8 = 3;
}

/// `HELLO.caps` bitmask.
pub mod caps {
    pub const INPUT_MOUSE: u32 = 1 << 0;
    pub const INPUT_KEY: u32 = 1 << 1;
    pub const INPUT_TEXT: u32 = 1 << 2;
    /// Reserved for Fase 4 clipboard sync.
    pub const CLIPBOARD: u32 = 1 << 3;
    /// The viewer understands `DISPLAY_LIST`. Older viewers end the session on
    /// a message type they do not know, so the host must check this first.
    pub const DISPLAYS: u32 = 1 << 4;
    /// The viewer can decode H.264 (ADR-0009). Without it the host sends MJPEG
    /// only; with it the host may send `codec::H264` and switch codecs per frame.
    pub const H264: u32 = 1 << 5;
}

/// `INPUT_MOUSE.kind` values.
pub mod mouse_kind {
    pub const MOVE_ABS: u8 = 0;
    pub const MOVE_REL: u8 = 1;
    pub const BUTTON: u8 = 2;
    pub const SCROLL: u8 = 3;
}

/// Largest UDP datagram we ever emit (§5.2), envelope included.
pub const MAX_DATAGRAM: usize = 1200;
/// Noise transport tag size (AEAD overhead).
pub const NOISE_TAG_LEN: usize = 16;
/// Fixed `VIDEO_FRAME` header: frame_seq..frag_count, big-endian.
pub const VIDEO_FRAME_HEADER_LEN: usize = 22;
/// Biggest `chunk` that still fits a datagram:
/// `24 (envelope) + 22 (header) + 16 (tag) + 1138 = 1200`.
pub const MAX_VIDEO_CHUNK: usize =
    MAX_DATAGRAM - ENVELOPE_LEN - VIDEO_FRAME_HEADER_LEN - NOISE_TAG_LEN;

// ---------------------------------------------------------------------------
// Handshake & auth (0x01xx)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Lowest protocol version the viewer speaks.
    pub proto_min: u16,
    /// Highest protocol version the viewer speaks.
    pub proto_max: u16,
    /// Viewer device ID: 9 ASCII digits.
    pub viewer_id: [u8; 9],
    /// Viewer Ed25519 public key.
    pub viewer_pubkey: [u8; 32],
    /// Bitmask of [`caps`].
    pub caps: u32,
    /// e.g. `"0.1.0"` — for logs only, never for logic.
    pub client_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthChallenge {
    /// Non-zero session id used by every later message.
    pub session_id: u64,
    /// [`auth_mode`] value.
    pub auth_mode: u8,
    /// SPAKE2 message from the host.
    pub spake2_msg_host: Vec<u8>,
    /// Password attempts left before lockout.
    pub attempts_left: u8,
    /// Seconds until a lockout expires; `0` = not locked out.
    pub lockout_s: u16,
    /// `SHA-256(host pubkey)[0..16]`.
    pub host_fingerprint: [u8; 16],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponse {
    /// SPAKE2 message from the viewer.
    pub spake2_msg_viewer: Vec<u8>,
    /// Keyed-BLAKE2s over the transcript (§4.1).
    pub key_confirm_viewer: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthOk {
    /// Keyed-BLAKE2s over the transcript, host side (§4.1).
    pub key_confirm_host: [u8; 32],
    /// Host device ID: 9 ASCII digits.
    pub host_id: [u8; 9],
    /// Host Ed25519 public key.
    pub host_pubkey: [u8; 32],
    /// Primary display width in pixels.
    pub display_w: u16,
    /// Primary display height in pixels.
    pub display_h: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthFailed {
    /// [`crate::ErrorCode::as_u8`] value.
    pub code: u8,
    /// Password attempts left.
    pub attempts_left: u8,
    /// Seconds of lockout remaining; `0` if none.
    pub lockout_s: u16,
}

/// Host → viewer: a consent dialog is on screen, wait for the human.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentRequest {
    /// Seconds the dialog stays up (§4: 30).
    pub timeout_s: u16,
}

/// Host → viewer: the human decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentResponse {
    /// [`decision`] value.
    pub decision: u8,
}

/// `ERROR` frame (also the body of a `FLAG_HAS_ERROR` payload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMsg {
    /// [`crate::ErrorCode::as_u8`] value.
    pub code: u8,
    /// Short explanation for logs (max 200 bytes on the wire).
    pub detail: String,
}

// ---------------------------------------------------------------------------
// Video (0x02xx)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoConfig {
    /// [`codec`] value.
    pub codec: u8,
    /// Pixels.
    pub width: u16,
    /// Pixels.
    pub height: u16,
    /// Frames per second.
    pub fps_target: u8,
    /// Kilobits per second.
    pub bitrate_kbps: u32,
    /// Keyframe interval, frames.
    pub gop_frames: u16,
}

/// `VIDEO_FRAME` body: 22-byte big-endian header followed by `chunk`.
///
/// The header is laid out byte-for-byte on purpose (`docs/protocol.md` §5.2)
/// so the fragment size is deterministic; the fields are **not** postcard
/// varints here. `encode_payload`/`decode_payload` handle this variant
/// specially.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// Increments per frame.
    pub frame_seq: u32,
    /// Microseconds, host monotonic clock.
    pub ts_us: u64,
    /// [`codec`] value.
    pub codec: u8,
    /// bit0 = keyframe.
    pub flags: u8,
    /// Pixels.
    pub width: u16,
    /// Pixels.
    pub height: u16,
    /// 0-based fragment index.
    pub frag_index: u16,
    /// Total fragments in this frame (>= 1).
    pub frag_count: u16,
    /// Compressed bytes of this fragment.
    pub chunk: Vec<u8>,
}

impl VideoFrame {
    /// `true` when bit0 of `flags` is set.
    pub fn is_keyframe(&self) -> bool {
        self.flags & 1 != 0
    }

    /// Encode as §5.2: fixed 22-byte header + raw chunk.
    pub fn encode_body(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VIDEO_FRAME_HEADER_LEN + self.chunk.len());
        out.extend_from_slice(&self.frame_seq.to_be_bytes());
        out.extend_from_slice(&self.ts_us.to_be_bytes());
        out.push(self.codec);
        out.push(self.flags);
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.frag_index.to_be_bytes());
        out.extend_from_slice(&self.frag_count.to_be_bytes());
        out.extend_from_slice(&self.chunk);
        debug_assert_eq!(VIDEO_FRAME_HEADER_LEN, 22);
        out
    }

    /// Decode from §5.2 layout. Rejects impossible fragment metadata.
    pub fn decode_body(body: &[u8]) -> Result<VideoFrame, CodecError> {
        if body.len() < VIDEO_FRAME_HEADER_LEN {
            return Err(CodecError::Truncated {
                need: VIDEO_FRAME_HEADER_LEN,
                got: body.len(),
            });
        }
        let u16_at = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
        let frame = VideoFrame {
            frame_seq: u32::from_be_bytes([body[0], body[1], body[2], body[3]]),
            ts_us: u64::from_be_bytes([
                body[4], body[5], body[6], body[7], body[8], body[9], body[10], body[11],
            ]),
            codec: body[12],
            flags: body[13],
            width: u16_at(14),
            height: u16_at(16),
            frag_index: u16_at(18),
            frag_count: u16_at(20),
            chunk: body[VIDEO_FRAME_HEADER_LEN..].to_vec(),
        };
        if frame.frag_count == 0 {
            return Err(CodecError::Malformed("frag_count is 0".to_owned()));
        }
        if frame.frag_index >= frame.frag_count {
            return Err(CodecError::Malformed(format!(
                "frag_index {} >= frag_count {}",
                frame.frag_index, frame.frag_count
            )));
        }
        Ok(frame)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFeedback {
    /// Percent of packets lost (0–100) in the last second.
    pub loss_pct: u8,
    /// Round-trip time, milliseconds.
    pub rtt_ms: u16,
    /// Frames per second successfully assembled.
    pub fps_recv: u8,
    /// Last assembled frame sequence, for gap detection.
    pub last_frame_seq: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyframeRequest {
    /// 0 = connect, 1 = loss, 2 = manual.
    pub reason: u8,
}

/// `VIDEO_OPTIONS` (0x0205): the viewer asks the host to stream at a smaller
/// resolution (longest edge `max_edge`; 0 = native) and/or a different JPEG
/// quality (0 = keep the host's current one). The host answers with a fresh
/// `VIDEO_CONFIG` when the output size changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoOptions {
    /// Longest edge of the streamed frame in pixels; 0 = native resolution.
    pub max_edge: u16,
    /// JPEG quality 25..=85; 0 = keep the host's current setting.
    pub quality: u8,
}

/// One host display in [`DisplayList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayEntry {
    /// Pixels, after rotation.
    pub width: u16,
    pub height: u16,
    /// Position on the virtual desktop; the primary display sits at (0, 0).
    pub x: i32,
    pub y: i32,
    /// bit0 = primary display; bit1 = the synthetic "all displays" entry.
    pub flags: u8,
}

impl DisplayEntry {
    /// `flags` bit of the primary display.
    pub const PRIMARY: u8 = 1;
    /// `flags` bit of the synthetic "all displays" entry (ADR-0008): one
    /// picture around every monitor; `width`/`height`/`x`/`y` are its union.
    pub const ALL: u8 = 2;
}

/// `DISPLAY_LIST` (0x0206): every display of the host, primary first, and the
/// one the viewer gets to see. Sent again whenever either changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayList {
    pub displays: Vec<DisplayEntry>,
    /// Index into `displays`.
    pub current: u8,
}

/// `DISPLAY_SELECT` (0x0207): stream display `index` of the last list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySelect {
    pub index: u8,
}

// ---------------------------------------------------------------------------
// Input (0x03xx)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputMouse {
    /// [`mouse_kind`] value.
    pub kind: u8,
    /// bit0 left, bit1 right, bit2 middle, bit3 x1, bit4 x2.
    pub buttons: u8,
    /// `kind=0`: 0..65535 normalised width; `kind=1`: pixel delta;
    /// `kind=3`: wheel delta (multiples of 120).
    pub x: i32,
    /// `kind=0`: 0..65535 normalised height; `kind=1`: pixel delta;
    /// `kind=3`: horizontal wheel delta.
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputKey {
    /// HID Keyboard/Keypad page `0x07` usage id.
    pub hid_usage: u16,
    /// bit0 Ctrl, bit1 Alt, bit2 Shift, bit3 Gui; bit4..7 right-side variants.
    pub modifiers: u8,
    /// 0 = release, 1 = press.
    pub state: u8,
    /// bit0 = snapshot modifiers (do not change host modifier state).
    pub flags: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputText {
    /// UTF-8, at most 4096 bytes per message.
    pub text: String,
    /// bit0 = type it (not paste), bit1 = press Enter at the end.
    pub flags: u8,
}

// ---------------------------------------------------------------------------
// Session (0x04xx)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    /// Random per PING; PONG echoes it.
    pub nonce: u64,
    /// Microseconds on the sender's clock.
    pub ts_us: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    /// Echo of the PING nonce.
    pub nonce: u64,
    /// Echo of the PING `ts_us`.
    pub ts_us: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bye {
    /// [`crate::ErrorCode::as_u8`] value.
    pub code: u8,
    /// For logs/UI; must not contain secrets.
    pub reason_text: String,
}

/// `VIEW_ONLY` (0x0404): while `enabled != 0` the host ignores every input
/// message from this viewer — the desktop is visible but nothing is injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewOnly {
    /// 0 = input allowed again, 1 = ignore input.
    pub enabled: u8,
}

// ---------------------------------------------------------------------------
// Server (0x05xx)
// ---------------------------------------------------------------------------

/// Serde helper for the 64-byte Ed25519 signature.
///
/// `serde` implements `Serialize`/`Deserialize` for arrays only up to 32 bytes,
/// so the signature travels as a length-prefixed byte string (postcard encodes
/// it as varint length + 64 raw bytes).
mod sig64 {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 64], D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        if bytes.len() != 64 {
            return Err(D::Error::custom(format!(
                "signature must be 64 bytes, got {}",
                bytes.len()
            )));
        }
        let mut out = [0u8; 64];
        out.copy_from_slice(&bytes);
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Register {
    /// Host device ID, 9 ASCII digits.
    pub id: [u8; 9],
    /// Host Ed25519 public key.
    pub pubkey: [u8; 32],
    /// Local port the host listens on (TCP control + UDP video).
    pub local_port: u16,
    /// Requested lifetime, seconds.
    pub ttl_s: u16,
    /// Ed25519 signature over [`register_signing_bytes`]; lets the server prove
    /// the registrant holds the private key for `pubkey` (F1-6).
    #[serde(with = "sig64")]
    pub signature: [u8; 64],
}

/// Domain prefix for the `REGISTER` signature (anti cross-protocol reuse).
pub const REGISTER_SIGNING_DOMAIN: &[u8] = b"deskmate-register-v1";

/// The exact bytes a `REGISTER.signature` must cover:
/// `domain ‖ id ‖ pubkey ‖ local_port(BE) ‖ ttl_s(BE)`.
///
/// Fixed layout on purpose (not postcard) so the field can never be ambiguous.
pub fn register_signing_bytes(
    id: &[u8; 9],
    pubkey: &[u8; 32],
    local_port: u16,
    ttl_s: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(REGISTER_SIGNING_DOMAIN.len() + 9 + 32 + 2 + 2);
    out.extend_from_slice(REGISTER_SIGNING_DOMAIN);
    out.extend_from_slice(id);
    out.extend_from_slice(pubkey);
    out.extend_from_slice(&local_port.to_be_bytes());
    out.extend_from_slice(&ttl_s.to_be_bytes());
    out
}

impl Register {
    /// Sign this registration with `identity` (host side).
    pub fn signed(
        identity: &crate::identity::DeviceIdentity,
        id: [u8; 9],
        local_port: u16,
        ttl_s: u16,
    ) -> Register {
        let pubkey = identity.public_key();
        let signing_bytes = register_signing_bytes(&id, &pubkey, local_port, ttl_s);
        Register {
            id,
            pubkey,
            local_port,
            ttl_s,
            signature: identity.sign(&signing_bytes),
        }
    }

    /// `true` when `signature` is valid for the fields (server side).
    pub fn verify(&self) -> bool {
        let signing_bytes =
            register_signing_bytes(&self.id, &self.pubkey, self.local_port, self.ttl_s);
        crate::identity::verify_signature(&self.pubkey, &signing_bytes, &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterOk {
    pub id: [u8; 9],
    /// Heartbeat interval the host must honour, seconds.
    pub heartbeat_s: u16,
    /// Server signature over register_ok_signing_bytes (X-7).
    #[serde(with = "sig64")]
    pub signature: [u8; 64],
}

/// Domain prefix for the server REGISTER_OK signature (X-7).
pub const REGISTER_OK_SIGNING_DOMAIN: &[u8] = b"deskmate-server-register-ok-v1";

/// Bytes a REGISTER_OK signature covers: domain | id(9) | heartbeat_s(BE).
pub fn register_ok_signing_bytes(id: &[u8; 9], heartbeat_s: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(REGISTER_OK_SIGNING_DOMAIN.len() + 9 + 2);
    out.extend_from_slice(REGISTER_OK_SIGNING_DOMAIN);
    out.extend_from_slice(id);
    out.extend_from_slice(&heartbeat_s.to_be_bytes());
    out
}

impl RegisterOk {
    /// Sign with the server identity (server side).
    pub fn signed(
        identity: &crate::identity::DeviceIdentity,
        id: [u8; 9],
        heartbeat_s: u16,
    ) -> RegisterOk {
        let signing_bytes = register_ok_signing_bytes(&id, heartbeat_s);
        RegisterOk {
            id,
            heartbeat_s,
            signature: identity.sign(&signing_bytes),
        }
    }

    /// True when signature verifies under the pinned server key (client, X-7).
    pub fn verify(&self, server_pubkey: &[u8; 32]) -> bool {
        let signing_bytes = register_ok_signing_bytes(&self.id, self.heartbeat_s);
        crate::identity::verify_signature(server_pubkey, &signing_bytes, &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lookup {
    /// ID being looked up.
    pub id: [u8; 9],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupOk {
    pub id: [u8; 9],
    /// IPv4 address octets.
    pub addr: [u8; 4],
    /// UDP port.
    pub port: u16,
    /// Host public key.
    pub pubkey: [u8; 32],
    /// [`nat_type`] value.
    pub nat_type: u8,
    /// Server signature over lookup_ok_signing_bytes (X-7).
    #[serde(with = "sig64")]
    pub signature: [u8; 64],
}

/// Domain prefix for the server LOOKUP_OK signature (X-7).
pub const LOOKUP_OK_SIGNING_DOMAIN: &[u8] = b"deskmate-server-lookup-ok-v1";

/// Bytes a LOOKUP_OK signature covers: domain | id(9) | addr(4) | port(BE) | pubkey(32) | nat_type.
pub fn lookup_ok_signing_bytes(
    id: &[u8; 9],
    addr: &[u8; 4],
    port: u16,
    pubkey: &[u8; 32],
    nat_type: u8,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(LOOKUP_OK_SIGNING_DOMAIN.len() + 9 + 4 + 2 + 32 + 1);
    out.extend_from_slice(LOOKUP_OK_SIGNING_DOMAIN);
    out.extend_from_slice(id);
    out.extend_from_slice(addr);
    out.extend_from_slice(&port.to_be_bytes());
    out.extend_from_slice(pubkey);
    out.push(nat_type);
    out
}

impl LookupOk {
    /// Sign with the server identity (server side).
    pub fn signed(
        identity: &crate::identity::DeviceIdentity,
        id: [u8; 9],
        addr: [u8; 4],
        port: u16,
        pubkey: [u8; 32],
        nat_type: u8,
    ) -> LookupOk {
        let signing_bytes = lookup_ok_signing_bytes(&id, &addr, port, &pubkey, nat_type);
        LookupOk {
            id,
            addr,
            port,
            pubkey,
            nat_type,
            signature: identity.sign(&signing_bytes),
        }
    }

    /// True when signature verifies under the pinned server key (client, X-7).
    pub fn verify(&self, server_pubkey: &[u8; 32]) -> bool {
        let signing_bytes =
            lookup_ok_signing_bytes(&self.id, &self.addr, self.port, &self.pubkey, self.nat_type);
        crate::identity::verify_signature(server_pubkey, &signing_bytes, &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddr {
    /// IPv4 address octets of the peer to punch toward.
    pub peer_addr: [u8; 4],
    /// UDP port of that peer.
    pub peer_port: u16,
    /// Peer public key.
    pub peer_pubkey: [u8; 32],
    /// 0 = responder, 1 = initiator.
    pub role: u8,
    /// Server signature over peer_addr_signing_bytes (X-7).
    #[serde(with = "sig64")]
    pub signature: [u8; 64],
}

/// Domain prefix for the server PEER_ADDR signature (X-7).
pub const PEER_ADDR_SIGNING_DOMAIN: &[u8] = b"deskmate-server-peer-addr-v1";

/// Bytes a PEER_ADDR signature covers: domain | peer_addr(4) | peer_port(BE) | peer_pubkey(32) | role.
pub fn peer_addr_signing_bytes(
    peer_addr: &[u8; 4],
    peer_port: u16,
    peer_pubkey: &[u8; 32],
    role: u8,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(PEER_ADDR_SIGNING_DOMAIN.len() + 4 + 2 + 32 + 1);
    out.extend_from_slice(PEER_ADDR_SIGNING_DOMAIN);
    out.extend_from_slice(peer_addr);
    out.extend_from_slice(&peer_port.to_be_bytes());
    out.extend_from_slice(peer_pubkey);
    out.push(role);
    out
}

impl PeerAddr {
    /// Sign with the server identity (server side).
    pub fn signed(
        identity: &crate::identity::DeviceIdentity,
        peer_addr: [u8; 4],
        peer_port: u16,
        peer_pubkey: [u8; 32],
        role: u8,
    ) -> PeerAddr {
        let signing_bytes = peer_addr_signing_bytes(&peer_addr, peer_port, &peer_pubkey, role);
        PeerAddr {
            peer_addr,
            peer_port,
            peer_pubkey,
            role,
            signature: identity.sign(&signing_bytes),
        }
    }

    /// True when signature verifies under the pinned server key (client, X-7).
    pub fn verify(&self, server_pubkey: &[u8; 32]) -> bool {
        let signing_bytes = peer_addr_signing_bytes(
            &self.peer_addr,
            self.peer_port,
            &self.peer_pubkey,
            self.role,
        );
        crate::identity::verify_signature(server_pubkey, &signing_bytes, &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayAlloc {
    pub session_id: u64,
    pub host_id: [u8; 9],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayOk {
    /// IPv4 address octets of the relay.
    pub relay_addr: [u8; 4],
    /// TCP port of the relay.
    pub relay_port: u16,
    /// Single-use 16-byte token, TTL 60 s.
    pub relay_token: [u8; 16],
    /// Server signature over relay_ok_signing_bytes (X-7).
    #[serde(with = "sig64")]
    pub signature: [u8; 64],
}

/// Domain prefix for the server RELAY_OK signature (X-7).
pub const RELAY_OK_SIGNING_DOMAIN: &[u8] = b"deskmate-server-relay-ok-v1";

/// Bytes a RELAY_OK signature covers: domain | relay_addr(4) | relay_port(BE) | relay_token(16).
pub fn relay_ok_signing_bytes(
    relay_addr: &[u8; 4],
    relay_port: u16,
    relay_token: &[u8; 16],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(RELAY_OK_SIGNING_DOMAIN.len() + 4 + 2 + 16);
    out.extend_from_slice(RELAY_OK_SIGNING_DOMAIN);
    out.extend_from_slice(relay_addr);
    out.extend_from_slice(&relay_port.to_be_bytes());
    out.extend_from_slice(relay_token);
    out
}

impl RelayOk {
    /// Sign with the server identity (server side).
    pub fn signed(
        identity: &crate::identity::DeviceIdentity,
        relay_addr: [u8; 4],
        relay_port: u16,
        relay_token: [u8; 16],
    ) -> RelayOk {
        let signing_bytes = relay_ok_signing_bytes(&relay_addr, relay_port, &relay_token);
        RelayOk {
            relay_addr,
            relay_port,
            relay_token,
            signature: identity.sign(&signing_bytes),
        }
    }

    /// True when signature verifies under the pinned server key (client, X-7).
    pub fn verify(&self, server_pubkey: &[u8; 32]) -> bool {
        let signing_bytes =
            relay_ok_signing_bytes(&self.relay_addr, self.relay_port, &self.relay_token);
        crate::identity::verify_signature(server_pubkey, &signing_bytes, &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayAttach {
    /// Session the viewer is waiting on (echoed from `RELAY_ALLOC`).
    pub session_id: u64,
    /// The same single-use token the viewer received in `RELAY_OK`.
    pub token: [u8; 16],
    /// Server signature over relay_attach_signing_bytes (X-7).
    #[serde(with = "sig64")]
    pub signature: [u8; 64],
}

/// Domain prefix for the server RELAY_ATTACH signature (X-7).
pub const RELAY_ATTACH_SIGNING_DOMAIN: &[u8] = b"deskmate-server-relay-attach-v1";

/// Bytes a RELAY_ATTACH signature covers: domain | session_id(BE u64) | token(16).
pub fn relay_attach_signing_bytes(session_id: u64, token: &[u8; 16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(RELAY_ATTACH_SIGNING_DOMAIN.len() + 8 + 16);
    out.extend_from_slice(RELAY_ATTACH_SIGNING_DOMAIN);
    out.extend_from_slice(&session_id.to_be_bytes());
    out.extend_from_slice(token);
    out
}

impl RelayAttach {
    /// Sign with the server identity (server side).
    pub fn signed(
        identity: &crate::identity::DeviceIdentity,
        session_id: u64,
        token: [u8; 16],
    ) -> RelayAttach {
        let signing_bytes = relay_attach_signing_bytes(session_id, &token);
        RelayAttach {
            session_id,
            token,
            signature: identity.sign(&signing_bytes),
        }
    }

    /// True when signature verifies under the pinned server key (client, X-7).
    pub fn verify(&self, server_pubkey: &[u8; 32]) -> bool {
        let signing_bytes = relay_attach_signing_bytes(self.session_id, &self.token);
        crate::identity::verify_signature(server_pubkey, &signing_bytes, &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerOffline {
    /// The ID nobody is answering for.
    pub id: [u8; 9],
}

// ---------------------------------------------------------------------------
// Message enum
// ---------------------------------------------------------------------------

/// Every protocol v1 message, tagged by its `msg_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello(Hello),
    AuthChallenge(AuthChallenge),
    AuthResponse(AuthResponse),
    AuthOk(AuthOk),
    AuthFailed(AuthFailed),
    ConsentRequest(ConsentRequest),
    ConsentResponse(ConsentResponse),
    Error(ErrorMsg),
    VideoConfig(VideoConfig),
    VideoFrame(VideoFrame),
    VideoFeedback(VideoFeedback),
    KeyframeRequest(KeyframeRequest),
    VideoOptions(VideoOptions),
    DisplayList(DisplayList),
    DisplaySelect(DisplaySelect),
    InputMouse(InputMouse),
    InputKey(InputKey),
    InputText(InputText),
    Ping(Ping),
    Pong(Pong),
    Bye(Bye),
    ViewOnly(ViewOnly),
    Register(Register),
    RegisterOk(RegisterOk),
    Lookup(Lookup),
    LookupOk(LookupOk),
    PeerAddr(PeerAddr),
    RelayAlloc(RelayAlloc),
    RelayOk(RelayOk),
    RelayAttach(RelayAttach),
    PeerOffline(PeerOffline),
}

/// `true` when this message is allowed to travel **unencrypted**.
///
/// Per §2 only the three handshake messages (`HELLO`, `AUTH_CHALLENGE`,
/// `AUTH_RESPONSE`) and the `0x05xx` server messages may carry `flags.bit0 = 0`.
/// Everything else must be encrypted after `AUTH_OK`.
pub fn may_be_plaintext(msg_type: u16) -> bool {
    matches!(
        msg_type,
        msg_type::HELLO | msg_type::AUTH_CHALLENGE | msg_type::AUTH_RESPONSE
    ) || (0x0500..=0x05ff).contains(&msg_type)
}

fn encode_body<T: Serialize>(value: &T) -> Result<Vec<u8>, CodecError> {
    postcard::to_stdvec(value).map_err(|e| CodecError::Malformed(e.to_string()))
}

fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, CodecError> {
    let (value, rest) =
        postcard::take_from_bytes::<T>(body).map_err(|e| CodecError::Malformed(e.to_string()))?;
    // §8: a v1 peer rejects surplus bytes instead of guessing what they mean.
    if !rest.is_empty() {
        return Err(CodecError::Malformed(format!(
            "{} trailing bytes after payload",
            rest.len()
        )));
    }
    Ok(value)
}

// `DeserializeOwned` lives in serde's prelude for owned types.
use serde::de::DeserializeOwned;

impl Message {
    /// Wire `msg_type` for this message.
    pub fn msg_type(&self) -> u16 {
        match self {
            Message::Hello(_) => msg_type::HELLO,
            Message::AuthChallenge(_) => msg_type::AUTH_CHALLENGE,
            Message::AuthResponse(_) => msg_type::AUTH_RESPONSE,
            Message::AuthOk(_) => msg_type::AUTH_OK,
            Message::AuthFailed(_) => msg_type::AUTH_FAILED,
            Message::ConsentRequest(_) => msg_type::CONSENT_REQUEST,
            Message::ConsentResponse(_) => msg_type::CONSENT_RESPONSE,
            Message::Error(_) => msg_type::ERROR,
            Message::VideoConfig(_) => msg_type::VIDEO_CONFIG,
            Message::VideoFrame(_) => msg_type::VIDEO_FRAME,
            Message::VideoFeedback(_) => msg_type::VIDEO_FEEDBACK,
            Message::KeyframeRequest(_) => msg_type::KEYFRAME_REQUEST,
            Message::VideoOptions(_) => msg_type::VIDEO_OPTIONS,
            Message::DisplayList(_) => msg_type::DISPLAY_LIST,
            Message::DisplaySelect(_) => msg_type::DISPLAY_SELECT,
            Message::InputMouse(_) => msg_type::INPUT_MOUSE,
            Message::InputKey(_) => msg_type::INPUT_KEY,
            Message::InputText(_) => msg_type::INPUT_TEXT,
            Message::Ping(_) => msg_type::PING,
            Message::Pong(_) => msg_type::PONG,
            Message::Bye(_) => msg_type::BYE,
            Message::ViewOnly(_) => msg_type::VIEW_ONLY,
            Message::Register(_) => msg_type::REGISTER,
            Message::RegisterOk(_) => msg_type::REGISTER_OK,
            Message::Lookup(_) => msg_type::LOOKUP,
            Message::LookupOk(_) => msg_type::LOOKUP_OK,
            Message::PeerAddr(_) => msg_type::PEER_ADDR,
            Message::RelayAlloc(_) => msg_type::RELAY_ALLOC,
            Message::RelayOk(_) => msg_type::RELAY_OK,
            Message::RelayAttach(_) => msg_type::RELAY_ATTACH,
            Message::PeerOffline(_) => msg_type::PEER_OFFLINE,
        }
    }

    /// Encode the payload body (without the envelope).
    pub fn encode_payload(&self) -> Result<Vec<u8>, CodecError> {
        match self {
            Message::Hello(m) => encode_body(m),
            Message::AuthChallenge(m) => encode_body(m),
            Message::AuthResponse(m) => encode_body(m),
            Message::AuthOk(m) => encode_body(m),
            Message::AuthFailed(m) => encode_body(m),
            Message::ConsentRequest(m) => encode_body(m),
            Message::ConsentResponse(m) => encode_body(m),
            Message::Error(m) => encode_body(m),
            Message::VideoConfig(m) => encode_body(m),
            Message::VideoFrame(m) => Ok(m.encode_body()),
            Message::VideoFeedback(m) => encode_body(m),
            Message::KeyframeRequest(m) => encode_body(m),
            Message::VideoOptions(m) => encode_body(m),
            Message::DisplayList(m) => encode_body(m),
            Message::DisplaySelect(m) => encode_body(m),
            Message::InputMouse(m) => encode_body(m),
            Message::InputKey(m) => encode_body(m),
            Message::InputText(m) => encode_body(m),
            Message::Ping(m) => encode_body(m),
            Message::Pong(m) => encode_body(m),
            Message::Bye(m) => encode_body(m),
            Message::ViewOnly(m) => encode_body(m),
            Message::Register(m) => encode_body(m),
            Message::RegisterOk(m) => encode_body(m),
            Message::Lookup(m) => encode_body(m),
            Message::LookupOk(m) => encode_body(m),
            Message::PeerAddr(m) => encode_body(m),
            Message::RelayAlloc(m) => encode_body(m),
            Message::RelayOk(m) => encode_body(m),
            Message::RelayAttach(m) => encode_body(m),
            Message::PeerOffline(m) => encode_body(m),
        }
    }

    /// Decode a payload body given its `msg_type`.
    pub fn decode_payload(msg_type: u16, payload: &[u8]) -> Result<Message, CodecError> {
        let message = match msg_type {
            msg_type::HELLO => Message::Hello(decode_body(payload)?),
            msg_type::AUTH_CHALLENGE => Message::AuthChallenge(decode_body(payload)?),
            msg_type::AUTH_RESPONSE => Message::AuthResponse(decode_body(payload)?),
            msg_type::AUTH_OK => Message::AuthOk(decode_body(payload)?),
            msg_type::AUTH_FAILED => Message::AuthFailed(decode_body(payload)?),
            msg_type::CONSENT_REQUEST => Message::ConsentRequest(decode_body(payload)?),
            msg_type::CONSENT_RESPONSE => Message::ConsentResponse(decode_body(payload)?),
            msg_type::ERROR => Message::Error(decode_body(payload)?),
            msg_type::VIDEO_CONFIG => Message::VideoConfig(decode_body(payload)?),
            msg_type::VIDEO_FRAME => Message::VideoFrame(VideoFrame::decode_body(payload)?),
            msg_type::VIDEO_FEEDBACK => Message::VideoFeedback(decode_body(payload)?),
            msg_type::KEYFRAME_REQUEST => Message::KeyframeRequest(decode_body(payload)?),
            msg_type::VIDEO_OPTIONS => Message::VideoOptions(decode_body(payload)?),
            msg_type::DISPLAY_LIST => Message::DisplayList(decode_body(payload)?),
            msg_type::DISPLAY_SELECT => Message::DisplaySelect(decode_body(payload)?),
            msg_type::INPUT_MOUSE => Message::InputMouse(decode_body(payload)?),
            msg_type::INPUT_KEY => Message::InputKey(decode_body(payload)?),
            msg_type::INPUT_TEXT => Message::InputText(decode_body(payload)?),
            msg_type::PING => Message::Ping(decode_body(payload)?),
            msg_type::PONG => Message::Pong(decode_body(payload)?),
            msg_type::BYE => Message::Bye(decode_body(payload)?),
            msg_type::VIEW_ONLY => Message::ViewOnly(decode_body(payload)?),
            msg_type::REGISTER => Message::Register(decode_body(payload)?),
            msg_type::REGISTER_OK => Message::RegisterOk(decode_body(payload)?),
            msg_type::LOOKUP => Message::Lookup(decode_body(payload)?),
            msg_type::LOOKUP_OK => Message::LookupOk(decode_body(payload)?),
            msg_type::PEER_ADDR => Message::PeerAddr(decode_body(payload)?),
            msg_type::RELAY_ALLOC => Message::RelayAlloc(decode_body(payload)?),
            msg_type::RELAY_OK => Message::RelayOk(decode_body(payload)?),
            msg_type::RELAY_ATTACH => Message::RelayAttach(decode_body(payload)?),
            msg_type::PEER_OFFLINE => Message::PeerOffline(decode_body(payload)?),
            other => return Err(CodecError::UnknownMessage(other)),
        };
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_messages() -> Vec<Message> {
        vec![
            Message::Hello(Hello {
                proto_min: 1,
                proto_max: 1,
                viewer_id: *b"012345678",
                viewer_pubkey: [0x21; 32],
                caps: caps::INPUT_MOUSE | caps::INPUT_KEY | caps::INPUT_TEXT,
                client_version: "0.1.0".to_owned(),
            }),
            Message::AuthChallenge(AuthChallenge {
                session_id: 0xdead_beef,
                auth_mode: auth_mode::PASSWORD_ONLY,
                spake2_msg_host: vec![1, 2, 3, 4],
                attempts_left: 5,
                lockout_s: 0,
                host_fingerprint: [0x42; 16],
            }),
            Message::AuthResponse(AuthResponse {
                spake2_msg_viewer: vec![9, 8, 7],
                key_confirm_viewer: [0x11; 32],
            }),
            Message::AuthOk(AuthOk {
                key_confirm_host: [0x22; 32],
                host_id: *b"987654321",
                host_pubkey: [0x33; 32],
                display_w: 1920,
                display_h: 1080,
            }),
            Message::AuthFailed(AuthFailed {
                code: crate::ErrorCode::AuthFailed.as_u8(),
                attempts_left: 4,
                lockout_s: 0,
            }),
            Message::ConsentRequest(ConsentRequest { timeout_s: 30 }),
            Message::ConsentResponse(ConsentResponse {
                decision: decision::ACCEPTED,
            }),
            Message::Error(ErrorMsg {
                code: crate::ErrorCode::ProtocolError.as_u8(),
                detail: "malformed".to_owned(),
            }),
            Message::VideoConfig(VideoConfig {
                codec: codec::JPEG,
                width: 1920,
                height: 1080,
                fps_target: 30,
                bitrate_kbps: 2500,
                gop_frames: 1,
            }),
            Message::VideoFrame(VideoFrame {
                frame_seq: 1234,
                ts_us: 987_654_321,
                codec: codec::JPEG,
                flags: 1,
                width: 1920,
                height: 1080,
                frag_index: 2,
                frag_count: 5,
                chunk: vec![0xab; 100],
            }),
            Message::VideoFeedback(VideoFeedback {
                loss_pct: 3,
                rtt_ms: 42,
                fps_recv: 29,
                last_frame_seq: 1230,
            }),
            Message::KeyframeRequest(KeyframeRequest { reason: 1 }),
            Message::InputMouse(InputMouse {
                kind: mouse_kind::MOVE_ABS,
                buttons: 0,
                x: 65535,
                y: 32768,
            }),
            Message::InputKey(InputKey {
                hid_usage: 0x04,
                modifiers: 0x01,
                state: 1,
                flags: 0,
            }),
            Message::InputText(InputText {
                text: "Hello, Deskmate!".to_owned(),
                flags: 0b01,
            }),
            Message::Ping(Ping {
                nonce: 0x0102_0304_0506_0708,
                ts_us: 1_700_000_000_000_000,
            }),
            Message::Pong(Pong {
                nonce: 0x0102_0304_0506_0708,
                ts_us: 1_700_000_000_000_000,
            }),
            Message::Bye(Bye {
                code: crate::ErrorCode::Rejected.as_u8(),
                reason_text: "host stopped the session".to_owned(),
            }),
            Message::ViewOnly(ViewOnly { enabled: 1 }),
            Message::VideoOptions(VideoOptions {
                max_edge: 1280,
                quality: 60,
            }),
            Message::DisplayList(DisplayList {
                displays: vec![
                    DisplayEntry {
                        width: 2560,
                        height: 1440,
                        x: 0,
                        y: 0,
                        flags: DisplayEntry::PRIMARY,
                    },
                    DisplayEntry {
                        width: 1440,
                        height: 2560,
                        x: -1440,
                        y: -325,
                        flags: 0,
                    },
                ],
                current: 1,
            }),
            Message::DisplaySelect(DisplaySelect { index: 1 }),
            Message::Register(Register {
                id: *b"111222333",
                pubkey: [0x55; 32],
                local_port: 21116,
                ttl_s: 90,
                signature: [0x44; 64],
            }),
            Message::RegisterOk(RegisterOk {
                id: *b"111222333",
                heartbeat_s: 30,
                signature: [0x44; 64],
            }),
            Message::Lookup(Lookup { id: *b"111222333" }),
            Message::LookupOk(LookupOk {
                id: *b"111222333",
                addr: [203, 0, 113, 5],
                port: 40000,
                pubkey: [0x55; 32],
                nat_type: nat_type::CONE,
                signature: [0x44; 64],
            }),
            Message::PeerAddr(PeerAddr {
                peer_addr: [10, 0, 0, 7],
                peer_port: 40001,
                peer_pubkey: [0x66; 32],
                role: 1,
                signature: [0x44; 64],
            }),
            Message::RelayAlloc(RelayAlloc {
                session_id: 7,
                host_id: *b"111222333",
            }),
            Message::RelayOk(RelayOk {
                relay_addr: [43, 129, 52, 52],
                relay_port: 21117,
                relay_token: [0x77; 16],
                signature: [0x44; 64],
            }),
            Message::RelayAttach(RelayAttach {
                session_id: 7,
                token: [0x77; 16],
                signature: [0x44; 64],
            }),
            Message::PeerOffline(PeerOffline { id: *b"111222333" }),
        ]
    }

    #[test]
    fn table_has_31_unique_types() {
        assert_eq!(ALL_MSG_TYPES.len(), 31);
        let mut numbers: Vec<u16> = ALL_MSG_TYPES.iter().map(|(n, _)| *n).collect();
        numbers.sort_unstable();
        let before = numbers.len();
        numbers.dedup();
        assert_eq!(numbers.len(), before, "duplicate msg_type numbers");

        let mut names: Vec<&str> = ALL_MSG_TYPES.iter().map(|(_, n)| *n).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "duplicate msg_type names");
    }

    #[test]
    fn samples_cover_the_whole_table() {
        let samples = sample_messages();
        assert_eq!(samples.len(), 31);
        let mut from_samples: Vec<u16> = samples.iter().map(Message::msg_type).collect();
        from_samples.sort_unstable();
        let mut from_table: Vec<u16> = ALL_MSG_TYPES.iter().map(|(n, _)| *n).collect();
        from_table.sort_unstable();
        assert_eq!(from_samples, from_table);
    }

    #[test]
    fn caps_bits_are_distinct_and_h264_is_bit5() {
        let bits = [
            caps::INPUT_MOUSE,
            caps::INPUT_KEY,
            caps::INPUT_TEXT,
            caps::CLIPBOARD,
            caps::DISPLAYS,
            caps::H264,
        ];
        for (i, a) in bits.iter().enumerate() {
            assert_eq!(a.count_ones(), 1, "caps entry {i} is not a single bit");
            for b in &bits[i + 1..] {
                assert_eq!(a & b, 0, "caps bits overlap: {a:#x} & {b:#x}");
            }
        }
        assert_eq!(caps::H264, 1 << 5);
    }

    #[test]
    fn hello_with_h264_caps_round_trips() {
        let hello = Message::Hello(Hello {
            proto_min: 1,
            proto_max: 1,
            viewer_id: *b"012345678",
            viewer_pubkey: [0x21; 32],
            caps: caps::INPUT_MOUSE | caps::DISPLAYS | caps::H264,
            client_version: "1.0.0".to_owned(),
        });
        let payload = hello.encode_payload().unwrap();
        match Message::decode_payload(msg_type::HELLO, &payload).unwrap() {
            Message::Hello(h) => {
                assert_ne!(h.caps & caps::H264, 0, "bit5 lost on the wire");
                assert_ne!(h.caps & caps::DISPLAYS, 0, "bit4 lost on the wire");
            }
            other => panic!("expected HELLO, got {other:?}"),
        }
    }

    #[test]
    fn every_message_round_trips() {
        for message in sample_messages() {
            let payload = message.encode_payload().unwrap();
            let decoded = Message::decode_payload(message.msg_type(), &payload).unwrap();
            assert_eq!(
                decoded,
                message,
                "round trip failed for {:?}",
                message.msg_type()
            );
        }
    }

    #[test]
    fn input_mouse_payload_is_at_most_16_bytes() {
        let msg = Message::InputMouse(InputMouse {
            kind: mouse_kind::MOVE_ABS,
            buttons: 0b0001_1111,
            x: 65535,
            y: -32768,
        });
        let payload = msg.encode_payload().unwrap();
        assert!(
            payload.len() <= 16,
            "INPUT_MOUSE payload is {} bytes",
            payload.len()
        );
    }

    #[test]
    fn video_frame_header_is_22_bytes() {
        let frame = VideoFrame {
            frame_seq: u32::MAX,
            ts_us: u64::MAX,
            codec: codec::JPEG,
            flags: 1,
            width: 3840,
            height: 2160,
            frag_index: 0,
            frag_count: 1,
            chunk: vec![0u8; 500],
        };
        let body = frame.encode_body();
        assert_eq!(body.len(), VIDEO_FRAME_HEADER_LEN + 500);
        assert_eq!(&body[0..4], &[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&body[4..12], &[0xff; 8]);
        assert_eq!(body[12], codec::JPEG);
        assert_eq!(&body[14..16], &[0x0f, 0x00]); // 3840 big-endian
        assert_eq!(&body[16..18], &[0x08, 0x70]); // 2160 big-endian
        assert_eq!(VideoFrame::decode_body(&body).unwrap(), frame);
    }

    #[test]
    fn max_video_chunk_fits_in_one_datagram() {
        assert_eq!(MAX_VIDEO_CHUNK, 1138);
        let total = ENVELOPE_LEN + VIDEO_FRAME_HEADER_LEN + NOISE_TAG_LEN + MAX_VIDEO_CHUNK;
        assert_eq!(total, MAX_DATAGRAM);
        assert_eq!(MAX_DATAGRAM, 1200);
    }

    #[test]
    fn video_frame_rejects_bad_fragment_metadata() {
        let base = VideoFrame {
            frame_seq: 1,
            ts_us: 1,
            codec: codec::JPEG,
            flags: 1,
            width: 1920,
            height: 1080,
            frag_index: 0,
            frag_count: 3,
            chunk: vec![1, 2, 3],
        };
        let mut zero_count = base.encode_body();
        zero_count[20..22].copy_from_slice(&0u16.to_be_bytes());
        assert!(matches!(
            VideoFrame::decode_body(&zero_count),
            Err(CodecError::Malformed(_))
        ));

        let mut past_end = base.encode_body();
        past_end[18..20].copy_from_slice(&3u16.to_be_bytes());
        assert!(matches!(
            VideoFrame::decode_body(&past_end),
            Err(CodecError::Malformed(_))
        ));

        assert!(matches!(
            VideoFrame::decode_body(&[0u8; VIDEO_FRAME_HEADER_LEN - 1]),
            Err(CodecError::Truncated { .. })
        ));
    }

    #[test]
    fn unknown_msg_type_is_rejected() {
        assert_eq!(
            Message::decode_payload(0x0999, &[]),
            Err(CodecError::UnknownMessage(0x0999))
        );
    }

    #[test]
    fn trailing_bytes_in_a_payload_are_rejected() {
        let msg = Message::Ping(Ping { nonce: 1, ts_us: 2 });
        let mut payload = msg.encode_payload().unwrap();
        payload.push(0x00);
        assert!(matches!(
            Message::decode_payload(msg_type::PING, &payload),
            Err(CodecError::Malformed(_))
        ));
    }

    #[test]
    fn truncated_payload_is_rejected() {
        let msg = Message::Lookup(Lookup { id: *b"123456789" });
        let payload = msg.encode_payload().unwrap();
        assert!(matches!(
            Message::decode_payload(msg_type::LOOKUP, &payload[..3]),
            Err(CodecError::Malformed(_))
        ));
    }

    #[test]
    fn plaintext_is_only_for_handshake_and_server_messages() {
        for t in [
            msg_type::HELLO,
            msg_type::AUTH_CHALLENGE,
            msg_type::AUTH_RESPONSE,
            msg_type::REGISTER,
            msg_type::RELAY_OK,
        ] {
            assert!(may_be_plaintext(t), "0x{t:04x} should allow plaintext");
        }
        for t in [
            msg_type::AUTH_OK,
            msg_type::VIDEO_FRAME,
            msg_type::INPUT_MOUSE,
            msg_type::PING,
            msg_type::BYE,
        ] {
            assert!(!may_be_plaintext(t), "0x{t:04x} must be encrypted");
        }
    }

    #[test]
    fn payload_size_report() {
        // Printed with `--nocapture`; asserts the documented ceilings so a
        // future field addition that blows the budget fails loudly.
        let report: Vec<(&str, usize)> = [
            (
                "HELLO",
                Message::Hello(Hello {
                    proto_min: 1,
                    proto_max: 1,
                    viewer_id: *b"012345678",
                    viewer_pubkey: [0x21; 32],
                    caps: 7,
                    client_version: "0.1.0".to_owned(),
                }),
            ),
            (
                "INPUT_MOUSE",
                Message::InputMouse(InputMouse {
                    kind: mouse_kind::MOVE_ABS,
                    buttons: 0,
                    x: 65535,
                    y: 65535,
                }),
            ),
            (
                "INPUT_KEY",
                Message::InputKey(InputKey {
                    hid_usage: 0x04,
                    modifiers: 0x01,
                    state: 1,
                    flags: 0,
                }),
            ),
            (
                "PING",
                Message::Ping(Ping {
                    nonce: u64::MAX,
                    ts_us: i64::MAX,
                }),
            ),
            (
                "VIDEO_CONFIG",
                Message::VideoConfig(VideoConfig {
                    codec: codec::JPEG,
                    width: 1920,
                    height: 1080,
                    fps_target: 30,
                    bitrate_kbps: 2500,
                    gop_frames: 1,
                }),
            ),
        ]
        .into_iter()
        .map(|(name, message)| (name, message.encode_payload().unwrap().len()))
        .collect();

        for (name, len) in &report {
            eprintln!("{name:14} payload = {len} bytes");
        }
        eprintln!("VIDEO_FRAME    header  = {VIDEO_FRAME_HEADER_LEN} bytes (+ chunk)");
        eprintln!("MAX_VIDEO_CHUNK          = {MAX_VIDEO_CHUNK} bytes");

        let get = |name: &str| report.iter().find(|(n, _)| *n == name).unwrap().1;
        assert!(get("HELLO") < 64, "HELLO grew to {}", get("HELLO"));
        assert!(get("INPUT_MOUSE") <= 16);
        assert!(get("INPUT_KEY") <= 16);
        assert!(get("PING") <= 24);
        assert!(get("VIDEO_CONFIG") <= 32);
    }

    #[test]
    fn hello_is_compact() {
        let hello = sample_messages().remove(0);
        let payload = hello.encode_payload().unwrap();
        // 2+2+9+32+4+len("0.1.0")+varint prefix ≈ 54 bytes
        assert!(
            payload.len() < 64,
            "HELLO payload is {} bytes",
            payload.len()
        );
    }
}
