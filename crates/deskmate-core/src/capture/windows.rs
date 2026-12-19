//! DXGI Desktop Duplication capture (Windows only, F1-9).
//!
//! Pipeline: `D3D11CreateDevice` → `IDXGIOutput::DuplicateOutput` →
//! `AcquireNextFrame` → `ID3D11Texture2D` → `CopyResource` into a CPU-readable
//! staging texture → `Map` → [`pack_bgra`] → [`encode_bgra`] (JPEG).
//!
//! GPU H.264 mode ([`DxgiCapture::set_gpu_h264`], ADR-0010): the desktop
//! texture is copied into a "clean" texture on the GPU, the pointer is drawn
//! over a copy of it (only the small area under the pointer is read back,
//! patched with [`composite_pointer`] and written again), the Video Processor
//! scales it and converts it to NV12, and the hardware encoder takes that
//! texture: no full picture ever reaches the CPU. A rotated display, a
//! missing Video Processor or encoder, or an error mid-session switches to
//! the CPU path, which then hands out packed BGRA for the session's encoder.
//! The encoder is bound to the thread that asks for frames (see
//! [`super::gpu::ThreadBound`]), so the capture itself stays `Send`.
//!
//! Recovery: `DXGI_ERROR_ACCESS_LOST` (desktop switch, UAC/lock screen, display
//! mode change) and `DXGI_ERROR_DEVICE_REMOVED` (GPU reset/driver update) are
//! answered by re-opening the whole duplication once and re-acquiring. If the
//! desktop is still not available (secure desktop up), the error is returned as
//! [`CaptureError::AccessLost`] and the caller retries on its own schedule.
//!
//! Every `unsafe` block carries a `// SAFETY:` note; `AGENTS.md` rule 8 requires
//! one for each, and this module is compiled only under `#[cfg(windows)]`.

use std::collections::VecDeque;
use std::time::Instant;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIAdapter, IDXGIDevice, IDXGIOutput,
    IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use super::gpu::{Nv12Converter, Rotator, ThreadBound, create_bgra_readback, create_bgra_texture};
use super::mjpeg::{Rotation, blit_bgra, encode_bgra, pack_bgra, scale_bgra, scaled_size};
use super::{
    CaptureError, FRAME_WAIT_MS, Frame, RAW_BGRA, ScreenCapture, TARGET_FPS, micros_since,
};
use crate::protocol::msg::codec;
use crate::video::h264::{EncoderConfig, H264Encoder};

/// One pointer shape (cursor image) as DXGI handed it to us (F2-11).
#[derive(Clone)]
struct PointerShape {
    /// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_*` value.
    kind: u32,
    width: u32,
    height: u32,
    /// Bytes per row of `pixels`.
    pitch: u32,
    hotspot: (i32, i32),
    /// `true` when a COLOR shape has no alpha channel (any alpha != 0 wins).
    has_alpha: bool,
    pixels: Vec<u8>,
}

/// An open Desktop Duplication capture on one output (monitor).
pub struct DxgiCapture {
    /// The open duplication. "None" only while "reinit" has released the old
    /// one: DXGI grants a single duplication per output.
    session: Option<Session>,
    staging: Option<ID3D11Texture2D>,
    /// Which output of the adapter to duplicate (0 = primary).
    target: Target,
    /// JPEG quality (0–100).
    quality: u8,
    /// Native output geometry after rotation (what `packed` holds).
    surface_out: (u16, u16),
    /// Streamed geometry after rotation and optional downscale (F2-12).
    out_size: (u16, u16),
    /// Longest edge requested by the viewer; 0 = native.
    target_edge: u16,
    /// Packed BGRA scratch (native size), reused across frames.
    packed: Vec<u8>,
    /// Downscaled BGRA scratch, reused across frames.
    scaled: Vec<u8>,
    /// Latest cursor image, when DXGI gave us one (F2-11).
    pointer: Option<PointerShape>,
    /// Latest cursor position on this display and its visibility.
    pointer_place: PointerPlace,
    /// Monotonic origin for `Frame::ts_us`.
    started: Instant,
    frame_seq: u32,
    /// Set by `reinit`: the next acquisition must encode the desktop even if DXGI
    /// reports "nothing changed" (a fresh duplication of a static desktop).
    force_next: bool,
    /// How long `AcquireNextFrame` waits for a change.
    wait_ms: u32,
    /// Hand out packed BGRA ([`RAW_BGRA`]) instead of JPEG (ADR-0009).
    raw: bool,
    /// GPU H.264 mode (ADR-0010, GPU-3), boxed: rarely used, and it keeps
    /// the capture small.
    gpu: Box<GpuMode>,
    /// Does `staging` hold the latest desktop?
    staging_current: bool,
    /// Does `gpu.clean` hold the latest desktop?
    clean_current: bool,
    /// Set by `copy_and_pack` when the GPU path handled the acquisition.
    via_gpu: bool,
}

/// The GPU H.264 mode state of one [`DxgiCapture`].
#[derive(Default)]
struct GpuMode {
    /// The encoder settings, `None` = off.
    cfg: Option<EncoderConfig>,
    /// The live GPU stage, made on the thread that asks for frames.
    stage: Option<ThreadBound<GpuStage>>,
    /// Why GPU mode is not running although it is wanted (CPU path until
    /// the next `set_gpu_h264`, `set_max_edge` or re-open).
    off: Option<String>,
    /// The latest desktop on the GPU, without the pointer.
    clean: Option<ID3D11Texture2D>,
    /// Access units the encoder handed out beyond the one returned.
    pending: VecDeque<Frame>,
    /// Tests: a pointer drawn instead of the real one.
    #[cfg(test)]
    test_pointer: Option<(PointerShape, (i32, i32))>,
    /// Tests: make the next GPU frame fail.
    #[cfg(test)]
    test_fail: bool,
}

/// Where the cursor is, as far as DXGI has told.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PointerPlace {
    pos: (i32, i32),
    visible: bool,
    seen: bool,
}

impl PointerPlace {
    /// Take over what a frame says about the cursor; true when it changed.
    ///
    /// Without a mouse update the position fields are zero, not the last known
    /// ones: taking them would wipe the cursor off the picture.
    fn note(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
        if info.LastMouseUpdateTime == 0 {
            return false;
        }
        let place = PointerPlace {
            pos: (
                info.PointerPosition.Position.x,
                info.PointerPosition.Position.y,
            ),
            visible: info.PointerPosition.Visible.as_bool(),
            seen: true,
        };
        let changed = place != *self;
        *self = place;
        changed
    }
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

/// GPU H.264 stage (ADR-0010, GPU-3): the pointer patch, the Video Processor
/// and the encoder, all on the device of one [`Session`]. Made and used on
/// one thread ([`ThreadBound`]).
struct GpuStage {
    /// Turns a rotated display's surface upright before anything else
    /// (ADR-0010 Amendment 1); `None` on a display that is not rotated.
    rotator: Option<Rotator>,
    /// Desktop + pointer, the converter's input when the pointer shows.
    work: ID3D11Texture2D,
    /// CPU-readable copy of the area under the pointer, and its size.
    readback: Option<(ID3D11Texture2D, u32, u32)>,
    /// The pointer area as packed BGRA, reused.
    patch: Vec<u8>,
    conv: Nv12Converter,
    enc: H264Encoder,
    /// Streamed size this stage encodes.
    out: (u16, u16),
}

impl GpuStage {
    fn build(
        session: &Session,
        out: (u16, u16),
        cfg: EncoderConfig,
    ) -> Result<GpuStage, CaptureError> {
        let rotator = match session.rotation {
            Rotation::None => None,
            rotation => Some(Rotator::new(&session.device, session.surface, rotation)?),
        };
        // The desktop as the user sees it.
        let (w, h) = session.rotation.apply(session.surface.0, session.surface.1);
        let conv = Nv12Converter::new(
            &session.device,
            (w, h),
            (u32::from(out.0), u32::from(out.1)),
        )?;
        let enc = H264Encoder::with_device(
            EncoderConfig {
                width: u32::from(out.0),
                height: u32::from(out.1),
                ..cfg
            },
            &session.device,
        )
        .map_err(|e| CaptureError::Unavailable(format!("texture encoder: {e}")))?;
        let work = create_bgra_texture(&session.device, w, h)?;
        Ok(GpuStage {
            rotator,
            work,
            readback: None,
            patch: Vec::new(),
            conv,
            enc,
            out,
        })
    }

