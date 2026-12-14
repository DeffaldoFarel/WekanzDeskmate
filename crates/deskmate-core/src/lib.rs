//! Core library for Wekanz Deskmate: config, protocol, crypto, transport.
//!
//! UI-free. Shared by the Windows host, the viewer and the server crate.

pub mod config;
pub mod error;

pub use config::{ServerConfig, resolve};
pub use error::ErrorCode;

/// Crate version, surfaced so callers do not hardcode it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
