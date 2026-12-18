//! H.264 encoder on Windows Media Foundation (ADR-0009 §1).
//!
//! Encoder choice: every hardware H.264 MFT (NVENC / QSV / AMF, sorted by
//! Media Foundation's merit), then the software encoder that ships with
//! Windows. The first one that accepts the config wins. Hardware MFTs are
//! asynchronous (they ask for input and announce output through events);
//! the software MFT is synchronous. [`H264Encoder::encode`] hides the
//! difference: one BGRA frame in, zero or more access units out (normally
//! exactly one, the encoder runs in low-latency mode).
//!
//! Texture input (ADR-0010): [`H264Encoder::with_device`] opens a hardware
//! MFT on the adapter of a given D3D11 device, hands it that device through
//! a DXGI device manager, and [`H264Encoder::encode_texture`] then takes NV12
//! textures that never leave the GPU. Each texture is copied (on the GPU)
//! into a small pool the encoder owns, so the caller may overwrite its own
//! texture straight away. A pool texture is reused once the access unit with
//! its timestamp has come out: with no B-frames the encoder is done with that
//! input by then. (`IMFTrackedSample`, named in ADR-0010 §4, would need a COM
//! callback object implemented in Rust — the `windows` crate's `implement`
//! feature, a new dependency feature — for the same guarantee.)
//!
//! Threading: Media Foundation and COM are initialised on the thread that
//! creates the encoder and released when it is dropped, so the encoder is
//! deliberately `!Send` — create, use and drop it on one thread.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, VARIANT_BOOL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer,
    IMFActivate, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFTransform, METransformHaveOutput, METransformNeedInput, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT,
    MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE, MFShutdown, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnum2, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_PeakConstrainedVBR,
    eAVEncH264VProfile_Base,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::{GUID, HRESULT, Interface, PWSTR};

use super::{EncodeError, EncodedFrame, EncoderConfig, bgra_to_nv12, has_parameter_sets, is_idr};

/// `MF_E_NO_EVENTS_AVAILABLE` (mferror.h): the event queue is empty.
const MF_E_NO_EVENTS_AVAILABLE: HRESULT = HRESULT(0xC00D3E80_u32 as _);
/// How long an async MFT may take to ask for the next input.
const INPUT_WAIT: Duration = Duration::from_millis(250);
/// How long to wait for the output of the frame just submitted. Low-latency
/// encoders answer in a few ms; whatever comes later is returned next call.
const OUTPUT_WAIT: Duration = Duration::from_millis(40);
/// Poll step while waiting on an async MFT (std sleeps on a high-resolution
/// timer on current Windows, so this is honoured).
const POLL_STEP: Duration = Duration::from_micros(250);

/// COM (MTA) + Media Foundation for the current thread, released on drop.
struct MfRuntime {
    uninit_com: bool,
}

impl MfRuntime {
    fn start() -> Result<MfRuntime, EncodeError> {
        // SAFETY: plain per-thread initialisation calls; balanced in Drop.
        // RPC_E_CHANGED_MODE means the thread is already an STA: Media
        // Foundation still works there, we just must not uninitialise it.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let uninit_com = hr.is_ok();
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(EncodeError::Unavailable(format!("CoInitializeEx: {hr:?}")));
        }
        // SAFETY: as above; MFShutdown in Drop.
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            if uninit_com {
                // SAFETY: balances the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            return Err(EncodeError::Unavailable(format!("MFStartup: {e}")));
        }
        Ok(MfRuntime { uninit_com })
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        // SAFETY: balances MFStartup / CoInitializeEx from `start`, on the
        // same thread (the encoder is !Send).
        unsafe {
            let _ = MFShutdown();
            if self.uninit_com {
                CoUninitialize();
            }
        }
    }
}

/// A configured, streaming H.264 encoder. See the module docs.
pub struct H264Encoder {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    /// `Some` for asynchronous (hardware) MFTs.
    events: Option<IMFMediaEventGenerator>,
    activate: IMFActivate,
    name: String,
    hardware: bool,
    cfg: EncoderConfig,
    input_id: u32,
    output_id: u32,
    /// The MFT allocates output samples itself.
    provides_samples: bool,
    output_size: u32,
    /// SPS + PPS (Annex-B) from the output type, prepended to an IDR that
    /// arrives without them.
    seq_header: Vec<u8>,
    nv12: Vec<u8>,
    force_key: bool,
    /// Async MFTs: inputs the encoder asked for and has not received yet.
    input_credits: u32,
    ready: Vec<EncodedFrame>,
    /// `Some` for an encoder made by [`H264Encoder::with_device`].
    d3d: Option<D3dInput>,
    // Declared last: dropped after every COM object above.
    _runtime: MfRuntime,
}

/// Most NV12 textures an encoder keeps for its input. With a low-latency
/// encoder one or two are in use; past this the oldest is taken back.
const MAX_POOL: usize = 8;

/// Texture input: the device, its manager (kept alive for the MFT) and the
/// input pool.
struct D3dInput {
    _manager: IMFDXGIDeviceManager,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Vec<PoolSlot>,
}

struct PoolSlot {
    texture: ID3D11Texture2D,
    /// Timestamp of the frame the encoder may still be reading from here.
    in_flight: Option<u64>,
}

impl D3dInput {
    /// A pool texture the encoder is done with (made if needed).
    fn free_slot(&mut self, width: u32, height: u32) -> Result<usize, EncodeError> {
        if let Some(i) = self.pool.iter().position(|s| s.in_flight.is_none()) {
            return Ok(i);
        }
        if self.pool.len() < MAX_POOL {
            let texture = crate::capture::gpu::create_nv12_texture(&self.device, width, height)
                .map_err(|e| EncodeError::Failed(format!("input texture: {e}")))?;
            self.pool.push(PoolSlot {
                texture,
                in_flight: None,
            });
            return Ok(self.pool.len() - 1);
        }
        // Every texture is still waiting for its output: the encoder dropped
        // a frame. Take back the oldest.
        let oldest = (0..self.pool.len())
            .min_by_key(|&i| self.pool[i].in_flight)
            .unwrap_or(0);
        debug!("h264: input pool full, reusing the oldest texture");
        Ok(oldest)
    }
}

impl H264Encoder {
    /// Creates and starts an encoder for `cfg`: hardware first (if
    /// `cfg.allow_hardware`), then software.
    pub fn new(cfg: EncoderConfig) -> Result<H264Encoder, EncodeError> {
        cfg.validate()?;
        let runtime = MfRuntime::start()?;
        let mut candidates = Vec::new();
        if cfg.allow_hardware {
            candidates.extend(
                enumerate(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER)
                    .into_iter()
                    .map(|a| (a, true)),
            );
        }
        candidates.extend(
            enumerate(MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER)
                .into_iter()
                .map(|a| (a, false)),
        );
        Self::start(cfg, runtime, candidates, None)
    }