    /// `work` = `clean` (upright) with the pointer drawn on it, the same way
    /// the CPU path draws it ([`composite_pointer`]) over a copy of only the
    /// area it covers.
    fn draw_pointer(
        &mut self,
        session: &Session,
        clean: &ID3D11Texture2D,
        shape: &PointerShape,
        pos: (i32, i32),
    ) -> Result<(), CaptureError> {
        // `pos` is in desktop coordinates, which are upright.
        let (sw, sh) = session.rotation.apply(session.surface.0, session.surface.1);
        let (sw, sh) = (sw as i32, sh as i32);
        let shape_h = if shape.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
            shape.height / 2
        } else {
            shape.height
        } as i32;
        let left = (pos.0 - shape.hotspot.0).clamp(0, sw);
        let top = (pos.1 - shape.hotspot.1).clamp(0, sh);
        let right = (pos.0 - shape.hotspot.0 + shape.width as i32).clamp(0, sw);
        let bottom = (pos.1 - shape.hotspot.1 + shape_h).clamp(0, sh);
        // SAFETY: same device, same size and format.
        unsafe { session.context.CopyResource(&self.work, clean) };
        if right <= left || bottom <= top {
            return Ok(());
        }
        let (rw, rh) = ((right - left) as u32, (bottom - top) as u32);
        if !matches!(self.readback, Some((_, w, h)) if w >= rw && h >= rh) {
            let (w, h) = (rw.max(64), rh.max(64));
            self.readback = Some((create_bgra_readback(&session.device, w, h)?, w, h));
        }
        let Some((readback, _, _)) = &self.readback else {
            return Err(CaptureError::Internal(
                "pointer readback missing".to_owned(),
            ));
        };
        let area = D3D11_BOX {
            left: left as u32,
            top: top as u32,
            front: 0,
            right: right as u32,
            bottom: bottom as u32,
            back: 1,
        };
        // SAFETY: `area` lies inside `clean` (clamped above) and fits in
        // `readback` at (0, 0); both are BGRA.
        unsafe {
            session
                .context
                .CopySubresourceRegion(readback, 0, 0, 0, 0, clean, 0, Some(&area))
        };
        let row = rw as usize * 4;
        self.patch.resize(row * rh as usize, 0);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `readback` is a staging texture with CPU read access.
        unsafe {
            session
                .context
                .Map(readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|e| CaptureError::Internal(format!("Map(pointer area): {e}")))?;
        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row {
            // SAFETY: mapped above, never used after.
            unsafe { session.context.Unmap(readback, 0) };
            return Err(CaptureError::Internal(format!(
                "pointer area map: RowPitch {pitch} for {row}-byte rows"
            )));
        }
        // SAFETY: after Map, `pData` holds at least `rh` rows `pitch` bytes
        // apart, each with `row` valid bytes, until Unmap; copied out here.
        unsafe {
            let base = mapped.pData as *const u8;
            for y in 0..rh as usize {
                let line = std::slice::from_raw_parts(base.add(y * pitch), row);
                self.patch[y * row..(y + 1) * row].copy_from_slice(line);
            }
            session.context.Unmap(readback, 0);
        }
        composite_pointer(
            &mut self.patch,
            rw as u16,
            rh as u16,
            shape,
            (pos.0 - left, pos.1 - top),
        );
        // SAFETY: `patch` holds `rh` rows of `row` bytes and outlives the
        // call, which copies them into `area` of `work` (inside it).
        unsafe {
            session.context.UpdateSubresource(
                &self.work,
                0,
                Some(&area),
                self.patch.as_ptr().cast(),
                row as u32,
                0,
            )
        };
        Ok(())
    }
}

/// Which display a capture is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// Output number on the default adapter (0 = primary).
    Index(u32),
    /// GDI device name, on whichever adapter owns it.
    Name(String),
}

fn open(target: &Target) -> Result<Session, CaptureError> {
    let named = match target {
        Target::Index(_) => None,
        Target::Name(name) => Some(
            crate::display::find_output(name)
                .ok_or_else(|| CaptureError::Unavailable(format!("no display named {name}")))?,
        ),
    };
    // DuplicateOutput needs a device on the adapter that drives the display;
    // an explicit adapter requires the UNKNOWN driver type.
    let wanted: Option<IDXGIAdapter> = match &named {
        Some((adapter, _)) => Some(
            adapter
                .cast()
                .map_err(|e| win_err("IDXGIAdapter cast", e))?,
        ),
        None => None,
    };
    let driver = if wanted.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];

    // Video support lets the GPU H.264 mode (ADR-0010) use this same device;
    // a driver without it still captures (CPU path), so ask once without.
    let mut created = Err(windows::core::Error::empty());
    for flags in [
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    ] {
        // SAFETY: `D3D11CreateDevice` writes into the two out-pointers we hand
        // it; both are live locals, `levels` outlives the call, and a null
        // adapter means "pick the default". All arguments match the
        // documented signature.
        created = unsafe {
            D3D11CreateDevice(
                wanted.as_ref(),
                driver,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if created.is_ok() {
            break;
        }
    }
    created.map_err(|e| win_err("D3D11CreateDevice", e))?;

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

    let output: IDXGIOutput = match (named, target) {
        (Some((_, output)), _) => output,
        (None, Target::Name(name)) => {
            return Err(CaptureError::Unavailable(format!(
                "no display named {name}"
            )));
        }
        // SAFETY: EnumOutputs takes a plain u32 index and writes a fresh reference.
        // DXGI_ERROR_NOT_FOUND here means "that monitor does not exist".
        (None, Target::Index(output_index)) => unsafe { adapter.EnumOutputs(*output_index) }
            .map_err(|e| {
                if e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_NOT_FOUND {
                    CaptureError::Unavailable(format!("no display output #{output_index}"))
                } else {
                    win_err("EnumOutputs", e)
                }
            })?,
    };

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

    // The duplicated surface is in the panel's native orientation, but the mode
    // descriptor gives the size of the desktop, after rotation. Copying into a
    // staging texture of the wrong shape fails silently (a black picture).
    // SAFETY: `GetDesc` fills a Copy struct by value.
    let desc = unsafe { duplication.GetDesc() };
    let rotation = rotation_from(desc.Rotation);
    let surface = rotation.apply(desc.ModeDesc.Width, desc.ModeDesc.Height);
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
        rotation,
    })
}

impl DxgiCapture {
    /// Open a Desktop Duplication capture on `output_index` (0 = primary) with
    /// the given JPEG `quality` (see [`super::DEFAULT_JPEG_QUALITY`]).
    pub fn new(output_index: u32, quality: u8) -> Result<DxgiCapture, CaptureError> {
        DxgiCapture::with_target(Target::Index(output_index), quality)
    }

    /// Open the display with this GDI device name (see [`crate::display`]), or
    /// the primary one for `None`, with the default quality.
    pub fn new_display(name: Option<&str>) -> Result<DxgiCapture, CaptureError> {
        let target = match name {
            Some(name) => Target::Name(name.to_owned()),
            None => Target::Index(0),
        };
        DxgiCapture::with_target(target, super::DEFAULT_JPEG_QUALITY)
    }

