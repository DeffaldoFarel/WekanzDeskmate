//! GPU colour conversion (ADR-0010, GPU-1).
//!
//! [`Nv12Converter`] turns a BGRA texture into an NV12 texture of another
//! size in one `VideoProcessorBlt` on the D3D11 Video Processor: scale and
//! colour conversion together, without the pixels ever reaching the CPU. The
//! output is BT.601 limited range, the same as the CPU path's
//! [`crate::video::h264::bgra_to_nv12`], so `VIDEO_CONFIG` stays as it is.
//!
//! The device must have been created with `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`
//! (see [`create_device`]); without it there is no `ID3D11VideoDevice` and
//! [`Nv12Converter::new`] answers [`CaptureError::Unavailable`], which the
//! callers take as "use the CPU path".

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use super::CaptureError;
use super::mjpeg::Rotation;

/// Most output textures [`Nv12Converter::convert_into`] keeps a view for.
/// An encoder's input pool is a handful of textures; past this the cache
/// starts again rather than growing.
const MAX_OUTPUT_VIEWS: usize = 16;

/// `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` bits: RGB full range (0..255) in.
const COLOR_SPACE_RGB_FULL: u32 = 0;
/// `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` bits: YCbCr BT.601 (`YCbCr_Matrix` = 0,
/// bit 2), `Nominal_Range` = 16..235 (value 1 in bits 4–5).
const COLOR_SPACE_YCBCR_601_LIMITED: u32 = 1 << 4;

fn win_err(what: &str, e: windows::core::Error) -> CaptureError {
    CaptureError::Unavailable(format!("{what}: {e}"))
}

/// A hardware D3D11 device on the default adapter that can use the video
/// APIs (BGRA + video support). For tests and measurements; capture uses the
/// device of the adapter that owns the display.
pub fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), CaptureError> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
    // SAFETY: both out-pointers are live locals, `levels` outlives the call,
    // and no adapter with a hardware driver type means "the default adapter".
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| win_err("D3D11CreateDevice", e))?;
    match (device, context) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(CaptureError::Unavailable(
            "D3D11CreateDevice returned no device".to_owned(),
        )),
    }
}

/// An NV12 texture the Video Processor can write (and an encoder can read).
pub fn create_nv12_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = texture_desc(
        width,
        height,
        DXGI_FORMAT_NV12,
        D3D11_USAGE_DEFAULT,
        D3D11_BIND_RENDER_TARGET.0 as u32,
        0,
    );
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: `desc` is a live local describing a default-usage texture; no
    // initial data; the out-pointer is a live local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| win_err("CreateTexture2D(NV12)", e))?;
    texture.ok_or_else(|| CaptureError::Unavailable("no NV12 texture".to_owned()))
}

/// A BGRA texture the GPU can copy into, draw on and read through the Video
/// Processor (the capture's work textures, GPU-3).
pub fn create_bgra_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = texture_desc(
        width,
        height,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_USAGE_DEFAULT,
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        0,
    );
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: `desc` is a live local describing a default-usage texture; no
    // initial data; the out-pointer is a live local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| win_err("CreateTexture2D(BGRA)", e))?;
    texture.ok_or_else(|| CaptureError::Unavailable("no BGRA texture".to_owned()))
}

/// A small CPU-readable BGRA texture (the pointer patch readback, GPU-3).
pub(crate) fn create_bgra_readback(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = texture_desc(
        width,
        height,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_USAGE_STAGING,
        0,
        D3D11_CPU_ACCESS_READ.0 as u32,
    );
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: as in `create_bgra_texture`, for a staging texture.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| win_err("CreateTexture2D(BGRA readback)", e))?;
    texture.ok_or_else(|| CaptureError::Unavailable("no BGRA readback texture".to_owned()))
}

/// A value that is only ever used, and dropped, on the thread that made it,
/// inside a struct that may be moved between threads.
///
/// The H.264 encoder is `!Send` (COM and Media Foundation are started per
/// thread), but the capture that owns it (GPU-3) has to be `Send`: the host
/// keeps its frame source in a `Box<dyn FrameSource + Send>`. The capture
/// makes its GPU stage lazily on the thread that asks for frames and reaches
/// it only through [`ThreadBound::get_mut`], which answers `None` on any
/// other thread; the capture then builds a new stage there. Dropped on a
/// foreign thread, the value is leaked (with a warning) rather than torn down
/// on the wrong thread.
pub(crate) struct ThreadBound<T> {
    value: ManuallyDrop<T>,
    owner: std::thread::ThreadId,
}

