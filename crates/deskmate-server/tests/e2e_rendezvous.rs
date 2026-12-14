//! End-to-end check of the *binary*: spawn `deskmate-server`, send a real
//! signed `REGISTER` over UDP, expect `REGISTER_OK`, then a `LOOKUP` and expect
//! `LOOKUP_OK` with the host's observed address.
//!
//! This is the only test that exercises `main.rs` ↔ socket ↔ library together;
//! everything else calls the library directly.

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use deskmate_core::identity::DeviceIdentity;
use deskmate_core::protocol::msg::{Lookup, Message, Register};
use deskmate_core::protocol::{Envelope, encode};
use deskmate_core::transport::decode_datagram;

const SEED_HOST: [u8; 32] = [0x11; 32];

/// Kill the child on drop so a failed assertion cannot leak a server process.
struct ServerGuard(Child);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn datagram(message: Message) -> Vec<u8> {
    let payload = message.encode_payload().unwrap();
    let envelope = Envelope::new(message.msg_type(), 0, 1, payload.len() as u32);
    encode(&envelope, &payload)
}

fn parse(datagram: &[u8]) -> Message {
    let (envelope, payload) = decode_datagram(datagram).unwrap();
    Message::decode_payload(envelope.msg_type, &payload).unwrap()
}

#[test]
fn binary_serves_register_and_lookup_over_real_udp() {
    // Pick a free port by binding and immediately releasing it.
    let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let bind = format!("127.0.0.1:{}", addr.port());

    let binary = env!("CARGO_BIN_EXE_deskmate-server");
    let mut child = Command::new(binary)
        .args(["--bind", &bind])
        .env("DESKMATE_LOG", "debug")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn deskmate-server");
    let stderr = child.stderr.take().expect("stderr piped");
    let guard = ServerGuard(child);

    // Wait for the "listening" banner instead of sleeping a fixed time.
    let mut reader = BufReader::new(stderr);
    let mut log = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut line = String::new();
    let mut saw_listen = false;
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        log.push_str(&line);
        if line.contains("mendengarkan") {
            saw_listen = true;
            break;
        }
    }
    assert!(
        saw_listen,
        "server never logged that it is listening; log:\n{log}"
    );

    let server: SocketAddr = bind.parse().unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // --- REGISTER → REGISTER_OK -----------------------------------------
    let identity = DeviceIdentity::from_seed(&SEED_HOST);
    let id: [u8; 9] = identity.device_id().into_bytes().try_into().unwrap();
    let register = Register::signed(&identity, id, 21116, 90);
    assert!(register.verify(), "our own signature must verify");
    client
        .send_to(&datagram(Message::Register(register)), server)
        .unwrap();

    let mut buf = [0u8; 1500];
    let (len, _) = client.recv_from(&mut buf).expect("no REGISTER_OK reply");
    match parse(&buf[..len]) {
        Message::RegisterOk(ok) => {
            assert_eq!(ok.id, id);
            assert_eq!(ok.heartbeat_s, 30);
        }
        other => panic!("expected REGISTER_OK, got {other:?}"),
    }

    // --- LOOKUP → LOOKUP_OK (from a second socket, the "viewer") --------
    let viewer = UdpSocket::bind("127.0.0.1:0").unwrap();
    viewer
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    viewer
        .send_to(&datagram(Message::Lookup(Lookup { id })), server)
        .unwrap();
    let (len, _) = viewer.recv_from(&mut buf).expect("no LOOKUP_OK reply");
    match parse(&buf[..len]) {
        Message::LookupOk(ok) => {
            assert_eq!(ok.id, id);
            assert_eq!(ok.port, client.local_addr().unwrap().port());
            assert_eq!(ok.pubkey, identity.public_key());
        }
        other => panic!("expected LOOKUP_OK, got {other:?}"),
    }

    // --- LOOKUP for an unknown ID → PEER_OFFLINE ------------------------
    viewer
        .send_to(
            &datagram(Message::Lookup(Lookup { id: *b"999999999" })),
            server,
        )
        .unwrap();
    let (len, _) = viewer.recv_from(&mut buf).expect("no PEER_OFFLINE reply");
    assert!(matches!(parse(&buf[..len]), Message::PeerOffline(_)));

    // --- a wrong magic byte gets no reply at all ------------------------
    let mut junk = datagram(Message::Lookup(Lookup { id }));
    junk[0] = b'X';
    viewer
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    viewer.send_to(&junk, server).unwrap();
    assert!(
        viewer.recv_from(&mut buf).is_err(),
        "a bad-magic datagram must be ignored silently"
    );

    drop(guard);
}
