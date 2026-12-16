//! Core library for Wekanz Deskmate: config, protocol, crypto, transport.
//!
//! UI-free. Shared by the Windows host, the viewer and the server crate.

pub mod auth;
pub mod capture;
pub mod config;
pub mod crypto;
pub mod device_id;
pub mod display;
pub mod error;
#[cfg(windows)]
pub mod helper_link;
pub mod identity;
pub mod input;
#[cfg(windows)]
pub mod lock_capture;
#[cfg(windows)]
pub mod lock_input;
pub mod protocol;
pub mod transport;
pub mod video;

pub use device_id::{device_id_from_pubkey, is_valid_device_id};
pub use error::ErrorCode;

/// Crate version, surfaced so callers do not hardcode it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