impl<T> ThreadBound<T> {
    pub(crate) fn new(value: T) -> ThreadBound<T> {
        ThreadBound {
            value: ManuallyDrop::new(value),
            owner: std::thread::current().id(),
        }
    }

    /// The value, on the thread that made it; `None` anywhere else.
    pub(crate) fn get_mut(&mut self) -> Option<&mut T> {
        (std::thread::current().id() == self.owner).then(|| &mut *self.value)
    }
}

// SAFETY: the value is never reached from a thread other than `owner`:
// `get_mut` checks the current thread, there is no `&T` accessor and no
// `Sync`, and `Drop` runs the value's destructor only on `owner` (it leaks
// it otherwise). Moving the wrapper itself between threads therefore never
// lets two threads, or the wrong one, touch `T`.
unsafe impl<T> Send for ThreadBound<T> {}

impl<T> Drop for ThreadBound<T> {
    fn drop(&mut self) {
        if std::thread::current().id() == self.owner {
            // SAFETY: dropped exactly once, here, on the owning thread.
            unsafe { ManuallyDrop::drop(&mut self.value) };
        } else {
            log::warn!("gpu: thread-bound value dropped on another thread; leaked");
        }
    }
}

fn texture_desc(
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}

fn full_rect(width: u32, height: u32) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    }
}

/// BGRA texture → NV12 texture of the output size, on the GPU.
pub struct Nv12Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: (u32, u32),
    output: (u32, u32),
    /// Where [`Nv12Converter::convert`] writes.
    target: ID3D11Texture2D,
    /// The last source texture and its view. Holding the texture keeps its
    /// address from being reused by another one while the view is cached.
    input_view: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    output_views: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
}

impl Nv12Converter {
    /// A converter from `input` (BGRA) to `output` (NV12) on `device`.
    ///
    /// [`CaptureError::Unavailable`] when the output is not even, a size is
    /// zero, the device has no video support, or the Video Processor cannot
    /// read BGRA or write NV12 at these sizes.
    pub fn new(
        device: &ID3D11Device,
        input: (u32, u32),
        output: (u32, u32),
    ) -> Result<Nv12Converter, CaptureError> {
        Self::build(device, input, output, Pass::Nv12)
    }