    /// Creates and starts a hardware encoder that takes NV12 textures of
    /// `device` ([`H264Encoder::encode_texture`]); ADR-0010.
    ///
    /// Only MFTs on the device's own adapter that say they are D3D11-aware
    /// qualify; none (a software-only machine, an adapter without an encoder,
    /// `cfg.allow_hardware == false`) is [`EncodeError::Unavailable`] — the
    /// caller then stays on the CPU path. The device is switched to
    /// multithread-protected mode, because an asynchronous MFT uses it from
    /// its own threads.
    pub fn with_device(
        cfg: EncoderConfig,
        device: &ID3D11Device,
    ) -> Result<H264Encoder, EncodeError> {
        cfg.validate()?;
        if !cfg.allow_hardware {
            return Err(EncodeError::Unavailable(
                "texture input needs a hardware encoder".to_owned(),
            ));
        }
        let runtime = MfRuntime::start()?;
        let unavailable =
            |what: &str, e: windows::core::Error| EncodeError::Unavailable(format!("{what}: {e}"));
        // SAFETY: COM calls on a live device; every out-pointer is a live
        // local; the LUID bytes are copied into the attribute store.
        let (manager, context, attributes) = unsafe {
            let multithread: ID3D11Multithread = device
                .cast()
                .map_err(|e| unavailable("ID3D11Multithread", e))?;
            let _ = multithread.SetMultithreadProtected(true);
            let context = device
                .GetImmediateContext()
                .map_err(|e| unavailable("GetImmediateContext", e))?;

            let mut token = 0u32;
            let mut manager: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)
                .map_err(|e| unavailable("MFCreateDXGIDeviceManager", e))?;
            let manager = manager
                .ok_or_else(|| EncodeError::Unavailable("no DXGI device manager".to_owned()))?;
            manager
                .ResetDevice(device, token)
                .map_err(|e| unavailable("ResetDevice", e))?;

            let adapter = device
                .cast::<IDXGIDevice>()
                .and_then(|d| d.GetAdapter())
                .and_then(|a| a.GetDesc())
                .map_err(|e| unavailable("adapter of the device", e))?;
            let luid = adapter.AdapterLuid;
            let mut blob = [0u8; 8];
            blob[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
            blob[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 1)
                .map_err(|e| unavailable("MFCreateAttributes", e))?;
            let attributes = attributes
                .ok_or_else(|| EncodeError::Unavailable("no attribute store".to_owned()))?;
            attributes
                .SetBlob(&MFT_ENUM_ADAPTER_LUID, &blob)
                .map_err(|e| unavailable("adapter LUID attribute", e))?;
            (manager, context, attributes)
        };
        let candidates: Vec<(IMFActivate, bool)> = enumerate_on_adapter(&attributes)
            .into_iter()
            .map(|a| (a, true))
            .collect();
        let mut enc = Self::start(cfg, runtime, candidates, Some(&manager))?;
        enc.d3d = Some(D3dInput {
            _manager: manager,
            device: device.clone(),
            context,
            pool: Vec::new(),
        });
        Ok(enc)
    }

    /// Tries `candidates` in order; the first that accepts `cfg` wins.
    fn start(
        cfg: EncoderConfig,
        runtime: MfRuntime,
        candidates: Vec<(IMFActivate, bool)>,
        manager: Option<&IMFDXGIDeviceManager>,
    ) -> Result<H264Encoder, EncodeError> {
        if candidates.is_empty() {
            return Err(EncodeError::Unavailable(if manager.is_some() {
                "Media Foundation lists no hardware H.264 encoder on this adapter".to_owned()
            } else {
                "Media Foundation lists no H.264 encoder".to_owned()
            }));
        }
        let mut reasons = Vec::new();
        for (activate, hardware) in candidates {
            let name = friendly_name(&activate);
            match Self::open(&activate, hardware, cfg, manager) {
                Ok(parts) => {
                    info!(
                        "h264: using {} encoder \"{name}\"{} for {}x{} @ {} fps, {} kbps",
                        if hardware { "hardware" } else { "software" },
                        if manager.is_some() {
                            " (texture input)"
                        } else {
                            ""
                        },
                        cfg.width,
                        cfg.height,
                        cfg.fps,
                        cfg.bitrate_kbps
                    );
                    return Ok(H264Encoder {
                        transform: parts.transform,
                        codec_api: parts.codec_api,
                        events: parts.events,
                        activate,
                        name,
                        hardware,
                        cfg,
                        input_id: parts.input_id,
                        output_id: parts.output_id,
                        provides_samples: parts.provides_samples,
                        output_size: parts.output_size,
                        seq_header: parts.seq_header,
                        nv12: Vec::new(),
                        force_key: false,
                        input_credits: 0,
                        ready: Vec::new(),
                        d3d: None,
                        _runtime: runtime,
                    });
                }
                Err(e) => {
                    debug!("h264: encoder \"{name}\" rejected the config: {e}");
                    // SAFETY: releases the object `open` may have activated.
                    let _ = unsafe { activate.ShutdownObject() };
                    reasons.push(format!("{name}: {e}"));
                }
            }
        }
        Err(EncodeError::Unavailable(reasons.join("; ")))
    }

    /// The encoder's friendly name, e.g. "NVIDIA H.264 Encoder MFT".
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `true` for a GPU encoder.
    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    /// The config the encoder was created with (bitrate as last set).
    pub fn config(&self) -> EncoderConfig {
        self.cfg
    }

    /// The next submitted frame is encoded as an IDR (with SPS + PPS).
    pub fn force_keyframe(&mut self) {
        self.force_key = true;
    }

    /// Changes the target bitrate without restarting the stream.
    pub fn set_bitrate_kbps(&mut self, kbps: u32) -> Result<(), EncodeError> {
        let kbps = kbps.max(1);
        let api = self
            .codec_api
            .as_ref()
            .ok_or_else(|| EncodeError::Failed("encoder has no ICodecAPI".to_owned()))?;
        set_u32(api, &CODECAPI_AVEncCommonMeanBitRate, kbps * 1000)
            .map_err(|e| EncodeError::Failed(format!("set bitrate: {e}")))?;
        if let Err(e) = set_u32(api, &CODECAPI_AVEncCommonMaxBitRate, peak_bps(kbps)) {
            debug!("h264: peak bitrate not changed: {e}");
        }
        self.cfg.bitrate_kbps = kbps;
        Ok(())
    }

    /// Encodes one BGRA frame (`cfg.width` × `cfg.height`, rows `stride`
    /// bytes apart). Returns the access units that came out, oldest first:
    /// normally exactly one, occasionally zero (the encoder is still busy and
    /// the unit comes with the next call).
    pub fn encode(
        &mut self,
        bgra: &[u8],
        stride: usize,
        ts_us: u64,
    ) -> Result<Vec<EncodedFrame>, EncodeError> {
        if self.d3d.is_some() {
            return Err(EncodeError::Failed(
                "this encoder takes textures (encode_texture)".to_owned(),
            ));
        }
        let (w, h) = (self.cfg.width as usize, self.cfg.height as usize);
        if stride < w * 4 || bgra.len() < stride * (h - 1) + w * 4 {
            return Err(EncodeError::Failed(format!(
                "frame buffer of {} bytes (stride {stride}) does not hold {w}x{h}",
                bgra.len()
            )));
        }
        bgra_to_nv12(bgra, w, h, stride, &mut self.nv12);
        let sample = self.input_sample(ts_us)?;
        self.submit(&sample)
    }

