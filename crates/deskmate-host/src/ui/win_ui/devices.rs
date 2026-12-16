//! H-7 — the "Allowed devices" window: add and remove the viewer IDs that may
//! connect, without editing `allowed_ids.txt` by hand.
//!
//! The window is modeless and owned by the host window. Every change is
//! written to the file at once (the host re-reads it for each new session),
//! so there is no Save button to forget. The list logic lives in [`Editor`]
//! and is tested without a window.

use super::*;

use std::path::Path;
use std::sync::atomic::AtomicIsize;

use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, FindWindowW, GWLP_WNDPROC, GetParent, SetWindowLongPtrW, SetWindowTextW,
    WM_CHAR, WM_MOUSEWHEEL, WNDPROC,
};

use crate::allowlist::{Allowlist, EditError, normalize_input};

const DEVICES_CLASS: &str = "DeskmateDevicesWindow";
const ID_DEV_EDIT: usize = 401;
const ID_DEV_ADD: usize = 402;
const ID_DEV_DONE: usize = 403;
const ID_DEV_CLEAR: usize = 404;
/// Test hook: remove the device whose ID is in `wparam`.
const WM_DEV_REMOVE: u32 = WM_APP + 10;
/// `EM_LIMITTEXT`: a pasted `123 456 789` fits, a pasted essay does not.
const EM_LIMITTEXT: u32 = 0x00C5;

/// Rows of the allowed list that are visible at once (more scroll).
const LIST_ROWS: usize = 5;
/// "Recently seen" suggestions.
const RECENT_ROWS: usize = 3;
/// How many logbook IDs to read.
const RECENT_SCAN: usize = 30;

// ------------------------------------------------------------------ editor

/// What the window edits: the list, the logbook suggestions and the message
/// line. No window handles, so it is unit-testable.
struct Editor {
    path: PathBuf,
    list: Allowlist,
    /// Set when the file could not be read: every device is denied until the
    /// list is cleared. Editing is refused meanwhile, never guessed at.
    damaged: Option<String>,
    recent: Vec<String>,
    scroll: usize,
    /// `(text, is_error)`.
    msg: Option<(String, bool)>,
}

impl Editor {
    fn open(path: &Path, recent: Vec<String>) -> Editor {
        let (list, damaged) = match Allowlist::load_for_edit(path) {
            Ok(list) => (list, None),
            Err(e) => (Allowlist::Open, Some(e)),
        };
        Editor {
            path: path.to_owned(),
            list,
            damaged,
            recent,
            scroll: 0,
            msg: None,
        }
    }

    fn ids(&self) -> Vec<String> {
        self.list.ids()
    }

    /// The rows in view.
    fn visible_ids(&self) -> Vec<String> {
        self.ids()
            .into_iter()
            .skip(self.scroll)
            .take(LIST_ROWS)
            .collect()
    }

    fn max_scroll(&self) -> usize {
        self.ids().len().saturating_sub(LIST_ROWS)
    }

    fn scroll_by(&mut self, rows: isize) {
        let next = (self.scroll as isize + rows).clamp(0, self.max_scroll() as isize);
        self.scroll = next as usize;
    }

    /// Devices from the logbook that are not on the list yet.
    fn suggestions(&self) -> Vec<String> {
        let listed = self.ids();
        self.recent
            .iter()
            .filter(|id| !listed.contains(id))
            .take(RECENT_ROWS)
            .cloned()
            .collect()
    }

    fn say(&mut self, text: impl Into<String>, is_error: bool) {
        self.msg = Some((text.into(), is_error));
    }

    /// Store `next` on disk; keep it only if that worked.
    fn commit(&mut self, next: Allowlist, done: String) -> bool {
        match next.save(&self.path) {
            Ok(()) => {
                self.list = next;
                self.scroll = self.scroll.min(self.max_scroll());
                self.say(done, false);
                true
            }
            Err(e) => {
                log::warn!("allowlist not saved: {e}");
                self.say(format!("Could not save the list: {e}"), true);
                false
            }
        }
    }

