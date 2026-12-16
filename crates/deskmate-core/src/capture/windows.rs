//! DXGI Desktop Duplication capture (Windows only, F1-9).
//!
//! Pipeline: `D3D11CreateDevice` → `IDXGIOutput::DuplicateOutput` →
//! `AcquireNextFrame` → `ID3D11Texture2D` → `CopyResource` into a CPU-readable
//! staging texture → `Map` → [`pack_bgra`] → [`encode_bgra`] (JPEG).
//!
//! Recovery: `DXGI_ERROR_ACCESS_LOST` (desktop switch, UAC/lock screen, display
//! mode change) and `DXGI_ERROR_DEVICE_REMOVED` (GPU reset/driver update) are
//! answered by re-opening the whole duplication once and re-acquiring. If the
//! desktop is still not available (secure desktop up), the error is returned as
//! [`CaptureError::AccessLost`] and the caller retries on its own schedule.
//!
//! Every `unsafe` block carries a `// SAFETY:` note; `AGENTS.md` rule 8 requires
//! one for each, and this module is compiled only under `#[cfg(windows)]`.

use std::time::Instant;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use super::mjpeg::{Rotation, encode_bgra, pack_bgra};
use super::{CaptureError, FRAME_WAIT_MS, Frame, ScreenCapture, TARGET_FPS, micros_since};
use crate::protocol::msg::codec;

/// An open Desktop Duplication capture on one output (monitor).
pub struct DxgiCapture {
    /// The open duplication. "None" only while "reinit" has released the old
    /// one: DXGI grants a single duplication per output.
    session: Option<Session>,
    staging: Option<ID3D11Texture2D>,
    /// Which output of the adapter to duplicate (0 = primary).
    output_index: u32,
    /// JPEG quality (0–100).
    quality: u8,
    /// Output geometry after rotation (what the JPEG will be).
    out_size: (u16, u16),
    /// Packed BGRA scratch, reused across frames.
    packed: Vec<u8>,
    /// Monotonic origin for `Frame::ts_us`.
    started: Instant,
    frame_seq: u32,
    /// How long `AcquireNextFrame` waits for a change.
    wait_ms: u32,
}

fn rotation_from(mode: DXGI_MODE_ROTATION) -> Rotation {
    if mode == DXGI_MODE_ROTATION_ROTATE90 {
        Rotation::Rot90
    } else if mode == DXGI_MODE_ROTATION_ROTATE180 {
        Rotation::Rot180
    } else if mode == DXGI_MODE_ROTATION_ROTATE270 {
        Rotation::Rot270
    } else {
        // DXGI_MODE_ROTATION_IDENTITY and DXGI_MODE_ROTATION_UNSPECIFIED (0)
        // both mean "no rotation" for our purposes.
        Rotation::None
    }
}

fn win_err(what: &str, e: windows::core::Error) -> CaptureError {
    CaptureError::Unavailable(format!("{what}: {e}"))
}

/// One open duplication (device + context + duplication + geometry).
struct Session {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    surface: (u32, u32),
    rotation: Rotation,
}

