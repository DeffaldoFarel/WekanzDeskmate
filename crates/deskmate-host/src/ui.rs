//! Win32 UI for the host (F1-12b): one native window, a tray icon, and the
//! 30-second consent dialog.
//!
//! * [`run_window_ui`] — spawns the window thread (ID, status, password field,
//!   Stop / Autostart / Quit). Everything it shows comes from [`Host`].
//! * [`WindowConsent`] — [`ConsentPrompt`] built on a small modal window with
//!   two buttons and a timeout that denies on its own.
//!
//! The window is a plain Win32 window created with `CreateWindowExW` (no
//! framework): child `STATIC`/`EDIT`/`BUTTON` controls, `WM_COMMAND` for the
//! buttons, a 500 ms `WM_TIMER` to refresh the status line, and
//! `Shell_NotifyIconW` for the tray icon.
//!
//! All of this is `#[cfg(windows)]`; off Windows the module exports stubs so
//! the crate keeps building.

#[cfg(windows)]
pub use win_ui::{WindowConsent, run_window_ui};

#[cfg(not(windows))]
pub use stub::{WindowConsent, run_window_ui};

#[cfg(not(windows))]
mod stub {
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use crate::host::Host;
    use crate::session::ConsentPrompt;

    /// Off Windows there is no window: always deny consent, and report why the
    /// UI cannot start.
    pub struct WindowConsent;

    impl ConsentPrompt for WindowConsent {
        fn ask(&self, _viewer_id: &str, _timeout: Duration) -> bool {
            false
        }
    }

    /// Off Windows: the UI is not available.
    pub fn run_window_ui(_host: Arc<Host>) -> Result<JoinHandle<()>, String> {
        Err("the Win32 UI is Windows-only".to_owned())
    }
}

#[cfg(windows)]
mod win_ui {
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CreateWindowExW,
        DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, ES_PASSWORD, GetMessageW,
        GetWindowTextW, HMENU, IDC_ARROW, IDI_APPLICATION, IsWindowVisible, LoadCursorW, LoadIconW,
        MSG, PostQuitMessage, RegisterClassExW, SW_SHOW, SendMessageW, SetForegroundWindow,
        SetTimer, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_APP, WM_COMMAND, WM_DESTROY, WM_TIMER, WNDCLASS_STYLES, WNDCLASSEXW, WS_BORDER,
        WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::PCWSTR;

    use crate::autostart;
    use crate::host::Host;
    use crate::session::ConsentPrompt;

    // Control ids (the HMENU value of each child window).
    const ID_ID_LABEL: usize = 101;
    const ID_STATUS: usize = 102;
    const ID_PW_EDIT: usize = 103;
    const ID_SAVE_PW: usize = 104;
    const ID_STOP: usize = 105;
    const ID_AUTOSTART: usize = 106;
    const ID_QUIT: usize = 107;
    /// `WM_APP + 1`: tray icon callback.
    const WM_TRAY: u32 = WM_APP + 1;
    const TIMER_STATUS: usize = 1;
    /// Consent dialog ids.
    const ID_CONSENT_ACCEPT: usize = 201;
    const ID_CONSENT_DENY: usize = 202;
    const CONSENT_TIMER: usize = 2;
    const BST_CHECKED: usize = 1;

    const MAIN_CLASS: &str = "DeskmateHostWindow";
    const CONSENT_CLASS: &str = "DeskmateConsentWindow";

    /// The host the window drives. Set once before the window is created.
    static HOST: OnceLock<Arc<Host>> = OnceLock::new();
    /// 0 = nothing yet, 1 = accept, 2 = deny.
    static CONSENT_DECISION: AtomicI32 = AtomicI32::new(0);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn pcwstr(buf: &[u16]) -> PCWSTR {
        PCWSTR(buf.as_ptr())
    }