    fn add(&mut self, text: &str) -> bool {
        if self.damaged.is_some() {
            self.say("Clear the damaged list before adding devices.", true);
            return false;
        }
        match self.list.with_added(text) {
            Ok(next) => {
                let id = normalize_input(text);
                let first = self.list.ids().is_empty();
                let done = if first {
                    format!(
                        "Added {}. Only listed devices can connect now.",
                        prompts::group_id(&id)
                    )
                } else {
                    format!("Added {}.", prompts::group_id(&id))
                };
                self.commit(next, done)
            }
            Err(EditError::Invalid) => {
                self.say("Enter a 9-digit device ID.", true);
                false
            }
            Err(EditError::AlreadyListed) => {
                self.say("That device is already on the list.", true);
                false
            }
        }
    }

    fn remove(&mut self, id: &str) -> bool {
        if self.damaged.is_some() || !self.ids().iter().any(|i| i == id) {
            return false;
        }
        let next = self.list.with_removed(id);
        let done = if matches!(next, Allowlist::Open) {
            format!(
                "Removed {}. No devices listed: any device with the password can connect.",
                prompts::group_id(id)
            )
        } else {
            format!("Removed {}.", prompts::group_id(id))
        };
        self.commit(next, done)
    }

    fn add_suggestion(&mut self, index: usize) -> bool {
        match self.suggestions().get(index).cloned() {
            Some(id) => self.add(&id),
            None => false,
        }
    }

    /// Start over after a damaged file.
    fn clear(&mut self) -> bool {
        if self.commit(Allowlist::Open, "List cleared.".to_owned()) {
            self.damaged = None;
            true
        } else {
            false
        }
    }
}

// ------------------------------------------------------------------ layout

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Hit {
    #[default]
    None,
    Add,
    Done,
    Clear,
    /// Index into the visible rows of the allowed list.
    Remove(usize),
    /// Index into the suggestions.
    AddRecent(usize),
}

#[derive(Default, Clone, Debug)]
struct DevLayout {
    w: i32,
    h: i32,
    header: R,
    mark: R,
    title: R,
    desc: R,
    list: R,
    row_h: i32,
    btn_w: i32,
    btn_h: i32,
    input: R,
    edit: R,
    btn_add: R,
    msg: R,
    recent_label: R,
    recents: R,
    footer_y: i32,
    btn_done: R,
    btn_clear: R,
}

