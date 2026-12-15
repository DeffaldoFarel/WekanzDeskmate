//! UDP rendezvous service (`docs/protocol.md` §5.12, §6, ADR-0001).
//!
//! Handles exactly three datagrams today (F1-6):
//!
//! | in | out | meaning |
//! |---|---|---|
//! | `REGISTER` | `REGISTER_OK` | host announces itself / heartbeat |
//! | `LOOKUP` | `LOOKUP_OK` or `PEER_OFFLINE` | viewer asks where an ID is |
//! | anything else | *ignored* | not our business at this layer |
//!
//! [`Rendezvous::handle`] is pure: input datagram + source address + clock in,
//! optional reply bytes out. That keeps the whole service testable without a
//! socket, and [`Rendezvous::serve_udp`] is the thin socket loop around it.
//!
//! Security posture (§9 PRD, ADR-0001):
//!
//! * `REGISTER` must carry a valid Ed25519 signature — an unsigned or forged
//!   registration is dropped (`auth_failed`), nothing is stored;
//! * a wrong magic byte is dropped **silently** (port scanners learn nothing);
//! * the server never sees a password and never stores payload (see `store`);
//! * replies are rate-limited per source address to make the service a poor
//!   amplifier (see [`RateGate`]).

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deskmate_core::ErrorCode;
use deskmate_core::protocol::msg::{Lookup, LookupOk, Message, PeerOffline, RegisterOk, nat_type};
use deskmate_core::protocol::{CodecError, Envelope};
use deskmate_core::transport::{TransportError, decode_datagram, encode_datagram};

use crate::store::{HEARTBEAT_SECS, PEER_EXPIRE_SECS, RegisterError, Registry};

/// Largest inbound datagram we look at (matches the transport ceiling).
pub const MAX_INBOUND_DATAGRAM: usize = 1200;
/// `nat_type` reported for every host until F1-8 teaches us otherwise.
pub const DEFAULT_NAT_TYPE: u8 = nat_type::UNKNOWN;

/// Seconds since the Unix epoch — the clock the registry uses.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A minimal anti-amplification gate: at most `limit` replies per source
/// address per `window`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateGate {
    limit: u32,
    window: Duration,
    counts: HashMap<std::net::IpAddr, (u32, Instant)>,
}

impl RateGate {
    /// `limit` replies per IP per `window`.
    pub fn new(limit: u32, window: Duration) -> RateGate {
        RateGate {
            limit,
            window,
            counts: HashMap::new(),
        }
    }

    /// Default posture: 60 replies per IP per 10 s (≈ 6 per second, far above a
    /// normal host heartbeat and far below a useful flood).
    pub fn default_gate() -> RateGate {
        RateGate::new(60, Duration::from_secs(10))
    }

    /// Should we send a reply to `ip` right now?
    pub fn allow(&mut self, ip: std::net::IpAddr, now: Instant) -> bool {
        let entry = self.counts.entry(ip).or_insert((0, now));
        if now.duration_since(entry.1) >= self.window {
            *entry = (0, now);
        }
        if entry.0 >= self.limit {
            return false;
        }
        entry.0 += 1;
        true
    }

    /// Forget all counters (window rollover).
    pub fn clear(&mut self) {
        self.counts.clear();
    }
}

/// What the service decided about one datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Send these bytes back to the sender.
    Send(Vec<u8>),
    /// Send several datagrams to several destinations (a lookup answers the
    /// viewer *and* pokes the host with `PEER_ADDR`).
    SendMany(Vec<(SocketAddr, Vec<u8>)>),
    /// Do nothing at all (silence — never reveal that we exist).
    Ignore,
    /// Do nothing, but log why (malformed, bad signature, rate limited).
    Drop {
        /// Reason code for the log line.
        code: ErrorCode,
        /// Short explanation.
        reason: String,
    },
}

/// The rendezvous service: a [`Registry`] plus reply shaping.
#[derive(Debug)]
pub struct Rendezvous {
    registry: Registry,
    gate: RateGate,
    /// Session counter for reply envelopes (not a protocol session).
    reply_seq: u32,
    /// Server signing identity (X-7).
    identity: deskmate_core::identity::DeviceIdentity,
}

