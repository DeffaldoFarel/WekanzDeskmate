//! Input pipeline (F1-11): viewer `INPUT_*` messages → host-injectable events.
//!
//! The split keeps the tricky part testable without a desktop:
//!
//! ```text
//! InputMouse / InputKey / InputText
//!        │  input::InputTranslator   (pure: modifiers, buttons, held keys)
//!        ▼
//! Vec<InjectedEvent>  — scan-coded key events, mouse moves, text
//!        │  input::InputSink
//!        ▼
//! input::windows::WindowsInput  → SendInput  (win32)
//! ```
//!
//! [`InputTranslator`] owns all the state: which modifiers are held, which
//! mouse buttons are down, which keys are still pressed (so `BYE` can release
//! everything — §4.3 "semua key di-release saat BYE").
//!
//! Modifier convention (§5.6): `INPUT_KEY.modifiers` is the **desired**
//! modifier state; the translator emits the difference as key events. A key
//! that *is* a modifier (`0xE0..=0xE7`) updates the state directly instead.
//! `flags bit0` (snapshot) presses the modifiers only for that one key and
//! releases them again with it.

pub mod hid_map;

#[cfg(windows)]
pub mod windows;

use hid_map::usage;
pub use hid_map::{KeyMap, lookup as lookup_key};

use crate::protocol::msg::{InputKey, InputMouse, InputText, mouse_kind};

/// Largest `INPUT_TEXT` the host accepts (protocol §5.7).
pub const MAX_INPUT_TEXT_BYTES: usize = 4096;

/// `INPUT_MOUSE.buttons` bits (§5.5).
pub mod button_bit {
    /// Left button.
    pub const LEFT: u8 = 1 << 0;
    /// Right button.
    pub const RIGHT: u8 = 1 << 1;
    /// Middle button.
    pub const MIDDLE: u8 = 1 << 2;
    /// Side button 1 (X1).
    pub const X1: u8 = 1 << 3;
    /// Side button 2 (X2).
    pub const X2: u8 = 1 << 4;
}

/// `INPUT_KEY.modifiers` bits (§5.6): low nibble left side, high nibble right.
pub mod modifier_bit {
    /// Left Ctrl.
    pub const CTRL_LEFT: u8 = 1 << 0;
    /// Left Alt.
    pub const ALT_LEFT: u8 = 1 << 1;
    /// Left Shift.
    pub const SHIFT_LEFT: u8 = 1 << 2;
    /// Left GUI / Win.
    pub const GUI_LEFT: u8 = 1 << 3;
    /// Right Ctrl.
    pub const CTRL_RIGHT: u8 = 1 << 4;
    /// Right Alt (AltGr).
    pub const ALT_RIGHT: u8 = 1 << 5;
    /// Right Shift.
    pub const SHIFT_RIGHT: u8 = 1 << 6;
    /// Right GUI / Win.
    pub const GUI_RIGHT: u8 = 1 << 7;
}

/// `INPUT_KEY.state` values (§5.6).
pub mod key_state {
    /// Key released.
    pub const RELEASE: u8 = 0;
    /// Key pressed.
    pub const PRESS: u8 = 1;
}

/// `INPUT_KEY.flags` bits (§5.6).
pub mod key_flag {
    /// Snapshot the modifiers for this key only.
    pub const SNAPSHOT: u8 = 1 << 0;
}

/// `INPUT_TEXT.flags` bits (§5.7).
pub mod text_flag {
    /// Type the text (rather than paste).
    pub const TYPE: u8 = 1 << 0;
    /// Press Enter after the text.
    pub const ENTER: u8 = 1 << 1;
}

/// Modifier bit ↔ HID usage, in the protocol's bit order.
pub const MODIFIER_KEYS: [(u8, u16); 8] = [
    (modifier_bit::CTRL_LEFT, usage::LEFT_CTRL),
    (modifier_bit::ALT_LEFT, usage::LEFT_ALT),
    (modifier_bit::SHIFT_LEFT, usage::LEFT_SHIFT),
    (modifier_bit::GUI_LEFT, usage::LEFT_GUI),
    (modifier_bit::CTRL_RIGHT, usage::RIGHT_CTRL),
    (modifier_bit::ALT_RIGHT, usage::RIGHT_ALT),
    (modifier_bit::SHIFT_RIGHT, usage::RIGHT_SHIFT),
    (modifier_bit::GUI_RIGHT, usage::RIGHT_GUI),
];

