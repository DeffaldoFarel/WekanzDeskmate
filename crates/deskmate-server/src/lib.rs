//! `deskmate-server` library side: rendezvous + relay.
//!
//! The binary (`src/main.rs`) is a thin argument parser around these pieces.

pub mod relay;
pub mod rendezvous;
pub mod store;

pub use relay::{Relay, RelayCore, RelayError, request_bridge};
pub use rendezvous::{RateGate, Rendezvous, Reply, now_secs};
pub use store::{
    DEFAULT_TTL_SECS, HEARTBEAT_SECS, PEER_EXPIRE_SECS, PeerEntry, RegisterError, Registry,
};

/// Version of this binary, from the crate metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
