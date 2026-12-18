//! Video pipeline (F1-10): frames → fragments → datagrams, and the feedback that
//! steers quality.
//!
//! * [`fragment`] / [`Reassembler`] — `VIDEO_FRAME` fragmentation (§5.2) with the
//!   16-frame window and 100 ms incomplete-frame timeout (§10).
//! * [`QualityController`] — host-side reaction to `VIDEO_FEEDBACK` (§5.3):
//!   lower on loss > 5 % or RTT > 200 ms, raise after 5 good seconds.
//! * [`FeedbackTracker`] — viewer-side: frames received → one `VIDEO_FEEDBACK`
//!   per second.
//! * [`H264Gate`] — viewer-side: drop H.264 frames after a gap until the next
//!   IDR and ask for one (ADR-0009 §5).
//! * [`KeyframeGate`] — `KEYFRAME_REQUEST` (§5.4). In the MJPEG phase every
//!   frame is a keyframe, so *any* pending request is satisfied by the next
//!   frame; the gate only tracks whether one was asked for.
//!
//! The capture side (`crate::capture::Frame`) plugs in through
//! [`FrameMeta::from_capture`] / [`fragment_frame`].

pub mod feedback;
pub mod frag;
pub mod gate;
pub mod h264;

use crate::capture::Frame;
use crate::protocol::msg::{KeyframeRequest, VideoConfig, codec};
pub use feedback::{FeedbackTracker, QualityChange, QualityController, estimate_bitrate_kbps};
pub use frag::{AssembledFrame, FrameMeta, Reassembler, ReassemblyStats, frag_count_for, fragment};
pub use gate::{GateStats, H264Gate, KEYFRAME_REQUEST_INTERVAL, Verdict};

/// `KEYFRAME_REQUEST.reason` values (§5.4).
pub mod keyframe_reason {
    /// First frame after connecting.
    pub const CONNECT: u8 = 0;
    /// Too many frames lost.
    pub const LOSS: u8 = 1;
    /// The user asked for a refresh.
    pub const MANUAL: u8 = 2;
}

/// Something went wrong in the video pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoError {
    /// A frame that does not fit the `frag_count: u16` header field.
    FrameTooLarge {
        /// Payload size we were given.
        len: usize,
        /// Largest payload that fits.
        max: usize,
    },
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VideoError::FrameTooLarge { len, max } => {
                write!(
                    f,
                    "frame of {len} bytes exceeds the {max}-byte fragment limit"
                )
            }
        }
    }
}

impl std::error::Error for VideoError {}

impl FrameMeta {
    /// Metadata for a captured [`Frame`], with the sequence number the caller
    /// assigned (`Frame::frame_seq` is the capture counter and is already the
    /// protocol's `frame_seq`).
    pub fn from_capture(frame: &Frame) -> FrameMeta {
        FrameMeta {
            frame_seq: frame.frame_seq,
            ts_us: frame.ts_us,
            codec: frame.codec,
            keyframe: frame.keyframe,
            width: frame.width,
            height: frame.height,
        }
    }
}

/// Fragment a captured frame for the datagram channel.
pub fn fragment_frame(frame: &Frame) -> Result<Vec<crate::protocol::msg::VideoFrame>, VideoError> {
    fragment(FrameMeta::from_capture(frame), &frame.data)
}

/// Build the `VIDEO_CONFIG` the host announces for an output.
///
/// `gop_frames = 1`: MJPEG has no inter-frame prediction, every frame is a
/// keyframe. `bitrate_kbps` is only a starting estimate (see
/// [`estimate_bitrate_kbps`]); the `QualityController` corrects it from
/// feedback.
pub fn config_for(width: u16, height: u16, fps: u8, quality: u8) -> VideoConfig {
    VideoConfig {
        codec: codec::JPEG,
        width,
        height,
        fps_target: fps,
        bitrate_kbps: estimate_bitrate_kbps(width, height, fps, quality),
        gop_frames: 1,
    }
}

/// Tracks whether the host owes the viewer a keyframe.
///
/// MJPEG makes this simple: the next captured frame *is* the keyframe. The gate
/// exists so the host loop has one place to ask "did the viewer request one?".
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct KeyframeGate {
    pending: bool,
    requests: u32,
}

impl KeyframeGate {
    /// Arm the gate from a `KEYFRAME_REQUEST`.
    pub fn on_request(&mut self, _request: &KeyframeRequest) -> bool {
        self.requests += 1;
        self.pending = true;
        true
    }

    /// Take the pending request: `true` means "this frame satisfies a keyframe
    /// request". Clears the gate.
    pub fn take(&mut self) -> bool {
        std::mem::replace(&mut self.pending, false)
    }

    /// Is a request still waiting to be satisfied?
    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// How many requests were received since construction.
    pub fn requests(&self) -> u32 {
        self.requests
    }
}