fn dev_layout(scale: f32) -> DevLayout {
    let p = |v: f32| (v * scale).round() as i32;
    let pad = p(20.0);
    let w = p(420.0);
    let inner = w - 2 * pad;
    let header_h = p(36.0);
    let mut l = DevLayout {
        w,
        row_h: p(32.0),
        btn_w: p(72.0),
        btn_h: p(24.0),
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
    l.desc = R {
        x: pad,
        y: header_h + p(14.0),
        w: inner,
        h: p(34.0),
    };
    l.list = R {
        x: pad,
        y: l.desc.bottom() + p(10.0),
        w: inner,
        h: l.row_h * LIST_ROWS as i32,
    };
    let add_y = l.list.bottom() + p(14.0);
    l.btn_add = R {
        x: pad + inner - l.btn_w,
        y: add_y,
        w: l.btn_w,
        h: p(32.0),
    };
    l.input = R {
        x: pad,
        y: add_y,
        w: inner - l.btn_w - p(8.0),
        h: p(32.0),
    };
    l.edit = R {
        x: l.input.x + p(8.0),
        y: l.input.y + p(8.0),
        w: l.input.w - p(16.0),
        h: p(16.0),
    };
    l.msg = R {
        x: pad,
        y: l.input.bottom() + p(6.0),
        w: inner,
        h: p(16.0),
    };
    l.recent_label = R {
        x: pad,
        y: l.msg.bottom() + p(10.0),
        w: inner,
        h: p(16.0),
    };
    l.recents = R {
        x: pad,
        y: l.recent_label.bottom() + p(4.0),
        w: inner,
        h: l.row_h * RECENT_ROWS as i32,
    };
    l.footer_y = l.recents.bottom() + p(16.0);
    let btn_y = l.footer_y + p(12.0);
    l.btn_done = R {
        x: pad + inner - p(88.0),
        y: btn_y,
        w: p(88.0),
        h: p(32.0),
    };
    l.btn_clear = R {
        x: pad,
        y: btn_y,
        w: p(104.0),
        h: p(32.0),
    };
    l.h = l.btn_done.bottom() + p(16.0);
    l
}

/// The row `i` of the list or of the suggestions.
fn row_rect(region: R, row_h: i32, i: usize) -> R {
    R {
        x: region.x,
        y: region.y + row_h * i as i32,
        w: region.w,
        h: row_h,
    }
}

/// The small button at the right end of a row.
fn row_button(l: &DevLayout, row: R, scale: f32) -> R {
    let inset = (8.0 * scale).round() as i32;
    R {
        x: row.right() - inset - l.btn_w,
        y: row.y + (row.h - l.btn_h) / 2,
        w: l.btn_w,
        h: l.btn_h,
    }
}

fn dev_hit(l: &DevLayout, ed: &Editor, scale: f32, x: i32, y: i32) -> Hit {
    if l.btn_add.contains(x, y) {
        return Hit::Add;
    }
    if l.btn_done.contains(x, y) {
        return Hit::Done;
    }
    if ed.damaged.is_some() && l.btn_clear.contains(x, y) {
        return Hit::Clear;
    }
    for i in 0..ed.visible_ids().len() {
        if row_button(l, row_rect(l.list, l.row_h, i), scale).contains(x, y) {
            return Hit::Remove(i);
        }
    }
    for i in 0..ed.suggestions().len() {
        if row_button(l, row_rect(l.recents, l.row_h, i), scale).contains(x, y) {
            return Hit::AddRecent(i);
        }
    }
    Hit::None
}

// ------------------------------------------------------------------- state

struct DevUi {
    scale: f32,
    pal: Pal,
    fonts: [HFONT; FONTS_N],
    edit: HWND,
    edit_brush: HBRUSH,
    ed: Editor,
    hover: Hit,
    pressed: Hit,
    tracking: bool,
}

thread_local! {
    static DEVICES: RefCell<Option<DevUi>> = const { RefCell::new(None) };
}

/// The EDIT control's original window procedure (we only add Enter / Esc).
static EDIT_PREV: AtomicIsize = AtomicIsize::new(0);

impl DevUi {
    fn paint(&self, hdc: HDC, w: i32, h: i32) {
        let l = dev_layout(self.scale);
        let pal = self.pal;
        let one = (self.scale.round() as i32).max(1);
        let p = |v: f32| (v * self.scale).round() as i32;
        // SAFETY: compatible DC/bitmap created for this paint, freed below.
        let (mem, bmp) = unsafe {
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
            (mem, bmp)
        };
        // SAFETY: selecting our own bitmap into our own DC.
        let old_bmp = unsafe { SelectObject(mem, HGDIOBJ(bmp.0)) };
        let flags_line = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;

        fill(mem, R { x: 0, y: 0, w, h }, pal.bg);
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
            "Allowed devices",
            flags_line,
        );

        // What the list means right now.
        let (desc, desc_color) = if let Some(err) = &self.ed.damaged {
            (
                format!(
                    "The allowlist file is damaged ({err}), so every device is denied. \
                     Clear the list to start again."
                ),
                pal.destructive,
            )
        } else if self.ed.ids().is_empty() {
            (
                "Any device with the password can connect. Add a device below to allow \
                 only the devices you list."
                    .to_owned(),
                pal.muted_fg,
            )
        } else {
            (
                "Only the devices below can connect. Changes apply to new connections.".to_owned(),
                pal.muted_fg,
            )
        };
        draw_text_fmt(
            mem,
            self.fonts[F_SMALL],
            desc_color,
            l.desc,
            &desc,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );

        // The allowed list.
        fill(mem, l.list, pal.card);
        frame(mem, l.list, one, pal.card_ring);
        let visible = self.ed.visible_ids();
        if visible.is_empty() {
            let r = R {
                x: l.list.x + p(12.0),
                y: l.list.y,
                w: l.list.w - p(24.0),
                h: l.row_h,
            };
            draw_text_fmt(
                mem,
                self.fonts[F_SMALL],
                pal.muted_fg,
                r,
                "No devices listed.",
                flags_line,
            );
        }
        for (i, id) in visible.iter().enumerate() {
            let row = row_rect(l.list, l.row_h, i);
            if i > 0 {
                fill(
                    mem,
                    R {
                        x: row.x + one,
                        y: row.y,
                        w: row.w - 2 * one,
                        h: one,
                    },
                    pal.card_ring,
                );
            }
            draw_text_fmt(
                mem,
                self.fonts[F_MONO],
                pal.fg,
                R {
                    x: row.x + p(12.0),
                    y: row.y,
                    w: row.w - p(12.0) - l.btn_w - p(16.0),
                    h: row.h,
                },
                &prompts::group_id(id),
                flags_line,
            );
            paint_button(
                mem,
                pal,
                self.scale,
                self.fonts[F_LABEL],
                row_button(&l, row, self.scale),
                "Remove",
                (
                    BtnKind::Outline,
                    self.hover == Hit::Remove(i),
                    self.pressed == Hit::Remove(i),
                    self.ed.damaged.is_some(),
                ),
            );
        }
        let total = self.ed.ids().len();
        if total > LIST_ROWS {
            // A thin scroll thumb on the right edge.
            let thumb_h = (l.list.h * LIST_ROWS as i32 / total as i32).max(p(12.0));
            let travel = l.list.h - thumb_h;
            let y = l.list.y + travel * self.ed.scroll as i32 / self.ed.max_scroll().max(1) as i32;
            fill(
                mem,
                R {
                    x: l.list.right() - p(4.0),
                    y,
                    w: p(3.0),
                    h: thumb_h,
                },
                pal.border,
            );
        }

        // The input: the EDIT child sits inside this frame.
        fill(mem, l.input, pal.field_bg);
        // SAFETY: GetFocus has no preconditions.
        let focused = unsafe { GetFocus() } == self.edit;
        frame(
            mem,
            l.input,
            one,
            if focused { pal.ring } else { pal.input },
        );
        paint_button(
            mem,
            pal,
            self.scale,
            self.fonts[F_LABEL],
            l.btn_add,
            "Add",
            (
                BtnKind::Default,
                self.hover == Hit::Add,
                self.pressed == Hit::Add,
                self.ed.damaged.is_some(),
            ),
        );
        if let Some((text, is_error)) = &self.ed.msg {
            draw_text_fmt(
                mem,
                self.fonts[F_SMALL],
                if *is_error {
                    pal.destructive
                } else {
                    pal.muted_fg
                },
                l.msg,
                text,
                flags_line,
            );
        }

        // Devices that tried to connect recently.
        draw_text_fmt(
            mem,
            self.fonts[F_LABEL],
            pal.fg,
            l.recent_label,
            "Recently seen",
            flags_line,
        );
        fill(mem, l.recents, pal.card);
        frame(mem, l.recents, one, pal.card_ring);
        let suggestions = self.ed.suggestions();
        if suggestions.is_empty() {
            let r = R {
                x: l.recents.x + p(12.0),
                y: l.recents.y,
                w: l.recents.w - p(24.0),
                h: l.row_h,
            };
            draw_text_fmt(
                mem,
                self.fonts[F_SMALL],
                pal.muted_fg,
                r,
                "No other devices have connected yet.",
                flags_line,
            );
        }
        for (i, id) in suggestions.iter().enumerate() {
            let row = row_rect(l.recents, l.row_h, i);
            if i > 0 {
                fill(
                    mem,
                    R {
                        x: row.x + one,
                        y: row.y,
                        w: row.w - 2 * one,
                        h: one,
                    },
                    pal.card_ring,
                );
            }
            draw_text_fmt(
                mem,
                self.fonts[F_MONO],
                pal.fg,
                R {
                    x: row.x + p(12.0),
                    y: row.y,
                    w: row.w - p(12.0) - l.btn_w - p(16.0),
                    h: row.h,
                },
                &prompts::group_id(id),
                flags_line,
            );
            paint_button(
                mem,
                pal,
                self.scale,
                self.fonts[F_LABEL],
                row_button(&l, row, self.scale),
                "Add",
                (
                    BtnKind::Outline,
                    self.hover == Hit::AddRecent(i),
                    self.pressed == Hit::AddRecent(i),
                    self.ed.damaged.is_some(),
                ),
            );
        }

        // Footer.
        fill(
            mem,
            R {
                x: 0,
                y: l.footer_y,
                w,
                h: one,
            },
            pal.card_ring,
        );
        if self.ed.damaged.is_some() {
            paint_button(
                mem,
                pal,
                self.scale,
                self.fonts[F_LABEL],
                l.btn_clear,
                "Clear list",
                (
                    BtnKind::Destructive,
                    self.hover == Hit::Clear,
                    self.pressed == Hit::Clear,
                    false,
                ),
            );
        }
        paint_button(
            mem,
            pal,
            self.scale,
            self.fonts[F_LABEL],
            l.btn_done,
            "Done",
            (
                BtnKind::Default,
                self.hover == Hit::Done,
                self.pressed == Hit::Done,
                false,
            ),
        );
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

// ---------------------------------------------------------------- the window

/// Open the window (or bring the open one to the front).
pub(super) fn open(owner: HWND) {
    let Some(host) = HOST.get() else { return };
    let Some(path) = host.allowlist_path() else {
        log::warn!("this host has no allowlist file; the editor is unavailable");
        return;
    };
    let class_name = wide(DEVICES_CLASS);
    // SAFETY: live class string; a missing window is fine.
    if let Ok(existing) = unsafe { FindWindowW(pcwstr(&class_name), PCWSTR::null()) }
        && !existing.0.is_null()
    {
        // SAFETY: live window handle.
        unsafe {
            let _ = ShowWindow(existing, SW_SHOW);
            let _ = SetForegroundWindow(existing);
        }
        return;
    }
    install_fonts();
    let editor = Editor::open(&path, host.recent_viewer_ids(RECENT_SCAN));
    // SAFETY: the window, its EDIT child and the fonts are created here and
    // released in WM_DESTROY on this same (UI) thread.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let instance: HINSTANCE = module.into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dev_wndproc),
            hInstance: instance,
            hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: pcwstr(&class_name),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let title = wide("Allowed devices");
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            pcwstr(&class_name),
            pcwstr(&title),
            WS_POPUP,
            0,
            0,
            10,
            10,
            Some(owner),
            None,
            Some(instance),
            None,
        ) else {
            return;
        };
        let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let pal = if system_prefers_dark() {
            Pal::dark()
        } else {
            Pal::light()
        };
        let fonts = make_fonts(scale);
        let l = dev_layout(scale);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("EDIT"),
            PCWSTR::null(),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32),
            l.edit.x,
            l.edit.y,
            l.edit.w,
            l.edit.h,
            Some(hwnd),
            Some(HMENU(ID_DEV_EDIT as *mut c_void)),
            None,
            None,
        );
        let Ok(edit) = edit else {
            let _ = DestroyWindow(hwnd);
            delete_fonts(&fonts);
            return;
        };
        SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(fonts[F_BODY].0 as usize)),
            Some(LPARAM(1)),
        );
        SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(15)), Some(LPARAM(0)));
        let cue = wide("Device ID, e.g. 123 456 789");
        SendMessageW(
            edit,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(cue.as_ptr() as isize)),
        );
        let prev = SetWindowLongPtrW(edit, GWLP_WNDPROC, dev_edit_proc as *const () as isize);
        EDIT_PREV.store(prev, Ordering::SeqCst);

        DEVICES.with(|c| {
            *c.borrow_mut() = Some(DevUi {
                scale,
                pal,
                fonts,
                edit,
                edit_brush: CreateSolidBrush(pal.field_bg),
                ed: editor,
                hover: Hit::None,
                pressed: Hit::None,
                tracking: false,
            });
        });

        // Centre it over the owner window.
        let mut owner_rc = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(owner, &mut owner_rc);
        let x = owner_rc.left + ((owner_rc.right - owner_rc.left) - l.w) / 2;
        let y = (owner_rc.top + ((owner_rc.bottom - owner_rc.top) - l.h) / 2).max(0);
        let _ = SetWindowPos(hwnd, None, x, y, l.w, l.h, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
    }
}

