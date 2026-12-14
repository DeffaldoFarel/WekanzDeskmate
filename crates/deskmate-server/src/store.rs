//! In-memory registry of live hosts (`docs/protocol.md` §5.12).
//!
//! The server holds exactly what it needs to introduce two peers and nothing
//! else:
//!
//! ```text
//! id (9 digits) → { addr, local_port, pubkey, last_seen }
//! ```
//!
//! No password, no session payload, no history (§9 PRD: "server buta isi").
//! Entries expire after `PEER_EXPIRE` (90 s) without a heartbeat, which is 3×
//! the 30 s `HEARTBEAT_INTERVAL`.
//!
//! The clock is injected (`now_secs`) so expiry is testable without sleeping.

use std::collections::HashMap;
use std::net::SocketAddr;

use deskmate_core::protocol::msg::Register;

/// Heartbeat interval the server tells hosts to honour, seconds.
pub const HEARTBEAT_SECS: u16 = 30;
/// How long an entry lives without a heartbeat (= 3× heartbeat).
pub const PEER_EXPIRE_SECS: u64 = 90;
/// Default lifetime a host asks for.
pub const DEFAULT_TTL_SECS: u16 = 90;

/// One live host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerEntry {
    /// Where the host's UDP/TCP traffic comes from (server-observed address).
    pub addr: SocketAddr,
    /// Port the host listens on locally for control + video.
    pub local_port: u16,
    /// Host Ed25519 public key (used by viewers to verify the host).
    pub pubkey: [u8; 32],
    /// When the last REGISTER/heartbeat arrived, seconds.
    pub last_seen_secs: u64,
}

/// Why a registration was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterError {
    /// The signature does not verify for the given ID and key.
    BadSignature,
    /// A different host already owns this ID.
    IdTaken,
}

impl RegisterError {
    /// Reason code surfaced to the host.
    pub fn code(self) -> deskmate_core::ErrorCode {
        match self {
            RegisterError::BadSignature => deskmate_core::ErrorCode::AuthFailed,
            RegisterError::IdTaken => deskmate_core::ErrorCode::Busy,
        }
    }
}

impl std::fmt::Display for RegisterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegisterError::BadSignature => f.write_str("REGISTER signature does not verify"),
            RegisterError::IdTaken => {
                f.write_str("device ID is already registered by another host")
            }
        }
    }
}

impl std::error::Error for RegisterError {}

/// The registry.
#[derive(Debug, Default)]
pub struct Registry {
    peers: HashMap<[u8; 9], PeerEntry>,
}

impl Registry {
    /// Empty registry.
    pub fn new() -> Registry {
        Registry::default()
    }

    /// Register or refresh a host at `from` (the address the datagram came from).
    ///
    /// * the `REGISTER.signature` is always verified first;
    /// * re-registering the *same* ID from the *same* public key is a heartbeat;
    /// * the same ID with a *different* public key is refused ([`RegisterError::IdTaken`]);
    /// * expired entries are pruned before the collision check, so a stale
    ///   entry never blocks a legitimate host.
    pub fn register(
        &mut self,
        register: &Register,
        from: SocketAddr,
        now_secs: u64,
    ) -> Result<PeerEntry, RegisterError> {
        if !register.verify() {
            return Err(RegisterError::BadSignature);
        }
        self.prune(now_secs);

        if let Some(existing) = self.peers.get(&register.id)
            && existing.pubkey != register.pubkey
        {
            return Err(RegisterError::IdTaken);
        }

        let entry = PeerEntry {
            // Always use the observed source address, never a client-claimed one
            // (the payload carries no address at all, by design).
            addr: SocketAddr::new(from.ip(), from.port()),
            local_port: register.local_port,
            pubkey: register.pubkey,
            last_seen_secs: now_secs,
        };
        self.peers.insert(register.id, entry.clone());
        Ok(entry)
    }

