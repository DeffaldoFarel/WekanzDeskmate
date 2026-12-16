//! Secure-desktop (Winlogon) capture for the lock-screen helper (F1-14b).
//!
//! This code only does something useful on the thread the helper switched
//! to `Winlogon` with `SetThreadDesktop`. There, `OpenInputDesktop` +
//! `SetThreadDesktop` put the thread on the secure desktop, and a normal
//! [`DxgiCapture`] then duplicates what is actually on screen (the lock
//! screen) instead of failing with ACCESS_LOST.
//!
//! Every `unsafe` block carries a `// SAFETY:` note (AGENTS.md rule 8). The
//! switch is per-thread and never leaks: `open` is called on the helper's
//! dedicated capture thread which lives entirely on the secure desktop.

#![cfg(windows)]

use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, HDESK, OpenInputDesktop, SetThreadDesktop,
};

use crate::capture::{CaptureError, DxgiCapture, Frame, ScreenCapture};

/// A DXGI capture bound to the calling thread's **input desktop**
/// (secure desktop while locked, default desktop otherwise).
pub struct LockCapture {
    capture: DxgiCapture,
    /// The input desktop handle we switched to; `None` until `switch` runs.
    desk: Option<HDESK>,
}

impl LockCapture {
    /// Switch this thread to the input desktop and open a duplication there.
    ///
    /// Fails with [`CaptureError::Unavailable`] when the input desktop cannot
    /// be opened (wrong session / not SYSTEM) — the caller keeps retrying on
    /// its own schedule; the helper never silently falls back to capturing
    /// the (empty) default desktop behind the lock screen.
    pub fn open() -> Result<LockCapture, CaptureError> {
        // SAFETY: OpenInputDesktop with no access mask opens the desktop the
        // user is currently working on; the returned HDESK is owned by us
        // and closed in Drop. SetThreadDesktop takes ownership of nothing.
        unsafe {
            let desk = OpenInputDesktop(Default::default(), false, Default::default())
                .map_err(|e| CaptureError::Unavailable(format!("OpenInputDesktop failed: {e}")))?;
            SetThreadDesktop(desk).map_err(|e| {
                let _ = CloseDesktop(desk);
                CaptureError::Unavailable(format!("SetThreadDesktop failed: {e}"))
            })?;
            let capture = DxgiCapture::new_default(0)?;
            Ok(LockCapture {
                capture,
                desk: Some(desk),
            })
        }
    }

    /// Next encoded frame on the secure desktop.
    pub fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        ScreenCapture::next_frame(&mut self.capture)
    }

    /// Output size in pixels (post-rotation).
    pub fn size(&self) -> (u16, u16) {
        ScreenCapture::size(&self.capture)
    }

    /// Scale frames so the longest edge is `max_edge` (0 = native size).
    pub fn set_max_edge(&mut self, max_edge: u16) {
        self.capture.set_max_edge(max_edge);
    }

    /// Change the JPEG quality for the following frames.
    pub fn set_quality(&mut self, quality: u8) {
        self.capture.set_quality(quality);
    }
}

impl Drop for LockCapture {
    fn drop(&mut self) {
        if let Some(desk) = self.desk.take() {
            // SAFETY: `desk` came from OpenInputDesktop in `open` and is
            // closed exactly once here. The thread keeps its association
            // until it exits; closing our handle does not detach it.
            let _ = unsafe { CloseDesktop(desk) };
        }
    }
}