    fn build(
        device: &ID3D11Device,
        input: (u32, u32),
        output: (u32, u32),
        pass: Pass,
    ) -> Result<Nv12Converter, CaptureError> {
        if input.0 == 0 || input.1 == 0 || output.0 == 0 || output.1 == 0 {
            return Err(CaptureError::Unavailable(format!(
                "cannot convert {}x{} to {}x{}",
                input.0, input.1, output.0, output.1
            )));
        }
        if pass == Pass::Nv12 && (!output.0.is_multiple_of(2) || !output.1.is_multiple_of(2)) {
            return Err(CaptureError::Unavailable(format!(
                "NV12 needs even dimensions, got {}x{}",
                output.0, output.1
            )));
        }
        let video_device: ID3D11VideoDevice = device
            .cast()
            .map_err(|e| win_err("ID3D11VideoDevice (device without video support?)", e))?;
        // SAFETY: valid device; returns a new reference to its immediate context.
        let context = unsafe { device.GetImmediateContext() }
            .map_err(|e| win_err("GetImmediateContext", e))?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .map_err(|e| win_err("ID3D11VideoContext", e))?;

        let rate = DXGI_RATIONAL {
            Numerator: 30,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: `content` is a live local with valid sizes.
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content) }
            .map_err(|e| win_err("CreateVideoProcessorEnumerator", e))?;
        // SAFETY: plain queries on a valid enumerator.
        let (bgra, nv12) = unsafe {
            (
                enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM),
                enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_NV12),
            )
        };
        let bgra = bgra.map_err(|e| win_err("CheckVideoProcessorFormat(BGRA)", e))?;
        let nv12 = nv12.map_err(|e| win_err("CheckVideoProcessorFormat(NV12)", e))?;
        if bgra & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0 {
            return Err(CaptureError::Unavailable(
                "video processor cannot read BGRA".to_owned(),
            ));
        }
        let (name, support) = match pass {
            Pass::Nv12 => ("NV12", nv12),
            Pass::Upright(_) => ("BGRA", bgra),
        };
        if support & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0 {
            return Err(CaptureError::Unavailable(format!(
                "video processor cannot write {name}"
            )));
        }
        if let Pass::Upright(_) = pass {
            // SAFETY: plain query on a valid enumerator.
            let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
            // SAFETY: `caps` is a live local it writes into.
            unsafe { enumerator.GetVideoProcessorCaps(&mut caps) }
                .map_err(|e| win_err("GetVideoProcessorCaps", e))?;
            if caps.FeatureCaps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION.0 as u32 == 0 {
                return Err(CaptureError::Unavailable(
                    "video processor cannot rotate".to_owned(),
                ));
            }
        }
        // SAFETY: valid enumerator; rate conversion 0 is always present.
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| win_err("CreateVideoProcessor", e))?;

        let source = full_rect(input.0, input.1);
        let dest = full_rect(output.0, output.1);
        let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: COLOR_SPACE_RGB_FULL,
        };
        let yuv = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: COLOR_SPACE_YCBCR_601_LIMITED,
        };
        // SAFETY: stream 0 exists on every processor; the rects and colour
        // spaces are live locals read during the calls.
        unsafe {
            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // No driver "enhancements" (sharpening, noise reduction): the
            // picture should match the CPU path.
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb);
            match pass {
                Pass::Nv12 => video_context.VideoProcessorSetOutputColorSpace(&processor, &yuv),
                Pass::Upright(rotation) => {
                    video_context.VideoProcessorSetOutputColorSpace(&processor, &rgb);
                    video_context.VideoProcessorSetStreamRotation(
                        &processor,
                        0,
                        true,
                        video_rotation(rotation),
                    );
                }
            }
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dest));
        }

        let target = match pass {
            Pass::Nv12 => create_nv12_texture(device, output.0, output.1)?,
            Pass::Upright(_) => create_bgra_texture(device, output.0, output.1)?,
        };
        Ok(Nv12Converter {
            video_device,
            video_context,
            enumerator,
            processor,
            input,
            output,
            target,
            input_view: None,
            output_views: Vec::new(),
        })
    }

    /// Source size (BGRA).
    pub fn input_size(&self) -> (u32, u32) {
        self.input
    }

    /// Output size (NV12).
    pub fn output_size(&self) -> (u32, u32) {
        self.output
    }

    /// The texture [`Nv12Converter::convert`] writes to.
    pub fn target(&self) -> &ID3D11Texture2D {
        &self.target
    }

    /// Convert `src` into [`Nv12Converter::target`]. The work is queued on the
    /// device; whoever reads the target next on the same device sees it done.
    pub fn convert(&mut self, src: &ID3D11Texture2D) -> Result<&ID3D11Texture2D, CaptureError> {
        let target = self.target.clone();
        self.convert_into(src, &target)?;
        Ok(&self.target)
    }

    /// Convert `src` (BGRA, input size) into `dst` (NV12, output size, made by
    /// [`create_nv12_texture`] on the same device).
    pub fn convert_into(
        &mut self,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
    ) -> Result<(), CaptureError> {
        check_size(src, self.input, "source")?;
        check_size(dst, self.output, "target")?;
        let input_view = self.input_view_for(src)?;
        let output_view = self.output_view_for(dst)?;

        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ..Default::default()
        };
        // SAFETY: both views belong to this processor's enumerator and are
        // alive for the call; `stream` describes one progressive frame.
        let result = unsafe {
            self.video_context.VideoProcessorBlt(
                &self.processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            )
        };
        // SAFETY: `pInputSurface` holds the reference added by the clone in
        // `input_view_for`; it is dropped exactly once, here.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        result.map_err(|e| win_err("VideoProcessorBlt", e))
    }

    fn input_view_for(
        &mut self,
        src: &ID3D11Texture2D,
    ) -> Result<ID3D11VideoProcessorInputView, CaptureError> {
        if let Some((texture, view)) = &self.input_view
            && texture.as_raw() == src.as_raw()
        {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut view: Option<ID3D11VideoProcessorInputView> = None;
        // SAFETY: `src` is a live texture on this device, `desc` and the
        // out-pointer are live locals.
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                src,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )
        }
        .map_err(|e| win_err("CreateVideoProcessorInputView", e))?;
        let view = view.ok_or_else(|| CaptureError::Unavailable("no input view".to_owned()))?;
        self.input_view = Some((src.clone(), view.clone()));
        Ok(view)
    }

    fn output_view_for(
        &mut self,
        dst: &ID3D11Texture2D,
    ) -> Result<ID3D11VideoProcessorOutputView, CaptureError> {
        if let Some((_, view)) = self
            .output_views
            .iter()
            .find(|(texture, _)| texture.as_raw() == dst.as_raw())
        {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut view: Option<ID3D11VideoProcessorOutputView> = None;
        // SAFETY: `dst` is a live render-target texture on this device, `desc`
        // and the out-pointer are live locals.
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                dst,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )
        }
        .map_err(|e| win_err("CreateVideoProcessorOutputView", e))?;
        let view = view.ok_or_else(|| CaptureError::Unavailable("no output view".to_owned()))?;
        if self.output_views.len() >= MAX_OUTPUT_VIEWS {
            self.output_views.clear();
        }
        self.output_views.push((dst.clone(), view.clone()));
        Ok(view)
    }
}