/// The protocol modifier bit for a modifier-key HID usage.
pub fn modifier_bit_of_usage(hid_usage: u16) -> Option<u8> {
    MODIFIER_KEYS
        .iter()
        .find(|(_, hid)| *hid == hid_usage)
        .map(|(bit, _)| *bit)
}

/// A platform-neutral event the host injects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectedEvent {
    /// `kind=0`: position in 0..=65535 across the host screen.
    MouseMoveAbs {
        /// Normalised X.
        x: u16,
        /// Normalised Y.
        y: u16,
    },
    /// `kind=1`: pixel delta.
    MouseMoveRel {
        /// Delta X.
        dx: i32,
        /// Delta Y.
        dy: i32,
    },
    /// One button changed state.
    MouseButton {
        /// A single [`button_bit`] value.
        button: u8,
        /// `true` = pressed.
        down: bool,
    },
    /// `kind=3`: wheel deltas (multiples of 120).
    MouseWheel {
        /// Vertical wheel delta.
        vertical: i32,
        /// Horizontal wheel delta.
        horizontal: i32,
    },
    /// Scan-coded key event.
    Key {
        /// PS/2 set 1 make code.
        scancode: u8,
        /// Needs the `E0` prefix.
        extended: bool,
        /// `true` = press.
        down: bool,
    },
    /// Unicode text to type (`KEYEVENTF_UNICODE`).
    Text(String),
}

/// Why an input message could not be turned into events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    /// HID usage is not in the table.
    UnknownUsage(u16),
    /// `INPUT_TEXT` larger than the protocol allows.
    TextTooLong {
        /// Bytes received.
        len: usize,
        /// Limit.
        max: usize,
    },
    /// The sink (SendInput) refused.
    Sink(String),
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InputError::UnknownUsage(u) => write!(f, "unknown HID usage 0x{u:02X}"),
            InputError::TextTooLong { len, max } => {
                write!(f, "INPUT_TEXT of {len} bytes exceeds {max}")
            }
            InputError::Sink(m) => write!(f, "input sink: {m}"),
        }
    }
}

impl std::error::Error for InputError {}

/// Somewhere events go: `WindowsInput` in production, [`RecordingSink`] in tests.
pub trait InputSink {
    /// Inject one event.
    fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError>;

    /// The display the viewer is looking at; `None` = the primary one.
    /// Absolute coordinates are relative to it and the pointer stays on it.
    fn set_display(&mut self, _area: Option<crate::display::Rect>) {}
}

impl<T: InputSink + ?Sized> InputSink for Box<T> {
    fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError> {
        (**self).send(event)
    }

    fn set_display(&mut self, area: Option<crate::display::Rect>) {
        (**self).set_display(area);
    }
}

/// A sink that records instead of injecting — the test hook the acceptance
/// criteria ask for ("direkam lewat test hook, bukan dengan mata").
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecordingSink {
    events: Vec<InjectedEvent>,
}

impl RecordingSink {
    /// A new empty sink.
    pub fn new() -> RecordingSink {
        RecordingSink::default()
    }

    /// Everything sent so far, in order.
    pub fn events(&self) -> &[InjectedEvent] {
        &self.events
    }

    /// Take the events out, leaving the sink empty.
    pub fn take(&mut self) -> Vec<InjectedEvent> {
        std::mem::take(&mut self.events)
    }
}

impl InputSink for RecordingSink {
    fn send(&mut self, event: &InjectedEvent) -> Result<(), InputError> {
        self.events.push(event.clone());
        Ok(())
    }
}