    /// Child windows we need to touch after creation (stored as raw values so
    /// they can live in a `thread_local`).
    #[derive(Default, Clone, Copy)]
    struct Controls {
        status: isize,
        pw_edit: isize,
        autostart: isize,
    }

    thread_local! {
        static CONTROLS: std::cell::Cell<Controls> = const { std::cell::Cell::new(Controls {
            status: 0,
            pw_edit: 0,
            autostart: 0,
        }) };
    }

    fn hwnd_of(value: isize) -> HWND {
        HWND(value as *mut core::ffi::c_void)
    }

    /// Start the host window on its own thread. The thread runs the Win32
    /// message loop until Quit / the window closes.
    pub fn run_window_ui(host: Arc<Host>) -> Result<JoinHandle<()>, String> {
        if HOST.set(Arc::clone(&host)).is_err() {
            return Err("the host window is already running".to_owned());
        }
        // The thread reports whether the window really came up, so a failure
        // (bad class registration, no desktop, ...) is an error at start, not a
        // log line nobody reads.
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let join = thread::Builder::new()
            .name("deskmate-ui".to_owned())
            .spawn(move || {
                let result = unsafe { ui_thread(ready_tx.clone()) };
                if let Err(e) = result {
                    let _ = ready_tx.send(Err(e.clone()));
                    log::error!("host window failed: {e}");
                }
            })
            .map_err(|e| format!("cannot spawn the UI thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(join),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the host window did not start within 5 s".to_owned()),
        }
    }