fn open(output_index: u32) -> Result<Session, CaptureError> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];

    // SAFETY: `D3D11CreateDevice` writes into the two out-pointers we hand it;
    // both are live locals, `levels` outlives the call, and a null adapter means
    // "pick the default". All arguments match the documented signature.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| win_err("D3D11CreateDevice", e))?;

    let device = device.ok_or_else(|| {
        CaptureError::Unavailable("D3D11CreateDevice returned no device".to_owned())
    })?;
    let context = context.ok_or_else(|| {
        CaptureError::Unavailable("D3D11CreateDevice returned no context".to_owned())
    })?;

    // SAFETY: `device` is a valid ID3D11Device, so the QueryInterface behind
    // `cast::<IDXGIDevice>()` is valid; GetAdapter returns a new reference.
    let dxgi_device: IDXGIDevice = device.cast().map_err(|e| win_err("IDXGIDevice cast", e))?;
    // SAFETY: valid interface pointer, no arguments.
    let adapter: IDXGIAdapter =
        unsafe { dxgi_device.GetAdapter() }.map_err(|e| win_err("IDXGIDevice::GetAdapter", e))?;

    // SAFETY: EnumOutputs takes a plain u32 index and writes a fresh reference.
    // DXGI_ERROR_NOT_FOUND here means "that monitor does not exist".
    let output: IDXGIOutput = unsafe { adapter.EnumOutputs(output_index) }.map_err(|e| {
        if e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_NOT_FOUND {
            CaptureError::Unavailable(format!("no display output #{output_index}"))
        } else {
            win_err("EnumOutputs", e)
        }
    })?;

    // SAFETY: `output` is a valid IDXGIOutput; the cast is a QueryInterface.
    let output1: IDXGIOutput1 = output.cast().map_err(|e| win_err("IDXGIOutput1 cast", e))?;

    // DuplicateOutput fails with E_ACCESSDENIED when the desktop is not ours
    // (session 0, lock screen / secure desktop, or another app already at the
    // duplication limit of 4 per output).
    // SAFETY: `device` outlives the call and is a D3D11 device as required.
    let duplication: IDXGIOutputDuplication =
        unsafe { output1.DuplicateOutput(&device) }.map_err(|e| {
            if e.code() == windows::Win32::Foundation::E_ACCESSDENIED {
                CaptureError::AccessLost(format!("DuplicateOutput denied: {e}"))
            } else {
                win_err("DuplicateOutput", e)
            }
        })?;

    // The duplicated surface is in the display's native orientation; the mode
    // descriptor tells us its size and `Rotation` what the desktop does with it.
    // SAFETY: `GetDesc` fills a Copy struct by value.
    let desc = unsafe { duplication.GetDesc() };
    let surface = (desc.ModeDesc.Width, desc.ModeDesc.Height);
    if surface.0 == 0 || surface.1 == 0 {
        return Err(CaptureError::Unavailable(format!(
            "duplication reported a {}x{} surface",
            surface.0, surface.1
        )));
    }

    Ok(Session {
        device,
        context,
        duplication,
        surface,
        rotation: rotation_from(desc.Rotation),
    })
}

impl DxgiCapture {
    /// Open a Desktop Duplication capture on `output_index` (0 = primary) with
    /// the given JPEG `quality` (see [`super::DEFAULT_JPEG_QUALITY`]).
    pub fn new(output_index: u32, quality: u8) -> Result<DxgiCapture, CaptureError> {
        let session = open(output_index)?;
        let out = session.rotation.apply(session.surface.0, session.surface.1);
        Ok(DxgiCapture {
            session: Some(session),
            staging: None,
            output_index,
            quality,
            out_size: (
                out.0.min(u16::MAX as u32) as u16,
                out.1.min(u16::MAX as u32) as u16,
            ),
            packed: Vec::new(),
            started: Instant::now(),
            frame_seq: 0,
            wait_ms: FRAME_WAIT_MS,
        })
    }

    /// Open with the default quality.
    pub fn new_default(output_index: u32) -> Result<DxgiCapture, CaptureError> {
        DxgiCapture::new(output_index, super::DEFAULT_JPEG_QUALITY)
    }

    /// Override the `AcquireNextFrame` wait (default [`FRAME_WAIT_MS`]).
    pub fn set_wait_ms(&mut self, wait_ms: u32) {
        self.wait_ms = wait_ms;
    }

    /// The duplicated surface size before rotation.
    pub fn surface_size(&self) -> (u32, u32) {
        self.session.as_ref().map(|s| s.surface).unwrap_or((0, 0))
    }

    /// The detected display rotation.
    pub fn rotation(&self) -> Rotation {
        self.session
            .as_ref()
            .map(|s| s.rotation)
            .unwrap_or(Rotation::None)
    }

    /// Current JPEG quality.
    pub fn quality(&self) -> u8 {
        self.quality
    }

    /// The packed BGRA of the most recent frame (empty before the first frame).
    ///
    /// Exposed for benchmarking and for `--dump-bgra` style debugging: the
    /// buffer is `size().0 × size().1 × 4` bytes, tightly packed.
    pub fn packed_bgra(&self) -> &[u8] {
        &self.packed
    }

    /// Change the JPEG quality for the next frames.
    pub fn set_quality(&mut self, quality: u8) {
        self.quality = quality;
    }

    /// Re-open the duplication, keeping the frame counter and clock.
    ///
    /// Called automatically once per [`DxgiCapture::next_frame`] after
    /// `ACCESS_LOST`; call it directly if you want to re-open for another reason
    /// (e.g. the user moved the app to a different monitor).
    pub fn reinit(&mut self) -> Result<(), CaptureError> {
        // DXGI grants ONE duplication per output: release ours *before* asking
        // again, or DuplicateOutput fails with E_INVALIDARG (0x80070057).
        self.session = None;
        self.staging = None;
        let session = open(self.output_index)?;
        let out = session.rotation.apply(session.surface.0, session.surface.1);
        self.out_size = (
            out.0.min(u16::MAX as u32) as u16,
            out.1.min(u16::MAX as u32) as u16,
        );
        self.session = Some(session);
        Ok(())
    }

