//! Win32 UI for the host (F1-12b; redesigned in U-1 on the Wekanz Design
//! System: `tokens.css` — Inter + Geist Mono, greyscale, square corners, 1px
//! hairlines, no shadows).
//!
//! * [`run_window_ui`] — spawns the window thread. The window is one `WS_POPUP`
//!   window with a custom 36px Titlebar (drag region + window buttons), a Stat
//!   for the device ID, Cards for password / session / host, and a 28px
//!   StatusBar. A single embedded `EDIT` holds the password field; everything
//!   else is painted and hit-tested in this module.
//! * [`WindowConsent`] — [`ConsentPrompt`] built on a small modal window with
//!   two buttons and a timeout that denies on its own.
//!
//! All of this is `#[cfg(windows)]`; off Windows the module exports stubs so
//! the crate keeps building.

#[cfg(windows)]
pub use win_ui::WindowConsent;
#[cfg(windows)]
pub use win_ui::{
    answer_consent, devices_add, devices_close, devices_remove, devices_window_open,
    open_devices_window, overlay_visible, run_window_ui, send_tray_command, signal_existing_window,
    tray_indicator,
};

#[cfg(not(windows))]
pub use stub::{WindowConsent, run_window_ui};

#[cfg(not(windows))]
pub use stub::signal_existing_window;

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

    /// Off Windows there is never a window to bring forward.
    pub fn signal_existing_window() -> bool {
        false
    }
}

