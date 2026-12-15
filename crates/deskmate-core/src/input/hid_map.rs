//! HID Keyboard/Keypad usage page `0x07` → Windows scan code + virtual-key
//! (F1-11, `docs/protocol.md` §5.6).
//!
//! The protocol carries **HID usage ids** so the viewer stays platform neutral;
//! the host translates here. Each entry has
//!
//! * `scancode` — PS/2 set 1 make code (what `KEYEVENTF_SCANCODE` wants),
//! * `extended` — the key needs the `E0` prefix (`KEYEVENTF_EXTENDEDKEY`):
//!   arrows, navigation cluster, keypad `/` and Enter, right Alt/Ctrl, Win,
//!   PrintScreen,
//! * `vk` — the Windows virtual-key, for code paths that need a `VK_*`.
//!
//! The table is sorted by HID usage so [`lookup`] is a binary search.

/// One HID usage mapped to Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyMap {
    /// HID Keyboard/Keypad page `0x07` usage id.
    pub hid: u16,
    /// PS/2 set 1 scan code (without the `E0` prefix).
    pub scancode: u8,
    /// Needs the `E0` extended prefix.
    pub extended: bool,
    /// Windows virtual-key.
    pub vk: u16,
}

/// The table, sorted by `hid`.
pub const KEYMAP: &[KeyMap] = &[
    // ---- A..Z (0x04..=0x1D) ------------------------------------------------
    km(0x04, 0x1E, false, 0x41),
    km(0x05, 0x30, false, 0x42),
    km(0x06, 0x2E, false, 0x43),
    km(0x07, 0x20, false, 0x44),
    km(0x08, 0x12, false, 0x45),
    km(0x09, 0x21, false, 0x46),
    km(0x0A, 0x22, false, 0x47),
    km(0x0B, 0x23, false, 0x48),
    km(0x0C, 0x17, false, 0x49),
    km(0x0D, 0x24, false, 0x4A),
    km(0x0E, 0x25, false, 0x4B),
    km(0x0F, 0x26, false, 0x4C),
    km(0x10, 0x32, false, 0x4D),
    km(0x11, 0x31, false, 0x4E),
    km(0x12, 0x18, false, 0x4F),
    km(0x13, 0x19, false, 0x50),
    km(0x14, 0x10, false, 0x51),
    km(0x15, 0x13, false, 0x52),
    km(0x16, 0x1F, false, 0x53),
    km(0x17, 0x14, false, 0x54),
    km(0x18, 0x16, false, 0x55),
    km(0x19, 0x2F, false, 0x56),
    km(0x1A, 0x11, false, 0x57),
    km(0x1B, 0x2D, false, 0x58),
    km(0x1C, 0x15, false, 0x59),
    km(0x1D, 0x2C, false, 0x5A),
    // ---- 1..9, 0 (0x1E..=0x27) ---------------------------------------------
    km(0x1E, 0x02, false, 0x31),
    km(0x1F, 0x03, false, 0x32),
    km(0x20, 0x04, false, 0x33),
    km(0x21, 0x05, false, 0x34),
    km(0x22, 0x06, false, 0x35),
    km(0x23, 0x07, false, 0x36),
    km(0x24, 0x08, false, 0x37),
    km(0x25, 0x09, false, 0x38),
    km(0x26, 0x0A, false, 0x39),
    km(0x27, 0x0B, false, 0x30),
    // ---- Editing / whitespace / punctuation (0x28..=0x39) ------------------
    km(0x28, 0x1C, false, 0x0D), // Enter
    km(0x29, 0x01, false, 0x1B), // Esc
    km(0x2A, 0x0E, false, 0x08), // Backspace
    km(0x2B, 0x0F, false, 0x09), // Tab
    km(0x2C, 0x39, false, 0x20), // Space
    km(0x2D, 0x0C, false, 0xBD), // - _
    km(0x2E, 0x0D, false, 0xBB), // = +
    km(0x2F, 0x1A, false, 0xDB), // [ {
    km(0x30, 0x1B, false, 0xDD), // ] }
    km(0x31, 0x2B, false, 0xDC), // \ |
    km(0x33, 0x27, false, 0xBA), // ; :
    km(0x34, 0x28, false, 0xDE), // ' "
    km(0x35, 0x29, false, 0xC0), // ` ~
    km(0x36, 0x33, false, 0xBC), // , <
    km(0x37, 0x34, false, 0xBE), // . >
    km(0x38, 0x35, false, 0xBF), // / ?
    km(0x39, 0x3A, false, 0x14), // Caps Lock
    // ---- F1..F12 (0x3A..=0x45) ---------------------------------------------
    km(0x3A, 0x3B, false, 0x70),
    km(0x3B, 0x3C, false, 0x71),
    km(0x3C, 0x3D, false, 0x72),
    km(0x3D, 0x3E, false, 0x73),
    km(0x3E, 0x3F, false, 0x74),
    km(0x3F, 0x40, false, 0x75),
    km(0x40, 0x41, false, 0x76),
    km(0x41, 0x42, false, 0x77),
    km(0x42, 0x43, false, 0x78),
    km(0x43, 0x44, false, 0x79),
    km(0x44, 0x57, false, 0x7A),
    km(0x45, 0x58, false, 0x7B),
    // ---- Navigation cluster (0x46..=0x52), all E0 except Scroll/Pause -------
    km(0x46, 0x37, true, 0x2C),  // PrintScreen
    km(0x47, 0x46, false, 0x91), // Scroll Lock
    km(0x48, 0x45, false, 0x13), // Pause
    km(0x49, 0x52, true, 0x2D),  // Insert
    km(0x4A, 0x47, true, 0x24),  // Home
    km(0x4B, 0x49, true, 0x21),  // Page Up
    km(0x4C, 0x53, true, 0x2E),  // Delete
    km(0x4D, 0x4F, true, 0x23),  // End
    km(0x4E, 0x51, true, 0x22),  // Page Down
    km(0x4F, 0x4D, true, 0x27),  // Right
    km(0x50, 0x4B, true, 0x25),  // Left
    km(0x51, 0x50, true, 0x28),  // Down
    km(0x52, 0x48, true, 0x26),  // Up
    // ---- Keypad (0x53..=0x63) ---------------------------------------------
    km(0x53, 0x45, false, 0x90), // Num Lock
    km(0x54, 0x35, true, 0x6F),  // KP /
    km(0x55, 0x37, false, 0x6A), // KP *
    km(0x56, 0x4A, false, 0x6D), // KP -
    km(0x57, 0x4E, false, 0x6B), // KP +
    km(0x58, 0x1C, true, 0x0D),  // KP Enter
    km(0x59, 0x4F, false, 0x61), // KP 1
    km(0x5A, 0x50, false, 0x62), // KP 2
    km(0x5B, 0x51, false, 0x63), // KP 3
    km(0x5C, 0x4B, false, 0x64), // KP 4
    km(0x5D, 0x4C, false, 0x65), // KP 5
    km(0x5E, 0x4D, false, 0x66), // KP 6
    km(0x5F, 0x47, false, 0x67), // KP 7
    km(0x60, 0x48, false, 0x68), // KP 8
    km(0x61, 0x49, false, 0x69), // KP 9
    km(0x62, 0x52, false, 0x60), // KP 0
    km(0x63, 0x53, false, 0x6E), // KP .
    // ---- Modifiers (0xE0..=0xE7) ------------------------------------------
    km(0xE0, 0x1D, false, 0xA2), // Left Ctrl
    km(0xE1, 0x2A, false, 0xA0), // Left Shift
    km(0xE2, 0x38, false, 0xA4), // Left Alt
    km(0xE3, 0x5B, true, 0x5B),  // Left Win
    km(0xE4, 0x1D, true, 0xA3),  // Right Ctrl
    km(0xE5, 0x36, false, 0xA1), // Right Shift
    km(0xE6, 0x38, true, 0xA5),  // Right Alt (AltGr)
    km(0xE7, 0x5C, true, 0x5C),  // Right Win
];

