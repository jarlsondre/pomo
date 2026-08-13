//! `pomo api <field>`: machine-readable session state for integrations
//! (menu bars, status lines, scripts).
//!
//! Contract: raw values only, one per line, no decoration. When no live
//! session exists, every field prints nothing and exits 1. `ends-at` also
//! exits 1 while paused (a paused phase has no end time).

use std::process::exit;

use clap::ValueEnum;

use pomo_timer::overview::now_epoch;
use pomo_timer::state::{self, StateFile};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Field {
    /// work | short-break | long-break
    Phase,
    /// Full project name, e.g. qrm/ps5
    Project,
    /// Seconds left in the current phase
    Remaining,
    /// Seconds elapsed in the current phase
    Elapsed,
    /// 1-based number of the current work interval
    Session,
    /// Epoch seconds when the phase ends (errors while paused)
    EndsAt,
    /// true | false
    Paused,
    /// Everything as one JSON object
    Json,
}

/// Seconds left: frozen value while paused, else derived from the end
/// timestamp so it's live without the state file being rewritten.
fn remaining_secs(state: &StateFile, now_epoch: u64) -> u64 {
    if state.paused {
        state.remaining_secs
    } else {
        state
            .ends_at
            .map_or(state.remaining_secs, |end| end.saturating_sub(now_epoch))
    }
}

fn json_line(state: &StateFile, now_epoch: u64) -> String {
    let remaining = remaining_secs(state, now_epoch);
    let value = serde_json::json!({
        "phase": state.phase,
        "project": state.project,
        "session": state.session,
        "long_break_every": state.long_break_every,
        "phase_len_secs": state.phase_len_secs,
        "remaining_secs": remaining,
        "elapsed_secs": state.phase_len_secs.saturating_sub(remaining),
        "paused": state.paused,
        "ends_at": state.ends_at,
        "pid": state.pid,
    });
    value.to_string()
}

pub fn run(field: Field) {
    let Some(state) = state::read_live() else {
        // Contract: silent, exit 1. Consumers branch on the exit code.
        exit(1);
    };
    let now = now_epoch();
    match field {
        Field::Phase => println!("{}", state.phase),
        Field::Project => println!("{}", state.project),
        Field::Remaining => println!("{}", remaining_secs(&state, now)),
        Field::Elapsed => println!(
            "{}",
            state
                .phase_len_secs
                .saturating_sub(remaining_secs(&state, now))
        ),
        Field::Session => println!("{}", state.session),
        Field::EndsAt => match state.ends_at {
            Some(end) => println!("{end}"),
            None => exit(1),
        },
        Field::Paused => println!("{}", state.paused),
        Field::Json => println!("{}", json_line(&state, now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running_state() -> StateFile {
        StateFile {
            pid: 42,
            phase: "work".into(),
            project: "qrm/ps5".into(),
            session: 3,
            long_break_every: 4,
            phase_len_secs: 1500,
            paused: false,
            remaining_secs: 900,
            ends_at: Some(10_000),
        }
    }

    #[test]
    fn remaining_is_derived_from_end_timestamp_while_running() {
        let state = running_state();
        assert_eq!(remaining_secs(&state, 9_246), 754);
        // Past the end: clamps to zero, never underflows.
        assert_eq!(remaining_secs(&state, 10_500), 0);
    }

    #[test]
    fn remaining_is_frozen_while_paused() {
        let state = StateFile {
            paused: true,
            ends_at: None,
            remaining_secs: 754,
            ..running_state()
        };
        assert_eq!(remaining_secs(&state, 9_246), 754);
        assert_eq!(remaining_secs(&state, 99_999), 754);
    }

    #[test]
    fn json_is_one_parseable_object_with_computed_fields() {
        let line = json_line(&running_state(), 9_246);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["remaining_secs"], 754);
        assert_eq!(value["elapsed_secs"], 746);
        assert_eq!(value["project"], "qrm/ps5");
        assert_eq!(value["paused"], false);
    }
}
