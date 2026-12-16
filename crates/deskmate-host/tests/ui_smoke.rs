//! F1-12b smoke test: the Win32 host window really comes up and goes away.
//!
//! Only on Windows (the UI is `#[cfg(windows)]`). The test creates the real
//! window on its UI thread (tray icon included), waits for it to be ready,
//! sets the host's Quit flag and expects the message loop to end within ~2 s.

#![cfg(windows)]

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use deskmate_core::auth::PasswordStore;
use deskmate_core::capture::{CaptureError, Frame};
use deskmate_core::identity::DeviceIdentity;
use deskmate_core::input::RecordingSink;
use deskmate_host::indicator::Indicator;
use deskmate_host::session::FrameSource;
use deskmate_host::ui::{run_window_ui, tray_indicator};
use deskmate_host::{AlwaysAccept, CaptureFactory, Host, HostConfig, InputFactory, SessionLog};

struct NullCapture;

impl FrameSource for NullCapture {
    fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        Err(CaptureError::Timeout)
    }

    fn size(&self) -> (u16, u16) {
        (64, 48)
    }
}

/// Poll `cond` for up to 3 s (the UI status timer ticks every 500 ms).
fn wait_for(cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !cond() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("deskmate-ui-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_host_window_starts_and_closes_when_quit_is_set() {
    let dir = temp_dir("smoke");
    let identity = Arc::new(DeviceIdentity::generate().unwrap());
    let store = PasswordStore::new(dir.join("password.bin"));
    let log = SessionLog::new(dir.join("sessions.log"));
    let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
    let config = HostConfig::new(addr, addr);
    let capture: CaptureFactory = Arc::new(|| Box::new(NullCapture));
    let input: InputFactory = Arc::new(|| Box::new(RecordingSink::new()));

    let host = Arc::new(Host::new(
        Arc::clone(&identity),
        config,
        store,
        log,
        Arc::new(AlwaysAccept),
        capture,
        input,
    ));

    // The window must come up (this waits for the thread's ready signal).
    let ui_thread = run_window_ui(Arc::clone(&host)).expect("the host window should start");

    // Let the message loop run a few ticks (status timer is 500 ms).
    thread::sleep(Duration::from_millis(700));

    // H-10: idle host -> green "ready" tray; a running session -> red
    // "controlled" tray within a timer tick; back to ready when it ends.
    assert_eq!(tray_indicator(), Some(Indicator::Ready));
    let busy = host.busy_handle();
    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for(|| tray_indicator() == Some(Indicator::Controlled));
    assert_eq!(tray_indicator(), Some(Indicator::Controlled));
    busy.store(false, std::sync::atomic::Ordering::SeqCst);
    wait_for(|| tray_indicator() == Some(Indicator::Ready));
    assert_eq!(tray_indicator(), Some(Indicator::Ready));

    // Quit: the timer tick sees the flag and destroys the window.
    host.quit_handle()
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ui_thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        ui_thread.is_finished(),
        "the UI thread did not exit after Quit"
    );
    ui_thread.join().unwrap();
}

#[test]
fn the_consent_dialog_denies_on_its_own_when_the_budget_runs_out() {
    use deskmate_host::ConsentPrompt;
    use deskmate_host::ui::WindowConsent;

    let started = Instant::now();
    // 300 ms budget instead of 30 s: the dialog's timer must deny by itself.
    let accepted = WindowConsent.ask("123456789", Duration::from_millis(300));
    let elapsed = started.elapsed();
    assert!(!accepted, "a consent dialog nobody answers must deny");
    assert!(
        elapsed >= Duration::from_millis(250),
        "returned too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the dialog did not close itself: {elapsed:?}"
    );
}
