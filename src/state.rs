//! Live session state, persisted to `~/.local/state/pomo/session.json` so
//! external consumers (`pomo api`, menu bars) can see what the TUI is doing.
//!
//! The file is rewritten on every transition (start, break, extend, switch,
//! pause) — not every tick: it stores the phase *end timestamp*, so readers
//! compute the live countdown themselves. Removed on every exit path; a
//! leftover file from a killed process is detected via its recorded pid.

use std::fs::{File, TryLockError};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use std::{env, fs, process};

use serde::{Deserialize, Serialize};

use crate::overview::now_epoch;
use crate::timer::{Phase, Session};

#[derive(Debug, Serialize, Deserialize)]
pub struct StateFile {
    /// Pid of the pomo process that wrote this; used to detect stale files.
    pub pid: u32,
    /// `work`, `short-break`, or `long-break`.
    pub phase: String,
    pub project: String,
    /// 1-based number of the current or upcoming work interval.
    pub session: u32,
    pub long_break_every: u32,
    pub phase_len_secs: u64,
    pub paused: bool,
    /// Remaining seconds at write time; authoritative only while paused.
    pub remaining_secs: u64,
    /// Epoch seconds when the current phase ends; absent while paused.
    pub ends_at: Option<u64>,
}

pub fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Work => "work",
        Phase::ShortBreak => "short-break",
        Phase::LongBreak => "long-break",
    }
}

fn path() -> Option<PathBuf> {
    env::home_dir().map(|home| home.join(".local/state/pomo/session.json"))
}

/// Persist the session's current state. Best-effort: the timer must never
/// fail because a status integration can't be updated.
pub fn write(session: &Session) {
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let remaining = session.remaining(Instant::now()).as_secs();
    let paused = session.is_paused();
    let state = StateFile {
        pid: process::id(),
        phase: phase_name(session.phase).to_string(),
        project: session.project.clone(),
        session: session.work_done + 1,
        long_break_every: session.plan().sessions_before_long_break,
        phase_len_secs: session.phase_len().as_secs(),
        paused,
        remaining_secs: remaining,
        ends_at: if paused {
            None
        } else {
            Some(now_epoch() + remaining)
        },
    };
    let Ok(json) = serde_json::to_string(&state) else {
        return;
    };
    // Write-then-rename so readers never see a half-written file.
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, json).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

pub fn clear() {
    if let Some(path) = path() {
        let _ = fs::remove_file(path);
    }
}

/// Recreate the state file if it went missing (someone tidied it away).
/// Purely cosmetic repair for integrations — safety lives in the lock.
pub fn heal(session: &Session) {
    if let Some(path) = path() {
        if !path.exists() {
            write(session);
        }
    }
}

