//! pomo: pomodoro TUI wrapped around timewarrior (macOS).
//! Work sessions are tracked under <project>, breaks under "break".

mod api;
mod dashboard;
mod ui;

use std::path::PathBuf;
use std::process::{exit, Command, Stdio};
use std::{env, fs, thread};

use clap::{Parser, Subcommand};
use pomo_timer::config::Settings;
use pomo_timer::effects::{self, Timew, Tracker};
use pomo_timer::{export, overview, state};

use crate::ui::Outcome;

#[derive(Parser)]
#[command(name = "pomo", about = "Pomodoro TUI wrapped around timewarrior")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start a pomodoro session
    Start {
        /// Project name to track work sessions under
        project: String,

        /// Work session length in minutes
        work_min: Option<u64>,

        /// Short break length in minutes
        break_min: Option<u64>,

        /// Long break length in minutes
        #[arg(long)]
        long_break_min: Option<u64>,

        /// Work sessions before a long break (0 disables long breaks)
        #[arg(long)]
        sessions_before_long_break: Option<u32>,
    },
    /// Export a day's tracked intervals to an .ics calendar file
    Export {
        /// Day to export, e.g. 2026-08-03 (defaults to today)
        #[arg(long)]
        date: Option<String>,
        /// Output path (defaults to pomo-<date>.ics)
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Machine-readable session state, for integrations (menu bars, scripts).
    /// Prints nothing and exits 1 when no session is running.
    Api {
        #[arg(value_enum)]
        field: api::Field,
    },
    /// Serve the local web dashboard (127.0.0.1 only)
    Dashboard {
        #[arg(long, default_value_t = dashboard::DEFAULT_PORT)]
        port: u16,
    },
    /// Print a summary of tracked time per project
    Overview {
        /// Period: today (default), yesterday, week, lastweek, month,
        /// lastmonth, a date (2026-07-15), or any timew range
        period: Option<String>,
    },
}

/// The `start` subcommand's tunables; each overrides the config file.
struct Overrides {
    work_min: Option<u64>,
    break_min: Option<u64>,
    long_break_min: Option<u64>,
    sessions_before_long_break: Option<u32>,
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Cmd::Start {
            project,
            work_min,
            break_min,
            long_break_min,
            sessions_before_long_break,
        } => run_timer(
            project,
            &Overrides {
                work_min,
                break_min,
                long_break_min,
                sessions_before_long_break,
            },
        ),
        Cmd::Export {
            ref date,
            ref output,
        } => run_export(date.as_deref(), output.clone()),
        Cmd::Api { field } => {
            api::run(field);
            Ok(())
        }
        Cmd::Dashboard { port } => dashboard::run(port),
        Cmd::Overview { ref period } => run_overview(period.as_deref().unwrap_or("today")),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        exit(1);
    }
}

