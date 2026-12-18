//! Screen capture → compressed frames (F1-9).
//!
//! Fase 1 ships **MJPEG** (`codec = 3`, one keyframe per frame): deterministic,
//! no FFmpeg, and the pipeline (F1-10) can be proven before hardware H.264.
//!
//! * [`mjpeg`] — platform-independent pack + encode helpers.
//! * [`windows::DxgiCapture`] — DXGI Desktop Duplication (Windows only).
//! * [`gpu::Nv12Converter`] — BGRA → NV12 with scaling on the GPU (ADR-0010).
//!
//! The capture loop's contract is a pull: [`ScreenCapture::next_frame`] returns
//! [`CaptureError::Timeout`] when the desktop did not change within the budget.
//! That is not an error — it is "nothing new", and the caller simply asks again.

pub mod mjpeg;

#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub use windows::{DxgiAll, DxgiCapture};

use std::fmt;
use std::time::{Duration, Instant};

use crate::ErrorCode;

/// Default JPEG quality for the Fase 1 MJPEG path.
pub const DEFAULT_JPEG_QUALITY: u8 = 70;

/// Target frame rate for the capture loop.
pub const TARGET_FPS: u8 = 30;

/// Longest a caller should wait for the desktop to change, at 30 fps.
pub const FRAME_WAIT_MS: u32 = 33;

/// [`Frame::codec`] of a frame that holds packed BGRA pixels (`width ×
/// height × 4` bytes, no row padding) instead of compressed data. Host-internal:
/// such a frame goes to the H.264 encoder of the session and never onto the
/// wire (ADR-0009). Outside the range of the protocol's codec values.
pub const RAW_BGRA: u8 = 0xFF;

/// One encoded frame, ready for `VIDEO_FRAME` fragmentation (F1-10).
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    /// Encoded bytes (JPEG for `codec = JPEG`).
    pub data: Vec<u8>,
    /// Pixels, post-rotation.
    pub width: u16,
    /// Pixels, post-rotation.
    pub height: u16,
    /// Microseconds since the capture started (host monotonic clock).
    pub ts_us: u64,
    /// [`crate::protocol::msg::codec`] value.
    pub codec: u8,
    /// MJPEG every frame is a keyframe.
    pub keyframe: bool,
    /// Increments per produced frame.
    pub frame_seq: u32,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("bytes", &self.data.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("ts_us", &self.ts_us)
            .field("codec", &self.codec)
            .field("keyframe", &self.keyframe)
            .field("frame_seq", &self.frame_seq)
            .finish()
    }
}

/// Why a frame could not be produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// No desktop change within the wait budget. Not fatal: ask again.
    Timeout,
    /// The desktop went away (monitor off, desktop switch, lock screen,
    /// display mode change). The capture must be re-opened.
    AccessLost(String),
    /// No usable output: no desktop session, no such output, unsupported GPU.
    Unavailable(String),
    /// Bug or unsupported state on our side (encoding failure, bad geometry).
    Internal(String),
}

impl CaptureError {
    /// Reason code for the log / the wire `ERROR` message.
    pub fn code(&self) -> ErrorCode {
        match self {
            CaptureError::Timeout => ErrorCode::Timeout,
            CaptureError::AccessLost(_)
            | CaptureError::Unavailable(_)
            | CaptureError::Internal(_) => ErrorCode::Internal,
        }
    }

    /// `true` for `Timeout`: nothing happened, try again.
    pub fn is_timeout(&self) -> bool {
        matches!(self, CaptureError::Timeout)
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Timeout => f.write_str("no desktop change within the wait budget"),
            CaptureError::AccessLost(m) => write!(f, "desktop access lost: {m}"),
            CaptureError::Unavailable(m) => write!(f, "capture unavailable: {m}"),
            CaptureError::Internal(m) => write!(f, "capture failure: {m}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// A screen capture source.
pub trait ScreenCapture {
    /// Produce the next frame, or explain why there is none right now.
    fn next_frame(&mut self) -> Result<Frame, CaptureError>;
    /// Output size in pixels (post-rotation).
    fn size(&self) -> (u16, u16);
    /// Limit the streaming resolution to a longest edge in pixels (F2-12).
    ///
    /// `0` = native. Sources that cannot scale keep the default no-op.
    fn set_max_edge(&mut self, _max_edge: u16) {}
}

/// Microseconds elapsed since `start` (saturating).
pub fn micros_since(start: Instant) -> u64 {
    start.elapsed().as_micros().min(u64::MAX as u128) as u64
}

/// Milliseconds elapsed since `start`, as an `f64` (for fps reporting).
pub fn secs_since(start: Instant) -> f64 {
    start.elapsed().as_secs_f64().max(f64::MIN_POSITIVE)
}

/// A short sleep helper so a pull loop does not spin at 100 % CPU when the
/// desktop is idle: waits the remainder of a 30 fps slot.
pub fn pace_frame(start: Instant, slot: Duration) {
    if let Some(rest) = slot.checked_sub(start.elapsed()) {
        std::thread::sleep(rest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_debug_does_not_dump_the_bytes() {
        let frame = Frame {
            data: vec![0xff; 4096],
            width: 1920,
            height: 1080,
            ts_us: 42,
            codec: crate::protocol::msg::codec::JPEG,
            keyframe: true,
            frame_seq: 7,
        };
        let text = format!("{frame:?}");
        assert!(text.contains("bytes: 4096"), "{text}");
        assert!(!text.contains("255, 255, 255"), "debug dumped pixel bytes");
    }

    #[test]
    fn timeout_is_not_fatal_and_has_its_own_code() {
        let e = CaptureError::Timeout;
        assert!(e.is_timeout());
        assert_eq!(e.code(), ErrorCode::Timeout);
        assert!(!CaptureError::AccessLost("x".into()).is_timeout());
        assert_eq!(
            CaptureError::AccessLost("x".into()).code(),
            ErrorCode::Internal
        );
        assert_eq!(
            CaptureError::Unavailable("x".into()).code(),
            ErrorCode::Internal
        );
    }

    #[test]
    fn micros_since_grows() {
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        let a = micros_since(start);
        std::thread::sleep(Duration::from_millis(5));
        let b = micros_since(start);
        assert!(a >= 4_000, "{a}");
        assert!(b > a, "{b} <= {a}");
    }
}