/// The state file's content with no liveness judgement — for error
/// messages where the lock has already established someone is alive.
pub fn read_raw() -> Option<StateFile> {
    let text = fs::read_to_string(path()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// The current state, if a live pomo session exists. A file whose writer
/// is no longer running (crash, SIGKILL) is treated as absent and removed.
pub fn read_live() -> Option<StateFile> {
    let state = read_raw()?;
    if !pid_alive(state.pid) {
        clear();
        return None;
    }
    Some(state)
}

/// `ps -p <pid>` instead of `kill(pid, 0)`: the libc call would need an
/// `unsafe` block, which this crate forbids, and one short-lived process
/// per (already process-spawning) `pomo api` call is negligible.
fn pid_alive(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The running session's exclusive kernel lock (`flock`-style, via std).
///
/// Held for the whole process lifetime: the kernel releases it on ANY
/// death — crash, SIGKILL, power loss — so staleness cannot exist, and
/// `try_lock` is atomic so two simultaneous starts cannot both win.
/// The lock file itself carries no data; `session.json` is pure data.
#[derive(Debug)]
pub struct Lock {
    /// Never read — held so the kernel keeps the lock until we drop (RAII).
    _file: File,
    inode: u64,
    path: PathBuf,
}

/// Result of the once-per-second lock verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockStatus {
    /// Our lock is intact (or was silently re-acquired after the file
    /// was deleted with no competitor).
    Held,
    /// The lock file was replaced AND another process holds the new one.
    /// The kernel picked a winner and it isn't us: exactly one session
    /// must survive, so the caller ends this one.
    Displaced,
}

fn lock_path() -> Option<PathBuf> {
    env::home_dir().map(|home| home.join(".local/state/pomo/lock"))
}

impl Lock {
    /// `Ok(None)` means another live pomo holds the lock.
    pub fn acquire() -> Result<Option<Self>, String> {
        let Some(path) = lock_path() else {
            return Err("cannot determine home directory".to_string());
        };
        Self::acquire_at(&path)
    }

    pub fn acquire_at(path: &Path) -> Result<Option<Self>, String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {
                let inode = file
                    .metadata()
                    .map_err(|e| format!("{}: {e}", path.display()))?
                    .ino();
                Ok(Some(Self {
                    _file: file,
                    inode,
                    path: path.to_path_buf(),
                }))
            }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Detect the one case flock can't cover: the lock file being deleted
    /// or replaced (flock binds to the inode, not the path). If the path
    /// no longer points at our inode, try to claim the current path:
    /// unclaimed → re-lock silently; claimed → we've been displaced.
    pub fn verify(&mut self) -> LockStatus {
        if fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
            return LockStatus::Held;
        }
        match Self::acquire_at(&self.path) {
            Ok(Some(fresh)) => {
                *self = fresh;
                LockStatus::Held
            }
            Ok(None) => LockStatus::Displaced,
            // Transient io problem (e.g. dir just removed): we still hold
            // *a* lock; keep it and retry on the next tick.
            Err(_) => LockStatus::Held,
        }
    }
}

/// Error text for `pomo start` when a live session already exists.
/// Two pomo instances would fight over timew's single clock and this
/// state file, silently corrupting both — so starting is refused.
pub fn already_running_message(state: &StateFile) -> String {
    format!(
        "a pomo session is already running ('{}', {}, pid {})\n\
         switch projects with 's' in that session, or quit it first",
        state.project, state.phase, state.pid
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lock_path(label: &str) -> PathBuf {
        env::temp_dir().join(format!("pomo-lock-test-{label}-{}", process::id()))
    }

    #[test]
    fn second_acquire_fails_while_lock_held() {
        let path = temp_lock_path("held");
        let first = Lock::acquire_at(&path).unwrap();
        assert!(first.is_some());
        assert!(Lock::acquire_at(&path).unwrap().is_none());
        drop(first);
        // Released with the holder: acquirable again.
        assert!(Lock::acquire_at(&path).unwrap().is_some());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn deleted_lock_file_is_silently_reacquired_when_unclaimed() {
        let path = temp_lock_path("heal");
        let mut lock = Lock::acquire_at(&path).unwrap().unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(lock.verify(), LockStatus::Held);
        // The heal is real: the path is locked again afterwards.
        assert!(Lock::acquire_at(&path).unwrap().is_none());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn newcomer_claiming_replaced_lock_displaces_the_elder() {
        let path = temp_lock_path("displaced");
        let mut elder = Lock::acquire_at(&path).unwrap().unwrap();
        fs::remove_file(&path).unwrap();
        let _newcomer = Lock::acquire_at(&path).unwrap().unwrap();
        assert_eq!(elder.verify(), LockStatus::Displaced);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn intact_lock_verifies_as_held() {
        let path = temp_lock_path("intact");
        let mut lock = Lock::acquire_at(&path).unwrap().unwrap();
        assert_eq!(lock.verify(), LockStatus::Held);
        drop(lock);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn state_file_round_trips_through_json() {
        let state = StateFile {
            pid: 42,
            phase: "work".into(),
            project: "qrm/ps5".into(),
            session: 3,
            long_break_every: 4,
            phase_len_secs: 1500,
            paused: false,
            remaining_secs: 754,
            ends_at: Some(1_785_758_400),
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: StateFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back.project, "qrm/ps5");
        assert_eq!(back.ends_at, Some(1_785_758_400));
    }

    #[test]
    fn already_running_message_names_the_session() {
        let state = StateFile {
            pid: 78600,
            phase: "work".into(),
            project: "qrm/ps5".into(),
            session: 2,
            long_break_every: 4,
            phase_len_secs: 1500,
            paused: false,
            remaining_secs: 900,
            ends_at: Some(10_000),
        };
        let msg = already_running_message(&state);
        assert!(msg.contains("'qrm/ps5'"));
        assert!(msg.contains("pid 78600"));
        assert!(msg.contains("already running"));
    }

    #[test]
    fn paused_state_serializes_without_end_time() {
        let state = StateFile {
            pid: 42,
            phase: "short-break".into(),
            project: "qrm".into(),
            session: 2,
            long_break_every: 4,
            phase_len_secs: 300,
            paused: true,
            remaining_secs: 120,
            ends_at: None,
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: StateFile = serde_json::from_str(&json).unwrap();
        assert!(back.paused);
        assert_eq!(back.ends_at, None);
    }
}
