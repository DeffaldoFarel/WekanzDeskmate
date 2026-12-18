//! H.264 for the video stream (ADR-0009).
//!
//! Platform-independent pieces live here and are tested everywhere:
//!
//! * [`nal_units`] — Annex-B parser (start codes → NAL units), used to tell
//!   keyframes apart and to check that every IDR carries SPS + PPS.
//! * [`bgra_to_nv12`] — the encoder's input format (BT.601, limited range).
//! * [`bitrate_for_quality`] — `VIDEO_OPTIONS.quality` → bitrate (protocol §5.4b).
//!
//! The encoder itself is Windows Media Foundation ([`H264Encoder`], Windows
//! only): a hardware MFT (NVENC/QSV/AMF) when one is available, otherwise the
//! software encoder that ships with Windows. [`H264Encoder::with_device`] +
//! [`H264Encoder::encode_texture`] take NV12 textures of a D3D11 device
//! instead (hardware MFT on that adapter only; ADR-0010).

use std::fmt;

use crate::error::ErrorCode;

#[cfg(windows)]
mod mf;
#[cfg(windows)]
pub use mf::H264Encoder;

/// `nal_unit_type` values we care about (H.264 Table 7-1).
pub mod nal_type {
    /// Coded slice of a non-IDR picture (P-frame here: no B-frames).
    pub const SLICE: u8 = 1;
    /// Coded slice of an IDR picture.
    pub const IDR: u8 = 5;
    /// Supplemental enhancement information.
    pub const SEI: u8 = 6;
    /// Sequence parameter set.
    pub const SPS: u8 = 7;
    /// Picture parameter set.
    pub const PPS: u8 = 8;
    /// Access unit delimiter.
    pub const AUD: u8 = 9;
}

/// One NAL unit of an Annex-B stream: its type and its bytes (header included,
/// start code excluded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nal<'a> {
    pub kind: u8,
    pub data: &'a [u8],
}

/// Splits an Annex-B byte stream (`00 00 01` or `00 00 00 01` start codes)
/// into NAL units. Bytes before the first start code are ignored; trailing
/// zero bytes of a unit (the leading zero of a 4-byte start code) are trimmed.
pub fn nal_units(stream: &[u8]) -> Vec<Nal<'_>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &start) in starts.iter().enumerate() {
        let mut end = match starts.get(n + 1) {
            Some(&next) => next - 3,
            None => stream.len(),
        };
        while end > start && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            let data = &stream[start..end];
            out.push(Nal {
                kind: data[0] & 0x1f,
                data,
            });
        }
    }
    out
}

/// `true` if the access unit contains an IDR slice.
pub fn is_idr(access_unit: &[u8]) -> bool {
    nal_units(access_unit)
        .iter()
        .any(|n| n.kind == nal_type::IDR)
}

/// `true` if the access unit carries both an SPS and a PPS.
pub fn has_parameter_sets(access_unit: &[u8]) -> bool {
    let nals = nal_units(access_unit);
    nals.iter().any(|n| n.kind == nal_type::SPS) && nals.iter().any(|n| n.kind == nal_type::PPS)
}

