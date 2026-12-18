//! `deskmate-host` — the host side of Wekanz Deskmate (F1-12).
//!
//! * [`host`] — registration, relay parking, one session at a time, Stop/Quit.
//! * [`session`] — one viewer's whole life: Noise, SPAKE2, consent, stream, BYE.
//! * [`video`] — the codec of each outgoing frame: H.264 or MJPEG (ADR-0009).
//! * [`rendezvous`] — the host's `REGISTER` + heartbeat.
//! * [`allowlist`] — optional list of viewer IDs that may connect (H-7).
//! * [`indicator`] — the "being controlled" tray state, tooltip and icon (H-10).
//! * [`prompts`] — consent-dialog wording/countdown and the tray menu model (U-2).
//! * [`logbook`] — the session log (never a secret).
//! * [`ui`] — the Win32 window, tray icon and consent dialog (F1-12b).
//!
//! The headless engine (this crate, F1-12a) is platform independent; the Win32
//! window/tray and the real capture/input sources are wired in F1-12b.

pub mod allowlist;
pub mod autostart;
pub mod capture;
pub mod host;
pub mod indicator;
pub mod logbook;
pub mod prompts;
pub mod rendezvous;
pub mod session;
pub mod ui;
pub mod video;

pub use allowlist::Allowlist;
pub use capture::DxgiSource;
pub use host::{CaptureFactory, Host, HostConfig, InputFactory};
pub use logbook::{SessionEntry, SessionLog};
pub use rendezvous::{Heartbeat, RdvError, RendezvousClient};
pub use session::{
    AlwaysAccept, AlwaysDeny, ConsentPrompt, EndedBy, FrameSource, SessionDeps, SessionOutcome,
    run_session,
};

/// Crate version, from the package metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
