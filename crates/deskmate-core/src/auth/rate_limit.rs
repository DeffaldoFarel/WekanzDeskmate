//! Per-actempt throttling for the unattended password (F1-4, X-4
//! `rate_limited`, `docs/protocol.md` §4.2, §10).
//!
//! Rules from the protocol doc:
//!
//! * `PASSWORD_MAX_ATTEMPTS = 5` failures per ID within `WINDOW_SECS = 60`;
//! * the 6th attempt is refused with `rate_limited` and a `LOCKOUT_SECS = 60`
//!   lockout;
//! * after the lockout the ID gets a fresh allowance.
//!
//! The clock is **injected** (`now_secs: u64`) rather than read from the
//! system, so the whole state machine is testable without sleeping.

use std::collections::HashMap;

/// Failures allowed inside one window.
pub const MAX_ATTEMPTS: u8 = 5;
/// Window length in seconds.
pub const WINDOW_SECS: u64 = 60;
/// Lockout length after the last allowed failure, in seconds.
pub const LOCKOUT_SECS: u64 = 60;

/// Result of an attempt check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// May try to authenticate.
    Allowed {
        /// Password attempts left in this window, after which a lockout starts.
        attempts_left: u8,
    },
    /// Locked out until `now + lockout_s`.
    Locked {
        /// Seconds until the next attempt is allowed (1..=LOCKOUT_SECS).
        lockout_s: u16,
    },
}

impl Verdict {
    /// `true` when authentication may proceed.
    pub fn is_allowed(self) -> bool {
        matches!(self, Verdict::Allowed { .. })
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u8,
    window_start: u64,
    locked_until: u64,
}

/// Failures and lockouts, one entry per device ID.
#[derive(Debug, Default, Clone)]
pub struct RateLimiter {
    entries: HashMap<String, Entry>,
}

impl RateLimiter {
    /// Empty limiter.
    pub fn new() -> RateLimiter {
        RateLimiter::default()
    }

    /// May this ID attempt a password check at `now_secs`?
    pub fn check(&mut self, id: &str, now_secs: u64) -> Verdict {
        let Some(entry) = self.entries.get_mut(id) else {
            return Verdict::Allowed {
                attempts_left: MAX_ATTEMPTS,
            };
        };

        if entry.locked_until > now_secs {
            let lockout_s = (entry.locked_until - now_secs).min(LOCKOUT_SECS) as u16;
            return Verdict::Locked { lockout_s };
        }

        // A finished lockout (or an idle window) starts fresh.
        if entry.locked_until != 0 && now_secs >= entry.locked_until {
            entry.failures = 0;
            entry.window_start = now_secs;
            entry.locked_until = 0;
        } else if now_secs.saturating_sub(entry.window_start) >= WINDOW_SECS {
            entry.failures = 0;
            entry.window_start = now_secs;
        }

        Verdict::Allowed {
            attempts_left: MAX_ATTEMPTS.saturating_sub(entry.failures),
        }
    }

    /// Record one wrong password at `now_secs`. Returns the verdict that
    /// applies **after** this failure (so the last allowed failure returns
    /// `Locked`).
    pub fn record_failure(&mut self, id: &str, now_secs: u64) -> Verdict {
        let entry = self.entries.entry(id.to_owned()).or_insert(Entry {
            failures: 0,
            window_start: now_secs,
            locked_until: 0,
        });

        if entry.locked_until > now_secs {
            let lockout_s = (entry.locked_until - now_secs).min(LOCKOUT_SECS) as u16;
            return Verdict::Locked { lockout_s };
        }
        if entry.locked_until != 0 && now_secs >= entry.locked_until {
            entry.failures = 0;
            entry.window_start = now_secs;
            entry.locked_until = 0;
        } else if now_secs.saturating_sub(entry.window_start) >= WINDOW_SECS {
            entry.failures = 0;
            entry.window_start = now_secs;
        }

        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= MAX_ATTEMPTS {
            entry.failures = 0;
            entry.locked_until = now_secs + LOCKOUT_SECS;
            return Verdict::Locked {
                lockout_s: LOCKOUT_SECS as u16,
            };
        }
        Verdict::Allowed {
            attempts_left: MAX_ATTEMPTS - entry.failures,
        }
    }

    /// Record a successful password check: clears the ID's history.
    pub fn record_success(&mut self, id: &str) {
        self.entries.remove(id);
    }

    /// Forget everything (used when the password changes).
    pub fn reset(&mut self) {
        self.entries.clear();
    }

