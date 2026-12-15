//! Viewer feedback → host quality control (F1-10, `docs/protocol.md` §5.3).
//!
//! Two halves, both pure functions of `Instant` so they can be tested without
//! sleeping:
//!
//! * [`FeedbackTracker`] (viewer): turns what it received into a
//!   `VIDEO_FEEDBACK` message once per second.
//! * [`QualityController`] (host): turns `VIDEO_FEEDBACK` into a new JPEG
//!   quality and bitrate target. The rule from the protocol:
//!   `loss_pct > 5` **or** `rtt_ms > 200` → lower immediately; raise only after
//!   5 consecutive good seconds.

use std::time::{Duration, Instant};

use crate::capture::DEFAULT_JPEG_QUALITY;
use crate::protocol::msg::VideoFeedback;

/// Loss above this is "bad" (§5.3).
pub const LOSS_HIGH_PCT: u8 = 5;
/// RTT above this is "bad" (§5.3).
pub const RTT_HIGH_MS: u16 = 200;
/// How long both must stay low before the host raises quality again (§5.3).
pub const GOOD_PERIOD: Duration = Duration::from_secs(5);

/// Quality points removed per bad feedback.
pub const QUALITY_STEP_DOWN: u8 = 10;
/// Quality points added per good period.
pub const QUALITY_STEP_UP: u8 = 5;
/// Lowest JPEG quality the controller will ask for.
pub const MIN_QUALITY: u8 = 25;
/// Highest JPEG quality the controller will ask for.
pub const MAX_QUALITY: u8 = 85;
/// Share of the bitrate target removed per bad feedback.
pub const BITRATE_DOWN_PCT: u32 = 20;
/// Share of the bitrate target added per good period.
pub const BITRATE_UP_PCT: u32 = 10;

/// What the host should do after one feedback message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityChange {
    /// Nothing to change.
    Unchanged,
    /// Lowered: use these values from the next frame.
    Lowered {
        /// New JPEG quality.
        quality: u8,
        /// New bitrate target, kbps.
        bitrate_kbps: u32,
    },
    /// Raised after a good period.
    Raised {
        /// New JPEG quality.
        quality: u8,
        /// New bitrate target, kbps.
        bitrate_kbps: u32,
    },
}

/// Host-side adaptor: feedback in, quality + bitrate out.
#[derive(Debug, Clone)]
pub struct QualityController {
    quality: u8,
    bitrate_kbps: u32,
    min_kbps: u32,
    max_kbps: u32,
    good_since: Option<Instant>,
    good_seconds_streak: u32,
}

impl QualityController {
    /// Start at `quality` and `bitrate_kbps`. The bitrate is allowed to move
    /// between a tenth and twice of the initial value.
    pub fn new(quality: u8, bitrate_kbps: u32) -> QualityController {
        let quality = quality.clamp(MIN_QUALITY, MAX_QUALITY);
        let min_kbps = (bitrate_kbps / 10).max(100);
        let max_kbps = (bitrate_kbps * 2).max(min_kbps);
        QualityController {
            quality,
            bitrate_kbps,
            min_kbps,
            max_kbps,
            good_since: None,
            good_seconds_streak: 0,
        }
    }

    /// Current JPEG quality.
    pub fn quality(&self) -> u8 {
        self.quality
    }

