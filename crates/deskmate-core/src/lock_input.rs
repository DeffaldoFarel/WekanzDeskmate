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
    CloseDesktop, OpenInputDesktop, SetThreadDesktop,
};

use crate::input::windows::{key_input, mouse_inputs, text_inputs};
use crate::input::{InjectedEvent, InputError};

/// Switch the calling thread to the input desktop and inject `events`
/// there with `SendInput`.
pub fn send_events_on_desktop(events: &[InjectedEvent]) -> Result<(), InputError> {
    if events.is_empty() {
        return Ok(());
    }
    // SAFETY: OpenInputDesktop no-access opens the current input desktop;
    // the HDESK is closed once at the end of this fn. SetThreadDesktop
    // associates the thread with it for the injected calls below.
    unsafe {
        let desk = OpenInputDesktop(Default::default(), false, Default::default())
            .map_err(|e| InputError::Sink(format!("OpenInputDesktop (input): {e}")))?;
        if let Err(e) = SetThreadDesktop(desk) {
            let _ = CloseDesktop(desk);
            return Err(InputError::Sink(format!("SetThreadDesktop (input): {e}")));
        }
        let result = inject(events);
        let _ = CloseDesktop(desk);
        result
    }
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
