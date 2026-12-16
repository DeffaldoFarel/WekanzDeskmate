//! Windows input injection: `InjectedEvent` → `SendInput` (F1-11).
//!
//! The pure builders ([`key_input`], [`mouse_input`], [`text_inputs`]) are
//! separate from the call so the `INPUT` layout can be checked headless; the
//! actual injection only happens when the host has an interactive desktop.
//!
//! Absolute mouse moves use the protocol's already-normalised `0..=65535`
//! coordinates with `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE` over the primary
//! screen, or converted to the virtual desktop (`MOUSEEVENTF_VIRTUALDESK`) when
//! the viewer watches another display (ADR-0007). Relative moves are kept on the
//! watched display: a pointer outside the picture is lost for the viewer. Keys are sent as **scan codes** (`KEYEVENTF_SCANCODE`), never as
//! virtual keys, so they arrive the same as a physical keyboard (games and
//! DirectInput apps need that). Text uses `KEYEVENTF_UNICODE`, one down/up pair
//! per UTF-16 code unit.

use windows::Win32::Foundation::GetLastError;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
};

use super::{InjectedEvent, InputError, InputSink, button_bit};
use crate::display::{DpiGuard, Rect, desktop_area, primary_area};

/// `XBUTTON1` / `XBUTTON2` values for `MOUSEEVENTF_XDOWN` / `XUP`.
const XBUTTON1: u32 = 0x0001;
const XBUTTON2: u32 = 0x0002;