fn dev_invalidate(hwnd: HWND) {
    // SAFETY: live window handle; null rect = whole client area.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn edit_text(edit: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: live EDIT handle and a live buffer.
    let n = unsafe { GetWindowTextW(edit, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn set_edit_text(edit: HWND, text: &str) {
    let w = wide(text);
    // SAFETY: live EDIT handle; NUL-terminated buffer.
    unsafe {
        let _ = SetWindowTextW(edit, pcwstr(&w));
    }
}

/// "Add" with whatever is in the input box.
fn add_typed(hwnd: HWND) {
    // Never call into the EDIT while the state is borrowed: clearing it sends
    // EN_CHANGE straight back to this window.
    let Some((edit, text)) =
        DEVICES.with(|c| c.borrow().as_ref().map(|u| (u.edit, edit_text(u.edit))))
    else {
        return;
    };
    let added = DEVICES.with(|c| c.borrow_mut().as_mut().map(|u| u.ed.add(&text)));
    if added == Some(true) {
        set_edit_text(edit, "");
    }
    dev_invalidate(hwnd);
}

fn dev_activate(hwnd: HWND, hit: Hit) {
    match hit {
        Hit::None => {}
        Hit::Add => add_typed(hwnd),
        Hit::Done => {
            // SAFETY: live window handle.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        Hit::Clear => {
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut() {
                    ui.ed.clear();
                }
            });
            dev_invalidate(hwnd);
        }
        Hit::Remove(i) => {
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut()
                    && let Some(id) = ui.ed.visible_ids().get(i).cloned()
                {
                    ui.ed.remove(&id);
                }
            });
            dev_invalidate(hwnd);
        }
        Hit::AddRecent(i) => {
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut() {
                    ui.ed.add_suggestion(i);
                }
            });
            dev_invalidate(hwnd);
        }
    }
}