/// Converts a BGRA frame (rows `stride` bytes apart) to NV12: a full-size Y
/// plane followed by an interleaved half-size UV plane, both `width` bytes per
/// row. BT.601 limited range (Y 16..235, UV 16..240), chroma averaged over
/// each 2×2 block. `width` and `height` must be even; `dst` is resized to
/// `width * height * 3 / 2`.
pub fn bgra_to_nv12(src: &[u8], width: usize, height: usize, stride: usize, dst: &mut Vec<u8>) {
    assert!(
        width.is_multiple_of(2) && height.is_multiple_of(2),
        "NV12 needs even dimensions"
    );
    assert!(stride >= width * 4, "stride shorter than a row");
    assert!(
        height == 0 || src.len() >= stride * (height - 1) + width * 4,
        "source buffer too small"
    );
    let y_len = width * height;
    dst.resize(y_len + y_len / 2, 0);
    let (y_plane, uv_plane) = dst.split_at_mut(y_len);

    for row in (0..height).step_by(2) {
        let top = &src[row * stride..row * stride + width * 4];
        let bottom = &src[(row + 1) * stride..(row + 1) * stride + width * 4];
        let (y_top, y_rest) = y_plane[row * width..].split_at_mut(width);
        let y_bottom = &mut y_rest[..width];
        let uv = &mut uv_plane[(row / 2) * width..(row / 2) * width + width];
        for col in (0..width).step_by(2) {
            let mut r_sum = 0i32;
            let mut g_sum = 0i32;
            let mut b_sum = 0i32;
            for (line, y_out) in [(top, &mut *y_top), (bottom, &mut *y_bottom)] {
                for dx in 0..2 {
                    let p = (col + dx) * 4;
                    let (b, g, r) = (line[p] as i32, line[p + 1] as i32, line[p + 2] as i32);
                    y_out[col + dx] = luma(r, g, b);
                    r_sum += r;
                    g_sum += g;
                    b_sum += b;
                }
            }
            let (r, g, b) = ((r_sum + 2) >> 2, (g_sum + 2) >> 2, (b_sum + 2) >> 2);
            uv[col] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            uv[col + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
}

#[inline]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

/// Lowest `VIDEO_OPTIONS.quality` (protocol §5.4b).
pub const QUALITY_MIN: u8 = 25;
/// Highest `VIDEO_OPTIONS.quality`.
pub const QUALITY_MAX: u8 = 85;
/// Bitrate at [`QUALITY_MIN`].
pub const BITRATE_MIN_KBPS: u32 = 500;
/// Bitrate at [`QUALITY_MAX`].
pub const BITRATE_MAX_KBPS: u32 = 6000;
/// Starting bitrate of a new H.264 stream (ADR-0009 §1).
pub const DEFAULT_BITRATE_KBPS: u32 = 2000;
/// Keyframe interval in seconds (ADR-0009 §1); `gop_frames = fps × this`.
pub const GOP_SECONDS: u32 = 4;

/// Maps `VIDEO_OPTIONS.quality` (25..85, clamped) linearly to a bitrate:
/// `500 + (quality − 25) × 5500 / 60` kbps.
pub fn bitrate_for_quality(quality: u8) -> u32 {
    let q = quality.clamp(QUALITY_MIN, QUALITY_MAX) as u32;
    BITRATE_MIN_KBPS
        + (q - QUALITY_MIN as u32) * (BITRATE_MAX_KBPS - BITRATE_MIN_KBPS)
            / (QUALITY_MAX - QUALITY_MIN) as u32
}

/// What the encoder is asked to produce. Width and height must be even.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Keyframe interval in frames.
    pub gop_frames: u32,
    /// Try hardware encoders first. `false` = software only (tests, and a
    /// way around a misbehaving GPU driver).
    pub allow_hardware: bool,
}

impl EncoderConfig {
    /// A config with the ADR-0009 defaults for `width`×`height` at `fps`.
    pub fn new(width: u32, height: u32, fps: u32) -> EncoderConfig {
        EncoderConfig {
            width,
            height,
            fps,
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
            gop_frames: fps.max(1) * GOP_SECONDS,
            allow_hardware: true,
        }
    }

    /// Checks the geometry and rates; the message names the bad field.
    pub fn validate(&self) -> Result<(), EncodeError> {
        let bad = |m: String| Err(EncodeError::InvalidConfig(m));
        if self.width == 0 || self.height == 0 {
            return bad(format!("empty frame {}x{}", self.width, self.height));
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return bad(format!(
                "frame {}x{} is not even in both dimensions",
                self.width, self.height
            ));
        }
        if self.fps == 0 {
            return bad("fps is 0".to_owned());
        }
        if self.bitrate_kbps == 0 {
            return bad("bitrate is 0".to_owned());
        }
        if self.gop_frames == 0 {
            return bad("gop_frames is 0".to_owned());
        }
        Ok(())
    }
}

/// One encoded access unit, Annex-B.
#[derive(Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    /// Contains an IDR slice (and then always SPS + PPS too).
    pub keyframe: bool,
    /// Timestamp of the input frame it came from, microseconds.
    pub ts_us: u64,
}

impl fmt::Debug for EncodedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedFrame")
            .field("bytes", &self.data.len())
            .field("keyframe", &self.keyframe)
            .field("ts_us", &self.ts_us)
            .finish()
    }
}

/// Why the encoder could not be created or could not encode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// The config itself is wrong (odd size, zero rate).
    InvalidConfig(String),
    /// No H.264 encoder on this machine (e.g. Windows "N" without the Media
    /// Feature Pack), or none accepted the config. Fall back to MJPEG.
    Unavailable(String),
    /// The encoder failed mid-stream. Re-create it or fall back to MJPEG.
    Failed(String),
}

impl EncodeError {
    /// Reason code for the log / the wire `ERROR` message.
    pub fn code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::InvalidConfig(m) => write!(f, "invalid H.264 encoder config: {m}"),
            EncodeError::Unavailable(m) => write!(f, "no H.264 encoder available: {m}"),
            EncodeError::Failed(m) => write!(f, "H.264 encoding failed: {m}"),
        }
    }
}

