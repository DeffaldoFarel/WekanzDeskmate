//! End-to-end checks of the *binary*: spawn `deskmate-server`, then talk to it
//! over real sockets.
//!
//! * rendezvous: signed `REGISTER` → `REGISTER_OK`, `LOOKUP` → `LOOKUP_OK`,
//!   unknown ID → `PEER_OFFLINE`, bad magic → silence;
//! * relay: host parks (TCP), viewer asks for a bridge, bytes flow both ways.
//!
//! These are the only tests that exercise `main.rs` ↔ sockets ↔ library together.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::{Duration, Instant};

use deskmate_core::identity::DeviceIdentity;
use deskmate_core::protocol::msg::{Lookup, Message, Register};
use deskmate_core::protocol::{Envelope, encode};
use deskmate_core::transport::decode_datagram;
use deskmate_server::relay::request_bridge;

const SEED_HOST: [u8; 32] = [0x11; 32];

/// Test server signing seed (X-7): the spawned binary signs with this
/// identity, and clients pin its public key.
const SEED_SERVER: [u8; 32] = [0x5e; 32];

fn server_pubkey() -> [u8; 32] {
    DeviceIdentity::from_seed(&SEED_SERVER).public_key()
}

/// Kill the child on drop so a failed assertion cannot leak a server process.
struct ServerGuard(Child);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawn the binary on two free ports and wait for both listening banners.
fn spawn_server() -> (ServerGuard, SocketAddr, SocketAddr, BufReader<ChildStderr>) {
    let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
    let udp = probe.local_addr().unwrap();
    drop(probe);
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = probe.local_addr().unwrap();
    drop(probe);

    let binary = env!("CARGO_BIN_EXE_deskmate-server");
    let mut child = Command::new(binary)
        .args([
            "--bind",
            &format!("127.0.0.1:{}", udp.port()),
            "--relay-bind",
            &format!("127.0.0.1:{}", relay.port()),
        ])
        .env("DESKMATE_LOG", "debug")
        .env(
            "DESKMATE_SERVER_SEED",
            SEED_SERVER
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn deskmate-server");
    let stderr = child.stderr.take().expect("stderr piped");
    let guard = ServerGuard(child);

    // Wait for BOTH banners: the binary binds the relay first, the UDP
    // rendezvous socket second, so one banner is not enough.
    let mut reader = BufReader::new(stderr);
    let mut log = String::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_relay = false;
    let mut saw_rendezvous = false;
    let mut line = String::new();
    while Instant::now() < deadline && !(saw_relay && saw_rendezvous) {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        log.push_str(&line);
        if line.contains("relay mendengarkan") {
            saw_relay = true;
        }
        if line.contains("rendezvous mendengarkan") {
            saw_rendezvous = true;
        }
    }
    assert!(
        saw_relay && saw_rendezvous,
        "server never announced both listeners; log:\n{log}"
    );
    (guard, udp, relay, reader)
}

fn host_id() -> (DeviceIdentity, [u8; 9]) {
    let identity = DeviceIdentity::from_seed(&SEED_HOST);
    let id: [u8; 9] = identity.device_id().into_bytes().try_into().unwrap();
    (identity, id)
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
    let (_guard, server, _relay_addr, _log) = spawn_server();
    let (identity, id) = host_id();

    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // --- REGISTER → REGISTER_OK -----------------------------------------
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

    // --- the viewer also gets PEER_ADDR (its punch target, role=initiator) --
    let (len, _) = viewer
        .recv_from(&mut buf)
        .expect("no PEER_ADDR for the viewer");
    match parse(&buf[..len]) {
        Message::PeerAddr(peer) => {
            assert_eq!(peer.peer_port, client.local_addr().unwrap().port());
            assert_eq!(peer.peer_pubkey, identity.public_key());
            assert_eq!(peer.role, 1, "viewer is the initiator");
        }
        other => panic!("expected PEER_ADDR, got {other:?}"),
    }

    // --- and the host is poked with the viewer's address (role=responder) --
    let (len, from) = client
        .recv_from(&mut buf)
        .expect("host was never poked with PEER_ADDR");
    assert_eq!(
        from, server,
        "the poke must come from the rendezvous server"
    );
    match parse(&buf[..len]) {
        Message::PeerAddr(peer) => {
            assert_eq!(peer.peer_port, viewer.local_addr().unwrap().port());
            assert_eq!(peer.role, 0, "host is the responder");
        }
        other => panic!("expected PEER_ADDR, got {other:?}"),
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
}

#[test]
fn binary_supports_a_direct_udp_path_without_touching_the_relay() {
    let (_guard, server, _relay, _log) = spawn_server();
    let (identity, id) = host_id();

    // Host: register on the rendezvous (so LOOKUP knows its address) and answer
    // punch probes from the same socket.
    let host_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    host_socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let register = Message::Register(Register::signed(&identity, id, 21116, 90));
    host_socket.send_to(&datagram(register), server).unwrap();
    let mut buf = [0u8; 1500];
    let (len, _) = host_socket.recv_from(&mut buf).expect("no REGISTER_OK");
    assert!(matches!(parse(&buf[..len]), Message::RegisterOk(_)));

    let host_handle = std::thread::spawn(move || {
        // Answer the viewer's probes, then read the session datagram it sends.
        let outcome = deskmate_core::transport::punch::answer_probes(
            &host_socket,
            Duration::from_secs(3),
            || false,
        )
        .unwrap()
        .expect("host should hear a probe");
        let mut buf = [0u8; 256];
        host_socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let (len, from) = host_socket
            .recv_from(&mut buf)
            .expect("no session datagram");
        (outcome.peer, buf[..len].to_vec(), from)
    });

    // Viewer: full connect sequence. The relay address is deliberately dead —
    // reaching Direct proves the relay was never dialled.
    let dead_relay = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        addr
    };
    let cfg = deskmate_core::transport::ConnectConfig {
        rendezvous: server,
        relay: dead_relay,
        punch: deskmate_core::transport::PunchConfig {
            attempts: 5,
            interval: Duration::from_millis(100),
        },
        force_relay: false,
        server_pubkey: server_pubkey(),
    };
    let link = deskmate_core::transport::connect(id, 1, &cfg).expect("should connect directly");
    assert!(link.is_direct(), "expected a direct path, got {link:?}");

    match link {
        deskmate_core::transport::Link::Direct {
            socket,
            peer,
            host_pubkey,
            ..
        } => {
            assert_eq!(host_pubkey, identity.public_key());
            socket.send_to(b"hello-over-udp", peer).unwrap();
            let (probe_source, received, from) = host_handle.join().unwrap();
            assert_eq!(&received, b"hello-over-udp");
            // The punch probe and the session datagram must come from the same
            // source port: that is what "one socket for lookup, punch and
            // session" buys us (the NAT mapping stays the same).
            assert_eq!(
                from, probe_source,
                "session datagram came from a different port than the punch probe"
            );
            assert_eq!(
                from.ip(),
                peer.ip(),
                "the viewer must be the peer we dialled"
            );
        }
        other => panic!("expected Direct, got {other:?}"),
    }
}

#[test]
fn binary_relays_a_forced_session_end_to_end() {
    let (_guard, server, relay, _log) = spawn_server();
    let (identity, id) = host_id();

    // Host: register with the rendezvous *and* park on the relay.
    let host_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    host_udp
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    host_udp
        .send_to(
            &datagram(Message::Register(Register::signed(
                &identity, id, 21116, 90,
            ))),
            server,
        )
        .unwrap();
    let mut buf = [0u8; 1500];
    let (len, _) = host_udp.recv_from(&mut buf).expect("no REGISTER_OK");
    assert!(matches!(parse(&buf[..len]), Message::RegisterOk(_)));

    let host_thread = std::thread::spawn(move || {
        let mut host = TcpStream::connect(relay).unwrap();
        host.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let register = Message::Register(Register::signed(&identity, id, 21116, 90));
        let payload = register.encode_payload().unwrap();
        let envelope = Envelope::new(register.msg_type(), 0, 1, payload.len() as u32);
        host.write_all(&encode(&envelope, &payload)).unwrap();

        // REGISTER_OK then RELAY_ATTACH.
        for _ in 0..2 {
            let mut header = [0u8; deskmate_core::protocol::ENVELOPE_LEN];
            host.read_exact(&mut header).unwrap();
            let envelope = Envelope::parse_header(&header).unwrap();
            let mut body = vec![0u8; envelope.payload_len as usize];
            host.read_exact(&mut body).unwrap();
        }
        let mut got = vec![0u8; 16];
        host.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"lewat-relay-yah!");
        host.write_all(b"balik-lewat-rel!").unwrap();
        host.flush().unwrap();
        std::thread::sleep(Duration::from_millis(150));
    });

    std::thread::sleep(Duration::from_millis(250));

    let cfg = deskmate_core::transport::ConnectConfig {
        rendezvous: server,
        relay,
        punch: deskmate_core::transport::PunchConfig::fast(),
        force_relay: true,
        server_pubkey: server_pubkey(),
    };
    let link = deskmate_core::transport::connect(id, 4242, &cfg).expect("relay should bridge");
    match link {
        deskmate_core::transport::Link::Relay {
            mut stream,
            relay: r,
            ..
        } => {
            assert_eq!(r, relay);
            stream.write_all(b"lewat-relay-yah!").unwrap();
            stream.flush().unwrap();
            let mut reply = vec![0u8; 16];
            stream.read_exact(&mut reply).unwrap();
            assert_eq!(&reply, b"balik-lewat-rel!");
        }
        other => panic!("expected Relay, got {other:?}"),
    }
    host_thread.join().unwrap();
}

