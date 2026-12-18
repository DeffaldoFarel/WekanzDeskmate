//! H-10 — the "this PC is being controlled" indicator.
//!
//! Platform independent and pure: which state the host is in, the tray tooltip
//! for it, and the pixels of the tray icon. `ui` turns the pixels into an
//! `HICON` and pushes both to the Windows tray whenever the state changes, so
//! the owner can tell at a glance — even with the window hidden — that someone
//! is driving the machine.

/// Side of the generated tray icon, in pixels (Windows scales it down at
/// 100% DPI and uses it as-is at higher DPI).
pub const ICON_SIZE: usize = 32;

/// What the tray shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indicator {
    /// Waiting for a viewer.
    Ready,
    /// A viewer is connected and may be controlling the PC.
    Controlled,
}

impl Indicator {
    /// The state for a host whose `is_busy()` is `busy`.
    pub fn from_busy(busy: bool) -> Self {
        if busy { Self::Controlled } else { Self::Ready }
    }

    /// Tray tooltip (UI language: Indonesian). Windows caps it at 127 UTF-16
    /// units, which these stay well under.
    pub fn tooltip(self, id: &str) -> String {
        match self {
            Self::Ready => format!("Wekanz Deskmate — ID {id} · Ready"),
            Self::Controlled => format!("Wekanz Deskmate — ID {id} · UNDER REMOTE CONTROL"),
        }
    }

    /// Disc colour as `0xRRGGBB`: green when ready, red when controlled.
    pub fn color(self) -> u32 {
        match self {
            Self::Ready => 0x16A34A,
            Self::Controlled => 0xDC2626,
        }
    }

    /// The icon as `ICON_SIZE`² BGRA pixels (row-major, top row first): the
    /// Wekanz Deskmate "DM" logo (`assets/tray_logo.bgra`, 32×32, already
    /// BGRA) with a small status badge in the bottom-right corner — green
    /// when ready, red when controlled (the controlled badge also adds a
    /// white core so the two differ by shape too, not by colour alone).
    pub fn icon_bgra(self) -> Vec<u8> {
        let mut px = LOGO.to_vec();
        let c = self.color();
        let (r, g, b) = ((c >> 16) as u8, (c >> 8) as u8, c as u8);
        // Badge disc in the bottom-right corner: centre (24.5, 24.5), r 6.5.
        let cx = 24.5_f32;
        let cy = 24.5_f32;
        let radius = 6.5_f32;
        let core = 2.5_f32;
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                if d > radius + 0.5 {
                    continue;
                }
                let alpha = ((radius + 0.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
                let white = self == Self::Controlled && d <= core;
                let (pr, pg, pb) = if white { (255, 255, 255) } else { (r, g, b) };
                let i = (y * ICON_SIZE + x) * 4;
                // Straight alpha blend over the logo pixel beneath the badge.
                let a = alpha as u32;
                let inv = 255 - a;
                px[i] = ((pb as u32 * a + px[i] as u32 * inv) / 255) as u8;
                px[i + 1] = ((pg as u32 * a + px[i + 1] as u32 * inv) / 255) as u8;
                px[i + 2] = ((pr as u32 * a + px[i + 2] as u32 * inv) / 255) as u8;
                px[i + 3] = 255;
            }
        }
        px
    }
}

/// The 32×32 Wekanz Deskmate logo as BGRA, embedded at compile time.
const LOGO: &[u8] = include_bytes!("../assets/tray_logo.bgra");

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(px: &[u8], x: usize, y: usize) -> [u8; 4] {
        let i = (y * ICON_SIZE + x) * 4;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    }

    #[test]
    fn busy_maps_to_the_controlled_state() {
        assert_eq!(Indicator::from_busy(false), Indicator::Ready);
        assert_eq!(Indicator::from_busy(true), Indicator::Controlled);
    }

    #[test]
    fn the_tooltip_names_the_id_and_the_state() {
        let ready = Indicator::Ready.tooltip("123456789");
        let busy = Indicator::Controlled.tooltip("123456789");
        assert!(ready.contains("123456789") && ready.contains("Ready"));
        assert!(busy.contains("123456789") && busy.contains("UNDER REMOTE CONTROL"));
        assert_ne!(ready, busy);
        // Windows truncates `szTip` at 127 UTF-16 units.
        assert!(busy.encode_utf16().count() < 127);
    }

    #[test]
    fn the_icon_is_a_full_size_bgra_bitmap_with_the_logo_underneath() {
        for s in [Indicator::Ready, Indicator::Controlled] {
            let px = s.icon_bgra();
            assert_eq!(px.len(), ICON_SIZE * ICON_SIZE * 4);
            // The logo fills the icon (opaque); the top-left corner shows the
            // pale #F5F5F5 background, not the old transparent disc corner.
            assert_eq!(pixel(&px, 0, 0)[3], 255);
        }
    }

    #[test]
    fn ready_has_a_green_badge_on_the_logo() {
        let px = Indicator::Ready.icon_bgra();
        // Badge centre (24, 24) is the solid green 0x16A34A (BGRA).
        assert_eq!(pixel(&px, 24, 24), [0x4A, 0xA3, 0x16, 255]);
        // The logo's centre pixel is untouched (not the badge colour).
        assert_ne!(pixel(&px, 16, 16), [0x4A, 0xA3, 0x16, 255]);
    }

    #[test]
    fn controlled_has_a_red_badge_with_a_white_core() {
        let px = Indicator::Controlled.icon_bgra();
        assert_eq!(pixel(&px, 24, 24), [255, 255, 255, 255], "white core");
        // Off-centre but inside the badge: the red body (0xDC2626 as BGRA).
        assert_eq!(pixel(&px, 25, 19), [0x26, 0x26, 0xDC, 255]);
    }

    #[test]
    fn the_two_states_never_look_the_same() {
        assert_ne!(
            Indicator::Ready.icon_bgra(),
            Indicator::Controlled.icon_bgra()
        );
        assert_ne!(Indicator::Ready.color(), Indicator::Controlled.color());
    }
}
