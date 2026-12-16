//! TCP framing: length-prefixed envelopes over a reliable byte stream (F1-5).
//!
//! `docs/protocol.md` §7.1: the envelope's `payload_len` is the frame length —
//! "penerima membaca tepat `payload_len` byte. Tidak ada delimiter."
//!
//! Rules implemented here:
//!
//! * a frame is `24-byte envelope || payload_len bytes`;
//! * a clean end of stream (EOF at a frame boundary) is `Ok(None)`, not an error;
//! * EOF or any I/O error **inside** a frame is a protocol error (truncated);
//! * `payload_len` is checked against the 1 MiB cap **before** any buffer is
//!   allocated — a hostile header cannot make us allocate 2 GiB;
//! * `seq` is per direction, starts at 1, and a duplicate inside the last 64
//!   frames is rejected (`DuplicateSeq`).

use std::collections::VecDeque;
use std::io::{self, Read, Write};

use super::TransportError;
use crate::protocol::{CodecError, ENVELOPE_LEN, Envelope, decode, encode};

/// How many recent `seq` values the duplicate window remembers.
pub const SEQ_WINDOW: usize = 64;
/// Largest payload we accept on a stream (mirrors `protocol::MAX_PAYLOAD_LEN`).
pub const MAX_FRAME_PAYLOAD: usize = 1024 * 1024;

/// Sliding window of recently seen sequence numbers (per direction).
#[derive(Debug, Clone, Default)]
pub struct SeqWindow {
    recent: VecDeque<u32>,
}

impl SeqWindow {
    /// Empty window.
    pub fn new() -> SeqWindow {
        SeqWindow {
            recent: VecDeque::with_capacity(SEQ_WINDOW),
        }
    }

    /// Record `seq`; `false` when it was seen in the last [`SEQ_WINDOW`] frames.
    ///
    /// `seq = 0` is always accepted: the handshake frames before the host
    /// assigns a session use 0 and are not sequence-checked (§2).
    pub fn accept(&mut self, seq: u32) -> bool {
        if seq == 0 {
            return true;
        }
        if self.recent.contains(&seq) {
            return false;
        }
        if self.recent.len() == SEQ_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(seq);
        true
    }

    /// Forget everything (new session).
    pub fn clear(&mut self) {
        self.recent.clear();
    }

    /// How many sequence numbers are remembered (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.recent.len()
    }

    /// `true` when nothing has been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.recent.is_empty()
    }
}

/// Serialize one frame and write it to `writer` (flushing a `BufWriter` is the
/// caller's job; `TcpStream` is unbuffered so this is one `write_all`).
pub fn write_frame<W: Write>(
    writer: &mut W,
    envelope: &Envelope,
    payload: &[u8],
) -> Result<(), TransportError> {
    let frame = encode(envelope, payload);
    writer
        .write_all(&frame)
        .map_err(|e| TransportError::io(&e))?;
    writer.flush().map_err(|e| TransportError::io(&e))
}

/// Read exactly one frame.
///
/// Returns `Ok(None)` when the stream ends cleanly at a frame boundary (the
/// peer closed the connection between frames) and [`TransportError::Codec`]
/// when it ends in the middle of a frame.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<(Envelope, Vec<u8>)>, TransportError> {
    // 1. The first byte decides "clean EOF" vs "frame starts here".
    let mut first = [0u8; 1];
    let n = read_some(reader, &mut first)?;
    if n == 0 {
        return Ok(None);
    }
    read_frame_after_first(reader, first[0]).map(Some)
}

