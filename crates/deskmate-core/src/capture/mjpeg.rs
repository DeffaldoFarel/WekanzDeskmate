//! BGRA pack + MJPEG encode (F1-9).
//!
//! The desktop surface is `DXGI_FORMAT_B8G8R8A8_UNORM` — B, G, R, A per pixel —
//! which is exactly `jpeg_encoder::ColorType::Bgra` (alpha ignored), so no
//! colour conversion buffer is needed. The only work is packing rows: the
//! staging texture has a `RowPitch` that is usually wider than `width * 4`.

use super::{CaptureError, DEFAULT_JPEG_QUALITY};

/// Rotation of the display relative to the duplicated surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    /// No rotation.
    None,
    /// 90° clockwise.
    Rot90,
    /// 180°.
    Rot180,
    /// 270° clockwise (90° counter-clockwise).
    Rot270,
}

impl Rotation {
    /// Output dimensions for a `width × height` surface.
    pub fn apply(&self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Rotation::None | Rotation::Rot180 => (width, height),
            Rotation::Rot90 | Rotation::Rot270 => (height, width),
        }
    }
}

/// Copy `width × height` BGRA pixels from a `pitch`-strided surface into a
/// tightly packed buffer, applying `rotation`.
///
/// `out` is reused as the destination so a 1080p frame does not allocate on
/// every capture. Its length is set to the packed size.
///
/// # Panics
/// If `src` is shorter than the last row's end (`(height - 1) * pitch + width * 4`).
pub fn pack_bgra(
    src: &[u8],
    pitch: usize,
    width: u32,
    height: u32,
    rotation: Rotation,
    out: &mut Vec<u8>,
) {
    let (w, h) = (width as usize, height as usize);
    let row_bytes = w * 4;
    assert!(width > 0 && height > 0, "empty surface");
    assert!(pitch >= row_bytes, "pitch {pitch} < row bytes {row_bytes}");
    assert!(
        src.len() >= (h - 1) * pitch + row_bytes,
        "surface buffer too short: {} < {}",
        src.len(),
        (h - 1) * pitch + row_bytes
    );

    out.clear();
    out.reserve_exact(w * h * 4);

    match rotation {
        Rotation::None => {
            for y in 0..h {
                let row = &src[y * pitch..y * pitch + row_bytes];
                out.extend_from_slice(row);
            }
        }
        Rotation::Rot180 => {
            out.resize(w * h * 4, 0);
            for y in 0..h {
                let row = &src[y * pitch..y * pitch + row_bytes];
                let dst_row = h - 1 - y;
                for x in 0..w {
                    let dst = (dst_row * w + (w - 1 - x)) * 4;
                    out[dst..dst + 4].copy_from_slice(&row[x * 4..x * 4 + 4]);
                }
            }
        }
        Rotation::Rot90 => {
            // 90° clockwise: (x, y) → (h - 1 - y, x); output is h × w.
            out.resize(w * h * 4, 0);
            for y in 0..h {
                let row = &src[y * pitch..y * pitch + row_bytes];
                for x in 0..w {
                    let dst = (x * h + (h - 1 - y)) * 4;
                    out[dst..dst + 4].copy_from_slice(&row[x * 4..x * 4 + 4]);
                }
            }
        }
        Rotation::Rot270 => {
            // 270° clockwise: (x, y) → (y, w - 1 - x); output is h × w.
            out.resize(w * h * 4, 0);
            for y in 0..h {
                let row = &src[y * pitch..y * pitch + row_bytes];
                for x in 0..w {
                    let dst = ((w - 1 - x) * h + y) * 4;
                    out[dst..dst + 4].copy_from_slice(&row[x * 4..x * 4 + 4]);
                }
            }
        }
    }
}

