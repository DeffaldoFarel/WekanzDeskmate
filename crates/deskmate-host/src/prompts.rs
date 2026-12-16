//! U-2 — the text and structure behind the consent dialog and the tray menu.
//!
//! Pure and platform independent so the wording, the countdown and the menu
//! rules are unit-tested; `ui` only paints them and routes the clicks.

use std::time::Duration;

/// `123456789` → `123 456 789` (the way the consent dialog shows the ID).
/// Anything that is not 9 ASCII digits is returned unchanged.
pub fn group_id(id: &str) -> String {
    if id.len() == 9 && id.bytes().all(|b| b.is_ascii_digit()) {
        format!("{} {} {}", &id[0..3], &id[3..6], &id[6..9])
    } else {
        id.to_owned()
    }
}

/// The countdown line. Rounds *up*, so it never says "0 dtk" while time is
/// left and reaches "0 dtk" only when the dialog is about to deny.
pub fn countdown_label(remaining: Duration) -> String {
    let secs = remaining.as_millis().div_ceil(1000);
    format!("Ditolak otomatis dalam {secs} dtk")
}

/// Fraction of the budget still left, `0.0..=1.0` (the progress bar).
pub fn remaining_fraction(remaining: Duration, total: Duration) -> f32 {
    if total.is_zero() {
        return 0.0;
    }
    (remaining.as_secs_f32() / total.as_secs_f32()).clamp(0.0, 1.0)
}

/// What a tray-menu entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    /// Show the host window.
    Open,
    /// Stop the running session (H-8).
    Stop,
    /// Quit the host.
    Quit,
}

impl TrayCommand {
    /// `WM_COMMAND` id for the entry.
    pub fn id(self) -> usize {
        match self {
            TrayCommand::Open => 301,
            TrayCommand::Stop => 302,
            TrayCommand::Quit => 303,
        }
    }

    /// Inverse of [`TrayCommand::id`].
    pub fn from_id(id: usize) -> Option<Self> {
        [TrayCommand::Open, TrayCommand::Stop, TrayCommand::Quit]
            .into_iter()
            .find(|c| c.id() == id)
    }
}

/// One row of the tray menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayEntry {
    /// A greyed-out line of information.
    Status(String),
    /// A clickable command.
    Item {
        /// What it does.
        command: TrayCommand,
        /// Text shown.
        label: &'static str,
        /// `false` greys it out.
        enabled: bool,
    },
    /// A divider.
    Separator,
}

/// The tray's right-click menu for a host that is (not) serving a session.
/// "Stop Sesi" is only enabled while a session runs.
pub fn tray_menu(id: &str, busy: bool) -> Vec<TrayEntry> {
    vec![
        TrayEntry::Status(format!(
            "ID {} · {}",
            group_id(id),
            if busy { "Sedang dikendalikan" } else { "Siaga" }
        )),
        TrayEntry::Separator,
        TrayEntry::Item {
            command: TrayCommand::Open,
            label: "Buka jendela",
            enabled: true,
        },
        TrayEntry::Item {
            command: TrayCommand::Stop,
            label: "Stop sesi",
            enabled: busy,
        },
        TrayEntry::Separator,
        TrayEntry::Item {
            command: TrayCommand::Quit,
            label: "Keluar",
            enabled: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_grouped_by_three() {
        assert_eq!(group_id("123456789"), "123 456 789");
        assert_eq!(group_id("000000001"), "000 000 001");
        assert_eq!(group_id("unknown"), "unknown");
        assert_eq!(group_id("12345678"), "12345678");
        assert_eq!(group_id("12345678a"), "12345678a");
    }

    #[test]
    fn the_countdown_rounds_up_and_ends_at_zero() {
        assert_eq!(
            countdown_label(Duration::from_secs(30)),
            "Ditolak otomatis dalam 30 dtk"
        );
        assert_eq!(
            countdown_label(Duration::from_millis(29_001)),
            "Ditolak otomatis dalam 30 dtk"
        );
        assert_eq!(
            countdown_label(Duration::from_millis(100)),
            "Ditolak otomatis dalam 1 dtk"
        );
        assert_eq!(
            countdown_label(Duration::ZERO),
            "Ditolak otomatis dalam 0 dtk"
        );
    }

    #[test]
    fn the_progress_fraction_is_clamped() {
        let total = Duration::from_secs(30);
        assert_eq!(remaining_fraction(total, total), 1.0);
        assert!((remaining_fraction(Duration::from_secs(15), total) - 0.5).abs() < 1e-6);
        assert_eq!(remaining_fraction(Duration::ZERO, total), 0.0);
        assert_eq!(remaining_fraction(Duration::from_secs(99), total), 1.0);
        assert_eq!(remaining_fraction(total, Duration::ZERO), 0.0);
    }

    #[test]
    fn command_ids_round_trip_and_are_distinct() {
        let all = [TrayCommand::Open, TrayCommand::Stop, TrayCommand::Quit];
        for c in all {
            assert_eq!(TrayCommand::from_id(c.id()), Some(c));
        }
        assert_eq!(TrayCommand::from_id(0), None);
        assert_eq!(TrayCommand::from_id(201), None, "consent ids are separate");
        let mut ids: Vec<_> = all.iter().map(|c| c.id()).collect();
        ids.dedup();
        assert_eq!(ids.len(), 3);
    }

    fn stop_enabled(menu: &[TrayEntry]) -> bool {
        menu.iter()
            .find_map(|e| match e {
                TrayEntry::Item {
                    command: TrayCommand::Stop,
                    enabled,
                    ..
                } => Some(*enabled),
                _ => None,
            })
            .expect("menu has Stop")
    }

    #[test]
    fn stop_is_only_enabled_while_a_session_runs() {
        assert!(!stop_enabled(&tray_menu("123456789", false)));
        assert!(stop_enabled(&tray_menu("123456789", true)));
    }

    #[test]
    fn the_menu_always_offers_open_and_quit_and_names_the_state() {
        for busy in [false, true] {
            let menu = tray_menu("123456789", busy);
            let commands: Vec<_> = menu
                .iter()
                .filter_map(|e| match e {
                    TrayEntry::Item {
                        command, enabled, ..
                    } => Some((*command, *enabled)),
                    _ => None,
                })
                .collect();
            assert!(commands.contains(&(TrayCommand::Open, true)));
            assert!(commands.contains(&(TrayCommand::Quit, true)));
            let TrayEntry::Status(s) = &menu[0] else {
                panic!("first entry is the status line");
            };
            assert!(s.contains("123 456 789"));
            assert_eq!(s.contains("Sedang dikendalikan"), busy);
            assert_eq!(s.contains("Siaga"), !busy);
        }
    }
}
