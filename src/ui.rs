//! The TUI: a live countdown with a progress gauge, plus keybindings for
//! quitting and switching projects mid-work. Phase-end prompts stay as
//! macOS dialogs so they grab attention even when the terminal is buried.

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Gauge, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use pomo_timer::effects::{dialog, dialog_choice, play_sound, Tracker, POMO_TAG};
use pomo_timer::state::{self, Lock, LockStatus};
use pomo_timer::timer::{Phase, Plan, Session};

const TICK: Duration = Duration::from_millis(200);
/// Cadence of the reconcile pass (lock inode, state file, timew sync).
const RECONCILE_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// User ended the session normally (q, or "Stop session" in a dialog).
    Completed,
    /// User hit Ctrl-C; mirrors the original script's abort path.
    Aborted,
    /// The lock file was externally deleted and another instance claimed
    /// it; the kernel picked the winner and it isn't us. The state file
    /// now belongs to the newcomer, so it must NOT be cleared on exit.
    Displaced,
}

/// Everything `render` needs, precomputed — keeps drawing a pure function
/// of this struct, which is what the snapshot test renders.
pub struct View<'a> {
    pub project: &'a str,
    pub phase: Phase,
    pub remaining: Duration,
    pub elapsed: Duration,
    pub short_break_min: u64,
    pub long_break_min: u64,
    pub progress: f64,
    /// 1-based number of the current or upcoming work interval.
    pub session_no: u32,
    pub long_break_every: u32,
    pub paused: bool,
    /// timew is broken and the user chose to keep going untracked.
    pub untracked: bool,
    /// `Some` while the user is typing a project name to switch to.
    pub input: Option<&'a str>,
}

pub fn run(
    project: String,
    plan: Plan,
    tracker: &impl Tracker,
    lock: &mut Lock,
) -> io::Result<Outcome> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, project, plan, tracker, lock);
    // A displaced session no longer owns the state file — the newcomer
    // wrote its own; clearing would blank the live session's integrations.
    if !matches!(result, Ok(Outcome::Displaced)) {
        state::clear();
    }
    ratatui::restore();
    result
}