    /// Encodes one NV12 texture of the encoder's device (`cfg.width` ×
    /// `cfg.height`), made by [`crate::capture::gpu::create_nv12_texture`] or
    /// written by [`crate::capture::gpu::Nv12Converter`]. The texture is
    /// copied on the GPU, so the caller may reuse it at once. Output as for
    /// [`H264Encoder::encode`].
    pub fn encode_texture(
        &mut self,
        nv12: &ID3D11Texture2D,
        ts_us: u64,
    ) -> Result<Vec<EncodedFrame>, EncodeError> {
        let (w, h) = (self.cfg.width, self.cfg.height);
        let fps = self.cfg.fps;
        let Some(d3d) = self.d3d.as_mut() else {
            return Err(EncodeError::Failed(
                "encoder was not created with a D3D11 device (with_device)".to_owned(),
            ));
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture; `desc` is a live local it writes into.
        unsafe { nv12.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != (w, h) || desc.Format != DXGI_FORMAT_NV12 {
            return Err(EncodeError::Failed(format!(
                "texture is {}x{} format {}, encoder expects {w}x{h} NV12",
                desc.Width, desc.Height, desc.Format.0
            )));
        }
        let slot = d3d.free_slot(w, h)?;
        let texture = d3d.pool[slot].texture.clone();
        // SAFETY: same device, same size and format (checked above).
        unsafe { d3d.context.CopyResource(&texture, nv12) };
        d3d.pool[slot].in_flight = Some(ts_us);
        let sample = texture_sample(&texture, ts_us, fps)?;

        let out = self.submit(&sample)?;
        if let Some(d3d) = self.d3d.as_mut() {
            for frame in &out {
                for s in d3d.pool.iter_mut() {
                    if s.in_flight == Some(frame.ts_us) {
                        s.in_flight = None;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Number of textures in the input pool (texture input only).
    #[cfg(test)]
    fn pool_len(&self) -> usize {
        self.d3d.as_ref().map_or(0, |d| d.pool.len())
    }

    /// A forced keyframe (if one was asked for), then `sample` through the
    /// MFT; returns what came out.
    fn submit(&mut self, sample: &IMFSample) -> Result<Vec<EncodedFrame>, EncodeError> {
        if self.force_key {
            self.force_key = false;
            match &self.codec_api {
                Some(api) => {
                    if let Err(e) = set_u32(api, &CODECAPI_AVEncVideoForceKeyFrame, 1) {
                        warn!("h264: \"{}\" refused a forced keyframe: {e}", self.name);
                    }
                }
                None => warn!("h264: \"{}\" cannot force keyframes", self.name),
            }
        }

        if self.events.is_some() {
            self.encode_async(sample)?;
        } else {
            self.encode_sync(sample)?;
        }
        Ok(std::mem::take(&mut self.ready))
    }

    fn encode_sync(&mut self, sample: &IMFSample) -> Result<(), EncodeError> {
        // SAFETY: COM call on a live transform with a valid sample.
        match unsafe { self.transform.ProcessInput(self.input_id, sample, 0) } {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.drain_outputs()?;
                // SAFETY: as above.
                unsafe { self.transform.ProcessInput(self.input_id, sample, 0) }
                    .map_err(|e| EncodeError::Failed(format!("ProcessInput: {e}")))?;
            }
            Err(e) => return Err(EncodeError::Failed(format!("ProcessInput: {e}"))),
        }
        self.drain_outputs()
    }

    fn encode_async(&mut self, sample: &IMFSample) -> Result<(), EncodeError> {
        let deadline = Instant::now() + INPUT_WAIT;
        self.pump_events()?;
        while self.input_credits == 0 {
            if Instant::now() >= deadline {
                return Err(EncodeError::Failed(format!(
                    "\"{}\" did not ask for input within {} ms",
                    self.name,
                    INPUT_WAIT.as_millis()
                )));
            }
            std::thread::sleep(POLL_STEP);
            self.pump_events()?;
        }
        // SAFETY: COM call on a live transform with a valid sample.
        unsafe { self.transform.ProcessInput(self.input_id, sample, 0) }
            .map_err(|e| EncodeError::Failed(format!("ProcessInput: {e}")))?;
        self.input_credits -= 1;

        let before = self.ready.len();
        let deadline = Instant::now() + OUTPUT_WAIT;
        loop {
            self.pump_events()?;
            if self.ready.len() > before || Instant::now() >= deadline {
                return Ok(());
            }
            std::thread::sleep(POLL_STEP);
        }
    }

    /// Async MFTs: handles every queued event without blocking.
    fn pump_events(&mut self) -> Result<(), EncodeError> {
        let Some(events) = self.events.clone() else {
            return Ok(());
        };
        loop {
            // SAFETY: COM call on the transform's own event generator.
            let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(EncodeError::Failed(format!("GetEvent: {e}"))),
            };
            // SAFETY: reading the type of an event we own.
            let kind = unsafe { event.GetType() }
                .map_err(|e| EncodeError::Failed(format!("event type: {e}")))?;
            if kind == METransformNeedInput.0 as u32 {
                self.input_credits += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                self.drain_one()?;
            }
        }
    }

    /// Sync MFTs: collects output until the encoder wants more input.
    fn drain_outputs(&mut self) -> Result<(), EncodeError> {
        while self.drain_one()? {}
        Ok(())
    }

    /// One `ProcessOutput`. `Ok(false)` when the encoder needs more input.
    fn drain_one(&mut self) -> Result<bool, EncodeError> {
        loop {
            let provided = if self.provides_samples {
                None
            } else {
                Some(output_sample(self.output_size)?)
            };
            let mut buffer = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(provided),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            // SAFETY: one output buffer for our single output stream; the
            // sample and event collection are taken back out (and released)
            // right after the call whatever its result.
            let result = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status)
            };
            // SAFETY: each ManuallyDrop field is taken exactly once.
            let sample = unsafe { ManuallyDrop::take(&mut buffer.pSample) };
            // SAFETY: as above.
            drop(unsafe { ManuallyDrop::take(&mut buffer.pEvents) });
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        let frame = self.read_output(&sample)?;
                        self.ready.push(frame);
                    }
                    return Ok(true);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    debug!("h264: \"{}\" changed its output type", self.name);
                    self.renegotiate_output()?;
                }
                Err(e) => return Err(EncodeError::Failed(format!("ProcessOutput: {e}"))),
            }
        }
    }

    fn renegotiate_output(&mut self) -> Result<(), EncodeError> {
        let fail =
            |what: &str, e: windows::core::Error| EncodeError::Failed(format!("{what}: {e}"));
        // SAFETY: COM calls on a live transform.
        unsafe {
            let t = self
                .transform
                .GetOutputAvailableType(self.output_id, 0)
                .map_err(|e| fail("GetOutputAvailableType", e))?;
            self.transform
                .SetOutputType(self.output_id, &t, 0)
                .map_err(|e| fail("SetOutputType", e))?;
            let info = self
                .transform
                .GetOutputStreamInfo(self.output_id)
                .map_err(|e| fail("GetOutputStreamInfo", e))?;
            self.provides_samples = provides_samples(info.dwFlags);
            self.output_size = info.cbSize;
            let header = sequence_header(&t);
            if !header.is_empty() {
                self.seq_header = header;
            }
        }
        Ok(())
    }

