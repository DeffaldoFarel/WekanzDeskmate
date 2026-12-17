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

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW,
    WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, HDESK, OpenInputDesktop,
    SetThreadDesktop, UOI_NAME,
};

use crate::capture::{CaptureError, DxgiCapture, Frame, ScreenCapture};

/// Is the desktop that receives input the normal one ("Default")?
///
/// While the PC is locked (or UAC is up) the input desktop is Winlogon's secure
/// desktop. A process that is not SYSTEM cannot open it, so `OpenInputDesktop`
/// failing means "secure desktop"; opening it and reading its name settles the
/// rest. Unlike "did a capture produce a frame", this cannot be fooled by a
/// duplication of the stale normal desktop behind the lock screen.
pub fn input_desktop_is_default() -> bool {
    // SAFETY: OpenInputDesktop returns a desktop handle we own and close
    // exactly once below; the name buffer is a live local whose byte length is
    // passed alongside it.
    unsafe {
        let Ok(desk) = OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS) else {
            return false;
        };
        let mut name = [0u16; 64];
        let mut needed = 0u32;
        let read = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            std::mem::size_of_val(&name) as u32,
            Some(&mut needed),
        );
        let _ = CloseDesktop(desk);
        if read.is_err() {
            return false;
        }
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Default")
    }
}

/// Is the interactive session locked right now (Win+L)?
///
/// Unlike [`input_desktop_is_default`], this is already true on the lock
/// screen (LockApp), which still runs on the normal desktop; the secure
/// desktop only takes over at the password screen. The lock screen lives on
/// the primary display, so the host has to know from the start (ADR-0007 §5).
pub fn session_is_locked() -> bool {
    let mut buffer = windows::core::PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: WTSQuerySessionInformationW allocates `buffer` and writes its
    // size in `bytes`; both out-pointers are live locals, and a null server
    // handle means the local machine. The buffer is freed exactly once below.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    if ok.is_err() || buffer.is_null() {
        return false;
    }
    // SAFETY: `buffer` points to a WTSINFOEXW of `bytes` bytes, only read
    // while still allocated; level 1 is the only layout Windows documents for
    // WTSSessionInfoEx.
    let locked = unsafe {
        if (bytes as usize) >= std::mem::size_of::<WTSINFOEXW>() {
            let info = &*(buffer.0 as *const WTSINFOEXW);
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32
        } else {
            false
        }
    };
    // SAFETY: the pointer came from WTSQuerySessionInformationW and was not
    // freed anywhere else.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    locked
}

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

#[cfg(test)]
mod tests {
    use super::*;

    /// On an unlocked interactive session the WTS lock flag reads false and
    /// the secure-desktop probe agrees (they only disagree on the lock screen,
    /// where the secure desktop has not taken over yet).
    #[test]
    fn an_unlocked_session_reports_not_locked() {
        if !input_desktop_is_default() {
            eprintln!("skipping (no unlocked interactive desktop)");
            return;
        }
        assert!(!session_is_locked(), "an unlocked session is not locked");
    }
}
