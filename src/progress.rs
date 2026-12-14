//! Microsoft Freehand's progress reminder (runtime/progress.py): a bounded nudge when an interactive
//! agent has gone several responses or a minute without saying anything to the person.
use std::time::{Duration, Instant};

pub const REMINDER: &str = "[harness] The user hasn't heard from you in a while. As you continue, keep them updated when there's something to tell: a finding, a change of plan, or a blocker. One short sentence is enough; don't narrate internal deliberation or invent progress. If work remains, include the update with your next tool call in the same response.";
const SILENT_RESPONSES: u32 = 5;
const SILENT: Duration = Duration::from_secs(60);
const MAX_REMINDERS: u32 = 3;

/// One user turn's silence budget. Tool output and reasoning are not user-facing progress reports.
pub struct Reminder {
    since: Instant,
    silent: u32,
    pub sent: u32,
}

impl Reminder {
    pub fn new() -> Self {
        Self {
            since: Instant::now(),
            silent: 0,
            sent: 0,
        }
    }

    pub fn observe(&mut self, text: &str) {
        if text.trim().is_empty() {
            self.silent += 1;
        } else {
            self.since = Instant::now();
            self.silent = 0;
            self.sent = 0;
        }
    }

    pub fn note(&mut self) -> Option<&'static str> {
        self.due(Instant::now()).then_some(REMINDER)
    }

    fn due(&mut self, now: Instant) -> bool {
        if self.silent == 0 || self.sent >= MAX_REMINDERS {
            return false;
        }
        if self.silent < SILENT_RESPONSES && now.duration_since(self.since) < SILENT {
            return false;
        }
        self.sent += 1;
        // Re-arm from this reminder, not from the original update, so time-based reminders cannot pile up.
        self.silent = 0;
        self.since = now;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_after_five_silent_responses_and_caps_at_three() {
        let mut r = Reminder::new();
        let now = r.since;
        let mut fired = 0;
        for _ in 0..40 {
            r.observe("");
            fired += u32::from(r.due(now));
        }
        assert_eq!(fired, MAX_REMINDERS);
        r.observe("Found it.");
        assert_eq!(r.sent, 0);
        assert!(!r.due(now), "no reminder right after an update");
    }

    #[test]
    fn fires_after_a_silent_minute() {
        let mut r = Reminder::new();
        r.observe("");
        assert!(!r.due(r.since));
        assert!(r.due(r.since + SILENT));
    }
}