    /// How many IDs currently have state (diagnostics/tests).
    pub fn tracked_ids(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "123456789";
    const OTHER: &str = "999999999";

    #[test]
    fn fresh_id_is_allowed_with_five_attempts() {
        let mut rl = RateLimiter::new();
        assert_eq!(rl.check(ID, 1000), Verdict::Allowed { attempts_left: 5 });
        assert!(rl.check(ID, 1000).is_allowed());
    }

    #[test]
    fn attempts_left_counts_down() {
        let mut rl = RateLimiter::new();
        assert_eq!(
            rl.record_failure(ID, 1000),
            Verdict::Allowed { attempts_left: 4 }
        );
        assert_eq!(rl.check(ID, 1001), Verdict::Allowed { attempts_left: 4 });
        assert_eq!(
            rl.record_failure(ID, 1002),
            Verdict::Allowed { attempts_left: 3 }
        );
        assert_eq!(
            rl.record_failure(ID, 1003),
            Verdict::Allowed { attempts_left: 2 }
        );
        assert_eq!(
            rl.record_failure(ID, 1004),
            Verdict::Allowed { attempts_left: 1 }
        );
    }

    #[test]
    fn fifth_failure_locks_for_sixty_seconds() {
        let mut rl = RateLimiter::new();
        for i in 0..4 {
            assert!(rl.record_failure(ID, 1000 + i).is_allowed());
        }
        assert_eq!(
            rl.record_failure(ID, 1004),
            Verdict::Locked { lockout_s: 60 },
            "the 5th failure starts the lockout"
        );
        // 6th attempt is refused.
        assert_eq!(rl.check(ID, 1005), Verdict::Locked { lockout_s: 59 });
        // At 1064 exactly the lockout has expired (locked_until == now).
        assert_eq!(rl.check(ID, 1063), Verdict::Locked { lockout_s: 1 });
        assert_eq!(rl.check(ID, 1064), Verdict::Allowed { attempts_left: 5 });
    }

    #[test]
    fn after_the_lockout_the_id_gets_a_fresh_allowance() {
        let mut rl = RateLimiter::new();
        for i in 0..5 {
            rl.record_failure(ID, 1000 + i);
        }
        // Locked until 1064 + 60? No: lockout starts at the 5th failure (1004) → 1064.
        assert_eq!(rl.check(ID, 1065), Verdict::Allowed { attempts_left: 5 });
        assert_eq!(
            rl.record_failure(ID, 1066),
            Verdict::Allowed { attempts_left: 4 }
        );
    }

    #[test]
    fn a_success_clears_the_failures() {
        let mut rl = RateLimiter::new();
        rl.record_failure(ID, 1000);
        rl.record_failure(ID, 1001);
        rl.record_success(ID);
        assert_eq!(rl.check(ID, 1002), Verdict::Allowed { attempts_left: 5 });
        assert_eq!(rl.tracked_ids(), 0);
    }

    #[test]
    fn failures_outside_the_window_do_not_accumulate() {
        let mut rl = RateLimiter::new();
        rl.record_failure(ID, 1000);
        rl.record_failure(ID, 1001);
        // Next failure is 61 s after the first → new window.
        assert_eq!(rl.check(ID, 1061), Verdict::Allowed { attempts_left: 5 });
        assert_eq!(
            rl.record_failure(ID, 1061),
            Verdict::Allowed { attempts_left: 4 }
        );
    }

    #[test]
    fn ids_are_independent() {
        let mut rl = RateLimiter::new();
        for i in 0..5 {
            rl.record_failure(ID, 1000 + i);
        }
        assert!(rl.check(ID, 1005).is_locked_for(59));
        assert_eq!(rl.check(OTHER, 1005), Verdict::Allowed { attempts_left: 5 });
        assert_eq!(rl.tracked_ids(), 1);
    }

    #[test]
    fn repeated_calls_during_lockout_do_not_extend_it() {
        let mut rl = RateLimiter::new();
        for i in 0..5 {
            rl.record_failure(ID, 1000 + i);
        }
        let before = rl.check(ID, 1010);
        let again = rl.check(ID, 1020);
        assert_eq!(before, Verdict::Locked { lockout_s: 54 });
        assert_eq!(again, Verdict::Locked { lockout_s: 44 });
        // At 1064 exactly it is still locked (lockout_s would be 0 → allowed).
        assert!(!rl.check(ID, 1063).is_allowed());
        assert!(rl.check(ID, 1064).is_allowed());
    }

    #[test]
    fn a_second_wave_of_failures_after_lockout_locks_again() {
        let mut rl = RateLimiter::new();
        for i in 0..5 {
            rl.record_failure(ID, 1000 + i);
        }
        // After the lockout: 5 more failures → lockout again.
        for i in 0..4 {
            assert!(rl.record_failure(ID, 1100 + i).is_allowed());
        }
        assert_eq!(
            rl.record_failure(ID, 1104),
            Verdict::Locked { lockout_s: 60 }
        );
    }

    #[test]
    fn reset_forgets_everything() {
        let mut rl = RateLimiter::new();
        for i in 0..5 {
            rl.record_failure(ID, 1000 + i);
        }
        rl.reset();
        assert_eq!(rl.check(ID, 1005), Verdict::Allowed { attempts_left: 5 });
        assert_eq!(rl.tracked_ids(), 0);
    }

    #[test]
    fn failure_recorded_during_lockout_does_not_change_the_deadline() {
        let mut rl = RateLimiter::new();
        for i in 0..5 {
            rl.record_failure(ID, 1000 + i);
        }
        let verdict = rl.record_failure(ID, 1030);
        assert_eq!(verdict, Verdict::Locked { lockout_s: 34 });
    }

    /// Small test-only helper to make assertions readable.
    impl Verdict {
        fn is_locked_for(self, seconds: u16) -> bool {
            matches!(self, Verdict::Locked { lockout_s } if lockout_s == seconds)
        }
    }
}
