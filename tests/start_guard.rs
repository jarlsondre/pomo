#![expect(
    clippy::unwrap_used,
    reason = "integration tests aren't cfg(test), so clippy.toml's \
              allow-unwrap-in-tests doesn't reach them; failing loudly \
              on setup errors is exactly what a test should do"
)]

//! `pomo start` must refuse to run when another live session exists —
//! now established by an exclusive kernel lock — and must NOT be blocked
//! by leftovers (unlocked lock file, stale state file) from dead processes.
//!
//! Runs the real binary against a throwaway `$HOME` (lock and state paths
//! derive from it), so these tests never touch the user's real state or
//! timewarrior data.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn temp_home(label: &str) -> PathBuf {
    let home = env::temp_dir().join(format!("pomo-guard-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(home.join(".local/state/pomo")).unwrap();
    home
}

fn write_state(home: &Path, pid: u32) {
    let json = format!(
        r#"{{"pid":{pid},"phase":"work","project":"qrm/ps5","session":2,
            "long_break_every":4,"phase_len_secs":1500,"paused":false,
            "remaining_secs":900,"ends_at":99999999999}}"#
    );
    fs::write(home.join(".local/state/pomo/session.json"), json).unwrap();
}

fn run_pomo_start(home: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pomo"))
        .args(["start", "guard-test-project"])
        .env("HOME", home)
        // Belt and braces: even if the TUI somehow starts, timew must not
        // touch the real database.
        .env("TIMEWARRIORDB", home.join("timewarrior"))
        .output()
        .unwrap()
}

#[test]
fn refuses_to_start_while_the_lock_is_held() {
    let home = temp_home("locked");
    // Hold the exclusive lock the way a live session would.
    let lock_file = File::create(home.join(".local/state/pomo/lock")).unwrap();
    lock_file.try_lock().unwrap();
    // State file supplies the details for the error message.
    write_state(&home, std::process::id());

    let out = run_pomo_start(&home);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success());
    assert!(stderr.contains("already running"), "stderr was: {stderr}");
    assert!(stderr.contains("'qrm/ps5'"), "stderr was: {stderr}");

    drop(lock_file);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn live_state_file_from_pre_lock_binary_still_blocks() {
    // Upgrade window: an old-binary session holds no lock but its state
    // file names a live pid — the secondary guard must still refuse.
    let home = temp_home("prelock");
    write_state(&home, std::process::id());

    let out = run_pomo_start(&home);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success());
    assert!(stderr.contains("already running"), "stderr was: {stderr}");

    let _ = fs::remove_dir_all(&home);
}

#[test]
fn dead_leftovers_do_not_block_start() {
    let home = temp_home("stale");
    // Unlocked lock file + state file from a dead pid (far above macOS's
    // pid range): both are corpse artifacts, neither may block.
    File::create(home.join(".local/state/pomo/lock")).unwrap();
    write_state(&home, 4_000_000);

    let out = run_pomo_start(&home);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // Without a tty the TUI fails to start, so the command still errors —
    // but it must get PAST both guards.
    assert!(
        !stderr.contains("already running"),
        "guard wrongly blocked on dead leftovers; stderr was: {stderr}"
    );

    let _ = fs::remove_dir_all(&home);
}