    /// Current bitrate target, kbps.
    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps
    }

    /// Whole good seconds accumulated toward the next raise.
    pub fn good_seconds_streak(&self) -> u32 {
        self.good_seconds_streak
    }

    /// `true` when the last feedback was bad.
    pub fn is_degraded(&self) -> bool {
        self.good_since.is_none() && self.good_seconds_streak == 0 && self.quality < MAX_QUALITY
    }

    /// Feed one `VIDEO_FEEDBACK` received at `now`.
    pub fn on_feedback(&mut self, fb: &VideoFeedback, now: Instant) -> QualityChange {
        let bad = fb.loss_pct > LOSS_HIGH_PCT || fb.rtt_ms > RTT_HIGH_MS;

        if bad {
            // Any bad sample resets the patience clock: raising must be earned
            // by 5 seconds that are *consecutive*.
            self.good_since = None;
            self.good_seconds_streak = 0;

            let new_quality = self
                .quality
                .saturating_sub(QUALITY_STEP_DOWN)
                .max(MIN_QUALITY);
            let new_bitrate = self
                .bitrate_kbps
                .saturating_mul(100 - BITRATE_DOWN_PCT)
                .checked_div(100)
                .unwrap_or(0)
                .max(self.min_kbps);
            if new_quality == self.quality && new_bitrate == self.bitrate_kbps {
                return QualityChange::Unchanged;
            }
            self.quality = new_quality;
            self.bitrate_kbps = new_bitrate;
            return QualityChange::Lowered {
                quality: new_quality,
                bitrate_kbps: new_bitrate,
            };
        }

        // Good sample: start or continue the streak.
        match self.good_since {
            None => {
                self.good_since = Some(now);
                self.good_seconds_streak = 0;
                QualityChange::Unchanged
            }
            Some(since) => {
                let elapsed = now.saturating_duration_since(since);
                self.good_seconds_streak = (elapsed.as_secs()) as u32;
                if elapsed < GOOD_PERIOD {
                    return QualityChange::Unchanged;
                }
                let new_quality = self
                    .quality
                    .saturating_add(QUALITY_STEP_UP)
                    .min(MAX_QUALITY);
                let new_bitrate = self
                    .bitrate_kbps
                    .saturating_mul(100 + BITRATE_UP_PCT)
                    .checked_div(100)
                    .unwrap_or(u32::MAX)
                    .min(self.max_kbps);
                if new_quality == self.quality && new_bitrate == self.bitrate_kbps {
                    // Already at the ceiling: stay there, don't keep counting.
                    self.good_since = Some(now);
                    self.good_seconds_streak = 0;
                    return QualityChange::Unchanged;
                }
                self.quality = new_quality;
                self.bitrate_kbps = new_bitrate;
                // Restart the clock: the next raise needs another 5 good seconds.
                self.good_since = Some(now);
                self.good_seconds_streak = 0;
                QualityChange::Raised {
                    quality: new_quality,
                    bitrate_kbps: new_bitrate,
                }
            }
        }
    }
}

/// Viewer-side: how many frames arrived, how many were assembled, and the
/// per-second `VIDEO_FEEDBACK` that comes out of that.
#[derive(Debug)]
pub struct FeedbackTracker {
    window_start: Option<Instant>,
    last_seq: Option<u32>,
    /// Frames expected in this window: every new `frame_seq` plus the gaps.
    expected: u32,
    /// Frames that completed in this window.
    assembled: u32,
    /// Last assembled frame sequence (for the host's gap detection).
    last_assembled_seq: u32,
    /// Frame sequences seen (for tests / diagnostics).
    frames_seen: u64,
}

impl Default for FeedbackTracker {
    fn default() -> Self {
        FeedbackTracker::new()
    }
}

impl FeedbackTracker {
    /// A fresh tracker.
    pub fn new() -> FeedbackTracker {
        FeedbackTracker {
            window_start: None,
            last_seq: None,
            expected: 0,
            assembled: 0,
            last_assembled_seq: 0,
            frames_seen: 0,
        }
    }

    /// Note that a fragment of `frame_seq` was seen. Counts a frame once, and
    /// counts the `frame_seq` gap ahead of it as lost frames.
    pub fn on_fragment(&mut self, frame_seq: u32, now: Instant) {
        if self.window_start.is_none() {
            self.window_start = Some(now);
        }
        match self.last_seq {
            None => {
                self.expected += 1;
                self.last_seq = Some(frame_seq);
                self.frames_seen += 1;
            }
            Some(last) if frame_seq > last => {
                let gap = frame_seq - last - 1;
                self.expected += gap + 1;
                self.last_seq = Some(frame_seq);
                self.frames_seen += 1;
            }
            Some(_) => {
                // Out of order / old frame: already accounted for.
            }
        }
    }