/// What one [`Nv12Converter`] blit produces (the machinery is shared with
/// [`Rotator`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Scale and convert to NV12.
    Nv12,
    /// Turn a rotated desktop upright, BGRA to BGRA at full size.
    Upright(Rotation),
}

fn video_rotation(rotation: Rotation) -> D3D11_VIDEO_PROCESSOR_ROTATION {
    match rotation {
        Rotation::None => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
        Rotation::Rot90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
        Rotation::Rot180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
        Rotation::Rot270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
    }
}

/// Rotated BGRA desktop texture → upright BGRA texture, on the GPU
/// (ADR-0010 Amendment 1). The same turn as the CPU path's
/// [`crate::capture::mjpeg::pack_bgra`].
pub struct Rotator(Nv12Converter);

impl Rotator {
    /// A rotator for a `surface`-sized source (the panel's own, unrotated
    /// size). [`CaptureError::Unavailable`] when the Video Processor cannot
    /// rotate, besides the reasons of [`Nv12Converter::new`].
    pub fn new(
        device: &ID3D11Device,
        surface: (u32, u32),
        rotation: Rotation,
    ) -> Result<Rotator, CaptureError> {
        let upright = rotation.apply(surface.0, surface.1);
        Nv12Converter::build(device, surface, upright, Pass::Upright(rotation)).map(Rotator)
    }

    /// Size of the upright picture.
    pub fn output_size(&self) -> (u32, u32) {
        self.0.output_size()
    }

    /// Turn `src` upright; the result is valid until the next call.
    pub fn rotate(&mut self, src: &ID3D11Texture2D) -> Result<&ID3D11Texture2D, CaptureError> {
        self.0.convert(src)
    }
}

fn check_size(texture: &ID3D11Texture2D, want: (u32, u32), what: &str) -> Result<(), CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: valid texture; `desc` is a live local it writes into.
    unsafe { texture.GetDesc(&mut desc) };
    if (desc.Width, desc.Height) == want {
        Ok(())
    } else {
        Err(CaptureError::Internal(format!(
            "{what} texture is {}x{}, converter expects {}x{}",
            desc.Width, desc.Height, want.0, want.1
        )))
    }
}

