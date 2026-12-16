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
use deskmate_host::prompts::TrayCommand;
use deskmate_host::session::FrameSource;
use deskmate_host::ui::{
    answer_consent, devices_add, devices_close, devices_remove, devices_window_open,
    open_devices_window, overlay_visible, run_window_ui, send_tray_command, tray_indicator,
};
use deskmate_host::{
    Allowlist, AlwaysAccept, CaptureFactory, Host, HostConfig, InputFactory, SessionEntry,
    SessionLog,
};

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
    let allowlist_path = dir.join("allowed_ids.txt");
    let mut config = HostConfig::new(addr, addr);
    config.allowlist_path = Some(allowlist_path.clone());
    // A device that connected before: the editor offers it as a suggestion.
    log.append(&SessionEntry::now("555555555", "accepted", "password_only"))
        .unwrap();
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
    assert!(!overlay_visible(), "no badge while idle");
    let busy = host.busy_handle();
    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for(|| tray_indicator() == Some(Indicator::Controlled));
    assert_eq!(tray_indicator(), Some(Indicator::Controlled));
    // ...and the on-screen badge is up too (and was not before).
    wait_for(overlay_visible);
    assert!(
        overlay_visible(),
        "the control badge must show while controlled"
    );
    busy.store(false, std::sync::atomic::Ordering::SeqCst);
    wait_for(|| tray_indicator() == Some(Indicator::Ready));
    assert_eq!(tray_indicator(), Some(Indicator::Ready));
    wait_for(|| !overlay_visible());
    assert!(
        !overlay_visible(),
        "the badge goes away when the session ends"
    );

    // H-7: the "Allowed devices" window edits allowed_ids.txt, one click at a time.
    assert!(!devices_window_open());
    assert!(open_devices_window());
    wait_for(devices_window_open);
    assert!(
        devices_window_open(),
        "the Allowed devices window must open"
    );
    let listed = || Allowlist::load(&allowlist_path).ids();
    assert!(devices_add("111 111 111"));
    wait_for(|| listed() == ["111111111"]);
    assert_eq!(listed(), ["111111111"], "a typed, spaced ID is added");
    assert!(devices_add("not an id"));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(listed(), ["111111111"], "an invalid ID changes nothing");
    assert!(devices_add("222222222"));
    wait_for(|| listed().len() == 2);
    assert_eq!(listed(), ["111111111", "222222222"]);
    assert!(devices_remove("111111111"));
    wait_for(|| listed() == ["222222222"]);
    assert_eq!(listed(), ["222222222"]);
    assert!(devices_remove("222222222"));
    wait_for(|| !allowlist_path.exists());
    assert!(
        !allowlist_path.exists(),
        "an emptied list goes back to open: the file is removed"
    );
    assert!(devices_close());
    wait_for(|| !devices_window_open());
    assert!(!devices_window_open(), "Done closes the window");

    // U-2: the tray menu's "Stop session" raises the host's Stop flag (H-8)...
    use std::sync::atomic::Ordering::SeqCst;
    assert!(!host.stop_handle().load(SeqCst));
    assert!(send_tray_command(TrayCommand::Stop));
    wait_for(|| host.stop_handle().load(SeqCst));
    assert!(
        host.stop_handle().load(SeqCst),
        "Stop sesi must set the stop flag"
    );

    // ...and "Quit" quits the host: the window is destroyed and the loop ends.
    assert!(send_tray_command(TrayCommand::Quit));
    wait_for(|| host.quit_handle().load(SeqCst));
    assert!(
        host.quit_handle().load(SeqCst),
        "Keluar must set the quit flag"
    );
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

    let _guard = CONSENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

// ---------------------------------------------------------------------------
// U-2: the consent dialog (answered through the same WM_COMMAND path a click uses)
// ---------------------------------------------------------------------------

/// Only one consent dialog may exist at a time (tests find it by class).
static CONSENT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Open the dialog on this thread with a 30 s budget while a helper thread
/// answers it as soon as it exists; returns the answer and how long it took.
fn ask_and_answer(accept: bool) -> (bool, Duration) {
    use deskmate_host::ConsentPrompt;
    use deskmate_host::ui::WindowConsent;

    let _guard = CONSENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let helper = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if answer_consent(accept) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    });
    let started = Instant::now();
    let answer = WindowConsent.ask("123456789", Duration::from_secs(30));
    let elapsed = started.elapsed();
    assert!(helper.join().unwrap(), "the dialog never appeared");
    (answer, elapsed)
}

#[test]
fn the_consent_dialog_returns_true_when_terima_is_pressed() {
    let (answer, elapsed) = ask_and_answer(true);
    assert!(answer, "Terima must accept");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn the_consent_dialog_returns_false_when_tolak_is_pressed() {
    let (answer, elapsed) = ask_and_answer(false);
    assert!(!answer, "Tolak must deny");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}