    fn with_target(target: Target, quality: u8) -> Result<DxgiCapture, CaptureError> {
        let session = open(&target)?;
        let out = session.rotation.apply(session.surface.0, session.surface.1);
        let surface_out = (
            out.0.min(u16::MAX as u32) as u16,
            out.1.min(u16::MAX as u32) as u16,
        );
        Ok(DxgiCapture {
            session: Some(session),
            staging: None,
            target,
            quality,
            surface_out,
            out_size: surface_out,
            target_edge: 0,
            packed: Vec::new(),
            scaled: Vec::new(),
            pointer: None,
            pointer_place: PointerPlace::default(),
            started: Instant::now(),
            frame_seq: 0,
            wait_ms: FRAME_WAIT_MS,
            force_next: false,
            raw: false,
            gpu: Box::default(),
            staging_current: false,
            clean_current: false,
            via_gpu: false,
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

    /// Hand out packed BGRA frames ([`RAW_BGRA`]) instead of JPEG from the
    /// next frame on, for the H.264 encoder of the session (ADR-0009).
    pub fn set_raw(&mut self, raw: bool) {
        self.raw = raw;
    }

    /// Limit the streamed frame to a longest edge in pixels (0 = native).
    ///
    /// The capture keeps reading the native surface; only the encoded frame is
    /// downscaled (bilinear) — enough to lift a 2560×1440 stream from ~8 fps to
    /// 20+ fps on a phone link (F2-12).
    pub fn set_max_edge(&mut self, max_edge: u16) {
        self.target_edge = max_edge;
        self.out_size = scaled_size(self.surface_out, max_edge);
        // A new size may suit the GPU path where the old one did not; the
        // stage itself is rebuilt for the new size on the next frame.
        self.gpu.off = None;
    }

    /// GPU H.264 mode (ADR-0010): `Some(cfg)` makes the capture encode on
    /// the GPU and hand out H.264 access units (`codec = 0`) at the streamed
    /// size, with `cfg`'s rates (its width and height are ignored). A rotated
    /// display is turned upright on the GPU first. Whenever that is not
    /// possible — no Video Processor (or one that cannot rotate), no
    /// texture-input encoder on the display's adapter, an error mid-session —
    /// it hands out packed BGRA ([`RAW_BGRA`]) instead, for the session's CPU
    /// encoder, and logs why. `None` = off (JPEG or BGRA as [`Self::set_raw`]
    /// says). The first frame after switching on, after a size change or a
    /// re-open is an IDR.
    pub fn set_gpu_h264(&mut self, cfg: Option<EncoderConfig>) {
        self.gpu.cfg = cfg;
        self.gpu.stage = None;
        self.gpu.off = None;
        self.gpu.pending.clear();
    }

    /// Is the GPU path producing the frames right now? `false` before the
    /// first frame and while GPU mode falls back to BGRA.
    pub fn gpu_h264_active(&self) -> bool {
        self.gpu.cfg.is_some() && self.gpu.off.is_none() && self.gpu.stage.is_some()
    }

    /// GPU mode: the next frame is an IDR. No effect otherwise.
    pub fn force_keyframe(&mut self) {
        if let Some(stage) = self.gpu.stage.as_mut().and_then(ThreadBound::get_mut) {
            stage.enc.force_keyframe();
        }
    }

    /// GPU mode: change the encoder's bitrate without an IDR (kept for the
    /// next stage when none is running).
    pub fn set_gpu_bitrate_kbps(&mut self, kbps: u32) {
        if let Some(cfg) = self.gpu.cfg.as_mut() {
            cfg.bitrate_kbps = kbps.max(1);
        }
        if let Some(stage) = self.gpu.stage.as_mut().and_then(ThreadBound::get_mut)
            && let Err(e) = stage.enc.set_bitrate_kbps(kbps)
        {
            log::debug!("capture: GPU encoder kept its bitrate: {e}");
        }
    }

    /// Longest edge currently requested (0 = native).
    pub fn max_edge(&self) -> u16 {
        self.target_edge
    }

    /// Size of the frames actually encoded (after scale).
    pub fn streamed_size(&self) -> (u16, u16) {
        self.out_size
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
        self.gpu.stage = None;
        self.gpu.clean = None;
        self.gpu.off = None;
        self.staging_current = false;
        self.clean_current = false;
        self.gpu.pending.clear();
        let session = open(&self.target)?;
        let out = session.rotation.apply(session.surface.0, session.surface.1);
        self.surface_out = (
            out.0.min(u16::MAX as u32) as u16,
            out.1.min(u16::MAX as u32) as u16,
        );
        self.out_size = scaled_size(self.surface_out, self.target_edge);
        self.session = Some(session);
        self.force_next = true;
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

    fn set_max_edge(&mut self, max_edge: u16) {
        DxgiCapture::set_max_edge(self, max_edge);
    }
}

/// One picture around every display (ADR-0008): one sub-capture per real
/// display, composed at their places on the virtual desktop, then scaled
/// and encoded once. Displays are given as `(GDI device name, area)` in
/// `display::list()` order; the union rectangle comes from
/// `display::union_area`.
pub struct DxgiAll {
    /// One duplication per real display, native size, packed pixels kept.
    parts: Vec<DxgiCapture>,
    /// Places of the parts inside the union (pixels from its top-left).
    offsets: Vec<(i32, i32)>,
    /// Union size in native pixels.
    native: (u16, u16),
    /// Streamed size after the longest-edge limit.
    out_size: (u16, u16),
    /// Longest edge requested by the viewer; 0 = native.
    target_edge: u16,
    /// JPEG quality (0–100).
    quality: u8,
    /// Composed BGRA at native size, reused across frames.
    composed: Vec<u8>,
    /// Downscaled BGRA scratch, reused across frames.
    scaled: Vec<u8>,
    /// Monotonic origin for `Frame::ts_us`.
    started: Instant,
    /// Frames handed out so far; 0 also means "nothing composed yet".
    frame_seq: u32,
    /// The frame counter clock, shared with the parts.
    wait_ms: u32,
    /// Hand out packed BGRA ([`RAW_BGRA`]) instead of JPEG (ADR-0009).
    raw: bool,
}

impl DxgiAll {
    /// Open one duplication per `(name, area)` display. The areas describe
    /// where each display sits on the virtual desktop; their union is the
    /// picture size. Fails when there are no displays or any part cannot
    /// be opened.
    pub fn open(displays: &[(String, crate::display::Rect)]) -> Result<DxgiAll, CaptureError> {
        if displays.is_empty() {
            return Err(CaptureError::Unavailable(
                "no displays to capture".to_owned(),
            ));
        }
        let union = {
            let all: Vec<crate::display::Display> = displays
                .iter()
                .map(|(name, area)| crate::display::Display {
                    name: name.clone(),
                    area: *area,
                    primary: false,
                })
                .collect();
            crate::display::union_area(&all)
        };
        if union.w <= 0 || union.h <= 0 {
            return Err(CaptureError::Unavailable(
                "display union is empty".to_owned(),
            ));
        }
        let mut parts = Vec::with_capacity(displays.len());
        for (name, _) in displays {
            let mut cap = DxgiCapture::new_display(Some(name))?;
            cap.set_wait_ms(0);
            parts.push(cap);
        }
        let offsets: Vec<(i32, i32)> = displays
            .iter()
            .map(|(_, area)| (area.x - union.x, area.y - union.y))
            .collect();
        let native = (
            union.w.min(i32::from(u16::MAX)) as u16,
            union.h.min(i32::from(u16::MAX)) as u16,
        );
        Ok(DxgiAll {
            parts,
            offsets,
            native,
            out_size: native,
            target_edge: 0,
            quality: super::DEFAULT_JPEG_QUALITY,
            composed: Vec::new(),
            scaled: Vec::new(),
            started: Instant::now(),
            frame_seq: 0,
            wait_ms: FRAME_WAIT_MS,
            raw: false,
        })
    }

    /// Native union size (before scaling).
    pub fn native_size(&self) -> (u16, u16) {
        self.native
    }

    /// Current JPEG quality.
    pub fn quality(&self) -> u8 {
        self.quality
    }

    /// Change the JPEG quality for the following frames.
    pub fn set_quality(&mut self, quality: u8) {
        self.quality = quality;
    }

    /// Hand out packed BGRA frames ([`RAW_BGRA`]) instead of JPEG from the
    /// next frame on (ADR-0009). The parts keep their own setting: they only
    /// feed the composition.
    pub fn set_raw(&mut self, raw: bool) {
        self.raw = raw;
    }

    /// Longest edge currently requested (0 = native).
    pub fn max_edge(&self) -> u16 {
        self.target_edge
    }

    /// Override the wait budget for the first part queried per frame.
    pub fn set_wait_ms(&mut self, wait_ms: u32) {
        self.wait_ms = wait_ms;
    }

    /// Has a picture been composed yet?
    pub fn has_frame(&self) -> bool {
        self.frame_seq > 0
    }

    fn encode_composed(&mut self) -> Result<Frame, CaptureError> {
        let (ow, oh) = self.out_size;
        let (data, codec) = picture(
            &self.composed,
            self.native,
            self.out_size,
            &mut self.scaled,
            self.quality,
            self.raw,
        )?;
        self.frame_seq = self.frame_seq.wrapping_add(1);
        Ok(Frame {
            data,
            width: ow,
            height: oh,
            ts_us: micros_since(self.started),
            codec,
            keyframe: true,
            frame_seq: self.frame_seq,
        })
    }
}

impl ScreenCapture for DxgiAll {
    fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        // Poll every part without waiting, then once more with the budget
        // on the first part if nothing changed (a change on any display
        // yields a frame). Parts keep their last packed picture, so a
        // change on one display re-composes the whole union correctly.
        let mut changed = false;
        for part in &mut self.parts {
            match part.refresh_bgra(0) {
                Ok(true) => changed = true,
                Ok(false) => {}
                Err(e) => return Err(e),
            }
        }
        if !changed && !self.parts.iter().all(|p| p.has_frame()) {
            // Nothing from some display yet: wait briefly on the first part
            // that has never reported, so the first frame is whole.
            let missing = self.parts.iter().position(|p| !p.has_frame());
            if let Some(i) = missing {
                match self.parts[i].refresh_bgra(self.wait_ms) {
                    Ok(true) => changed = true,
                    Ok(false) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        if !changed && self.frame_seq > 0 {
            return Err(CaptureError::Timeout);
        }
        if !changed && !self.parts.iter().all(|p| p.has_frame()) {
            // Still nothing from some display (static desktop hesitating):
            // keep polling rather than encoding a half-black union.
            return Err(CaptureError::Timeout);
        }
        // Compose: black, then each display at its place.
        let (nw, nh) = self.native;
        self.composed.clear();
        self.composed.resize(nw as usize * nh as usize * 4, 0);
        for (part, &(ox, oy)) in self.parts.iter().zip(&self.offsets) {
            if part.packed.is_empty() {
                continue;
            }
            let (tw, th) = part.native_size();
            blit_bgra(&mut self.composed, nw, nh, &part.packed, tw, th, ox, oy);
        }
        self.encode_composed()
    }

    fn size(&self) -> (u16, u16) {
        self.out_size
    }

    fn set_max_edge(&mut self, max_edge: u16) {
        self.target_edge = max_edge;
        self.out_size = scaled_size(self.native, max_edge);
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

    /// Acquire one frame on `session` (waiting up to `wait_ms`) and leave the
    /// native BGRA pixels in `packed`. `Ok(false)` when nothing changed.
    fn grab_with_bgra(&mut self, session: &Session, wait_ms: u32) -> Result<bool, CaptureError> {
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
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                return Err(CaptureError::AccessLost(e.to_string()));
            }
            Err(e) if e.code() == DXGI_ERROR_DEVICE_REMOVED => {
                return Err(CaptureError::AccessLost(format!("device removed: {e}")));
            }
            Err(e) => return Err(win_err("AcquireNextFrame", e)),
        }

        // From here on the frame is acquired: every path must ReleaseFrame.
        let outcome = self.copy_and_pack(session, &info, resource);
        // SAFETY: matches the successful AcquireNextFrame above.
        if let Err(e) = unsafe { session.duplication.ReleaseFrame() } {
            log::debug!("ReleaseFrame failed: {e}");
        }
        outcome
    }

    fn grab_with(&mut self, session: &Session, wait_ms: u32) -> Result<Frame, CaptureError> {
        if let Some(frame) = self.gpu.pending.pop_front() {
            return Ok(frame);
        }
        self.via_gpu = false;
        if !self.grab_with_bgra(session, wait_ms)? {
            return Err(CaptureError::Timeout);
        }
        if self.via_gpu {
            // The encoder may hold a picture back: nothing new yet.
            return self.gpu.pending.pop_front().ok_or(CaptureError::Timeout);
        }
        self.encode_current()
    }

    /// GPU mode is wanted and has not given up for this geometry.
    fn gpu_wanted(&self) -> bool {
        self.gpu.cfg.is_some() && self.gpu.off.is_none()
    }

    /// The GPU path for one acquisition: `desktop` (when the desktop
    /// changed) → `gpu.clean` → pointer → NV12 → H.264 into `pending`.
    fn gpu_frame(
        &mut self,
        session: &Session,
        desktop: Option<&ID3D11Texture2D>,
    ) -> Result<(), CaptureError> {
        #[cfg(test)]
        if std::mem::take(&mut self.gpu.test_fail) {
            return Err(CaptureError::Internal(
                "forced GPU failure (test)".to_owned(),
            ));
        }
        let cfg = self
            .gpu
            .cfg
            .ok_or_else(|| CaptureError::Internal("GPU mode is off".to_owned()))?;
        // A stage for this thread and this size.
        let usable = match self.gpu.stage.as_mut().map(ThreadBound::get_mut) {
            Some(Some(stage)) => stage.out == self.out_size,
            Some(None) => {
                log::debug!("capture: frames now come from another thread; new GPU stage");
                false
            }
            None => false,
        };
        if !usable {
            self.gpu.stage = None;
            let stage = GpuStage::build(session, self.out_size, cfg)?;
            log::info!(
                "capture: GPU H.264 at {}x{} on \"{}\"",
                self.out_size.0,
                self.out_size.1,
                stage.enc.name()
            );
            self.gpu.stage = Some(ThreadBound::new(stage));
        }

        // The clean desktop: this acquisition's, or the latest one kept.
        if self.gpu.clean.is_none() {
            self.gpu.clean = Some(create_bgra_texture(
                &session.device,
                session.surface.0,
                session.surface.1,
            )?);
            self.clean_current = false;
        }
        let clean = self
            .gpu
            .clean
            .clone()
            .ok_or_else(|| CaptureError::Internal("clean desktop missing".to_owned()))?;
        match desktop {
            Some(desktop) => {
                // SAFETY: same device, same size and format (the duplicated
                // surface), both live.
                unsafe { session.context.CopyResource(&clean, desktop) };
                self.clean_current = true;
                self.staging_current = false;
            }
            None if !self.clean_current => match (&self.staging, self.staging_current) {
                (Some(staging), true) => {
                    // SAFETY: as above; a staging texture may be a copy source.
                    unsafe { session.context.CopyResource(&clean, staging) };
                    self.clean_current = true;
                }
                // No desktop picture yet: nothing to show.
                _ => return Ok(()),
            },
            None => {}
        }

        let pointer = if self.pointer_place.visible {
            self.pointer.clone().map(|s| (s, self.pointer_place.pos))
        } else {
            None
        };
        let ts = micros_since(self.started);
        let stage = self
            .gpu
            .stage
            .as_mut()
            .and_then(ThreadBound::get_mut)
            .ok_or_else(|| CaptureError::Internal("GPU stage missing".to_owned()))?;
        let clean = match &mut stage.rotator {
            Some(rotator) => rotator.rotate(&clean)?.clone(),
            None => clean,
        };
        let source = match &pointer {
            Some((shape, pos)) => {
                stage.draw_pointer(session, &clean, shape, *pos)?;
                stage.work.clone()
            }
            None => clean,
        };
        let nv12 = stage.conv.convert(&source)?.clone();
        let units = stage
            .enc
            .encode_texture(&nv12, ts)
            .map_err(|e| CaptureError::Internal(format!("GPU encode: {e}")))?;
        let (w, h) = stage.out;
        for unit in units {
            self.frame_seq = self.frame_seq.wrapping_add(1);
            self.gpu.pending.push_back(Frame {
                data: unit.data,
                width: w,
                height: h,
                ts_us: unit.ts_us,
                codec: codec::H264,
                keyframe: unit.keyframe,
                frame_seq: self.frame_seq,
            });
        }
        Ok(())
    }

    fn copy_and_pack(
        &mut self,
        session: &Session,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
    ) -> Result<bool, CaptureError> {
        let first = !self.staging_current && !self.clean_current;
        let desktop_changed =
            info.LastPresentTime != 0 || info.AccumulatedFrames != 0 || first || self.force_next;

        // Pointer state (cursor shape + position) rides on any acquisition:
        // DXGI reports a cursor-only move as a frame with no new desktop image.
        let mut pointer_dirty = false;
        if info.PointerShapeBufferSize != 0
            && let Some(shape) =
                read_pointer_shape(&session.duplication, info.PointerShapeBufferSize)
        {
            self.pointer = Some(shape);
            pointer_dirty = true;
        }
        pointer_dirty |= self.pointer_place.note(info);

        if !desktop_changed && !pointer_dirty {
            return Ok(false);
        }

        #[cfg(test)]
        if let Some((shape, pos)) = self.gpu.test_pointer.clone() {
            self.pointer = Some(shape);
            self.pointer_place = PointerPlace {
                pos,
                visible: true,
                seen: true,
            };
        }

        let desktop: Option<ID3D11Texture2D> = if desktop_changed {
            let Some(resource) = resource else {
                return if first || self.force_next {
                    Ok(false)
                } else {
                    Err(CaptureError::Internal(
                        "AcquireNextFrame succeeded without a resource".to_owned(),
                    ))
                };
            };
            // SAFETY: the duplication always hands back a texture2d-backed resource.
            Some(
                resource
                    .cast()
                    .map_err(|e| win_err("IDXGIResource -> ID3D11Texture2D", e))?,
            )
        } else {
            None
        };

        if self.gpu_wanted() {
            match self.gpu_frame(session, desktop.as_ref()) {
                Ok(()) => {
                    self.force_next = false;
                    self.via_gpu = true;
                    return Ok(true);
                }
                Err(e) => {
                    // ADR-0010: any trouble → the CPU path, BGRA for the
                    // session's own encoder, until something changes.
                    log::warn!("capture: GPU H.264 unavailable, using the CPU path: {e}");
                    self.gpu.off = Some(e.to_string());
                    self.gpu.stage = None;
                    self.gpu.pending.clear();
                }
            }
        }

        self.ensure_staging(session)?;
        let staging = self
            .staging
            .clone()
            .ok_or_else(|| CaptureError::Internal("staging texture missing".to_owned()))?;
        match &desktop {
            Some(texture) => {
                // SAFETY: valid source and destination, both live, same size/format.
                unsafe { session.context.CopyResource(&staging, texture) };
                self.staging_current = true;
                self.clean_current = false;
                self.force_next = false;
            }
            None if !self.staging_current => match (&self.gpu.clean, self.clean_current) {
                // The latest desktop went to the GPU path: take it from there.
                (Some(clean), true) => {
                    // SAFETY: same device, size and format.
                    unsafe { session.context.CopyResource(&staging, clean) };
                    self.staging_current = true;
                }
                _ => return Ok(false),
            },
            None => {}
        }

        // Pack the staging texture (the fresh desktop, or the one already
        // copied for a cursor-only move) into the native-size BGRA buffer.
        self.pack_staging(session)?;

        // Position and shape are in desktop orientation, like `packed`.
        if self.pointer_place.visible
            && let Some(shape) = &self.pointer
        {
            composite_pointer(
                &mut self.packed,
                self.surface_out.0,
                self.surface_out.1,
                shape,
                self.pointer_place.pos,
            );
        }

        Ok(true)
    }

    /// Wait up to `wait_ms` for a change on this display and refresh `packed`
    /// without encoding a JPEG (`Ok(true)` = the picture changed, `Ok(false)`
    /// = timeout). Used by [`DxgiAll`], which encodes the combined picture.
    fn refresh_bgra(&mut self, wait_ms: u32) -> Result<bool, CaptureError> {
        match self.grab_bgra(wait_ms) {
            Ok(changed) => Ok(changed),
            Err(CaptureError::AccessLost(_)) => {
                self.reinit()?;
                self.grab_bgra(wait_ms)
            }
            Err(e) => Err(e),
        }
    }

    fn grab_bgra(&mut self, wait_ms: u32) -> Result<bool, CaptureError> {
        let Some(session) = self.session.take() else {
            return Err(CaptureError::AccessLost("capture is not open".to_owned()));
        };
        let outcome = self.grab_with_bgra(&session, wait_ms);
        self.session = Some(session);
        outcome
    }

    /// Native output size after rotation (what `packed` holds).
    fn native_size(&self) -> (u16, u16) {
        self.surface_out
    }

    /// Has a picture been packed yet?
    fn has_frame(&self) -> bool {
        !self.packed.is_empty()
    }

    fn ensure_staging(&mut self, session: &Session) -> Result<(), CaptureError> {
        if self.staging.is_none() {
            self.staging = Some(create_staging(
                &session.device,
                session.surface.0,
                session.surface.1,
            )?);
        }
        Ok(())
    }

    /// Map the staging texture (CPU-readable) and pack it into `self.packed`.
    fn pack_staging(&mut self, session: &Session) -> Result<(), CaptureError> {
        self.ensure_staging(session)?;
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| CaptureError::Internal("staging texture missing".to_owned()))?;
        let dst: ID3D11Resource = staging
            .cast()
            .map_err(|e| win_err("staging -> ID3D11Resource", e))?;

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
        copy_result
    }

    /// Encode `self.packed` at the streamed size (scaled when a max edge is set).
    fn encode_current(&mut self) -> Result<Frame, CaptureError> {
        let (ow, oh) = self.out_size;
        let (data, codec) = picture(
            &self.packed,
            self.surface_out,
            self.out_size,
            &mut self.scaled,
            self.quality,
            // GPU mode falling back hands BGRA to the session's CPU encoder.
            self.raw || self.gpu.cfg.is_some(),
        )?;

        self.frame_seq = self.frame_seq.wrapping_add(1);
        Ok(Frame {
            data,
            width: ow,
            height: oh,
            ts_us: micros_since(self.started),
            codec,
            keyframe: true,
            frame_seq: self.frame_seq,
        })
    }
}

/// The streamed picture of `src` (`native` size, packed BGRA) at `out` size:
/// JPEG, or packed BGRA ([`RAW_BGRA`]) when `raw`. Returns the bytes and the
/// codec value for [`Frame::codec`].
fn picture(
    src: &[u8],
    native: (u16, u16),
    out: (u16, u16),
    scaled: &mut Vec<u8>,
    quality: u8,
    raw: bool,
) -> Result<(Vec<u8>, u8), CaptureError> {
    let pixels: &[u8] = if out == native {
        src
    } else {
        scale_bgra(src, native.0, native.1, out.0, out.1, scaled);
        scaled
    };
    if raw {
        Ok((pixels.to_vec(), RAW_BGRA))
    } else {
        Ok((encode_bgra(pixels, out.0, out.1, quality)?, codec::JPEG))
    }
}

/// Grab the latest pointer shape (cursor image) from DXGI (F2-11).
fn read_pointer_shape(dup: &IDXGIOutputDuplication, buffer_size: u32) -> Option<PointerShape> {
    let mut buf = vec![0u8; buffer_size as usize];
    let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
    let mut required: u32 = 0;
    // SAFETY: `buf` is writable for `buffer_size` bytes; both out-pointers are
    // live locals.
    let ok = unsafe {
        dup.GetFramePointerShape(
            buffer_size,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            &mut required,
            &mut info,
        )
    }
    .is_ok();
    if !ok || info.Width == 0 || info.Height == 0 {
        return None;
    }
    let len = (required.min(buffer_size) as usize).min(buf.len());
    buf.truncate(len);
    let has_alpha = info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32
        && buf.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    Some(PointerShape {
        kind: info.Type,
        width: info.Width,
        height: info.Height,
        pitch: info.Pitch,
        hotspot: (info.HotSpot.x, info.HotSpot.y),
        has_alpha,
        pixels: buf,
    })
}

/// Draw the pointer shape over packed BGRA pixels; `pos` is the hotspot in
/// desktop coordinates.
fn composite_pointer(
    base: &mut [u8],
    width: u16,
    height: u16,
    shape: &PointerShape,
    pos: (i32, i32),
) {
    let (w, h) = (i32::from(width), i32::from(height));
    let pitch = shape.pitch as usize;
    if pitch == 0 {
        return;
    }
    let ox = pos.0 - shape.hotspot.0;
    let oy = pos.1 - shape.hotspot.1;
    match shape.kind {
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 => {
            // AND-mask rows first, then XOR-mask rows; every row starts on a
            // `pitch` boundary and holds `width` bits, most significant first.
            let rows = shape.height as usize / 2;
            for sy in 0..rows {
                let dy = oy + sy as i32;
                if dy < 0 || dy >= h {
                    continue;
                }
                let and_row = sy * pitch;
                let xor_row = (rows + sy) * pitch;
                for sx in 0..shape.width as usize {
                    let dx = ox + sx as i32;
                    if dx < 0 || dx >= w {
                        continue;
                    }
                    let byte = sx / 8;
                    let bit = 0x80u8 >> (sx % 8);
                    let and = shape
                        .pixels
                        .get(and_row + byte)
                        .is_some_and(|b| b & bit != 0);
                    let xor = shape
                        .pixels
                        .get(xor_row + byte)
                        .is_some_and(|b| b & bit != 0);
                    let o = (dy as usize * width as usize + dx as usize) * 4;
                    let px = &mut base[o..o + 4];
                    if and {
                        if xor {
                            px[0] = !px[0];
                            px[1] = !px[1];
                            px[2] = !px[2];
                        }
                    } else if xor {
                        px[0] = 255;
                        px[1] = 255;
                        px[2] = 255;
                    } else {
                        px[0] = 0;
                        px[1] = 0;
                        px[2] = 0;
                    }
                    px[3] = 255;
                }
            }
        }
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 => {
            for sy in 0..shape.height as i32 {
                let dy = oy + sy;
                if dy < 0 || dy >= h {
                    continue;
                }
                for sx in 0..shape.width as i32 {
                    let dx = ox + sx;
                    if dx < 0 || dx >= w {
                        continue;
                    }
                    let p = sy as usize * pitch + sx as usize * 4;
                    let Some(src) = shape.pixels.get(p..p + 4) else {
                        continue;
                    };
                    let o = (dy as usize * width as usize + dx as usize) * 4;
                    let px = &mut base[o..o + 4];
                    match src[3] {
                        0 => {
                            px[0] = src[0];
                            px[1] = src[1];
                            px[2] = src[2];
                            px[3] = 255;
                        }
                        255 => {
                            px[0] = !px[0];
                            px[1] = !px[1];
                            px[2] = !px[2];
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {
            // COLOR: 32bpp BGRA, alpha-blended. A shape whose alpha byte is 0
            // everywhere (no alpha channel) is painted fully opaque.
            for sy in 0..shape.height as i32 {
                let dy = oy + sy;
                if dy < 0 || dy >= h {
                    continue;
                }
                for sx in 0..shape.width as i32 {
                    let dx = ox + sx;
                    if dx < 0 || dx >= w {
                        continue;
                    }
                    let p = sy as usize * pitch + sx as usize * 4;
                    let Some(src) = shape.pixels.get(p..p + 4) else {
                        continue;
                    };
                    let a = if shape.has_alpha {
                        u32::from(src[3])
                    } else {
                        255
                    };
                    if a == 0 {
                        continue;
                    }
                    let o = (dy as usize * width as usize + dx as usize) * 4;
                    let px = &mut base[o..o + 4];
                    for c in 0..3 {
                        px[c] =
                            ((u32::from(src[c]) * a + u32::from(px[c]) * (255 - a)) / 255) as u8;
                    }
                    px[3] = 255;
                }
            }
        }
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
    fn a_frame_without_a_mouse_update_keeps_the_cursor_where_it_was() {
        let mut moved = DXGI_OUTDUPL_FRAME_INFO {
            LastMouseUpdateTime: 1,
            ..Default::default()
        };
        moved.PointerPosition.Position.x = 781;
        moved.PointerPosition.Position.y = 360;
        moved.PointerPosition.Visible = true.into();

        let mut place = PointerPlace::default();
        assert!(place.note(&moved));
        assert!(!place.note(&moved), "same place, nothing new");
        assert!(!place.note(&DXGI_OUTDUPL_FRAME_INFO::default()));
        assert_eq!((place.pos, place.visible), ((781, 360), true));
    }

    /// Covers rotated displays when the machine has one: a surface size that does
    /// not match the texture makes the copy fail silently (a black picture).
    #[test]
    fn every_display_streams_its_desktop_size_from_a_matching_surface() {
        let _guard = dxgi_guard();
        for display in crate::display::list() {
            let Ok(mut cap) = DxgiCapture::new_display(Some(&display.name)) else {
                eprintln!("skipping {} (not capturable here)", display.name);
                continue;
            };
            let (w, h) = ScreenCapture::size(&cap);
            assert_eq!(
                (i32::from(w), i32::from(h)),
                (display.area.w, display.area.h)
            );

            let session = cap.session.take().unwrap();
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            // SAFETY: both out-pointers are live locals.
            let got = unsafe {
                session
                    .duplication
                    .AcquireNextFrame(500, &mut info, &mut resource)
            };
            let Some(resource) = got.ok().and(resource) else {
                eprintln!("skipping {} (no frame)", display.name);
                continue;
            };
            let texture: ID3D11Texture2D = resource.cast().unwrap();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: the out-pointer is a live local.
            unsafe { texture.GetDesc(&mut desc) };
            assert_eq!((desc.Width, desc.Height), session.surface, "{display:?}");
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
    fn picture_is_raw_bgra_or_jpeg_at_the_streamed_size() {
        let native = (8u16, 4u16);
        let src: Vec<u8> = (0..8 * 4 * 4).map(|i| (i * 7) as u8).collect();
        let mut scaled = Vec::new();

        let (data, c) = picture(&src, native, native, &mut scaled, 70, true).unwrap();
        assert_eq!(c, RAW_BGRA);
        assert_eq!(data, src, "raw at native size is the packed picture");

        let (data, c) = picture(&src, native, (4, 2), &mut scaled, 70, true).unwrap();
        assert_eq!(c, RAW_BGRA);
        assert_eq!(data.len(), 4 * 2 * 4, "raw is scaled to the streamed size");

        let (data, c) = picture(&src, native, (4, 2), &mut scaled, 70, false).unwrap();
        assert_eq!(c, codec::JPEG);
        assert!(super::super::mjpeg::looks_like_jpeg(&data));
        assert_eq!(super::super::mjpeg::jpeg_dimensions(&data), Some((4, 2)));
    }

    #[test]
    fn raw_mode_hands_out_packed_bgra() {
        let Some(mut cap) = open_or_skip(0) else {
            return;
        };
        cap.set_wait_ms(200);
        cap.set_raw(true);
        match cap.next_frame() {
            Ok(frame) => {
                let (w, h) = cap.size();
                assert_eq!((frame.width, frame.height), (w, h));
                assert_eq!(frame.codec, RAW_BGRA);
                assert_eq!(frame.data.len(), usize::from(w) * usize::from(h) * 4);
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

    #[test]
    fn scaled_size_keeps_the_aspect_and_evens_out() {
        assert_eq!(scaled_size((2560, 1440), 0), (2560, 1440));
        assert_eq!(scaled_size((2560, 1440), 4000), (2560, 1440));
        assert_eq!(scaled_size((2560, 1440), 1280), (1280, 720));
        assert_eq!(scaled_size((2560, 1440), 854), (854, 480));
        // Portrait display scales the other way round.
        assert_eq!(scaled_size((1440, 2560), 720), (404, 720));
        // Odd results are rounded down to even dimensions.
        assert_eq!(scaled_size((2560, 1440), 1279), (1278, 718));
    }

    /// COLOR pointer: one pixel of a 2×2 shape with a semi-transparent alpha
    /// blends over the desktop; a fully transparent pixel leaves it untouched.
    #[test]
    fn composite_pointer_blends_a_color_shape() {
        let mut base = vec![0u8; 4 * 4 * 4]; // 4×4 black
        let shape = PointerShape {
            kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            width: 2,
            height: 2,
            pitch: 8,
            hotspot: (0, 0),
            has_alpha: true,
            pixels: vec![
                255, 0, 0, 255, // row 0 px 0: opaque blue
                0, 0, 0, 0, // row 0 px 1: fully transparent
                0, 0, 0, 128, // row 1 px 0: half transparent
                0, 0, 0, 0,
            ],
        };
        composite_pointer(&mut base, 4, 4, &shape, (1, 1));
        let px = |b: &[u8], x: usize, y: usize| {
            let o = (y * 4 + x) * 4;
            [b[o], b[o + 1], b[o + 2], b[o + 3]]
        };
        assert_eq!(px(&base, 1, 1), [255, 0, 0, 255], "opaque blue pixel");
        assert_eq!(px(&base, 2, 1), [0, 0, 0, 0], "transparent leaves black");
        assert_eq!(px(&base, 1, 2), [0, 0, 0, 255], "128 alpha over black");
        assert_eq!(px(&base, 0, 0), [0, 0, 0, 0], "outside the shape untouched");
    }

    /// MONOCHROME pointer: AND=0/XOR=1 paints white, AND=0/XOR=0 black,
    /// AND=1/XOR=0 leaves the desktop pixel alone.
    #[test]
    fn composite_pointer_draws_a_monochrome_shape() {
        let mut base = vec![10u8; 3 * 2 * 4]; // 3×2 dark grey (BGRA 10)
        let shape = PointerShape {
            kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            width: 8,
            height: 2, // 1 row of AND + 1 row of XOR
            pitch: 1,
            hotspot: (0, 0),
            has_alpha: false,
            pixels: vec![0x80, 0x20],
        };
        composite_pointer(&mut base, 3, 2, &shape, (0, 0));
        assert_eq!(&base[0..3], &[10, 10, 10], "AND=1 XOR=0 keeps desktop");
        assert_eq!(&base[4..7], &[0, 0, 0], "AND=0 XOR=0 paints black");
        assert_eq!(&base[8..11], &[255, 255, 255], "AND=0 XOR=1 paints white");
    }

    // ---- GPU H.264 mode (ADR-0010, GPU-3) ----

    /// The first frame of a fresh capture; `None` (test skipped) when the
    /// desktop gives none within a second.
    fn first_frame(cap: &mut DxgiCapture) -> Option<Frame> {
        cap.set_wait_ms(200);
        for _ in 0..5 {
            match cap.next_frame() {
                Ok(frame) => return Some(frame),
                Err(e) if e.is_timeout() => continue,
                Err(e) => panic!("capture failed: {e}"),
            }
        }
        eprintln!("skipping: the desktop gave no first frame");
        None
    }

    /// The GPU path once more on the latest desktop (what a pointer-only
    /// move does), without waiting for the real desktop to change.
    fn regrab(cap: &mut DxgiCapture) -> Vec<Frame> {
        let session = cap.session.take().expect("open session");
        let outcome = cap.gpu_frame(&session, None);
        cap.session = Some(session);
        outcome.expect("GPU frame");
        cap.gpu.pending.drain(..).collect()
    }

    fn gpu_cfg() -> EncoderConfig {
        EncoderConfig {
            gop_frames: 600,
            ..EncoderConfig::new(2, 2, 30)
        }
    }

    /// The first picture `ffmpeg` decodes from an Annex-B stream, as packed
    /// BGRA, and whether it reported any error. `None` without ffmpeg.
    fn ffmpeg_decode(label: &str, stream: &[u8], w: u16, h: u16) -> Option<(Vec<u8>, String)> {
        let dir = std::env::temp_dir();
        let input = dir.join(format!("deskmate-{label}-{}.h264", std::process::id()));
        let output = dir.join(format!("deskmate-{label}-{}.bgra", std::process::id()));
        std::fs::write(&input, stream).expect("write the stream");
        let run = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "h264", "-i"])
            .arg(&input)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "bgra"])
            .arg(&output)
            .output();
        let picture = std::fs::read(&output).unwrap_or_default();
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
        let run = run.ok()?;
        assert_eq!(
            picture.len(),
            usize::from(w) * usize::from(h) * 4,
            "{label}: ffmpeg gave {} bytes for {w}x{h}",
            picture.len()
        );
        Some((picture, String::from_utf8_lossy(&run.stderr).into_owned()))
    }

    /// Every access unit of the stream decodes without an ffmpeg error.
    fn assert_decodes_cleanly(label: &str, frames: &[Frame]) {
        let stream: Vec<u8> = frames.iter().flat_map(|f| f.data.iter().copied()).collect();
        let dir = std::env::temp_dir();
        let input = dir.join(format!("deskmate-{label}-all-{}.h264", std::process::id()));
        std::fs::write(&input, &stream).expect("write the stream");
        let run = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "h264", "-i"])
            .arg(&input)
            .args(["-f", "null", "-"])
            .output();
        let _ = std::fs::remove_file(&input);
        match run {
            Ok(out) => {
                let errors = String::from_utf8_lossy(&out.stderr);
                assert!(
                    out.status.success() && errors.trim().is_empty(),
                    "{label}: ffmpeg reported: {errors}"
                );
            }
            Err(_) => eprintln!("ffmpeg not found: decode check skipped"),
        }
    }

    /// A solid magenta square pointer, `size` pixels, hotspot top-left.
    fn magenta_pointer(size: u32) -> PointerShape {
        PointerShape {
            kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            width: size,
            height: size,
            pitch: size * 4,
            hotspot: (0, 0),
            has_alpha: true,
            pixels: [255u8, 0, 255, 255].repeat((size * size) as usize),
        }
    }

    /// Centre of the magenta pixels within `radius` of `around`, and how
    /// many there are.
    fn magenta_centre(
        bgra: &[u8],
        w: u16,
        h: u16,
        around: (i32, i32),
        radius: i32,
    ) -> ((f64, f64), u32) {
        let (mut sx, mut sy, mut n) = (0f64, 0f64, 0u32);
        for y in (around.1 - radius).max(0)..(around.1 + radius).min(i32::from(h)) {
            for x in (around.0 - radius).max(0)..(around.0 + radius).min(i32::from(w)) {
                let o = (y as usize * usize::from(w) + x as usize) * 4;
                let (b, g, r) = (bgra[o], bgra[o + 1], bgra[o + 2]);
                if r > 180 && b > 180 && g < 90 {
                    sx += f64::from(x);
                    sy += f64::from(y);
                    n += 1;
                }
            }
        }
        if n == 0 {
            return ((-1.0, -1.0), 0);
        }
        ((sx / f64::from(n), sy / f64::from(n)), n)
    }

    #[test]
    fn gpu_mode_streams_h264_at_the_max_edge_and_restarts_with_an_idr_on_resize() {
        let Some(mut cap) = open_or_skip(0) else {
            return;
        };
        cap.set_gpu_h264(Some(gpu_cfg()));
        cap.cap.set_max_edge(1280);
        let Some(first) = first_frame(&mut cap) else {
            return;
        };
        if first.codec == RAW_BGRA {
            eprintln!(
                "skipping: no GPU H.264 path here ({})",
                cap.gpu.off.as_deref().unwrap_or("?")
            );
            return;
        }
        assert!(cap.gpu_h264_active());
        let (w, h) = cap.streamed_size();
        assert_eq!(w.max(h), 1280, "streamed {w}x{h}");
        assert_eq!(first.codec, codec::H264);
        assert_eq!((first.width, first.height), (w, h));
        assert!(first.keyframe, "first frame is not an IDR");
        assert!(crate::video::h264::has_parameter_sets(&first.data));
        assert!(crate::video::h264::is_idr(&first.data));

        let mut stream = vec![first.clone()];
        for _ in 0..10 {
            stream.extend(regrab(&mut cap));
        }
        assert!(stream.len() >= 9, "only {} access units", stream.len());
        assert!(
            stream[1..]
                .iter()
                .all(|f| !f.keyframe && (f.width, f.height) == (w, h)),
            "P-frames expected at {w}x{h}"
        );
        let seqs: Vec<u32> = stream.iter().map(|f| f.frame_seq).collect();
        assert!(
            seqs.windows(2).all(|p| p[1] == p[0] + 1),
            "frame_seq not consecutive: {seqs:?}"
        );

        // A keyframe on request.
        cap.force_keyframe();
        let forced = regrab(&mut cap);
        assert!(
            forced.iter().any(|f| f.keyframe),
            "force_keyframe gave no IDR"
        );
        stream.extend(forced);
        assert_decodes_cleanly("gpu-1280", &stream);

        // A new size: a new IDR at it.
        cap.cap.set_max_edge(640);
        let (w2, h2) = cap.streamed_size();
        assert_eq!(w2.max(h2), 640);
        let resized = regrab(&mut cap);
        let first_small = resized.first().expect("a frame after resizing");
        assert!(first_small.keyframe, "no IDR after the resize");
        assert!(crate::video::h264::has_parameter_sets(&first_small.data));
        assert_eq!((first_small.width, first_small.height), (w2, h2));
        let mut small = resized;
        for _ in 0..5 {
            small.extend(regrab(&mut cap));
        }
        assert_decodes_cleanly("gpu-640", &small);
    }

    #[test]
    fn gpu_pointer_lands_where_the_cpu_path_draws_it() {
        let place = (200, 150);
        let size = 24u32;
        let expected = (
            f64::from(place.0) + f64::from(size - 1) / 2.0,
            f64::from(place.1) + f64::from(size - 1) / 2.0,
        );

        // GPU path, native size, decoded by ffmpeg.
        let gpu = {
            let Some(mut cap) = open_or_skip(0) else {
                return;
            };
            cap.gpu.test_pointer = Some((magenta_pointer(size), place));
            cap.set_gpu_h264(Some(gpu_cfg()));
            let Some(frame) = first_frame(&mut cap) else {
                return;
            };
            if frame.codec == RAW_BGRA {
                eprintln!(
                    "skipping: no GPU H.264 path here ({})",
                    cap.gpu.off.as_deref().unwrap_or("?")
                );
                return;
            }
            let Some((picture, errors)) =
                ffmpeg_decode("gpu-pointer", &frame.data, frame.width, frame.height)
            else {
                eprintln!("skipping: ffmpeg not found");
                return;
            };
            assert!(errors.trim().is_empty(), "ffmpeg reported: {errors}");
            magenta_centre(&picture, frame.width, frame.height, (212, 162), 40)
        };

        // CPU path, same pointer, packed BGRA.
        let cpu = {
            let Some(mut cap) = open_or_skip(0) else {
                return;
            };
            cap.gpu.test_pointer = Some((magenta_pointer(size), place));
            cap.set_raw(true);
            let Some(frame) = first_frame(&mut cap) else {
                return;
            };
            assert_eq!(frame.codec, RAW_BGRA);
            magenta_centre(&frame.data, frame.width, frame.height, (212, 162), 40)
        };

        eprintln!("pointer centre: GPU {gpu:?}, CPU {cpu:?}, drawn at {expected:?}");
        let area = (size * size) as f64;
        for (label, ((x, y), n)) in [("GPU", gpu), ("CPU", cpu)] {
            assert!(
                (f64::from(n) - area).abs() <= area * 0.2,
                "{label}: {n} magenta pixels for a {size}x{size} pointer"
            );
            assert!(
                (x - expected.0).abs() <= 2.0 && (y - expected.1).abs() <= 2.0,
                "{label} pointer at ({x:.1}, {y:.1}), drawn at {expected:?}"
            );
        }
        let ((gx, gy), _) = gpu;
        let ((cx, cy), _) = cpu;
        assert!(
            (gx - cx).abs() <= 2.0 && (gy - cy).abs() <= 2.0,
            "GPU ({gx:.1}, {gy:.1}) vs CPU ({cx:.1}, {cy:.1})"
        );
    }

    /// The newest frame after the desktop has had a moment to present: the
    /// first frame of a fresh duplication can still be empty.
    fn settled(cap: &mut DxgiCapture, mut frame: Frame) -> Frame {
        for _ in 0..5 {
            match cap.next_frame() {
                Ok(next) => frame = next,
                Err(e) if e.is_timeout() => {}
                Err(e) => panic!("capture failed: {e}"),
            }
        }
        frame
    }

    /// The first rotated display, if this machine has one.
    fn open_rotated() -> Option<Guarded> {
        (0..4).find_map(|i| {
            let cap = open_or_skip(i)?;
            let rotated = cap.session.as_ref()?.rotation != Rotation::None;
            rotated.then_some(cap)
        })
    }

    #[test]
    fn gpu_mode_streams_a_rotated_display_upright() {
        // Well inside the portrait picture, past the height of its landscape
        // surface.
        let place = (200, 1600);
        let size = 24u32;
        let near = (212, 1612);

        // CPU path: the upright picture and its pointer.
        let cpu = {
            let Some(mut cap) = open_rotated() else {
                eprintln!("skipping: no rotated display here");
                return;
            };
            cap.gpu.test_pointer = Some((magenta_pointer(size), place));
            cap.set_raw(true);
            let Some(frame) = first_frame(&mut cap) else {
                return;
            };
            assert_eq!(frame.codec, RAW_BGRA);
            settled(&mut cap, frame)
        };

        let Some(mut cap) = open_rotated() else {
            return;
        };
        cap.gpu.test_pointer = Some((magenta_pointer(size), place));
        cap.set_gpu_h264(Some(EncoderConfig {
            bitrate_kbps: 20_000,
            ..gpu_cfg()
        }));
        let Some(first) = first_frame(&mut cap) else {
            return;
        };
        assert_eq!(
            first.codec,
            codec::H264,
            "no GPU path on the rotated display: {:?}",
            cap.gpu.off
        );
        assert!(first.keyframe, "first frame is not an IDR");
        assert_eq!((first.width, first.height), (cpu.width, cpu.height));
        let rotation = cap.session.as_ref().expect("session").rotation;

        let mut stream = vec![first.clone()];
        cap.set_wait_ms(200);
        for _ in 0..5 {
            match cap.next_frame() {
                Ok(frame) => stream.push(frame),
                Err(e) if e.is_timeout() => {}
                Err(e) => panic!("capture failed: {e}"),
            }
        }
        // An IDR of the latest desktop, to compare on its own.
        cap.force_keyframe();
        let latest = regrab(&mut cap);
        let picture_frame = latest
            .iter()
            .find(|f| f.keyframe)
            .expect("an IDR on request")
            .clone();
        stream.extend(latest);
        assert_decodes_cleanly("gpu-rotated", &stream);

        let Some((picture, errors)) = ffmpeg_decode(
            "gpu-rotated",
            &picture_frame.data,
            picture_frame.width,
            picture_frame.height,
        ) else {
            eprintln!("skipping: ffmpeg not found");
            return;
        };
        assert!(errors.trim().is_empty(), "ffmpeg reported: {errors}");

        let ((gx, gy), gn) = magenta_centre(&picture, first.width, first.height, near, 40);
        let ((cx, cy), cn) = magenta_centre(&cpu.data, cpu.width, cpu.height, near, 40);
        // The desktop may change a little between the two captures; a picture
        // turned the wrong way differs far more than this.
        let total: u64 = picture
            .iter()
            .zip(&cpu.data)
            .enumerate()
            .filter(|(i, _)| i % 4 != 3)
            .map(|(_, (a, b))| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = total as f64 / (picture.len() / 4 * 3) as f64;
        eprintln!(
            "{rotation:?} {}x{}: pointer GPU ({gx:.1}, {gy:.1}) n={gn}, CPU ({cx:.1}, {cy:.1}) \
             n={cn}; mean picture difference {mean:.2}",
            first.width, first.height
        );
        assert!(gn > 0 && cn > 0, "pointer not found");
        assert!(
            (gx - cx).abs() <= 2.0 && (gy - cy).abs() <= 2.0,
            "pointer GPU ({gx:.1}, {gy:.1}) vs CPU ({cx:.1}, {cy:.1})"
        );
        assert!(mean <= 12.0, "pictures differ: mean {mean:.2}");

        // Scaled down too.
        cap.cap.set_max_edge(1280);
        let small = regrab(&mut cap);
        let frame = small.first().expect("a frame after resizing");
        assert!(frame.keyframe, "no IDR after the resize");
        assert_eq!(frame.height, 1280, "{}x{}", frame.width, frame.height);
        assert_decodes_cleanly("gpu-rotated-1280", &small);
    }

    #[test]
    fn gpu_mode_falls_back_to_raw_bgra() {
        let Some(mut cap) = open_or_skip(0) else {
            return;
        };
        // No hardware encoder allowed: the stage cannot be built.
        cap.set_gpu_h264(Some(EncoderConfig {
            allow_hardware: false,
            ..gpu_cfg()
        }));
        cap.cap.set_max_edge(1280);
        let Some(frame) = first_frame(&mut cap) else {
            return;
        };
        assert_eq!(
            frame.codec, RAW_BGRA,
            "software-only config gave codec {}",
            frame.codec
        );
        let (w, h) = cap.streamed_size();
        assert_eq!((frame.width, frame.height), (w, h));
        assert_eq!(frame.data.len(), usize::from(w) * usize::from(h) * 4);
        assert!(!cap.gpu_h264_active());
        assert!(cap.gpu.off.is_some());

        // Failing in the middle of the session: the same frame comes out as
        // BGRA. A re-open is a fresh first frame, through the GPU path.
        cap.set_gpu_h264(Some(gpu_cfg()));
        cap.gpu.test_fail = true;
        cap.reinit().expect("re-open");
        let Some(frame) = first_frame(&mut cap) else {
            return;
        };
        assert_eq!(
            frame.codec, RAW_BGRA,
            "forced failure gave codec {}",
            frame.codec
        );
        assert_eq!((frame.width, frame.height), (w, h));
        assert!(
            cap.gpu.off.as_deref().is_some_and(|m| m.contains("forced")),
            "{:?}",
            cap.gpu.off
        );
        // Without GPU mode the raw flag (off) decides again: JPEG.
        cap.set_gpu_h264(None);
        cap.reinit().expect("re-open");
        if let Some(frame) = first_frame(&mut cap) {
            assert_eq!(frame.codec, codec::JPEG);
        }
    }

    #[test]
    fn the_capture_stays_send_with_a_gpu_stage() {
        fn is_send<T: Send>() {}
        is_send::<DxgiCapture>();
    }
}
