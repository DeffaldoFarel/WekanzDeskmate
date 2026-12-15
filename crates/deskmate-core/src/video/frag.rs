//! `VIDEO_FRAME` fragmentation and reassembly (F1-10, `docs/protocol.md` §5.2, §10).
//!
//! * [`fragment`] cuts an encoded frame into chunks of at most
//!   [`MAX_VIDEO_CHUNK`] (1138) bytes, each of which fits one UDP datagram under
//!   the 1200-byte ceiling.
//! * [`Reassembler`] puts them back together per `frame_seq`, with a **16-frame**
//!   window and a **100 ms** timeout: an incomplete frame is dropped, not waited
//!   for — video prefers a jump over a stall.
//!
//! Everything takes an explicit `now: Instant`, so the timeout tests do not
//! sleep for real seconds.

use std::time::{Duration, Instant};

use crate::protocol::msg::{MAX_VIDEO_CHUNK, VideoFrame};

/// Frames allowed in flight at once (protocol §10 `REASSEMBLY_WINDOW`).
pub const REASSEMBLY_WINDOW: usize = 16;
/// How long an incomplete frame is kept before it is dropped
/// (protocol §10 `REASSEMBLY_TIMEOUT`).
pub const REASSEMBLY_TIMEOUT: Duration = Duration::from_millis(100);

/// The per-frame header fields that travel in every fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMeta {
    /// Increments per frame (host side).
    pub frame_seq: u32,
    /// Microseconds, host monotonic clock.
    pub ts_us: u64,
    /// `protocol::msg::codec` value.
    pub codec: u8,
    /// `true` → bit0 of `flags` is set.
    pub keyframe: bool,
    /// Pixels.
    pub width: u16,
    /// Pixels.
    pub height: u16,
}

impl FrameMeta {
    /// The `flags` byte for this frame.
    pub fn flags(&self) -> u8 {
        u8::from(self.keyframe)
    }
}

/// A fully reassembled frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledFrame {
    /// The frame metadata from its fragments.
    pub meta: FrameMeta,
    /// The original encoded bytes, in fragment order.
    pub data: Vec<u8>,
    /// How many fragments it took.
    pub frags: u16,
}

/// Counters kept by the [`Reassembler`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblyStats {
    /// `VIDEO_FRAME` fragments handed to `push`.
    pub fragments_received: u64,
    /// Fragments whose index was already present (ignored).
    pub duplicate_fragments: u64,
    /// Frames that completed.
    pub frames_assembled: u64,
    /// Incomplete frames dropped by `expire`.
    pub frames_dropped_timeout: u64,
    /// Incomplete frames pushed out of the 16-frame window.
    pub frames_evicted: u64,
}

/// Number of fragments a payload of `len` bytes needs (at least 1).
///
/// Returns `None` when the count would not fit the `frag_count: u16` header
/// field (a > 74 MB frame).
pub fn frag_count_for(len: usize) -> Option<u16> {
    let count = len.div_ceil(MAX_VIDEO_CHUNK).max(1);
    u16::try_from(count).ok()
}

/// Cut `data` into `VIDEO_FRAME` fragments, ready for one datagram each.
///
/// The caller encodes each fragment's body with `VideoFrame::encode_body` and
/// wraps it in an envelope (`msg_type::VIDEO_FRAME`).
pub fn fragment(meta: FrameMeta, data: &[u8]) -> Result<Vec<VideoFrame>, super::VideoError> {
    let Some(frag_count) = frag_count_for(data.len()) else {
        return Err(super::VideoError::FrameTooLarge {
            len: data.len(),
            max: MAX_VIDEO_CHUNK * u16::MAX as usize,
        });
    };
    let flags = meta.flags();
    let mut out = Vec::with_capacity(frag_count as usize);
    for (index, chunk) in data.chunks(MAX_VIDEO_CHUNK).enumerate() {
        out.push(VideoFrame {
            frame_seq: meta.frame_seq,
            ts_us: meta.ts_us,
            codec: meta.codec,
            flags,
            width: meta.width,
            height: meta.height,
            frag_index: index as u16,
            frag_count,
            chunk: chunk.to_vec(),
        });
    }
    if out.is_empty() {
        // An empty frame still needs one fragment: frag_count may not be 0.
        out.push(VideoFrame {
            frame_seq: meta.frame_seq,
            ts_us: meta.ts_us,
            codec: meta.codec,
            flags,
            width: meta.width,
            height: meta.height,
            frag_index: 0,
            frag_count: 1,
            chunk: Vec::new(),
        });
    }
    Ok(out)
}