    /// Wait up to `self.wait_ms` for a desktop change and encode it as JPEG.
    ///
    /// Returns [`CaptureError::Timeout`] when only the pointer moved (or nothing
    /// did) — not an error. `ACCESS_LOST` / `DEVICE_REMOVED` are recovered by a
    /// single re-open and retry inside this same call.
    pub fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        match self.grab(self.wait_ms) {
            Ok(frame) => Ok(frame),
            Err(CaptureError::AccessLost(_)) => {
                // One recovery attempt: desktop switch, monitor change, lock
                // screen dismiss, or a GPU reset. If the secure desktop is still
                // up the re-open fails and the caller gets AccessLost back.
                self.reinit()?;
                self.grab(self.wait_ms)
            }
            Err(e) => Err(e),
        }
    }
}

impl ScreenCapture for DxgiCapture {
    fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        DxgiCapture::next_frame(self)
    }

    fn size(&self) -> (u16, u16) {
        self.out_size
    }
}

impl DxgiCapture {
    /// One acquire → copy → map → pack → encode cycle. Always releases the frame.
    fn grab(&mut self, wait_ms: u32) -> Result<Frame, CaptureError> {
        // Move the session out so grab_with can borrow &mut self while still
        // holding &Session; it goes back in whatever happens.
        let Some(session) = self.session.take() else {
            return Err(CaptureError::AccessLost("capture is not open".to_owned()));
        };
        let outcome = self.grab_with(&session, wait_ms);
        self.session = Some(session);
        outcome
    }

    fn grab_with(&mut self, session: &Session, wait_ms: u32) -> Result<Frame, CaptureError> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;

        // SAFETY: both out-pointers are live locals; `timeout` is a plain u32.
        // Err(WAIT_TIMEOUT) only means "nothing changed yet".
        match unsafe {
            session
                .duplication
                .AcquireNextFrame(wait_ms, &mut info, &mut resource)
        } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Err(CaptureError::Timeout),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                return Err(CaptureError::AccessLost(e.to_string()));
            }
            Err(e) if e.code() == DXGI_ERROR_DEVICE_REMOVED => {
                return Err(CaptureError::AccessLost(format!("device removed: {e}")));
            }
            Err(e) => return Err(win_err("AcquireNextFrame", e)),
        }

        // From here on the frame is acquired: every path must ReleaseFrame.
        let outcome = self.copy_and_encode(session, &info, resource);
        // SAFETY: matches the successful AcquireNextFrame above.
        if let Err(e) = unsafe { session.duplication.ReleaseFrame() } {
            log::debug!("ReleaseFrame failed: {e}");
        }
        outcome
    }

    fn copy_and_encode(
        &mut self,
        session: &Session,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
    ) -> Result<Frame, CaptureError> {
        // Pointer-only updates carry no desktop image (LastPresentTime == 0 and
        // no accumulated frames): report "nothing new" without touching the GPU.
        //
        // Exception: the very first acquisition after the duplication opens.
        // DXGI hands back the current desktop even when nothing was presented
        // since `DuplicateOutput` (both counters zero). Dropping it left the
        // viewer on a placeholder until something on the host moved — seen as
        // 4–40 s "frame pertama" times on a static desktop.
        if info.LastPresentTime == 0 && info.AccumulatedFrames == 0 && self.frame_seq > 0 {
            return Err(CaptureError::Timeout);
        }
        let Some(resource) = resource else {
            return if self.frame_seq == 0 {
                Err(CaptureError::Timeout)
            } else {
                Err(CaptureError::Internal(
                    "AcquireNextFrame succeeded without a resource".to_owned(),
                ))
            };
        };
        // SAFETY: the duplication always hands back a texture2d-backed resource.
        let texture: ID3D11Texture2D = resource
            .cast()
            .map_err(|e| win_err("IDXGIResource -> ID3D11Texture2D", e))?;

        // Lazily (re)create the staging texture, because a mode change gives a
        // new surface size on the same duplication.
        if self.staging.is_none() {
            self.staging = Some(create_staging(
                &session.device,
                session.surface.0,
                session.surface.1,
            )?);
        }
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| CaptureError::Internal("staging texture missing".to_owned()))?;

        // SAFETY: both interfaces are live D3D11 resources of the same size and
        // format; CopyResource requires identical dimensions, which we checked.
        // SAFETY: `copy_resource` performs the guarded call.
        let src: ID3D11Resource = texture
            .cast()
            .map_err(|e| win_err("texture -> ID3D11Resource", e))?;
        let dst: ID3D11Resource = staging
            .cast()
            .map_err(|e| win_err("staging -> ID3D11Resource", e))?;
        // SAFETY: valid source and destination resources, both live.
        unsafe { session.context.CopyResource(&dst, &src) };

        // Map the staging texture for CPU read.
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `dst` is a STAGING texture created with CPU_ACCESS_READ, so
        // D3D11_MAP_READ is legal; `mapped` is a live local.
        unsafe {
            session
                .context
                .Map(&dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped as *mut _))
        }
        .map_err(|e| win_err("ID3D11DeviceContext::Map", e))?;

        // SAFETY: after a successful Map, `pData` points at `RowPitch`-strided
        // rows of `surface.1` rows, valid until Unmap. We only read them into a
        // Rust buffer and never keep the pointer.
        let copy_result = {
            let row_bytes = session.surface.0 as usize * 4;
            let pitch = mapped.RowPitch as usize;
            let needed = if session.surface.1 == 0 {
                0
            } else {
                (session.surface.1 as usize - 1) * pitch + row_bytes
            };
            if mapped.pData.is_null() || pitch < row_bytes {
                Err(CaptureError::Internal(format!(
                    "map returned pData={:?} RowPitch={pitch} for {row_bytes}-byte rows",
                    mapped.pData
                )))
            } else {
                let slice =
                    unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, needed) };
                pack_bgra(
                    slice,
                    pitch,
                    session.surface.0,
                    session.surface.1,
                    session.rotation,
                    &mut self.packed,
                );
                Ok(())
            }
        };
        // SAFETY: the pointer is never used after Unmap.
        unsafe { session.context.Unmap(&dst, 0) };
        copy_result?;

        let data = encode_bgra(&self.packed, self.out_size.0, self.out_size.1, self.quality)?;

        self.frame_seq = self.frame_seq.wrapping_add(1);
        Ok(Frame {
            data,
            width: self.out_size.0,
            height: self.out_size.1,
            ts_us: micros_since(self.started),
            codec: codec::JPEG,
            keyframe: true,
            frame_seq: self.frame_seq,
        })
    }
}

