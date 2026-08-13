//! pomo-menubar: the macOS menu bar companion.
//!
//! Spawned automatically by `pomo start` (config: `menubar = false` to opt
//! out). Reads the session state file once a second and shows a live
//! countdown as a status-item title; quits itself when the session ends,
//! when its writer dies, or via its Quit menu item. A second instance
//! exits immediately (kernel lock singleton), so pomo can spawn blindly.

use std::process::exit;
use std::time::{Duration, Instant};

use pomo_timer::config::{MenubarStyle, Settings};
use pomo_timer::overview::now_epoch;
use pomo_timer::state::{self, Lock, StateFile};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

/// How long after launch we tolerate "no session yet": pomo spawns us
/// just before its first state write, so allow the file a moment to appear.
const STARTUP_GRACE: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(1);

/// Seconds left, mirroring `pomo api`'s contract: frozen while paused,
/// otherwise derived live from the end timestamp.
fn remaining_secs(state: &StateFile, now_epoch: u64) -> u64 {
    if state.paused {
        state.remaining_secs
    } else {
        state
            .ends_at
            .map_or(state.remaining_secs, |end| end.saturating_sub(now_epoch))
    }
}

fn title(state: &StateFile, style: MenubarStyle, now_epoch: u64) -> String {
    let secs = remaining_secs(state, now_epoch);
    let clock = format!("{:02}:{:02}", secs / 60, secs % 60);
    let icon = if state.paused {
        "⏸"
    } else if state.phase == "work" {
        "🍅"
    } else {
        "☕"
    };
    match style {
        MenubarStyle::Small => format!("{icon} {clock}"),
        MenubarStyle::Large => format!("{icon} {} {clock}", state.project),
    }
}

fn info_text(state: &StateFile) -> String {
    format!("{} · session {}", state.project, state.session)
}

struct Tray {
    icon: TrayIcon,
    info: MenuItem,
    quit: MenuItem,
}

fn build_tray() -> Option<Tray> {
    let info = MenuItem::new("starting…", false, None);
    let quit = MenuItem::new("Quit pomo menu bar", true, None);
    let menu = Menu::new();
    menu.append(&info).ok()?;
    menu.append(&quit).ok()?;
    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_title("🍅")
        .build()
        .ok()?;
    Some(Tray { icon, info, quit })
}

fn main() {
    // Singleton: exactly one companion, enforced by the kernel. A losing
    // instance exits quietly — pomo spawns without checking.
    let Some(home) = std::env::home_dir() else {
        exit(1);
    };
    let lock_path = home.join(".local/state/pomo/menubar.lock");
    let Ok(Some(_lock)) = Lock::acquire_at(&lock_path) else {
        exit(0);
    };

    let style = Settings::load().map_or(MenubarStyle::Small, |s| s.menubar_style);

    let mut event_loop = EventLoopBuilder::new().build();
    // No dock icon, no app menu — we exist only as a status item.
    event_loop.set_activation_policy(ActivationPolicy::Accessory);
    let menu_rx = MenuEvent::receiver();

    let started = Instant::now();
    let mut last_tick: Option<Instant> = None;
    let mut seen_session = false;
    let mut tray: Option<Tray> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(500));

        if let Event::NewEvents(StartCause::Init) = event {
            tray = build_tray();
            if tray.is_none() {
                // No status item = nothing to exist for.
                exit(1);
            }
        }

        if let (Some(t), Ok(ev)) = (&tray, menu_rx.try_recv()) {
            if ev.id() == t.quit.id() {
                exit(0);
            }
        }

        if last_tick.is_some_and(|t| t.elapsed() < TICK) {
            return;
        }
        last_tick = Some(Instant::now());

        match state::read_live() {
            Some(session) => {
                seen_session = true;
                if let Some(t) = &tray {
                    t.icon.set_title(Some(title(&session, style, now_epoch())));
                    t.info.set_text(info_text(&session));
                }
            }
            None => {
                // Session over (or crashed): our reason to exist is gone.
                if seen_session || started.elapsed() > STARTUP_GRACE {
                    exit(0);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work_state() -> StateFile {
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
    fn small_title_is_icon_and_live_countdown() {
        assert_eq!(title(&work_state(), MenubarStyle::Small, 9_246), "🍅 12:34");
        // Past the end clamps to zero.
        assert_eq!(
            title(&work_state(), MenubarStyle::Small, 20_000),
            "🍅 00:00"
        );
    }

    #[test]
    fn large_title_includes_project() {
        assert_eq!(
            title(&work_state(), MenubarStyle::Large, 9_246),
            "🍅 qrm/ps5 12:34"
        );
    }

    #[test]
    fn paused_title_is_frozen_regardless_of_clock() {
        let state = StateFile {
            paused: true,
            ends_at: None,
            remaining_secs: 754,
            ..work_state()
        };
        assert_eq!(title(&state, MenubarStyle::Small, 0), "⏸ 12:34");
        assert_eq!(title(&state, MenubarStyle::Small, 99_999), "⏸ 12:34");
    }

    #[test]
    fn break_title_uses_coffee_icon() {
        let state = StateFile {
            phase: "short-break".into(),
            ..work_state()
        };
        assert_eq!(title(&state, MenubarStyle::Small, 9_246), "☕ 12:34");
    }

    #[test]
    fn info_line_names_project_and_session() {
        assert_eq!(info_text(&work_state()), "qrm/ps5 · session 3");
    }
}