/// Read terminal events on a dedicated thread, forwarded over a channel.
///
/// The main loop must never block on terminal input: crossterm's
/// `event::poll` can wedge in a blocking `read()` under tmux (spurious
/// wakeups on detach/resize with no data behind them), which would freeze
/// the countdown and stop the bell from ever ringing. With input isolated
/// here, a wedged read costs nothing — the timer ticks on regardless, and
/// the reader heals itself on the next real keypress.
fn spawn_input_reader() -> Receiver<Event> {
    let (tx, rx) = mpsc::channel();
    let _ = thread::Builder::new().name("input".into()).spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.send(ev).is_err() {
                break;
            }
        }
    });
    rx
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    project: String,
    plan: Plan,
    tracker: &impl Tracker,
    lock: &mut Lock,
) -> io::Result<Outcome> {
    let mut session = Session::new(project, plan, Instant::now());
    let mut input: Option<String> = None;
    let input_rx = spawn_input_reader();
    // Initial takeover was confirmed before the TUI started if needed.
    tracker.start(&session.project);
    state::write(&session);
    let mut untracked = false;
    let mut last_reconcile = Instant::now();

    loop {
        let now = Instant::now();
        terminal.draw(|frame| render(frame, &view(&session, now, untracked, input.as_deref())))?;

        if now.saturating_duration_since(last_reconcile) >= RECONCILE_EVERY {
            last_reconcile = now;
            if let Some(outcome) = reconcile(&mut session, tracker, lock, &mut untracked) {
                return Ok(outcome);
            }
        }

        if session.finished(now) {
            tracker.stop();
            play_sound();
            if !phase_end_dialog(&mut session, tracker) {
                return Ok(Outcome::Completed);
            }
            state::write(&session);
            continue;
        }

        let key = match input_rx.recv_timeout(TICK) {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => key,
            // Resize, focus, release events: just redraw on the next pass.
            Ok(_) | Err(RecvTimeoutError::Timeout) => continue,
            // Input thread died (tty gone?): keep the timer alive — dialogs
            // and signals still control the session. Sleep to avoid spinning.
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(TICK);
                continue;
            }
        };

        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl_c {
            tracker.stop();
            return Ok(Outcome::Aborted);
        }

        if let Some(buf) = &mut input {
            match key.code {
                KeyCode::Enter => {
                    let name = buf.trim().to_string();
                    if !name.is_empty()
                        && session.phase == Phase::Work
                        && take_clock(tracker, &name, "Cancel switch")
                    {
                        session.switch_project(name);
                        state::write(&session);
                    }
                    input = None;
                }
                KeyCode::Esc => input = None,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Char('q') => {
                    tracker.stop();
                    return Ok(Outcome::Completed);
                }
                KeyCode::Char('s') if session.phase == Phase::Work && !session.is_paused() => {
                    // Prefill with the current name so switching subproject
                    // is a few backspaces, not a full retype.
                    input = Some(session.project.clone());
                }
                // Done early: jump to the work-done dialog as if the bell
                // rang (no sound — the user chose this deliberately).
                KeyCode::Char('b') if session.phase == Phase::Work && !session.is_paused() => {
                    tracker.stop();
                    if !phase_end_dialog(&mut session, tracker) {
                        return Ok(Outcome::Completed);
                    }
                    state::write(&session);
                }
                // Cut the break short and get straight back to work; the
                // keypress is the confirmation, so no dialog.
                KeyCode::Char('w') if session.phase != Phase::Work && !session.is_paused() => {
                    if take_clock(tracker, &session.project.clone(), "Stay on break") {
                        session.start_work(Instant::now());
                        state::write(&session);
                    }
                }
                // Pause: freeze the countdown and stop tracking; the
                // interruption is not logged as work. Same key resumes —
                // asking first if something foreign (e.g. manual gym
                // tracking during the pause) currently holds the clock.
                KeyCode::Char('p') => {
                    if session.is_paused() {
                        let tag = expected_tag(&session).to_string();
                        if take_clock(tracker, &tag, "Stay paused") {
                            session.resume(Instant::now());
                        }
                    } else {
                        session.pause(Instant::now());
                        tracker.stop();
                    }
                    state::write(&session);
                }
                _ => {}
            }
        }
    }
}

const BTN_STOP: &str = "Stop session";
const BTN_EXTEND: &str = "Extend";
const BTN_BREAK: &str = "Start break";
const BTN_WORK: &str = "Start work";
const BTN_PLUS_1: &str = "+1 min";
const BTN_PLUS_3: &str = "+3 min";

/// The once-per-second reconcile pass: belief vs world. Verifies the
/// kernel lock is still ours, recreates the state file if it was tidied
/// away, and — while actively tracking — checks timew agrees with the
/// session. Returns `Some(outcome)` when the session must end.
fn reconcile(
    session: &mut Session,
    tracker: &impl Tracker,
    lock: &mut Lock,
    untracked: &mut bool,
) -> Option<Outcome> {
    if lock.verify() == LockStatus::Displaced {
        return Some(Outcome::Displaced);
    }
    state::heal(session);
    if !session.is_paused() {
        if timew_agrees(session, tracker) {
            // Also self-recovers untracked mode if timew comes back.
            *untracked = false;
        } else if !*untracked {
            match divergence_dialog(session, tracker) {
                Divergence::Resolved => {}
                Divergence::Untracked => *untracked = true,
                Divergence::Stop => return Some(Outcome::Completed),
            }
        }
    }
    None
}

/// The tag pomo believes timew should be tracking right now.
fn expected_tag(session: &Session) -> &str {
    match session.phase {
        Phase::Work => &session.project,
        Phase::ShortBreak | Phase::LongBreak => "break",
    }
}

