//! Viewer-side relay client: ask the relay for a bridge to a parked host.
//!
//! Moved here from the server crate (F1-8) because it is **client** code — the
//! viewer in F1-12 needs it, and the viewer does not depend on the server.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use crate::protocol::Envelope;
use crate::protocol::msg::{Message, RelayAlloc};
use crate::transport::tcp::{read_frame, write_frame};

/// How long we wait for the relay to answer `RELAY_ALLOC`.
pub const RELAY_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

fn send_message(stream: &mut TcpStream, message: &Message, seq: u32) -> io::Result<()> {
    let payload = message
        .encode_payload()
        .map_err(|e| io::Error::other(e.to_string()))?;
    write_frame(
        stream,
        &Envelope::new(message.msg_type(), 0, seq, payload.len() as u32),
        &payload,
    )
    .map_err(|e| io::Error::other(e.to_string()))
}

/// Connect to `relay_addr`, ask for a bridge to `host_id`, and return the socket
/// that now carries the session (or an error).
///
/// Errors are mapped onto `io::ErrorKind` so callers can branch:
///
/// * `NotConnected` — the relay answered `PEER_OFFLINE` (no parked host);
/// * `TimedOut` — the relay did not answer in time;
/// * `Other` — the relay refused with `ERROR` (busy, bad request).
pub fn request_bridge(
    relay_addr: SocketAddr,
    session_id: u64,
    host_id: [u8; 9],
    server_pubkey: &[u8; 32],
) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect(relay_addr)?;
    stream.set_read_timeout(Some(RELAY_REPLY_TIMEOUT))?;
    send_message(
        &mut stream,
        &Message::RelayAlloc(RelayAlloc {
            session_id,
            host_id,
        }),
        1,
    )?;
    let (envelope, payload) = match read_frame(&mut stream) {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "relay closed before answering RELAY_ALLOC",
            ));
        }
        Err(e) => return Err(io::Error::other(e.to_string())),
    };
    match Message::decode_payload(envelope.msg_type, &payload) {
        Ok(Message::RelayOk(ok)) if ok.verify(server_pubkey) => {
            stream.set_read_timeout(None)?;
            Ok(stream)
        }
        Ok(Message::RelayOk(_)) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "relay reply failed pin verification (server_key_mismatch)",
        )),
        Ok(Message::PeerOffline(_)) => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "no parked host for that ID",
        )),
        Ok(Message::Error(err)) => Err(io::Error::other(format!(
            "relay refused: code {} {}",
            err.code, err.detail
        ))),
        Ok(other) => Err(io::Error::other(format!(
            "unexpected relay reply 0x{:04x}",
            other.msg_type()
        ))),
        Err(e) => Err(io::Error::other(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    fn fake_server_pubkey() -> [u8; 32] {
        crate::identity::DeviceIdentity::from_seed(&[0x5e; 32]).public_key()
    }

    use super::*;
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

    #[test]
    fn a_dead_relay_is_an_io_error() {
        let dead = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            addr
        };
        let err = request_bridge(dead, 1, *b"123456789", &fake_server_pubkey()).unwrap_err();
        // Connection refused, not a panic.
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut
            ),
            "{err:?}"
        );
    }

    #[test]
    fn a_relay_that_answers_peer_offline_maps_to_not_connected() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Read the RELAY_ALLOC frame, then answer PEER_OFFLINE.
            let _ = read_frame(&mut stream).unwrap();
            send_message(
                &mut stream,
                &Message::PeerOffline(crate::protocol::msg::PeerOffline { id: *b"123456789" }),
                1,
            )
            .unwrap();
        });

        let err = request_bridge(addr, 1, *b"123456789", &fake_server_pubkey()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
        server.join().unwrap();
    }

    #[test]
    fn a_relay_that_answers_relay_ok_hands_back_a_usable_stream() {
        use std::io::{Read, Write};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_frame(&mut stream).unwrap();
            send_message(
                &mut stream,
                &Message::RelayOk(crate::protocol::msg::RelayOk::signed(
                    &crate::identity::DeviceIdentity::from_seed(&[0x5e; 32]),
                    [127, 0, 0, 1],
                    21117,
                    [7u8; 16],
                )),
                1,
            )
            .unwrap();
            // Echo whatever the client sends.
            let mut buf = [0u8; 9];
            let n = stream.read(&mut buf).unwrap();
            stream.write_all(&buf[..n]).unwrap();
        });

        let mut stream = request_bridge(addr, 5, *b"123456789", &fake_server_pubkey()).unwrap();
        stream.write_all(b"ping-pong").unwrap();
        let mut back = [0u8; 9];
        stream.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"ping-pong");
        server.join().unwrap();
    }

    #[test]
    fn a_relay_error_reply_is_surfaced() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_frame(&mut stream).unwrap();
            send_message(
                &mut stream,
                &Message::Error(crate::protocol::msg::ErrorMsg {
                    code: crate::ErrorCode::Busy.as_u8(),
                    detail: "relay is full".to_owned(),
                }),
                1,
            )
            .unwrap();
        });

        let err = request_bridge(addr, 1, *b"123456789", &fake_server_pubkey()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(err.to_string().contains("relay is full"), "{err}");
        server.join().unwrap();
    }
}