#[cfg(windows)]
mod win_ui {
    mod devices;
    mod overlay;
    pub use devices::{devices_add, devices_close, devices_remove, devices_window_open};
    pub use overlay::overlay_visible;

    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        AddFontResourceExW, BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
        CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
        DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject,
        DrawTextW, EndPaint, FF_DONTCARE, FONT_RESOURCE_CHARACTERISTICS, FW_NORMAL, FillRect,
        GetDC, GetTextExtentPoint32W, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, LineTo,
        MoveToEx, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, SelectObject, SetBkColor,
        SetBkMode, SetTextCharacterExtra, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetFocus, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, HWND_TOPMOST, MF_GRAYED, MF_SEPARATOR,
        MF_STRING, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, WM_KEYDOWN, WM_NULL,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
        DispatchMessageW, ES_AUTOHSCROLL, ES_PASSWORD, GetClientRect, GetCursorPos, GetMessageW,
        GetWindowTextW, HICON, HMENU, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT,
        HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, ICONINFO, IDC_ARROW, IDC_HAND,
        IDI_APPLICATION, IsWindowVisible, IsZoomed, LoadCursorW, LoadIconW, MSG, MoveWindow,
        NCCALCSIZE_PARAMS, PostMessageW, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA,
        SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SWP_NOACTIVATE,
        SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetCursor,
        SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW,
        TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
        WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFONT,
        WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASS_STYLES, WNDCLASSEXW, WS_CHILD,
        WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
    };
    use windows::core::PCWSTR;

    use crate::autostart;
    use crate::host::Host;
    use crate::indicator::{ICON_SIZE, Indicator};
    use crate::prompts::{self, TrayCommand, TrayEntry};
    use crate::session::ConsentPrompt;

    // ------------------------------------------------------------------ ids

    /// `WM_APP + 1`: tray icon callback.
    const WM_TRAY: u32 = WM_APP + 1;
    /// `WM_APP + 2`: a second launch asks this window to come to the front.
    const WM_RESTORE: u32 = WM_APP + 2;
    /// `WM_MOUSELEAVE` (0x02A3): the pointer left the client area.
    const WM_MOUSELEAVE: u32 = 0x02A3;
    /// `EM_SETCUEBANNER` (0x1501): placeholder text in a single-line EDIT.
    const EM_SETCUEBANNER: u32 = 0x1501;
    /// `EM_SETMARGINS` (0x00D3).
    const EM_SETMARGINS: u32 = 0x00D3;
    /// `EC_LEFTMARGIN | EC_RIGHTMARGIN`.
    const EC_BOTH_MARGINS: usize = 3;
    /// `EN_CHANGE` / `EN_SETFOCUS` / `EN_KILLFOCUS` (notification codes).
    const EN_CHANGE: u32 = 0x0300;
    const EN_SETFOCUS: u32 = 0x0100;
    const EN_KILLFOCUS: u32 = 0x0200;
    /// `CF_UNICODETEXT`.
    const CF_UNICODETEXT: u32 = 13;
    /// `FR_PRIVATE` (0x10): fonts are visible to this process only.
    const FR_PRIVATE: u32 = 0x10;
    /// `DWMWCP_DONOTROUND` (1): the design system is square-cornered.
    const DWMWCP_DONOTROUND: u32 = 1;

    const TIMER_STATUS: usize = 1;
    const CONSENT_TIMER: usize = 2;

    const MAIN_CLASS: &str = "DeskmateHostWindow";
    const CONSENT_CLASS: &str = "DeskmateConsentWindow";

    // password edit control id.
    const ID_PW_EDIT: usize = 103;
    /// Opens the "Allowed devices" window (posted by the button and by tests).
    const ID_OPEN_DEVICES: usize = 310;
    /// Consent dialog ids.
    const ID_CONSENT_ACCEPT: usize = 201;
    const ID_CONSENT_DENY: usize = 202;

    // --------------------------------------------------------------- tokens

    /// Convert `0xRRGGBB` to a GDI `COLORREF` (`0x00BBGGRR`).
    const fn hex(v: u32) -> COLORREF {
        COLORREF(((v & 0xFF) << 16) | (v & 0xFF00) | ((v >> 16) & 0xFF))
    }

    fn channels(c: COLORREF) -> (f32, f32, f32) {
        (
            (c.0 & 0xFF) as f32,
            ((c.0 >> 8) & 0xFF) as f32,
            ((c.0 >> 16) & 0xFF) as f32,
        )
    }

    /// `over` at `alpha` composited over `under` (the CSS `color-mix` casts).
    fn blend(over: COLORREF, under: COLORREF, alpha: f32) -> COLORREF {
        let (or, og, ob) = channels(over);
        let (ur, ug, ub) = channels(under);
        let mix = |a: f32, b: f32| -> u32 {
            (a * alpha + b * (1.0 - alpha)).round().clamp(0.0, 255.0) as u32
        };
        COLORREF(mix(or, ur) | (mix(og, ug) << 8) | (mix(ob, ub) << 16))
    }

    /// The design-system tokens (`tokens.css`, light and dark).
    #[derive(Clone, Copy)]
    struct Pal {
        bg: COLORREF,
        card: COLORREF,
        fg: COLORREF,
        muted: COLORREF,
        muted_fg: COLORREF,
        primary: COLORREF,
        primary_fg: COLORREF,
        destructive: COLORREF,
        border: COLORREF,
        input: COLORREF,
        ring: COLORREF,
        card_ring: COLORREF,
        field_bg: COLORREF,
        dark: bool,
    }

    impl Pal {
        fn light() -> Self {
            let bg = hex(0xFFFFFF);
            let fg = hex(0x0A0A0A);
            let card = hex(0xFFFFFF);
            Self {
                bg,
                card,
                fg,
                muted: hex(0xF5F5F5),
                muted_fg: hex(0x737373),
                primary: hex(0x171717),
                primary_fg: hex(0xFAFAFA),
                destructive: hex(0xE7000B),
                border: hex(0xE5E5E5),
                input: hex(0xE5E5E5),
                ring: hex(0xA1A1A1),
                card_ring: blend(fg, card, 0.10),
                field_bg: hex(0xFFFFFF),
                dark: false,
            }
        }

        fn dark() -> Self {
            let bg = hex(0x0A0A0A);
            let card = hex(0x171717);
            let fg = hex(0xFAFAFA);
            Self {
                bg,
                card,
                fg,
                muted: hex(0x262626),
                muted_fg: hex(0xA1A1A1),
                primary: hex(0xE5E5E5),
                primary_fg: hex(0x171717),
                destructive: hex(0xFF6467),
                border: blend(fg, bg, 0.10),
                input: blend(fg, bg, 0.15),
                ring: hex(0x737373),
                card_ring: blend(fg, card, 0.10),
                field_bg: blend(hex(0xFFFFFF), card, 0.045),
                dark: true,
            }
        }
    }

    // ------------------------------------------------------------- geometry
    #[derive(Clone, Copy, Debug, Default)]
    struct R {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    }

    impl R {
        fn right(&self) -> i32 {
            self.x + self.w
        }
        fn bottom(&self) -> i32 {
            self.y + self.h
        }
        fn contains(&self, x: i32, y: i32) -> bool {
            x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
        }
        fn to_rect(self) -> RECT {
            RECT {
                left: self.x,
                top: self.y,
                right: self.right(),
                bottom: self.bottom(),
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
    enum Elem {
        #[default]
        None,
        Copy,
        Save,
        Stop,
        Autostart,
        Devices,
        Quit,
        Min,
        Max,
        Close,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BtnKind {
        Default,
        Outline,
        Destructive,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BadgeKind {
        Default,
        Secondary,
        Destructive,
    }

    // ---------------------------------------------------------------- fonts

    const F_BODY: usize = 0; // Inter 14 regular
    const F_HEAD: usize = 1; // Inter 14 medium
    const F_TITLE: usize = 2; // Inter 14 semibold
    const F_SMALL: usize = 3; // Inter 12 regular
    const F_LABEL: usize = 4; // Inter 12 medium
    const F_STAT: usize = 5; // Inter 40 medium (Stat value)
    const F_MONO: usize = 6; // Geist Mono 12
    const F_MONO_SM: usize = 7; // Geist Mono 11
    const FONTS_N: usize = 8;

    /// The bundled fonts (SIL OFL): written next to the config on first use and
    /// registered for this process only, so the build stays one file.
    const FONT_FILES: [(&str, &[u8]); 5] = [
        (
            "Inter-Regular.ttf",
            include_bytes!("../assets/fonts/Inter-Regular.ttf"),
        ),
        (
            "Inter-Medium.ttf",
            include_bytes!("../assets/fonts/Inter-Medium.ttf"),
        ),
        (
            "Inter-SemiBold.ttf",
            include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
        ),
        (
            "GeistMono-Regular.ttf",
            include_bytes!("../assets/fonts/GeistMono-Regular.ttf"),
        ),
        (
            "GeistMono-Medium.ttf",
            include_bytes!("../assets/fonts/GeistMono-Medium.ttf"),
        ),
    ];

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The window of class `class` that belongs to *this* process. A plain
    /// `FindWindowW` would also find another running host's window: the badge
    /// of a second host would stop ours from showing, and test hooks would
    /// poke someone else's window.
    fn find_own_window(class: &str) -> Result<HWND, ()> {
        use windows::Win32::System::Threading::GetCurrentProcessId;
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
        let class = wide(class);
        let mut after = HWND::default();
        loop {
            // SAFETY: live class string; `after` is null or a handle FindWindowExW gave us.
            let found = unsafe { FindWindowExW(None, Some(after), pcwstr(&class), PCWSTR::null()) };
            let Ok(h) = found else { return Err(()) };
            if h.0.is_null() {
                return Err(());
            }
            let mut pid = 0u32;
            // SAFETY: live window handle; `pid` is a live local.
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            // SAFETY: no arguments.
            if pid == unsafe { GetCurrentProcessId() } {
                return Ok(h);
            }
            after = h;
        }
    }

    fn pcwstr(buf: &[u16]) -> PCWSTR {
        PCWSTR(buf.as_ptr())
    }

    /// The embedded app icon (resource id 1, `assets/icon.ico` — the DM logo).
    /// Falls back to the stock application icon if the resource is missing
    /// (e.g. a build where `rc.exe` did not run).
    fn app_icon(instance: HINSTANCE) -> HICON {
        // SAFETY: `MAKEINTRESOURCE(1)` is the icon id in the embedded .res;
        // `LoadIconW` returns a shared handle owned by the system. The id is an
        // address-only pointer (never dereferenced as memory), hence
        // `without_provenance` rather than `ptr::dangling`, which would be 2.
        unsafe {
            LoadIconW(
                Some(instance),
                windows::core::PCWSTR(std::ptr::without_provenance::<u16>(1)),
            )
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default())
        }
    }

    fn fonts_dir() -> Option<PathBuf> {
        let base = std::env::var_os("APPDATA")?;
        Some(
            PathBuf::from(base)
                .join("Wekanz")
                .join("Deskmate")
                .join("fonts"),
        )
    }

    fn install_fonts() {
        let Some(dir) = fonts_dir() else {
            return;
        };
        let _ = fs::create_dir_all(&dir);
        for (name, bytes) in FONT_FILES {
            let path = dir.join(name);
            if fs::read(&path).ok().as_deref() != Some(bytes) {
                let _ = fs::write(&path, bytes);
            }
            let w = wide(&path.to_string_lossy());
            // SAFETY: NUL-terminated path alive for the call; FR_PRIVATE keeps
            // the face inside this process.
            unsafe {
                let _ =
                    AddFontResourceExW(pcwstr(&w), FONT_RESOURCE_CHARACTERISTICS(FR_PRIVATE), None);
            }
        }
    }

    fn create_font(face: &str, px: f32, weight: u32, scale: f32) -> HFONT {
        let h = -((px * scale).round().max(1.0) as i32);
        let face_w = wide(face);
        // SAFETY: the face is a NUL-terminated string alive for the call.
        unsafe {
            CreateFontW(
                h,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                pcwstr(&face_w),
            )
        }
    }

    fn make_fonts(scale: f32) -> [HFONT; FONTS_N] {
        [
            create_font("Inter", 14.0, FW_NORMAL.0, scale),
            create_font("Inter Medium", 14.0, FW_NORMAL.0, scale),
            create_font("Inter SemiBold", 14.0, FW_NORMAL.0, scale),
            create_font("Inter", 12.0, FW_NORMAL.0, scale),
            create_font("Inter Medium", 12.0, FW_NORMAL.0, scale),
            create_font("Inter Medium", 40.0, FW_NORMAL.0, scale),
            create_font("Geist Mono", 12.0, FW_NORMAL.0, scale),
            create_font("Geist Mono", 11.0, FW_NORMAL.0, scale),
        ]
    }

    fn delete_fonts(fonts: &[HFONT; FONTS_N]) {
        for f in fonts {
            // SAFETY: fonts were created by CreateFontW and are no longer selected.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }

    // ------------------------------------------------------------- painting

    fn fill(hdc: HDC, r: R, color: COLORREF) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let rc = r.to_rect();
        // SAFETY: live DC, valid rect; the brush is deleted right after.
        unsafe {
            let brush = CreateSolidBrush(color);
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }

    /// A 1px (scaled) outline around `r`, drawn as four filled edges.
    fn frame(hdc: HDC, r: R, t: i32, color: COLORREF) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let t = t.max(1);
        fill(
            hdc,
            R {
                x: r.x,
                y: r.y,
                w: r.w,
                h: t,
            },
            color,
        );
        fill(
            hdc,
            R {
                x: r.x,
                y: r.bottom() - t,
                w: r.w,
                h: t,
            },
            color,
        );
        fill(
            hdc,
            R {
                x: r.x,
                y: r.y,
                w: t,
                h: r.h,
            },
            color,
        );
        fill(
            hdc,
            R {
                x: r.right() - t,
                y: r.y,
                w: t,
                h: r.h,
            },
            color,
        );
    }

    fn stroke(hdc: HDC, pts: &[(i32, i32)], width: i32, color: COLORREF) {
        if pts.len() < 2 {
            return;
        }
        // SAFETY: live DC; pen selected and restored in this block.
        unsafe {
            let pen = CreatePen(PS_SOLID, width.max(1), color);
            let old = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = MoveToEx(hdc, pts[0].0, pts[0].1, None);
            for p in &pts[1..] {
                let _ = LineTo(hdc, p.0, p.1);
            }
            SelectObject(hdc, old);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    fn draw_text_fmt(
        hdc: HDC,
        font: HFONT,
        color: COLORREF,
        r: R,
        text: &str,
        flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let mut w: Vec<u16> = text.encode_utf16().collect();
        if w.is_empty() || r.w <= 0 {
            return;
        }
        let mut rc = r.to_rect();
        // SAFETY: live DC; font, text buffer and rect outlive the call.
        unsafe {
            let old = SelectObject(hdc, HGDIOBJ(font.0));
            SetTextColor(hdc, color);
            SetBkMode(hdc, TRANSPARENT);
            DrawTextW(hdc, &mut w, &mut rc, flags);
            SelectObject(hdc, old);
        }
    }

    // ------------------------------------------------------------- layout

    #[derive(Clone, Copy, Default)]
    struct Layout {
        w: i32,
        titlebar: R,
        mark: R,
        title: R,
        section: R,
        version: R,
        btn_min: R,
        btn_max: R,
        btn_close: R,
        stat_label: R,
        stat_value: R,
        btn_copy: R,
        card_pw: R,
        pw_title: R,
        pw_desc: R,
        pw_badge: R,
        pw_input: R,
        pw_edit: R,
        pw_hint: R,
        btn_save: R,
        card_sesi: R,
        sesi_title: R,
        sesi_badge: R,
        sesi_status: R,
        sesi_footer_y: i32,
        btn_stop: R,
        card_host: R,
        host_title: R,
        chk_box: R,
        chk_label: R,
        host_hint: R,
        host_footer_y: i32,
        btn_quit: R,
        btn_devices: R,
        statusbar: R,
        total_h: i32,
    }

    // ----------------------------------------------------------------- ui

    struct Ui {
        hwnd: HWND,
        scale: f32,
        pal: Pal,
        fonts: [HFONT; FONTS_N],
        font_dc: HDC,
        edit: HWND,
        edit_brush: HBRUSH,
        hover: Elem,
        pressed: Elem,
        tracking: bool,
        pw_error: bool,
        save_error: bool,
        copied_until: Option<Instant>,
        autostart: bool,
        last_busy: bool,
        last_has_pw: bool,
        quitting: bool,
    }

    thread_local! {
        static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    }

    /// The host the window drives. Set once before the window is created.
    static HOST: OnceLock<Arc<Host>> = OnceLock::new();
    /// 0 = nothing yet, 1 = accept, 2 = deny.
    static CONSENT_DECISION: AtomicI32 = AtomicI32::new(0);

    impl Ui {
        fn p(&self, v: f32) -> i32 {
            (v * self.scale).round() as i32
        }

        fn measure(&self, font: usize, text: &str) -> i32 {
            let w: Vec<u16> = text.encode_utf16().collect();
            let mut size = windows::Win32::Foundation::SIZE::default();
            // SAFETY: live DC, font and buffer; SIZE is a live local.
            unsafe {
                let old = SelectObject(self.font_dc, HGDIOBJ(self.fonts[font].0));
                let _ = GetTextExtentPoint32W(self.font_dc, &w, &mut size);
                SelectObject(self.font_dc, old);
            }
            size.cx
        }

        fn layout(&self, w: i32) -> Layout {
            let p = |v: f32| self.p(v);
            let mut l = Layout::default();
            let win_w = 460;
            let col_x = if w > p(win_w as f32) {
                (w - p(win_w as f32)) / 2 + p(24.0)
            } else {
                p(24.0)
            };
            let col_w = p(412.0);
            let inner_x = col_x + p(12.0);
            let inner_w = col_w - p(24.0);
            let t = p(1.0).max(1);

            l.w = w;
            // --- Titlebar (36px on card, 1px border under).
            let tb_h = p(36.0);
            l.titlebar = R {
                x: 0,
                y: 0,
                w,
                h: tb_h,
            };
            l.mark = R {
                x: p(16.0),
                y: (tb_h - p(10.0)) / 2,
                w: p(10.0),
                h: p(10.0),
            };
            let title_w = self.measure(F_TITLE, "Wekanz Deskmate") + p(8.0);
            l.title = R {
                x: p(16.0) + p(10.0) + p(8.0),
                y: 0,
                w: title_w,
                h: tb_h,
            };
            let section_x = l.title.right();
            let section_w = self.measure(F_BODY, "Host") + p(8.0);
            l.section = R {
                x: section_x,
                y: 0,
                w: section_w,
                h: tb_h,
            };
            l.version = R {
                x: section_x + section_w,
                y: 0,
                w: p(80.0),
                h: tb_h,
            };
            l.btn_close = R {
                x: w - p(40.0),
                y: 0,
                w: p(40.0),
                h: tb_h,
            };
            l.btn_max = R {
                x: w - p(80.0),
                y: 0,
                w: p(40.0),
                h: tb_h,
            };
            l.btn_min = R {
                x: w - p(120.0),
                y: 0,
                w: p(40.0),
                h: tb_h,
            };

            // --- Column starts under the titlebar.
            let mut y = tb_h + p(24.0);

            // Stat: "Device ID" + the 40px number + Salin.
            let copy_w = self
                .measure(F_LABEL, "Copied")
                .max(self.measure(F_LABEL, "Copy"))
                + p(20.0);
            l.stat_label = R {
                x: col_x,
                y,
                w: col_w,
                h: p(20.0),
            };
            y += p(20.0) + p(4.0);
            l.stat_value = R {
                x: col_x,
                y,
                w: col_w - copy_w - p(12.0),
                h: p(44.0),
            };
            l.btn_copy = R {
                x: col_x + col_w - copy_w,
                y: y + (p(44.0) - p(28.0)) / 2,
                w: copy_w,
                h: p(28.0),
            };
            y += p(44.0) + p(16.0);

            // Card: Password.
            let save_w = self.measure(F_LABEL, "Save") + p(20.0);
            let badge_saved = self.measure(F_LABEL, "Saved") + p(16.0);
            let badge_unset = self.measure(F_LABEL, "Not set") + p(16.0);
            let pw_badge_w = badge_saved.max(badge_unset);
            let top = y;
            let mut cy = top + p(12.0);
            l.pw_title = R {
                x: inner_x,
                y: cy,
                w: inner_w - pw_badge_w - p(8.0),
                h: p(20.0),
            };
            l.pw_badge = R {
                x: inner_x + inner_w - pw_badge_w,
                y: cy + (p(20.0) - p(20.0)) / 2,
                w: pw_badge_w,
                h: p(20.0),
            };
            cy += p(20.0) + p(4.0);
            l.pw_desc = R {
                x: inner_x,
                y: cy,
                w: inner_w,
                h: p(20.0),
            };
            cy += p(20.0) + p(12.0);
            let input_w = inner_w - p(8.0) - save_w;
            l.pw_input = R {
                x: inner_x,
                y: cy,
                w: input_w,
                h: p(32.0),
            };
            let edit_h = p(18.0);
            l.pw_edit = R {
                x: inner_x + t,
                y: cy + (p(32.0) - edit_h) / 2,
                w: input_w - 2 * t,
                h: edit_h,
            };
            l.btn_save = R {
                x: inner_x + inner_w - save_w,
                y: cy,
                w: save_w,
                h: p(32.0),
            };
            cy += p(32.0) + p(6.0);
            l.pw_hint = R {
                x: inner_x,
                y: cy,
                w: inner_w,
                h: p(16.0),
            };
            cy += p(16.0) + p(12.0);
            l.card_pw = R {
                x: col_x,
                y: top,
                w: col_w,
                h: cy - top,
            };
            y = cy + p(16.0);

            // Card: Sesi.
            let stop_w = self.measure(F_LABEL, "Stop session") + p(20.0);
            let badge_aktif = self.measure(F_LABEL, "Active") + p(16.0);
            let badge_siaga = self.measure(F_LABEL, "Ready") + p(16.0);
            let sesi_badge_w = badge_aktif.max(badge_siaga);
            let top = y;
            let mut cy = top + p(12.0);
            l.sesi_title = R {
                x: inner_x,
                y: cy,
                w: inner_w - sesi_badge_w - p(8.0),
                h: p(20.0),
            };
            l.sesi_badge = R {
                x: inner_x + inner_w - sesi_badge_w,
                y: cy,
                w: sesi_badge_w,
                h: p(20.0),
            };
            cy += p(20.0) + p(12.0);
            l.sesi_status = R {
                x: inner_x,
                y: cy,
                w: inner_w,
                h: p(20.0),
            };
            cy += p(20.0) + p(12.0);
            l.sesi_footer_y = cy;
            cy += t + p(12.0);
            l.btn_stop = R {
                x: inner_x + inner_w - stop_w,
                y: cy,
                w: stop_w,
                h: p(28.0),
            };
            cy += p(28.0) + p(12.0);
            l.card_sesi = R {
                x: col_x,
                y: top,
                w: col_w,
                h: cy - top,
            };
            y = cy + p(16.0);

            // Card: Host.
            let quit_w = self.measure(F_LABEL, "Quit") + p(20.0);
            let devices_w = self.measure(F_LABEL, "Allowed devices") + p(20.0);
            let top = y;
            let mut cy = top + p(12.0);
            l.host_title = R {
                x: inner_x,
                y: cy,
                w: inner_w,
                h: p(20.0),
            };
            cy += p(20.0) + p(12.0);
            l.chk_box = R {
                x: inner_x,
                y: cy + (p(20.0) - p(16.0)) / 2,
                w: p(16.0),
                h: p(16.0),
            };
            l.chk_label = R {
                x: inner_x + p(16.0) + p(8.0),
                y: cy,
                w: inner_w - p(24.0),
                h: p(20.0),
            };
            cy += p(20.0) + p(6.0);
            l.host_hint = R {
                x: inner_x,
                y: cy,
                w: inner_w,
                h: p(16.0),
            };
            cy += p(16.0) + p(12.0);
            l.host_footer_y = cy;
            cy += t + p(12.0);
            l.btn_quit = R {
                x: inner_x + inner_w - quit_w,
                y: cy,
                w: quit_w,
                h: p(28.0),
            };
            l.btn_devices = R {
                x: inner_x,
                y: cy,
                w: devices_w,
                h: p(28.0),
            };
            cy += p(28.0) + p(12.0);
            l.card_host = R {
                x: col_x,
                y: top,
                w: col_w,
                h: cy - top,
            };
            y = cy + p(24.0);

            // StatusBar (28px, top border). The version is pinned to the
            // bottom-right corner of the status bar.
            l.statusbar = R {
                x: 0,
                y,
                w,
                h: p(28.0),
            };
            let ver_text = format!("v{}", env!("CARGO_PKG_VERSION"));
            let ver_w = self.measure(F_MONO, &ver_text);
            l.version = R {
                x: w - p(16.0) - ver_w,
                y,
                w: ver_w + 2,
                h: p(28.0),
            };
            l.total_h = y + p(28.0);
            l
        }

        fn elem_at(&self, l: &Layout, x: i32, y: i32) -> Elem {
            if l.btn_min.contains(x, y) {
                return Elem::Min;
            }
            if l.btn_max.contains(x, y) {
                return Elem::Max;
            }
            if l.btn_close.contains(x, y) {
                return Elem::Close;
            }
            if l.btn_copy.contains(x, y) {
                return Elem::Copy;
            }
            if l.btn_save.contains(x, y) {
                return Elem::Save;
            }
            if l.btn_stop.contains(x, y) && self.busy() {
                return Elem::Stop;
            }
            if l.btn_devices.contains(x, y) {
                return Elem::Devices;
            }
            if l.btn_quit.contains(x, y) {
                return Elem::Quit;
            }
            if l.chk_box.contains(x, y) || l.chk_label.contains(x, y) {
                return Elem::Autostart;
            }
            Elem::None
        }

        fn busy(&self) -> bool {
            HOST.get().is_some_and(|h| h.is_busy())
        }

        fn has_pw(&self) -> bool {
            HOST.get().is_some_and(|h| h.has_password())
        }

        fn text(
            &self,
            hdc: HDC,
            font: usize,
            color: COLORREF,
            r: R,
            s: &str,
            flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
        ) {
            draw_text_fmt(hdc, self.fonts[font], color, r, s, flags);
        }

        #[allow(clippy::too_many_arguments)]
        fn draw_button(
            &self,
            hdc: HDC,
            r: R,
            label: &str,
            kind: BtnKind,
            hovered: bool,
            pressed: bool,
            disabled: bool,
        ) {
            paint_button(
                hdc,
                self.pal,
                self.scale,
                self.fonts[F_LABEL],
                r,
                label,
                (kind, hovered, pressed, disabled),
            );
        }

        fn draw_badge(&self, hdc: HDC, r: R, label: &str, kind: BadgeKind) {
            let pal = self.pal;
            let (bg, fg, border): (Option<COLORREF>, COLORREF, Option<COLORREF>) = match kind {
                BadgeKind::Default => (Some(pal.primary), pal.primary_fg, None),
                BadgeKind::Secondary => (
                    Some(pal.muted),
                    if pal.dark { pal.fg } else { pal.primary },
                    None,
                ),
                BadgeKind::Destructive => (
                    Some(blend(pal.destructive, pal.card, 0.10)),
                    pal.destructive,
                    None,
                ),
            };
            if let Some(bg) = bg {
                fill(hdc, r, bg);
            }
            if let Some(bd) = border {
                frame(hdc, r, self.p(1.0).max(1), bd);
            }
            self.text(
                hdc,
                F_LABEL,
                fg,
                r,
                label,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    /// shadcn Button painter shared by the host window and the consent dialog.
    /// `state` = (kind, hovered, pressed, disabled).
    fn paint_button(
        hdc: HDC,
        pal: Pal,
        scale: f32,
        font: HFONT,
        r: R,
        label: &str,
        state: (BtnKind, bool, bool, bool),
    ) {
        let (kind, hovered, pressed, disabled) = state;
        let one = ((1.0 * scale).round() as i32).max(1);
        {
            let (mut bg, mut fg, mut border): (Option<COLORREF>, COLORREF, Option<COLORREF>) =
                match kind {
                    BtnKind::Default => {
                        let fill_c = if hovered {
                            blend(pal.primary, pal.bg, 0.8)
                        } else {
                            pal.primary
                        };
                        (Some(fill_c), pal.primary_fg, None)
                    }
                    BtnKind::Outline => {
                        let fill_c = if hovered {
                            if pal.dark {
                                blend(pal.muted, pal.card, 0.5)
                            } else {
                                pal.muted
                            }
                        } else if pal.dark {
                            blend(pal.input, pal.card, 0.3)
                        } else {
                            pal.card
                        };
                        let bd = if pal.dark { pal.input } else { pal.border };
                        (Some(fill_c), pal.fg, Some(bd))
                    }
                    BtnKind::Destructive => {
                        let base = blend(pal.destructive, pal.card, 0.10);
                        let hov = blend(pal.destructive, pal.card, 0.20);
                        (
                            Some(if hovered { hov } else { base }),
                            pal.destructive,
                            None,
                        )
                    }
                };
            if disabled {
                bg = bg.map(|c| blend(c, pal.card, 0.5));
                fg = blend(fg, pal.bg, 0.5);
                border = border.map(|c| blend(c, pal.card, 0.5));
            }
            if let Some(bg) = bg {
                fill(hdc, r, bg);
            }
            if let Some(bd) = border {
                frame(hdc, r, one, bd);
            }
            let mut tr = r;
            if pressed && !disabled {
                tr.y += one;
            }
            draw_text_fmt(
                hdc,
                font,
                fg,
                tr,
                label,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    impl Ui {
        fn draw_check(&self, hdc: HDC, l: &Layout) {
            let pal = self.pal;
            let b = l.chk_box;
            let t = self.p(1.0).max(1);
            if self.autostart {
                fill(hdc, b, pal.primary);
                frame(hdc, b, t, pal.primary);
                let pt = |dx: f32, dy: f32| -> (i32, i32) {
                    (
                        b.x + (b.w as f32 * dx).round() as i32,
                        b.y + (b.h as f32 * dy).round() as i32,
                    )
                };
                stroke(
                    hdc,
                    &[pt(0.24, 0.52), pt(0.42, 0.70), pt(0.76, 0.30)],
                    self.p(1.6).max(1),
                    pal.primary_fg,
                );
            } else {
                frame(
                    hdc,
                    b,
                    t,
                    if self.hover == Elem::Autostart {
                        pal.ring
                    } else {
                        pal.input
                    },
                );
            }
            self.text(
                hdc,
                F_SMALL,
                pal.fg,
                l.chk_label,
                "Start with Windows",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        fn draw_window_button(&self, hdc: HDC, r: R, which: Elem) {
            let pal = self.pal;
            let hovered = self.hover == which;
            let pressed = self.pressed == which;
            if hovered || pressed {
                let bg = if which == Elem::Close {
                    blend(pal.destructive, pal.card, 0.2)
                } else {
                    pal.muted
                };
                fill(hdc, r, bg);
            }
            let color = if hovered || pressed {
                if which == Elem::Close {
                    pal.destructive
                } else {
                    pal.fg
                }
            } else {
                pal.muted_fg
            };
            let cx = r.x + r.w / 2;
            let cy = r.y + r.h / 2;
            let size = self.p(10.0);
            let d = size / 2;
            let t = self.p(1.0).max(1);
            if pressed {
                // press feedback: nudge glyph down by the design's 1px.
            }
            match which {
                Elem::Min => {
                    fill(
                        hdc,
                        R {
                            x: cx - d,
                            y: cy,
                            w: size,
                            h: t,
                        },
                        color,
                    );
                }
                Elem::Max => {
                    if self.is_maximized() {
                        // Restore: two offset square outlines.
                        let s = self.p(8.0);
                        frame(
                            hdc,
                            R {
                                x: cx - d + self.p(2.0),
                                y: cy - d,
                                w: s,
                                h: s,
                            },
                            t,
                            color,
                        );
                        fill(
                            hdc,
                            R {
                                x: cx - d,
                                y: cy - d + self.p(2.0),
                                w: s,
                                h: s,
                            },
                            pal.card,
                        );
                        frame(
                            hdc,
                            R {
                                x: cx - d,
                                y: cy - d + self.p(2.0),
                                w: s,
                                h: s,
                            },
                            t,
                            color,
                        );
                    } else {
                        frame(
                            hdc,
                            R {
                                x: cx - d,
                                y: cy - d,
                                w: size,
                                h: size,
                            },
                            t,
                            color,
                        );
                    }
                }
                Elem::Close => {
                    stroke(hdc, &[(cx - d, cy - d), (cx + d, cy + d)], t, color);
                    stroke(hdc, &[(cx + d, cy - d), (cx - d, cy + d)], t, color);
                }
                _ => {}
            }
        }

        fn is_maximized(&self) -> bool {
            // SAFETY: live window handle.
            unsafe { IsZoomed(self.hwnd) }.as_bool()
        }

        fn paint(&self, hdc: HDC, w: i32, h: i32) {
            let l = self.layout(w);
            let pal = self.pal;
            let t = self.p(1.0).max(1);
            let busy = self.busy();
            let has_pw = self.has_pw();

            // Double buffer: no flicker while the EDIT and the timer repaint.
            // SAFETY: compatible DC/bitmap created for this paint and freed at
            // the end of this block.
            let (mem, bmp) = unsafe {
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
                (mem, bmp)
            };
            let old_bmp = unsafe { SelectObject(mem, HGDIOBJ(bmp.0)) };

            fill(mem, R { x: 0, y: 0, w, h }, pal.bg);

            // ---- Titlebar.
            fill(mem, l.titlebar, pal.card);
            fill(
                mem,
                R {
                    x: 0,
                    y: l.titlebar.bottom() - 1,
                    w,
                    h: 1,
                },
                pal.card_ring,
            );
            fill(mem, l.mark, pal.fg);
            let lead = self.p(2.0);
            self.text(
                mem,
                F_TITLE,
                pal.fg,
                R {
                    x: l.title.x,
                    y: l.title.y + lead,
                    w: l.title.w,
                    h: l.title.h,
                },
                "Wekanz Deskmate",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.text(
                mem,
                F_BODY,
                pal.muted_fg,
                R {
                    x: l.section.x,
                    y: l.section.y + lead,
                    w: l.section.w,
                    h: l.section.h,
                },
                "Host",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.draw_window_button(mem, l.btn_min, Elem::Min);
            self.draw_window_button(mem, l.btn_max, Elem::Max);
            self.draw_window_button(mem, l.btn_close, Elem::Close);

            // ---- Stat: ID perangkat.
            self.text(
                mem,
                F_BODY,
                pal.muted_fg,
                l.stat_label,
                "Device ID",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            copy_state(self, mem, &l, pal);

            // ---- Card: Password.
            fill(mem, l.card_pw, pal.card);
            frame(mem, l.card_pw, t, pal.card_ring);
            self.text(
                mem,
                F_HEAD,
                pal.fg,
                l.pw_title,
                "Password",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if has_pw {
                self.draw_badge(mem, l.pw_badge, "Saved", BadgeKind::Secondary);
            } else {
                self.draw_badge(mem, l.pw_badge, "Not set", BadgeKind::Destructive);
            }
            self.text(
                mem,
                F_SMALL,
                pal.muted_fg,
                l.pw_desc,
                "Used when connecting from Android.",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            // Input: border turns destructive when the last save was empty;
            // focus paints ring + 50% ring around it (drawn in paint_overlay).
            let invalid = self.pw_error;
            let focused = self.edit_focused();
            let input_border = if invalid {
                pal.destructive
            } else if focused {
                pal.ring
            } else {
                pal.input
            };
            fill(mem, l.pw_input, pal.field_bg);
            frame(mem, l.pw_input, t, input_border);
            if invalid {
                frame(
                    mem,
                    R {
                        x: l.pw_input.x - t,
                        y: l.pw_input.y - t,
                        w: l.pw_input.w + 2 * t,
                        h: l.pw_input.h + 2 * t,
                    },
                    t,
                    blend(pal.destructive, pal.bg, 0.2),
                );
            } else if focused {
                frame(
                    mem,
                    R {
                        x: l.pw_input.x - t,
                        y: l.pw_input.y - t,
                        w: l.pw_input.w + 2 * t,
                        h: l.pw_input.h + 2 * t,
                    },
                    t,
                    blend(pal.ring, pal.bg, 0.5),
                );
            }
            self.draw_button(
                mem,
                l.btn_save,
                "Save",
                BtnKind::Default,
                self.hover == Elem::Save,
                self.pressed == Elem::Save,
                false,
            );
            let (hint, hint_color) = if self.pw_error {
                ("The password cannot be empty.", pal.destructive)
            } else if self.save_error {
                ("Could not save the password.", pal.destructive)
            } else if has_pw {
                ("Password saved.", pal.muted_fg)
            } else {
                ("Set a password so Android can connect.", pal.muted_fg)
            };
            self.text(
                mem,
                F_SMALL,
                hint_color,
                l.pw_hint,
                hint,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // ---- Card: Sesi.
            fill(mem, l.card_sesi, pal.card);
            frame(mem, l.card_sesi, t, pal.card_ring);
            self.text(
                mem,
                F_HEAD,
                pal.fg,
                l.sesi_title,
                "Session",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if busy {
                self.draw_badge(mem, l.sesi_badge, "Active", BadgeKind::Default);
            } else {
                self.draw_badge(mem, l.sesi_badge, "Ready", BadgeKind::Secondary);
            }
            let (sesi_text, sesi_color) = if busy {
                ("A device is controlling this PC.", pal.fg)
            } else {
                ("Waiting for a connection from Android.", pal.fg)
            };
            let _ = sesi_color;
            self.text(
                mem,
                F_BODY,
                sesi_color,
                l.sesi_status,
                sesi_text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            fill(
                mem,
                R {
                    x: l.card_sesi.x,
                    y: l.sesi_footer_y,
                    w: l.card_sesi.w,
                    h: t,
                },
                pal.card_ring,
            );
            self.draw_button(
                mem,
                l.btn_stop,
                "Stop session",
                BtnKind::Destructive,
                self.hover == Elem::Stop,
                self.pressed == Elem::Stop,
                !busy,
            );

            // ---- Card: Host.
            fill(mem, l.card_host, pal.card);
            frame(mem, l.card_host, t, pal.card_ring);
            self.text(
                mem,
                F_HEAD,
                pal.fg,
                l.host_title,
                "Host",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.draw_check(mem, &l);
            self.text(
                mem,
                F_SMALL,
                pal.muted_fg,
                l.host_hint,
                "The host opens automatically when you sign in to Windows.",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            fill(
                mem,
                R {
                    x: l.card_host.x,
                    y: l.host_footer_y,
                    w: l.card_host.w,
                    h: t,
                },
                pal.card_ring,
            );
            self.draw_button(
                mem,
                l.btn_devices,
                "Allowed devices",
                BtnKind::Outline,
                self.hover == Elem::Devices,
                self.pressed == Elem::Devices,
                false,
            );
            self.draw_button(
                mem,
                l.btn_quit,
                "Quit",
                BtnKind::Outline,
                self.hover == Elem::Quit,
                self.pressed == Elem::Quit,
                false,
            );

            // ---- StatusBar.
            fill(mem, l.statusbar, pal.card);
            fill(
                mem,
                R {
                    x: 0,
                    y: l.statusbar.y,
                    w,
                    h: t,
                },
                pal.card_ring,
            );
            let dot = self.p(6.0);
            let dot_y = l.statusbar.y + (l.statusbar.h - dot) / 2;
            let dot_color = if busy { pal.primary } else { pal.muted_fg };
            fill(
                mem,
                R {
                    x: self.p(16.0),
                    y: dot_y,
                    w: dot,
                    h: dot,
                },
                dot_color,
            );
            let (st, _tone) = if busy {
                ("Session active", "active")
            } else {
                ("Ready · waiting for a connection", "idle")
            };
            self.text(
                mem,
                F_SMALL,
                pal.fg,
                R {
                    x: self.p(16.0) + dot + self.p(8.0),
                    y: l.statusbar.y,
                    w: l.statusbar.w - self.p(200.0),
                    h: l.statusbar.h,
                },
                st,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            self.text(
                mem,
                F_MONO,
                pal.muted_fg,
                R {
                    x: l.version.x,
                    y: l.statusbar.y,
                    w: l.version.w,
                    h: l.statusbar.h,
                },
                &format!("v{}", env!("CARGO_PKG_VERSION")),
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            // StatusBarEnd: the active session count sits left of the version
            // (the version itself is pinned to the bottom-right corner).
            let count_text = if busy { "1 session" } else { "0 sessions" };
            let cw2 = self.measure(F_MONO_SM, count_text);
            let right = l.version.x - self.p(8.0);
            self.text(
                mem,
                F_MONO_SM,
                pal.muted_fg,
                R {
                    x: right - cw2,
                    y: l.statusbar.y,
                    w: cw2 + 2,
                    h: l.statusbar.h,
                },
                count_text,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // SAFETY: `mem` still holds `bmp`; blit then free both.
            unsafe {
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
            }
        }

        fn edit_focused(&self) -> bool {
            // SAFETY: plain query of the thread's focus window.
            unsafe { GetFocus() == self.edit }
        }
    }

    /// The Stat block's value + the Salin button (keeps `paint` readable).
    fn copy_state(ui: &Ui, mem: HDC, l: &Layout, pal: Pal) {
        let value = HOST.get().map(|h| h.id()).unwrap_or_default();
        // tabular digits with the design's -0.02em tracking.
        // SAFETY: `mem` is the live memory DC for this paint.
        unsafe {
            SetTextCharacterExtra(mem, -(ui.p(40.0) as f32 * 0.02).round() as i32);
        }
        ui.text(
            mem,
            F_STAT,
            pal.fg,
            R {
                x: l.stat_value.x,
                y: l.stat_value.y,
                w: l.stat_value.w,
                h: l.stat_value.h,
            },
            &value,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        // SAFETY: reset the tracking for the following text.
        unsafe {
            SetTextCharacterExtra(mem, 0);
        }
        let copied = ui.copied_until.is_some_and(|t| Instant::now() < t);
        ui.draw_button(
            mem,
            l.btn_copy,
            if copied { "Copied" } else { "Copy" },
            BtnKind::Outline,
            ui.hover == Elem::Copy,
            ui.pressed == Elem::Copy,
            false,
        );
    }

    // ---------------------------------------------------------------- host

    fn system_prefers_dark() -> bool {
        // Testing aid: DESKMATE_THEME=light|dark overrides the Windows setting.
        if let Some(theme) = std::env::var_os("DESKMATE_THEME") {
            match theme.to_string_lossy().as_ref() {
                "dark" => return true,
                "light" => return false,
                _ => {}
            }
        }
        let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("AppsUseLightTheme");
        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: live NUL-terminated strings; value and size are live locals.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                pcwstr(&key),
                pcwstr(&name),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut value as *mut u32 as *mut c_void),
                Some(&mut size),
            )
        };
        status.is_ok() && value == 0
    }

    fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
        let data: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = data.len() * 2;
        // SAFETY: clipboard opened and closed in this block; the HGLOBAL holds
        // a copy of `data` or is dropped with the clipboard on failure.
        unsafe {
            if OpenClipboard(Some(hwnd)).is_err() {
                return false;
            }
            let _ = EmptyClipboard();
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                let _ = CloseClipboard();
                return false;
            };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr() as *const u8, ptr as *mut u8, bytes);
            let _ = GlobalUnlock(hmem);
            let ok = SetClipboardData(
                CF_UNICODETEXT,
                Some(windows::Win32::Foundation::HANDLE(hmem.0)),
            )
            .is_ok();
            let _ = CloseClipboard();
            ok
        }
    }

    fn invalidate(hwnd: HWND) {
        // SAFETY: live window handle; a full repaint is always valid.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn show_window(hwnd: HWND) {
        // SAFETY: live window handle.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// Bring the already-running host window to the front (a second launch of
    /// the exe). Returns false when no window exists.
    pub fn signal_existing_window() -> bool {
        let class = wide(MAIN_CLASS);
        // SAFETY: class name is a live wide string; a missing window is fine.
        let hwnd = unsafe {
            windows::Win32::UI::WindowsAndMessaging::FindWindowW(pcwstr(&class), PCWSTR::null())
        };
        match hwnd {
            Ok(h) if !h.0.is_null() => {
                // SAFETY: live window handle; posting a message does not touch memory.
                let _ = unsafe { PostMessageW(Some(h), WM_RESTORE, WPARAM(0), LPARAM(0)) };
                true
            }
            _ => false,
        }
    }

    // -------------------------------------------------------------- window

    pub fn run_window_ui(host: Arc<Host>) -> Result<JoinHandle<()>, String> {
        if HOST.set(Arc::clone(&host)).is_err() {
            return Err("the host window is already running".to_owned());
        }
        // Crisp text on scaled displays: per-monitor DPI awareness, set before
        // any window exists. Already-set (a host or a test) just errors out.
        // SAFETY: plain process-wide setting, no pointers.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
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
        install_fonts();
        // SAFETY: the block below is the UI thread's Win32 setup: handles and
        // strings stay live for the calls that use them.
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
                hIcon: app_icon(instance),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: pcwstr(&class_name),
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let host = HOST.get().expect("host set before the window").clone();
            let title = wide(&format!("Wekanz Deskmate — ID {}", host.id()));
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                pcwstr(&class_name),
                pcwstr(&title),
                WS_POPUP
                    | WS_THICKFRAME
                    | WS_MINIMIZEBOX
                    | WS_MAXIMIZEBOX
                    | WS_SYSMENU
                    | WS_VISIBLE,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(instance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;

            // Square corners on Windows 11 (design system: radius 0).
            let corner = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            let dpi = GetDpiForWindow(hwnd).max(96);
            let scale = dpi as f32 / 96.0;
            let dark = system_prefers_dark();
            let pal = if dark { Pal::dark() } else { Pal::light() };
            let fonts = make_fonts(scale);
            let font_dc = GetDC(None);
            let edit_brush = CreateSolidBrush(pal.field_bg);

            // The one native child: the password field (masked EDIT, no border;
            // the card paints the input frame around it).
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("EDIT"),
                PCWSTR::null(),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | (ES_PASSWORD | ES_AUTOHSCROLL) as u32),
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(ID_PW_EDIT as *mut c_void)),
                None,
                None,
            )
            .map_err(|e| format!("CreateWindowExW(EDIT): {e}"))?;
            SendMessageW(
                edit,
                WM_SETFONT,
                Some(WPARAM(fonts[F_SMALL].0 as usize)),
                Some(LPARAM(1)),
            );
            let margins = (scale * 8.0).round() as isize;
            SendMessageW(
                edit,
                EM_SETMARGINS,
                Some(WPARAM(EC_BOTH_MARGINS)),
                Some(LPARAM(margins | (margins << 16))),
            );
            let cue = wide("New password…");
            SendMessageW(
                edit,
                EM_SETCUEBANNER,
                Some(WPARAM(1)),
                Some(LPARAM(cue.as_ptr() as isize)),
            );

            let autostart = autostart::is_enabled();
            UI.with(|c| {
                *c.borrow_mut() = Some(Ui {
                    hwnd,
                    scale,
                    pal,
                    fonts,
                    font_dc,
                    edit,
                    edit_brush,
                    hover: Elem::None,
                    pressed: Elem::None,
                    tracking: false,
                    pw_error: false,
                    save_error: false,
                    copied_until: None,
                    autostart,
                    last_busy: host.is_busy(),
                    last_has_pw: host.has_password(),
                    quitting: false,
                });
            });

            // Size and centre the window on the primary work area.
            let (win_w, win_h) = UI.with(|c| {
                let b = c.borrow();
                let ui = b.as_ref().expect("ui installed above");
                let w = ui.p(460.0);
                let l = ui.layout(w);
                (w, l.total_h)
            });
            let mut work = RECT::default();
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            let x = work.left + ((work.right - work.left) - win_w) / 2;
            let y = work.top + ((work.bottom - work.top) - win_h) / 2;
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                win_w,
                win_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            place_edit(hwnd);

            let _ = ShowWindow(hwnd, SW_SHOW);
            SetTimer(Some(hwnd), TIMER_STATUS, 500, None);
            add_tray(hwnd, Indicator::from_busy(host.is_busy()));
            let visible = IsWindowVisible(hwnd).as_bool();
            log::info!(
                "host window created: hwnd {:#x} visible={visible} dpi={dpi} theme={}",
                hwnd.0 as usize,
                if dark { "dark" } else { "light" }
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

    /// Keep the EDIT inside the input frame drawn by `paint`.
    fn place_edit(hwnd: HWND) {
        let mut rc = RECT::default();
        // SAFETY: live window handle and rect.
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let w = rc.right.max(1);
        let placed = UI.with(|c| {
            let b = c.borrow();
            let ui = b.as_ref()?;
            let l = ui.layout(w);
            Some((ui.edit, l.pw_edit))
        });
        if let Some((edit, r)) = placed {
            // SAFETY: live handles; moving a child inside its parent.
            unsafe {
                let _ = MoveWindow(edit, r.x, r.y, r.w.max(1), r.h.max(1), true);
            }
        }
    }

    thread_local! {
        /// The state the tray currently shows (UI thread only).
        static TRAY_STATE: std::cell::Cell<Option<Indicator>> = const { std::cell::Cell::new(None) };
    }

    /// Process-wide mirror of [`TRAY_STATE`]: 0 = no tray yet, 1 = ready,
    /// 2 = controlled. Lets tests (any thread) see what the tray shows.
    static TRAY_SHOWN: AtomicI32 = AtomicI32::new(0);

    /// What the tray icon currently shows (H-10), or `None` before it exists.
    pub fn tray_indicator() -> Option<Indicator> {
        match TRAY_SHOWN.load(Ordering::SeqCst) {
            1 => Some(Indicator::Ready),
            2 => Some(Indicator::Controlled),
            _ => None,
        }
    }

    fn set_tray_state(state: Indicator) {
        TRAY_STATE.with(|s| s.set(Some(state)));
        TRAY_SHOWN.store(
            match state {
                Indicator::Ready => 1,
                Indicator::Controlled => 2,
            },
            Ordering::SeqCst,
        );
    }

    /// Build the H-10 tray icon for `state`. The caller owns the handle and
    /// must `DestroyIcon` it once the shell has copied it.
    fn make_icon(state: Indicator) -> Option<HICON> {
        let size = ICON_SIZE as i32;
        let pixels = state.icon_bgra();
        // SAFETY: `CreateBitmap` copies `pixels` (32bpp, `size`² of them, which
        // `icon_bgra` guarantees); the mask is 1bpp and all-zero because the
        // colour bitmap carries its own alpha. Both bitmaps are deleted below
        // after `CreateIconIndirect` has copied them.
        unsafe {
            let color = CreateBitmap(size, size, 1, 32, Some(pixels.as_ptr().cast::<c_void>()));
            let mask = CreateBitmap(size, size, 1, 1, None);
            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: color,
            };
            let icon = CreateIconIndirect(&info).ok();
            let _ = DeleteObject(HGDIOBJ(color.0));
            let _ = DeleteObject(HGDIOBJ(mask.0));
            icon
        }
    }

    /// Fill a `NOTIFYICONDATAW` for the tray with `state`'s icon and tooltip.
    fn tray_data(hwnd: HWND, state: Indicator) -> (NOTIFYICONDATAW, Option<HICON>) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            ..Default::default()
        };
        let made = make_icon(state);
        nid.hIcon = match made {
            Some(icon) => icon,
            // SAFETY: `LoadIconW` returns an icon handle owned by the system.
            None => unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        };
        let id = HOST.get().map(|h| h.id().to_string()).unwrap_or_default();
        for (slot, unit) in nid.szTip.iter_mut().zip(state.tooltip(&id).encode_utf16()) {
            *slot = unit;
        }
        (nid, made)
    }

    fn add_tray(hwnd: HWND, state: Indicator) -> bool {
        let (nid, icon) = tray_data(hwnd, state);
        // SAFETY: `nid` is a fully initialised local and stays alive for the call.
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if let Some(icon) = icon {
            // SAFETY: the shell copied the icon; we own and free ours.
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        set_tray_state(state);
        ok
    }

    /// H-10: switch the tray icon + tooltip when the state changes.
    fn sync_tray(hwnd: HWND, state: Indicator) {
        if TRAY_STATE.with(|s| s.get()) == Some(state) {
            return;
        }
        let (nid, icon) = tray_data(hwnd, state);
        // SAFETY: `nid` is a fully initialised local and stays alive for the call.
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
        if let Some(icon) = icon {
            // SAFETY: the shell copied the icon; we own and free ours.
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        if ok {
            set_tray_state(state);
            log::info!("tray indicator -> {state:?}");
        } else {
            log::warn!("tray indicator update failed");
        }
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

    // ------------------------------------------------------------- actions

    fn save_password(hwnd: HWND) {
        let Some(host) = HOST.get() else {
            return;
        };
        let edit = UI.with(|c| c.borrow().as_ref().map(|u| u.edit));
        let Some(edit) = edit else { return };
        let mut buf = [0u16; 256];
        // SAFETY: live EDIT handle; `buf` is a live buffer.
        let len = unsafe { GetWindowTextW(edit, &mut buf) };
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        let ok = if text.is_empty() {
            log::warn!("password field empty: nothing saved");
            false
        } else {
            match host.store().set(&text) {
                Ok(()) => {
                    log::info!("password saved via the window");
                    // SAFETY: live EDIT handle, empty wide string.
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                            edit,
                            windows::core::w!(""),
                        );
                    }
                    true
                }
                Err(e) => {
                    log::error!("could not save the password: {e}");
                    false
                }
            }
        };
        UI.with(|c| {
            if let Some(ui) = c.borrow_mut().as_mut() {
                if text.is_empty() {
                    ui.pw_error = true;
                    ui.save_error = false;
                } else if ok {
                    ui.pw_error = false;
                    ui.save_error = false;
                    ui.last_has_pw = true;
                } else {
                    ui.pw_error = false;
                    ui.save_error = true;
                }
            }
        });
        invalidate(hwnd);
    }

    fn toggle_autostart(hwnd: HWND) {
        let next = UI
            .with(|c| c.borrow().as_ref().map(|u| !u.autostart))
            .unwrap_or(false);
        match autostart::set_enabled(next) {
            Ok(()) => {
                log::info!("autostart {}", if next { "enabled" } else { "disabled" });
                UI.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut() {
                        ui.autostart = next;
                    }
                });
            }
            Err(e) => log::error!("autostart change failed: {e}"),
        }
        invalidate(hwnd);
    }

    fn request_quit(hwnd: HWND) {
        if let Some(host) = HOST.get() {
            host.quit_handle().store(true, Ordering::SeqCst);
            host.stop_handle().store(true, Ordering::SeqCst);
        }
        UI.with(|c| {
            if let Some(ui) = c.borrow_mut().as_mut() {
                ui.quitting = true;
            }
        });
        // SAFETY: live window handle; triggers WM_DESTROY.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    /// U-2: the tray's right-click menu (Buka jendela / Stop sesi / Keluar).
    fn show_tray_menu(hwnd: HWND) {
        let Some(host) = HOST.get() else {
            return;
        };
        let entries = prompts::tray_menu(&host.id(), host.is_busy());
        // SAFETY: the popup menu is created, shown and destroyed inside this
        // function; every string outlives its `AppendMenuW` call (the menu
        // copies it).
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            for entry in &entries {
                match entry {
                    TrayEntry::Status(text) => {
                        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, pcwstr(&wide(text)));
                    }
                    TrayEntry::Item {
                        command,
                        label,
                        enabled,
                    } => {
                        let flags = if *enabled {
                            MF_STRING
                        } else {
                            MF_STRING | MF_GRAYED
                        };
                        let _ = AppendMenuW(menu, flags, command.id(), pcwstr(&wide(label)));
                    }
                    TrayEntry::Separator => {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    }
                }
            }
            let mut pt = windows::Win32::Foundation::POINT::default();
            let _ = GetCursorPos(&mut pt);
            // Required so the menu closes when the user clicks elsewhere.
            let _ = SetForegroundWindow(hwnd);
            // The chosen entry arrives as WM_COMMAND on `hwnd`.
            let _ = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }

    fn run_tray_command(hwnd: HWND, command: TrayCommand) {
        match command {
            TrayCommand::Open => show_window(hwnd),
            TrayCommand::Stop => {
                if let Some(host) = HOST.get() {
                    host.stop_handle().store(true, Ordering::SeqCst);
                }
            }
            TrayCommand::Quit => request_quit(hwnd),
        }
    }

    /// Run a tray-menu command on the running host window, exactly as if it
    /// had been picked from the menu. Returns false when no window exists.
    /// (The hook the tests use.)
    pub fn send_tray_command(command: TrayCommand) -> bool {
        let hwnd = find_own_window(MAIN_CLASS);
        match hwnd {
            Ok(h) if !h.0.is_null() => {
                // SAFETY: live window handle; posting a message touches no memory.
                let _ =
                    unsafe { PostMessageW(Some(h), WM_COMMAND, WPARAM(command.id()), LPARAM(0)) };
                true
            }
            _ => false,
        }
    }

    /// Ask the host window to open the "Allowed devices" window, as its
    /// button does. Returns false when there is no host window. (Test hook.)
    pub fn open_devices_window() -> bool {
        let hwnd = find_own_window(MAIN_CLASS);
        match hwnd {
            Ok(h) if !h.0.is_null() => {
                // SAFETY: live window handle; posting a message touches no memory.
                let _ = unsafe {
                    PostMessageW(Some(h), WM_COMMAND, WPARAM(ID_OPEN_DEVICES), LPARAM(0))
                };
                true
            }
            _ => false,
        }
    }

    fn activate_elem(hwnd: HWND, elem: Elem) {
        match elem {
            Elem::Copy => {
                let id = HOST.get().map(|h| h.id()).unwrap_or_default();
                if copy_to_clipboard(hwnd, &id) {
                    UI.with(|c| {
                        if let Some(ui) = c.borrow_mut().as_mut() {
                            ui.copied_until = Some(Instant::now() + Duration::from_millis(1500));
                        }
                    });
                    invalidate(hwnd);
                } else {
                    log::warn!("could not copy the ID to the clipboard");
                }
            }
            Elem::Save => save_password(hwnd),
            Elem::Stop => {
                if let Some(host) = HOST.get() {
                    host.stop_handle().store(true, Ordering::SeqCst);
                }
            }
            Elem::Autostart => toggle_autostart(hwnd),
            Elem::Devices => devices::open(hwnd),
            Elem::Quit => request_quit(hwnd),
            Elem::Min => {
                // SAFETY: live window handle.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                }
            }
            Elem::Max => {
                // SAFETY: live window handle.
                unsafe {
                    let maximized = IsZoomed(hwnd).as_bool();
                    let _ = ShowWindow(hwnd, if maximized { SW_RESTORE } else { SW_MAXIMIZE });
                }
            }
            Elem::Close => {
                // Close hides to the tray: a remote host should keep serving.
                // "Quit" is the way out that stops the host.
                // SAFETY: live window handle.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            Elem::None => {}
        }
    }

    // ------------------------------------------------------------ wndproc

    unsafe extern "system" fn main_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: BeginPaint/EndPaint bracket this arm on a live hwnd.
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let mut rc = RECT::default();
                // SAFETY: live handle, live rect.
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                let (w, h) = (rc.right.max(1), rc.bottom.max(1));
                let painted = UI.with(|c| {
                    let b = c.borrow();
                    if let Some(ui) = b.as_ref() {
                        ui.paint(hdc, w, h);
                        true
                    } else {
                        false
                    }
                });
                if !painted {
                    // SAFETY: plain background fill of the invalidated rect.
                    unsafe {
                        let _ = FillRect(hdc, &ps.rcPaint, CreateSolidBrush(COLORREF(0)));
                    }
                }
                // SAFETY: matches BeginPaint above.
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                place_edit(hwnd);
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
                let suggested = lparam.0 as *const RECT;
                UI.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut() {
                        let old = ui.fonts;
                        ui.scale = dpi as f32 / 96.0;
                        ui.fonts = make_fonts(ui.scale);
                        delete_fonts(&old);
                        let edit = ui.edit;
                        let font = ui.fonts[F_SMALL];
                        let scale = ui.scale;
                        // SAFETY: live EDIT handle; WM_SETFONT takes a plain handle.
                        unsafe {
                            SendMessageW(
                                edit,
                                WM_SETFONT,
                                Some(WPARAM(font.0 as usize)),
                                Some(LPARAM(1)),
                            );
                            let margins = (scale * 8.0).round() as isize;
                            SendMessageW(
                                edit,
                                EM_SETMARGINS,
                                Some(WPARAM(EC_BOTH_MARGINS)),
                                Some(LPARAM(margins | (margins << 16))),
                            );
                        }
                    }
                });
                if !suggested.is_null() {
                    // SAFETY: Windows hands us a live RECT during WM_DPICHANGED.
                    let r = unsafe { *suggested };
                    // SAFETY: live hwnd; moving to the suggested rect.
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                place_edit(hwnd);
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_NCCALCSIZE => {
                if wparam.0 == 0 {
                    // SAFETY: default handling with live arguments.
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
                if params.is_null() {
                    return LRESULT(0);
                }
                // SAFETY: Windows passes a valid NCCALCSIZE_PARAMS for wParam=TRUE.
                let params = unsafe { &mut *params };
                // SAFETY: plain query of the window's zoom state.
                if unsafe { IsZoomed(hwnd) }.as_bool() {
                    let pad =
                        |v: windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX| -> i32 {
                            // SAFETY: GetSystemMetrics takes an index and no pointers.
                            unsafe {
                                windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(v)
                                    + windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                                        windows::Win32::UI::WindowsAndMessaging::SM_CXPADDEDBORDER,
                                    )
                            }
                        };
                    let fx = pad(windows::Win32::UI::WindowsAndMessaging::SM_CXFRAME);
                    let fy = pad(windows::Win32::UI::WindowsAndMessaging::SM_CYFRAME);
                    params.rgrc[0].left += fx;
                    params.rgrc[0].right -= fx;
                    params.rgrc[0].top += fy;
                    params.rgrc[0].bottom -= fy;
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut pt = windows::Win32::Foundation::POINT { x: sx, y: sy };
                // SAFETY: live hwnd; POINT is a live local.
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                let mut rc = RECT::default();
                // SAFETY: live hwnd, live rect.
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                let (cw, ch) = (rc.right, rc.bottom);
                let maximized = UI.with(|c| {
                    c.borrow().as_ref().is_some_and(|_ui| {
                        // SAFETY: live hwnd.
                        unsafe { IsZoomed(hwnd) }.as_bool()
                    })
                });
                let scale = UI
                    .with(|c| c.borrow().as_ref().map(|u| u.scale))
                    .unwrap_or(1.0);
                let border = (6.0 * scale).round().max(1.0) as i32;
                if !maximized {
                    let top = pt.y < border;
                    let bottom = pt.y >= ch - border;
                    let left = pt.x < border;
                    let right = pt.x >= cw - border;
                    if top && left {
                        return LRESULT(HTTOPLEFT as isize);
                    }
                    if top && right {
                        return LRESULT(HTTOPRIGHT as isize);
                    }
                    if bottom && left {
                        return LRESULT(HTBOTTOMLEFT as isize);
                    }
                    if bottom && right {
                        return LRESULT(HTBOTTOMRIGHT as isize);
                    }
                    if top {
                        return LRESULT(HTTOP as isize);
                    }
                    if bottom {
                        return LRESULT(HTBOTTOM as isize);
                    }
                    if left {
                        return LRESULT(HTLEFT as isize);
                    }
                    if right {
                        return LRESULT(HTRIGHT as isize);
                    }
                }
                // The Titlebar drags the window except over its buttons.
                let tb_bottom = (36.0 * scale).round() as i32;
                if pt.y < tb_bottom {
                    let btn_x = cw - (120.0 * scale).round() as i32;
                    if pt.x < btn_x {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_SETCURSOR => {
                let hit = (lparam.0 & 0xFFFF) as u32;
                if hit == HTCLIENT {
                    let handle = (wparam.0 & 0xFFFF) as isize;
                    // Only the parent's own client area: the EDIT child keeps
                    // its own I-beam cursor.
                    if handle == hwnd.0 as isize {
                        let mut pt = windows::Win32::Foundation::POINT::default();
                        // SAFETY: live locals.
                        unsafe {
                            let _ = GetCursorPos(&mut pt);
                            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                        }
                        let elem = UI.with(|c| {
                            let b = c.borrow();
                            b.as_ref().map(|ui| {
                                let mut rc = RECT::default();
                                // SAFETY: live hwnd, live rect.
                                unsafe {
                                    let _ = GetClientRect(hwnd, &mut rc);
                                }
                                let l = ui.layout(rc.right.max(1));
                                ui.elem_at(&l, pt.x, pt.y)
                            })
                        });
                        // SAFETY: LoadCursorW returns a shared cursor handle.
                        unsafe {
                            let cur = if elem.unwrap_or(Elem::None) != Elem::None {
                                LoadCursorW(None, IDC_HAND)
                            } else {
                                LoadCursorW(None, IDC_ARROW)
                            };
                            SetCursor(cur.ok());
                        }
                        return LRESULT(1);
                    }
                }
                // SAFETY: default handling (resize arrows, caption cursor).
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let changed = UI.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(ui) = b.as_mut() else { return false };
                    let mut rc = RECT::default();
                    // SAFETY: live hwnd, live rect.
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut rc);
                    }
                    let l = ui.layout(rc.right.max(1));
                    let elem = ui.elem_at(&l, x, y);
                    let changed = elem != ui.hover;
                    ui.hover = elem;
                    if !ui.tracking {
                        ui.tracking = true;
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: live track struct for the call.
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                    }
                    changed
                });
                if changed {
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let changed = UI.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(ui) = b.as_mut() else { return false };
                    ui.tracking = false;
                    let changed = ui.hover != Elem::None;
                    ui.hover = Elem::None;
                    changed
                });
                if changed {
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let elem = UI.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(ui) = b.as_mut() else {
                        return Elem::None;
                    };
                    let mut rc = RECT::default();
                    // SAFETY: live hwnd, live rect.
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut rc);
                    }
                    let l = ui.layout(rc.right.max(1));
                    let e = ui.elem_at(&l, x, y);
                    ui.pressed = e;
                    e
                });
                if elem != Elem::None {
                    // SAFETY: live hwnd; capture routes the release to us.
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let elem = UI.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(ui) = b.as_mut() else {
                        return Elem::None;
                    };
                    let pressed = ui.pressed;
                    ui.pressed = Elem::None;
                    if pressed == Elem::None {
                        return Elem::None;
                    }
                    let mut rc = RECT::default();
                    // SAFETY: live hwnd, live rect.
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut rc);
                    }
                    let l = ui.layout(rc.right.max(1));
                    if ui.elem_at(&l, x, y) == pressed {
                        pressed
                    } else {
                        Elem::None
                    }
                });
                // SAFETY: matching SetCapture; no-op when nothing was captured.
                unsafe {
                    let _ = ReleaseCapture();
                }
                invalidate(hwnd);
                if elem != Elem::None {
                    activate_elem(hwnd, elem);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if let Some(command) = TrayCommand::from_id(id) {
                    run_tray_command(hwnd, command);
                    return LRESULT(0);
                }
                if id == ID_OPEN_DEVICES {
                    devices::open(hwnd);
                    return LRESULT(0);
                }
                if id == ID_PW_EDIT {
                    if code == EN_CHANGE {
                        let had_error = UI.with(|c| {
                            if let Some(ui) = c.borrow_mut().as_mut() {
                                if ui.pw_error || ui.save_error {
                                    ui.pw_error = false;
                                    ui.save_error = false;
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        });
                        if had_error {
                            invalidate(hwnd);
                        }
                    } else if code == EN_SETFOCUS || code == EN_KILLFOCUS {
                        invalidate(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let brush = UI.with(|c| {
                    let b = c.borrow();
                    let Some(ui) = b.as_ref() else {
                        return HBRUSH::default();
                    };
                    // SAFETY: `hdc` is the EDIT's HDC handed to us by Windows.
                    unsafe {
                        SetTextColor(hdc, ui.pal.fg);
                        SetBkColor(hdc, ui.pal.field_bg);
                    }
                    ui.edit_brush
                });
                LRESULT(brush.0 as isize)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_STATUS {
                    let quit = HOST
                        .get()
                        .is_some_and(|h| h.quit_handle().load(Ordering::SeqCst));
                    if quit {
                        // SAFETY: live window handle; triggers WM_DESTROY.
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    } else {
                        let dirty = UI.with(|c| {
                            let mut b = c.borrow_mut();
                            let Some(ui) = b.as_mut() else { return false };
                            let busy = HOST.get().is_some_and(|h| h.is_busy());
                            let has_pw = HOST.get().is_some_and(|h| h.has_password());
                            let mut dirty = false;
                            if ui.last_busy != busy {
                                ui.last_busy = busy;
                                dirty = true;
                            }
                            if ui.last_has_pw != has_pw {
                                ui.last_has_pw = has_pw;
                                dirty = true;
                            }
                            if let Some(t) = ui.copied_until
                                && Instant::now() >= t
                            {
                                ui.copied_until = None;
                                dirty = true;
                            }
                            dirty
                        });
                        if dirty {
                            invalidate(hwnd);
                        }
                        if let Some(h) = HOST.get() {
                            sync_tray(hwnd, Indicator::from_busy(h.is_busy()));
                            overlay::sync(h.is_busy());
                        }
                    }
                }
                LRESULT(0)
            }
            WM_TRAY | WM_RESTORE => {
                if msg == WM_RESTORE || (lparam.0 & 0xFFFF) as u32 == 0x0203 {
                    show_window(hwnd);
                } else if (lparam.0 & 0xFFFF) as u32 == 0x0205 {
                    // WM_RBUTTONUP on the tray icon.
                    show_tray_menu(hwnd);
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                // Follow the Windows app theme (light/dark) live.
                let dark = system_prefers_dark();
                UI.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut()
                        && ui.pal.dark != dark
                    {
                        ui.pal = if dark { Pal::dark() } else { Pal::light() };
                        let old = ui.edit_brush;
                        // SAFETY: old brush no longer used after the swap.
                        ui.edit_brush = unsafe { CreateSolidBrush(ui.pal.field_bg) };
                        // SAFETY: deleting the brush we just replaced.
                        unsafe {
                            let _ = DeleteObject(HGDIOBJ(old.0));
                        }
                    }
                });
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                // Close hides to the tray; "Quit" quits for real.
                // SAFETY: live window handle.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                remove_tray(hwnd);
                // SAFETY: standard teardown for the message loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => {
                // SAFETY: live arguments, default dispatch.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    // ------------------------------------------------------------- consent

    /// A `ConsentPrompt` backed by a small design-system dialog: the viewer's
    /// ID, a countdown, and two buttons. It denies on its own once the budget
    /// (30 s, H-4) runs out, on Esc, and when it is closed.
    ///
    /// There is deliberately **no keyboard shortcut for Accept**: the dialog
    /// grabs the foreground, so an Enter meant for another window could
    /// otherwise hand over control of the PC.
    pub struct WindowConsent;

    impl ConsentPrompt for WindowConsent {
        fn ask(&self, viewer_id: &str, timeout: Duration) -> bool {
            ask_window(viewer_id, timeout)
        }
    }

    /// Consent dialog geometry, in device pixels.
    #[derive(Clone, Copy, Default, Debug)]
    struct ConsentLayout {
        w: i32,
        h: i32,
        header: R,
        mark: R,
        title: R,
        label: R,
        id: R,
        body: R,
        bar: R,
        countdown: R,
        btn_deny: R,
        btn_accept: R,
    }

    fn consent_layout(scale: f32) -> ConsentLayout {
        let p = |v: f32| (v * scale).round() as i32;
        let pad = p(24.0);
        let w = p(400.0);
        let inner = w - 2 * pad;
        let header_h = p(36.0);
        let mut l = ConsentLayout {
            w,
            ..Default::default()
        };
        l.header = R {
            x: 0,
            y: 0,
            w,
            h: header_h,
        };
        l.mark = R {
            x: pad,
            y: (header_h - p(10.0)) / 2,
            w: p(10.0),
            h: p(10.0),
        };
        l.title = R {
            x: pad + p(18.0),
            y: 0,
            w: inner - p(18.0),
            h: header_h,
        };
        l.label = R {
            x: pad,
            y: header_h + p(20.0),
            w: inner,
            h: p(16.0),
        };
        l.id = R {
            x: pad,
            y: l.label.bottom() + p(2.0),
            w: inner,
            h: p(52.0),
        };
        l.body = R {
            x: pad,
            y: l.id.bottom() + p(8.0),
            w: inner,
            h: p(36.0),
        };
        l.bar = R {
            x: pad,
            y: l.body.bottom() + p(12.0),
            w: inner,
            h: p(4.0).max(2),
        };
        l.countdown = R {
            x: pad,
            y: l.bar.bottom() + p(8.0),
            w: inner,
            h: p(16.0),
        };
        let btn_y = l.countdown.bottom() + p(20.0);
        let (aw, dw, bh, gap) = (p(104.0), p(96.0), p(32.0), p(8.0));
        l.btn_accept = R {
            x: w - pad - aw,
            y: btn_y,
            w: aw,
            h: bh,
        };
        l.btn_deny = R {
            x: l.btn_accept.x - gap - dw,
            y: btn_y,
            w: dw,
            h: bh,
        };
        l.h = btn_y + bh + pad;
        l
    }

    /// Which button is under `(x, y)`: [`ID_CONSENT_ACCEPT`], [`ID_CONSENT_DENY`]
    /// or 0.
    fn consent_hit(l: &ConsentLayout, x: i32, y: i32) -> usize {
        if l.btn_accept.contains(x, y) {
            ID_CONSENT_ACCEPT
        } else if l.btn_deny.contains(x, y) {
            ID_CONSENT_DENY
        } else {
            0
        }
    }

    /// State of the open consent dialog (lives on the session thread that asked).
    struct ConsentUi {
        scale: f32,
        pal: Pal,
        fonts: [HFONT; FONTS_N],
        viewer_id: String,
        deadline: Instant,
        total: Duration,
        hover: usize,
        pressed: usize,
        tracking: bool,
    }

    thread_local! {
        static CONSENT: RefCell<Option<ConsentUi>> = const { RefCell::new(None) };
    }

    impl ConsentUi {
        fn paint(&self, hdc: HDC, w: i32, h: i32) {
            let l = consent_layout(self.scale);
            let pal = self.pal;
            let one = ((self.scale).round() as i32).max(1);
            // SAFETY: compatible DC/bitmap created for this paint, freed below.
            let (mem, bmp) = unsafe {
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
                (mem, bmp)
            };
            // SAFETY: selecting our own bitmap into our own DC.
            let old_bmp = unsafe { SelectObject(mem, HGDIOBJ(bmp.0)) };

            fill(mem, R { x: 0, y: 0, w, h }, pal.bg);
            // Header: mark + title on the card colour, hairline under it.
            fill(mem, l.header, pal.card);
            fill(
                mem,
                R {
                    x: 0,
                    y: l.header.bottom() - one,
                    w,
                    h: one,
                },
                pal.card_ring,
            );
            fill(mem, l.mark, pal.fg);
            draw_text_fmt(
                mem,
                self.fonts[F_TITLE],
                pal.fg,
                l.title,
                "Access request",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text_fmt(
                mem,
                self.fonts[F_SMALL],
                pal.muted_fg,
                l.label,
                "Device ID requesting access",
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text_fmt(
                mem,
                self.fonts[F_STAT],
                pal.fg,
                l.id,
                &prompts::group_id(&self.viewer_id),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text_fmt(
                mem,
                self.fonts[F_SMALL],
                pal.muted_fg,
                l.body,
                "If accepted, this device can view the screen and control the keyboard and mouse of this PC.",
                DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
            );

            // Countdown: a track, the part of the budget that is left, a label.
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            fill(mem, l.bar, pal.muted);
            let frac = prompts::remaining_fraction(remaining, self.total);
            fill(
                mem,
                R {
                    w: (l.bar.w as f32 * frac).round() as i32,
                    ..l.bar
                },
                pal.primary,
            );
            draw_text_fmt(
                mem,
                self.fonts[F_SMALL],
                pal.muted_fg,
                l.countdown,
                &prompts::countdown_label(remaining),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            for (id, rect, label, kind) in [
                (ID_CONSENT_DENY, l.btn_deny, "Deny", BtnKind::Outline),
                (ID_CONSENT_ACCEPT, l.btn_accept, "Accept", BtnKind::Default),
            ] {
                paint_button(
                    mem,
                    pal,
                    self.scale,
                    self.fonts[F_LABEL],
                    rect,
                    label,
                    (kind, self.hover == id, self.pressed == id, false),
                );
            }
            // Outer 1px border around the borderless popup.
            frame(mem, R { x: 0, y: 0, w, h }, one, pal.card_ring);

            // SAFETY: copy to the window DC, then release what we created.
            unsafe {
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
            }
        }
    }

    /// Settle the dialog: record the answer and close it.
    fn consent_decide(hwnd: HWND, accepted: bool) {
        CONSENT_DECISION.store(if accepted { 1 } else { 2 }, Ordering::SeqCst);
        // SAFETY: live dialog window handle; ends its message loop.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    /// Answer the open consent dialog as if its button had been clicked.
    /// Returns false when no dialog is open. (Also the hook the tests use.)
    pub fn answer_consent(accept: bool) -> bool {
        let hwnd = find_own_window(CONSENT_CLASS);
        match hwnd {
            Ok(h) if !h.0.is_null() => {
                let id = if accept {
                    ID_CONSENT_ACCEPT
                } else {
                    ID_CONSENT_DENY
                };
                // SAFETY: live window handle; posting a message touches no memory.
                let _ = unsafe { PostMessageW(Some(h), WM_COMMAND, WPARAM(id), LPARAM(0)) };
                true
            }
            _ => false,
        }
    }

    fn ask_window(viewer_id: &str, timeout: Duration) -> bool {
        CONSENT_DECISION.store(0, Ordering::SeqCst);
        install_fonts();
        // SAFETY: the dialog is created, pumped and destroyed inside this
        // function on the calling thread.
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
                hIcon: app_icon(instance),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: pcwstr(&class_name),
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let title = wide("Access request");
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                pcwstr(&class_name),
                pcwstr(&title),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(instance),
                None,
            ) else {
                return false;
            };

            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let pal = if system_prefers_dark() {
                Pal::dark()
            } else {
                Pal::light()
            };
            CONSENT.with(|c| {
                *c.borrow_mut() = Some(ConsentUi {
                    scale,
                    pal,
                    fonts: make_fonts(scale),
                    viewer_id: viewer_id.to_owned(),
                    deadline: Instant::now() + timeout,
                    total: timeout,
                    hover: 0,
                    pressed: 0,
                    tracking: false,
                });
            });

            // Size it and centre it on the primary work area.
            let l = consent_layout(scale);
            let mut work = RECT::default();
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            let x = work.left + ((work.right - work.left) - l.w) / 2;
            let y = work.top + ((work.bottom - work.top) - l.h) / 2;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, l.w, l.h, SWP_NOACTIVATE);
            let _ = ShowWindow(hwnd, SW_SHOW);
            SetTimer(Some(hwnd), CONSENT_TIMER, 100, None);
            let _ = SetForegroundWindow(hwnd);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(ui) = CONSENT.with(|c| c.borrow_mut().take()) {
                delete_fonts(&ui.fonts);
            }
        }
        CONSENT_DECISION.load(Ordering::SeqCst) == 1
    }

    fn consent_invalidate(hwnd: HWND) {
        // SAFETY: live window handle; null rect = whole client area.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    unsafe extern "system" fn consent_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let point = || {
            (
                (lparam.0 & 0xFFFF) as i16 as i32,
                ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            )
        };
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: BeginPaint/EndPaint bracket this arm on a live hwnd.
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let mut rc = RECT::default();
                // SAFETY: live handle, live rect.
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                CONSENT.with(|c| {
                    if let Some(ui) = c.borrow().as_ref() {
                        ui.paint(hdc, rc.right.max(1), rc.bottom.max(1));
                    }
                });
                // SAFETY: matches BeginPaint above.
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let (sx, sy) = point();
                let mut pt = windows::Win32::Foundation::POINT { x: sx, y: sy };
                // SAFETY: live hwnd; POINT is a live local.
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                let header = CONSENT.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map(|u| consent_layout(u.scale).header)
                        .unwrap_or_default()
                });
                // The header drags the dialog; everything else is client area.
                LRESULT(if header.contains(pt.x, pt.y) {
                    HTCAPTION as isize
                } else {
                    HTCLIENT as isize
                })
            }
            WM_MOUSEMOVE => {
                let (x, y) = point();
                let changed = CONSENT.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(ui) = b.as_mut() else { return false };
                    let hit = consent_hit(&consent_layout(ui.scale), x, y);
                    let changed = hit != ui.hover;
                    ui.hover = hit;
                    if !ui.tracking {
                        ui.tracking = true;
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: live track struct for the call.
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                    }
                    changed
                });
                if changed {
                    consent_invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                CONSENT.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut() {
                        ui.tracking = false;
                        ui.hover = 0;
                        ui.pressed = 0;
                    }
                });
                consent_invalidate(hwnd);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let hovering = CONSENT.with(|c| c.borrow().as_ref().is_some_and(|u| u.hover != 0));
                if hovering && (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    // SAFETY: stock cursor handle.
                    unsafe {
                        SetCursor(LoadCursorW(None, IDC_HAND).ok());
                    }
                    LRESULT(1)
                } else {
                    // SAFETY: default handling with the original arguments.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point();
                CONSENT.with(|c| {
                    if let Some(ui) = c.borrow_mut().as_mut() {
                        ui.pressed = consent_hit(&consent_layout(ui.scale), x, y);
                    }
                });
                consent_invalidate(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = point();
                let clicked = CONSENT.with(|c| {
                    let mut b = c.borrow_mut();
                    let ui = b.as_mut()?;
                    let hit = consent_hit(&consent_layout(ui.scale), x, y);
                    let was = ui.pressed;
                    ui.pressed = 0;
                    (hit != 0 && hit == was).then_some(hit)
                });
                if let Some(id) = clicked {
                    // SAFETY: live window handle; handled by WM_COMMAND below.
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(id), LPARAM(0)) };
                } else {
                    consent_invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if wparam.0 == VK_ESCAPE.0 as usize {
                    consent_decide(hwnd, false);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                match wparam.0 & 0xFFFF {
                    ID_CONSENT_ACCEPT => consent_decide(hwnd, true),
                    ID_CONSENT_DENY => consent_decide(hwnd, false),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == CONSENT_TIMER {
                    let expired = CONSENT.with(|c| {
                        c.borrow()
                            .as_ref()
                            .is_none_or(|u| Instant::now() >= u.deadline)
                    });
                    if expired {
                        // H-4: a dialog nobody answers in time denies.
                        consent_decide(hwnd, false);
                    } else {
                        consent_invalidate(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                consent_decide(hwnd, false);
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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_consent_layout_fits_and_the_buttons_do_not_overlap() {
            for scale in [1.0_f32, 1.25, 1.5, 2.0] {
                let l = consent_layout(scale);
                let window = R {
                    x: 0,
                    y: 0,
                    w: l.w,
                    h: l.h,
                };
                for r in [
                    l.label,
                    l.id,
                    l.body,
                    l.bar,
                    l.countdown,
                    l.btn_deny,
                    l.btn_accept,
                ] {
                    assert!(r.x >= 0 && r.y >= 0, "{r:?}");
                    assert!(r.right() <= window.right() && r.bottom() <= window.bottom());
                }
                assert!(l.btn_deny.right() < l.btn_accept.x, "buttons are apart");
                assert!(l.countdown.bottom() <= l.btn_deny.y, "text above buttons");
                assert!(l.body.bottom() <= l.bar.y);
            }
        }

        #[test]
        fn clicks_land_on_the_right_button() {
            let l = consent_layout(1.0);
            let mid = |r: R| (r.x + r.w / 2, r.y + r.h / 2);
            let (ax, ay) = mid(l.btn_accept);
            let (dx, dy) = mid(l.btn_deny);
            assert_eq!(consent_hit(&l, ax, ay), ID_CONSENT_ACCEPT);
            assert_eq!(consent_hit(&l, dx, dy), ID_CONSENT_DENY);
            assert_eq!(consent_hit(&l, 1, 1), 0);
            assert_eq!(consent_hit(&l, l.id.x, l.id.y), 0);
        }
    }
}