/// Consecutive lost frames after which the viewer asks for a keyframe (§5.2).
/// MJPEG only: H.264 loss goes through [`H264Gate`].
pub const KEYFRAME_LOSS_STREAK: u32 = 3;

/// Viewer-side rule: after [`KEYFRAME_LOSS_STREAK`] dropped frames in a row,
/// send `KEYFRAME_REQUEST{reason = LOSS}`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct KeyframePolicy {
    streak: u32,
}

impl KeyframePolicy {
    /// A frame arrived complete: the streak resets.
    pub fn on_frame_assembled(&mut self) {
        self.streak = 0;
    }

    /// A frame was dropped (timeout or evicted). Returns `true` exactly once per
    /// streak when the viewer should ask for a keyframe.
    pub fn on_frame_dropped(&mut self) -> bool {
        self.streak = self.streak.saturating_add(1);
        self.streak == KEYFRAME_LOSS_STREAK
    }

    /// Lost frames in the current streak.
    pub fn streak(&self) -> u32 {
        self.streak
    }

    /// The request to send when [`Self::on_frame_dropped`] returns `true`.
    pub fn request() -> KeyframeRequest {
        KeyframeRequest {
            reason: keyframe_reason::LOSS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::msg::{MAX_VIDEO_CHUNK, VideoFrame};
    use std::net::UdpSocket;
    use std::thread;
    use std::time::{Duration, Instant};

    fn capture_frame(seq: u32, payload: &[u8]) -> Frame {
        Frame {
            data: payload.to_vec(),
            width: 1920,
            height: 1080,
            ts_us: 100 * u64::from(seq),
            codec: codec::JPEG,
            keyframe: true,
            frame_seq: seq,
        }
    }

    #[test]
    fn config_announces_mjpeg_every_frame_a_keyframe() {
        let cfg = config_for(1920, 1080, 30, 70);
        assert_eq!(cfg.codec, codec::JPEG);
        assert_eq!((cfg.width, cfg.height), (1920, 1080));
        assert_eq!(cfg.fps_target, 30);
        assert_eq!(cfg.gop_frames, 1);
        assert!(cfg.bitrate_kbps > 1_000, "bitrate {}", cfg.bitrate_kbps);
    }

    #[test]
    fn keyframe_gate_satisfies_one_request_per_frame() {
        let mut gate = KeyframeGate::default();
        assert!(!gate.is_pending());
        assert!(!gate.take(), "nothing requested yet");

        let req = KeyframeRequest {
            reason: keyframe_reason::LOSS,
        };
        assert!(gate.on_request(&req));
        assert!(gate.is_pending());
        assert!(gate.take(), "the next frame is the keyframe");
        assert!(!gate.take(), "only once");
        assert!(!gate.is_pending());
        assert_eq!(gate.requests(), 1);

        // Two requests coalesce into one pending keyframe.
        gate.on_request(&KeyframeRequest {
            reason: keyframe_reason::CONNECT,
        });
        gate.on_request(&KeyframeRequest {
            reason: keyframe_reason::MANUAL,
        });
        assert!(gate.take());
        assert!(!gate.take());
        assert_eq!(gate.requests(), 3);
    }

    #[test]
    fn keyframe_policy_asks_after_three_lost_frames_in_a_row() {
        let mut p = KeyframePolicy::default();
        assert!(!p.on_frame_dropped(), "1 lost: not yet");
        assert!(!p.on_frame_dropped(), "2 lost: not yet");
        assert!(p.on_frame_dropped(), "3 lost in a row: ask for a keyframe");
        assert!(!p.on_frame_dropped(), "4 lost: already asked, do not spam");
        assert_eq!(p.streak(), 4);

        // A frame arrives: the streak resets.
        p.on_frame_assembled();
        assert_eq!(p.streak(), 0);
        assert!(!p.on_frame_dropped());
        assert!(!p.on_frame_dropped());
        assert!(p.on_frame_dropped(), "a fresh streak asks again");
        assert_eq!(KeyframePolicy::request().reason, keyframe_reason::LOSS);
    }

    #[test]
    fn captured_frame_meta_uses_the_capture_sequence_and_timestamps() {
        let f = capture_frame(9, &[1, 2, 3]);
        let meta = FrameMeta::from_capture(&f);
        assert_eq!(meta.frame_seq, 9);
        assert_eq!(meta.ts_us, 900);
        assert_eq!(meta.codec, codec::JPEG);
        assert!(meta.keyframe);
        let frags = fragment_frame(&f).unwrap();
        assert_eq!(frags.len(), 1);
        assert_eq!(frags[0].frame_seq, 9);
        assert_eq!(frags[0].chunk, vec![1, 2, 3]);
    }

    #[test]
    fn a_huge_frame_is_refused_with_a_clear_error() {
        let too_big = MAX_VIDEO_CHUNK * 65_536;
        let meta = FrameMeta {
            frame_seq: 1,
            ts_us: 0,
            codec: codec::JPEG,
            keyframe: true,
            width: 1920,
            height: 1080,
        };
        let err = fragment(meta, &vec![0u8; too_big]).unwrap_err();
        assert_eq!(
            err,
            VideoError::FrameTooLarge {
                len: too_big,
                max: MAX_VIDEO_CHUNK * u16::MAX as usize
            }
        );
        assert!(err.to_string().contains("exceeds"));
    }

    /// A 150 KiB frame is 135 datagrams sent back-to-back; the Windows default
    /// UDP receive buffer is 64 KiB, so on a busy machine the burst overflows it
    /// and the reassembly waits forever. Ask for a 1 MiB buffer before sending.
    #[cfg(windows)]
    fn widen_receive_buffer(socket: &UdpSocket) {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{SO_RCVBUF, SOCKET, SOL_SOCKET, setsockopt};
        let bytes: i32 = 1 << 20;
        // SAFETY: `socket` is a live bound UDP socket and `bytes` is a valid
        // i32 option value; the slice borrows `bytes` for the call only.
        let rc = unsafe {
            setsockopt(
                SOCKET(socket.as_raw_socket() as usize),
                SOL_SOCKET,
                SO_RCVBUF,
                Some(std::slice::from_raw_parts(
                    &bytes as *const i32 as *const u8,
                    std::mem::size_of::<i32>(),
                )),
            )
        };
        assert_eq!(rc, 0, "SO_RCVBUF: {}", std::io::Error::last_os_error());
    }

    #[cfg(not(windows))]
    fn widen_receive_buffer(_socket: &UdpSocket) {}

    /// The acceptance "loopback latency < 50 ms": a real 1080p-sized JPEG is
    /// fragmented, sent over real UDP sockets on 127.0.0.1 and reassembled.
    #[test]
    fn loopback_udp_latency_of_a_150k_frame_is_under_50ms() {
        // A deterministic 150 KiB payload.
        let mut data = vec![0u8; 150 * 1024];
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for b in &mut data {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 24) as u8;
        }
        let fragments = fragment(
            FrameMeta {
                frame_seq: 1,
                ts_us: 0,
                codec: codec::JPEG,
                keyframe: true,
                width: 1920,
                height: 1080,
            },
            &data,
        )
        .unwrap();
        assert_eq!(fragments.len(), 135);

        // Best of up to three runs: the 50 ms budget is about the loopback path,
        // not about scheduler noise from other tests running in parallel — a
        // single cold start on a busy machine can spike one run past it.
        let mut best = Duration::MAX;
        let mut runs = Vec::new();
        for _ in 0..3 {
            let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
            widen_receive_buffer(&rx);
            let rx_addr = rx.local_addr().unwrap();
            let tx = UdpSocket::bind("127.0.0.1:0").unwrap();

            let receiver = thread::spawn(move || {
                rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reasm = Reassembler::new();
                let mut buf = [0u8; 1400];
                let now = Instant::now();
                loop {
                    let (len, _) = rx.recv_from(&mut buf).expect("recv");
                    let (envelope, payload) =
                        crate::transport::decode_datagram(&buf[..len]).unwrap();
                    assert_eq!(
                        envelope.msg_type,
                        crate::protocol::msg::msg_type::VIDEO_FRAME
                    );
                    let frame = VideoFrame::decode_body(&payload).unwrap();
                    if let Some(done) = reasm.push(&frame, Instant::now()) {
                        return (done, now.elapsed());
                    }
                }
            });

            let t0 = Instant::now();
            for f in &fragments {
                let payload = f.encode_body();
                let envelope = crate::protocol::Envelope::new(
                    crate::protocol::msg::msg_type::VIDEO_FRAME,
                    0,
                    0,
                    payload.len() as u32,
                );
                let datagram = crate::transport::encode_datagram(&envelope, &payload).unwrap();
                tx.send_to(&datagram, rx_addr).unwrap();
            }
            let (done, rx_elapsed) = receiver.join().expect("receiver thread");
            let total = t0.elapsed();

            assert_eq!(done.data, data, "reassembled bytes differ");
            assert_eq!(done.frags, 135);
            eprintln!(
                "loopback: 150 KiB frame, 135 fragments — send→assembled {:.2} ms (receiver clock {:.2} ms)",
                total.as_secs_f64() * 1000.0,
                rx_elapsed.as_secs_f64() * 1000.0
            );
            runs.push(total);
            best = best.min(total);
            if best < Duration::from_millis(50) {
                break;
            }
        }
        assert!(
            best < Duration::from_millis(50),
            "loopback latency {best:?} exceeds 50 ms (runs: {runs:?})"
        );
    }
}