/// Primary-screen size in pixels (`SM_CXSCREEN`, `SM_CYSCREEN`).
pub fn screen_size() -> (i32, i32) {
    // SAFETY: `GetSystemMetrics` takes an index constant and returns an int;
    // no pointers, no state.
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// A `KEYBDINPUT` for one scan-coded key transition.
pub fn key_input(scancode: u8, extended: bool, down: bool) -> INPUT {
    let mut flags: KEYBD_EVENT_FLAGS = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: u16::from(scancode),
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse_input_raw(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Build the `INPUT` for a mouse event, if the event is a mouse event.
///
/// A wheel event with both deltas can produce two `INPUT`s, so the return is a
/// small vector (empty for non-mouse events).
pub fn mouse_inputs(event: &InjectedEvent) -> Vec<INPUT> {
    match event {
        InjectedEvent::MouseMoveAbs { x, y } => {
            vec![mouse_input_raw(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                i32::from(*x),
                i32::from(*y),
                0,
            )]
        }
        InjectedEvent::MouseMoveRel { dx, dy } => {
            vec![mouse_input_raw(MOUSEEVENTF_MOVE, *dx, *dy, 0)]
        }
        InjectedEvent::MouseButton { button, down } => {
            let (flags, data) = match (*button, *down) {
                (b, true) if b == button_bit::LEFT => (MOUSEEVENTF_LEFTDOWN, 0),
                (b, false) if b == button_bit::LEFT => (MOUSEEVENTF_LEFTUP, 0),
                (b, true) if b == button_bit::RIGHT => (MOUSEEVENTF_RIGHTDOWN, 0),
                (b, false) if b == button_bit::RIGHT => (MOUSEEVENTF_RIGHTUP, 0),
                (b, true) if b == button_bit::MIDDLE => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (b, false) if b == button_bit::MIDDLE => (MOUSEEVENTF_MIDDLEUP, 0),
                (b, true) if b == button_bit::X1 => (MOUSEEVENTF_XDOWN, XBUTTON1),
                (b, false) if b == button_bit::X1 => (MOUSEEVENTF_XUP, XBUTTON1),
                (b, true) if b == button_bit::X2 => (MOUSEEVENTF_XDOWN, XBUTTON2),
                (b, false) if b == button_bit::X2 => (MOUSEEVENTF_XUP, XBUTTON2),
                _ => return Vec::new(),
            };
            vec![mouse_input_raw(flags, 0, 0, data)]
        }
        InjectedEvent::MouseWheel {
            vertical,
            horizontal,
        } => {
            let mut out = Vec::new();
            if *vertical != 0 {
                // `mouseData` is a DWORD carrying a signed wheel delta.
                out.push(mouse_input_raw(MOUSEEVENTF_WHEEL, 0, 0, *vertical as u32));
            }
            if *horizontal != 0 {
                out.push(mouse_input_raw(
                    MOUSEEVENTF_HWHEEL,
                    0,
                    0,
                    *horizontal as u32,
                ));
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Move the pointer to a pixel anywhere on the virtual desktop.
fn move_to_pixel(desktop: Rect, pixel: (i32, i32)) -> INPUT {
    let (nx, ny) = desktop.normalised(pixel);
    mouse_input_raw(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        i32::from(nx),
        i32::from(ny),
        0,
    )
}

/// Where the pointer is, in physical pixels. `None` when this thread may not
/// ask (another desktop has the input).
fn cursor_pos() -> Option<(i32, i32)> {
    let _dpi = DpiGuard::physical();
    let mut p = POINT::default();
    // SAFETY: the out-pointer is a live local.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some((p.x, p.y))
}

/// Inject a mouse event for a viewer that watches the display at `area`
/// (`None` = primary) through `send`, which must be a `SendInput` on the
/// calling thread.
///
/// Relative moves keep Windows' own pointer speed; the pointer is only put back
/// afterwards when it left the display. If it was elsewhere to begin with (the
/// viewer just switched displays) it starts from the middle.
pub(crate) fn send_mouse(
    event: &InjectedEvent,
    area: Option<Rect>,
    send: impl Fn(&[INPUT]) -> Result<(), InputError>,
) -> Result<(), InputError> {
    match (event, area) {
        (InjectedEvent::MouseMoveAbs { x, y }, Some(area)) => {
            send(&[move_to_pixel(desktop_area(), area.pixel_at(*x, *y))])
        }
        (InjectedEvent::MouseMoveRel { .. }, _) => {
            let bounds = area.unwrap_or_else(primary_area);
            if cursor_pos().is_some_and(|p| !bounds.contains(p)) {
                send(&[move_to_pixel(desktop_area(), bounds.center())])?;
            }
            send(&mouse_inputs(event))?;
            match cursor_pos() {
                Some(p) if !bounds.contains(p) => {
                    send(&[move_to_pixel(desktop_area(), bounds.clamp(p))])
                }
                _ => Ok(()),
            }
        }
        _ => send(&mouse_inputs(event)),
    }
}

/// Build the `INPUT`s for typing `text` as Unicode (one down/up pair per UTF-16
/// code unit).
pub fn text_inputs(text: &str) -> Vec<INPUT> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    out
}

/// `SendInput` sink: injects [`InjectedEvent`]s into the interactive desktop.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsInput {
    /// The display the viewer watches; `None` = primary.
    area: Option<Rect>,
}

impl WindowsInput {
    /// A sink that injects into the current desktop.
    pub fn new() -> WindowsInput {
        WindowsInput::default()
    }

    /// Inject a batch of `INPUT`s in one `SendInput` call.
    fn send_inputs(&self, inputs: &[INPUT]) -> Result<(), InputError> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: `inputs` is a valid slice of `INPUT` structs and `cbSize` is
        // the size of one; `SendInput` reads exactly `len` elements and does
        // not keep the pointer.
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            // SAFETY: reading the thread's last-error value, no pointers.
            let err = unsafe { GetLastError() };
            return Err(InputError::Sink(format!(
                "SendInput injected {sent} of {} events (error {})",
                inputs.len(),
                err.0
            )));
        }
        Ok(())
    }
}

impl InputSink for WindowsInput {
    fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError> {
        match event {
            InjectedEvent::Key {
                scancode,
                extended,
                down,
            } => self.send_inputs(&[key_input(*scancode, *extended, *down)]),
            InjectedEvent::Text(text) => self.send_inputs(&text_inputs(text)),
            other => send_mouse(other, self.area, |inputs| self.send_inputs(inputs)),
        }
    }

    fn set_display(&mut self, area: Option<Rect>) {
        self.area = area;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ki(input: &INPUT) -> KEYBDINPUT {
        // SAFETY: we only read the field after setting it in the builders under test.
        unsafe { input.Anonymous.ki }
    }

    fn mi(input: &INPUT) -> MOUSEINPUT {
        // SAFETY: same as `ki`.
        unsafe { input.Anonymous.mi }
    }

    fn sent(event: InjectedEvent, area: Option<Rect>) -> Vec<MOUSEINPUT> {
        let sent = std::cell::RefCell::new(Vec::new());
        send_mouse(&event, area, |inputs| {
            sent.borrow_mut().extend(inputs.iter().map(mi));
            Ok(())
        })
        .unwrap();
        sent.into_inner()
    }

    #[test]
    fn absolute_moves_on_another_display_go_through_the_virtual_desktop() {
        let desktop = desktop_area();
        let area = Rect {
            x: desktop.x,
            y: desktop.y,
            w: (desktop.w / 2).max(1),
            h: (desktop.h / 2).max(1),
        };
        let event = InjectedEvent::MouseMoveAbs { x: 65535, y: 65535 };
        let moves = sent(event, Some(area));
        assert_eq!(moves.len(), 1);
        assert!(moves[0].dwFlags.contains(MOUSEEVENTF_VIRTUALDESK));
        let (nx, ny) = (moves[0].dx as u16, moves[0].dy as u16);
        assert_eq!(desktop.pixel_at(nx, ny), area.pixel_at(65535, 65535));
    }

    #[test]
    fn absolute_moves_on_the_primary_display_stay_as_they_were() {
        let event = InjectedEvent::MouseMoveAbs { x: 100, y: 200 };
        let moves = sent(event, None);
        assert_eq!((moves.len(), moves[0].dx, moves[0].dy), (1, 100, 200));
        assert!(!moves[0].dwFlags.contains(MOUSEEVENTF_VIRTUALDESK));
    }

    #[test]
    fn a_relative_move_from_outside_starts_on_the_watched_display() {
        if cursor_pos().is_none() {
            eprintln!("skipping: no pointer on this desktop");
            return;
        }
        // Nothing is injected here, so the pointer stays outside this area.
        let area = Rect {
            x: 1_000_000,
            y: 0,
            w: 100,
            h: 100,
        };
        let moves = sent(InjectedEvent::MouseMoveRel { dx: 5, dy: 0 }, Some(area));
        assert_eq!(moves.len(), 3, "to the middle, the move, back inside");
        assert!(moves[0].dwFlags.contains(MOUSEEVENTF_ABSOLUTE));
        assert!(!moves[1].dwFlags.contains(MOUSEEVENTF_ABSOLUTE));
        assert_eq!((moves[1].dx, moves[1].dy), (5, 0));
        assert!(moves[2].dwFlags.contains(MOUSEEVENTF_ABSOLUTE));
    }

    #[test]
    fn a_key_down_uses_the_scan_code_and_no_keyup_flag() {
        let input = key_input(0x1E, false, true);
        assert_eq!(input.r#type, INPUT_KEYBOARD);
        let k = ki(&input);
        assert_eq!(k.wScan, 0x1E);
        assert_eq!(k.wVk, VIRTUAL_KEY(0), "no virtual key: scan code only");
        assert!(k.dwFlags.contains(KEYEVENTF_SCANCODE));
        assert!(!k.dwFlags.contains(KEYEVENTF_KEYUP));
        assert!(!k.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
    }

    #[test]
    fn a_key_up_sets_keyup_and_extended_adds_e0() {
        let up = key_input(0x48, true, false);
        let k = ki(&up);
        assert!(k.dwFlags.contains(KEYEVENTF_KEYUP));
        assert!(k.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
        assert!(k.dwFlags.contains(KEYEVENTF_SCANCODE));
        assert_eq!(k.wScan, 0x48);
    }

    #[test]
    fn absolute_mouse_move_is_flagged_absolute() {
        let inputs = mouse_inputs(&InjectedEvent::MouseMoveAbs { x: 32768, y: 16384 });
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].r#type, INPUT_MOUSE);
        let m = mi(&inputs[0]);
        assert!(m.dwFlags.contains(MOUSEEVENTF_ABSOLUTE));
        assert!(m.dwFlags.contains(MOUSEEVENTF_MOVE));
        assert_eq!((m.dx, m.dy), (32768, 16384));
    }

    #[test]
    fn relative_move_is_not_absolute() {
        let inputs = mouse_inputs(&InjectedEvent::MouseMoveRel { dx: -5, dy: 9 });
        let m = mi(&inputs[0]);
        assert!(m.dwFlags.contains(MOUSEEVENTF_MOVE));
        assert!(!m.dwFlags.contains(MOUSEEVENTF_ABSOLUTE));
        assert_eq!((m.dx, m.dy), (-5, 9));
    }

    #[test]
    fn buttons_map_to_their_down_and_up_flags() {
        let left_down = mouse_inputs(&InjectedEvent::MouseButton {
            button: button_bit::LEFT,
            down: true,
        });
        assert!(mi(&left_down[0]).dwFlags.contains(MOUSEEVENTF_LEFTDOWN));

        let left_up = mouse_inputs(&InjectedEvent::MouseButton {
            button: button_bit::LEFT,
            down: false,
        });
        assert!(mi(&left_up[0]).dwFlags.contains(MOUSEEVENTF_LEFTUP));

        let right_up = mouse_inputs(&InjectedEvent::MouseButton {
            button: button_bit::RIGHT,
            down: false,
        });
        assert!(mi(&right_up[0]).dwFlags.contains(MOUSEEVENTF_RIGHTUP));

        let middle_down = mouse_inputs(&InjectedEvent::MouseButton {
            button: button_bit::MIDDLE,
            down: true,
        });
        assert!(mi(&middle_down[0]).dwFlags.contains(MOUSEEVENTF_MIDDLEDOWN));

        // Side buttons carry XBUTTON1/XBUTTON2 in mouseData.
        let x1 = mouse_inputs(&InjectedEvent::MouseButton {
            button: button_bit::X1,
            down: true,
        });
        let m = mi(&x1[0]);
        assert!(m.dwFlags.contains(MOUSEEVENTF_XDOWN));
        assert_eq!(m.mouseData, XBUTTON1);
        let x2 = mouse_inputs(&InjectedEvent::MouseButton {
            button: button_bit::X2,
            down: false,
        });
        let m = mi(&x2[0]);
        assert!(m.dwFlags.contains(MOUSEEVENTF_XUP));
        assert_eq!(m.mouseData, XBUTTON2);
    }

    #[test]
    fn a_zero_button_is_ignored() {
        assert!(
            mouse_inputs(&InjectedEvent::MouseButton {
                button: 0,
                down: true
            })
            .is_empty()
        );
    }

    #[test]
    fn wheel_events_become_one_input_per_axis() {
        let both = mouse_inputs(&InjectedEvent::MouseWheel {
            vertical: 120,
            horizontal: -240,
        });
        assert_eq!(both.len(), 2);
        let v = mi(&both[0]);
        assert!(v.dwFlags.contains(MOUSEEVENTF_WHEEL));
        assert_eq!(v.mouseData as i32, 120);
        let h = mi(&both[1]);
        assert!(h.dwFlags.contains(MOUSEEVENTF_HWHEEL));
        assert_eq!(h.mouseData as i32, -240);

        let only_v = mouse_inputs(&InjectedEvent::MouseWheel {
            vertical: -120,
            horizontal: 0,
        });
        assert_eq!(only_v.len(), 1);
        assert_eq!(mi(&only_v[0]).mouseData as i32, -120);
    }

    #[test]
    fn text_becomes_utf16_down_up_pairs() {
        let inputs = text_inputs("Hi");
        assert_eq!(inputs.len(), 4, "two chars, down+up each");
        let first = ki(&inputs[0]);
        assert_eq!(first.wScan, 'H' as u16);
        assert!(first.dwFlags.contains(KEYEVENTF_UNICODE));
        assert!(!first.dwFlags.contains(KEYEVENTF_KEYUP));
        let second = ki(&inputs[1]);
        assert_eq!(second.wScan, 'H' as u16);
        assert!(second.dwFlags.contains(KEYEVENTF_KEYUP));
        assert_eq!(ki(&inputs[2]).wScan, 'i' as u16);
    }

    #[test]
    fn non_bmp_text_uses_surrogate_pairs() {
        // U+1F600 GRINNING FACE = D83D DE00.
        let inputs = text_inputs("😀");
        assert_eq!(inputs.len(), 4, "surrogate pair: 2 code units × down/up");
        assert_eq!(ki(&inputs[0]).wScan, 0xD83D);
        assert_eq!(ki(&inputs[2]).wScan, 0xDE00);
    }

    #[test]
    fn an_empty_text_sends_nothing() {
        assert!(text_inputs("").is_empty());
    }

    #[test]
    fn the_screen_size_is_sane() {
        let (w, h) = screen_size();
        assert!(w >= 640 && h >= 480, "screen {w}x{h}");
    }
}