impl Default for Rendezvous {
    fn default() -> Self {
        Rendezvous::new(RateGate::default_gate())
    }
}

/// Ephemeral signing identity for tests and local runs. Production
/// (the server binary) always loads a persistent identity instead.
pub fn unsigned_identity() -> deskmate_core::identity::DeviceIdentity {
    deskmate_core::identity::DeviceIdentity::from_seed(&[0x5e; 32])
}

impl Rendezvous {
    /// New service with the given reply gate (ephemeral test identity).
    pub fn new(gate: RateGate) -> Rendezvous {
        Rendezvous::with_identity(gate, unsigned_identity())
    }

    /// New service whose replies are signed with the given identity (X-7).
    pub fn with_identity(
        gate: RateGate,
        identity: deskmate_core::identity::DeviceIdentity,
    ) -> Rendezvous {
        Rendezvous {
            registry: Registry::new(),
            gate,
            reply_seq: 0,
            identity,
        }
    }

    /// Read-only view of the registry (tests, `--status`).
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Process one inbound datagram.
    ///
    /// `now` is the monotonic clock used by the rate gate, `now_s` the wall
    /// clock used by the registry.
    pub fn handle(&mut self, datagram: &[u8], from: SocketAddr, now_s: u64, now: Instant) -> Reply {
        let (envelope, message) = match decode_datagram(datagram) {
            Ok(parsed) => parsed,
            // A wrong magic byte is silent on purpose (§2).
            Err(TransportError::Codec(CodecError::BadMagic)) => return Reply::Ignore,
            Err(e) => {
                return Reply::Drop {
                    code: e.code(),
                    reason: e.to_string(),
                };
            }
        };

        let reply = match Message::decode_payload(envelope.msg_type, &message) {
            Ok(message) => message,
            Err(e) => {
                return Reply::Drop {
                    code: e.code(),
                    reason: e.to_string(),
                };
            }
        };

        match reply {
            Message::Register(register) => match self.registry.register(&register, from, now_s) {
                Ok(entry) => {
                    log::info!(
                        "registered id={} addr={} local_port={} peers={}",
                        String::from_utf8_lossy(&register.id),
                        entry.addr,
                        entry.local_port,
                        self.registry.len()
                    );
                    self.respond(
                        from,
                        now,
                        Message::RegisterOk(RegisterOk::signed(
                            &self.identity,
                            register.id,
                            HEARTBEAT_SECS,
                        )),
                    )
                }
                Err(RegisterError::BadSignature) => Reply::Drop {
                    code: RegisterError::BadSignature.code(),
                    reason: format!(
                        "REGISTER for id={} has an invalid signature",
                        String::from_utf8_lossy(&register.id)
                    ),
                },
                Err(err @ RegisterError::IdTaken) => {
                    log::warn!(
                        "refused REGISTER id={} from {}: {err}",
                        String::from_utf8_lossy(&register.id),
                        from
                    );
                    Reply::Drop {
                        code: err.code(),
                        reason: err.to_string(),
                    }
                }
            },
            Message::Lookup(lookup) => self.handle_lookup(&lookup, from, now_s, now),
            other => Reply::Drop {
                code: ErrorCode::ProtocolError,
                reason: format!(
                    "msg_type 0x{:04x} is not handled by the rendezvous service",
                    other.msg_type()
                ),
            },
        }
    }