/// Turns viewer input messages into [`InjectedEvent`]s and remembers the state
/// that must be released at `BYE`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InputTranslator {
    held_mods: u8,
    held_buttons: u8,
    held_keys: Vec<u16>,
    /// Modifiers pressed only for a snapshot key, released with it.
    snapshot_mods: u8,
}

impl InputTranslator {
    /// A fresh translator (nothing held).
    pub fn new() -> InputTranslator {
        InputTranslator::default()
    }

    /// Modifiers currently held down (protocol bits).
    pub fn held_modifiers(&self) -> u8 {
        self.held_mods
    }

    /// Mouse buttons currently held down ([`button_bit`] mask).
    pub fn held_buttons(&self) -> u8 {
        self.held_buttons
    }

    /// HID usages of non-modifier keys currently pressed.
    pub fn held_keys(&self) -> &[u16] {
        &self.held_keys
    }

    /// Handle `INPUT_MOUSE` (§5.5).
    pub fn on_mouse(&mut self, msg: &InputMouse) -> Vec<InjectedEvent> {
        let mut out = Vec::new();
        match msg.kind {
            mouse_kind::MOVE_ABS => out.push(InjectedEvent::MouseMoveAbs {
                x: msg.x.clamp(0, 65_535) as u16,
                y: msg.y.clamp(0, 65_535) as u16,
            }),
            mouse_kind::MOVE_REL => out.push(InjectedEvent::MouseMoveRel {
                dx: msg.x,
                dy: msg.y,
            }),
            mouse_kind::BUTTON => {
                let changed = msg.buttons ^ self.held_buttons;
                for button in [
                    button_bit::LEFT,
                    button_bit::RIGHT,
                    button_bit::MIDDLE,
                    button_bit::X1,
                    button_bit::X2,
                ] {
                    if changed & button != 0 {
                        out.push(InjectedEvent::MouseButton {
                            button,
                            down: msg.buttons & button != 0,
                        });
                    }
                }
                self.held_buttons = msg.buttons & 0x1F;
            }
            mouse_kind::SCROLL => out.push(InjectedEvent::MouseWheel {
                vertical: msg.x,
                horizontal: msg.y,
            }),
            _ => {}
        }
        out
    }

    /// Handle `INPUT_KEY` (§5.6).
    pub fn on_key(&mut self, msg: &InputKey) -> Result<Vec<InjectedEvent>, InputError> {
        let map = hid_map::lookup(msg.hid_usage)
            .ok_or(InputError::UnknownUsage(msg.hid_usage))?
            .to_owned();
        let down = msg.state == key_state::PRESS;
        let snapshot = msg.flags & key_flag::SNAPSHOT != 0;
        let mask = msg.modifiers;
        let mut out = Vec::new();

        // A modifier key sent as a key: it *is* the modifier state.
        if let Some(bit) = modifier_bit_of_usage(msg.hid_usage) {
            if down {
                self.held_mods |= bit;
            } else {
                self.held_mods &= !bit;
            }
            out.push(key_event(&map, down));
            return Ok(out);
        }

        if snapshot {
            // Press the extra modifiers, send the key, release them with it.
            if down {
                let extra = mask & !self.held_mods;
                out.extend(modifier_events(extra, true));
                self.snapshot_mods |= extra;
                out.push(key_event(&map, true));
                self.hold_key(msg.hid_usage);
            } else {
                out.push(key_event(&map, false));
                self.release_key(msg.hid_usage);
                let extra = self.snapshot_mods;
                out.extend(modifier_events(extra, false));
                self.snapshot_mods = 0;
            }
            return Ok(out);
        }

        // Normal: the mask is the desired modifier state; emit the difference.
        let to_release = self.held_mods & !mask;
        let to_press = mask & !self.held_mods;
        if down {
            // Press order: modifiers first, then the key (Ctrl before C).
            out.extend(modifier_events(to_release, false));
            out.extend(modifier_events(to_press, true));
            self.held_mods = (self.held_mods & !to_release) | to_press;
            out.push(key_event(&map, true));
            self.hold_key(msg.hid_usage);
        } else {
            // Release order: the key first, then the modifiers (C up before
            // Ctrl up) — that is what a physical keyboard does.
            out.push(key_event(&map, false));
            self.release_key(msg.hid_usage);
            out.extend(modifier_events(to_release, false));
            out.extend(modifier_events(to_press, true));
            self.held_mods = (self.held_mods & !to_release) | to_press;
        }
        Ok(out)
    }