/// Does timew's live state match pomo's belief? (`None`/broken timew and
/// "tracking something else" are the same answer: not recording for us.)
fn timew_agrees(session: &Session, tracker: &impl Tracker) -> bool {
    tracker.active_tags().is_some_and(|tags| {
        tags.iter().any(|t| t == POMO_TAG) && tags.iter().any(|t| t == expected_tag(session))
    })
}

/// The single choke point for taking timew's clock: every `timew start`
/// pomo issues goes through here. Foreign (non-pomo) tracking is never
/// stopped silently — the user confirms first. Returns false if declined.
fn take_clock(tracker: &impl Tracker, tag: &str, decline_label: &str) -> bool {
    if let Some(tags) = tracker.active_tags() {
        if !tags.iter().any(|t| t == POMO_TAG) {
            let name = tags.join(" ");
            let msg = format!("timew is currently tracking '{name}'. Stop it and track '{tag}'?");
            if !dialog(&msg, decline_label, "Stop & track") {
                return false;
            }
        }
    }
    tracker.start(tag);
    true
}

enum Divergence {
    /// Tracking restored (or user chose to stay paused for now).
    Resolved,
    /// timew appears broken; user chose to continue without tracking.
    Untracked,
    /// User chose to end the session.
    Stop,
}

/// The watchdog found timew disagreeing with the session mid-tracking.
/// Freeze immediately (not a single unrecorded second gets counted),
/// then let the user decide via dialog.
fn divergence_dialog(session: &mut Session, tracker: &impl Tracker) -> Divergence {
    session.pause(Instant::now());
    state::write(session);
    let expected = expected_tag(session).to_string();
    let msg = format!(
        "timew tracking was changed outside pomo (expected '{expected}'). Resume tracking?"
    );
    if !dialog(&msg, BTN_STOP, "Resume tracking") {
        return Divergence::Stop;
    }
    if !take_clock(tracker, &expected, "Stay paused") {
        // User kept the foreign tracking; session stays paused ('p' later).
        return Divergence::Resolved;
    }
    session.resume(Instant::now());
    if timew_agrees(session, tracker) {
        state::write(session);
        return Divergence::Resolved;
    }
    // The start didn't take: timew itself is broken, not just diverged.
    session.pause(Instant::now());
    state::write(session);
    let msg = "Tracking could not be restarted — timew may be broken. Continue without tracking?";
    if dialog(msg, BTN_STOP, "Continue untracked") {
        session.resume(Instant::now());
        state::write(session);
        Divergence::Untracked
    } else {
        Divergence::Stop
    }
}

/// Sound has played and timew is stopped; ask what's next via macOS dialog.
/// Returns false when the user chose to stop the session.
fn phase_end_dialog(session: &mut Session, tracker: &impl Tracker) -> bool {
    if session.phase == Phase::Work {
        work_end_dialog(session, tracker)
    } else {
        let msg = format!("Break over. Another round on '{}'?", session.project);
        if !dialog(&msg, BTN_STOP, BTN_WORK) {
            return false;
        }
        if !take_clock(tracker, &session.project, BTN_STOP) {
            return false;
        }
        session.start_work(Instant::now());
        true
    }
}

/// Work is done: break, stop, or extend. "Extend" opens a second dialog
/// offering +1/+3 minutes of overtime on the same session.
fn work_end_dialog(session: &mut Session, tracker: &impl Tracker) -> bool {
    let kind = if session.next_break_is_long() {
        "long break"
    } else {
        "break"
    };
    let msg = format!(
        "Work session done! Take a {} minute {kind}?",
        session.next_break_min()
    );
    match dialog_choice(&msg, &[BTN_STOP, BTN_EXTEND, BTN_BREAK], BTN_BREAK).as_deref() {
        Some(BTN_EXTEND) => {
            let msg = format!("Keep working on '{}' for how long?", session.project);
            let extra = match dialog_choice(&msg, &[BTN_PLUS_1, BTN_PLUS_3, BTN_BREAK], BTN_PLUS_3)
                .as_deref()
            {
                Some(BTN_PLUS_1) => Duration::from_mins(1),
                Some(BTN_PLUS_3) => Duration::from_mins(3),
                Some(BTN_BREAK) => return begin_break(session, tracker),
                _ => return false,
            };
            if !take_clock(tracker, &session.project, BTN_STOP) {
                return false;
            }
            session.extend_work(extra, Instant::now());
            true
        }
        Some(BTN_BREAK) => begin_break(session, tracker),
        _ => false,
    }
}