    fn handle_lookup(
        &mut self,
        lookup: &Lookup,
        from: SocketAddr,
        now_s: u64,
        now: Instant,
    ) -> Reply {
        match self.registry.lookup(&lookup.id, now_s) {
            Some(entry) => {
                log::debug!(
                    "lookup id={} -> {} (local_port {})",
                    String::from_utf8_lossy(&lookup.id),
                    entry.addr,
                    entry.local_port
                );
                let octets = match entry.addr.ip() {
                    std::net::IpAddr::V4(v4) => v4.octets(),
                    // The v1 wire carries IPv4 only (§5.12); an IPv6 host is
                    // simply not reachable through this message today.
                    std::net::IpAddr::V6(_) => {
                        return Reply::Drop {
                            code: ErrorCode::NatFailed,
                            reason: "host is on IPv6; v1 LOOKUP_OK carries IPv4 only".to_owned(),
                        };
                    }
                };
                let viewer_octets = match from.ip() {
                    std::net::IpAddr::V4(v4) => v4.octets(),
                    std::net::IpAddr::V6(_) => [0, 0, 0, 0],
                };

                // 1. Answer the viewer with the host's observed address.
                let mut out = Vec::with_capacity(3);
                let lookup_ok = self.datagram(
                    from,
                    now,
                    Message::LookupOk(LookupOk::signed(
                        &self.identity,
                        lookup.id,
                        octets,
                        entry.addr.port(),
                        entry.pubkey,
                        DEFAULT_NAT_TYPE,
                    )),
                );
                match lookup_ok {
                    Ok(pair) => out.push(pair),
                    Err(drop) => return drop,
                }

                // 2. Tell the viewer where to punch (role = initiator).
                if let Ok(pair) = self.datagram(
                    from,
                    now,
                    Message::PeerAddr(deskmate_core::protocol::msg::PeerAddr::signed(
                        &self.identity,
                        octets,
                        entry.addr.port(),
                        entry.pubkey,
                        1,
                    )),
                ) {
                    out.push(pair);
                }

                // 3. Poke the host with the viewer's address (role = responder)
                //    so both NATs open at the same time. The viewer's public key
                //    is not known here (LOOKUP carries only an ID), so the field
                //    is zero-filled — the host only uses the address.
                if let Ok(pair) = self.datagram(
                    entry.addr,
                    now,
                    Message::PeerAddr(deskmate_core::protocol::msg::PeerAddr::signed(
                        &self.identity,
                        viewer_octets,
                        from.port(),
                        [0u8; 32],
                        0,
                    )),
                ) {
                    out.push(pair);
                }

                Reply::SendMany(out)
            }
            None => {
                log::debug!(
                    "lookup id={} -> offline",
                    String::from_utf8_lossy(&lookup.id)
                );
                self.respond(
                    from,
                    now,
                    Message::PeerOffline(PeerOffline { id: lookup.id }),
                )
            }
        }
    }

    /// Build one datagram for `to`, applying the reply gate.
    fn datagram(
        &mut self,
        to: SocketAddr,
        now: Instant,
        message: Message,
    ) -> Result<(SocketAddr, Vec<u8>), Reply> {
        if !self.gate.allow(to.ip(), now) {
            return Err(Reply::Drop {
                code: ErrorCode::RateLimited,
                reason: format!("reply gate closed for {}", to.ip()),
            });
        }
        self.reply_seq = self.reply_seq.wrapping_add(1);
        let payload = match message.encode_payload() {
            Ok(payload) => payload,
            Err(e) => {
                return Err(Reply::Drop {
                    code: e.code(),
                    reason: e.to_string(),
                });
            }
        };
        let envelope = Envelope::new(message.msg_type(), 0, self.reply_seq, payload.len() as u32);
        match encode_datagram(&envelope, &payload) {
            Ok(bytes) => Ok((to, bytes)),
            Err(e) => Err(Reply::Drop {
                code: e.code(),
                reason: e.to_string(),
            }),
        }
    }

    /// Wrap `message` in an envelope and apply the reply gate.
    fn respond(&mut self, to: SocketAddr, now: Instant, message: Message) -> Reply {
        match self.datagram(to, now, message) {
            Ok((_, bytes)) => Reply::Send(bytes),
            Err(drop) => drop,
        }
    }

