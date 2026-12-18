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
    use deskmate_core::capture::{CaptureError, DxgiAll, DxgiCapture, Frame, ScreenCapture};

    use deskmate_core::display::{self, Display};
    use deskmate_core::video::h264::EncoderConfig;

    use crate::session::{Displays, FrameSource};

    /// Which capture is open: one display, or every display combined (ADR-0008).
    enum OpenCapture {
        One(DxgiCapture),
        All(DxgiAll),
    }

    impl OpenCapture {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            match self {
                OpenCapture::One(c) => ScreenCapture::next_frame(c),
                OpenCapture::All(c) => ScreenCapture::next_frame(c),
            }
        }

        fn size(&self) -> (u16, u16) {
            match self {
                OpenCapture::One(c) => ScreenCapture::size(c),
                OpenCapture::All(c) => ScreenCapture::size(c),
            }
        }

        fn set_max_edge(&mut self, max_edge: u16) {
            match self {
                OpenCapture::One(c) => c.set_max_edge(max_edge),
                OpenCapture::All(c) => c.set_max_edge(max_edge),
            }
        }

        fn set_quality(&mut self, quality: u8) {
            match self {
                OpenCapture::One(c) => c.set_quality(quality),
                OpenCapture::All(c) => c.set_quality(quality),
            }
        }

        fn set_raw(&mut self, raw: bool) {
            match self {
                OpenCapture::One(c) => c.set_raw(raw),
                OpenCapture::All(c) => c.set_raw(raw),
            }
        }

        // ADR-0010: the GPU path is for one display; "all displays" stays on
        // the CPU path (BGRA, encoded by the session).
        fn set_gpu_h264(&mut self, cfg: Option<EncoderConfig>) {
            if let OpenCapture::One(c) = self {
                c.set_gpu_h264(cfg);
            }
        }

        fn force_keyframe(&mut self) {
            if let OpenCapture::One(c) = self {
                c.force_keyframe();
            }
        }

        fn set_bitrate_kbps(&mut self, kbps: u32) {
            if let OpenCapture::One(c) = self {
                c.set_gpu_bitrate_kbps(kbps);
            }
        }
    }

    /// DXGI Desktop Duplication behind the [`FrameSource`] trait.
    pub struct DxgiSource {
        /// `None` while suspended, or when the display could not be opened yet.
        capture: Option<OpenCapture>,
        /// Viewer options, replayed on every (re-)open (0 = not set).
        max_edge: u16,
        quality: u8,
        last_size: (u16, u16),
        /// Packed BGRA instead of JPEG, replayed on every (re-)open.
        raw: bool,
        /// GPU H.264 settings (ADR-0010), replayed on every (re-)open.
        gpu: Option<EncoderConfig>,
        /// The last displays Windows reported.
        displays: Vec<Display>,
        /// Device name the viewer picked, kept while that display is away.
        chosen: Option<String>,
        /// Device name `capture` was last opened for.
        shown: Option<String>,
        /// Geometry `capture` was opened for; a rearranged desktop (same
        /// names, new union) must reopen the "all displays" picture.
        shown_area: Option<display::Rect>,
        /// The session is locked: primary only, whatever `chosen` says.
        locked: bool,
    }

    impl DxgiSource {
        /// Open the primary display.
        pub fn open() -> Result<DxgiSource, CaptureError> {
            let mut source = DxgiSource::closed();
            source.opened()?;
            Ok(source)
        }

        /// Like [`DxgiSource::open`], but a failure is not final: every
        /// `next_frame` tries again. A session may well start on a locked PC,
        /// where the normal desktop can only be captured after the unlock.
        pub fn open_or_retry() -> DxgiSource {
            let mut source = DxgiSource::closed();
            if let Err(e) = source.opened() {
                log::warn!("normal desktop not capturable yet: {e}");
            }
            source
        }

        fn closed() -> DxgiSource {
            DxgiSource {
                capture: None,
                max_edge: 0,
                quality: 0,
                last_size: (0, 0),
                raw: false,
                gpu: None,
                displays: Vec::new(),
                chosen: None,
                shown: None,
                shown_area: None,
                locked: false,
            }
        }

        /// The choices the viewer gets: the real displays plus the synthetic
        /// "all displays" entry when there are at least two (ADR-0008).
        fn choices(&self) -> Vec<Display> {
            display::choices(&self.displays)
        }

        /// Index of the display to show in [`DxgiSource::choices`]: the
        /// primary while locked, else the viewer's pick (`index_of` finds the
        /// synthetic entry by its name too).
        fn wanted(&self) -> usize {
            let choices = self.choices();
            if self.locked {
                choices.iter().position(|d| d.primary).unwrap_or(0)
            } else {
                display::index_of(&choices, self.chosen.as_deref())
            }
        }

        /// Ask Windows again which displays there are. If another one has to be
        /// shown now, let go of the current one; true in that case.
        fn refresh(&mut self) -> bool {
            let displays = display::list();
            if !displays.is_empty() {
                self.displays = displays;
            }
            let (name, area) = self
                .choices()
                .get(self.wanted())
                .map(|d| (Some(d.name.clone()), Some(d.area)))
                .unwrap_or((None, None));
            let union_moved = name.as_deref() == Some(display::ALL_DISPLAYS)
                && area.is_some()
                && area != self.shown_area;
            let moved = self.shown.is_some() && (name != self.shown || union_moved);
            if moved {
                self.suspend();
            }
            moved
        }

        fn opened(&mut self) -> Result<&mut OpenCapture, CaptureError> {
            if self.capture.is_none() {
                if self.displays.is_empty() {
                    self.displays = display::list();
                }
                let choices = self.choices();
                let (name, area) = choices
                    .get(self.wanted())
                    .map(|d| (Some(d.name.clone()), Some(d.area)))
                    .unwrap_or((None, None));
                self.shown = name.clone();
                self.shown_area = area;
                let mut opened = if name.as_deref() == Some(display::ALL_DISPLAYS) {
                    let parts: Vec<(String, display::Rect)> = self
                        .displays
                        .iter()
                        .map(|d| (d.name.clone(), d.area))
                        .collect();
                    OpenCapture::All(DxgiAll::open(&parts)?)
                } else {
                    OpenCapture::One(DxgiCapture::new_display(name.as_deref())?)
                };
                opened.set_max_edge(self.max_edge);
                if self.quality != 0 {
                    opened.set_quality(self.quality);
                }
                opened.set_raw(self.raw);
                opened.set_gpu_h264(self.gpu);
                self.last_size = opened.size();
                self.capture = Some(opened);
            }
            self.capture
                .as_mut()
                .ok_or_else(|| CaptureError::Unavailable("capture is not open".to_owned()))
        }
    }

    impl FrameSource for DxgiSource {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            let result = self.opened().and_then(OpenCapture::next_frame);
            match result {
                Ok(frame) => Ok(frame),
                Err(CaptureError::Timeout) => Err(CaptureError::Timeout),
                // The display may be gone (unplugged). That is not a lock:
                // carry on with the one that is left.
                Err(_) if self.refresh() => OpenCapture::next_frame(self.opened()?),
                Err(e) => Err(e),
            }
        }

        fn displays(&mut self) -> Option<Displays> {
            self.refresh();
            let all = self.choices();
            (!all.is_empty()).then(|| Displays {
                current: self.wanted(),
                all,
            })
        }

        fn select_display(&mut self, index: usize) {
            if let Some(display) = self.choices().get(index) {
                self.chosen = Some(display.name.clone());
            }
        }

        fn lock_to_primary(&mut self, on: bool) {
            if self.locked != on {
                self.locked = on;
                self.refresh();
            }
        }

        fn size(&self) -> (u16, u16) {
            self.capture
                .as_ref()
                .map_or(self.last_size, OpenCapture::size)
        }

        fn set_quality(&mut self, quality: u8) {
            self.quality = quality;
            if let Some(capture) = self.capture.as_mut() {
                capture.set_quality(quality);
            }
        }

        fn set_max_edge(&mut self, max_edge: u16) {
            self.max_edge = max_edge;
            if let Some(capture) = self.capture.as_mut() {
                capture.set_max_edge(max_edge);
            }
        }

        fn set_raw(&mut self, raw: bool) {
            self.raw = raw;
            if let Some(capture) = self.capture.as_mut() {
                capture.set_raw(raw);
            }
        }

        fn set_gpu_h264(&mut self, cfg: Option<EncoderConfig>) {
            self.gpu = cfg;
            if let Some(capture) = self.capture.as_mut() {
                capture.set_gpu_h264(cfg);
            }
        }

        fn force_keyframe(&mut self) {
            if let Some(capture) = self.capture.as_mut() {
                capture.force_keyframe();
            }
        }

        fn set_bitrate_kbps(&mut self, kbps: u32) {
            if let Some(cfg) = self.gpu.as_mut() {
                cfg.bitrate_kbps = kbps;
            }
            if let Some(capture) = self.capture.as_mut() {
                capture.set_bitrate_kbps(kbps);
            }
        }

        fn suspend(&mut self) {
            self.last_size = self.size();
            self.capture = None;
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
    use deskmate_core::helper_link::{
        HelperClient, HelperError, HelperHandle, HelperReply, spawn_helper,
    };
    use deskmate_core::input::{InjectedEvent, InputError, InputSink};
    use deskmate_core::protocol::msg::codec;

    use crate::session::{Displays, FrameSource};

    /// How often a timing-out helper is double-checked against the normal desktop.
    const PROBE_EVERY: Duration = Duration::from_millis(400);

    /// Index of the primary display in a sorted list (normally 0).
    fn primary_index(list: &Displays) -> usize {
        list.all.iter().position(|d| d.primary).unwrap_or(0)
    }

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
        /// (max_edge, quality) the viewer asked for; replayed to the helper on connect.
        options: (u16, u8),
    }

    impl BridgeInner {
        /// Book a failed helper request. A *refusal* is an answer: the helper
        /// is alive and the connection stays usable. Only a broken connection
        /// is dropped (and re-spawned after a pause). Dropping it on a refusal
        /// froze the lock screen for 2 s each time one input was refused.
        fn note_failure(&mut self, e: &HelperError) -> String {
            let message = e.to_string();
            if !matches!(e, HelperError::Refused(_)) {
                self.client = None;
                self.active = false;
                self.failed_until = Some(Instant::now() + Duration::from_secs(2));
                self.last_error = message.clone();
            }
            message
        }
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

    /// What the hybrid wrappers need from the secure-desktop side. The real
    /// implementation is [`HelperBridge`]; tests plug in a fake.
    pub trait SecureDesktop: Send {
        fn frame(&self) -> Result<HelperReply, String>;
        fn input(&self, events: &[InjectedEvent]) -> Result<(), String>;
        fn is_active(&self) -> bool;
        fn set_active(&self, active: bool);
        fn size(&self) -> (u16, u16);
        /// Is the normal desktop the one receiving input (the PC is not locked)?
        /// Only then may the capture go back to the local desktop.
        fn normal_desktop(&self) -> bool {
            true
        }
        /// How the secure desktop should encode its frames (0 = leave as is).
        fn set_options(&self, _max_edge: u16, _quality: u8) {}
        /// Is the interactive session locked (Win+L)? True already on the
        /// lock screen, before the secure desktop takes over.
        fn session_locked(&self) -> bool {
            false
        }
    }

    impl SecureDesktop for HelperBridge {
        fn frame(&self) -> Result<HelperReply, String> {
            HelperBridge::frame(self)
        }
        fn input(&self, events: &[InjectedEvent]) -> Result<(), String> {
            HelperBridge::input(self, events)
        }
        fn is_active(&self) -> bool {
            HelperBridge::is_active(self)
        }
        fn set_active(&self, active: bool) {
            HelperBridge::set_active(self, active)
        }
        fn size(&self) -> (u16, u16) {
            HelperBridge::size(self)
        }
        fn set_options(&self, max_edge: u16, quality: u8) {
            HelperBridge::set_options(self, max_edge, quality)
        }
        fn normal_desktop(&self) -> bool {
            deskmate_core::lock_capture::input_desktop_is_default()
        }
        fn session_locked(&self) -> bool {
            deskmate_core::lock_capture::session_is_locked()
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
                        options: (0, 0),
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
                    options: (0, 0),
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
            let addr = format!("127.0.0.1:{}", handle.port());
            inner.addr = Some(addr);
            // The helper connects back to our listener with the per-spawn
            // token; no local process can take the port over in between.
            match handle.accept_client(&token, Duration::from_secs(15)) {
                Ok(mut client) => {
                    inner.handle = Some(handle);
                    let (max_edge, quality) = inner.options;
                    if (max_edge, quality) != (0, 0)
                        && let Err(e) = client.set_options(max_edge, quality)
                    {
                        log::debug!("lock helper options not applied: {e}");
                    }
                    inner.client = Some(client);
                    inner.failed_until = None;
                    inner.last_error.clear();
                    Ok(())
                }
                Err(e) => {
                    handle.stop();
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
                Err(e) => Err(inner.note_failure(&e)),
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
                Err(e) => Err(inner.note_failure(&e)),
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

        /// Remember how the viewer wants frames encoded and pass it on to the
        /// helper now (if it is up) and whenever it is started later.
        pub fn set_options(&self, max_edge: u16, quality: u8) {
            let mut inner = self.lock();
            if max_edge != 0 || quality != 0 {
                let q = if quality == 0 {
                    inner.options.1
                } else {
                    quality
                };
                inner.options = (max_edge, q);
            }
            let (max_edge, quality) = inner.options;
            if let Some(client) = inner.client.as_mut()
                && let Err(e) = client.set_options(max_edge, quality)
            {
                log::debug!("lock helper options not applied: {e}");
            }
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
        bridge: Box<dyn SecureDesktop>,
        helper_active: bool,
        last_probe: Option<Instant>,
        /// One counter for every frame we hand out, whichever source made it, so
        /// the viewer sees a single increasing sequence across lock and unlock.
        seq: u32,
        max_edge: u16,
        quality: u8,
        /// Why the last probe of the normal desktop failed (logged on change).
        probe_error: String,
        /// What the capture side last told the local source about the lock.
        forced_primary: bool,
    }

    impl HybridCapture {
        pub fn new(
            local: Box<dyn FrameSource + Send>,
            bridge: impl SecureDesktop + 'static,
        ) -> HybridCapture {
            HybridCapture {
                local,
                bridge: Box::new(bridge),
                helper_active: false,
                last_probe: None,
                seq: 0,
                max_edge: 0,
                quality: 0,
                probe_error: String::new(),
                forced_primary: false,
            }
        }

        /// True at most once per [`PROBE_EVERY`].
        fn probe_due(&mut self) -> bool {
            let now = Instant::now();
            if self
                .last_probe
                .is_some_and(|t| now.duration_since(t) < PROBE_EVERY)
            {
                return false;
            }
            self.last_probe = Some(now);
            true
        }

        fn stamp(&mut self, mut frame: Frame) -> Frame {
            self.seq = self.seq.wrapping_add(1);
            frame.frame_seq = self.seq;
            frame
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

    impl HybridCapture {
        /// One capture attempt, from whichever source is current.
        fn pull(&mut self) -> Result<Frame, CaptureError> {
            if self.helper_active || self.bridge.is_active() {
                // Back to the local capture as soon as the normal desktop is
                // the input desktop again. This cannot wait for the helper to
                // fail: on a static or a still-open desktop it never does.
                if self.probe_due() && self.bridge.normal_desktop() {
                    match self.local.next_frame() {
                        Ok(frame) => {
                            self.helper_active = false;
                            self.bridge.set_active(false);
                            return Ok(frame);
                        }
                        // A duplication opened around the lock can stay silent
                        // for good. Drop it: the next probe opens a fresh one,
                        // which always reports the whole picture first.
                        Err(e) => {
                            let reason = e.to_string();
                            if self.probe_error != reason {
                                log::warn!("normal desktop not capturable yet: {reason}");
                                self.probe_error = reason;
                            }
                            self.local.suspend();
                        }
                    }
                }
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
                        log::warn!("lock helper frame failed, trying local capture: {e}");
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
    }

    impl FrameSource for HybridCapture {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            let was_on_helper = self.helper_active;
            let result = self.pull();
            if self.helper_active != was_on_helper {
                self.probe_error.clear();
                if self.helper_active {
                    // Whatever this duplication still holds belongs to before
                    // the lock; start from a fresh one afterwards.
                    self.local.suspend();
                    log::info!("capture: PC is locked, streaming the lock screen from the helper");
                } else {
                    log::info!("capture: back on the normal desktop");
                }
            }
            result.map(|f| self.stamp(f))
        }

        fn size(&self) -> (u16, u16) {
            // (0, 0): a session that started on a locked PC, nothing opened yet.
            if self.helper_active || self.bridge.is_active() || self.local.size() == (0, 0) {
                let size = self.bridge.size();
                if size.0 > 0 && size.1 > 0 {
                    return size;
                }
            }
            self.local.size()
        }

        fn set_quality(&mut self, quality: u8) {
            self.local.set_quality(quality);
            self.quality = quality;
            self.bridge.set_options(self.max_edge, quality);
        }

        fn set_max_edge(&mut self, max_edge: u16) {
            self.local.set_max_edge(max_edge);
            self.max_edge = max_edge;
            self.bridge.set_options(max_edge, self.quality);
        }

        // Only the normal desktop: the helper streams JPEG (ADR-0009).
        fn set_raw(&mut self, raw: bool) {
            self.local.set_raw(raw);
        }

        // Likewise the GPU path (ADR-0010): the normal desktop only.
        fn set_gpu_h264(&mut self, cfg: Option<deskmate_core::video::h264::EncoderConfig>) {
            self.local.set_gpu_h264(cfg);
        }

        fn force_keyframe(&mut self) {
            self.local.force_keyframe();
        }

        fn set_bitrate_kbps(&mut self, kbps: u32) {
            self.local.set_bitrate_kbps(kbps);
        }

        // The helper and the lock screen show the primary display; the
        // viewer's choice stays with the local capture and applies again
        // after the unlock (ADR-0007 §5, protocol §5.4d). The session calls
        // this every DISPLAY_POLL, which also brings the local capture back
        // to the picked display once the lock is over.
        fn displays(&mut self) -> Option<Displays> {
            let on_primary =
                self.bridge.session_locked() || self.helper_active || self.bridge.is_active();
            if on_primary != self.forced_primary {
                self.forced_primary = on_primary;
                if on_primary {
                    self.local.suspend();
                    self.probe_error.clear();
                }
                self.local.lock_to_primary(on_primary);
                log::info!(
                    "capture: {}",
                    if on_primary {
                        "PC is locked, streaming the lock screen on the primary display"
                    } else {
                        "PC is unlocked, back to the picked display"
                    }
                );
            }
            let mut list = self.local.displays()?;
            if on_primary {
                list.current = primary_index(&list);
            }
            Some(list)
        }

        fn select_display(&mut self, index: usize) {
            // The choice is remembered while locked, but input and picture
            // stay on the primary until the unlock. A select can arrive
            // before the next DISPLAY_POLL has noticed the lock.
            self.local.select_display(index);
            if self.forced_primary
                || self.bridge.session_locked()
                || self.helper_active
                || self.bridge.is_active()
            {
                self.local.lock_to_primary(true);
            }
        }
    }

    /// InputSink: local SendInput normally, SYSTEM helper while locked.
    pub struct HybridInput {
        local: Box<dyn InputSink + Send>,
        bridge: Box<dyn SecureDesktop>,
        /// Where the last event went, to log only the changes.
        on_helper: bool,
    }

    impl HybridInput {
        pub fn new(
            local: Box<dyn InputSink + Send>,
            bridge: impl SecureDesktop + 'static,
        ) -> HybridInput {
            HybridInput {
                local,
                bridge: Box::new(bridge),
                on_helper: false,
            }
        }
    }

    impl InputSink for HybridInput {
        fn set_display(&mut self, area: Option<deskmate_core::display::Rect>) {
            self.local.set_display(area);
        }

        fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError> {
            let to_helper = self.bridge.is_active();
            if to_helper != self.on_helper {
                self.on_helper = to_helper;
                log::info!(
                    "input: now sent to the {}",
                    if to_helper {
                        "lock-screen helper"
                    } else {
                        "normal desktop"
                    }
                );
            }
            // Route by what the capture side last saw, never by a flag of our
            // own: after an unlock the capture flips back to the normal desktop
            // and input must follow it.
            if self.bridge.is_active() {
                // The capture side decides when the secure desktop is gone; a
                // refused event says nothing about that.
                return self.bridge.input(std::slice::from_ref(event)).map_err(|e| {
                    InputError::Sink(format!("secure-desktop input unavailable: {e}"))
                });
            }
            match self.local.send(event) {
                Ok(()) => Ok(()),
                Err(e) => match self.bridge.input(std::slice::from_ref(event)) {
                    Ok(()) => {
                        self.bridge.set_active(true);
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

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

        /// The secure-desktop side, scripted: `locked` decides whether it
        /// has a (one-off) frame or just reports "nothing changed".
        #[derive(Clone, Default)]
        struct FakeSecure {
            active: Arc<AtomicBool>,
            has_frame: Arc<AtomicBool>,
            input_calls: Arc<AtomicUsize>,
            options: Arc<std::sync::Mutex<(u16, u8)>>,
            /// What `input_desktop_is_default` would say.
            normal: Arc<AtomicBool>,
            /// What `session_is_locked` would say.
            locked: Arc<AtomicBool>,
        }

        impl SecureDesktop for FakeSecure {
            fn frame(&self) -> Result<HelperReply, String> {
                self.active.store(true, SeqCst);
                if self.has_frame.swap(false, SeqCst) {
                    Ok(HelperReply::Frame {
                        seq: 1,
                        jpeg: vec![0xFF, 0xD8],
                    })
                } else {
                    // A static lock screen, or a secure desktop that is gone:
                    // indistinguishable from here.
                    Ok(HelperReply::Timeout)
                }
            }
            fn input(&self, _events: &[InjectedEvent]) -> Result<(), String> {
                self.input_calls.fetch_add(1, SeqCst);
                Ok(())
            }
            fn is_active(&self) -> bool {
                self.active.load(SeqCst)
            }
            fn set_active(&self, active: bool) {
                self.active.store(active, SeqCst);
            }
            fn size(&self) -> (u16, u16) {
                (64, 48)
            }
            fn set_options(&self, max_edge: u16, quality: u8) {
                *self.options.lock().unwrap() = (max_edge, quality);
            }
            fn normal_desktop(&self) -> bool {
                self.normal.load(SeqCst)
            }
            fn session_locked(&self) -> bool {
                self.locked.load(SeqCst)
            }
        }

        /// The normal desktop: no frames (access lost) while the PC is locked.
        struct FakeLocal {
            unlocked: Arc<AtomicBool>,
        }

        impl FrameSource for FakeLocal {
            fn next_frame(&mut self) -> Result<Frame, CaptureError> {
                if self.unlocked.load(SeqCst) {
                    Ok(Frame {
                        data: vec![1, 2, 3],
                        width: 64,
                        height: 48,
                        ts_us: 0,
                        codec: codec::JPEG,
                        keyframe: true,
                        frame_seq: 7,
                    })
                } else {
                    Err(CaptureError::Unavailable("access lost".to_owned()))
                }
            }
            fn size(&self) -> (u16, u16) {
                (64, 48)
            }
        }

        /// A local source with two displays that records what it is asked to
        /// show: `wanted` is the display its frames come from (primary while
        /// forced to the primary by a lock).
        struct TwoDisplayLocal {
            shows: Arc<Mutex<Vec<usize>>>,
            wanted: usize,
            chosen: usize,
            locked: bool,
        }

        fn two_displays() -> Vec<deskmate_core::display::Display> {
            let display = |name: &str, x, y, w, h, primary| deskmate_core::display::Display {
                name: name.to_owned(),
                area: deskmate_core::display::Rect { x, y, w, h },
                primary,
            };
            vec![
                display("main", 0, 0, 64, 48, true),
                display("left", -48, -8, 48, 64, false),
            ]
        }

        impl FrameSource for TwoDisplayLocal {
            fn next_frame(&mut self) -> Result<Frame, CaptureError> {
                self.shows.lock().unwrap().push(self.wanted);
                let area = two_displays()[self.wanted].area;
                Ok(Frame {
                    data: vec![9],
                    width: area.w as u16,
                    height: area.h as u16,
                    ts_us: 0,
                    codec: codec::JPEG,
                    keyframe: true,
                    frame_seq: 1,
                })
            }
            fn size(&self) -> (u16, u16) {
                let area = two_displays()[self.wanted].area;
                (area.w as u16, area.h as u16)
            }
            fn displays(&mut self) -> Option<Displays> {
                Some(Displays {
                    all: two_displays(),
                    current: self.wanted,
                })
            }
            fn select_display(&mut self, index: usize) {
                if index < 2 {
                    self.chosen = index;
                    if !self.locked {
                        self.wanted = index;
                    }
                }
            }
            fn lock_to_primary(&mut self, on: bool) {
                self.locked = on;
                self.wanted = if on { 0 } else { self.chosen };
            }
        }

        struct FakeInput {
            calls: Arc<AtomicUsize>,
            area: Arc<Mutex<Option<deskmate_core::display::Rect>>>,
        }

        impl InputSink for FakeInput {
            fn send(&mut self, _event: &InjectedEvent) -> Result<(), InputError> {
                self.calls.fetch_add(1, SeqCst);
                Ok(())
            }
            fn set_display(&mut self, area: Option<deskmate_core::display::Rect>) {
                *self.area.lock().unwrap() = area;
            }
        }

        fn click() -> InjectedEvent {
            InjectedEvent::MouseMoveAbs { x: 1, y: 1 }
        }

        /// A fake helper: connects back to the host listener and answers
        /// every frame with TIMEOUT and every input with a refusal, over the
        /// real socket protocol. Returns the host-owned listener.
        fn refusing_helper() -> (std::net::TcpListener, std::thread::JoinHandle<()>) {
            use std::io::{BufRead, BufReader, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let join = std::thread::spawn(move || {
                let mut stream = std::net::TcpStream::connect(addr).unwrap();
                let auth = format!("AUTH {}\n", "0".repeat(32));
                stream.write_all(auth.as_bytes()).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut reply = String::new();
                if reader.read_line(&mut reply).unwrap_or(0) == 0 || reply.trim() != "OK" {
                    return;
                }
                for line in reader.lines() {
                    let Ok(line) = line else { return };
                    let reply: &[u8] = if line.contains("\"frame\"") {
                        b"TIMEOUT\n"
                    } else if line.contains("\"quit\"") {
                        let _ = stream.write_all(b"OK\n");
                        return;
                    } else {
                        b"ERR not now\n"
                    };
                    if stream.write_all(reply).is_err() {
                        return;
                    }
                }
            });
            (listener, join)
        }

        #[test]
        fn a_refused_input_does_not_interrupt_the_lock_screen_picture() {
            let (listener, join) = refusing_helper();
            let bridge = HelperBridge::disabled((64, 48), "must not be respawned");
            bridge.lock().client = Some(
                HelperClient::accept_from(&listener, &[0; 16], Duration::from_secs(2)).unwrap(),
            );

            assert!(matches!(bridge.frame(), Ok(HelperReply::Timeout)));
            assert!(bridge.input(&[click()]).is_err(), "the refusal is reported");
            assert!(bridge.is_active(), "still on the secure desktop");
            assert!(
                matches!(bridge.frame(), Ok(HelperReply::Timeout)),
                "the next frame uses the same connection, without a pause"
            );
            bridge.shutdown();
            join.join().unwrap();
        }

        #[test]
        fn the_viewers_resolution_and_quality_reach_the_lock_screen_too() {
            let secure = FakeSecure::default();
            let mut cap = HybridCapture::new(
                Box::new(FakeLocal {
                    unlocked: Arc::new(AtomicBool::new(false)),
                }),
                secure.clone(),
            );
            cap.set_max_edge(1280);
            cap.set_quality(60);
            assert_eq!(*secure.options.lock().unwrap(), (1280, 60));
            cap.set_quality(40);
            assert_eq!(*secure.options.lock().unwrap(), (1280, 40));
        }

        #[test]
        fn the_viewer_gets_the_normal_desktop_back_after_an_unlock() {
            let secure = FakeSecure::default();
            let unlocked = Arc::new(AtomicBool::new(false));
            let mut cap = HybridCapture::new(
                Box::new(FakeLocal {
                    unlocked: Arc::clone(&unlocked),
                }),
                secure.clone(),
            );

            // Locked: the helper delivers the lock screen, then goes quiet.
            secure.has_frame.store(true, SeqCst);
            let lock_frame = cap.next_frame().unwrap();
            assert_eq!(lock_frame.data, vec![0xFF, 0xD8]);
            for _ in 0..3 {
                assert!(
                    matches!(cap.next_frame(), Err(CaptureError::Timeout)),
                    "a static lock screen stays on the helper"
                );
                std::thread::sleep(PROBE_EVERY + Duration::from_millis(20));
            }
            assert!(secure.is_active());

            // The user unlocks at the PC. The helper only says "nothing
            // changed"; the stream must still come back on its own.
            unlocked.store(true, SeqCst);
            secure.normal.store(true, SeqCst);
            let deadline = Instant::now() + Duration::from_secs(2);
            let frame = loop {
                match cap.next_frame() {
                    Ok(f) => break f,
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(50))
                    }
                    Err(e) => panic!("still black 2 s after the unlock: {e}"),
                }
            };
            assert_eq!(frame.data, vec![1, 2, 3], "the normal desktop is back");
            assert!(
                frame.frame_seq > lock_frame.frame_seq,
                "one increasing sequence across the lock and the unlock ({} then {})",
                lock_frame.frame_seq,
                frame.frame_seq
            );
            assert!(!secure.is_active(), "the helper is no longer the source");
        }

        /// A normal desktop whose capture, once used during the lock, never
        /// reports anything again until it is opened anew.
        struct SilentLocal {
            silent: bool,
            locked: Arc<AtomicBool>,
        }

        impl FrameSource for SilentLocal {
            fn next_frame(&mut self) -> Result<Frame, CaptureError> {
                if self.locked.load(SeqCst) {
                    self.silent = true;
                    return Err(CaptureError::AccessLost("locked".to_owned()));
                }
                if self.silent {
                    return Err(CaptureError::Timeout);
                }
                Ok(Frame {
                    data: vec![9],
                    width: 64,
                    height: 48,
                    ts_us: 0,
                    codec: codec::JPEG,
                    keyframe: true,
                    frame_seq: 1,
                })
            }
            fn size(&self) -> (u16, u16) {
                (64, 48)
            }
            fn suspend(&mut self) {
                self.silent = false;
            }
        }

        #[test]
        fn a_capture_that_went_silent_during_the_lock_is_opened_anew() {
            let secure = FakeSecure::default();
            secure.has_frame.store(true, SeqCst);
            let locked = Arc::new(AtomicBool::new(true));
            let mut cap = HybridCapture::new(
                Box::new(SilentLocal {
                    silent: false,
                    locked: Arc::clone(&locked),
                }),
                secure.clone(),
            );
            cap.next_frame().unwrap();
            assert!(secure.is_active());
            // One probe in the middle of the unlock: the input desktop is the
            // normal one already, its capture is not there yet.
            secure.normal.store(true, SeqCst);
            std::thread::sleep(PROBE_EVERY + Duration::from_millis(20));
            let _ = cap.next_frame();
            locked.store(false, SeqCst);
            let deadline = Instant::now() + Duration::from_secs(2);
            while secure.is_active() {
                assert!(Instant::now() < deadline, "stuck on the helper");
                let _ = cap.next_frame();
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// The real capture: after a suspend even a static desktop yields a
        /// frame right away, with the viewer's resolution still applied.
        #[test]
        fn a_suspended_dxgi_source_comes_back_with_a_frame() {
            let mut source = crate::capture::DxgiSource::open_or_retry();
            source.set_max_edge(640);
            if let Err(e) = source.next_frame() {
                eprintln!("skipping: {e}");
                return;
            }
            for _ in 0..3 {
                source.suspend();
                assert_eq!(source.size().0.max(source.size().1), 640);
                let frame = source.next_frame().expect("a full first frame");
                assert_eq!(frame.width.max(frame.height), 640);
            }
        }

        /// Every real display in turn: the first frame after a switch is whole
        /// and has that display's shape.
        #[test]
        fn a_dxgi_source_switches_between_the_real_displays() {
            let mut source = crate::capture::DxgiSource::open_or_retry();
            if let Err(e) = source.next_frame() {
                eprintln!("skipping: {e}");
                return;
            }
            let Some(list) = source.displays() else {
                eprintln!("skipping: no display list");
                return;
            };
            assert_eq!(list.current, 0, "starts on the primary");
            for index in (0..list.all.len()).rev() {
                source.select_display(index);
                assert_eq!(source.displays().unwrap().current, index);
                let area = list.all[index].area;
                let frame = source.next_frame().expect("a full first frame");
                assert_eq!(
                    (i32::from(frame.width), i32::from(frame.height)),
                    (area.w, area.h)
                );
            }
        }

        #[test]
        fn a_stale_normal_desktop_frame_does_not_end_the_lock_screen() {
            // The local capture can hand out a frame of the desktop behind the
            // lock screen (a fresh duplication reports its first frame). While
            // the input desktop is still the secure one that must be ignored:
            // otherwise the stream flips back and forth and the password
            // screen never shows.
            let secure = FakeSecure::default();
            let stale = Arc::new(AtomicBool::new(false));
            let mut cap = HybridCapture::new(
                Box::new(FakeLocal {
                    unlocked: Arc::clone(&stale),
                }),
                secure.clone(),
            );
            secure.has_frame.store(true, SeqCst);
            cap.next_frame().unwrap();
            stale.store(true, SeqCst);
            for _ in 0..4 {
                assert!(matches!(cap.next_frame(), Err(CaptureError::Timeout)));
                std::thread::sleep(PROBE_EVERY + Duration::from_millis(20));
            }
            assert!(secure.is_active(), "still on the lock screen");
        }

        #[test]
        fn the_lock_screen_reports_and_shows_the_primary_then_restores_the_choice() {
            let secure = FakeSecure::default();
            let shows = Arc::new(Mutex::new(Vec::new()));
            let mut cap = HybridCapture::new(
                Box::new(TwoDisplayLocal {
                    shows: Arc::clone(&shows),
                    wanted: 0,
                    chosen: 0,
                    locked: false,
                }),
                secure.clone(),
            );

            // The viewer picks the portrait display on the left.
            cap.select_display(1);
            assert_eq!(cap.displays().unwrap().current, 1);
            let frame = cap.next_frame().unwrap();
            assert_eq!((frame.width, frame.height), (48, 64));

            // Win+L: the lock screen is on the primary, even before the
            // secure desktop takes over (helper not active yet).
            secure.locked.store(true, SeqCst);
            let list = cap.displays().unwrap();
            assert_eq!(list.current, 0, "locked: primary reported");
            assert!(list.all[list.current].primary);
            let frame = cap.next_frame().unwrap();
            assert_eq!(
                (frame.width, frame.height),
                (64, 48),
                "locked: the primary display is captured"
            );
            assert_eq!(*shows.lock().unwrap(), vec![1, 0]);

            // A DISPLAY_SELECT during the lock is remembered but does not move
            // the picture off the primary.
            cap.select_display(1);
            assert_eq!(cap.displays().unwrap().current, 0);
            let frame = cap.next_frame().unwrap();
            assert_eq!((frame.width, frame.height), (64, 48));

            // Unlock: the viewer's pick comes back.
            secure.locked.store(false, SeqCst);
            let list = cap.displays().unwrap();
            assert_eq!(list.current, 1, "unlocked: the choice is back");
            let frame = cap.next_frame().unwrap();
            assert_eq!((frame.width, frame.height), (48, 64));
        }

        #[test]
        fn input_follows_the_desktop_the_capture_is_on() {
            let secure = FakeSecure::default();
            let local_calls = Arc::new(AtomicUsize::new(0));
            let local_area = Arc::new(Mutex::new(None));
            let mut input = HybridInput::new(
                Box::new(FakeInput {
                    calls: Arc::clone(&local_calls),
                    area: Arc::clone(&local_area),
                }),
                secure.clone(),
            );

            let second = deskmate_core::display::Rect {
                x: -48,
                y: 0,
                w: 48,
                h: 64,
            };

            secure.set_active(true); // locked
            input.set_display(Some(second));
            input.send(&click()).unwrap();
            assert_eq!(secure.input_calls.load(SeqCst), 1);
            assert_eq!(local_calls.load(SeqCst), 0);

            secure.set_active(false); // unlocked again
            input.send(&click()).unwrap();
            assert_eq!(local_calls.load(SeqCst), 1, "back on the normal desktop");
            assert_eq!(*local_area.lock().unwrap(), Some(second), "choice kept");
            assert_eq!(secure.input_calls.load(SeqCst), 1);
        }
    }
}