/// One partial frame.
struct Slot {
    meta: FrameMeta,
    frag_count: u16,
    parts: Vec<Option<Vec<u8>>>,
    got: u16,
    started: Instant,
}

/// Collects fragments until a frame is complete, or drops it at 100 ms.
pub struct Reassembler {
    window: usize,
    timeout: Duration,
    slots: Vec<Slot>,
    stats: ReassemblyStats,
}

impl std::fmt::Debug for Reassembler {
    /// Never dumps fragment payloads: just the shape of the queue.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reassembler")
            .field("window", &self.window)
            .field("timeout", &self.timeout)
            .field(
                "pending",
                &self
                    .slots
                    .iter()
                    .map(|s| (s.meta.frame_seq, s.got, s.frag_count))
                    .collect::<Vec<_>>(),
            )
            .field("stats", &self.stats)
            .finish()
    }
}

impl Default for Reassembler {
    fn default() -> Self {
        Reassembler::new()
    }
}

impl Reassembler {
    /// A reassembler with the protocol defaults (window 16, timeout 100 ms).
    pub fn new() -> Reassembler {
        Reassembler::with_limits(REASSEMBLY_WINDOW, REASSEMBLY_TIMEOUT)
    }

    /// Custom limits (tests use a short timeout so they never sleep).
    pub fn with_limits(window: usize, timeout: Duration) -> Reassembler {
        Reassembler {
            window: window.max(1),
            timeout,
            slots: Vec::new(),
            stats: ReassemblyStats::default(),
        }
    }

    /// Frames currently in flight (never more than the window).
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// `true` when nothing is in flight.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Counters since construction.
    pub fn stats(&self) -> ReassemblyStats {
        self.stats
    }

    /// Forget every partial frame (e.g. after a reconnect).
    pub fn clear(&mut self) {
        self.slots.clear();
    }

    /// Feed one fragment. Returns the frame when this fragment completes it.
    pub fn push(&mut self, frame: &VideoFrame, now: Instant) -> Option<AssembledFrame> {
        self.stats.fragments_received += 1;

        let pos = match self
            .slots
            .iter()
            .position(|s| s.meta.frame_seq == frame.frame_seq)
        {
            Some(pos) => {
                if self.slots[pos].frag_count != frame.frag_count {
                    // Same frame_seq, different geometry: not the frame we are
                    // assembling. Ignore the fragment rather than corrupt it.
                    self.stats.duplicate_fragments += 1;
                    return None;
                }
                pos
            }
            None => {
                // Make room: the oldest partial frame is the one to lose.
                if self.slots.len() >= self.window {
                    self.slots.remove(0);
                    self.stats.frames_evicted += 1;
                }
                self.slots.push(Slot {
                    meta: FrameMeta {
                        frame_seq: frame.frame_seq,
                        ts_us: frame.ts_us,
                        codec: frame.codec,
                        keyframe: frame.is_keyframe(),
                        width: frame.width,
                        height: frame.height,
                    },
                    frag_count: frame.frag_count,
                    parts: vec![None; frame.frag_count as usize],
                    got: 0,
                    started: now,
                });
                self.slots.len() - 1
            }
        };

        let slot = &mut self.slots[pos];
        let index = frame.frag_index as usize;
        if slot.parts[index].is_some() {
            self.stats.duplicate_fragments += 1;
            return None;
        }
        slot.parts[index] = Some(frame.chunk.clone());
        slot.got += 1;
        if slot.got < slot.frag_count {
            return None;
        }

        // Complete: take the slot apart in fragment order.
        let slot = self.slots.remove(pos);
        let mut data = Vec::new();
        for part in slot.parts {
            match part {
                Some(bytes) => data.extend_from_slice(&bytes),
                None => {
                    // Unreachable: got == frag_count and no index was set twice.
                    self.stats.frames_dropped_timeout += 1;
                    return None;
                }
            }
        }
        self.stats.frames_assembled += 1;
        Some(AssembledFrame {
            meta: slot.meta,
            data,
            frags: slot.frag_count,
        })
    }