    /// Handle `INPUT_TEXT` (§5.7).
    pub fn on_text(&mut self, msg: &InputText) -> Result<Vec<InjectedEvent>, InputError> {
        if msg.text.len() > MAX_INPUT_TEXT_BYTES {
            return Err(InputError::TextTooLong {
                len: msg.text.len(),
                max: MAX_INPUT_TEXT_BYTES,
            });
        }
        let mut out = vec![InjectedEvent::Text(msg.text.clone())];
        if msg.flags & text_flag::ENTER != 0 {
            let enter = hid_map::lookup(usage::ENTER).expect("Enter is in the table");
            out.push(key_event(enter, true));
            out.push(key_event(enter, false));
        }
        Ok(out)
    }

    /// Release everything still held: keys, snapshot modifiers, modifiers,
    /// mouse buttons. The `BYE` path MUST call this (§4.3).
    pub fn release_all(&mut self) -> Vec<InjectedEvent> {
        let mut out = Vec::new();

        // 1. Keys still pressed (including ones whose modifiers are below).
        for hid in std::mem::take(&mut self.held_keys) {
            if let Some(map) = hid_map::lookup(hid) {
                out.push(key_event(map, false));
            }
        }
        // 2. Snapshot modifiers, then 3. the ordinary held modifiers.
        out.extend(modifier_events(self.snapshot_mods, false));
        out.extend(modifier_events(self.held_mods, false));
        self.snapshot_mods = 0;
        self.held_mods = 0;

        // 4. Mouse buttons.
        for button in [
            button_bit::LEFT,
            button_bit::RIGHT,
            button_bit::MIDDLE,
            button_bit::X1,
            button_bit::X2,
        ] {
            if self.held_buttons & button != 0 {
                out.push(InjectedEvent::MouseButton {
                    button,
                    down: false,
                });
            }
        }
        self.held_buttons = 0;

        out
    }

    fn hold_key(&mut self, hid_usage: u16) {
        if !self.held_keys.contains(&hid_usage) {
            self.held_keys.push(hid_usage);
        }
    }

    fn release_key(&mut self, hid_usage: u16) {
        self.held_keys.retain(|h| *h != hid_usage);
    }
}

fn key_event(map: &KeyMap, down: bool) -> InjectedEvent {
    InjectedEvent::Key {
        scancode: map.scancode,
        extended: map.extended,
        down,
    }
}

/// Key events for each modifier bit in `mask` (one per bit).
fn modifier_events(mask: u8, down: bool) -> Vec<InjectedEvent> {
    let mut out = Vec::new();
    for (bit, hid) in MODIFIER_KEYS {
        if mask & bit != 0
            && let Some(map) = hid_map::lookup(hid)
        {
            out.push(key_event(map, down));
        }
    }
    out
}

/// Translator + sink: the host's per-session input path.
pub struct InputPipeline<S: InputSink> {
    translator: InputTranslator,
    sink: S,
}

impl<S: InputSink> InputPipeline<S> {
    /// Wrap a sink with a fresh translator.
    pub fn new(sink: S) -> InputPipeline<S> {
        InputPipeline {
            translator: InputTranslator::new(),
            sink,
        }
    }

    /// Handle `INPUT_MOUSE`.
    pub fn on_mouse(&mut self, msg: &InputMouse) -> Result<(), InputError> {
        let events = self.translator.on_mouse(msg);
        self.send(&events)
    }

    /// Handle `INPUT_KEY`.
    pub fn on_key(&mut self, msg: &InputKey) -> Result<(), InputError> {
        let events = self.translator.on_key(msg)?;
        self.send(&events)
    }

    /// Handle `INPUT_TEXT`.
    pub fn on_text(&mut self, msg: &InputText) -> Result<(), InputError> {
        let events = self.translator.on_text(msg)?;
        self.send(&events)
    }