/// Helpers for tests and the `encoder_cost` measurement: upload pictures,
/// read NV12 back, wait for the GPU.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A BGRA texture holding `pixels` (`width × height × 4`, packed).
    pub(crate) fn upload_bgra(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> ID3D11Texture2D {
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        let desc = texture_desc(
            width,
            height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_USAGE_DEFAULT,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            0,
        );
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        // SAFETY: `pixels` holds `height` rows of `width * 4` bytes and
        // outlives the call, which copies them.
        unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }
            .expect("CreateTexture2D(BGRA)");
        texture.expect("BGRA texture")
    }

    /// The NV12 texture `src` read back as packed NV12 (Y plane, then the UV
    /// plane, both `width` bytes per row) — the layout of `bgra_to_nv12`.
    pub(crate) fn read_nv12(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
    ) -> Vec<u8> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture; `desc` is a live local.
        unsafe { src.GetDesc(&mut desc) };
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let staging_desc = texture_desc(
            desc.Width,
            desc.Height,
            DXGI_FORMAT_NV12,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        );
        let mut staging: Option<ID3D11Texture2D> = None;
        // SAFETY: live locals; a staging texture needs no initial data.
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .expect("CreateTexture2D(NV12 staging)");
        let staging = staging.expect("staging texture");
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let mut out = vec![0u8; w * h * 3 / 2];
        // SAFETY: same size and format; the staging texture is CPU-readable.
        // After Map, `pData` holds `h` Y rows then `h / 2` UV rows, each
        // `RowPitch` bytes apart, until Unmap; we copy out and keep no pointer.
        unsafe {
            context.CopyResource(&staging, src);
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("Map(NV12)");
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            for row in 0..h + h / 2 {
                let line = std::slice::from_raw_parts(base.add(row * pitch), w);
                out[row * w..row * w + w].copy_from_slice(line);
            }
            context.Unmap(&staging, 0);
        }
        out
    }

    /// The BGRA texture `src` read back, packed.
    pub(crate) fn read_bgra(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
    ) -> Vec<u8> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture; `desc` is a live local.
        unsafe { src.GetDesc(&mut desc) };
        let (row, h) = (desc.Width as usize * 4, desc.Height as usize);
        let staging = create_bgra_readback(device, desc.Width, desc.Height)
            .expect("CreateTexture2D(BGRA staging)");
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let mut out = vec![0u8; row * h];
        // SAFETY: same size and format; the staging texture is CPU-readable.
        // After Map, `pData` holds `h` rows `RowPitch` bytes apart until
        // Unmap; we copy out and keep no pointer.
        unsafe {
            context.CopyResource(&staging, src);
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("Map(BGRA)");
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            for y in 0..h {
                let line = std::slice::from_raw_parts(base.add(y * pitch), row);
                out[y * row..(y + 1) * row].copy_from_slice(line);
            }
            context.Unmap(&staging, 0);
        }
        out
    }

    /// Block until the GPU has finished everything queued so far.
    pub(crate) fn finish(device: &ID3D11Device, context: &ID3D11DeviceContext) {
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query: Option<ID3D11Query> = None;
        // SAFETY: live locals; an event query needs no extra data.
        unsafe { device.CreateQuery(&desc, Some(&mut query)) }.expect("CreateQuery");
        let query = query.expect("query");
        // SAFETY: `done` is a live BOOL, the size an event query writes; it is
        // left untouched until the GPU has passed the End marker.
        unsafe {
            context.End(&query);
            loop {
                let mut done = windows::core::BOOL(0);
                let _ = context.GetData(
                    &query,
                    Some((&raw mut done).cast()),
                    std::mem::size_of::<windows::core::BOOL>() as u32,
                    0,
                );
                if done.as_bool() {
                    break;
                }
                std::thread::yield_now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{read_bgra, read_nv12, upload_bgra};
    use super::*;
    use crate::capture::mjpeg::{pack_bgra, scale_bgra};
    use crate::video::h264::bgra_to_nv12;

    const SW: u32 = 2560;
    const SH: u32 = 1440;
    /// Sharp-edged boxes in the "desktop" picture: (left, top, right, bottom).
    const BOXES: [(u32, u32, u32, u32); 3] = [
        (200, 160, 900, 600),
        (1300, 300, 2400, 1000),
        (600, 900, 1200, 1350),
    ];

    fn device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        match create_device() {
            Ok(d) => Some(d),
            Err(e) => {
                eprintln!("skipped: no hardware D3D11 device ({e})");
                None
            }
        }
    }

    /// Smooth gradients, optionally with solid boxes (hard edges).
    fn picture(boxes: bool) -> Vec<u8> {
        let (w, h) = (SW as usize, SH as usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let b = (x * 255 / w) as u8;
                let g = (y * 255 / h) as u8;
                let r = ((x + y) * 255 / (w + h)) as u8;
                px[i..i + 4].copy_from_slice(&[b, g, 255 - r, 255]);
            }
        }
        if boxes {
            let colours = [[30u8, 30, 200], [240, 240, 240], [20, 160, 40]];
            for ((l, t, r, b), c) in BOXES.iter().zip(colours) {
                for y in *t as usize..*b as usize {
                    for x in *l as usize..*r as usize {
                        let i = (y * w + x) * 4;
                        px[i..i + 3].copy_from_slice(&c);
                    }
                }
            }
        }
        px
    }

    /// `true` when output pixel (`x`, `y`) of a `dw × dh` picture lies within
    /// `margin` output pixels of a box edge (where filters legitimately differ).
    fn near_edge(x: usize, y: usize, dw: u32, dh: u32, margin: usize) -> bool {
        let sx = |v: u32| (v as usize * dw as usize) / SW as usize;
        let sy = |v: u32| (v as usize * dh as usize) / SH as usize;
        BOXES.iter().any(|&(l, t, r, b)| {
            let inside_y = y + margin >= sy(t) && y <= sy(b) + margin;
            let inside_x = x + margin >= sx(l) && x <= sx(r) + margin;
            (inside_y && (x.abs_diff(sx(l)) <= margin || x.abs_diff(sx(r)) <= margin))
                || (inside_x && (y.abs_diff(sy(t)) <= margin || y.abs_diff(sy(b)) <= margin))
        })
    }

    /// GPU NV12 vs CPU `scale_bgra` + `bgra_to_nv12`: (mean |ΔY|, max |ΔY|,
    /// mean |ΔUV|, max |ΔUV|), skipping samples near box edges.
    fn compare(gpu: &[u8], cpu: &[u8], dw: u32, dh: u32) -> (f64, u8, f64, u8) {
        let (w, h) = (dw as usize, dh as usize);
        let (mut ys, mut yn, mut ym) = (0u64, 0u64, 0u8);
        for y in 0..h {
            for x in 0..w {
                if near_edge(x, y, dw, dh, 3) {
                    continue;
                }
                let d = gpu[y * w + x].abs_diff(cpu[y * w + x]);
                ys += u64::from(d);
                yn += 1;
                ym = ym.max(d);
            }
        }
        let (mut cs, mut cn, mut cm) = (0u64, 0u64, 0u8);
        for y in 0..h / 2 {
            for x in 0..w {
                // UV pairs cover 2×2 output pixels.
                if near_edge(x & !1, y * 2, dw, dh, 4) {
                    continue;
                }
                let i = w * h + y * w + x;
                let d = gpu[i].abs_diff(cpu[i]);
                cs += u64::from(d);
                cn += 1;
                cm = cm.max(d);
            }
        }
        (
            ys as f64 / yn.max(1) as f64,
            ym,
            cs as f64 / cn.max(1) as f64,
            cm,
        )
    }

    fn check_against_cpu(boxes: bool, dw: u32, dh: u32) {
        let Some((device, context)) = device() else {
            return;
        };
        let src = picture(boxes);
        let texture = upload_bgra(&device, SW, SH, &src);
        let mut conv = match Nv12Converter::new(&device, (SW, SH), (dw, dh)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipped: no video processor here ({e})");
                return;
            }
        };
        let out = conv.convert(&texture).expect("convert").clone();
        let gpu = read_nv12(&device, &context, &out);

        let mut scaled = Vec::new();
        scale_bgra(
            &src,
            SW as u16,
            SH as u16,
            dw as u16,
            dh as u16,
            &mut scaled,
        );
        let mut cpu = Vec::new();
        bgra_to_nv12(&scaled, dw as usize, dh as usize, dw as usize * 4, &mut cpu);
        assert_eq!(gpu.len(), cpu.len());

        let (y_mean, y_max, uv_mean, uv_max) = compare(&gpu, &cpu, dw, dh);
        eprintln!(
            "{SW}x{SH} -> {dw}x{dh} boxes={boxes}: Y mean {y_mean:.2} max {y_max}, UV mean {uv_mean:.2} max {uv_max}"
        );
        assert!(y_mean <= 3.0, "Y mean difference {y_mean:.2} > 3");
        assert!(uv_mean <= 3.0, "UV mean difference {uv_mean:.2} > 3");
        assert!(y_max <= 16, "Y max difference {y_max} > 16");
        assert!(uv_max <= 16, "UV max difference {uv_max} > 16");
    }

    #[test]
    fn gpu_nv12_matches_the_cpu_path_at_1080p() {
        check_against_cpu(false, 1920, 1080);
        check_against_cpu(true, 1920, 1080);
    }

    #[test]
    fn gpu_nv12_matches_the_cpu_path_at_720p() {
        check_against_cpu(false, 1280, 720);
        check_against_cpu(true, 1280, 720);
    }

    #[test]
    fn gpu_nv12_matches_the_cpu_path_without_scaling() {
        check_against_cpu(true, SW, SH);
    }

    #[test]
    fn gpu_rotation_matches_the_cpu_path() {
        let Some((device, context)) = device() else {
            return;
        };
        // Sides differ and are odd in one direction, so a wrong turn or a
        // mirrored one cannot pass.
        let (w, h) = (640u32, 361u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let corner = if x < 80 && y < 40 { 255 } else { 0 };
                pixels[i..i + 4].copy_from_slice(&[
                    (x * 255 / w) as u8,
                    (y * 255 / h) as u8,
                    corner,
                    255,
                ]);
            }
        }
        let source = upload_bgra(&device, w, h, &pixels);
        for rotation in [Rotation::Rot90, Rotation::Rot180, Rotation::Rot270] {
            let mut rotator = match Rotator::new(&device, (w, h), rotation) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("skipped: {e}");
                    return;
                }
            };
            let (dw, dh) = rotator.output_size();
            assert_eq!((dw, dh), rotation.apply(w, h));
            let turned = rotator.rotate(&source).expect("rotate").clone();
            let gpu = read_bgra(&device, &context, &turned);
            let mut cpu = Vec::new();
            pack_bgra(&pixels, w as usize * 4, w, h, rotation, &mut cpu);
            assert_eq!(gpu.len(), cpu.len());
            let worst = gpu
                .iter()
                .zip(&cpu)
                .enumerate()
                .filter(|(i, _)| i % 4 != 3)
                .map(|(_, (a, b))| a.abs_diff(*b))
                .max()
                .unwrap_or(0);
            eprintln!("{rotation:?}: {dw}x{dh}, max difference {worst}");
            assert!(worst <= 2, "{rotation:?}: max difference {worst}");
        }
    }

    #[test]
    fn odd_or_empty_sizes_are_unavailable_not_a_panic() {
        let Some((device, _)) = device() else {
            return;
        };
        for (input, output) in [
            ((SW, SH), (1281, 720)),
            ((SW, SH), (1280, 721)),
            ((SW, SH), (0, 720)),
            ((0, SH), (1280, 720)),
        ] {
            assert!(
                matches!(
                    Nv12Converter::new(&device, input, output),
                    Err(CaptureError::Unavailable(_))
                ),
                "{input:?} -> {output:?} was accepted"
            );
        }
    }

    #[test]
    fn a_texture_of_the_wrong_size_is_refused() {
        let Some((device, _)) = device() else {
            return;
        };
        let Ok(mut conv) = Nv12Converter::new(&device, (SW, SH), (1280, 720)) else {
            eprintln!("skipped: no video processor here");
            return;
        };
        let small = upload_bgra(&device, 640, 360, &vec![0u8; 640 * 360 * 4]);
        assert!(matches!(
            conv.convert(&small),
            Err(CaptureError::Internal(_))
        ));
        let wrong_target = create_nv12_texture(&device, 640, 360).expect("NV12 texture");
        let src = upload_bgra(&device, SW, SH, &picture(false));
        assert!(matches!(
            conv.convert_into(&src, &wrong_target),
            Err(CaptureError::Internal(_))
        ));
        // A right-sized pool texture of its own works, and so does a second.
        for _ in 0..2 {
            let pool = create_nv12_texture(&device, 1280, 720).expect("NV12 texture");
            conv.convert_into(&src, &pool)
                .expect("convert into a pool texture");
        }
    }

    #[test]
    fn a_thread_bound_value_is_reached_and_dropped_only_on_its_thread() {
        struct Noisy(std::sync::Arc<std::sync::atomic::AtomicU32>);
        impl Drop for Noisy {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let drops = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));

        let mut here = ThreadBound::new(Noisy(drops.clone()));
        assert!(here.get_mut().is_some());
        drop(here);
        assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);

        let moved = ThreadBound::new(Noisy(drops.clone()));
        std::thread::spawn(move || {
            let mut moved = moved;
            assert!(moved.get_mut().is_none(), "reached from another thread");
            // Dropped here, on the wrong thread: leaked, not destroyed.
        })
        .join()
        .unwrap();
        assert_eq!(
            drops.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "destroyed on a foreign thread"
        );
    }
}
