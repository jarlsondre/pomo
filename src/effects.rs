//! Side effects: timewarrior, sound, macOS dialogs. Everything the rest of
//! the app needs from the outside world lives behind `Tracker` so a native
//! backend (or a test fake) can replace timewarrior later.

use std::io;
use std::process::{Command, Stdio};

/// Marker tag on every interval pomo creates, so pomo's data is
/// distinguishable from anything else tracked in timewarrior.
pub const POMO_TAG: &str = "pomo";

pub trait Tracker {
    /// Start tracking `tag` (plus the pomo marker), implicitly stopping
    /// whatever was being tracked.
    fn start(&self, tag: &str);
    fn stop(&self);
    /// Tags of the currently tracked interval; `None` when nothing is
    /// being tracked (or the backend is unreachable — for a watchdog
    /// those mean the same thing: not recording).
    fn active_tags(&self) -> Option<Vec<String>>;
    /// Print today's summary table to stdout.
    fn summary_day(&self);
    /// Tracked intervals for a timew range (`:day`, `:week`, or a date) as JSON.
    fn export_range(&self, range: &str) -> io::Result<String>;
}

pub struct Timew;

impl Tracker for Timew {
    fn start(&self, tag: &str) {
        quiet(&["start", POMO_TAG, tag]);
    }

    fn stop(&self) {
        quiet(&["stop"]);
    }

    fn active_tags(&self) -> Option<Vec<String>> {
        if get(&["get", "dom.active"])?.trim() != "1" {
            return None;
        }
        Some(parse_tag_list(get(&["get", "dom.active.tags"])?.trim()))
    }

    fn summary_day(&self) {
        let _ = Command::new("timew")
            .args(["summary", ":day", POMO_TAG])
            .status();
    }

    fn export_range(&self, range: &str) -> io::Result<String> {
        // Ranges may be multi-token ("2026-08-09 - 2026-08-18"); timew
        // wants them as separate CLI arguments.
        let out = Command::new("timew")
            .arg("export")
            .args(range.split_whitespace())
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "timew export failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// Run timew with all output suppressed — required while the TUI owns the
/// screen, where stray stdout would corrupt the drawing. Stdin is closed
/// so timew can never hang on an interactive prompt (e.g. "create new
/// database?"); with EOF it proceeds or fails, both of which we handle.
fn quiet(args: &[&str]) {
    let _ = Command::new("timew")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Run timew and capture stdout; `None` on spawn failure or nonzero exit.
/// Stdin closed for the same no-interactive-prompts reason as `quiet`.
fn get(args: &[&str]) -> Option<String> {
    let out = Command::new("timew")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Parse timew's space-separated tag list, where tags containing spaces
/// or special characters are double-quoted: `pomo "Prob. Theory"`.
pub fn parse_tag_list(line: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for c in line.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            ' ' if !in_quotes => {
                if !current.is_empty() {
                    tags.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        tags.push(current);
    }
    tags
}

pub fn play_sound() {
    let _ = Command::new("afplay")
        .arg("/System/Library/Sounds/Glass.aiff")
        .spawn();
}

/// Show a macOS dialog with up to three buttons (the `display dialog`
/// limit) and return the name of the button pressed. `None` on any
/// failure — osascript missing, dialog dismissed with Esc — which
/// callers treat as declining.
pub fn dialog_choice(message: &str, buttons: &[&str], default: &str) -> Option<String> {
    let list = buttons
        .iter()
        .map(|b| format!("\"{b}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let script = format!(
        "display dialog \"{message}\" with title \"Pomodoro\" \
         buttons {{{list}}} default button \"{default}\""
    );
    let out = Command::new("osascript")
        .args(["-e", &script])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .strip_prefix("button returned:")
        .map(str::to_string)
}

/// Two-button convenience: true if the user picked `accept_button`.
pub fn dialog(message: &str, stop_button: &str, accept_button: &str) -> bool {
    dialog_choice(message, &[stop_button, accept_button], accept_button).as_deref()
        == Some(accept_button)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_quoted_tag_lists() {
        assert_eq!(parse_tag_list("qrm"), ["qrm"]);
        assert_eq!(parse_tag_list("pomo \"probe/x\""), ["pomo", "probe/x"]);
        assert_eq!(
            parse_tag_list("\"Prob. Theory\" pomo"),
            ["Prob. Theory", "pomo"]
        );
        assert!(parse_tag_list("").is_empty());
    }
}