/// Encode packed BGRA pixels as a baseline JPEG.
///
/// `data` must be `width × height × 4` bytes (see [`pack_bgra`]).
pub fn encode_bgra(
    data: &[u8],
    width: u16,
    height: u16,
    quality: u8,
) -> Result<Vec<u8>, CaptureError> {
    if width == 0 || height == 0 {
        return Err(CaptureError::Internal(format!(
            "cannot encode a {width}x{height} frame"
        )));
    }
    let needed = width as usize * height as usize * 4;
    if data.len() < needed {
        return Err(CaptureError::Internal(format!(
            "encoder needs {needed} bytes, got {}",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(needed / 8);
    let encoder = jpeg_encoder::Encoder::new(&mut out, quality);
    encoder
        .encode(data, width, height, jpeg_encoder::ColorType::Bgra)
        .map_err(|e| CaptureError::Internal(format!("jpeg encode failed: {e}")))?;
    Ok(out)
}

/// Encode packed BGRA with the default quality (70).
pub fn encode_bgra_default(data: &[u8], width: u16, height: u16) -> Result<Vec<u8>, CaptureError> {
    encode_bgra(data, width, height, DEFAULT_JPEG_QUALITY)
}

/// `true` when `data` starts with SOI and ends with EOI — a cheap JPEG sanity check.
pub fn looks_like_jpeg(data: &[u8]) -> bool {
    data.len() > 4
        && data[0] == 0xFF
        && data[1] == 0xD8
        && data[data.len() - 2] == 0xFF
        && data[data.len() - 1] == 0xD9
}

/// Dimensions from the JPEG SOF0/SOF2 segment, if parseable.
pub fn jpeg_dimensions(data: &[u8]) -> Option<(u16, u16)> {
    if !looks_like_jpeg(data) {
        return None;
    }
    let mut i = 2usize;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        // Standalone markers without a length field.
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        // SOF0 (baseline) .. SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15
        let is_sof =
            (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
        if is_sof && i + 9 <= data.len() {
            let height = u16::from_be_bytes([data[i + 5], data[i + 6]]);
            let width = u16::from_be_bytes([data[i + 7], data[i + 8]]);
            return Some((width, height));
        }
        if len < 2 {
            return None;
        }
        i += 2 + len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Solid-colour BGRA surface with a row pitch wider than the row.
    fn surface(width: u32, height: u32, pitch: usize, bgra: [u8; 4]) -> Vec<u8> {
        let mut out = vec![0xEEu8; pitch * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let at = y * pitch + x * 4;
                out[at..at + 4].copy_from_slice(&bgra);
            }
        }
        out
    }

    #[test]
    fn pack_packs_rows_tightly_and_ignores_pitch() {
        let (w, h, pitch) = (3u32, 2u32, 16usize);
        let src = surface(w, h, pitch, [10, 20, 30, 255]);
        let mut packed = Vec::new();
        pack_bgra(&src, pitch, w, h, Rotation::None, &mut packed);
        assert_eq!(packed.len(), 3 * 2 * 4);
        let (pixels, rest) = packed.as_chunks::<4>();
        assert!(rest.is_empty());
        for px in pixels {
            assert_eq!(px, &[10, 20, 30, 255]);
        }
    }

    #[test]
    fn pack_reuses_the_destination_buffer() {
        let src = surface(4, 4, 16, [1, 2, 3, 255]);
        let mut out = Vec::with_capacity(1024);
        pack_bgra(&src, 16, 4, 4, Rotation::None, &mut out);
        let ptr = out.as_ptr();
        let cap = out.capacity();
        pack_bgra(&src, 16, 4, 4, Rotation::None, &mut out);
        assert_eq!(out.as_ptr(), ptr, "buffer was reallocated");
        assert_eq!(out.capacity(), cap);
    }

    #[test]
    fn rotation_swaps_dimensions_only_for_quarter_turns() {
        assert_eq!(Rotation::None.apply(1920, 1080), (1920, 1080));
        assert_eq!(Rotation::Rot180.apply(1920, 1080), (1920, 1080));
        assert_eq!(Rotation::Rot90.apply(1920, 1080), (1080, 1920));
        assert_eq!(Rotation::Rot270.apply(1920, 1080), (1080, 1920));
    }

    /// A 2×2 image with four distinct pixels: check every rotation moves the
    /// corner pixel to the right place.
    #[test]
    fn rotations_move_pixels_the_right_way() {
        // Pixels: (0,0)=A, (1,0)=B, (0,1)=C, (1,1)=D  — value = pixel id.
        let pitch = 8usize;
        let mut src = vec![0u8; pitch * 2];
        let mut put = |x: usize, y: usize, id: u8| {
            let at = y * pitch + x * 4;
            src[at..at + 4].copy_from_slice(&[id, 0, 0, 255]);
        };
        put(0, 0, 1);
        put(1, 0, 2);
        put(0, 1, 3);
        put(1, 1, 4);

        let px = |buf: &[u8], x: usize, y: usize, w: usize| buf[(y * w + x) * 4];

        let mut out = Vec::new();
        pack_bgra(&src, pitch, 2, 2, Rotation::None, &mut out);
        assert_eq!(
            (
                px(&out, 0, 0, 2),
                px(&out, 1, 0, 2),
                px(&out, 0, 1, 2),
                px(&out, 1, 1, 2)
            ),
            (1, 2, 3, 4)
        );

        pack_bgra(&src, pitch, 2, 2, Rotation::Rot180, &mut out);
        assert_eq!(
            (
                px(&out, 0, 0, 2),
                px(&out, 1, 0, 2),
                px(&out, 0, 1, 2),
                px(&out, 1, 1, 2)
            ),
            (4, 3, 2, 1)
        );

        // 90° clockwise: top-left (A) lands at top-right; bottom-left (C) → top-left.
        pack_bgra(&src, pitch, 2, 2, Rotation::Rot90, &mut out);
        assert_eq!(
            (
                px(&out, 0, 0, 2),
                px(&out, 1, 0, 2),
                px(&out, 0, 1, 2),
                px(&out, 1, 1, 2)
            ),
            (3, 1, 4, 2)
        );

        // 270° clockwise: top-left (A) lands at bottom-left; top-right (B) → top-left.
        pack_bgra(&src, pitch, 2, 2, Rotation::Rot270, &mut out);
        assert_eq!(
            (
                px(&out, 0, 0, 2),
                px(&out, 1, 0, 2),
                px(&out, 0, 1, 2),
                px(&out, 1, 1, 2)
            ),
            (2, 4, 1, 3)
        );
    }

    #[test]
    fn encodes_a_valid_jpeg_of_the_right_size() {
        let (w, h) = (64u16, 48u16);
        let src = surface(w as u32, h as u32, w as usize * 4, [30, 60, 90, 255]);
        let mut packed = Vec::new();
        pack_bgra(
            &src,
            w as usize * 4,
            w as u32,
            h as u32,
            Rotation::None,
            &mut packed,
        );
        let jpeg = encode_bgra(&packed, w, h, DEFAULT_JPEG_QUALITY).unwrap();

        assert!(
            looks_like_jpeg(&jpeg),
            "not a JPEG: {:?}",
            &jpeg[..jpeg.len().min(8)]
        );
        assert_eq!(jpeg_dimensions(&jpeg), Some((w, h)));
    }

    #[test]
    fn quality_changes_the_size() {
        let (w, h) = (256u16, 256u16);
        // A gradient so quality actually matters.
        let mut packed = vec![0u8; w as usize * h as usize * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let at = (y * w as usize + x) * 4;
                packed[at] = (x % 256) as u8;
                packed[at + 1] = (y % 256) as u8;
                packed[at + 2] = ((x + y) % 256) as u8;
                packed[at + 3] = 255;
            }
        }
        let low = encode_bgra(&packed, w, h, 20).unwrap();
        let high = encode_bgra(&packed, w, h, 90).unwrap();
        assert!(
            high.len() > low.len(),
            "q90 {} <= q20 {}",
            high.len(),
            low.len()
        );
    }

    #[test]
    fn refuses_geometry_that_does_not_match_the_buffer() {
        let e = encode_bgra(&[0u8; 16], 8, 8, 70).unwrap_err();
        assert!(matches!(e, CaptureError::Internal(_)), "{e}");
        let e = encode_bgra(&[], 0, 10, 70).unwrap_err();
        assert!(matches!(e, CaptureError::Internal(_)), "{e}");
    }

    #[test]
    #[should_panic(expected = "pitch")]
    fn a_pitch_smaller_than_the_row_is_a_bug_not_a_frame() {
        let src = vec![0u8; 64];
        let mut out = Vec::new();
        pack_bgra(&src, 4, 4, 4, Rotation::None, &mut out);
    }
}