    unsafe fn ui_thread(
        ready: std::sync::mpsc::SyncSender<Result<(), String>>,
    ) -> Result<(), String> {
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)
                .map_err(|e| format!("GetModuleHandleW: {e}"))?
                .into();
            let class_name = wide(MAIN_CLASS);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(main_wndproc),
                hInstance: instance,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut core::ffi::c_void),
                lpszClassName: pcwstr(&class_name),
                ..Default::default()
            };
            // A second registration just fails with "class exists": harmless.
            RegisterClassExW(&wc);

            let host = HOST.get().expect("host set before the window").clone();
            let title = wide(&format!("Wekanz Deskmate — ID {}", host.id()));
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                pcwstr(&class_name),
                pcwstr(&title),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                120,
                120,
                460,
                330,
                None,
                None,
                Some(instance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;

            build_controls(hwnd, &host);
            refresh_status();
            let _ = ShowWindow(hwnd, SW_SHOW);
            SetTimer(Some(hwnd), TIMER_STATUS, 500, None);
            add_tray(hwnd, &format!("Wekanz Deskmate — ID {}", host.id()));
            let visible = IsWindowVisible(hwnd).as_bool();
            log::info!(
                "host window created: hwnd {:#x} visible={visible}",
                hwnd.0 as usize
            );
            let _ = ready.send(Ok(()));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn child(
        parent: HWND,
        class: &str,
        text: &str,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        id: usize,
    ) -> HWND {
        let class_w = wide(class);
        let text_w = wide(text);
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                pcwstr(&class_w),
                pcwstr(&text_w),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
                x,
                y,
                w,
                h,
                Some(parent),
                Some(HMENU(id as *mut core::ffi::c_void)),
                None,
                None,
            )
            .unwrap_or_default()
        }
    }

    unsafe fn build_controls(hwnd: HWND, host: &Host) {
        let id_text = format!("ID: {}", host.id());
        unsafe { child(hwnd, "STATIC", &id_text, 0, 16, 16, 420, 24, ID_ID_LABEL) };
        let status = unsafe { child(hwnd, "STATIC", "", 0, 16, 44, 420, 24, ID_STATUS) };
        let pw_edit = unsafe {
            child(
                hwnd,
                "EDIT",
                "",
                (ES_PASSWORD | ES_AUTOHSCROLL) as u32 | WS_BORDER.0,
                16,
                84,
                240,
                24,
                ID_PW_EDIT,
            )
        };
        unsafe {
            child(
                hwnd,
                "BUTTON",
                "Simpan Password",
                BS_PUSHBUTTON as u32,
                264,
                84,
                160,
                24,
                ID_SAVE_PW,
            )
        };
        unsafe {
            child(
                hwnd,
                "BUTTON",
                "Stop Sesi",
                BS_PUSHBUTTON as u32,
                16,
                124,
                130,
                28,
                ID_STOP,
            )
        };
        let autostart = unsafe {
            child(
                hwnd,
                "BUTTON",
                "Mulai dengan Windows",
                BS_AUTOCHECKBOX as u32,
                160,
                124,
                190,
                28,
                ID_AUTOSTART,
            )
        };
        unsafe {
            child(
                hwnd,
                "BUTTON",
                "Keluar",
                BS_PUSHBUTTON as u32,
                356,
                124,
                70,
                28,
                ID_QUIT,
            )
        };

        // Checkbox reflects the registry.
        let checked = if autostart::is_enabled() {
            BST_CHECKED
        } else {
            0
        };
        unsafe {
            SendMessageW(
                autostart,
                BM_SETCHECK,
                Some(WPARAM(checked)),
                Some(LPARAM(0)),
            )
        };

        CONTROLS.with(|c| {
            c.set(Controls {
                status: status.0 as isize,
                pw_edit: pw_edit.0 as isize,
                autostart: autostart.0 as isize,
            })
        });
    }

    fn refresh_status() {
        let Some(host) = HOST.get() else {
            return;
        };
        let controls = CONTROLS.with(|c| c.get());
        let status_text = if host.is_busy() {
            "● Sesi aktif".to_owned()
        } else {
            "○ Siap".to_owned()
        };
        let password_text = if host.has_password() {
            "password tersimpan".to_owned()
        } else {
            "password BELUM di-set".to_owned()
        };
        let line = format!("{status_text} · {password_text}");
        let line_w = wide(&line);
        unsafe {
            let _ = SetWindowTextW(hwnd_of(controls.status), pcwstr(&line_w));
        }
    }

    fn add_tray(hwnd: HWND, tip: &str) -> bool {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            ..Default::default()
        };
        // SAFETY: `LoadIconW` returns an icon handle owned by the system.
        unsafe {
            nid.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        }
        for (slot, unit) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
            *slot = unit;
        }
        // SAFETY: `nid` is a fully initialised local and stays alive for the call.
        unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
    }

    fn remove_tray(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        // SAFETY: `nid` is a live local; NIM_DELETE tolerates a missing icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    fn save_password() {
        let Some(host) = HOST.get() else {
            return;
        };
        let controls = CONTROLS.with(|c| c.get());
        let mut buf = [0u16; 256];
        // SAFETY: `buf` is a live buffer and the handle is a live EDIT control.
        let len = unsafe { GetWindowTextW(hwnd_of(controls.pw_edit), &mut buf) };
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        if text.is_empty() {
            log::warn!("password field empty: nothing saved");
            return;
        }
        match host.store().set(&text) {
            Ok(()) => {
                log::info!("password saved via the window");
                let clear = wide("");
                // SAFETY: live EDIT control handle, empty wide string.
                unsafe {
                    let _ = SetWindowTextW(hwnd_of(controls.pw_edit), pcwstr(&clear));
                }
                refresh_status();
            }
            Err(e) => log::error!("could not save the password: {e}"),
        }
    }

    fn toggle_autostart() {
        let controls = CONTROLS.with(|c| c.get());
        // SAFETY: live checkbox handle; BM_GETCHECK takes no pointers.
        let checked = unsafe {
            SendMessageW(hwnd_of(controls.autostart), BM_GETCHECK, None, None).0 as usize
        } == BST_CHECKED;
        match autostart::set_enabled(checked) {
            Ok(()) => log::info!("autostart {}", if checked { "enabled" } else { "disabled" }),
            Err(e) => log::error!("autostart change failed: {e}"),
        }
    }

    unsafe extern "system" fn main_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if code == BN_CLICKED {
                    match id {
                        ID_SAVE_PW => save_password(),
                        ID_STOP => {
                            if let Some(host) = HOST.get() {
                                host.stop_handle().store(true, Ordering::SeqCst);
                            }
                        }
                        ID_AUTOSTART => toggle_autostart(),
                        ID_QUIT => {
                            if let Some(host) = HOST.get() {
                                host.quit_handle().store(true, Ordering::SeqCst);
                                host.stop_handle().store(true, Ordering::SeqCst);
                            }
                            // SAFETY: live window handle; triggers WM_DESTROY.
                            let _ = unsafe { DestroyWindow(hwnd) };
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_STATUS {
                    // A quit set from outside the window (serve() returned, a
                    // test set the flag) must close the window too.
                    if HOST
                        .get()
                        .is_some_and(|h| h.quit_handle().load(Ordering::SeqCst))
                    {
                        // SAFETY: live window handle; triggers WM_DESTROY.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    } else {
                        refresh_status();
                    }
                }
                LRESULT(0)
            }
            WM_TRAY => {
                // Double click → bring the window back to the front.
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == 0x0203 {
                    // SAFETY: live handle; showing a window is always safe.
                    unsafe {
                        let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOW);
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                remove_tray(hwnd);
                // SAFETY: standard teardown for the message loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // ---------------------------------------------------------------- consent

    /// A `ConsentPrompt` backed by a small modal window: two buttons, and a
    /// timer that denies on its own after the budget (30 s, H-4).
    pub struct WindowConsent;

    impl ConsentPrompt for WindowConsent {
        fn ask(&self, viewer_id: &str, timeout: Duration) -> bool {
            ask_window(viewer_id, timeout)
        }
    }

    fn ask_window(viewer_id: &str, timeout: Duration) -> bool {
        CONSENT_DECISION.store(0, Ordering::SeqCst);
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return false;
            };
            let instance: HINSTANCE = module.into();
            let class_name = wide(CONSENT_CLASS);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(consent_wndproc),
                hInstance: instance,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut core::ffi::c_void),
                lpszClassName: pcwstr(&class_name),
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let title = wide(&format!("Permintaan akses dari {viewer_id}"));
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                pcwstr(&class_name),
                pcwstr(&title),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                200,
                200,
                440,
                200,
                None,
                None,
                Some(instance),
                None,
            ) else {
                return false;
            };

            child(
                hwnd,
                "STATIC",
                "Izinkan koneksi masuk dan mengendalikan PC ini?",
                0,
                16,
                16,
                400,
                28,
                0,
            );
            child(
                hwnd,
                "BUTTON",
                "Terima",
                BS_PUSHBUTTON as u32,
                16,
                72,
                140,
                32,
                ID_CONSENT_ACCEPT,
            );
            child(
                hwnd,
                "BUTTON",
                "Tolak",
                BS_PUSHBUTTON as u32,
                176,
                72,
                140,
                32,
                ID_CONSENT_DENY,
            );

            // Auto-deny when the budget runs out.
            SetTimer(Some(hwnd), CONSENT_TIMER, timeout.as_millis() as u32, None);
            let _ = SetForegroundWindow(hwnd);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        CONSENT_DECISION.load(Ordering::SeqCst) == 1
    }

    unsafe extern "system" fn consent_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_CONSENT_ACCEPT => {
                        CONSENT_DECISION.store(1, Ordering::SeqCst);
                        // SAFETY: live dialog window handle.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_CONSENT_DENY => {
                        CONSENT_DECISION.store(2, Ordering::SeqCst);
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == CONSENT_TIMER {
                    // Timed out: deny (H-4: dialog consent habis waktu = tolak).
                    CONSENT_DECISION.store(2, Ordering::SeqCst);
                    // SAFETY: live dialog window handle.
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: ends this dialog's own GetMessage loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