fn begin_break(session: &mut Session, tracker: &impl Tracker) -> bool {
    if !take_clock(tracker, "break", BTN_STOP) {
        return false;
    }
    session.start_break(Instant::now());
    true
}

fn view<'a>(
    session: &'a Session,
    now: Instant,
    untracked: bool,
    input: Option<&'a str>,
) -> View<'a> {
    let plan = session.plan();
    View {
        project: &session.project,
        phase: session.phase,
        remaining: session.remaining(now),
        elapsed: session.elapsed(now),
        short_break_min: plan.short_break.as_secs() / 60,
        long_break_min: plan.long_break.as_secs() / 60,
        progress: session.progress(now),
        session_no: session.work_done + 1,
        long_break_every: plan.sessions_before_long_break,
        paused: session.is_paused(),
        untracked,
        input,
    }
}

pub fn render(frame: &mut Frame, view: &View) {
    let block = Block::bordered().title(" Pomodoro ");
    let area = frame.area();
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [project_row, phase_row, _, gauge_row, time_row, breaks_row, _, footer] =
        Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(inner);

    let (phase_name, color) = match view.phase {
        Phase::Work => ("Work", Color::Green),
        Phase::ShortBreak => ("Break", Color::Cyan),
        Phase::LongBreak => ("Long break", Color::Blue),
    };

    frame.render_widget(Paragraph::new(project_line(view)), project_row);
    frame.render_widget(
        Paragraph::new(phase_line(view, phase_name, color)),
        phase_row,
    );

    frame.render_widget(
        Gauge::default()
            .gauge_style(Style::default().fg(color))
            .ratio(view.progress.clamp(0.0, 1.0))
            .label(""),
        gauge_row,
    );

    frame.render_widget(
        Paragraph::new(format!(
            " {} remaining · {} elapsed",
            fmt_duration(view.remaining),
            fmt_duration(view.elapsed)
        )),
        time_row,
    );

    let breaks_text = if view.long_break_every == 0 {
        format!(" Breaks: {} min", view.short_break_min)
    } else {
        format!(
            " Breaks: {} min short · {} min long",
            view.short_break_min, view.long_break_min
        )
    };
    frame.render_widget(Paragraph::new(breaks_text), breaks_row);

    frame.render_widget(Paragraph::new(footer_line(view)), footer);
}

fn project_line<'a>(view: &View<'a>) -> Line<'a> {
    let bold = Style::default().add_modifier(Modifier::BOLD);
    match view.project.split_once('/') {
        Some((project, subproject)) if !project.is_empty() && !subproject.is_empty() => {
            Line::from(vec![
                Span::raw(" Project: "),
                Span::styled(project, bold),
                Span::raw(" · Subproject: "),
                Span::styled(subproject, bold),
            ])
        }
        _ => Line::from(vec![
            Span::raw(" Project: "),
            Span::styled(view.project, bold),
        ]),
    }
}