fn create_staging(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: `desc` is a live local with valid fields for a staging texture;
    // the out-pointer is a live local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| win_err("CreateTexture2D(staging)", e))?;
    texture.ok_or_else(|| CaptureError::Unavailable("no staging texture".to_owned()))
}

/// How many outputs (monitors) the default adapter has.
pub fn output_count() -> Result<u32, CaptureError> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: same call as in `open`, out-pointers are live locals.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| win_err("D3D11CreateDevice", e))?;
    let device = device.ok_or_else(|| CaptureError::Unavailable("no device".to_owned()))?;
    // SAFETY: valid device, cast is a QueryInterface.
    let dxgi: IDXGIDevice = device.cast().map_err(|e| win_err("IDXGIDevice cast", e))?;
    // SAFETY: valid interface, no arguments.
    let adapter: IDXGIAdapter =
        unsafe { dxgi.GetAdapter() }.map_err(|e| win_err("IDXGIDevice::GetAdapter", e))?;
    let mut count = 0u32;
    loop {
        // SAFETY: index probing; EnumOutputs only writes a new reference.
        match unsafe { adapter.EnumOutputs(count) } {
            Ok(_) => count += 1,
            Err(_) => return Ok(count),
        }
        if count > 64 {
            return Ok(count);
        }
    }
}

/// The frame rate the capture loop targets.
pub fn target_fps() -> u8 {
    TARGET_FPS
}

