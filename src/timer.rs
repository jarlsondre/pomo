//! Pure pomodoro session state machine. No side effects, no wall clock —
//! callers pass `Instant`s in, which keeps every transition unit-testable.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Work,
    ShortBreak,
    LongBreak,
}

/// Interval lengths and the long-break cadence for one session.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub work: Duration,
    pub short_break: Duration,
    pub long_break: Duration,
    /// Work sessions between long breaks; 0 disables long breaks entirely.
    pub sessions_before_long_break: u32,
}

#[derive(Debug)]
pub struct Session {
    pub project: String,
    pub phase: Phase,
    /// Completed work intervals so far.
    pub work_done: u32,
    plan: Plan,
    phase_started: Instant,
    /// While `Some`, the work phase is running in overtime: a short
    /// user-chosen extension instead of the plan's full work length.
    extension: Option<Duration>,
    /// While `Some`, the countdown is frozen at this instant.
    paused_at: Option<Instant>,
}

impl Session {
    pub fn new(project: String, plan: Plan, now: Instant) -> Self {
        Self {
            project,
            phase: Phase::Work,
            work_done: 0,
            plan,
            phase_started: now,
            extension: None,
            paused_at: None,
        }
    }

    /// The clock the countdown sees: frozen at the pause instant while
    /// paused, real time otherwise.
    fn effective_now(&self, now: Instant) -> Instant {
        self.paused_at.unwrap_or(now)
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Freeze the countdown. No-op if already paused.
    pub fn pause(&mut self, now: Instant) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now);
        }
    }

    /// Unfreeze: the time spent paused doesn't count against the phase.
    pub fn resume(&mut self, now: Instant) {
        if let Some(paused_at) = self.paused_at.take() {
            self.phase_started += now.saturating_duration_since(paused_at);
        }
    }

    pub fn phase_len(&self) -> Duration {
        match self.phase {
            Phase::Work => self.extension.unwrap_or(self.plan.work),
            Phase::ShortBreak => self.plan.short_break,
            Phase::LongBreak => self.plan.long_break,
        }
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.phase_len().saturating_sub(self.elapsed(now))
    }

    pub fn elapsed(&self, now: Instant) -> Duration {
        self.effective_now(now)
            .saturating_duration_since(self.phase_started)
    }

    pub fn finished(&self, now: Instant) -> bool {
        self.remaining(now).is_zero()
    }

    /// Fraction of the current phase elapsed, clamped to `0.0..=1.0`.
    pub fn progress(&self, now: Instant) -> f64 {
        let len = self.phase_len().as_secs_f64();
        if len <= 0.0 {
            return 1.0;
        }
        (self.elapsed(now).as_secs_f64() / len).clamp(0.0, 1.0)
    }

    pub fn plan(&self) -> Plan {
        self.plan
    }

    /// Whether the break that would follow the current work interval is long.
    pub fn next_break_is_long(&self) -> bool {
        let n = self.plan.sessions_before_long_break;
        n != 0 && (self.work_done + 1).is_multiple_of(n)
    }

    /// Length in minutes of the break that would follow the current work interval.
    pub fn next_break_min(&self) -> u64 {
        let d = if self.next_break_is_long() {
            self.plan.long_break
        } else {
            self.plan.short_break
        };
        d.as_secs() / 60
    }

    /// Keep working past the bell: restart the countdown for `extra` instead
    /// of taking the break. Doesn't count as a new session. No-op on breaks.
    pub fn extend_work(&mut self, extra: Duration, now: Instant) {
        if self.phase == Phase::Work {
            self.extension = Some(extra);
            self.phase_started = now;
        }
    }

    /// Complete the current work interval and begin its break.
    pub fn start_break(&mut self, now: Instant) {
        let long = self.next_break_is_long();
        self.work_done += 1;
        self.phase = if long {
            Phase::LongBreak
        } else {
            Phase::ShortBreak
        };
        self.phase_started = now;
        self.extension = None;
        self.paused_at = None;
    }

    /// Complete the current break and begin the next work interval.
    pub fn start_work(&mut self, now: Instant) {
        self.phase = Phase::Work;
        self.phase_started = now;
        self.extension = None;
        self.paused_at = None;
    }

    /// Change project mid-work. Elapsed time is unaffected: the first part of
    /// the interval belongs to the old project, the rest to the new one.
    /// Ignored during breaks.
    pub fn switch_project(&mut self, new_project: String) {
        if self.phase == Phase::Work {
            self.project = new_project;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(n: u32) -> Plan {
        Plan {
            work: Duration::from_mins(25),
            short_break: Duration::from_mins(5),
            long_break: Duration::from_mins(15),
            sessions_before_long_break: n,
        }
    }

    fn min(m: u64) -> Duration {
        Duration::from_mins(m)
    }

    #[test]
    fn counts_down_and_finishes() {
        let t0 = Instant::now();
        let s = Session::new("p".into(), plan(4), t0);
        assert_eq!(s.remaining(t0), min(25));
        assert_eq!(s.remaining(t0 + min(10)), min(15));
        assert!(!s.finished(t0 + min(24)));
        assert!(s.finished(t0 + min(25)));
        assert!(s.finished(t0 + min(26)));
    }

    #[test]
    fn elapsed_complements_remaining() {
        let t0 = Instant::now();
        let s = Session::new("p".into(), plan(4), t0);
        let mid = t0 + min(13);
        assert_eq!(s.elapsed(mid), min(13));
        assert_eq!(s.elapsed(mid) + s.remaining(mid), s.phase_len());
    }

    #[test]
    fn progress_is_clamped_fraction() {
        let t0 = Instant::now();
        let s = Session::new("p".into(), plan(4), t0);
        assert!((s.progress(t0) - 0.0).abs() < f64::EPSILON);
        assert!((s.progress(t0 + min(12) + Duration::from_secs(30)) - 0.5).abs() < 1e-9);
        assert!((s.progress(t0 + min(30)) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn every_fourth_break_is_long() {
        use Phase::{LongBreak as L, ShortBreak as S};
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        let mut breaks = Vec::new();
        for _ in 0..8 {
            s.start_break(t0);
            breaks.push(s.phase);
            s.start_work(t0);
        }
        assert_eq!(breaks, vec![S, S, S, L, S, S, S, L]);
    }

    #[test]
    fn cadence_one_makes_every_break_long() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(1), t0);
        s.start_break(t0);
        assert_eq!(s.phase, Phase::LongBreak);
    }

    #[test]
    fn cadence_zero_disables_long_breaks() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(0), t0);
        for _ in 0..10 {
            s.start_break(t0);
            assert_eq!(s.phase, Phase::ShortBreak);
            s.start_work(t0);
        }
    }

    #[test]
    fn break_length_follows_break_kind() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(1), t0);
        assert_eq!(s.next_break_min(), 15);
        s.start_break(t0);
        assert_eq!(s.remaining(t0), min(15));
    }

    #[test]
    fn extend_runs_overtime_without_counting_a_session() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        let bell = t0 + min(25);
        assert!(s.finished(bell));

        s.extend_work(Duration::from_mins(3), bell);
        assert_eq!(s.remaining(bell), min(3));
        assert!(!s.finished(bell + min(2)));
        assert!(s.finished(bell + min(3)));
        assert_eq!(s.work_done, 0);

        // The break after overtime is the normal one, and the next work
        // phase is back to full length.
        s.start_break(bell + min(3));
        assert_eq!(s.remaining(bell + min(3)), min(5));
        s.start_work(bell + min(8));
        assert_eq!(s.remaining(bell + min(8)), min(25));
    }

    #[test]
    fn pause_freezes_the_countdown() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        s.pause(t0 + min(10));
        assert!(s.is_paused());
        // Time passes but the countdown doesn't move.
        assert_eq!(s.remaining(t0 + min(10)), min(15));
        assert_eq!(s.remaining(t0 + min(60)), min(15));
        assert!(!s.finished(t0 + min(60)));
    }

    #[test]
    fn resume_discounts_the_paused_time() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        s.pause(t0 + min(10));
        s.resume(t0 + min(40)); // paused for 30 min
        assert!(!s.is_paused());
        assert_eq!(s.remaining(t0 + min(40)), min(15));
        assert_eq!(s.elapsed(t0 + min(40)), min(10));
        assert!(s.finished(t0 + min(55)));
    }

    #[test]
    fn pause_and_resume_are_idempotent() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        s.pause(t0 + min(5));
        s.pause(t0 + min(9)); // second pause must not move the freeze point
        s.resume(t0 + min(10));
        assert_eq!(s.remaining(t0 + min(10)), min(20));
        s.resume(t0 + min(11)); // resume when not paused: no-op
        assert_eq!(s.remaining(t0 + min(11)), min(19));
    }

    #[test]
    fn phase_transitions_clear_pause() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        s.pause(t0);
        s.start_break(t0);
        assert!(!s.is_paused());
    }

    #[test]
    fn extend_is_ignored_during_breaks() {
        let t0 = Instant::now();
        let mut s = Session::new("p".into(), plan(4), t0);
        s.start_break(t0);
        s.extend_work(Duration::from_mins(3), t0);
        assert_eq!(s.remaining(t0), min(5));
    }

    #[test]
    fn switch_changes_project_only_during_work() {
        let t0 = Instant::now();
        let mut s = Session::new("one".into(), plan(4), t0);
        s.switch_project("two".into());
        assert_eq!(s.project, "two");

        s.start_break(t0);
        s.switch_project("three".into());
        assert_eq!(s.project, "two");
    }

    #[test]
    fn switch_does_not_reset_countdown() {
        let t0 = Instant::now();
        let mut s = Session::new("one".into(), plan(4), t0);
        let mid = t0 + min(13);
        s.switch_project("two".into());
        assert_eq!(s.remaining(mid), min(12));
    }
}