    fn input_sample(&self, ts_us: u64) -> Result<IMFSample, EncodeError> {
        let fail =
            |what: &str, e: windows::core::Error| EncodeError::Failed(format!("{what}: {e}"));
        let len = self.nv12.len() as u32;
        // SAFETY: the buffer is locked for exactly `len` bytes, written, and
        // unlocked before it is handed to the sample.
        unsafe {
            let buffer = MFCreateMemoryBuffer(len).map_err(|e| fail("MFCreateMemoryBuffer", e))?;
            let mut ptr = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| fail("Lock", e))?;
            std::ptr::copy_nonoverlapping(self.nv12.as_ptr(), ptr, self.nv12.len());
            buffer.Unlock().map_err(|e| fail("Unlock", e))?;
            buffer
                .SetCurrentLength(len)
                .map_err(|e| fail("SetCurrentLength", e))?;
            let sample = MFCreateSample().map_err(|e| fail("MFCreateSample", e))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| fail("AddBuffer", e))?;
            sample
                .SetSampleTime((ts_us * 10) as i64)
                .map_err(|e| fail("SetSampleTime", e))?;
            sample
                .SetSampleDuration(10_000_000 / self.cfg.fps as i64)
                .map_err(|e| fail("SetSampleDuration", e))?;
            Ok(sample)
        }
    }

    fn read_output(&self, sample: &IMFSample) -> Result<EncodedFrame, EncodeError> {
        let fail =
            |what: &str, e: windows::core::Error| EncodeError::Failed(format!("{what}: {e}"));
        // SAFETY: the contiguous buffer is locked, `len` bytes copied out of
        // it, then unlocked.
        let (mut data, ts) = unsafe {
            let buffer = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| fail("ConvertToContiguousBuffer", e))?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .map_err(|e| fail("Lock", e))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock().map_err(|e| fail("Unlock", e))?;
            (data, sample.GetSampleTime().unwrap_or(0))
        };
        let keyframe = is_idr(&data);
        if keyframe && !has_parameter_sets(&data) && !self.seq_header.is_empty() {
            let mut with_header = self.seq_header.clone();
            with_header.extend_from_slice(&data);
            data = with_header;
        }
        Ok(EncodedFrame {
            data,
            keyframe,
            ts_us: (ts.max(0) / 10) as u64,
        })
    }

    /// Activates and configures one candidate MFT.
    fn open(
        activate: &IMFActivate,
        hardware: bool,
        cfg: EncoderConfig,
        manager: Option<&IMFDXGIDeviceManager>,
    ) -> Result<Opened, EncodeError> {
        let fail =
            |what: &str, e: windows::core::Error| EncodeError::Failed(format!("{what}: {e}"));
        // SAFETY: COM calls on objects created here; nothing outlives them
        // except what is returned in `Opened`.
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| fail("ActivateObject", e))?;

            let mut events = None;
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(|e| fail("async unlock", e))?;
                    events = Some(
                        transform
                            .cast::<IMFMediaEventGenerator>()
                            .map_err(|e| fail("event generator", e))?,
                    );
                }
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // Texture input: the MFT must take D3D11 surfaces, and gets the
            // device before any media type is set.
            if let Some(manager) = manager {
                let aware = transform
                    .GetAttributes()
                    .map(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0)
                    .unwrap_or(false);
                if !aware {
                    return Err(EncodeError::Failed("not D3D11-aware".to_owned()));
                }
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                    .map_err(|e| fail("SET_D3D_MANAGER", e))?;
            }

            let (input_id, output_id) = stream_ids(&transform);
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                // Best effort: not every encoder supports every knob.
                // Peak-constrained VBR, not CBR: CBR spends the whole budget
                // even on unchanged frames (measured NVENC 8.4 KB vs 4.4 KB
                // per static 720p frame at 2 Mbps; ADR-0009 §1).
                let knobs: [(&GUID, VARIANT, &str); 5] = [
                    (
                        &CODECAPI_AVLowLatencyMode,
                        variant_bool(true),
                        "low latency",
                    ),
                    (
                        &CODECAPI_AVEncCommonRateControlMode,
                        variant_u32(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
                        "peak-constrained VBR",
                    ),
                    (
                        &CODECAPI_AVEncCommonMeanBitRate,
                        variant_u32(cfg.bitrate_kbps * 1000),
                        "bitrate",
                    ),
                    (
                        &CODECAPI_AVEncCommonMaxBitRate,
                        variant_u32(peak_bps(cfg.bitrate_kbps)),
                        "peak bitrate",
                    ),
                    (
                        &CODECAPI_AVEncMPVGOPSize,
                        variant_u32(cfg.gop_frames),
                        "GOP size",
                    ),
                ];
                for (key, value, what) in knobs {
                    if let Err(e) = api.SetValue(key, &value) {
                        debug!("h264: {what} not set: {e}");
                    }
                }
            }

            let frame_size = ((cfg.width as u64) << 32) | cfg.height as u64;
            let frame_rate = ((cfg.fps as u64) << 32) | 1;
            let square = (1u64 << 32) | 1;

            let output = MFCreateMediaType().map_err(|e| fail("MFCreateMediaType", e))?;
            set_video_type(&output, &MFVideoFormat_H264, frame_size, frame_rate, square)
                .map_err(|e| fail("output type", e))?;
            output
                .SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps * 1000)
                .map_err(|e| fail("output bitrate", e))?;
            output
                .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)
                .map_err(|e| fail("output profile", e))?;
            transform
                .SetOutputType(output_id, &output, 0)
                .map_err(|e| fail("SetOutputType", e))?;

            let input = MFCreateMediaType().map_err(|e| fail("MFCreateMediaType", e))?;
            set_video_type(&input, &MFVideoFormat_NV12, frame_size, frame_rate, square)
                .map_err(|e| fail("input type", e))?;
            transform
                .SetInputType(input_id, &input, 0)
                .map_err(|e| fail("SetInputType (NV12)", e))?;

            // Some encoders only take the bitrate once the types are set.
            if let Some(api) = &codec_api {
                let _ = set_u32(
                    api,
                    &CODECAPI_AVEncCommonMeanBitRate,
                    cfg.bitrate_kbps * 1000,
                );
            }

            let info = transform
                .GetOutputStreamInfo(output_id)
                .map_err(|e| fail("GetOutputStreamInfo", e))?;
            let seq_header = transform
                .GetOutputCurrentType(output_id)
                .map(|t| sequence_header(&t))
                .unwrap_or_default();

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| fail("begin streaming", e))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| fail("start of stream", e))?;

            debug!(
                "h264: opened \"{}\" ({}, {}) streams in={input_id} out={output_id}, \
                 provides samples: {}, header {} bytes",
                friendly_name(activate),
                if hardware { "hardware" } else { "software" },
                if events.is_some() { "async" } else { "sync" },
                provides_samples(info.dwFlags),
                seq_header.len()
            );
            Ok(Opened {
                transform,
                codec_api,
                events,
                input_id,
                output_id,
                provides_samples: provides_samples(info.dwFlags),
                output_size: info.cbSize,
                seq_header,
            })
        }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        // SAFETY: COM calls on live objects; errors are irrelevant on the
        // way out. The runtime field is released after this, last.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