    /// Note that a frame was assembled end-to-end.
    pub fn on_assembled(&mut self, frame_seq: u32) {
        self.assembled += 1;
        if frame_seq > self.last_assembled_seq {
            self.last_assembled_seq = frame_seq;
        }
    }

    /// Build the `VIDEO_FEEDBACK` for the window ending at `now` and start a new
    /// window. Returns `None` before any frame was seen.
    pub fn report(&mut self, now: Instant, rtt_ms: u16) -> Option<VideoFeedback> {
        let start = self.window_start?;
        let elapsed = now
            .saturating_duration_since(start)
            .as_secs_f64()
            .max(0.001);
        let expected = self.expected.max(self.assembled);
        let lost = expected.saturating_sub(self.assembled);
        let loss_pct = if expected == 0 {
            0
        } else {
            ((lost as f64 * 100.0) / expected as f64).round().min(100.0) as u8
        };
        let fps_recv = (self.assembled as f64 / elapsed).round().min(255.0) as u8;

        let fb = VideoFeedback {
            loss_pct,
            rtt_ms,
            fps_recv,
            last_frame_seq: self.last_assembled_seq,
        };

        // New window.
        self.window_start = Some(now);
        self.expected = 0;
        self.assembled = 0;
        Some(fb)
    }

    /// Frame sequences counted since construction.
    pub fn frames_seen(&self) -> u64 {
        self.frames_seen
    }
}