    /// Socket loop: bind `bind_addr` and serve until `stop` returns `true`.
    ///
    /// Blocks forever unless `idle_timeout` is `Some`, which is what the tests
    /// and `--check-config`-style smoke runs use.
    pub fn serve_udp(
        &mut self,
        socket: &UdpSocket,
        mut stop: impl FnMut() -> bool,
    ) -> io::Result<()> {
        let mut buf = [0u8; MAX_INBOUND_DATAGRAM];
        socket.set_read_timeout(Some(Duration::from_millis(500)))?;
        while !stop() {
            let (len, from) = match socket.recv_from(&mut buf) {
                Ok(pair) => pair,
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let reply = self.handle(&buf[..len], from, now_secs(), Instant::now());
            match reply {
                Reply::Send(bytes) => {
                    if let Err(e) = socket.send_to(&bytes, from) {
                        log::warn!("reply to {from} failed: {e}");
                    }
                }
                Reply::SendMany(datagrams) => {
                    for (to, bytes) in datagrams {
                        if let Err(e) = socket.send_to(&bytes, to) {
                            log::warn!("reply to {to} failed: {e}");
                        }
                    }
                }
                Reply::Ignore => {}
                Reply::Drop { code, reason } => {
                    log::debug!("dropped datagram from {from}: {code}: {reason}");
                }
            }
        }
        Ok(())
    }
}

/// Peers expire after this long; exported for the log banner.
pub const PEER_EXPIRE: u64 = PEER_EXPIRE_SECS;

#[cfg(test)]
mod tests {
    use super::*;
    use deskmate_core::identity::DeviceIdentity;
    use deskmate_core::protocol::encode;
    use deskmate_core::protocol::msg::Register;
    use std::net::{IpAddr, Ipv4Addr};

    const SEED_HOST: [u8; 32] = [0x11; 32];
    const SEED_OTHER: [u8; 32] = [0x22; 32];

    fn host_id(seed: &[u8; 32]) -> (DeviceIdentity, [u8; 9]) {
        let identity = DeviceIdentity::from_seed(seed);
        let id: [u8; 9] = identity.device_id().into_bytes().try_into().unwrap();
        (identity, id)
    }

