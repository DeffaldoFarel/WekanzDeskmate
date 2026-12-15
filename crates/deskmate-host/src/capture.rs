//! Capture sources for the host (F1-12a).
//!
//! On Windows the real source wraps [`deskmate_core::capture::DxgiCapture`]
//! (F1-9). On other targets there is no source — the host engine itself is
//! platform independent, only this file is `#[cfg(windows)]`.

#[cfg(windows)]
pub use windows_source::DxgiSource;

#[cfg(not(windows))]
pub use stub::DxgiSource;

/// A source that always fails with the same message: what the capture factory
/// hands a session when the real source could not be opened.
pub struct FailedSource {
    /// Why it failed.
    pub error: String,
}

impl crate::session::FrameSource for FailedSource {
    fn next_frame(
        &mut self,
    ) -> Result<deskmate_core::capture::Frame, deskmate_core::capture::CaptureError> {
        Err(deskmate_core::capture::CaptureError::Unavailable(
            self.error.clone(),
        ))
    }

    fn size(&self) -> (u16, u16) {
        (0, 0)
    }
}

#[cfg(windows)]
mod windows_source {
    use deskmate_core::capture::{CaptureError, DxgiCapture, Frame, ScreenCapture};

    use crate::session::FrameSource;

    /// DXGI Desktop Duplication behind the [`FrameSource`] trait.
    pub struct DxgiSource {
        capture: DxgiCapture,
    }

    impl DxgiSource {
        /// Open the primary display.
        pub fn open() -> Result<DxgiSource, CaptureError> {
            Ok(DxgiSource {
                capture: DxgiCapture::new_default(0)?,
            })
        }
    }

    impl FrameSource for DxgiSource {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            ScreenCapture::next_frame(&mut self.capture)
        }

        fn size(&self) -> (u16, u16) {
            ScreenCapture::size(&self.capture)
        }

        fn set_quality(&mut self, quality: u8) {
            self.capture.set_quality(quality);
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use deskmate_core::capture::{CaptureError, Frame};

    use crate::session::FrameSource;

    /// Stand-in on non-Windows targets: there is no DXGI to duplicate.
    pub struct DxgiSource;

    impl DxgiSource {
        /// Always fails off Windows.
        pub fn open() -> Result<DxgiSource, CaptureError> {
            Err(CaptureError::Unavailable(
                "DXGI capture is Windows-only".to_owned(),
            ))
        }
    }

    impl FrameSource for DxgiSource {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            Err(CaptureError::Unavailable(
                "DXGI capture is Windows-only".to_owned(),
            ))
        }

        fn size(&self) -> (u16, u16) {
            (0, 0)
        }
    }
}