/// Rough MJPEG bitrate target for a resolution/fps/quality, kbps.
///
/// Calibrated on the F1-9 bench: a real 1920×1080 desktop frame at q70 is about
/// 123 KiB, i.e. ≈ 0.06 bytes per pixel; size grows faster than linearly with
/// quality (q^1.6). This is an *estimate* for the first `VIDEO_CONFIG`; the
/// `QualityController` corrects it from real feedback.
pub fn estimate_bitrate_kbps(width: u16, height: u16, fps: u8, quality: u8) -> u32 {
    let pixels = f64::from(width) * f64::from(height);
    let q = f64::from(quality.max(1)) / f64::from(DEFAULT_JPEG_QUALITY);
    let bytes_per_frame = pixels * 0.06 * q.powf(1.6);
    let kbps = bytes_per_frame * 8.0 * f64::from(fps) / 1000.0;
    kbps.max(1.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb(loss_pct: u8, rtt_ms: u16) -> VideoFeedback {
        VideoFeedback {
            loss_pct,
            rtt_ms,
            fps_recv: 30,
            last_frame_seq: 100,
        }
    }

    #[test]
    fn thresholds_are_the_protocol_numbers() {
        assert_eq!(LOSS_HIGH_PCT, 5);
        assert_eq!(RTT_HIGH_MS, 200);
        assert_eq!(GOOD_PERIOD, Duration::from_secs(5));
    }

    #[test]
    fn loss_twenty_percent_lowers_quality_immediately() {
        let t0 = Instant::now();
        let mut c = QualityController::new(70, 36_000);

        let change = c.on_feedback(&fb(20, 30), t0);
        assert_eq!(
            change,
            QualityChange::Lowered {
                quality: 60,
                bitrate_kbps: 28_800
            }
        );
        assert_eq!(c.quality(), 60);
        assert!(c.quality() < 70, "quality must drop on 20% loss");
        // The acceptance budget is 2 s; we do it in one message, no timer.
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn high_rtt_also_lowers() {
        let t0 = Instant::now();
        let mut c = QualityController::new(70, 36_000);
        assert!(matches!(
            c.on_feedback(&fb(0, 250), t0),
            QualityChange::Lowered { quality: 60, .. }
        ));
    }

    #[test]
    fn good_enough_feedback_does_nothing_at_first_and_raises_after_five_seconds() {
        let t0 = Instant::now();
        let mut c = QualityController::new(50, 30_000);

        // 4% loss, 100 ms: good.
        assert_eq!(c.on_feedback(&fb(4, 100), t0), QualityChange::Unchanged);
        assert_eq!(c.quality(), 50);
        // 4.9 s later: still not enough.
        assert_eq!(
            c.on_feedback(&fb(4, 100), t0 + Duration::from_millis(4_900)),
            QualityChange::Unchanged
        );
        assert_eq!(c.quality(), 50);
        // 5 s: raise once.
        let raised = c.on_feedback(&fb(0, 90), t0 + GOOD_PERIOD);
        assert_eq!(
            raised,
            QualityChange::Raised {
                quality: 55,
                bitrate_kbps: 33_000
            }
        );
        // The clock restarted: another message 1 s later must not raise again.
        let again = c.on_feedback(&fb(0, 90), t0 + GOOD_PERIOD + Duration::from_secs(1));
        assert_eq!(again, QualityChange::Unchanged);
        assert_eq!(c.quality(), 55);
    }

    #[test]
    fn a_bad_sample_resets_the_good_streak() {
        let t0 = Instant::now();
        let mut c = QualityController::new(50, 30_000);
        c.on_feedback(&fb(1, 50), t0);
        // 4 s good, then one bad at 4 s.
        assert_eq!(
            c.on_feedback(&fb(1, 50), t0 + Duration::from_secs(4)),
            QualityChange::Unchanged
        );
        assert!(matches!(
            c.on_feedback(&fb(30, 50), t0 + Duration::from_secs(4)),
            QualityChange::Lowered { quality: 40, .. }
        ));
        // After the reset, 1 s later must NOT be treated as "5 s good".
        assert_eq!(
            c.on_feedback(&fb(1, 50), t0 + Duration::from_secs(5)),
            QualityChange::Unchanged
        );
        assert_eq!(c.good_seconds_streak(), 0);
        // The streak started at the good sample at t0+5s, so at t0+9s (4 s) it
        // is still too early.
        assert_eq!(
            c.on_feedback(&fb(1, 50), t0 + Duration::from_secs(9)),
            QualityChange::Unchanged
        );
        // Five good seconds after that first good sample: raise.
        assert!(matches!(
            c.on_feedback(&fb(1, 50), t0 + Duration::from_secs(10)),
            QualityChange::Raised { quality: 45, .. }
        ));
    }

    #[test]
    fn quality_and_bitrate_stay_inside_their_floors_and_ceilings() {
        let t0 = Instant::now();
        let mut c = QualityController::new(70, 10_000);
        // Twenty bad messages drive it to the floor and keep it there.
        for i in 0..20 {
            c.on_feedback(&fb(40, 400), t0 + Duration::from_secs(i));
        }
        assert_eq!(c.quality(), MIN_QUALITY);
        assert_eq!(c.bitrate_kbps(), 1_000, "bitrate floor is initial/10");
        assert_eq!(
            c.on_feedback(&fb(40, 400), t0 + Duration::from_secs(30)),
            QualityChange::Unchanged
        );

        // Now climb back: one raise per 5 good seconds, up to the ceiling.
        let mut t = t0 + Duration::from_secs(31);
        c.on_feedback(&fb(0, 50), t);
        let mut raises = 0;
        for _ in 0..40 {
            t += GOOD_PERIOD;
            if matches!(c.on_feedback(&fb(0, 50), t), QualityChange::Raised { .. }) {
                raises += 1;
            }
        }
        assert!(raises > 0, "should climb back");
        assert_eq!(c.quality(), MAX_QUALITY);
        assert_eq!(c.bitrate_kbps(), 20_000, "bitrate ceiling is 2x initial");
    }

    #[test]
    fn tracker_reports_perfect_reception_as_zero_loss() {
        let t0 = Instant::now();
        let mut tr = FeedbackTracker::new();
        for seq in 1..=30u32 {
            tr.on_fragment(seq, t0);
            tr.on_assembled(seq);
        }
        let fb = tr.report(t0 + Duration::from_secs(1), 25).unwrap();
        assert_eq!(fb.loss_pct, 0);
        assert_eq!(fb.fps_recv, 30);
        assert_eq!(fb.rtt_ms, 25);
        assert_eq!(fb.last_frame_seq, 30);
    }

    #[test]
    fn tracker_counts_gaps_as_loss() {
        let t0 = Instant::now();
        let mut tr = FeedbackTracker::new();
        // Frames 1..=10 expected (the gaps at 4 and 7 count as lost too), 7
        // assembled: 3 lost — 4 and 7 never arrive, 10 arrives but is incomplete.
        for seq in [1u32, 2, 3, 5, 6, 8, 9, 10] {
            tr.on_fragment(seq, t0);
        }
        for seq in [1u32, 2, 3, 5, 6, 8, 9] {
            tr.on_assembled(seq);
        }
        let fb = tr.report(t0 + Duration::from_secs(1), 30).unwrap();
        assert_eq!(fb.loss_pct, 30, "3 of 10 frames lost");
        assert_eq!(fb.fps_recv, 7);
        assert_eq!(fb.last_frame_seq, 9);
    }

    #[test]
    fn tracker_resets_its_window_between_reports() {
        let t0 = Instant::now();
        let mut tr = FeedbackTracker::new();
        for seq in 1..=10u32 {
            tr.on_fragment(seq, t0);
            tr.on_assembled(seq);
        }
        let first = tr.report(t0 + Duration::from_secs(1), 10).unwrap();
        assert_eq!(first.loss_pct, 0);

        // Second window: 5 frames, 1 lost.
        for seq in 11..=15u32 {
            tr.on_fragment(seq, t0 + Duration::from_secs(1));
        }
        for seq in [11u32, 12, 13, 14] {
            tr.on_assembled(seq);
        }
        let second = tr.report(t0 + Duration::from_secs(2), 10).unwrap();
        assert_eq!(second.loss_pct, 20);
        assert_eq!(
            second.last_frame_seq, 14,
            "last assembled carries across windows"
        );
    }

    #[test]
    fn tracker_without_frames_reports_nothing() {
        let mut tr = FeedbackTracker::new();
        assert!(tr.report(Instant::now(), 0).is_none());
    }

    #[test]
    fn tracker_fps_is_capped_into_a_u8() {
        let t0 = Instant::now();
        let mut tr = FeedbackTracker::new();
        for seq in 1..=400u32 {
            tr.on_fragment(seq, t0);
            tr.on_assembled(seq);
        }
        let fb = tr.report(t0 + Duration::from_secs(1), 0).unwrap();
        assert_eq!(fb.fps_recv, 255);
    }

    #[test]
    fn bitrate_estimate_is_in_a_sane_range() {
        let q70_1080 = estimate_bitrate_kbps(1920, 1080, 30, 70);
        // ≈ 123 KiB/frame × 8 × 30 / 1000 ≈ 30 Mbps; allow a wide band because
        // it is only a starting point.
        assert!(
            (20_000..50_000).contains(&q70_1080),
            "1080p30 q70 estimate {q70_1080} kbps looks wrong"
        );
        let q40 = estimate_bitrate_kbps(1920, 1080, 30, 40);
        assert!(q40 < q70_1080);
        let q90 = estimate_bitrate_kbps(1920, 1080, 30, 90);
        assert!(q90 > q70_1080);
        let half_fps = estimate_bitrate_kbps(1920, 1080, 15, 70);
        assert!(half_fps < q70_1080 / 2 + 100);
        assert!(estimate_bitrate_kbps(0, 0, 0, 0) >= 1);
    }
}