impl std::error::Error for EncodeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let stream = [
            0, 0, 0, 1, 0x67, 0xaa, 0xbb, // SPS, 4-byte start code
            0, 0, 1, 0x68, 0xcc, // PPS, 3-byte start code
            0, 0, 0, 1, 0x65, 0x01, 0x02, 0x03, // IDR
        ];
        let nals = nal_units(&stream);
        let kinds: Vec<u8> = nals.iter().map(|n| n.kind).collect();
        assert_eq!(kinds, [nal_type::SPS, nal_type::PPS, nal_type::IDR]);
        assert_eq!(nals[0].data, &[0x67, 0xaa, 0xbb]);
        assert_eq!(nals[1].data, &[0x68, 0xcc]);
        assert_eq!(nals[2].data, &[0x65, 0x01, 0x02, 0x03]);
        assert!(is_idr(&stream));
        assert!(has_parameter_sets(&stream));
    }

    #[test]
    fn p_frame_is_not_a_keyframe() {
        let stream = [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x41, 0x9a, 0x00, 0x10];
        let kinds: Vec<u8> = nal_units(&stream).iter().map(|n| n.kind).collect();
        assert_eq!(kinds, [nal_type::AUD, nal_type::SLICE]);
        assert!(!is_idr(&stream));
        assert!(!has_parameter_sets(&stream));
    }

    #[test]
    fn garbage_and_empty_input_give_no_units() {
        assert!(nal_units(&[]).is_empty());
        assert!(nal_units(&[1, 2, 3, 4, 5]).is_empty());
        assert!(
            nal_units(&[0, 0, 1]).is_empty(),
            "start code without a unit"
        );
    }

    fn solid(width: usize, height: usize, bgra: [u8; 4]) -> Vec<u8> {
        bgra.repeat(width * height)
    }

    #[test]
    fn nv12_of_solid_colours_matches_bt601_limited_range() {
        // (BGRA, Y, U, V) — reference values of the integer BT.601 formula.
        let cases = [
            ([0, 0, 0, 255], 16, 128, 128),        // black
            ([255, 255, 255, 255], 235, 128, 128), // white
            ([0, 0, 255, 255], 82, 90, 240),       // red
            ([0, 255, 0, 255], 144, 54, 34),       // green
            ([255, 0, 0, 255], 41, 240, 110),      // blue
        ];
        for (bgra, y, u, v) in cases {
            let src = solid(4, 2, bgra);
            let mut dst = Vec::new();
            bgra_to_nv12(&src, 4, 2, 16, &mut dst);
            assert_eq!(dst.len(), 12);
            assert!(
                dst[..8].iter().all(|&p| p == y),
                "{bgra:?}: Y {:?}",
                &dst[..8]
            );
            assert_eq!(&dst[8..], &[u, v, u, v], "{bgra:?}: UV");
        }
    }

    #[test]
    fn nv12_respects_stride_and_averages_chroma() {
        // 2x2 frame, stride 12 (4 padding bytes per row filled with junk).
        // Left column red, right column blue: chroma is their average.
        let mut src = vec![0x5a; 24];
        src[0..4].copy_from_slice(&[0, 0, 255, 255]);
        src[4..8].copy_from_slice(&[255, 0, 0, 255]);
        src[12..16].copy_from_slice(&[0, 0, 255, 255]);
        src[16..20].copy_from_slice(&[255, 0, 0, 255]);
        let mut dst = Vec::new();
        bgra_to_nv12(&src, 2, 2, 12, &mut dst);
        assert_eq!(&dst[..4], &[82, 41, 82, 41]);
        // Average colour (128, 0, 128).
        let (r, g, b) = (128, 0, 128);
        let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
        let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        assert_eq!(&dst[4..], &[u, v]);
    }

    #[test]
    #[should_panic(expected = "even")]
    fn nv12_rejects_odd_sizes() {
        bgra_to_nv12(&[0; 12], 3, 1, 12, &mut Vec::new());
    }

    #[test]
    fn quality_maps_linearly_to_bitrate() {
        assert_eq!(bitrate_for_quality(25), 500);
        assert_eq!(bitrate_for_quality(85), 6000);
        assert_eq!(bitrate_for_quality(55), 3250);
        assert_eq!(bitrate_for_quality(0), 500, "clamped low");
        assert_eq!(bitrate_for_quality(200), 6000, "clamped high");
        let mut last = 0;
        for q in 25..=85 {
            let b = bitrate_for_quality(q);
            assert!(b >= last, "not monotonic at {q}");
            last = b;
        }
    }

    #[test]
    fn config_defaults_and_validation() {
        let c = EncoderConfig::new(1280, 720, 30);
        assert_eq!(c.bitrate_kbps, 2000);
        assert_eq!(c.gop_frames, 120);
        assert!(c.allow_hardware);
        assert!(c.validate().is_ok());
        for bad in [
            EncoderConfig::new(1279, 720, 30),
            EncoderConfig::new(1280, 721, 30),
            EncoderConfig::new(0, 720, 30),
            EncoderConfig::new(1280, 720, 0),
            EncoderConfig {
                bitrate_kbps: 0,
                ..c
            },
        ] {
            assert!(
                matches!(bad.validate(), Err(EncodeError::InvalidConfig(_))),
                "{bad:?} accepted"
            );
        }
    }
}
