//! Which Studio runs on this machine have ended, so that their tail groups
//! can go.
//!
//! The server reports no age or activity for a consumer group, and only a
//! superuser can list sessions. So each run that opens a tail holds a lock
//! on its own file, `<temp dir>/nodedb-studio-tails/<run id>`, until the
//! process exits. The OS releases the lock when the process ends, a crash
//! included. A run whose file is there and unlocked has ended. A run with
//! no file is unknown: another machine, another OS user, or a file the OS
//! cleaned. Studio keeps the groups of an unknown run.
// ponytail: a file per run stays in the temp dir until the OS cleans it.
// Remove a file once no server holds a group of its run, if they pile up.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(super) fn dir() -> PathBuf {
    std::env::temp_dir().join("nodedb-studio-tails")
}

/// Hold this run's lock for the life of the process. Call before the run
/// creates a group: a group without a held lock can look ended to another
/// run. A run that cannot hold its lock leaves no file, so others keep its
/// groups.
pub(in crate::services::nodedb) fn hold(run: &str) {
    static HELD: OnceLock<Option<File>> = OnceLock::new();
    HELD.get_or_init(|| hold_in(&dir(), run));
}

/// Whether run `run` held a lock on this machine and has ended.
pub(in crate::services::nodedb) fn ended(run: &str) -> bool {
    ended_in(&dir(), run)
}

pub(super) fn hold_in(dir: &Path, run: &str) -> Option<File> {
    let path = dir.join(run);
    std::fs::create_dir_all(dir).ok()?;
    let file = File::create(&path).ok()?;
    if file.lock().is_err() {
        // An unlocked file says "ended": never leave one behind.
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(file)
}

fn ended_in(dir: &Path, run: &str) -> bool {
    // A run id is hex: anything else names no file of Studio's.
    if run.is_empty() || !run.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(file) = File::open(dir.join(run)) else {
        return false;
    };
    match file.try_lock() {
        // Unlocked when `file` drops here.
        Ok(()) => true,
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A held run is live, a released one ended, and an unknown one is
    /// never taken for ended.
    #[test]
    fn only_a_released_lock_says_a_run_ended() {
        let dir =
            std::env::temp_dir().join(format!("nodedb-studio-runs-test-{}", std::process::id()));
        let held = hold_in(&dir, "0000aaaa").expect("holds");
        assert!(!ended_in(&dir, "0000aaaa"), "a held run is live");
        drop(held);
        assert!(ended_in(&dir, "0000aaaa"), "a released run ended");
        assert!(!ended_in(&dir, "0000bbbb"), "no file: unknown");
        assert!(!ended_in(&dir, "../0000aaaa"), "not a run id");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
