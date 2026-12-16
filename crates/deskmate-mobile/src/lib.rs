//! Rust viewer exposed to the Flutter app (F2-2). The wire protocol stays in
//! `deskmate-core` and `deskmate-viewer`; this crate only wraps it for
//! `flutter_rust_bridge`.

pub mod api;

mod frb_generated; /* AUTO INJECTED BY flutter_rust_bridge. This line may not be accurate, and you can change it according to your needs. */