    fn from(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)), port)
    }

    fn datagram(message: Message) -> Vec<u8> {
        let payload = message.encode_payload().unwrap();
        let envelope = Envelope::new(message.msg_type(), 0, 1, payload.len() as u32);
        encode(&envelope, &payload)
    }

    fn register_datagram(identity: &DeviceIdentity, id: [u8; 9]) -> Vec<u8> {
        datagram(Message::Register(Register::signed(identity, id, 21116, 90)))
    }

    fn expect_send(reply: Reply) -> Vec<u8> {
        match reply {
            Reply::Send(bytes) => bytes,
            // A lookup answers several destinations; the first datagram is the
            // one addressed to the viewer.
            Reply::SendMany(mut list) => list.remove(0).1,
            other => panic!("expected Send, got {other:?}"),
        }
    }

    fn parse_reply(bytes: &[u8]) -> Message {
        let (envelope, payload) = decode_datagram(bytes).unwrap();
        Message::decode_payload(envelope.msg_type, &payload).unwrap()
    }

    #[test]
    fn register_gets_register_ok_with_the_heartbeat_interval() {
        let (host, id) = host_id(&SEED_HOST);
        let mut service = Rendezvous::default();
        let reply = service.handle(
            &register_datagram(&host, id),
            from(40000),
            1000,
            Instant::now(),
        );
        let bytes = expect_send(reply);
        match parse_reply(&bytes) {
            Message::RegisterOk(ok) => {
                assert_eq!(ok.id, id);
                assert_eq!(ok.heartbeat_s, 30);
            }
            other => panic!("expected REGISTER_OK, got {other:?}"),
        }
        assert_eq!(service.registry().len(), 1);
    }

    #[test]
    fn lookup_returns_the_host_address_and_pubkey() {
        let (host, id) = host_id(&SEED_HOST);
        let mut service = Rendezvous::default();
        service.handle(
            &register_datagram(&host, id),
            from(40000),
            1000,
            Instant::now(),
        );

        let answer = service.handle(
            &datagram(Message::Lookup(Lookup { id })),
            from(50000),
            1001,
            Instant::now(),
        );
        match parse_reply(&expect_send(answer)) {
            Message::LookupOk(ok) => {
                assert_eq!(ok.id, id);
                assert_eq!(ok.addr, [198, 51, 100, 7]);
                assert_eq!(ok.port, 40000);
                assert_eq!(ok.pubkey, host.public_key());
                assert_eq!(ok.nat_type, DEFAULT_NAT_TYPE);
            }
            other => panic!("expected LOOKUP_OK, got {other:?}"),
        }
    }

    #[test]
    fn lookup_of_an_unknown_id_answers_peer_offline() {
        let (_, id) = host_id(&SEED_HOST);
        let mut service = Rendezvous::default();
        let answer = service.handle(
            &datagram(Message::Lookup(Lookup { id })),
            from(50000),
            1000,
            Instant::now(),
        );
        match parse_reply(&expect_send(answer)) {
            Message::PeerOffline(offline) => assert_eq!(offline.id, id),
            other => panic!("expected PEER_OFFLINE, got {other:?}"),
        }
    }

    #[test]
    fn lookup_after_expiry_answers_peer_offline() {
        let (host, id) = host_id(&SEED_HOST);
        let mut service = Rendezvous::default();
        service.handle(
            &register_datagram(&host, id),
            from(40000),
            1000,
            Instant::now(),
        );
        let answer = service.handle(
            &datagram(Message::Lookup(Lookup { id })),
            from(50000),
            1000 + PEER_EXPIRE_SECS,
            Instant::now(),
        );
        match parse_reply(&expect_send(answer)) {
            Message::PeerOffline(_) => {}
            other => panic!("expected PEER_OFFLINE, got {other:?}"),
        }
    }

    #[test]
    fn an_unsigned_register_is_dropped_and_not_stored() {
        let (host, id) = host_id(&SEED_HOST);
        let mut register = Register::signed(&host, id, 21116, 90);
        register.signature = [0u8; 64];
        let mut service = Rendezvous::default();

        let reply = service.handle(
            &datagram(Message::Register(register)),
            from(40000),
            1000,
            Instant::now(),
        );
        match reply {
            Reply::Drop { code, .. } => assert_eq!(code, ErrorCode::AuthFailed),
            other => panic!("expected Drop, got {other:?}"),
        }
        assert_eq!(service.registry().len(), 0);
    }

    #[test]
    fn a_forged_id_is_dropped() {
        let (host, _) = host_id(&SEED_HOST);
        let mut service = Rendezvous::default();
        // B claims A's ID with B's key: signature verifies for B's key, but the
        // ID does not belong to it. The first registration wins, the forged one
        // must be refused once A is present.
        let (real_host, real_id) = host_id(&SEED_OTHER);
        service.handle(
            &register_datagram(&real_host, real_id),
            from(40000),
            1000,
            Instant::now(),
        );
        let stolen = Register::signed(&host, real_id, 21116, 90);
        let reply = service.handle(
            &datagram(Message::Register(stolen)),
            from(40001),
            1001,
            Instant::now(),
        );
        match reply {
            Reply::Drop { code, .. } => assert_eq!(code, ErrorCode::Busy),
            other => panic!("expected Drop, got {other:?}"),
        }
    }

    #[test]
    fn a_foreign_magic_is_ignored_silently() {
        let mut service = Rendezvous::default();
        let mut junk = register_datagram(
            &DeviceIdentity::from_seed(&SEED_HOST),
            host_id(&SEED_HOST).1,
        );
        junk[0] = b'X';
        assert_eq!(
            service.handle(&junk, from(40000), 1000, Instant::now()),
            Reply::Ignore
        );
    }

    #[test]
    fn a_truncated_datagram_is_dropped_with_protocol_error() {
        let mut service = Rendezvous::default();
        let mut junk = register_datagram(
            &DeviceIdentity::from_seed(&SEED_HOST),
            host_id(&SEED_HOST).1,
        );
        junk.truncate(30);
        match service.handle(&junk, from(40000), 1000, Instant::now()) {
            Reply::Drop { code, .. } => assert_eq!(code, ErrorCode::ProtocolError),
            other => panic!("expected Drop, got {other:?}"),
        }
    }

    #[test]
    fn client_only_messages_are_not_handled_here() {
        let mut service = Rendezvous::default();
        let ping = datagram(Message::Ping(deskmate_core::protocol::msg::Ping {
            nonce: 1,
            ts_us: 2,
        }));
        match service.handle(&ping, from(40000), 1000, Instant::now()) {
            Reply::Drop { code, reason } => {
                assert_eq!(code, ErrorCode::ProtocolError);
                assert!(reason.contains("not handled"), "{reason}");
            }
            other => panic!("expected Drop, got {other:?}"),
        }
    }

    #[test]
    fn replies_are_capped_per_source_address() {
        let (host, id) = host_id(&SEED_HOST);
        let gate = RateGate::new(3, Duration::from_secs(10));
        let mut service = Rendezvous::new(gate);
        let start = Instant::now();

        for i in 0..3 {
            let reply = service.handle(
                &register_datagram(&host, id),
                from(40000),
                (1000 + i) as u64,
                start,
            );
            assert!(matches!(reply, Reply::Send(_)), "reply {i} should be sent");
        }
        // 4th and 5th in the same window: dropped as rate_limited.
        for _ in 0..2 {
            match service.handle(&register_datagram(&host, id), from(40000), 1003, start) {
                Reply::Drop { code, .. } => assert_eq!(code, ErrorCode::RateLimited),
                other => panic!("expected Drop, got {other:?}"),
            }
        }
        // A different source IP is unaffected.
        let other_src = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 8)), 40000);
        assert!(matches!(
            service.handle(&register_datagram(&host, id), other_src, 1003, start),
            Reply::Send(_)
        ));
        // After the window rolls over, the first IP is allowed again.
        let later = start + Duration::from_secs(11);
        assert!(matches!(
            service.handle(&register_datagram(&host, id), from(40000), 1003, later),
            Reply::Send(_)
        ));
    }

    #[test]
    fn rate_gate_is_per_ip_not_global() {
        let mut gate = RateGate::new(1, Duration::from_secs(5));
        let now = Instant::now();
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        assert!(gate.allow(a, now));
        assert!(!gate.allow(a, now));
        assert!(gate.allow(b, now));
        assert!(gate.allow(a, now + Duration::from_secs(5)));
    }

    #[test]
    fn real_socket_round_trip() {
        use std::net::UdpSocket;

        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server.local_addr().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        let mut service = Rendezvous::default();
        let (host, id) = host_id(&SEED_HOST);

        // Client sends REGISTER from its own ephemeral port.
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let client_addr = client.local_addr().unwrap();
        client
            .send_to(&register_datagram(&host, id), server_addr)
            .unwrap();

        let mut buf = [0u8; MAX_INBOUND_DATAGRAM];
        let (len, from_addr) = server.recv_from(&mut buf).unwrap();
        let reply = service.handle(&buf[..len], from_addr, 1000, Instant::now());
        let bytes = expect_send(reply);
        server.send_to(&bytes, from_addr).unwrap();

        let (len, _) = client.recv_from(&mut buf).unwrap();
        match parse_reply(&buf[..len]) {
            Message::RegisterOk(ok) => assert_eq!(ok.id, id),
            other => panic!("expected REGISTER_OK, got {other:?}"),
        }

        // Now a viewer looks the host up and gets the host's *observed* address.
        let viewer = UdpSocket::bind("127.0.0.1:0").unwrap();
        viewer
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        viewer
            .send_to(&datagram(Message::Lookup(Lookup { id })), server_addr)
            .unwrap();
        let (len, from_addr) = server.recv_from(&mut buf).unwrap();
        let reply = service.handle(&buf[..len], from_addr, 1000, Instant::now());
        server.send_to(&expect_send(reply), from_addr).unwrap();
        let (len, _) = viewer.recv_from(&mut buf).unwrap();
        match parse_reply(&buf[..len]) {
            Message::LookupOk(ok) => {
                assert_eq!(ok.id, id);
                assert_eq!(ok.port, client_addr.port());
                assert_eq!(ok.addr, [127, 0, 0, 1]);
            }
            other => panic!("expected LOOKUP_OK, got {other:?}"),
        }
    }
}
