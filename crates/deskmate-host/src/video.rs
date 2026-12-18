//! The host's outgoing video: which codec each captured frame leaves in
//! (ADR-0009).
//!
//! The capture source hands out JPEG (lock-screen helper, or a source that
//! cannot do otherwise) or packed BGRA ([`RAW_BGRA`]) once the session asked
//! for it with `FrameSource::set_raw`. [`VideoPipeline::process`] turns a BGRA
//! frame into H.264 when the viewer announced `caps::H264` and an encoder
//! works, else into JPEG, and stamps every outgoing frame with one increasing
//! `frame_seq`, whatever its codec.
//!
//! Fallback rules:
//! * no encoder on this machine, or one that fails mid-stream → JPEG for the
//!   rest of the session (one `warn!` line);
//! * a frame size the encoder cannot take (odd width or height) → JPEG for
//!   that frame only;
//! * the first H.264 frame after a JPEG one (unlock, fallback, start) is an
//!   IDR, and so is the first one after a `KEYFRAME_REQUEST`.

use deskmate_core::capture::mjpeg::encode_bgra;
use deskmate_core::capture::{Frame, RAW_BGRA};
use deskmate_core::protocol::msg::{VideoConfig, codec};
use deskmate_core::video::config_for;
use deskmate_core::video::h264::{
    self, DEFAULT_BITRATE_KBPS, EncodeError, EncoderConfig, GOP_SECONDS,
};

/// Per-session state of the outgoing video. Not `Send` on Windows (the Media
/// Foundation encoder lives on the session thread).
pub struct VideoPipeline {
    /// The viewer takes H.264 and no encoder has failed yet.
    h264: bool,
    fps: u8,
    /// Current quality (25..85); JPEG quality and, once changed, the source
    /// of the H.264 bitrate.
    quality: u8,
    bitrate_kbps: u32,
    seq: u32,
    /// The last frame sent was not H.264: the next H.264 frame must be an IDR.
    after_other_codec: bool,
    keyframe_wanted: bool,
    #[cfg(windows)]
    encoder: Option<h264::H264Encoder>,
}

impl VideoPipeline {
    /// `h264`: the viewer set `caps::H264` in its `HELLO`.
    pub fn new(h264: bool, fps: u8, quality: u8) -> VideoPipeline {
        VideoPipeline {
            h264,
            fps: fps.max(1),
            quality,
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
            seq: 0,
            after_other_codec: true,
            keyframe_wanted: false,
            #[cfg(windows)]
            encoder: None,
        }
    }

    /// True while BGRA frames are wanted from the capture source.
    pub fn wants_raw(&self) -> bool {
        self.h264
    }