    /// Drop partial frames older than the timeout, returning their `frame_seq`.
    pub fn expire(&mut self, now: Instant) -> Vec<u32> {
        let timeout = self.timeout;
        let mut dropped = Vec::new();
        self.slots.retain(|slot| {
            if now.saturating_duration_since(slot.started) >= timeout {
                dropped.push(slot.meta.frame_seq);
                false
            } else {
                true
            }
        });
        self.stats.frames_dropped_timeout += dropped.len() as u64;
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::msg::{MAX_VIDEO_CHUNK, codec};
    use crate::transport::udp::MAX_VIDEO_FRAGMENT;

    fn meta(seq: u32) -> FrameMeta {
        FrameMeta {
            frame_seq: seq,
            ts_us: 1_000 * u64::from(seq),
            codec: codec::JPEG,
            keyframe: true,
            width: 1920,
            height: 1080,
        }
    }

    /// A deterministic pseudo-random payload (xorshift), like JPEG bytes.
    fn payload(len: usize, seed: u64) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut x = seed | 1;
        for b in &mut out {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 24) as u8;
        }
        out
    }

    #[test]
    fn chunk_limit_is_the_datagram_math() {
        assert_eq!(MAX_VIDEO_CHUNK, 1138);
        assert_eq!(MAX_VIDEO_CHUNK, MAX_VIDEO_FRAGMENT);
    }

    #[test]
    fn frag_count_rounds_up_and_is_never_zero() {
        assert_eq!(frag_count_for(0), Some(1));
        assert_eq!(frag_count_for(1), Some(1));
        assert_eq!(frag_count_for(1138), Some(1));
        assert_eq!(frag_count_for(1139), Some(2));
        assert_eq!(frag_count_for(1138 * 2), Some(2));
        assert_eq!(frag_count_for(150 * 1024), Some(135));
        // Beyond u16 fragments.
        assert_eq!(frag_count_for(MAX_VIDEO_CHUNK * 65536), None);
    }

    #[test]
    fn a_150k_frame_fragments_to_at_most_1138_bytes_and_reassembles_byte_identical() {
        let data = payload(150 * 1024, 7);
        let fragments = fragment(meta(1), &data).unwrap();

        assert_eq!(fragments.len(), 135);
        for (i, f) in fragments.iter().enumerate() {
            assert!(
                f.chunk.len() <= MAX_VIDEO_CHUNK,
                "fragment {i} is {}",
                f.chunk.len()
            );
            assert!(f.chunk.len() <= 1138);
            assert_eq!(f.frag_index as usize, i);
            assert_eq!(f.frag_count as usize, fragments.len());
            assert_eq!(f.frame_seq, 1);
            assert_eq!(f.width, 1920);
            assert!(f.is_keyframe());
            // What goes on the wire: 22-byte header + chunk must fit the payload
            // budget of a datagram (1200 - 24 envelope - 16 Noise tag).
            assert!(f.encode_body().len() <= 1200 - 24 - 16);
        }

        // Reassemble in order.
        let mut r = Reassembler::new();
        let now = Instant::now();
        let mut assembled = None;
        for f in &fragments {
            if let Some(a) = r.push(f, now) {
                assembled = Some(a);
            }
        }
        let assembled = assembled.expect("frame should assemble");
        assert_eq!(assembled.data, data, "reassembled bytes differ");
        assert_eq!(assembled.frags, 135);
        assert_eq!(assembled.meta, meta(1));
        assert!(r.is_empty());
        assert_eq!(r.stats().frames_assembled, 1);
    }

    #[test]
    fn fragments_arriving_out_of_order_still_assemble() {
        let data = payload(10_000, 11);
        let mut fragments = fragment(meta(5), &data).unwrap();
        fragments.reverse();
        // Interleave: every other fragment first, then the rest.
        let mut shuffled: Vec<_> = fragments.iter().step_by(2).cloned().collect();
        shuffled.extend(fragments.iter().skip(1).step_by(2).cloned());

        let mut r = Reassembler::new();
        let now = Instant::now();
        let mut out = None;
        for f in &shuffled {
            out = r.push(f, now).or(out);
        }
        assert_eq!(out.expect("should assemble").data, data);
    }

    #[test]
    fn duplicate_fragments_are_ignored_not_double_counted() {
        let data = payload(5_000, 3);
        let fragments = fragment(meta(2), &data).unwrap();
        let mut r = Reassembler::new();
        let now = Instant::now();

        r.push(&fragments[0], now);
        r.push(&fragments[0], now); // duplicate
        assert_eq!(r.stats().duplicate_fragments, 1);
        assert_eq!(r.stats().fragments_received, 2);

        let mut assembled = None;
        for f in &fragments[1..] {
            assembled = r.push(f, now).or(assembled);
        }
        assert_eq!(assembled.expect("still assembles").data, data);
        assert_eq!(r.stats().frames_assembled, 1);
        assert!(r.is_empty());
    }

    #[test]
    fn dropping_ten_percent_of_fragments_leaves_the_frame_incomplete() {
        let data = payload(150 * 1024, 99);
        let fragments = fragment(meta(1), &data).unwrap();
        let mut r = Reassembler::new();
        let now = Instant::now();

        // Drop every 10th fragment.
        let mut delivered = 0;
        for (i, f) in fragments.iter().enumerate() {
            if i % 10 == 9 {
                continue;
            }
            delivered += 1;
            assert!(
                r.push(f, now).is_none(),
                "an incomplete frame must not assemble"
            );
        }
        assert!(delivered < fragments.len());
        // The partial frame is still in the window until the timeout.
        assert_eq!(r.len(), 1);

        // 99 ms: still waiting.
        let dropped = r.expire(now + Duration::from_millis(99));
        assert!(dropped.is_empty(), "expired too early: {dropped:?}");
        assert_eq!(r.len(), 1);

        // 100 ms: dropped, and it is NOT an error — just a lost frame.
        let dropped = r.expire(now + REASSEMBLY_TIMEOUT);
        assert_eq!(dropped, vec![1]);
        assert!(r.is_empty(), "queue must not grow");
        assert_eq!(r.stats().frames_dropped_timeout, 1);
        assert_eq!(r.stats().frames_assembled, 0);
    }

    #[test]
    fn the_queue_never_exceeds_sixteen_frames() {
        let mut r = Reassembler::new();
        let now = Instant::now();
        // 200 frames, each missing its last fragment.
        for seq in 0..200u32 {
            let fragments = fragment(meta(seq), &payload(4_000, u64::from(seq) + 1)).unwrap();
            for f in fragments.iter().take(fragments.len() - 1) {
                assert!(r.push(f, now).is_none());
            }
            assert!(r.len() <= REASSEMBLY_WINDOW, "queue grew to {}", r.len());
        }
        assert_eq!(r.len(), REASSEMBLY_WINDOW);
        assert_eq!(r.stats().frames_evicted, 200 - REASSEMBLY_WINDOW as u64);
        // The survivors are the newest sixteen, in order.
        let seqs: Vec<u32> = r.slots.iter().map(|s| s.meta.frame_seq).collect();
        assert_eq!(seqs, (184..200).collect::<Vec<u32>>());
    }

    #[test]
    fn expire_leaves_fresh_frames_alone() {
        let mut r = Reassembler::new();
        let t0 = Instant::now();
        let a = fragment(meta(1), &payload(3_000, 1)).unwrap();
        let b = fragment(meta(2), &payload(3_000, 2)).unwrap();
        r.push(&a[0], t0);
        r.push(&b[0], t0 + Duration::from_millis(60));

        // At +100 ms, frame 1 is due but frame 2 is not.
        let dropped = r.expire(t0 + Duration::from_millis(100));
        assert_eq!(dropped, vec![1]);
        assert_eq!(r.len(), 1);
        assert_eq!(r.slots[0].meta.frame_seq, 2);
    }

    #[test]
    fn a_tiny_and_an_empty_frame_are_one_fragment() {
        let mut r = Reassembler::new();
        let now = Instant::now();

        let small = fragment(meta(1), &[1, 2, 3]).unwrap();
        assert_eq!(small.len(), 1);
        assert_eq!(small[0].frag_count, 1);
        assert_eq!(r.push(&small[0], now).unwrap().data, vec![1, 2, 3]);

        let empty = fragment(meta(2), &[]).unwrap();
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].chunk.len(), 0);
        let a = r.push(&empty[0], now).expect("empty frame assembles");
        assert!(a.data.is_empty());
    }

    #[test]
    fn mixed_frames_interleaved_assemble_independently() {
        let mut r = Reassembler::new();
        let now = Instant::now();
        let da = payload(20_000, 5);
        let db = payload(15_000, 6);
        let fa = fragment(meta(1), &da).unwrap();
        let fb = fragment(meta(2), &db).unwrap();

        let mut got_a = None;
        let mut got_b = None;
        for i in 0..fa.len().max(fb.len()) {
            if let Some(f) = fa.get(i) {
                got_a = r.push(f, now).or(got_a);
            }
            if let Some(f) = fb.get(i) {
                got_b = r.push(f, now).or(got_b);
            }
        }
        assert_eq!(got_a.expect("a").data, da);
        assert_eq!(got_b.expect("b").data, db);
        assert!(r.is_empty());
    }

    #[test]
    fn meta_flags_mapping() {
        let mut m = meta(1);
        assert_eq!(m.flags(), 1);
        assert!(m.keyframe);
        m.keyframe = false;
        assert_eq!(m.flags(), 0);
    }
}