/// Enter adds, Esc closes; everything else is the stock EDIT.
unsafe extern "system" fn dev_edit_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: GetParent on a live child window.
    let parent = unsafe { GetParent(hwnd) }.unwrap_or_default();
    match msg {
        WM_KEYDOWN if wparam.0 == VK_RETURN.0 as usize => {
            // SAFETY: posting a message touches no memory.
            let _ =
                unsafe { PostMessageW(Some(parent), WM_COMMAND, WPARAM(ID_DEV_ADD), LPARAM(0)) };
            return LRESULT(0);
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            // SAFETY: posting a message touches no memory.
            let _ = unsafe { PostMessageW(Some(parent), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            return LRESULT(0);
        }
        // The matching WM_CHARs would beep.
        WM_CHAR if wparam.0 == 0x0D || wparam.0 == 0x1B => return LRESULT(0),
        _ => {}
    }
    // SAFETY: the stored value is the EDIT's original procedure, returned by
    // SetWindowLongPtrW in `open`.
    unsafe {
        let prev = std::mem::transmute::<isize, WNDPROC>(EDIT_PREV.load(Ordering::SeqCst));
        CallWindowProcW(prev, hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn dev_wndproc(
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
    let hit_at = |x: i32, y: i32| {
        DEVICES.with(|c| {
            c.borrow()
                .as_ref()
                .map(|u| dev_hit(&dev_layout(u.scale), &u.ed, u.scale, x, y))
                .unwrap_or_default()
        })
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
            DEVICES.with(|c| {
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
            let header = DEVICES.with(|c| {
                c.borrow()
                    .as_ref()
                    .map(|u| dev_layout(u.scale).header)
                    .unwrap_or_default()
            });
            // The header drags the window; the rest is client area.
            LRESULT(if header.contains(pt.x, pt.y) {
                HTCAPTION as isize
            } else {
                HTCLIENT as isize
            })
        }
        WM_MOUSEMOVE => {
            let (x, y) = point();
            let hit = hit_at(x, y);
            let changed = DEVICES.with(|c| {
                let mut b = c.borrow_mut();
                let Some(ui) = b.as_mut() else { return false };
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
                dev_invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut() {
                    ui.tracking = false;
                    ui.hover = Hit::None;
                    ui.pressed = Hit::None;
                }
            });
            dev_invalidate(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hovering =
                DEVICES.with(|c| c.borrow().as_ref().is_some_and(|u| u.hover != Hit::None));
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
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut() {
                    ui.ed.scroll_by(if delta > 0 { -1 } else { 1 });
                }
            });
            dev_invalidate(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point();
            let hit = hit_at(x, y);
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut() {
                    ui.pressed = hit;
                }
            });
            dev_invalidate(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            let hit = hit_at(x, y);
            let clicked = DEVICES.with(|c| {
                let mut b = c.borrow_mut();
                let ui = b.as_mut()?;
                let was = ui.pressed;
                ui.pressed = Hit::None;
                (hit != Hit::None && hit == was).then_some(hit)
            });
            match clicked {
                Some(hit) => dev_activate(hwnd, hit),
                None => dev_invalidate(hwnd),
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_DEV_ADD => dev_activate(hwnd, Hit::Add),
                ID_DEV_DONE => dev_activate(hwnd, Hit::Done),
                ID_DEV_CLEAR => dev_activate(hwnd, Hit::Clear),
                ID_DEV_EDIT if code == EN_CHANGE => {
                    // Typing clears an old error.
                    let had_error = DEVICES.with(|c| {
                        let mut b = c.borrow_mut();
                        let Some(ui) = b.as_mut() else { return false };
                        let is_err = ui.ed.msg.as_ref().is_some_and(|m| m.1);
                        if is_err {
                            ui.ed.msg = None;
                        }
                        is_err
                    });
                    if had_error {
                        dev_invalidate(hwnd);
                    }
                }
                ID_DEV_EDIT if code == EN_SETFOCUS || code == EN_KILLFOCUS => {
                    dev_invalidate(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DEV_REMOVE => {
            let id = format!("{:09}", wparam.0);
            DEVICES.with(|c| {
                if let Some(ui) = c.borrow_mut().as_mut() {
                    ui.ed.remove(&id);
                }
            });
            dev_invalidate(hwnd);
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let brush = DEVICES.with(|c| {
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
        WM_CLOSE => {
            // SAFETY: live window handle.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // Modeless: the host window's loop keeps running.
            if let Some(ui) = DEVICES.with(|c| c.borrow_mut().take()) {
                delete_fonts(&ui.fonts);
                // SAFETY: the brush was created in `open` and is unused now.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(ui.edit_brush.0));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ------------------------------------------------------------- test hooks

fn find_devices_window() -> Option<HWND> {
    let class = wide(DEVICES_CLASS);
    // SAFETY: live class string; a missing window is fine.
    match unsafe { FindWindowW(pcwstr(&class), PCWSTR::null()) } {
        Ok(h) if !h.0.is_null() => Some(h),
        _ => None,
    }
}

/// Is the "Allowed devices" window open?
pub fn devices_window_open() -> bool {
    find_devices_window().is_some()
}

/// Type `text` into the window's input and press Add, as a user would.
pub fn devices_add(text: &str) -> bool {
    let Some(hwnd) = find_devices_window() else {
        return false;
    };
    // SAFETY: live window handle; the EDIT is its child with a fixed ID.
    unsafe {
        let Ok(edit) =
            windows::Win32::UI::WindowsAndMessaging::GetDlgItem(Some(hwnd), ID_DEV_EDIT as i32)
        else {
            return false;
        };
        set_edit_text(edit, text);
        PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_DEV_ADD), LPARAM(0)).is_ok()
    }
}

/// Remove the device with this ID, as a click on its Remove button would.
pub fn devices_remove(id: &str) -> bool {
    let (Some(hwnd), Ok(n)) = (find_devices_window(), id.parse::<usize>()) else {
        return false;
    };
    // SAFETY: live window handle; posting a message touches no memory.
    unsafe { PostMessageW(Some(hwnd), WM_DEV_REMOVE, WPARAM(n), LPARAM(0)).is_ok() }
}

/// Close the window, as Done would.
pub fn devices_close() -> bool {
    let Some(hwnd) = find_devices_window() else {
        return false;
    };
    // SAFETY: live window handle; posting a message touches no memory.
    unsafe { PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_DEV_DONE), LPARAM(0)).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deskmate-dev-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(crate::allowlist::FILE_NAME)
    }

    #[test]
    fn adding_and_removing_writes_the_file_at_once() {
        let path = temp_path("rw");
        let mut ed = Editor::open(&path, vec![]);
        assert!(ed.add("111 111 111"));
        assert!(ed.add("222222222"));
        assert_eq!(Allowlist::load(&path).ids(), ["111111111", "222222222"]);
        assert!(ed.remove("111111111"));
        assert_eq!(Allowlist::load(&path).ids(), ["222222222"]);
        assert!(ed.remove("222222222"));
        assert!(!path.exists(), "an empty list is an open list: no file");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn bad_input_is_explained_and_changes_nothing() {
        let path = temp_path("bad");
        let mut ed = Editor::open(&path, vec![]);
        assert!(!ed.add("12345"));
        assert_eq!(ed.msg.as_ref().unwrap().0, "Enter a 9-digit device ID.");
        assert!(ed.add("123456789"));
        assert!(!ed.add("123 456 789"));
        assert_eq!(
            ed.msg.as_ref().unwrap().0,
            "That device is already on the list."
        );
        assert_eq!(ed.ids(), ["123456789"]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn suggestions_skip_listed_devices_and_are_capped() {
        let path = temp_path("sug");
        let recent: Vec<String> = (1..=6)
            .map(|n| format!("{n}{n}{n}{n}{n}{n}{n}{n}{n}"))
            .collect();
        let mut ed = Editor::open(&path, recent);
        assert_eq!(ed.suggestions().len(), RECENT_ROWS);
        assert!(ed.add_suggestion(0));
        assert_eq!(ed.ids(), ["111111111"]);
        assert!(!ed.suggestions().contains(&"111111111".to_owned()));
        assert_eq!(ed.suggestions()[0], "222222222");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_damaged_file_blocks_edits_until_it_is_cleared() {
        let path = temp_path("dmg");
        std::fs::write(&path, "123456789\noops\n").unwrap();
        let mut ed = Editor::open(&path, vec![]);
        assert!(ed.damaged.is_some());
        assert!(!ed.add("111111111"), "never overwrite what we cannot read");
        assert!(ed.clear());
        assert!(ed.damaged.is_none());
        assert!(ed.add("111111111"));
        assert_eq!(Allowlist::load(&path).ids(), ["111111111"]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn scrolling_stays_inside_the_list() {
        let path = temp_path("scr");
        let mut ed = Editor::open(&path, vec![]);
        for n in 1..=8 {
            assert!(ed.add(&format!("{n}{n}{n}{n}{n}{n}{n}{n}{n}")));
        }
        assert_eq!(ed.visible_ids().len(), LIST_ROWS);
        ed.scroll_by(10);
        assert_eq!(ed.scroll, 3);
        assert_eq!(ed.visible_ids().first().unwrap(), "444444444");
        ed.scroll_by(-10);
        assert_eq!(ed.scroll, 0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_layout_fits_and_nothing_overlaps() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let l = dev_layout(scale);
            let window = R {
                x: 0,
                y: 0,
                w: l.w,
                h: l.h,
            };
            for r in [
                l.desc,
                l.list,
                l.input,
                l.edit,
                l.btn_add,
                l.msg,
                l.recent_label,
                l.recents,
                l.btn_done,
                l.btn_clear,
            ] {
                assert!(r.x >= 0 && r.y >= 0, "{r:?}");
                assert!(r.right() <= window.right() && r.bottom() <= window.bottom());
            }
            assert!(l.input.right() < l.btn_add.x, "input and Add are apart");
            assert!(l.desc.bottom() <= l.list.y);
            assert!(l.list.bottom() <= l.input.y);
            assert!(l.msg.bottom() <= l.recent_label.y);
            assert!(l.recents.bottom() <= l.footer_y);
            assert!(l.btn_clear.right() < l.btn_done.x);
        }
    }

    #[test]
    fn clicks_land_on_the_right_button() {
        let path = temp_path("hit");
        let mut ed = Editor::open(&path, vec!["333333333".to_owned()]);
        assert!(ed.add("111111111"));
        assert!(ed.add("222222222"));
        let scale = 1.0;
        let l = dev_layout(scale);
        let mid = |r: R| (r.x + r.w / 2, r.y + r.h / 2);
        let (x, y) = mid(l.btn_add);
        assert_eq!(dev_hit(&l, &ed, scale, x, y), Hit::Add);
        let (x, y) = mid(l.btn_done);
        assert_eq!(dev_hit(&l, &ed, scale, x, y), Hit::Done);
        let (x, y) = mid(row_button(&l, row_rect(l.list, l.row_h, 1), scale));
        assert_eq!(dev_hit(&l, &ed, scale, x, y), Hit::Remove(1));
        // Row 2 of the list is empty: no button there.
        let (x, y) = mid(row_button(&l, row_rect(l.list, l.row_h, 2), scale));
        assert_eq!(dev_hit(&l, &ed, scale, x, y), Hit::None);
        let (x, y) = mid(row_button(&l, row_rect(l.recents, l.row_h, 0), scale));
        assert_eq!(dev_hit(&l, &ed, scale, x, y), Hit::AddRecent(0));
        // "Clear list" only answers while the file is damaged.
        let (x, y) = mid(l.btn_clear);
        assert_eq!(dev_hit(&l, &ed, scale, x, y), Hit::None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