fn phase_line<'a>(view: &View<'a>, phase_name: &'a str, color: Color) -> Line<'a> {
    let cadence = if view.long_break_every == 0 {
        String::new()
    } else {
        format!(" · long break every {}", view.long_break_every)
    };
    let mut spans = vec![
        Span::raw(" Phase: "),
        Span::styled(
            phase_name,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" · session {}{cadence}", view.session_no)),
    ];
    if view.paused {
        spans.push(Span::styled(
            " · PAUSED",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if view.untracked {
        spans.push(Span::styled(
            " · NOT TRACKING",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(spans)
}

fn footer_line<'a>(view: &View<'a>) -> Line<'a> {
    if let Some(text) = view.input {
        return Line::from(vec![
            Span::raw(" Switch to: "),
            Span::styled(text, Style::default().add_modifier(Modifier::BOLD)),
            Span::styled("▏", Style::default().fg(Color::Gray)),
            Span::raw("  Enter confirm · Esc cancel"),
        ]);
    }
    let mut spans = vec![Span::raw(" ")];
    if view.paused {
        spans.extend(key_hint("p", "resume"));
    } else if view.phase == Phase::Work {
        spans.extend(key_hint("s", "switch"));
        spans.extend(key_hint("b", "break"));
        spans.extend(key_hint("p", "pause"));
    } else {
        spans.extend(key_hint("w", "work"));
        spans.extend(key_hint("p", "pause"));
    }
    spans.extend(key_hint("q", "stop"));
    spans.extend(key_hint("^c", "abort"));
    Line::from(spans)
}

/// A `[key] label` footer hint with the key emphasized so it stands out.
fn key_hint(key: &str, label: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            format!("[{key}]"),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" {label}  ")),
    ]
}

fn fmt_duration(d: Duration) -> String {
    let total = d.as_secs();
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let width = buf.area.width;
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out = out.trim_end().to_string();
            out.push('\n');
        }
        out
    }

    fn draw(view: &View) -> String {
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal.draw(|f| render(f, view)).unwrap();
        buffer_text(&terminal)
    }

    #[test]
    fn work_screen_snapshot() {
        let text = draw(&View {
            project: "thesis",
            phase: Phase::Work,
            remaining: Duration::from_secs(12 * 60 + 34),
            elapsed: Duration::from_secs(12 * 60 + 26),
            short_break_min: 5,
            long_break_min: 15,
            progress: 0.5,
            session_no: 3,
            long_break_every: 4,
            paused: false,
            untracked: false,
            input: None,
        });
        insta::assert_snapshot!(text);
    }

    #[test]
    fn subproject_screen_snapshot() {
        let text = draw(&View {
            project: "qrm/ps5",
            phase: Phase::Work,
            remaining: Duration::from_mins(20),
            elapsed: Duration::from_mins(5),
            short_break_min: 5,
            long_break_min: 15,
            progress: 0.2,
            session_no: 1,
            long_break_every: 4,
            paused: false,
            untracked: false,
            input: None,
        });
        insta::assert_snapshot!(text);
    }

    #[test]
    fn paused_screen_snapshot() {
        let text = draw(&View {
            project: "thesis",
            phase: Phase::Work,
            remaining: Duration::from_secs(12 * 60 + 34),
            elapsed: Duration::from_secs(12 * 60 + 26),
            short_break_min: 5,
            long_break_min: 15,
            progress: 0.5,
            session_no: 3,
            long_break_every: 4,
            paused: true,
            untracked: false,
            input: None,
        });
        insta::assert_snapshot!(text);
    }

    #[test]
    fn break_screen_snapshot() {
        let text = draw(&View {
            project: "thesis",
            phase: Phase::ShortBreak,
            remaining: Duration::from_secs(4 * 60 + 10),
            elapsed: Duration::from_secs(50),
            short_break_min: 5,
            long_break_min: 15,
            progress: 0.17,
            session_no: 3,
            long_break_every: 4,
            paused: false,
            untracked: false,
            input: None,
        });
        insta::assert_snapshot!(text);
    }

    #[test]
    fn switch_input_snapshot() {
        let text = draw(&View {
            project: "thesis",
            phase: Phase::Work,
            remaining: Duration::from_mins(1),
            elapsed: Duration::from_mins(24),
            short_break_min: 5,
            long_break_min: 15,
            progress: 0.96,
            session_no: 1,
            long_break_every: 4,
            paused: false,
            untracked: false,
            input: Some("paper"),
        });
        insta::assert_snapshot!(text);
    }

    #[test]
    fn formats_durations() {
        assert_eq!(fmt_duration(Duration::from_secs(754)), "12:34");
        assert_eq!(fmt_duration(Duration::from_secs(5)), "00:05");
        assert_eq!(fmt_duration(Duration::from_secs(3661)), "1:01:01");
    }
}
