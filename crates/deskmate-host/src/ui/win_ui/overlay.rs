//! H-10 — the on-screen "remote control active" badge.
//!
//! A small red pill at the top centre of the primary screen, shown only while
//! a session is running. It is always on top, never takes focus and lets
//! clicks through, so it cannot get in the way of the person at the PC (or of
//! the person controlling it). The tray icon stays the primary indicator;
//! this is the one you cannot miss with the host window hidden.

use super::*;

use windows::Win32::UI::WindowsAndMessaging::{
    IsWindowVisible, LWA_ALPHA, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

const OVERLAY_CLASS: &str = "DeskmateControlBadge";
const LABEL: &str = "Remote control active";
/// 0–255: mostly opaque, so it reads on any wallpaper but is not a solid slab.
const ALPHA: u8 = 235;
/// Dot and text colours.
const RED: u32 = 0xDC2626;

struct BadgeUi {
    font: HFONT,
    scale: f32,
}

thread_local! {
    static BADGE: RefCell<Option<BadgeUi>> = const { RefCell::new(None) };
}

/// Size of the badge in physical pixels.
fn badge_size(scale: f32) -> (i32, i32) {
    (
        (220.0 * scale).round() as i32,
        (28.0 * scale).round() as i32,
    )
}

/// Top-left corner: horizontally centred on `work`, a little below its top.
fn badge_origin(work: R, w: i32, scale: f32) -> (i32, i32) {
    (
        work.x + (work.w - w) / 2,
        work.y + (6.0 * scale).round() as i32,
    )
}

fn find_badge() -> Option<HWND> {
    let class = wide(OVERLAY_CLASS);
    // SAFETY: live class string; a missing window is fine.
    match unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(pcwstr(&class), PCWSTR::null())
    } {
        Ok(h) if !h.0.is_null() => Some(h),
        _ => None,
    }
}

/// Show the badge while `busy`, hide (destroy) it otherwise. Cheap when
/// nothing changes; called on every status tick.
pub(super) fn sync(busy: bool) {
    let existing = find_badge();
    match (busy, existing) {
        (true, None) => show(),
        (false, Some(h)) => {
            // SAFETY: live window of this thread; triggers WM_DESTROY.
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        _ => {}
    }
}

fn show() {
    install_fonts();
    let class_name = wide(OVERLAY_CLASS);
    // SAFETY: the window and font are created here and released in WM_DESTROY
    // on this same (UI) thread.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let instance: HINSTANCE = module.into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(badge_wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: pcwstr(&class_name),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let title = wide("Remote control active");
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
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
            return;
        };
        let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        BADGE.with(|c| {
            *c.borrow_mut() = Some(BadgeUi {
                font: create_font("Inter SemiBold", 13.0, FW_NORMAL.0, scale),
                scale,
            });
        });
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), ALPHA, LWA_ALPHA);
        let (w, h) = badge_size(scale);
        let mut rc = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let work = R {
            x: rc.left,
            y: rc.top,
            w: rc.right - rc.left,
            h: rc.bottom - rc.top,
        };
        let (x, y) = badge_origin(work, w, scale);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

unsafe extern "system" fn badge_wndproc(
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
            BADGE.with(|c| {
                if let Some(b) = c.borrow().as_ref() {
                    let w = rc.right;
                    let h = rc.bottom;
                    let p = |v: f32| (v * b.scale).round() as i32;
                    fill(hdc, R { x: 0, y: 0, w, h }, hex(RED));
                    // A white dot, then the label.
                    let d = p(8.0);
                    fill(
                        hdc,
                        R {
                            x: p(12.0),
                            y: (h - d) / 2,
                            w: d,
                            h: d,
                        },
                        hex(0xFFFFFF),
                    );
                    draw_text_fmt(
                        hdc,
                        b.font,
                        hex(0xFFFFFF),
                        R {
                            x: p(28.0),
                            y: 0,
                            w: w - p(36.0),
                            h,
                        },
                        LABEL,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            });
            // SAFETY: matches BeginPaint above.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(b) = BADGE.with(|c| c.borrow_mut().take()) {
                // SAFETY: the font was created in `show` and is unused now.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(b.font.0));
                }
            }
            LRESULT(0)
        }
        // SAFETY: default handling with the original arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Is the badge on screen right now? (Test hook.)
pub fn overlay_visible() -> bool {
    // SAFETY: live window handle from FindWindowW.
    find_badge().is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_badge_sits_top_centre_of_the_work_area_at_any_scale() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let work = R {
                x: 0,
                y: 40,
                w: 1920,
                h: 1000,
            };
            let (w, h) = badge_size(scale);
            let (x, y) = badge_origin(work, w, scale);
            assert!((x * 2 + w - work.w).abs() <= 1, "centred at scale {scale}");
            assert!(y > work.y && y < work.y + h, "just under the top edge");
            assert!(h >= 28 && w > h * 5, "wide enough for the label");
        }
    }

    #[test]
    fn a_second_monitor_offset_is_respected() {
        let work = R {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let (w, _) = badge_size(1.0);
        let (x, _) = badge_origin(work, w, 1.0);
        assert!(x >= work.x && x + w <= work.x + work.w);
    }
}
