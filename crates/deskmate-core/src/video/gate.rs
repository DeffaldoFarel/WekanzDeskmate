//! Viewer-side H.264 decode gate (ADR-0009 §5, protocol §5.2).
//!
//! H.264 P-frames reference the frame before them, so once one is lost every
//! later P-frame decodes into garbage until the next IDR. The gate sits
//! between the [`Reassembler`](super::Reassembler) and the decoder:
//!
//! * frames are delivered in `frame_seq` order; a late frame is dropped;
//! * a gap in `frame_seq` (or a frame the reassembler gave up on) puts the
//!   gate in "waiting for IDR": every H.264 frame is dropped until an IDR,
//!   and a `KEYFRAME_REQUEST{reason = LOSS}` is asked for at once, then at
//!   most once per [`KEYFRAME_REQUEST_INTERVAL`];
//! * MJPEG frames are always delivered (each is a keyframe). The codec may
//!   change from frame to frame; the host starts every H.264 run with an IDR.
//!
//! The MJPEG-only "3 lost frames in a row" rule stays in
//! [`KeyframePolicy`](super::KeyframePolicy).

use std::time::{Duration, Instant};

use super::FrameMeta;
use super::keyframe_reason;
use crate::protocol::msg::{KeyframeRequest, codec};

/// Least time between two `KEYFRAME_REQUEST`s for H.264 loss (protocol §5.2).
pub const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

/// What to do with one assembled frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict {
    /// Hand the frame to the decoder.
    pub deliver: bool,
    /// Send `KEYFRAME_REQUEST{reason = LOSS}` now.
    pub request_keyframe: bool,
}

impl Verdict {
    const DELIVER: Verdict = Verdict {
        deliver: true,
        request_keyframe: false,
    };
}

/// Counters for the debug overlay and the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GateStats {
    pub delivered: u64,
    /// H.264 frames dropped while waiting for an IDR.
    pub dropped_waiting_idr: u64,
    /// Frames older than one already delivered.
    pub dropped_late: u64,
    /// Gaps seen in `frame_seq` (one per gap, not per missing frame).
    pub gaps: u64,
    pub keyframe_requests: u64,
}

/// See the module docs.
#[derive(Debug, Default, Clone)]
pub struct H264Gate {
    /// `frame_seq` of the newest frame delivered or known lost.
    last_seq: Option<u32>,
    /// Codec of the newest frame delivered.
    last_codec: Option<u8>,
    waiting_for_idr: bool,
    last_request: Option<Instant>,
    stats: GateStats,
}

impl H264Gate {
    pub fn new() -> H264Gate {
        H264Gate::default()
    }

    /// `true` while H.264 frames are being dropped until the next IDR.
    pub fn is_waiting_for_idr(&self) -> bool {
        self.waiting_for_idr
    }

    pub fn stats(&self) -> GateStats {
        self.stats
    }

    /// The request to send when a verdict says so.
    pub fn request() -> KeyframeRequest {
        KeyframeRequest {
            reason: keyframe_reason::LOSS,
        }
    }

    /// Forget everything (reconnect, new session).
    pub fn reset(&mut self) {
        *self = H264Gate {
            stats: self.stats,
            ..H264Gate::default()
        };
    }

    /// Judges one assembled frame.
    pub fn on_frame(&mut self, meta: &FrameMeta, now: Instant) -> Verdict {
        if let Some(last) = self.last_seq {
            let ahead = seq_ahead(meta.frame_seq, last);
            if ahead <= 0 {
                self.stats.dropped_late += 1;
                return Verdict {
                    deliver: false,
                    request_keyframe: false,
                };
            }
            if ahead > 1 {
                self.note_gap();
            }
        }
        self.last_seq = Some(meta.frame_seq);

        if meta.codec != codec::H264 {
            self.deliver(meta.codec);
            return Verdict::DELIVER;
        }
        if meta.keyframe {
            self.waiting_for_idr = false;
            self.deliver(meta.codec);
            return Verdict::DELIVER;
        }
        if self.last_codec != Some(codec::H264) {
            // A P-frame with no H.264 frame before it (first frame, or right
            // after MJPEG): nothing to predict from.
            self.waiting_for_idr = true;
        }
        if self.waiting_for_idr {
            self.stats.dropped_waiting_idr += 1;
            return Verdict {
                deliver: false,
                request_keyframe: self.may_request(now),
            };
        }
        self.deliver(meta.codec);
        Verdict::DELIVER
    }

