//! Capture sources for the host (F1-12a).
//!
//! On Windows the real source wraps [`deskmate_core::capture::DxgiCapture`]
//! (F1-9). On other targets there is no source — the host engine itself is
//! platform independent, only this file is `#[cfg(windows)]`.

#[cfg(windows)]
pub use windows_source::DxgiSource;

#[cfg(not(windows))]
pub use stub::DxgiSource;

#[cfg(windows)]
pub use windows_hybrid::{HelperBridge, HybridCapture, HybridInput};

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

        fn set_max_edge(&mut self, max_edge: u16) {
            self.capture.set_max_edge(max_edge);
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

/// Lock-screen helper bridge (Windows only, F1-14b).
///
/// Wraps the SYSTEM helper process (see deskmate_core::helper_link):
/// one loopback TCP connection, token-authenticated, shared by the
/// capture and input wrappers of a session. Spawning is lazy (first
/// AccessLost / first input failure) and failures cool down for a few
/// seconds so a host running unelevated is never spammed with retries;
/// unlocked sessions use the local DXGI/SendInput path untouched.
#[cfg(windows)]
mod windows_hybrid {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use deskmate_core::capture::{CaptureError, Frame};
    use deskmate_core::helper_link::{HelperClient, HelperHandle, HelperReply, spawn_helper};
    use deskmate_core::input::{InjectedEvent, InputError, InputSink};
    use deskmate_core::protocol::msg::codec;

    use crate::session::FrameSource;

    /// Pixel size parsed from a JPEG SOF segment (helper frames carry no
    /// explicit dimensions on the wire).
    fn jpeg_size(jpeg: &[u8]) -> Option<(u16, u16)> {
        if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
            return None;
        }
        let mut i = 2usize;
        while i + 1 < jpeg.len() {
            if jpeg[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = jpeg[i + 1];
            if marker == 0xDA || marker == 0xD9 {
                break;
            }
            if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                i += 2;
                continue;
            }
            if i + 3 >= jpeg.len() {
                break;
            }
            let seg_len = ((jpeg[i + 2] as usize) << 8) | jpeg[i + 3] as usize;
            if seg_len < 2 {
                break;
            }
            let is_sof = matches!(
                marker,
                0xC0 | 0xC1
                    | 0xC2
                    | 0xC3
                    | 0xC5
                    | 0xC6
                    | 0xC7
                    | 0xC9
                    | 0xCA
                    | 0xCB
                    | 0xCD
                    | 0xCE
                    | 0xCF
            );
            if is_sof && i + 9 <= jpeg.len() {
                let height = ((jpeg[i + 5] as usize) << 8) | jpeg[i + 6] as usize;
                let width = ((jpeg[i + 7] as usize) << 8) | jpeg[i + 8] as usize;
                if width > 0 && height > 0 {
                    return Some((
                        width.min(u16::MAX as usize) as u16,
                        height.min(u16::MAX as usize) as u16,
                    ));
                }
            }
            i += 2 + seg_len;
        }
        None
    }

    struct BridgeInner {
        exe: PathBuf,
        token: [u8; 16],
        addr: Option<String>,
        handle: Option<HelperHandle>,
        client: Option<HelperClient>,
        active: bool,
        failed_until: Option<Instant>,
        last_error: String,
        cached_size: (u16, u16),
    }

    impl Drop for BridgeInner {
        fn drop(&mut self) {
            if let Some(mut client) = self.client.take() {
                client.quit();
            }
            if let Some(handle) = self.handle.take() {
                handle.stop();
            }
        }
    }

    /// Shared handle to the SYSTEM helper. Clone it into the capture and
    /// input factories; dropping the last clone stops the helper.
    #[derive(Clone)]
    pub struct HelperBridge {
        inner: Arc<Mutex<BridgeInner>>,
    }

    impl HelperBridge {
        /// A bridge that spawns this same host binary as the helper.
        pub fn new(cached_size: (u16, u16)) -> HelperBridge {
            let mut token = [0u8; 16];
            if getrandom::fill(&mut token).is_err() {
                return Self::disabled(cached_size, "system RNG unavailable for helper token");
            }
            match std::env::current_exe() {
                Ok(exe) => HelperBridge {
                    inner: Arc::new(Mutex::new(BridgeInner {
                        exe,
                        token,
                        addr: None,
                        handle: None,
                        client: None,
                        active: false,
                        failed_until: None,
                        last_error: String::new(),
                        cached_size,
                    })),
                },
                Err(e) => Self::disabled(cached_size, &format!("current_exe: {e}")),
            }
        }

        fn disabled(cached_size: (u16, u16), reason: &str) -> HelperBridge {
            HelperBridge {
                inner: Arc::new(Mutex::new(BridgeInner {
                    exe: PathBuf::new(),
                    token: [0u8; 16],
                    addr: None,
                    handle: None,
                    client: None,
                    active: false,
                    failed_until: Some(Instant::now() + Duration::from_secs(86_400)),
                    last_error: reason.to_owned(),
                    cached_size,
                })),
            }
        }

        fn lock(&self) -> MutexGuard<'_, BridgeInner> {
            self.inner.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn ensure_helper(&self) -> Result<(), String> {
            let mut inner = self.lock();
            if inner.client.is_some() {
                return Ok(());
            }
            if let Some(until) = inner.failed_until
                && Instant::now() < until
            {
                return Err(inner.last_error.clone());
            }
            let exe = inner.exe.clone();
            let token = inner.token;
            let handle = match spawn_helper(&exe, &token) {
                Ok(handle) => handle,
                Err(e) => {
                    let message = e.to_string();
                    log::warn!("lock-screen helper spawn failed: {message}");
                    inner.failed_until = Some(Instant::now() + Duration::from_secs(5));
                    inner.last_error = message;
                    return Err(inner.last_error.clone());
                }
            };
            let addr = handle.addr().to_owned();
            inner.addr = Some(addr.clone());
            inner.handle = Some(handle);
            match HelperClient::connect(&addr, &token) {
                Ok(client) => {
                    inner.client = Some(client);
                    inner.failed_until = None;
                    inner.last_error.clear();
                    Ok(())
                }
                Err(e) => {
                    if let Some(handle) = inner.handle.take() {
                        handle.stop();
                    }
                    inner.addr = None;
                    let message = e.to_string();
                    inner.failed_until = Some(Instant::now() + Duration::from_secs(5));
                    inner.last_error = message;
                    Err(inner.last_error.clone())
                }
            }
        }

        /// Next secure-desktop frame; Timeout is a normal outcome.
        pub fn frame(&self) -> Result<HelperReply, String> {
            self.ensure_helper()?;
            let mut inner = self.lock();
            let result = match inner.client.as_mut() {
                Some(client) => client.frame(),
                None => return Err("lock helper is not connected".to_owned()),
            };
            match result {
                Ok(HelperReply::Frame { seq, jpeg }) => {
                    if let Some(size) = jpeg_size(&jpeg) {
                        inner.cached_size = size;
                    }
                    inner.active = true;
                    Ok(HelperReply::Frame { seq, jpeg })
                }
                Ok(reply @ HelperReply::Timeout) => {
                    inner.active = true;
                    Ok(reply)
                }
                Err(e) => {
                    inner.client = None;
                    inner.active = false;
                    inner.failed_until = Some(Instant::now() + Duration::from_secs(2));
                    let message = e.to_string();
                    inner.last_error = message;
                    Err(inner.last_error.clone())
                }
            }
        }

        /// Forward already-translated input events to the secure desktop.
        pub fn input(&self, events: &[InjectedEvent]) -> Result<(), String> {
            self.ensure_helper()?;
            let mut inner = self.lock();
            let result = match inner.client.as_mut() {
                Some(client) => client.input(events),
                None => return Err("lock helper is not connected".to_owned()),
            };
            match result {
                Ok(()) => {
                    inner.active = true;
                    Ok(())
                }
                Err(e) => {
                    inner.client = None;
                    inner.active = false;
                    inner.failed_until = Some(Instant::now() + Duration::from_secs(2));
                    let message = e.to_string();
                    inner.last_error = message;
                    Err(inner.last_error.clone())
                }
            }
        }

        /// True while the last capture/input used the secure desktop.
        pub fn is_active(&self) -> bool {
            self.lock().active
        }

        /// Record that the secure desktop is (no longer) in use.
        pub fn set_active(&self, active: bool) {
            self.lock().active = active;
        }

        /// Last known secure-desktop size (display size until a frame
        /// gives the real one).
        pub fn size(&self) -> (u16, u16) {
            self.lock().cached_size
        }

        /// Stop the helper process (quit command, then terminate).
        pub fn shutdown(&self) {
            let mut inner = self.lock();
            if let Some(mut client) = inner.client.take() {
                client.quit();
            }
            if let Some(handle) = inner.handle.take() {
                handle.stop();
            }
            inner.active = false;
            inner.addr = None;
        }
    }

    /// FrameSource: local DXGI normally, SYSTEM helper on AccessLost.
    pub struct HybridCapture {
        local: Box<dyn FrameSource + Send>,
        bridge: HelperBridge,
        helper_active: bool,
    }

    impl HybridCapture {
        pub fn new(local: Box<dyn FrameSource + Send>, bridge: HelperBridge) -> HybridCapture {
            HybridCapture {
                local,
                bridge,
                helper_active: false,
            }
        }

        fn helper_frame(&self, seq: u32, jpeg: Vec<u8>) -> Frame {
            let size = self.bridge.size();
            Frame {
                data: jpeg,
                width: size.0,
                height: size.1,
                ts_us: 0,
                codec: codec::JPEG,
                keyframe: true,
                frame_seq: seq,
            }
        }
    }

    impl FrameSource for HybridCapture {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            if self.helper_active || self.bridge.is_active() {
                match self.bridge.frame() {
                    Ok(HelperReply::Frame { seq, jpeg }) => {
                        self.helper_active = true;
                        return Ok(self.helper_frame(seq, jpeg));
                    }
                    Ok(HelperReply::Timeout) => {
                        self.helper_active = true;
                        return Err(CaptureError::Timeout);
                    }
                    Err(e) => {
                        log::debug!("lock helper frame failed, trying local capture: {e}");
                        self.helper_active = false;
                        self.bridge.set_active(false);
                    }
                }
            }
            match self.local.next_frame() {
                Ok(frame) => {
                    if self.helper_active {
                        self.helper_active = false;
                        self.bridge.set_active(false);
                    }
                    Ok(frame)
                }
                Err(CaptureError::Timeout) => Err(CaptureError::Timeout),
                Err(e) => match self.bridge.frame() {
                    Ok(HelperReply::Frame { seq, jpeg }) => {
                        self.helper_active = true;
                        Ok(self.helper_frame(seq, jpeg))
                    }
                    Ok(HelperReply::Timeout) => {
                        self.helper_active = true;
                        Err(CaptureError::Timeout)
                    }
                    Err(helper_error) => {
                        log::debug!(
                            "local capture failed ({e}); lock helper unavailable: {helper_error}"
                        );
                        Err(e)
                    }
                },
            }
        }

        fn size(&self) -> (u16, u16) {
            if self.helper_active || self.bridge.is_active() {
                let size = self.bridge.size();
                if size.0 > 0 && size.1 > 0 {
                    return size;
                }
            }
            self.local.size()
        }

        fn set_quality(&mut self, quality: u8) {
            self.local.set_quality(quality);
        }

        fn set_max_edge(&mut self, max_edge: u16) {
            self.local.set_max_edge(max_edge);
        }
    }

    /// InputSink: local SendInput normally, SYSTEM helper while locked.
    pub struct HybridInput {
        local: Box<dyn InputSink + Send>,
        bridge: HelperBridge,
        locked: bool,
    }

    impl HybridInput {
        pub fn new(local: Box<dyn InputSink + Send>, bridge: HelperBridge) -> HybridInput {
            HybridInput {
                local,
                bridge,
                locked: false,
            }
        }
    }

    impl InputSink for HybridInput {
        fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError> {
            if self.locked || self.bridge.is_active() {
                return match self.bridge.input(std::slice::from_ref(event)) {
                    Ok(()) => {
                        self.locked = true;
                        Ok(())
                    }
                    Err(e) => {
                        self.locked = false;
                        self.bridge.set_active(false);
                        Err(InputError::Sink(format!(
                            "secure-desktop input unavailable: {e}"
                        )))
                    }
                };
            }
            match self.local.send(event) {
                Ok(()) => {
                    self.locked = false;
                    Ok(())
                }
                Err(e) => match self.bridge.input(std::slice::from_ref(event)) {
                    Ok(()) => {
                        self.locked = true;
                        Ok(())
                    }
                    Err(helper_error) => {
                        log::debug!(
                            "local input failed ({e}); lock helper also failed: {helper_error}"
                        );
                        Err(e)
                    }
                },
            }
        }
    }
}
