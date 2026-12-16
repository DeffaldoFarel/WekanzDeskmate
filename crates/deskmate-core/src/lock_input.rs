//! Secure-desktop (Winlogon) input injection for the lock-screen helper
//! (F1-14b, ADR-0003).
//!
//! `SendInput` only reaches the desktop the calling thread is attached to.
//! A helper thread that wants to type the Windows password must first
//! `SetThreadDesktop` to the input desktop. This module does exactly that,
//! then reuses the pure INPUT builders from [`crate::input::windows`].
//!
//! Every `unsafe` block carries a `// SAFETY:` note (AGENTS.md rule 8).

#![cfg(windows)]

use windows::Win32::Foundation::GetLastError;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_JOURNALPLAYBACK, DESKTOP_READOBJECTS,
    DESKTOP_WRITEOBJECTS, HDESK, OpenInputDesktop, SetThreadDesktop,
};

use crate::input::windows::{key_input, mouse_inputs, text_inputs};
use crate::input::{InjectedEvent, InputError};

/// Rights the thread's desktop handle needs for `SendInput`.
///
/// `DESKTOP_JOURNALPLAYBACK` is the one that matters: with a handle opened
/// without it (the first version asked for no rights at all) `SendInput`
/// injects nothing and fails with ERROR_ACCESS_DENIED, even as SYSTEM.
const INPUT_ACCESS: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(
    DESKTOP_JOURNALPLAYBACK.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0,
);

thread_local! {
    /// The desktop handle this thread was last attached to by this module. A
    /// handle in use by a thread cannot be closed, so it is closed on the next
    /// switch instead; without this every injected event would leak one.
    static ATTACHED: std::cell::Cell<Option<HDESK>> = const { std::cell::Cell::new(None) };
}

/// Switch the calling thread to the input desktop and inject `events`
/// there with `SendInput`.
pub fn send_events_on_desktop(events: &[InjectedEvent]) -> Result<(), InputError> {
    if events.is_empty() {
        return Ok(());
    }
    // SAFETY: OpenInputDesktop opens the current input desktop and hands us a
    // handle we own. SetThreadDesktop associates the thread with it for the
    // injected calls below; the previous handle of this thread is then no
    // longer in use and is closed exactly once (ATTACHED is replaced first).
    unsafe {
        let desk = OpenInputDesktop(Default::default(), false, INPUT_ACCESS)
            .map_err(|e| InputError::Sink(format!("OpenInputDesktop (input): {e}")))?;
        if let Err(e) = SetThreadDesktop(desk) {
            let _ = CloseDesktop(desk);
            return Err(InputError::Sink(format!("SetThreadDesktop (input): {e}")));
        }
        if let Some(previous) = ATTACHED.replace(Some(desk)) {
            let _ = CloseDesktop(previous);
        }
    }
    inject(events)
}

fn inject(events: &[InjectedEvent]) -> Result<(), InputError> {
    for ev in events {
        let inputs: Vec<windows::Win32::UI::Input::KeyboardAndMouse::INPUT> = match ev {
            InjectedEvent::Key {
                scancode,
                extended,
                down,
            } => vec![key_input(*scancode, *extended, *down)],
            InjectedEvent::Text(text) => text_inputs(text),
            other => mouse_inputs(other),
        };
        if inputs.is_empty() {
            continue;
        }
        // SAFETY: `inputs` is a valid slice of INPUT structs; SendInput
        // reads exactly `len` elements and does not retain the pointer.
        let sent = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::SendInput(
                &inputs,
                std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            // SAFETY: reading the thread's last-error value, no pointers.
            let err = unsafe { GetLastError() };
            return Err(InputError::Sink(format!(
                "SendInput (secure desktop) injected {sent} of {} events (error {})",
                inputs.len(),
                err.0
            )));
        }
    }
    Ok(())
}

/// `InputSink` wrapper for the helper's input thread: forwards each event
/// to [`send_events_on_desktop`] (each event is one switch+inject).
#[derive(Debug, Default, Clone, Copy)]
pub struct LockInput;

impl crate::input::InputSink for LockInput {
    fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError> {
        send_events_on_desktop(std::slice::from_ref(event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real injection, harmless event (a relative move by 0,0). It runs on its
    /// own thread because it re-attaches the thread to the input desktop.
    #[test]
    fn the_desktop_handle_carries_the_rights_sendinput_needs() {
        if !crate::lock_capture::input_desktop_is_default() {
            eprintln!("skipping (no unlocked interactive desktop)");
            return;
        }
        std::thread::spawn(|| {
            for _ in 0..3 {
                send_events_on_desktop(&[InjectedEvent::MouseMoveRel { dx: 0, dy: 0 }])
                    .expect("SendInput must not be refused");
            }
        })
        .join()
        .unwrap();
    }
}