    /// The reassembler gave up on `frame_seq` (timeout or eviction). Returns
    /// `true` when a keyframe request should go out now: only while the
    /// stream is H.264 (MJPEG recovers by itself with the next frame).
    pub fn on_frame_lost(&mut self, frame_seq: u32, now: Instant) -> bool {
        if let Some(last) = self.last_seq
            && seq_ahead(frame_seq, last) <= 0
        {
            return false;
        }
        if self.last_codec != Some(codec::H264) {
            return false;
        }
        self.note_gap();
        self.last_seq = Some(frame_seq);
        self.may_request(now)
    }

    fn note_gap(&mut self) {
        self.stats.gaps += 1;
        if self.last_codec == Some(codec::H264) {
            self.waiting_for_idr = true;
        }
    }

    fn deliver(&mut self, codec_id: u8) {
        self.last_codec = Some(codec_id);
        self.stats.delivered += 1;
    }

    fn may_request(&mut self, now: Instant) -> bool {
        let due = match self.last_request {
            None => true,
            Some(at) => now.saturating_duration_since(at) >= KEYFRAME_REQUEST_INTERVAL,
        };
        if due {
            self.last_request = Some(now);
            self.stats.keyframe_requests += 1;
        }
        due
    }
}

/// How far `seq` is ahead of `last`, with u32 wrap-around.
fn seq_ahead(seq: u32, last: u32) -> i64 {
    seq.wrapping_sub(last) as i32 as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(frame_seq: u32, codec_id: u8, keyframe: bool) -> FrameMeta {
        FrameMeta {
            frame_seq,
            ts_us: frame_seq as u64 * 33_333,
            codec: codec_id,
            keyframe,
            width: 1280,
            height: 720,
        }
    }

    fn idr(seq: u32) -> FrameMeta {
        meta(seq, codec::H264, true)
    }

    fn p(seq: u32) -> FrameMeta {
        meta(seq, codec::H264, false)
    }

    fn jpeg(seq: u32) -> FrameMeta {
        meta(seq, codec::JPEG, true)
    }

    const DROP: Verdict = Verdict {
        deliver: false,
        request_keyframe: false,
    };
    const DROP_ASK: Verdict = Verdict {
        deliver: false,
        request_keyframe: true,
    };

    #[test]
    fn an_unbroken_h264_stream_is_delivered() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        assert_eq!(g.on_frame(&idr(0), t), Verdict::DELIVER);
        for s in 1..50 {
            assert_eq!(g.on_frame(&p(s), t), Verdict::DELIVER, "frame {s}");
        }
        assert_eq!(g.stats().delivered, 50);
        assert_eq!(g.stats().keyframe_requests, 0);
    }

    #[test]
    fn a_gap_drops_until_the_next_idr_and_asks_once() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        g.on_frame(&idr(10), t);
        g.on_frame(&p(11), t);
        // 12 and 13 never arrive.
        assert_eq!(g.on_frame(&p(14), t), DROP_ASK);
        assert!(g.is_waiting_for_idr());
        let soon = t + Duration::from_millis(100);
        assert_eq!(g.on_frame(&p(15), soon), DROP, "asked again within 500 ms");
        assert_eq!(g.on_frame(&p(16), soon), DROP);
        assert_eq!(g.on_frame(&idr(17), soon), Verdict::DELIVER);
        assert!(!g.is_waiting_for_idr());
        assert_eq!(g.on_frame(&p(18), soon), Verdict::DELIVER);
        let s = g.stats();
        assert_eq!(
            (s.gaps, s.dropped_waiting_idr, s.keyframe_requests),
            (1, 3, 1)
        );
    }

    #[test]
    fn a_late_idr_is_asked_for_again_every_500_ms() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        g.on_frame(&idr(0), t);
        assert_eq!(g.on_frame(&p(2), t), DROP_ASK);
        assert_eq!(g.on_frame(&p(3), t + Duration::from_millis(499)), DROP);
        assert_eq!(g.on_frame(&p(4), t + Duration::from_millis(500)), DROP_ASK);
        assert_eq!(g.on_frame(&p(5), t + Duration::from_millis(700)), DROP);
        assert_eq!(g.on_frame(&p(6), t + Duration::from_millis(1000)), DROP_ASK);
        assert_eq!(
            g.on_frame(&idr(7), t + Duration::from_millis(1100)),
            Verdict::DELIVER
        );
        assert_eq!(g.stats().keyframe_requests, 3);
    }

    #[test]
    fn a_frame_the_reassembler_gave_up_on_asks_at_once() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        g.on_frame(&idr(0), t);
        g.on_frame(&p(1), t);
        assert!(
            g.on_frame_lost(2, t),
            "lost H.264 frame must request an IDR"
        );
        assert!(g.is_waiting_for_idr());
        // Frame 3 is the next in line, but 2 is gone: still undecodable, and
        // the request already went out.
        assert_eq!(g.on_frame(&p(3), t), DROP);
        assert_eq!(g.on_frame(&idr(4), t), Verdict::DELIVER);
        // A loss report for an old frame changes nothing.
        assert!(!g.on_frame_lost(1, t + Duration::from_secs(1)));
        assert!(!g.is_waiting_for_idr());
    }

    #[test]
    fn late_and_duplicate_frames_are_dropped_silently() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        g.on_frame(&idr(5), t);
        g.on_frame(&p(6), t);
        assert_eq!(g.on_frame(&p(6), t), DROP, "duplicate");
        assert_eq!(g.on_frame(&p(4), t), DROP, "older than delivered");
        assert_eq!(g.on_frame(&p(7), t), Verdict::DELIVER);
        assert_eq!(g.stats().dropped_late, 2);
        assert!(!g.is_waiting_for_idr());
    }

    #[test]
    fn mjpeg_is_never_gated_and_loses_nothing_on_gaps() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        assert_eq!(g.on_frame(&jpeg(0), t), Verdict::DELIVER);
        assert_eq!(g.on_frame(&jpeg(3), t), Verdict::DELIVER, "gap in MJPEG");
        assert!(!g.on_frame_lost(4, t), "MJPEG loss is KeyframePolicy's job");
        assert_eq!(g.on_frame(&jpeg(5), t), Verdict::DELIVER);
        assert_eq!(g.stats().keyframe_requests, 0);
    }

    #[test]
    fn codec_switch_jpeg_to_h264_to_jpeg_and_back() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        // Lock screen (MJPEG), unlock → H.264 starting with an IDR.
        g.on_frame(&jpeg(0), t);
        g.on_frame(&jpeg(1), t);
        assert_eq!(g.on_frame(&idr(2), t), Verdict::DELIVER);
        assert_eq!(g.on_frame(&p(3), t), Verdict::DELIVER);
        // Lock again → MJPEG, even across a gap.
        assert_eq!(g.on_frame(&jpeg(5), t), Verdict::DELIVER);
        assert_eq!(g.on_frame(&jpeg(6), t), Verdict::DELIVER);
        // Unlock → IDR, then P-frames flow.
        assert_eq!(g.on_frame(&idr(7), t), Verdict::DELIVER);
        assert_eq!(g.on_frame(&p(8), t), Verdict::DELIVER);
        assert!(!g.is_waiting_for_idr());
    }

    #[test]
    fn a_p_frame_right_after_mjpeg_or_at_start_waits_for_an_idr() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        assert_eq!(g.on_frame(&p(0), t), DROP_ASK, "first frame is a P-frame");
        assert_eq!(g.on_frame(&idr(1), t), Verdict::DELIVER);
        g.on_frame(&jpeg(2), t);
        let later = t + Duration::from_secs(1);
        assert_eq!(g.on_frame(&p(3), later), DROP_ASK, "P-frame after MJPEG");
        assert_eq!(g.on_frame(&idr(4), later), Verdict::DELIVER);
    }

    #[test]
    fn sequence_numbers_wrap_around() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        g.on_frame(&idr(u32::MAX - 1), t);
        assert_eq!(g.on_frame(&p(u32::MAX), t), Verdict::DELIVER);
        assert_eq!(g.on_frame(&p(0), t), Verdict::DELIVER, "wrap is not a gap");
        assert_eq!(g.on_frame(&p(2), t), DROP_ASK, "1 missing after the wrap");
        assert_eq!(g.on_frame(&p(u32::MAX), t), DROP, "pre-wrap frame is late");
    }

    #[test]
    fn reset_forgets_the_stream_but_keeps_counters() {
        let mut g = H264Gate::new();
        let t = Instant::now();
        g.on_frame(&idr(100), t);
        g.on_frame(&p(102), t);
        assert!(g.is_waiting_for_idr());
        g.reset();
        assert!(!g.is_waiting_for_idr());
        // A new session may restart at 0 without being "late".
        assert_eq!(g.on_frame(&idr(0), t), Verdict::DELIVER);
        assert_eq!(g.stats().gaps, 1);
    }
}