/// Const constructor for the table.
const fn km(hid: u16, scancode: u8, extended: bool, vk: u16) -> KeyMap {
    KeyMap {
        hid,
        scancode,
        extended,
        vk,
    }
}

/// HID usages that are modifier keys (`0xE0..=0xE7`).
pub const MODIFIER_USAGES: std::ops::RangeInclusive<u16> = 0xE0..=0xE7;

/// Well-known usages used in code (so nobody types magic numbers).
pub mod usage {
    /// `A` — first letter.
    pub const A: u16 = 0x04;
    /// `Z` — last letter.
    pub const Z: u16 = 0x1D;
    /// `1`.
    pub const DIGIT_1: u16 = 0x1E;
    /// `0`.
    pub const DIGIT_0: u16 = 0x27;
    /// Enter / Return.
    pub const ENTER: u16 = 0x28;
    /// Escape.
    pub const ESCAPE: u16 = 0x29;
    /// Backspace.
    pub const BACKSPACE: u16 = 0x2A;
    /// Tab.
    pub const TAB: u16 = 0x2B;
    /// Space.
    pub const SPACE: u16 = 0x2C;
    /// F1.
    pub const F1: u16 = 0x3A;
    /// F12.
    pub const F12: u16 = 0x45;
    /// Arrow up.
    pub const UP: u16 = 0x52;
    /// Left Ctrl.
    pub const LEFT_CTRL: u16 = 0xE0;
    /// Left Shift.
    pub const LEFT_SHIFT: u16 = 0xE1;
    /// Left Alt.
    pub const LEFT_ALT: u16 = 0xE2;
    /// Left Windows key.
    pub const LEFT_GUI: u16 = 0xE3;
    /// Right Ctrl.
    pub const RIGHT_CTRL: u16 = 0xE4;
    /// Right Shift.
    pub const RIGHT_SHIFT: u16 = 0xE5;
    /// Right Alt.
    pub const RIGHT_ALT: u16 = 0xE6;
    /// Right Windows key.
    pub const RIGHT_GUI: u16 = 0xE7;
}