impl std::fmt::Debug for H264Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H264Encoder")
            .field("name", &self.name)
            .field("hardware", &self.hardware)
            .field("cfg", &self.cfg)
            .finish()
    }
}

/// What `open` hands back.
struct Opened {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    events: Option<IMFMediaEventGenerator>,
    input_id: u32,
    output_id: u32,
    provides_samples: bool,
    output_size: u32,
    seq_header: Vec<u8>,
}

/// H.264 encoders taking NV12, in Media Foundation's preferred order.
fn enumerate(flags: MFT_ENUM_FLAG) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MFTEnumEx fills `array` with `count` owned IMFActivate
    // pointers allocated with CoTaskMemAlloc; each is moved out (`take`) and
    // the array itself freed with CoTaskMemFree.
    unsafe {
        if let Err(e) = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            &mut array,
            &mut count,
        ) {
            debug!("h264: MFTEnumEx({:#x}) failed: {e}", flags.0);
            return Vec::new();
        }
        if array.is_null() {
            return Vec::new();
        }
        let list = std::slice::from_raw_parts_mut(array, count as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        CoTaskMemFree(Some(array as *const _));
        list
    }
}

/// Hardware H.264 encoders taking NV12 on the adapter named in `attributes`
/// (`MFT_ENUM_ADAPTER_LUID`), in Media Foundation's preferred order.
fn enumerate_on_adapter(attributes: &IMFAttributes) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: as in `enumerate`: MFTEnum2 hands back `count` owned pointers
    // in a CoTaskMemAlloc'd array; each is moved out and the array freed.
    unsafe {
        if let Err(e) = MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            attributes,
            &mut array,
            &mut count,
        ) {
            debug!("h264: MFTEnum2 failed: {e}");
            return Vec::new();
        }
        if array.is_null() {
            return Vec::new();
        }
        let list = std::slice::from_raw_parts_mut(array, count as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        CoTaskMemFree(Some(array as *const _));
        list
    }
}

/// A sample wrapping one NV12 texture (subresource 0).
fn texture_sample(
    texture: &ID3D11Texture2D,
    ts_us: u64,
    fps: u32,
) -> Result<IMFSample, EncodeError> {
    let fail = |what: &str, e: windows::core::Error| EncodeError::Failed(format!("{what}: {e}"));
    // SAFETY: COM calls on objects created here; the buffer holds its own
    // reference to the texture.
    unsafe {
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)
            .map_err(|e| fail("MFCreateDXGISurfaceBuffer", e))?;
        let len = buffer
            .cast::<IMF2DBuffer>()
            .and_then(|b| b.GetContiguousLength())
            .map_err(|e| fail("GetContiguousLength", e))?;
        buffer
            .SetCurrentLength(len)
            .map_err(|e| fail("SetCurrentLength", e))?;
        let sample = MFCreateSample().map_err(|e| fail("MFCreateSample", e))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|e| fail("AddBuffer", e))?;
        sample
            .SetSampleTime((ts_us * 10) as i64)
            .map_err(|e| fail("SetSampleTime", e))?;
        sample
            .SetSampleDuration(10_000_000 / i64::from(fps.max(1)))
            .map_err(|e| fail("SetSampleDuration", e))?;
        Ok(sample)
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: GetAllocatedString returns a CoTaskMemAlloc'd string that we
    // copy and free.
    unsafe {
        if activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len)
            .is_err()
        {
            return "unnamed H.264 encoder".to_owned();
        }
        let name = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        name
    }
}

/// Input/output stream ids; most MFTs number them from 0 and answer
/// `E_NOTIMPL` to `GetStreamIDs`.
fn stream_ids(transform: &IMFTransform) -> (u32, u32) {
    let mut input = [0u32];
    let mut output = [0u32];
    // SAFETY: one id each, matching our single input and output stream.
    match unsafe { transform.GetStreamIDs(&mut input, &mut output) } {
        Ok(()) => (input[0], output[0]),
        Err(_) => (0, 0),
    }
}

fn set_video_type(
    t: &IMFMediaType,
    subtype: &GUID,
    frame_size: u64,
    frame_rate: u64,
    aspect: u64,
) -> windows::core::Result<()> {
    // SAFETY: attribute writes on a media type we own.
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, aspect)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    }
    Ok(())
}

/// SPS + PPS from `MF_MT_MPEG_SEQUENCE_HEADER`, if the encoder publishes
/// them in Annex-B form (an `avcC` record would start with 0x01: ignored).
fn sequence_header(t: &IMFMediaType) -> Vec<u8> {
    // SAFETY: blob read into a buffer of the size the attribute reports.
    unsafe {
        let Ok(size) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
            return Vec::new();
        };
        let mut blob = vec![0u8; size as usize];
        if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)
            .is_err()
        {
            return Vec::new();
        }
        if has_parameter_sets(&blob) {
            blob
        } else {
            Vec::new()
        }
    }
}

/// Peak bitrate allowed around a `kbps` mean: 1.5x (ADR-0009 §1).
fn peak_bps(kbps: u32) -> u32 {
    kbps.saturating_mul(1500)
}

fn provides_samples(flags: u32) -> bool {
    flags
        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
        != 0
}

fn output_sample(size: u32) -> Result<IMFSample, EncodeError> {
    let fail = |what: &str, e: windows::core::Error| EncodeError::Failed(format!("{what}: {e}"));
    // Enough for any access unit we produce; the MFT reports 0 when it does
    // not care.
    let size = size.max(4 << 20);
    // SAFETY: fresh MF objects, owned by the returned sample.
    unsafe {
        let buffer = MFCreateMemoryBuffer(size).map_err(|e| fail("MFCreateMemoryBuffer", e))?;
        let sample = MFCreateSample().map_err(|e| fail("MFCreateSample", e))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|e| fail("AddBuffer", e))?;
        Ok(sample)
    }
}

fn variant_u32(value: u32) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: `vt` names the union member written next (`ulVal`).
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = value;
    }
    v
}

fn variant_bool(value: bool) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: `vt` names the union member written next (`boolVal`).
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_BOOL::from(value);
    }
    v
}

fn set_u32(api: &ICodecAPI, key: &GUID, value: u32) -> windows::core::Result<()> {
    let v = variant_u32(value);
    // SAFETY: `v` is a VT_UI4 VARIANT that outlives the call.
    unsafe { api.SetValue(key, &v) }
}

#[cfg(test)]
mod tests {
    use super::super::{EncoderConfig, nal_type, nal_units};
    use super::*;

    const W: u32 = 1280;
    const H: u32 = 720;