#[test]
fn binary_bridges_a_relay_session_between_two_real_sockets() {
    let (_guard, _server, relay, _log) = spawn_server();
    let (identity, id) = host_id();

    // Host parks on the relay and waits for RELAY_ATTACH.
    let host_thread = std::thread::spawn(move || {
        let mut host = TcpStream::connect(relay).unwrap();
        host.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let register = Message::Register(Register::signed(&identity, id, 21116, 90));
        let payload = register.encode_payload().unwrap();
        let envelope = Envelope::new(register.msg_type(), 0, 1, payload.len() as u32);
        host.write_all(&encode(&envelope, &payload)).unwrap();

        // REGISTER_OK, then RELAY_ATTACH when a viewer shows up.
        for expected in ["REGISTER_OK", "RELAY_ATTACH"] {
            let mut header = [0u8; deskmate_core::protocol::ENVELOPE_LEN];
            host.read_exact(&mut header).unwrap();
            let envelope = Envelope::parse_header(&header).unwrap();
            let mut body = vec![0u8; envelope.payload_len as usize];
            host.read_exact(&mut body).unwrap();
            let message = Message::decode_payload(envelope.msg_type, &body).unwrap();
            let name = match message {
                Message::RegisterOk(_) => "REGISTER_OK",
                Message::RelayAttach(_) => "RELAY_ATTACH",
                other => panic!("expected {expected}, got {other:?}"),
            };
            assert_eq!(name, expected);
        }

        // Session bytes: read what the viewer sends, answer, then leave.
        let mut got = vec![0u8; 16];
        host.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hai-dari-viewer!");
        host.write_all(b"hai-dari-host!!!").unwrap();
        host.flush().unwrap();
        std::thread::sleep(Duration::from_millis(150));
    });

    // Let the host park before the viewer asks.
    std::thread::sleep(Duration::from_millis(250));

    let mut viewer =
        request_bridge(relay, 99, id, &server_pubkey()).expect("relay should bridge us");
    viewer.write_all(b"hai-dari-viewer!").unwrap();
    viewer.flush().unwrap();
    let mut reply = vec![0u8; 16];
    viewer.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"hai-dari-host!!!");

    host_thread.join().unwrap();
}