    /// Session end: release everything still held.
    pub fn on_bye(&mut self) -> Result<(), InputError> {
        let events = self.translator.release_all();
        self.send(&events)
    }

    /// The translator state (for tests / diagnostics).
    pub fn translator(&self) -> &InputTranslator {
        &self.translator
    }

    /// The sink, to read back recorded events.
    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// The sink, mutably.
    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    fn send(&mut self, events: &[InjectedEvent]) -> Result<(), InputError> {
        for event in events {
            self.sink.send(event)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::hid_map::usage as u;

    fn press(hid: u16, modifiers: u8) -> InputKey {
        InputKey {
            hid_usage: hid,
            modifiers,
            state: key_state::PRESS,
            flags: 0,
        }
    }

    fn release(hid: u16, modifiers: u8) -> InputKey {
        InputKey {
            hid_usage: hid,
            modifiers,
            state: key_state::RELEASE,
            flags: 0,
        }
    }

    fn key(scancode: u8, extended: bool, down: bool) -> InjectedEvent {
        InjectedEvent::Key {
            scancode,
            extended,
            down,
        }
    }

    #[test]
    fn typing_text_then_enter_reaches_the_sink_as_text_plus_enter() {
        let mut pipe = InputPipeline::new(RecordingSink::new());
        pipe.on_text(&InputText {
            text: "Hello, Deskmate!".to_owned(),
            flags: text_flag::TYPE | text_flag::ENTER,
        })
        .unwrap();

        let events = pipe.sink().events().to_vec();
        assert_eq!(
            events,
            vec![
                InjectedEvent::Text("Hello, Deskmate!".to_owned()),
                key(0x1C, false, true),
                key(0x1C, false, false),
            ]
        );
    }

    #[test]
    fn typing_hello_deskmate_key_by_key_yields_the_expected_scancodes() {
        // "hello deskmate" typed as individual keys (lowercase: no modifiers).
        let mut t = InputTranslator::new();
        let mut down_codes = Vec::new();
        for ch in "hello deskmate".chars() {
            let hid = match ch {
                'h' => 0x0B,
                'e' => 0x08,
                'l' => 0x0F,
                'o' => 0x12,
                'd' => 0x07,
                's' => 0x16,
                'k' => 0x0E,
                'm' => 0x10,
                'a' => 0x04,
                't' => 0x17,
                ' ' => 0x2C,
                other => panic!("unmapped char {other:?}"),
            };
            for ev in t.on_key(&press(hid, 0)).unwrap() {
                if let InjectedEvent::Key {
                    scancode,
                    down: true,
                    ..
                } = ev
                {
                    down_codes.push(scancode);
                }
            }
            t.on_key(&release(hid, 0)).unwrap();
        }
        // PS/2 set 1 make codes for h e l l o _ d e s k m a t e.
        assert_eq!(
            down_codes,
            vec![
                0x23, 0x12, 0x26, 0x26, 0x18, 0x39, 0x20, 0x12, 0x1F, 0x25, 0x32, 0x1E, 0x14, 0x12
            ]
        );
        assert!(t.held_keys().is_empty(), "everything was released");
    }

    #[test]
    fn ctrl_c_is_sent_as_modifier_plus_key() {
        let mut t = InputTranslator::new();
        let down = t
            .on_key(&press(u::A + 2, modifier_bit::CTRL_LEFT)) // C = 0x06
            .unwrap();
        assert_eq!(
            down,
            vec![
                key(0x1D, false, true), // Left Ctrl down
                key(0x2E, false, true), // C down
            ],
            "Ctrl must be pressed before the key"
        );
        assert_eq!(t.held_modifiers(), modifier_bit::CTRL_LEFT);

        let up = t.on_key(&release(u::A + 2, 0)).unwrap();
        assert_eq!(
            up,
            vec![
                key(0x2E, false, false), // C up
                key(0x1D, false, false), // Ctrl up with the mask going to 0
            ],
            "releasing the mask releases the modifier"
        );
        assert_eq!(t.held_modifiers(), 0);
    }

    #[test]
    fn alt_tab_is_a_real_chord() {
        let mut t = InputTranslator::new();
        let down = t.on_key(&press(u::TAB, modifier_bit::ALT_LEFT)).unwrap();
        assert_eq!(
            down,
            vec![
                key(0x38, false, true), // Left Alt down
                key(0x0F, false, true), // Tab down
            ]
        );
        // Tab released while Alt is still reported as held: Alt stays down.
        let tab_up = t.on_key(&release(u::TAB, modifier_bit::ALT_LEFT)).unwrap();
        assert_eq!(tab_up, vec![key(0x0F, false, false)]);
        assert_eq!(t.held_modifiers(), modifier_bit::ALT_LEFT);
        // Alt released.
        let alt_up = t.on_key(&release(u::LEFT_ALT, 0)).unwrap();
        assert_eq!(alt_up, vec![key(0x38, false, false)]);
        assert_eq!(t.held_modifiers(), 0);
    }

    #[test]
    fn switching_modifiers_releases_the_old_one_first() {
        let mut t = InputTranslator::new();
        t.on_key(&press(u::LEFT_SHIFT, 0)).unwrap();
        assert_eq!(t.held_modifiers(), modifier_bit::SHIFT_LEFT);

        // Now Alt is reported held instead of Shift.
        let ev = t.on_key(&press(u::TAB, modifier_bit::ALT_LEFT)).unwrap();
        assert_eq!(
            ev,
            vec![
                key(0x2A, false, false), // Shift up
                key(0x38, false, true),  // Alt down
                key(0x0F, false, true),  // Tab down
            ]
        );
    }

    #[test]
    fn bye_releases_every_held_key_modifier_and_button() {
        let mut pipe = InputPipeline::new(RecordingSink::new());
        // Hold Ctrl, Shift, C and the left mouse button.
        pipe.on_key(&press(
            u::A + 2,
            modifier_bit::CTRL_LEFT | modifier_bit::SHIFT_LEFT,
        ))
        .unwrap();
        pipe.on_mouse(&InputMouse {
            kind: mouse_kind::BUTTON,
            buttons: button_bit::LEFT | button_bit::RIGHT,
            x: 0,
            y: 0,
        })
        .unwrap();
        pipe.sink_mut().take(); // ignore the presses

        pipe.on_bye().unwrap();
        let released = pipe.sink().events().to_vec();

        // C, Shift, Ctrl, then the two buttons — all up.
        assert!(
            released.contains(&key(0x2E, false, false)),
            "C up: {released:?}"
        );
        assert!(
            released.contains(&key(0x2A, false, false)),
            "Shift up: {released:?}"
        );
        assert!(
            released.contains(&key(0x1D, false, false)),
            "Ctrl up: {released:?}"
        );
        assert!(released.contains(&InjectedEvent::MouseButton {
            button: button_bit::LEFT,
            down: false
        }));
        assert!(released.contains(&InjectedEvent::MouseButton {
            button: button_bit::RIGHT,
            down: false
        }));
        // Nothing is left pressed.
        assert_eq!(pipe.translator().held_modifiers(), 0);
        assert_eq!(pipe.translator().held_buttons(), 0);
        assert!(pipe.translator().held_keys().is_empty());

        // A second BYE sends nothing: nothing is held.
        pipe.sink_mut().take();
        pipe.on_bye().unwrap();
        assert!(pipe.sink().events().is_empty());
    }

    #[test]
    fn bye_after_a_normal_chord_does_not_double_release() {
        let mut t = InputTranslator::new();
        t.on_key(&press(u::TAB, modifier_bit::ALT_LEFT)).unwrap();
        t.on_key(&release(u::TAB, modifier_bit::ALT_LEFT)).unwrap();
        t.on_key(&release(u::LEFT_ALT, 0)).unwrap();
        assert!(t.release_all().is_empty(), "nothing should be held");
    }

    #[test]
    fn snapshot_modifiers_are_pressed_and_released_with_the_key() {
        let mut t = InputTranslator::new();
        // Shift+F5 as a snapshot, with nothing held before.
        let down = t
            .on_key(&InputKey {
                hid_usage: 0x3E, // F5
                modifiers: modifier_bit::SHIFT_LEFT,
                state: key_state::PRESS,
                flags: key_flag::SNAPSHOT,
            })
            .unwrap();
        assert_eq!(
            down,
            vec![
                key(0x2A, false, true), // Shift down
                key(0x3F, false, true), // F5 down
            ]
        );
        // The host modifier state is untouched.
        assert_eq!(t.held_modifiers(), 0);

        let up = t
            .on_key(&InputKey {
                hid_usage: 0x3E,
                modifiers: 0,
                state: key_state::RELEASE,
                flags: key_flag::SNAPSHOT,
            })
            .unwrap();
        assert_eq!(
            up,
            vec![
                key(0x3F, false, false), // F5 up
                key(0x2A, false, false), // Shift up (the snapshot's)
            ]
        );
    }

    #[test]
    fn a_modifier_key_sent_as_a_key_updates_the_state_and_sends_one_event() {
        let mut t = InputTranslator::new();
        let ev = t.on_key(&press(u::LEFT_CTRL, 0)).unwrap();
        assert_eq!(ev, vec![key(0x1D, false, true)]);
        assert_eq!(t.held_modifiers(), modifier_bit::CTRL_LEFT);

        // The mask says Ctrl is held: pressing C must not press Ctrl again.
        let ev = t.on_key(&press(u::A + 2, modifier_bit::CTRL_LEFT)).unwrap();
        assert_eq!(ev, vec![key(0x2E, false, true)], "no duplicate Ctrl press");

        let ev = t.on_key(&release(u::LEFT_CTRL, 0)).unwrap();
        assert_eq!(ev, vec![key(0x1D, false, false)]);
        assert_eq!(t.held_modifiers(), 0);
    }

    #[test]
    fn extended_keys_keep_their_flag() {
        let mut t = InputTranslator::new();
        let up = t.on_key(&press(u::UP, 0)).unwrap();
        assert_eq!(up, vec![key(0x48, true, true)]);
        let down = t.on_key(&release(u::UP, 0)).unwrap();
        assert_eq!(down, vec![key(0x48, true, false)]);

        // Left arrow is extended, Delete too, F12 is not.
        assert_eq!(
            t.on_key(&press(0x50, 0)).unwrap(),
            vec![key(0x4B, true, true)]
        );
        assert_eq!(
            t.on_key(&press(0x4C, 0)).unwrap(),
            vec![key(0x53, true, true)]
        );
        assert_eq!(
            t.on_key(&press(u::F12, 0)).unwrap(),
            vec![key(0x58, false, true)]
        );
    }

    #[test]
    fn an_unknown_usage_is_an_error_not_a_guess() {
        let mut t = InputTranslator::new();
        let err = t.on_key(&press(0x99, 0)).unwrap_err();
        assert_eq!(err, InputError::UnknownUsage(0x99));
        assert!(err.to_string().contains("0x99"));
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn oversized_text_is_refused() {
        let mut t = InputTranslator::new();
        let big = "a".repeat(MAX_INPUT_TEXT_BYTES + 1);
        let err = t
            .on_text(&InputText {
                text: big,
                flags: 0,
            })
            .unwrap_err();
        assert_eq!(
            err,
            InputError::TextTooLong {
                len: MAX_INPUT_TEXT_BYTES + 1,
                max: MAX_INPUT_TEXT_BYTES
            }
        );
        // Exactly at the limit is fine.
        let ok = t
            .on_text(&InputText {
                text: "a".repeat(MAX_INPUT_TEXT_BYTES),
                flags: 0,
            })
            .unwrap();
        assert_eq!(ok.len(), 1);
    }

    #[test]
    fn text_without_enter_flag_is_just_text() {
        let mut t = InputTranslator::new();
        let ev = t
            .on_text(&InputText {
                text: "halo".to_owned(),
                flags: text_flag::TYPE,
            })
            .unwrap();
        assert_eq!(ev, vec![InjectedEvent::Text("halo".to_owned())]);
    }

    #[test]
    fn mouse_absolute_is_clamped_to_the_normalised_range() {
        let mut t = InputTranslator::new();
        let ev = t.on_mouse(&InputMouse {
            kind: mouse_kind::MOVE_ABS,
            buttons: 0,
            x: 32_768,
            y: -5,
        });
        assert_eq!(ev, vec![InjectedEvent::MouseMoveAbs { x: 32_768, y: 0 }]);
        let ev = t.on_mouse(&InputMouse {
            kind: mouse_kind::MOVE_ABS,
            buttons: 0,
            x: 1_000_000,
            y: 70_000,
        });
        assert_eq!(
            ev,
            vec![InjectedEvent::MouseMoveAbs {
                x: 65_535,
                y: 65_535
            }]
        );
    }

    #[test]
    fn mouse_relative_and_scroll_pass_through() {
        let mut t = InputTranslator::new();
        assert_eq!(
            t.on_mouse(&InputMouse {
                kind: mouse_kind::MOVE_REL,
                buttons: 0,
                x: -12,
                y: 7,
            }),
            vec![InjectedEvent::MouseMoveRel { dx: -12, dy: 7 }]
        );
        assert_eq!(
            t.on_mouse(&InputMouse {
                kind: mouse_kind::SCROLL,
                buttons: 0,
                x: 120,
                y: -240,
            }),
            vec![InjectedEvent::MouseWheel {
                vertical: 120,
                horizontal: -240
            }]
        );
    }

    #[test]
    fn mouse_buttons_report_only_transitions() {
        let mut t = InputTranslator::new();
        // Press left.
        let ev = t.on_mouse(&InputMouse {
            kind: mouse_kind::BUTTON,
            buttons: button_bit::LEFT,
            x: 0,
            y: 0,
        });
        assert_eq!(
            ev,
            vec![InjectedEvent::MouseButton {
                button: button_bit::LEFT,
                down: true
            }]
        );
        // Same mask again: nothing changed, nothing sent.
        assert!(
            t.on_mouse(&InputMouse {
                kind: mouse_kind::BUTTON,
                buttons: button_bit::LEFT,
                x: 0,
                y: 0,
            })
            .is_empty()
        );
        // Left + right: only the right one is a transition.
        let ev = t.on_mouse(&InputMouse {
            kind: mouse_kind::BUTTON,
            buttons: button_bit::LEFT | button_bit::RIGHT,
            x: 0,
            y: 0,
        });
        assert_eq!(
            ev,
            vec![InjectedEvent::MouseButton {
                button: button_bit::RIGHT,
                down: true
            }]
        );
        // Release both.
        let ev = t.on_mouse(&InputMouse {
            kind: mouse_kind::BUTTON,
            buttons: 0,
            x: 0,
            y: 0,
        });
        assert_eq!(
            ev,
            vec![
                InjectedEvent::MouseButton {
                    button: button_bit::LEFT,
                    down: false
                },
                InjectedEvent::MouseButton {
                    button: button_bit::RIGHT,
                    down: false
                },
            ]
        );
        assert_eq!(t.held_buttons(), 0);
    }

    #[test]
    fn the_full_message_path_goes_through_the_pipeline() {
        let mut pipe = InputPipeline::new(RecordingSink::new());
        pipe.on_mouse(&InputMouse {
            kind: mouse_kind::BUTTON,
            buttons: button_bit::LEFT,
            x: 0,
            y: 0,
        })
        .unwrap();
        pipe.on_key(&press(u::A, 0)).unwrap();
        pipe.on_key(&release(u::A, 0)).unwrap();
        pipe.on_text(&InputText {
            text: "ok".to_owned(),
            flags: 0,
        })
        .unwrap();
        let events = pipe.sink().events().to_vec();
        assert_eq!(
            events,
            vec![
                InjectedEvent::MouseButton {
                    button: button_bit::LEFT,
                    down: true
                },
                key(0x1E, false, true),
                key(0x1E, false, false),
                InjectedEvent::Text("ok".to_owned()),
            ]
        );
    }
}