    /// A desktop-like picture: soft gradient plus a few hard-edged boxes,
    /// with a 64×64 square that moves when `moving` is set.
    fn picture(frame: u32, moving: bool) -> Vec<u8> {
        let (w, h) = (W as usize, H as usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                px[i] = (x * 255 / w) as u8;
                px[i + 1] = (y * 255 / h) as u8;
                px[i + 2] = 200;
                px[i + 3] = 255;
                if (x / 160 + y / 90) % 5 == 0 {
                    px[i..i + 3].copy_from_slice(&[240, 240, 240]);
                }
            }
        }
        let offset = if moving {
            (frame as usize * 8) % (w - 64)
        } else {
            100
        };
        for y in 300..364 {
            for x in offset..offset + 64 {
                let i = (y * w + x) * 4;
                px[i..i + 3].copy_from_slice(&[20, 20, 220]);
            }
        }
        px
    }

    /// Feeds `frames` pictures, forcing a keyframe before frame `force_at`.
    /// Returns the encoder's name/kind and every access unit, in order.
    fn run(
        allow_hardware: bool,
        frames: u32,
        moving: bool,
        force_at: Option<u32>,
    ) -> Option<(String, bool, Vec<EncodedFrame>)> {
        let cfg = EncoderConfig {
            gop_frames: 600,
            allow_hardware,
            ..EncoderConfig::new(W, H, 30)
        };
        let mut enc = match H264Encoder::new(cfg) {
            Ok(e) => e,
            Err(EncodeError::Unavailable(m)) => {
                eprintln!("skipped: no H.264 encoder here ({m})");
                return None;
            }
            Err(e) => panic!("encoder creation failed: {e}"),
        };
        let mut out = Vec::new();
        for n in 0..frames {
            if Some(n) == force_at {
                enc.force_keyframe();
            }
            let px = picture(n, moving);
            out.extend(enc.encode(&px, W as usize * 4, n as u64 * 33_333).unwrap());
        }
        Some((enc.name().to_owned(), enc.is_hardware(), out))
    }

    fn check_keyframes(label: &str, frames: &[EncodedFrame]) {
        assert!(
            frames.len() > 31,
            "{label}: only {} access units out of 60",
            frames.len()
        );
        let first = &frames[0];
        let kinds: Vec<u8> = nal_units(&first.data).iter().map(|n| n.kind).collect();
        assert!(
            first.keyframe,
            "{label}: first unit is not an IDR ({kinds:?})"
        );
        assert!(
            kinds.contains(&nal_type::SPS),
            "{label}: no SPS in the first unit ({kinds:?})"
        );
        assert!(
            kinds.contains(&nal_type::PPS),
            "{label}: no PPS in the first unit ({kinds:?})"
        );
        for (i, f) in frames.iter().enumerate().take(30).skip(1) {
            assert!(!f.keyframe, "{label}: unforced IDR at unit {i}");
        }
        let forced = &frames[30];
        assert!(
            forced.keyframe,
            "{label}: forced keyframe missing at unit 30"
        );
        assert!(
            has_parameter_sets(&forced.data),
            "{label}: forced IDR without SPS/PPS"
        );
        for f in frames.iter().filter(|f| f.keyframe) {
            assert!(
                has_parameter_sets(&f.data),
                "{label}: an IDR without SPS/PPS"
            );
        }
    }

    fn check_static_size(label: &str, frames: &[EncodedFrame]) {
        let p: Vec<usize> = frames
            .iter()
            .filter(|f| !f.keyframe)
            .map(|f| f.data.len())
            .collect();
        assert!(!p.is_empty(), "{label}: no P-frames");
        let avg = p.iter().sum::<usize>() / p.len();
        eprintln!(
            "{label}: IDR {} bytes, {} P-frames, average {avg} bytes, max {}",
            frames[0].data.len(),
            p.len(),
            p.iter().max().unwrap()
        );
        assert!(
            avg < 5 * 1024,
            "{label}: static P-frames average {avg} bytes (>= 5 KB)"
        );
    }

    #[test]
    fn software_encoder_keyframes_and_forced_idr() {
        if let Some((name, hw, frames)) = run(false, 60, true, Some(30)) {
            assert!(!hw, "software-only run picked a hardware encoder");
            eprintln!("software encoder: {name}");
            check_keyframes(&name, &frames);
        }
    }

    #[test]
    fn preferred_encoder_keyframes_and_forced_idr() {
        if let Some((name, hw, frames)) = run(true, 60, true, Some(30)) {
            eprintln!("preferred encoder: {name} (hardware: {hw})");
            check_keyframes(&name, &frames);
        }
    }

    #[test]
    fn software_static_screen_p_frames_are_small() {
        if let Some((name, _, frames)) = run(false, 60, false, None) {
            check_static_size(&name, &frames);
        }
    }

    #[test]
    fn preferred_static_screen_p_frames_are_small() {
        if let Some((name, _, frames)) = run(true, 60, false, None) {
            check_static_size(&name, &frames);
        }
    }

    #[test]
    fn bitrate_changes_mid_stream_without_a_new_keyframe() {
        let cfg = EncoderConfig {
            gop_frames: 600,
            ..EncoderConfig::new(W, H, 30)
        };
        let Ok(mut enc) = H264Encoder::new(cfg) else {
            eprintln!("skipped: no H.264 encoder here");
            return;
        };
        let mut out = Vec::new();
        for n in 0..20 {
            if n == 10 {
                enc.set_bitrate_kbps(500).expect("bitrate change refused");
                assert_eq!(enc.config().bitrate_kbps, 500);
            }
            out.extend(
                enc.encode(&picture(n, true), W as usize * 4, n as u64 * 33_333)
                    .unwrap(),
            );
        }
        assert!(out.len() >= 15, "only {} units", out.len());
        assert_eq!(
            out.iter().filter(|f| f.keyframe).count(),
            1,
            "bitrate change forced an IDR"
        );
    }

    #[test]
    fn bad_config_and_short_buffer_are_rejected() {
        assert!(matches!(
            H264Encoder::new(EncoderConfig::new(641, 480, 30)),
            Err(EncodeError::InvalidConfig(_))
        ));
        let Ok(mut enc) = H264Encoder::new(EncoderConfig::new(640, 480, 30)) else {
            eprintln!("skipped: no H.264 encoder here");
            return;
        };
        assert!(matches!(
            enc.encode(&[0u8; 100], 640 * 4, 0),
            Err(EncodeError::Failed(_))
        ));
    }
    /// Texture input (GPU-2): an encoder on the default adapter and a
    /// converter that turns each [`picture`] into the NV12 texture it eats.
    struct TextureRig {
        device: ID3D11Device,
        enc: H264Encoder,
        conv: crate::capture::gpu::Nv12Converter,
    }

    impl TextureRig {
        fn new(cfg: EncoderConfig) -> Option<TextureRig> {
            let (device, _) = match crate::capture::gpu::create_device() {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("skipped: no hardware D3D11 device ({e})");
                    return None;
                }
            };
            let enc = match H264Encoder::with_device(cfg, &device) {
                Ok(e) => e,
                Err(EncodeError::Unavailable(m)) => {
                    eprintln!("skipped: no texture-input H.264 encoder here ({m})");
                    return None;
                }
                Err(e) => panic!("texture encoder creation failed: {e}"),
            };
            let conv = match crate::capture::gpu::Nv12Converter::new(
                &device,
                (cfg.width, cfg.height),
                (cfg.width, cfg.height),
            ) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("skipped: no video processor here ({e})");
                    return None;
                }
            };
            Some(TextureRig { device, enc, conv })
        }

        /// Picture `n` → BGRA texture → NV12 (GPU) → encoder.
        fn feed(&mut self, n: u32, moving: bool) -> Vec<EncodedFrame> {
            let bgra =
                crate::capture::gpu::testing::upload_bgra(&self.device, W, H, &picture(n, moving));
            let nv12 = self.conv.convert(&bgra).expect("GPU convert").clone();
            self.enc
                .encode_texture(&nv12, u64::from(n) * 33_333)
                .expect("encode_texture")
        }
    }

    fn texture_cfg() -> EncoderConfig {
        EncoderConfig {
            gop_frames: 600,
            ..EncoderConfig::new(W, H, 30)
        }
    }

    /// `ffmpeg` decodes the Annex-B stream without a single error; `None`
    /// when ffmpeg is not installed.
    fn ffmpeg_decodes_cleanly(label: &str, frames: &[EncodedFrame]) -> Option<bool> {
        let path =
            std::env::temp_dir().join(format!("deskmate-{label}-{}.h264", std::process::id()));
        let stream: Vec<u8> = frames.iter().flat_map(|f| f.data.iter().copied()).collect();
        std::fs::write(&path, stream).expect("write the stream");
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "h264", "-i"])
            .arg(&path)
            .args(["-f", "null", "-"])
            .output();
        let _ = std::fs::remove_file(&path);
        let out = out.ok()?;
        let errors = String::from_utf8_lossy(&out.stderr);
        if !errors.trim().is_empty() {
            eprintln!("{label}: ffmpeg says: {errors}");
        }
        Some(out.status.success() && errors.trim().is_empty())
    }

    #[test]
    fn texture_encoder_keyframes_forced_idr_and_a_clean_stream() {
        let Some(mut rig) = TextureRig::new(texture_cfg()) else {
            return;
        };
        assert!(rig.enc.is_hardware());
        let mut frames = Vec::new();
        for n in 0..60 {
            if n == 30 {
                rig.enc.force_keyframe();
            }
            frames.extend(rig.feed(n, true));
        }
        let name = format!("{} (texture)", rig.enc.name());
        eprintln!("texture encoder: {name}, input pool {}", rig.enc.pool_len());
        check_keyframes(&name, &frames);
        assert!(
            rig.enc.pool_len() <= 3,
            "input pool grew to {} textures",
            rig.enc.pool_len()
        );
        match ffmpeg_decodes_cleanly("texture", &frames) {
            Some(clean) => assert!(clean, "ffmpeg found errors in the texture stream"),
            None => eprintln!("ffmpeg not found: decode check skipped"),
        }
    }

    #[test]
    fn texture_encoder_static_screen_p_frames_are_small() {
        let Some(mut rig) = TextureRig::new(texture_cfg()) else {
            return;
        };
        let frames: Vec<EncodedFrame> = (0..60).flat_map(|n| rig.feed(n, false)).collect();
        check_static_size("texture", &frames);
    }

    #[test]
    fn texture_encoder_bitrate_changes_without_a_new_keyframe() {
        let Some(mut rig) = TextureRig::new(texture_cfg()) else {
            return;
        };
        let mut out = Vec::new();
        for n in 0..20 {
            if n == 10 {
                rig.enc
                    .set_bitrate_kbps(500)
                    .expect("bitrate change refused");
                assert_eq!(rig.enc.config().bitrate_kbps, 500);
            }
            out.extend(rig.feed(n, true));
        }
        assert!(out.len() >= 15, "only {} units", out.len());
        assert_eq!(
            out.iter().filter(|f| f.keyframe).count(),
            1,
            "bitrate change forced an IDR"
        );
    }

    #[test]
    fn texture_and_memory_input_do_not_mix() {
        let Some(mut rig) = TextureRig::new(texture_cfg()) else {
            return;
        };
        assert!(matches!(
            rig.enc.encode(&picture(0, false), W as usize * 4, 0),
            Err(EncodeError::Failed(_))
        ));
        let small =
            crate::capture::gpu::create_nv12_texture(&rig.device, 640, 360).expect("NV12 texture");
        assert!(matches!(
            rig.enc.encode_texture(&small, 0),
            Err(EncodeError::Failed(_))
        ));
        let bgra = crate::capture::gpu::testing::upload_bgra(&rig.device, W, H, &picture(0, false));
        assert!(
            matches!(
                rig.enc.encode_texture(&bgra, 0),
                Err(EncodeError::Failed(_))
            ),
            "a BGRA texture was taken as NV12"
        );
        if let Ok(mut memory) = H264Encoder::new(EncoderConfig::new(W, H, 30)) {
            let nv12 =
                crate::capture::gpu::create_nv12_texture(&rig.device, W, H).expect("NV12 texture");
            assert!(matches!(
                memory.encode_texture(&nv12, 0),
                Err(EncodeError::Failed(_))
            ));
        }
    }

    #[test]
    fn no_texture_encoder_without_a_hardware_one_on_that_adapter() {
        let Ok((device, _)) = crate::capture::gpu::create_device() else {
            eprintln!("skipped: no hardware D3D11 device");
            return;
        };
        let software_only = EncoderConfig {
            allow_hardware: false,
            ..texture_cfg()
        };
        assert!(matches!(
            H264Encoder::with_device(software_only, &device),
            Err(EncodeError::Unavailable(_))
        ));

        // WARP (the software rasteriser) is an adapter of its own, and no
        // hardware encoder lives on it.
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
        };
        let mut warp: Option<ID3D11Device> = None;
        // SAFETY: the out-pointer is a live local; no adapter with the WARP
        // driver type is the documented way to ask for WARP.
        let made = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut warp),
                None,
                None,
            )
        };
        let (Ok(()), Some(warp)) = (made, warp) else {
            eprintln!("WARP not available: second half skipped");
            return;
        };
        match H264Encoder::with_device(texture_cfg(), &warp) {
            Err(EncodeError::Unavailable(m)) => eprintln!("WARP: {m}"),
            Ok(enc) => panic!("\"{}\" accepted a WARP device", enc.name()),
            Err(e) => panic!("WARP gave {e}, not Unavailable"),
        }
    }

    /// CPU time this process has used so far (user + kernel), in µs.
    fn process_cpu_us() -> u64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: the pseudo handle of the current process needs no closing,
        // and all four out-pointers are valid FILETIMEs on this stack.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }
            .expect("GetProcessTimes");
        let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) / 10;
        t(k) + t(u)
    }

    /// H264-7 measurement, run by hand:
    /// `cargo test -p deskmate-core --release -- --ignored --nocapture encoder_cost`.
    /// 1920×1080 desktop-like pictures where a 640×360 region changes every
    /// frame (a video window on a still desktop), 300 frames at 30 fps.
    /// Prints CPU and wall time per frame for: the CPU downscale from a
    /// 2560×1440 desktop, the same scale + NV12 on the GPU (Video Processor,
    /// GPU-1), BGRA → NV12 alone, each
    /// encoder (conversion included), the hardware encoder fed NV12 textures
    /// converted on the GPU (GPU-2), and JPEG q70 for comparison.
    #[test]
    #[ignore = "measurement, not a check"]
    fn encoder_cost() {
        const BW: usize = 1920;
        const BH: usize = 1080;
        const N: u32 = 300;
        let mut base = vec![0u8; BW * BH * 4];
        for y in 0..BH {
            for x in 0..BW {
                let i = (y * BW + x) * 4;
                let g = 200 - ((x + y) / 40) as u8 % 40;
                base[i..i + 4].copy_from_slice(&[g, g, g.saturating_add(10), 255]);
            }
        }
        // 30 distinct pictures, reused in a loop (generation is not measured).
        let pictures: Vec<Vec<u8>> = (0..30u32)
            .map(|n| {
                let mut px = base.clone();
                for y in 200..560 {
                    for x in 300..940 {
                        let i = (y * BW + x) * 4;
                        let v = ((x as u32 * 3 + y as u32 * 5 + n * 11) % 256) as u8;
                        px[i..i + 4].copy_from_slice(&[v, v.wrapping_mul(3), 255 - v, 255]);
                    }
                }
                px
            })
            .collect();

        let measure = |label: &str, f: &mut dyn FnMut(u32) -> usize| {
            let (cpu0, wall0) = (process_cpu_us(), std::time::Instant::now());
            let mut bytes = 0usize;
            for n in 0..N {
                bytes += f(n);
            }
            let cpu = process_cpu_us() - cpu0;
            let wall = wall0.elapsed().as_micros() as u64;
            eprintln!(
                "{label:<34} cpu {:>6.2} ms/frame  wall {:>6.2} ms/frame  out {:>6} B/frame  ({:.0} kbit/s at 30 fps)",
                cpu as f64 / f64::from(N) / 1000.0,
                wall as f64 / f64::from(N) / 1000.0,
                bytes / N as usize,
                bytes as f64 * 8.0 / f64::from(N) * 30.0 / 1000.0
            );
        };

        // CPU downscale of the captured desktop (2560×1440) to the stream size.
        let big = vec![128u8; 2560 * 1440 * 4];
        let mut scaled = Vec::new();
        for (dw, dh) in [(1920u16, 1080u16), (1280, 720)] {
            measure(&format!("scale 2560x1440 -> {dw}x{dh} (CPU)"), &mut |_| {
                crate::capture::mjpeg::scale_bgra(&big, 2560, 1440, dw, dh, &mut scaled);
                scaled.len()
            });
        }
        // The same work on the GPU (ADR-0010): scale + BGRA -> NV12 in one
        // VideoProcessorBlt, waiting for the GPU after every frame.
        if let Ok((device, context)) = crate::capture::gpu::create_device() {
            use crate::capture::gpu::{Nv12Converter, testing};
            let texture = testing::upload_bgra(&device, 2560, 1440, &big);
            for (dw, dh) in [(1920u32, 1080u32), (1280, 720)] {
                let Ok(mut conv) = Nv12Converter::new(&device, (2560, 1440), (dw, dh)) else {
                    eprintln!("skipped: no video processor for {dw}x{dh}");
                    continue;
                };
                measure(
                    &format!("scale+NV12 2560x1440 -> {dw}x{dh} (GPU)"),
                    &mut |_| {
                        conv.convert(&texture).expect("GPU convert");
                        testing::finish(&device, &context);
                        0
                    },
                );
            }
        }
        let mut nv12 = Vec::new();
        measure("BGRA -> NV12 (CPU) only", &mut |n| {
            bgra_to_nv12(&pictures[n as usize % 30], BW, BH, BW * 4, &mut nv12);
            nv12.len()
        });
        for allow_hardware in [true, false] {
            let cfg = EncoderConfig {
                gop_frames: 120,
                allow_hardware,
                ..EncoderConfig::new(BW as u32, BH as u32, 30)
            };
            let Ok(mut enc) = H264Encoder::new(cfg) else {
                eprintln!("skipped: no encoder (hardware allowed: {allow_hardware})");
                continue;
            };
            let label = format!(
                "H.264 {} ({})",
                if enc.is_hardware() { "hw" } else { "sw" },
                enc.name()
            );
            let mut late = 0u32;
            measure(&label, &mut |n| {
                let out = enc
                    .encode(&pictures[n as usize % 30], BW * 4, u64::from(n) * 33_333)
                    .unwrap();
                // An access unit for an earlier picture: the encoder held one.
                late += out
                    .iter()
                    .filter(|f| f.ts_us != u64::from(n) * 33_333)
                    .count() as u32;
                out.iter().map(|f| f.data.len()).sum()
            });
            eprintln!("  {late} of {N} access units came out one call late (held by the encoder)");
        }
        // Texture input (GPU-2): the same pictures as BGRA textures (what the
        // capture hands over), BGRA -> NV12 on the GPU, then the encoder
        // straight from the texture. No pixel crosses to the CPU.
        if let Ok((device, _)) = crate::capture::gpu::create_device() {
            use crate::capture::gpu::{Nv12Converter, testing};
            let cfg = EncoderConfig {
                gop_frames: 120,
                ..EncoderConfig::new(BW as u32, BH as u32, 30)
            };
            match (
                H264Encoder::with_device(cfg, &device),
                Nv12Converter::new(&device, (BW as u32, BH as u32), (BW as u32, BH as u32)),
            ) {
                (Ok(mut enc), Ok(mut conv)) => {
                    let textures: Vec<_> = pictures
                        .iter()
                        .map(|p| testing::upload_bgra(&device, BW as u32, BH as u32, p))
                        .collect();
                    let label = format!("H.264 hw texture ({})", enc.name());
                    let mut late = 0u32;
                    measure(&label, &mut |n| {
                        let nv12 = conv
                            .convert(&textures[n as usize % 30])
                            .expect("GPU convert")
                            .clone();
                        let out = enc
                            .encode_texture(&nv12, u64::from(n) * 33_333)
                            .expect("encode_texture");
                        late += out
                            .iter()
                            .filter(|f| f.ts_us != u64::from(n) * 33_333)
                            .count() as u32;
                        out.iter().map(|f| f.data.len()).sum()
                    });
                    eprintln!(
                        "  {late} of {N} access units came out one call late; input pool {}",
                        enc.pool_len()
                    );
                }
                (Err(e), _) => eprintln!("skipped texture path: {e}"),
                (_, Err(e)) => eprintln!("skipped texture path: {e}"),
            }
        }
        measure("JPEG q70 (jpeg-encoder)", &mut |n| {
            crate::capture::mjpeg::encode_bgra(&pictures[n as usize % 30], BW as u16, BH as u16, 70)
                .unwrap()
                .len()
        });
    }
}