/// Look up a HID usage.
///
/// Returns `None` for usages the table does not cover (unknown keys are ignored
/// by the host, never guessed).
pub fn lookup(hid_usage: u16) -> Option<&'static KeyMap> {
    KEYMAP
        .binary_search_by_key(&hid_usage, |m| m.hid)
        .ok()
        .map(|i| &KEYMAP[i])
}

/// Shortcut: `(scancode, extended)` for a HID usage.
pub fn scancode(hid_usage: u16) -> Option<(u8, bool)> {
    lookup(hid_usage).map(|m| (m.scancode, m.extended))
}

/// `true` when the usage is one of the eight modifier keys.
pub fn is_modifier(hid_usage: u16) -> bool {
    MODIFIER_USAGES.contains(&hid_usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Independent reference table (written by hand from the HID 1.11 usage
    /// table and the PS/2 set-1 scan-code table) — the test compares the
    /// shipped table against this, not against itself.
    const REFERENCE: &[(u16, u8, bool, u16)] = &[
        (0x04, 0x1E, false, 0x41),
        (0x05, 0x30, false, 0x42),
        (0x06, 0x2E, false, 0x43),
        (0x07, 0x20, false, 0x44),
        (0x08, 0x12, false, 0x45),
        (0x09, 0x21, false, 0x46),
        (0x0A, 0x22, false, 0x47),
        (0x0B, 0x23, false, 0x48),
        (0x0C, 0x17, false, 0x49),
        (0x0D, 0x24, false, 0x4A),
        (0x0E, 0x25, false, 0x4B),
        (0x0F, 0x26, false, 0x4C),
        (0x10, 0x32, false, 0x4D),
        (0x11, 0x31, false, 0x4E),
        (0x12, 0x18, false, 0x4F),
        (0x13, 0x19, false, 0x50),
        (0x14, 0x10, false, 0x51),
        (0x15, 0x13, false, 0x52),
        (0x16, 0x1F, false, 0x53),
        (0x17, 0x14, false, 0x54),
        (0x18, 0x16, false, 0x55),
        (0x19, 0x2F, false, 0x56),
        (0x1A, 0x11, false, 0x57),
        (0x1B, 0x2D, false, 0x58),
        (0x1C, 0x15, false, 0x59),
        (0x1D, 0x2C, false, 0x5A),
        (0x1E, 0x02, false, 0x31),
        (0x1F, 0x03, false, 0x32),
        (0x20, 0x04, false, 0x33),
        (0x21, 0x05, false, 0x34),
        (0x22, 0x06, false, 0x35),
        (0x23, 0x07, false, 0x36),
        (0x24, 0x08, false, 0x37),
        (0x25, 0x09, false, 0x38),
        (0x26, 0x0A, false, 0x39),
        (0x27, 0x0B, false, 0x30),
        (0x28, 0x1C, false, 0x0D),
        (0x29, 0x01, false, 0x1B),
        (0x2A, 0x0E, false, 0x08),
        (0x2B, 0x0F, false, 0x09),
        (0x2C, 0x39, false, 0x20),
        (0x2D, 0x0C, false, 0xBD),
        (0x2E, 0x0D, false, 0xBB),
        (0x2F, 0x1A, false, 0xDB),
        (0x30, 0x1B, false, 0xDD),
        (0x31, 0x2B, false, 0xDC),
        (0x33, 0x27, false, 0xBA),
        (0x34, 0x28, false, 0xDE),
        (0x35, 0x29, false, 0xC0),
        (0x36, 0x33, false, 0xBC),
        (0x37, 0x34, false, 0xBE),
        (0x38, 0x35, false, 0xBF),
        (0x39, 0x3A, false, 0x14),
        (0x3A, 0x3B, false, 0x70),
        (0x3B, 0x3C, false, 0x71),
        (0x3C, 0x3D, false, 0x72),
        (0x3D, 0x3E, false, 0x73),
        (0x3E, 0x3F, false, 0x74),
        (0x3F, 0x40, false, 0x75),
        (0x40, 0x41, false, 0x76),
        (0x41, 0x42, false, 0x77),
        (0x42, 0x43, false, 0x78),
        (0x43, 0x44, false, 0x79),
        (0x44, 0x57, false, 0x7A),
        (0x45, 0x58, false, 0x7B),
        (0x46, 0x37, true, 0x2C),
        (0x47, 0x46, false, 0x91),
        (0x48, 0x45, false, 0x13),
        (0x49, 0x52, true, 0x2D),
        (0x4A, 0x47, true, 0x24),
        (0x4B, 0x49, true, 0x21),
        (0x4C, 0x53, true, 0x2E),
        (0x4D, 0x4F, true, 0x23),
        (0x4E, 0x51, true, 0x22),
        (0x4F, 0x4D, true, 0x27),
        (0x50, 0x4B, true, 0x25),
        (0x51, 0x50, true, 0x28),
        (0x52, 0x48, true, 0x26),
        (0x53, 0x45, false, 0x90),
        (0x54, 0x35, true, 0x6F),
        (0x55, 0x37, false, 0x6A),
        (0x56, 0x4A, false, 0x6D),
        (0x57, 0x4E, false, 0x6B),
        (0x58, 0x1C, true, 0x0D),
        (0x59, 0x4F, false, 0x61),
        (0x5A, 0x50, false, 0x62),
        (0x5B, 0x51, false, 0x63),
        (0x5C, 0x4B, false, 0x64),
        (0x5D, 0x4C, false, 0x65),
        (0x5E, 0x4D, false, 0x66),
        (0x5F, 0x47, false, 0x67),
        (0x60, 0x48, false, 0x68),
        (0x61, 0x49, false, 0x69),
        (0x62, 0x52, false, 0x60),
        (0x63, 0x53, false, 0x6E),
        (0xE0, 0x1D, false, 0xA2),
        (0xE1, 0x2A, false, 0xA0),
        (0xE2, 0x38, false, 0xA4),
        (0xE3, 0x5B, true, 0x5B),
        (0xE4, 0x1D, true, 0xA3),
        (0xE5, 0x36, false, 0xA1),
        (0xE6, 0x38, true, 0xA5),
        (0xE7, 0x5C, true, 0x5C),
    ];

    #[test]
    fn the_table_matches_the_reference_for_every_entry() {
        assert!(
            REFERENCE.len() >= 40,
            "reference table only has {} entries",
            REFERENCE.len()
        );
        assert_eq!(
            KEYMAP.len(),
            REFERENCE.len(),
            "shipped table has {} entries, reference has {}",
            KEYMAP.len(),
            REFERENCE.len()
        );
        for (i, (hid, sc, ext, vk)) in REFERENCE.iter().enumerate() {
            let m = &KEYMAP[i];
            assert_eq!(
                (m.hid, m.scancode, m.extended, m.vk),
                (*hid, *sc, *ext, *vk),
                "row {i} (hid 0x{hid:02X}) differs"
            );
        }
    }

    #[test]
    fn the_table_is_sorted_and_unique() {
        for pair in KEYMAP.windows(2) {
            assert!(
                pair[0].hid < pair[1].hid,
                "table not sorted: 0x{:02X} then 0x{:02X}",
                pair[0].hid,
                pair[1].hid
            );
        }
    }

    #[test]
    fn covers_the_required_keys() {
        for usage_id in [
            usage::A,
            usage::Z,
            usage::DIGIT_1,
            usage::DIGIT_0,
            usage::ENTER,
            usage::ESCAPE,
            usage::TAB,
            usage::BACKSPACE,
            usage::SPACE,
            usage::F1,
            usage::F12,
            usage::UP,
            usage::LEFT_CTRL,
            usage::LEFT_SHIFT,
            usage::LEFT_ALT,
            usage::RIGHT_GUI,
        ] {
            assert!(lookup(usage_id).is_some(), "missing 0x{usage_id:02X}");
        }
        // Home/End/PgUp/PgDn/Delete + all twelve arrows/modifiers.
        for hid in 0x49..=0x52u16 {
            assert!(lookup(hid).is_some(), "navigation 0x{hid:02X} missing");
        }
    }

    #[test]
    fn spot_checks_against_windows_documentation() {
        let enter = lookup(usage::ENTER).unwrap();
        assert_eq!(
            (enter.scancode, enter.vk, enter.extended),
            (0x1C, 0x0D, false)
        );

        let up = lookup(usage::UP).unwrap();
        assert_eq!((up.scancode, up.vk, up.extended), (0x48, 0x26, true));

        let a = lookup(usage::A).unwrap();
        assert_eq!((a.scancode, a.vk), (0x1E, 0x41));

        let left_alt = lookup(usage::LEFT_ALT).unwrap();
        assert_eq!(
            (left_alt.scancode, left_alt.vk, left_alt.extended),
            (0x38, 0xA4, false)
        );

        let right_alt = lookup(usage::RIGHT_ALT).unwrap();
        assert_eq!(
            (right_alt.scancode, right_alt.vk, right_alt.extended),
            (0x38, 0xA5, true)
        );

        let kp_enter = lookup(0x58).unwrap();
        assert_eq!((kp_enter.scancode, kp_enter.extended), (0x1C, true));

        let f12 = lookup(usage::F12).unwrap();
        assert_eq!((f12.scancode, f12.vk), (0x58, 0x7B));
    }

    #[test]
    fn unknown_usages_are_none_not_a_guess() {
        assert!(lookup(0x00).is_none());
        assert!(lookup(0x32).is_none(), "Non-US # is not in the table");
        assert!(lookup(0x80).is_none(), "volume keys are not mapped yet");
        assert!(lookup(0xFFFF).is_none());
        assert!(scancode(0x1234).is_none());
    }

    #[test]
    fn scancode_shortcut_agrees_with_lookup() {
        assert_eq!(scancode(usage::ENTER), Some((0x1C, false)));
        assert_eq!(scancode(usage::UP), Some((0x48, true)));
        assert_eq!(scancode(usage::LEFT_SHIFT), Some((0x2A, false)));
    }

    #[test]
    fn modifiers_are_exactly_the_last_eight() {
        for hid in 0xE0..=0xE7u16 {
            assert!(is_modifier(hid), "0x{hid:02X} should be a modifier");
            assert!(lookup(hid).is_some());
        }
        assert!(!is_modifier(usage::A));
        assert!(!is_modifier(0xDF));
        assert!(!is_modifier(0xE8));
        assert!(!is_modifier(0xE8));
    }
}