    /// The H.264 bitrate target, kbps.
    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps
    }

    /// A new quality from the `QualityController` or `VIDEO_OPTIONS`: JPEG
    /// quality for the JPEG frames, `bitrate_for_quality` for H.264 (no
    /// encoder restart, no forced keyframe; protocol §5.4b).
    pub fn set_quality(&mut self, quality: u8) {
        self.quality = quality;
        self.bitrate_kbps = h264::bitrate_for_quality(quality);
        #[cfg(windows)]
        if let Some(enc) = self.encoder.as_mut()
            && let Err(e) = enc.set_bitrate_kbps(self.bitrate_kbps)
        {
            log::debug!("h264: bitrate change refused: {e}");
        }
    }

    /// The viewer asked for a keyframe: the next H.264 frame is an IDR.
    pub fn request_keyframe(&mut self) {
        self.keyframe_wanted = true;
    }

    /// The `VIDEO_CONFIG` for a stream of `codec` at `width`×`height`.
    pub fn config(&self, codec: u8, width: u16, height: u16) -> VideoConfig {
        if codec == codec::H264 {
            VideoConfig {
                codec,
                width,
                height,
                fps_target: self.fps,
                bitrate_kbps: self.bitrate_kbps,
                gop_frames: (u32::from(self.fps) * GOP_SECONDS).min(u32::from(u16::MAX)) as u16,
            }
        } else {
            config_for(width, height, self.fps, self.quality)
        }
    }

    /// The frames to send for one captured frame: usually one, none when the
    /// encoder holds the picture back (it comes with the next call) or the
    /// frame cannot be encoded at all.
    pub fn process(&mut self, frame: Frame) -> Vec<Frame> {
        if frame.codec != RAW_BGRA {
            // Lock-screen helper (JPEG) or a source without raw support.
            self.after_other_codec = frame.codec != codec::H264;
            return vec![self.stamp(frame)];
        }
        if self.h264 {
            match self.encode_h264(&frame) {
                Ok(frames) => {
                    if !frames.is_empty() {
                        self.after_other_codec = false;
                    }
                    return frames.into_iter().map(|f| self.stamp(f)).collect();
                }
                Err(EncodeError::InvalidConfig(e)) => {
                    log::debug!("h264: frame sent as JPEG: {e}");
                }
                Err(e) => {
                    log::warn!("h264 unavailable, falling back to MJPEG: {e}");
                    self.h264 = false;
                    #[cfg(windows)]
                    {
                        self.encoder = None;
                    }
                }
            }
        }
        match encode_bgra(&frame.data, frame.width, frame.height, self.quality) {
            Ok(data) => {
                self.after_other_codec = true;
                let jpeg = Frame {
                    data,
                    codec: codec::JPEG,
                    keyframe: true,
                    ..frame
                };
                vec![self.stamp(jpeg)]
            }
            Err(e) => {
                log::debug!("jpeg encode: {e}");
                Vec::new()
            }
        }
    }

    fn stamp(&mut self, mut frame: Frame) -> Frame {
        self.seq = self.seq.wrapping_add(1);
        frame.frame_seq = self.seq;
        frame
    }

    #[cfg(windows)]
    fn encode_h264(&mut self, frame: &Frame) -> Result<Vec<Frame>, EncodeError> {
        let (w, h) = (u32::from(frame.width), u32::from(frame.height));
        let mut cfg = EncoderConfig::new(w, h, u32::from(self.fps));
        cfg.bitrate_kbps = self.bitrate_kbps;
        cfg.validate()?;
        let fresh = match &self.encoder {
            Some(enc) => (enc.config().width, enc.config().height) != (w, h),
            None => true,
        };
        if fresh {
            // A new size needs a new encoder; it starts with an IDR.
            self.encoder = None;
            self.encoder = Some(h264::H264Encoder::new(cfg)?);
        } else if (self.keyframe_wanted || self.after_other_codec)
            && let Some(enc) = self.encoder.as_mut()
        {
            enc.force_keyframe();
        }
        self.keyframe_wanted = false;
        let Some(enc) = self.encoder.as_mut() else {
            return Err(EncodeError::Unavailable("no encoder".to_owned()));
        };
        let units = enc.encode(&frame.data, frame.width as usize * 4, frame.ts_us)?;
        Ok(units
            .into_iter()
            .map(|unit| Frame {
                data: unit.data,
                width: frame.width,
                height: frame.height,
                ts_us: unit.ts_us,
                codec: codec::H264,
                keyframe: unit.keyframe,
                frame_seq: 0,
            })
            .collect())
    }

    #[cfg(not(windows))]
    fn encode_h264(&mut self, frame: &Frame) -> Result<Vec<Frame>, EncodeError> {
        let mut cfg = EncoderConfig::new(
            u32::from(frame.width),
            u32::from(frame.height),
            u32::from(self.fps),
        );
        cfg.bitrate_kbps = self.bitrate_kbps;
        cfg.validate()?;
        Err(EncodeError::Unavailable(
            "H.264 encoding is Windows-only".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(width: u16, height: u16, seed: u8) -> Frame {
        let data = (0..usize::from(width) * usize::from(height) * 4)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect();
        Frame {
            data,
            width,
            height,
            ts_us: u64::from(seed) * 33_000,
            codec: RAW_BGRA,
            keyframe: true,
            frame_seq: 99,
        }
    }

    fn jpeg_frame() -> Frame {
        Frame {
            data: vec![0xFF, 0xD8, 0xFF, 0xD9],
            width: 64,
            height: 48,
            ts_us: 0,
            codec: codec::JPEG,
            keyframe: true,
            frame_seq: 7,
        }
    }

    /// Can this machine encode H.264 at all? Tests that need it skip if not.
    fn h264_works() -> bool {
        let mut probe = VideoPipeline::new(true, 30, 70);
        let out = probe.process(raw(64, 48, 1));
        out.iter().any(|f| f.codec == codec::H264)
    }

    #[test]
    fn without_h264_raw_frames_go_out_as_jpeg() {
        let mut video = VideoPipeline::new(false, 30, 70);
        assert!(!video.wants_raw());
        let out = video.process(raw(64, 48, 1));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].codec, codec::JPEG);
        assert!(out[0].keyframe);
        assert!(deskmate_core::capture::mjpeg::looks_like_jpeg(&out[0].data));
        assert_eq!((out[0].width, out[0].height), (64, 48));
    }

    #[test]
    fn jpeg_frames_pass_through_and_every_frame_gets_the_next_seq() {
        let mut video = VideoPipeline::new(false, 30, 70);
        let a = video.process(jpeg_frame());
        let b = video.process(raw(64, 48, 2));
        let c = video.process(jpeg_frame());
        assert_eq!(a[0].data, jpeg_frame().data, "JPEG is passed untouched");
        let seqs: Vec<u32> = [&a, &b, &c].iter().map(|f| f[0].frame_seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
    }

    #[test]
    fn odd_sizes_go_out_as_jpeg_without_giving_up_on_h264() {
        let mut video = VideoPipeline::new(true, 30, 70);
        let out = video.process(raw(63, 48, 1));
        assert_eq!(out[0].codec, codec::JPEG);
        assert!(video.wants_raw(), "an odd frame is not an encoder failure");
    }

    #[test]
    fn quality_maps_to_the_h264_bitrate_and_the_config() {
        let mut video = VideoPipeline::new(true, 30, 70);
        assert_eq!(video.bitrate_kbps(), DEFAULT_BITRATE_KBPS);
        video.set_quality(85);
        assert_eq!(video.bitrate_kbps(), 6000);
        video.set_quality(25);
        assert_eq!(video.bitrate_kbps(), 500);

        let cfg = video.config(codec::H264, 1280, 720);
        assert_eq!(cfg.codec, codec::H264);
        assert_eq!((cfg.width, cfg.height), (1280, 720));
        assert_eq!(cfg.bitrate_kbps, 500);
        assert_eq!(cfg.gop_frames, 120, "IDR every 4 s at 30 fps");
        assert_eq!(cfg.fps_target, 30);

        let cfg = video.config(codec::JPEG, 1280, 720);
        assert_eq!(cfg.codec, codec::JPEG);
        assert_eq!(cfg.gop_frames, 1);
    }

    #[test]
    fn h264_starts_with_an_idr_and_keyframes_follow_requests_and_jpeg() {
        if !h264_works() {
            eprintln!("skipping: no H.264 encoder");
            return;
        }
        let mut video = VideoPipeline::new(true, 30, 70);
        let mut sent = Vec::new();
        let mut push = |video: &mut VideoPipeline, f: Frame| sent.extend(video.process(f));

        for i in 0..5 {
            push(&mut video, raw(320, 240, i));
        }
        video.request_keyframe();
        for i in 5..8 {
            push(&mut video, raw(320, 240, i));
        }
        push(&mut video, jpeg_frame()); // the PC was locked
        for i in 8..11 {
            push(&mut video, raw(320, 240, i));
        }

        let h264: Vec<&Frame> = sent.iter().filter(|f| f.codec == codec::H264).collect();
        assert!(h264.len() >= 8, "only {} H.264 frames", h264.len());
        assert!(h264[0].keyframe, "the stream starts with an IDR");
        assert!(h264::is_idr(&h264[0].data));
        assert!(h264::has_parameter_sets(&h264[0].data));
        let idrs = h264.iter().filter(|f| f.keyframe).count();
        assert!(idrs >= 3, "start + request + after JPEG, got {idrs}");
        let jpeg_at = sent.iter().position(|f| f.codec == codec::JPEG).unwrap();
        let next = sent[jpeg_at + 1..]
            .iter()
            .find(|f| f.codec == codec::H264)
            .expect("H.264 resumes after the JPEG frame");
        assert!(next.keyframe, "the first H.264 frame after JPEG is an IDR");
        let seqs: Vec<u32> = sent.iter().map(|f| f.frame_seq).collect();
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    }

    #[test]
    fn a_new_size_starts_a_new_stream_with_an_idr() {
        if !h264_works() {
            eprintln!("skipping: no H.264 encoder");
            return;
        }
        let mut video = VideoPipeline::new(true, 30, 70);
        let mut sent = Vec::new();
        for i in 0..4 {
            sent.extend(video.process(raw(320, 240, i)));
        }
        for i in 4..8 {
            sent.extend(video.process(raw(256, 144, i)));
        }
        let first_small = sent
            .iter()
            .find(|f| (f.width, f.height) == (256, 144))
            .expect("frames at the new size");
        assert_eq!(first_small.codec, codec::H264);
        assert!(first_small.keyframe, "a new size starts with an IDR");
    }
}