    /// Look up a live host by ID. Expired entries are treated as absent.
    pub fn lookup(&mut self, id: &[u8; 9], now_secs: u64) -> Option<PeerEntry> {
        self.prune(now_secs);
        self.peers.get(id).cloned()
    }

    /// Remove entries that have not sent a heartbeat within [`PEER_EXPIRE_SECS`].
    ///
    /// Returns how many were dropped (for the log line).
    pub fn prune(&mut self, now_secs: u64) -> usize {
        let before = self.peers.len();
        self.peers
            .retain(|_, entry| now_secs.saturating_sub(entry.last_seen_secs) < PEER_EXPIRE_SECS);
        before - self.peers.len()
    }

    /// How many entries are live (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.peers.len()
    }

    /// `true` when no host is registered.
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Drop everything (service restart / test).
    pub fn clear(&mut self) {
        self.peers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmate_core::identity::DeviceIdentity;
    use std::net::{IpAddr, Ipv4Addr};

    const SEED_A: [u8; 32] = [0x11; 32];
    const SEED_B: [u8; 32] = [0x22; 32];

    fn host(seed: &[u8; 32]) -> (DeviceIdentity, [u8; 9]) {
        let identity = DeviceIdentity::from_seed(seed);
        let id: [u8; 9] = identity.device_id().into_bytes().try_into().unwrap();
        (identity, id)
    }

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), port)
    }

    fn register_for(identity: &DeviceIdentity, id: [u8; 9]) -> Register {
        Register::signed(identity, id, 21116, DEFAULT_TTL_SECS)
    }

    #[test]
    fn register_then_lookup_returns_the_observed_address() {
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        let entry = registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();

        assert_eq!(entry.addr, addr(40000));
        assert_eq!(entry.local_port, 21116);
        assert_eq!(entry.pubkey, id_a.public_key());

        let found = registry.lookup(&number, 1001).expect("host should be live");
        assert_eq!(found.addr, addr(40000));
        assert_eq!(found.pubkey, id_a.public_key());
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn lookup_of_an_unknown_id_is_none() {
        let mut registry = Registry::new();
        assert!(registry.lookup(b"999999999", 1000).is_none());
        assert!(registry.is_empty());
    }

    #[test]
    fn a_bad_signature_is_refused() {
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();

        let mut register = register_for(&id_a, number);
        register.signature[0] ^= 0xff;
        let err = registry.register(&register, addr(40000), 1000).unwrap_err();
        assert_eq!(err, RegisterError::BadSignature);
        assert_eq!(err.code(), deskmate_core::ErrorCode::AuthFailed);
        assert!(registry.is_empty(), "a refused host must not be recorded");
    }

    #[test]
    fn tampering_with_the_id_breaks_the_signature() {
        // Signing binds id ↔ pubkey: a host cannot claim someone else's ID.
        let (id_a, number) = host(&SEED_A);
        let mut register = register_for(&id_a, number);
        register.id = *b"999999999";
        assert!(!register.verify());
        let err = Registry::new()
            .register(&register, addr(40000), 1000)
            .unwrap_err();
        assert_eq!(err, RegisterError::BadSignature);
    }

    #[test]
    fn another_host_cannot_take_the_same_id() {
        let (id_a, number) = host(&SEED_A);
        let (id_b, _) = host(&SEED_B);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();

        // Host B signs correctly for *its own* key but claims A's ID.
        let stolen = register_for(&id_b, number);
        assert!(
            stolen.verify(),
            "B's own signature is valid for its own key"
        );
        let err = registry.register(&stolen, addr(40001), 1001).unwrap_err();
        assert_eq!(err, RegisterError::IdTaken);
        assert_eq!(err.code(), deskmate_core::ErrorCode::Busy);
        // A's entry is untouched.
        assert_eq!(registry.lookup(&number, 1001).unwrap().addr, addr(40000));
    }

    #[test]
    fn re_registering_the_same_host_is_a_heartbeat() {
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();
        // Same key, new source port (NAT rebinding) → address is refreshed.
        registry
            .register(&register_for(&id_a, number), addr(40042), 1030)
            .unwrap();
        let entry = registry.lookup(&number, 1030).unwrap();
        assert_eq!(entry.addr, addr(40042));
        assert_eq!(entry.last_seen_secs, 1030);
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn entries_expire_after_ninety_seconds() {
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();

        // 89 s later: still live.
        assert!(registry.lookup(&number, 1089).is_some());
        // Exactly 90 s: expired (>= PEER_EXPIRE_SECS).
        assert!(registry.lookup(&number, 1090).is_none());
        assert!(registry.is_empty());
    }

    #[test]
    fn a_heartbeat_keeps_the_entry_alive_past_the_original_expiry() {
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();
        for beat in 1..=4 {
            let now = 1000 + beat * HEARTBEAT_SECS as u64;
            registry
                .register(&register_for(&id_a, number), addr(40000), now)
                .unwrap();
        }
        // 4 × 30 s after the start, still live even though 120 s elapsed.
        assert!(registry.lookup(&number, 1120).is_some());
    }

    #[test]
    fn an_expired_id_can_be_taken_by_a_new_key() {
        // A reinstalled host gets a new keypair; the old ID must not stay locked
        // forever. After expiry the new key is accepted.
        let (id_a, number) = host(&SEED_A);
        let (id_b, _) = host(&SEED_B);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();

        let err = registry
            .register(&register_for(&id_b, number), addr(40001), 1001)
            .unwrap_err();
        assert_eq!(err, RegisterError::IdTaken);

        let entry = registry
            .register(&register_for(&id_b, number), addr(40001), 1200)
            .expect("after expiry the new key may claim the ID");
        assert_eq!(entry.pubkey, id_b.public_key());
    }

    #[test]
    fn prune_reports_how_many_it_dropped() {
        let (id_a, number) = host(&SEED_A);
        let (id_b, number_b) = host(&SEED_B);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();
        registry
            .register(&register_for(&id_b, number_b), addr(40001), 1050)
            .unwrap();

        // At 1090 A expired, B still live.
        assert_eq!(registry.prune(1090), 1);
        assert_eq!(registry.len(), 1);
        assert!(registry.lookup(&number, 1090).is_none());
        assert!(registry.lookup(&number_b, 1090).is_some());

        // At 1140 both are gone.
        assert_eq!(registry.prune(1140), 1);
        assert!(registry.is_empty());
        // Pruning again changes nothing.
        assert_eq!(registry.prune(1140), 0);
    }

    #[test]
    fn register_uses_the_observed_address_not_a_claimed_one() {
        // The payload has no address field at all — a host cannot redirect
        // lookups to a third party. This test locks that in.
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(41000), 1000)
            .unwrap();
        assert_eq!(registry.lookup(&number, 1000).unwrap().addr, addr(41000));
        // Re-register from a different source and the address follows the source.
        registry
            .register(&register_for(&id_a, number), addr(41001), 1001)
            .unwrap();
        assert_eq!(registry.lookup(&number, 1001).unwrap().addr, addr(41001));
    }

    #[test]
    fn the_registry_stores_no_secret() {
        // Structural check: PeerEntry has no field that could hold a password,
        // token or payload. If someone adds one, this test's snapshot breaks.
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        let entry = registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();
        let debug = format!("{entry:?}");
        assert!(!debug.contains("password"));
        assert!(!debug.contains("token"));
        assert!(!debug.contains("secret"));
    }

    #[test]
    fn clear_empties_the_registry() {
        let (id_a, number) = host(&SEED_A);
        let mut registry = Registry::new();
        registry
            .register(&register_for(&id_a, number), addr(40000), 1000)
            .unwrap();
        registry.clear();
        assert!(registry.is_empty());
        assert!(registry.lookup(&number, 1000).is_none());
    }
}