/// Read one frame whose first byte has already been consumed.
///
/// Splitting this out lets a caller bound only the wait for a frame to
/// *start* (read-timeout on the first byte) and then finish the frame without
/// that timeout: giving up mid-frame would lose the consumed bytes and
/// desynchronise every later read on the stream.
pub fn read_frame_after_first<R: Read>(
    reader: &mut R,
    first: u8,
) -> Result<(Envelope, Vec<u8>), TransportError> {
    // 2. The rest of the header (23 bytes) must arrive.
    let mut header = [0u8; ENVELOPE_LEN];
    header[0] = first;
    read_exact_or_truncated(reader, &mut header[1..])?;

    // 3. Header-only checks first: magic / version / payload cap. No payload
    //    buffer is allocated until `parse_header` accepted the declared length.
    let envelope = Envelope::parse_header(&header).map_err(TransportError::Codec)?;

    // 4. Now the payload is known to be <= 1 MiB.
    let len = envelope.payload_len as usize;
    let mut payload = vec![0u8; len];
    if len > 0 {
        read_exact_or_truncated(reader, &mut payload)?;
    }

    // Re-run the shared decoder over header+payload so every envelope rule
    // (magic, version, cap) has one implementation, not two.
    let mut frame = Vec::with_capacity(ENVELOPE_LEN + len);
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    let (envelope, payload) = decode(&frame).map_err(TransportError::Codec)?;
    Ok((envelope, payload.to_vec()))
}

/// Read once, mapping a zero-length read on a non-empty buffer to EOF (0).
fn read_some<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize, TransportError> {
    reader.read(buf).map_err(|e| TransportError::io(&e))
}

/// `read_exact`, but EOF becomes a truncated-frame protocol error.
fn read_exact_or_truncated<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<(), TransportError> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(TransportError::Codec(CodecError::Truncated {
                    need: buf.len() + ENVELOPE_LEN,
                    got: filled,
                }));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(TransportError::io(&e)),
        }
    }
    Ok(())
}

/// A TCP stream with per-direction framing state: outgoing `seq` counter and
/// the incoming duplicate window.
///
/// F1-6 (server) and F1-12 (host) use this instead of hand-rolling counters.
/// `S` is any `Read + Write`; tests use a `TcpStream` pair or an in-memory cursor.
pub struct FramedStream<S> {
    stream: S,
    send_seq: u32,
    recv_window: SeqWindow,
}

impl<S> FramedStream<S> {
    /// Wrap a stream. Both directions start at `seq = 1`.
    pub fn new(stream: S) -> FramedStream<S> {
        FramedStream {
            stream,
            send_seq: 1,
            recv_window: SeqWindow::new(),
        }
    }

    /// The next `seq` this side will put on the wire.
    pub fn next_seq(&self) -> u32 {
        self.send_seq
    }

    /// Forget the received sequence history (between sessions).
    pub fn reset_session(&mut self) {
        self.recv_window.clear();
    }

    /// Borrow the underlying stream.
    pub fn get_mut(&mut self) -> &mut S {
        &mut self.stream
    }
}

impl<S: Read + Write> FramedStream<S> {
    /// Send one frame; `seq` is filled in from the counter and returned.
    pub fn send(&mut self, mut envelope: Envelope, payload: &[u8]) -> Result<u32, TransportError> {
        envelope.seq = self.send_seq;
        write_frame(&mut self.stream, &envelope, payload)?;
        let used = self.send_seq;
        self.send_seq = self.send_seq.wrapping_add(1);
        Ok(used)
    }

