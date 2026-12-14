//! `deskmate-server` library side: rendezvous + (F1-7) relay.
//!
//! The binary (`src/main.rs`) is a thin argument parser around these pieces.
//! Everything here is UI-free and socket-agnostic so it can be tested without
//! binding a port.

pub mod rendezvous;
pub mod store;

pub use rendezvous::{RateGate, Rendezvous, Reply, now_secs};
pub use store::{
    DEFAULT_TTL_SECS, HEARTBEAT_SECS, PEER_EXPIRE_SECS, PeerEntry, RegisterError, Registry,
};

/// Version of this binary, from the crate metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