fn run_timer(project: String, overrides: &Overrides) -> Result<(), String> {
    // Refuse to run two sessions at once: timew has a single clock and
    // there's a single state file — a second instance corrupts both.
    // The kernel lock is atomic (no check-then-act gap) and dies with
    // its holder (no staleness).
    let Some(mut lock) = state::Lock::acquire()? else {
        return Err(match state::read_raw() {
            Some(existing) => state::already_running_message(&existing),
            None => "a pomo session is already running".to_string(),
        });
    };

    // Secondary guard for the upgrade window: a session started by a
    // pre-lock pomo binary holds no lock, but its state file names a
    // live pid.
    if let Some(existing) = state::read_live() {
        if existing.pid != std::process::id() {
            return Err(state::already_running_message(&existing));
        }
    }

    // We provably own the only session, so an active pomo-tagged timew
    // interval can only be a crashed session's leftover: stop the clock.
    if let Some(tags) = Timew.active_tags() {
        if tags.iter().any(|t| t == effects::POMO_TAG) {
            Timew.stop();
            println!("Stopped orphaned timew tracking left by a previous session.");
        } else {
            // Foreign tracking is deliberate — never stomp it silently.
            let name = tags.join(" ");
            let msg = format!(
                "timew is currently tracking '{name}'. \
                 Stop it and start tracking '{project}'?"
            );
            if !effects::dialog(&msg, "Cancel", "Stop & start") {
                println!("Not started; timew tracking of '{name}' left untouched.");
                return Ok(());
            }
            // The actual takeover happens via the session's first start.
        }
    }

    let mut settings = Settings::load()?;
    if let Some(v) = overrides.work_min {
        settings.work_min = v;
    }
    if let Some(v) = overrides.break_min {
        settings.short_break_min = v;
    }
    if let Some(v) = overrides.long_break_min {
        settings.long_break_min = v;
    }
    if let Some(v) = overrides.sessions_before_long_break {
        settings.sessions_before_long_break = v;
    }

    // If the process is killed (SIGTERM), make sure timew doesn't keep
    // running forever and the terminal is restored. Without that guarantee,
    // refuse to start. (Inside the TUI, Ctrl-C arrives as a key event, not
    // a signal — this covers external kills.)
    let handler = ctrlc::set_handler(|| {
        let _ = Command::new("timew")
            .arg("stop")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        state::clear();
        ratatui::restore();
        println!("Session aborted.");
        exit(130);
    });
    if let Err(err) = handler {
        return Err(format!("failed to set Ctrl-C handler: {err}"));
    }

    if settings.menubar {
        spawn_menubar();
    }

    let outcome = ui::run(project, settings.plan(), &Timew, &mut lock)
        .map_err(|err| format!("terminal error: {err}"))?;

    match outcome {
        Outcome::Aborted => {
            println!("Session aborted.");
            exit(130);
        }
        Outcome::Displaced => {
            eprintln!(
                "error: the session's lock file was externally deleted and \
                 another pomo instance took over.\n\
                 This session has ended; time tracked so far is safe in timew."
            );
            exit(1);
        }
        Outcome::Completed => {
            println!("Session over. Today so far:");
            Timew.summary_day();
            Ok(())
        }
    }
}

/// Launch the menu bar companion. Fire-and-forget: it's a singleton (a
/// second instance exits on its own) and it quits itself when the session
/// ends, so no coordination is needed. Best-effort — a missing companion
/// binary must never stop the timer.
fn spawn_menubar() {
    let sibling = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("pomo-menubar")));
    let mut cmd = match sibling {
        Some(path) if path.exists() => Command::new(path),
        _ => Command::new("pomo-menubar"),
    };
    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = spawned {
        // Reap it whenever it exits so it can't linger as a zombie.
        thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn run_overview(period: &str) -> Result<(), String> {
    let (range, title) = overview::period_range(period);
    let json = Timew.export_range(range).map_err(|err| err.to_string())?;
    let mut intervals =
        export::parse_intervals(&json).map_err(|err| format!("bad timew output: {err}"))?;
    intervals.retain(|iv| iv.is_pomo() && !overview::is_break(iv));
    if intervals.is_empty() {
        println!("No work tracked in this period ({title}).");
        return Ok(());
    }
    let rows = overview::aggregate(&intervals, overview::now_epoch());
    print!("{}", overview::render_table(&rows, title));
    Ok(())
}

fn run_export(date: Option<&str>, output: Option<PathBuf>) -> Result<(), String> {
    let json = Timew
        .export_range(date.unwrap_or(":day"))
        .map_err(|err| err.to_string())?;
    let mut intervals =
        export::parse_intervals(&json).map_err(|err| format!("bad timew output: {err}"))?;
    intervals.retain(export::Interval::is_pomo);
    if intervals.is_empty() {
        return Err("no pomo intervals found for that day".to_string());
    }

    let ics = export::to_ics(&intervals);
    let path =
        output.unwrap_or_else(|| PathBuf::from(format!("pomo-{}.ics", date.unwrap_or("today"))));
    fs::write(&path, &ics.text).map_err(|err| format!("{}: {err}", path.display()))?;

    println!("Wrote {} event(s) to {}", ics.events, path.display());
    if ics.skipped_open > 0 {
        println!(
            "Skipped {} still-open interval(s) — stop tracking first to include them.",
            ics.skipped_open
        );
    }
    Ok(())
}
