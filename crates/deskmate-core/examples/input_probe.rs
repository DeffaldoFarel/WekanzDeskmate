//! Probe: `deskmate-core` Windows input injection, for verifying SendInput on
//! a real desktop (F1-14). Not part of the app.
//!
//! ```text
//! cargo run --release -p deskmate-core --example input_probe -- "text to type"
//! ```

fn main() {
    #[cfg(windows)]
    {
        use deskmate_core::input::windows::WindowsInput;
        use deskmate_core::input::{InjectedEvent, InputSink};
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};

        let fg = unsafe { GetForegroundWindow() };
        let mut title = [0u16; 128];
        let n = unsafe { GetWindowTextW(fg, &mut title) };
        println!(
            "foreground: {:?} ({:#x})",
            String::from_utf16_lossy(&title[..n.max(0) as usize]),
            fg.0 as usize
        );

        let text = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "probe".to_owned());
        let mut sink = WindowsInput::new();
        match sink.send(&InjectedEvent::Text(text.clone())) {
            Ok(()) => println!("text ok: {text:?}"),
            Err(e) => println!("text failed: {e}"),
        }
        match sink.send(&InjectedEvent::MouseMoveAbs { x: 4865, y: 12432 }) {
            Ok(()) => println!("move ok"),
            Err(e) => println!("move failed: {e}"),
        }
        let mut p = windows::Win32::Foundation::POINT::default();
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
        println!("cursor now: {} {}", p.x, p.y);
    }
    #[cfg(not(windows))]
    println!("input injection is Windows-only");
}