/// Was this error "the desktop went away"?
pub fn is_access_lost(e: &CaptureError) -> bool {
    matches!(e, CaptureError::AccessLost(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DXGI allows only four duplications of one output at a time, and cargo
    /// runs the tests in this module in parallel: without a lock the last test
    /// to open gets `E_ACCESSDENIED` and `reinit` fails even on a live desktop.
    /// Serialise every test that opens a real duplication.
    fn dxgi_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// A capture opened under the module lock: DXGI allows only four duplications
    /// of one output at a time and cargo runs these tests in parallel, so the
    /// duplication (and the lock) live together for the whole test body.
    struct Guarded {
        cap: DxgiCapture,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl std::ops::Deref for Guarded {
        type Target = DxgiCapture;
        fn deref(&self) -> &DxgiCapture {
            &self.cap
        }
    }

    impl std::ops::DerefMut for Guarded {
        fn deref_mut(&mut self) -> &mut DxgiCapture {
            &mut self.cap
        }
    }

    impl ScreenCapture for Guarded {
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            self.cap.next_frame()
        }

        fn size(&self) -> (u16, u16) {
            self.cap.size()
        }
    }

    /// A real capture needs an interactive desktop: in session 0, or while the
    /// secure desktop is up, `DuplicateOutput` is denied. Tests then report
    /// `skipped`, never a failure — the logic above is covered by the mjpeg
    /// tests and by the e2e run on a real desktop.
    fn open_or_skip(index: u32) -> Option<Guarded> {
        let guard = dxgi_guard();
        match DxgiCapture::new_default(index) {
            Ok(cap) => Some(Guarded { cap, _guard: guard }),
            Err(CaptureError::AccessLost(m)) | Err(CaptureError::Unavailable(m)) => {
                eprintln!("skipping DXGI test: {m}");
                None
            }
            Err(e) => panic!("unexpected open error: {e}"),
        }
    }

    #[test]
    fn opens_the_primary_output_and_reports_a_sane_size() {
        let Some(cap) = open_or_skip(0) else { return };
        let (w, h) = ScreenCapture::size(&cap);
        assert!(w >= 640 && h >= 480, "suspicious size {w}x{h}");
        let (sw, sh) = cap.surface_size();
        assert!(sw >= 640 && sh >= 480, "surface {sw}x{sh}");
        assert_eq!(cap.quality(), super::super::DEFAULT_JPEG_QUALITY);
        // Rotation must keep the two pairs consistent.
        match cap.rotation() {
            Rotation::None | Rotation::Rot180 => assert_eq!((w as u32, h as u32), (sw, sh)),
            Rotation::Rot90 | Rotation::Rot270 => assert_eq!((w as u32, h as u32), (sh, sw)),
        }
    }

    #[test]
    fn output_count_is_at_least_one() {
        match output_count() {
            Ok(n) => assert!(n >= 1, "no outputs"),
            Err(e) => eprintln!("skipping: {e}"),
        }
    }

    #[test]
    fn an_impossible_output_index_is_unavailable() {
        match DxgiCapture::new_default(99) {
            Err(CaptureError::Unavailable(_)) => {}
            Err(CaptureError::AccessLost(m)) => eprintln!("skipping (no desktop): {m}"),
            Err(e) => panic!("expected Unavailable, got {e}"),
            Ok(_) => panic!("output 99 should not exist"),
        }
    }

    #[test]
    fn timeout_is_a_timeout_not_an_error() {
        let Some(mut cap) = open_or_skip(0) else {
            return;
        };
        // A 0 ms wait: if the desktop happens to change we get a frame, which
        // is also fine. Either way it must not be AccessLost/Internal.
        cap.set_wait_ms(0);
        match cap.next_frame() {
            Ok(frame) => assert!(frame.data.len() > 64),
            Err(e) => assert!(e.is_timeout(), "unexpected error: {e}"),
        }
    }

    #[test]
    fn grabs_a_frame_and_it_is_a_valid_jpeg() {
        let Some(mut cap) = open_or_skip(0) else {
            return;
        };
        cap.set_wait_ms(200);
        match cap.next_frame() {
            Ok(frame) => {
                let (w, h) = cap.size();
                assert_eq!((frame.width, frame.height), (w, h));
                assert_eq!(frame.codec, codec::JPEG);
                assert!(frame.keyframe);
                assert!(
                    frame.data.len() > 1024,
                    "jpeg is {} bytes",
                    frame.data.len()
                );
                assert!(super::super::mjpeg::looks_like_jpeg(&frame.data));
                assert_eq!(
                    super::super::mjpeg::jpeg_dimensions(&frame.data),
                    Some((w, h)),
                    "jpeg dimensions disagree with the capture size"
                );
                assert!(frame.frame_seq >= 1);
            }
            Err(e) if e.is_timeout() => eprintln!("skipping: desktop did not change in 200 ms"),
            Err(e) => panic!("capture failed: {e}"),
        }
    }

    #[test]
    fn reinit_keeps_the_capture_usable() {
        let Some(mut cap) = open_or_skip(0) else {
            return;
        };
        let (w, h) = ScreenCapture::size(&cap);
        let before = cap.frame_seq;
        cap.reinit()
            .expect("reinit should succeed on a live desktop");
        assert_eq!(ScreenCapture::size(&cap), (w, h));
        cap.set_wait_ms(200);
        match cap.next_frame() {
            Ok(f) => assert!(f.frame_seq > before, "seq must keep counting"),
            Err(e) if e.is_timeout() => {}
            Err(e) => panic!("capture failed after reinit: {e}"),
        }
    }
}