    /// Receive one frame, enforcing the duplicate window.
    ///
    /// `Ok(None)` = clean peer shutdown.
    pub fn recv(&mut self) -> Result<Option<(Envelope, Vec<u8>)>, TransportError> {
        match read_frame(&mut self.stream)? {
            None => Ok(None),
            Some((envelope, payload)) => {
                if !self.recv_window.accept(envelope.seq) {
                    return Err(TransportError::DuplicateSeq { seq: envelope.seq });
                }
                Ok(Some((envelope, payload)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::msg::msg_type;
    use std::io::Cursor;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn env(msg_type: u16, session_id: u64, seq: u32, payload_len: u32) -> Envelope {
        Envelope::new(msg_type, session_id, seq, payload_len)
    }

    fn raw_header(msg_type: u16, payload_len: u32) -> Vec<u8> {
        env(msg_type, 0, 1, payload_len).encode().to_vec()
    }

    #[test]
    fn frame_round_trip_through_memory() {
        let mut buf = Vec::new();
        let payload = vec![0x5a; 400];
        write_frame(&mut buf, &env(msg_type::PING, 7, 3, 0), &payload).unwrap();

        let mut cursor = Cursor::new(buf);
        let (envelope, got) = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(envelope.msg_type, msg_type::PING);
        assert_eq!(envelope.session_id, 7);
        assert_eq!(envelope.seq, 3);
        assert_eq!(envelope.payload_len, 400);
        assert_eq!(got, payload);
    }

    #[test]
    fn two_frames_back_to_back_are_read_in_order() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &env(msg_type::PING, 1, 1, 0), b"one").unwrap();
        write_frame(&mut buf, &env(msg_type::PONG, 1, 2, 0), b"two").unwrap();

        let mut cursor = Cursor::new(buf);
        let (e1, p1) = read_frame(&mut cursor).unwrap().unwrap();
        let (e2, p2) = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(
            (e1.msg_type, p1.as_slice()),
            (msg_type::PING, b"one".as_slice())
        );
        assert_eq!(
            (e2.msg_type, p2.as_slice()),
            (msg_type::PONG, b"two".as_slice())
        );
        // Then a clean EOF.
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn empty_stream_is_a_clean_eof() {
        let mut cursor = Cursor::new(Vec::new());
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn empty_payload_frame_round_trips() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &env(msg_type::PING, 0, 1, 0), &[]).unwrap();
        assert_eq!(buf.len(), ENVELOPE_LEN);
        let mut cursor = Cursor::new(buf);
        let (envelope, payload) = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(envelope.payload_len, 0);
        assert!(payload.is_empty());
    }

    #[test]
    fn truncated_header_is_a_protocol_error_not_a_panic() {
        let header = raw_header(msg_type::PING, 10);
        let mut cursor = Cursor::new(header[..10].to_vec());
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(matches!(
            err,
            TransportError::Codec(CodecError::Truncated { .. })
        ));
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn truncated_payload_is_a_protocol_error() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &env(msg_type::PING, 1, 1, 0), &[1, 2, 3, 4]).unwrap();
        buf.truncate(buf.len() - 1);
        let mut cursor = Cursor::new(buf);
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(
            matches!(err, TransportError::Codec(CodecError::Truncated { .. })),
            "{err:?}"
        );
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn bad_magic_is_rejected_without_reading_the_payload() {
        let mut header = raw_header(msg_type::PING, 1024);
        header[0] = b'X';
        let mut cursor = Cursor::new(header);
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(matches!(err, TransportError::Codec(CodecError::BadMagic)));
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn two_mib_payload_len_is_rejected_before_allocating() {
        // Header claims 2 MiB but only the header is present: the reader must
        // refuse on the header alone (no 2 MiB buffer, no hang waiting for it).
        let header = raw_header(msg_type::VIDEO_FRAME, 2 * 1024 * 1024);
        let mut cursor = Cursor::new(header);
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(
            matches!(err, TransportError::Codec(CodecError::PayloadTooLarge { len }) if len == 2 * 1024 * 1024),
            "{err:?}"
        );
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn exactly_one_mib_payload_is_allowed() {
        let payload = vec![0u8; MAX_FRAME_PAYLOAD];
        let mut buf = Vec::new();
        write_frame(&mut buf, &env(msg_type::VIDEO_FRAME, 1, 1, 0), &payload).unwrap();
        let mut cursor = Cursor::new(buf);
        let (envelope, got) = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(envelope.payload_len as usize, MAX_FRAME_PAYLOAD);
        assert_eq!(got.len(), MAX_FRAME_PAYLOAD);
    }

    #[test]
    fn seq_window_remembers_the_last_64() {
        let mut w = SeqWindow::new();
        for seq in 1..=64u32 {
            assert!(w.accept(seq), "seq {seq} should be fresh");
        }
        assert_eq!(w.len(), SEQ_WINDOW);
        // A duplicate inside the window is rejected.
        assert!(!w.accept(32));
        // The 65th pushes seq 1 out, so seq 1 is accepted again.
        assert!(w.accept(65));
        assert!(w.accept(1));
        assert!(!w.accept(65));
    }

    #[test]
    fn seq_zero_is_never_checked() {
        let mut w = SeqWindow::new();
        assert!(w.accept(0));
        assert!(w.accept(0));
        assert!(w.accept(0));
        assert!(w.is_empty());
    }

    #[test]
    fn framed_stream_numbers_outgoing_frames() {
        let mut buf = Vec::new();
        // A Vec<u8> is Write but not Read, so use a Cursor over a temp buffer
        // for the write side only.
        let mut cursor = Cursor::new(&mut buf);
        {
            let mut framed = FramedStream::new(&mut cursor);
            assert_eq!(framed.next_seq(), 1);
            assert_eq!(
                framed.send(env(msg_type::PING, 5, 999, 0), b"a").unwrap(),
                1
            );
            assert_eq!(
                framed.send(env(msg_type::PING, 5, 999, 0), b"b").unwrap(),
                2
            );
            assert_eq!(framed.next_seq(), 3);
        }
        // The seq in the envelope was overwritten by the counter.
        let mut reader = Cursor::new(buf);
        let (e1, _) = read_frame(&mut reader).unwrap().unwrap();
        let (e2, _) = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(e1.seq, 1);
        assert_eq!(e2.seq, 2);
    }

    #[test]
    fn framed_stream_rejects_a_duplicate_seq() {
        // Two frames with the same seq arrive → second is a protocol error.
        let mut buf = Vec::new();
        write_frame(&mut buf, &env(msg_type::PING, 5, 7, 0), b"x").unwrap();
        write_frame(&mut buf, &env(msg_type::PING, 5, 7, 0), b"x").unwrap();

        let mut cursor = Cursor::new(buf);
        let mut framed = FramedStream::new(&mut cursor);
        assert!(framed.recv().unwrap().is_some());
        let err = framed.recv().unwrap_err();
        assert_eq!(err, TransportError::DuplicateSeq { seq: 7 });
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
    }

    #[test]
    fn tcp_loopback_1000_frames_in_order_and_intact() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let writer = thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            let mut framed = FramedStream::new(stream);
            for i in 0..1000u32 {
                let payload = format!("frame-{i:04}-{}", "x".repeat((i % 37) as usize));
                framed
                    .send(
                        env(msg_type::PING, 0xfeed, i + 1, payload.len() as u32),
                        payload.as_bytes(),
                    )
                    .unwrap();
            }
            // Dropping the stream closes the connection cleanly.
        });

        let (stream, _) = listener.accept().unwrap();
        let mut framed = FramedStream::new(stream);
        let started = std::time::Instant::now();
        let mut seen = 0u32;
        while let Some((envelope, payload)) = framed.recv().unwrap() {
            seen += 1;
            let expected = format!(
                "frame-{:04}-{}",
                seen - 1,
                "x".repeat(((seen - 1) % 37) as usize)
            );
            assert_eq!(envelope.seq, seen);
            assert_eq!(envelope.session_id, 0xfeed);
            assert_eq!(payload, expected.as_bytes());
        }
        let elapsed = started.elapsed();
        writer.join().unwrap();
        assert_eq!(seen, 1000);
        eprintln!("1000 frames over loopback TCP in {elapsed:?}");
    }

    #[test]
    fn tcp_peer_drop_mid_frame_is_classified_not_a_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let writer = thread::spawn(move || {
            use std::io::Write as _;
            let mut stream = TcpStream::connect(addr).unwrap();
            let mut buf = Vec::new();
            write_frame(&mut buf, &env(msg_type::PING, 1, 1, 0), &[7u8; 64]).unwrap();
            // Send only half of the frame, then hang up.
            let half = buf.len() / 2;
            stream.write_all(&buf[..half]).unwrap();
            stream.flush().unwrap();
        });

        let (stream, _) = listener.accept().unwrap();
        let mut framed = FramedStream::new(stream);
        let err = framed.recv().unwrap_err();
        assert!(
            matches!(
                err,
                TransportError::Codec(CodecError::Truncated { .. }) | TransportError::Io { .. }
            ),
            "unexpected error: {err:?}"
        );
        // A drop mid-frame is a protocol violation, not a silent "peer left".
        assert_eq!(err.code(), crate::ErrorCode::ProtocolError);
        writer.join().unwrap();
    }

    #[test]
    fn tcp_peer_gone_before_any_frame_is_a_clean_none() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            drop(stream);
        });
        let (stream, _) = listener.accept().unwrap();
        let mut framed = FramedStream::new(stream);
        assert!(framed.recv().unwrap().is_none());
        writer.join().unwrap();
    }
}
