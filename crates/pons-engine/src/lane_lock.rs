//! A lane's lock (`.pons/locks/<lane>.lock`, a file lock). A cleanup holds
//! it alone while it checks the lane one last time and moves its build
//! output out. Whatever changes a lane (landing, unlanding, syncing,
//! undoing or removing it, recording new work in it) or starts work in it
//! (an agent, a queued agent or follow-up, a preview) holds it shared, and
//! waits while a cleanup has it. Rewrites that move lanes (adopting git's
//! changes when they move lanes, fetch rebasing trunk onto the remote) hold
//! every lane's, in name order, from their snapshots through their
//! checkouts. So nothing that would make a finished lane
//! unfinished slips in between a cleanup's last check and its moves. A lock
//! is released when its [`LaneHold`] is dropped, or when the process ends.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::error::{Error, Result, io_err};

/// How long (ms) a change to a lane waits for a cleanup's last check and
/// moves (seconds at most) before giving up.
static HOLD_WAIT_MS: AtomicU64 = AtomicU64::new(120_000);

/// How long changes to a lane wait for a cleanup that has it (tests).
#[doc(hidden)]
pub fn set_lane_hold_wait(wait: Duration) {
    let ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    HOLD_WAIT_MS.store(ms, Ordering::Relaxed);
}

/// Called with the repo root and a lane's name right before Pons rewrites
/// that lane's files (tests check the lane's lock is held then).
type WriteProbe = Box<dyn Fn(&Path, &str) + Send + Sync>;
static WRITE_PROBE: Mutex<Option<WriteProbe>> = Mutex::new(None);

/// Run `probe` right before Pons rewrites any lane's files (tests).
#[doc(hidden)]
pub fn set_lane_write_probe(probe: Option<WriteProbe>) {
    *WRITE_PROBE.lock().unwrap_or_else(|e| e.into_inner()) = probe;
}

/// Pons is about to rewrite lane `lane`'s files: its lock must be held.
pub(crate) fn before_lane_write(root: &Path, lane: &str) {
    if let Some(probe) = WRITE_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        probe(root, lane);
    }
}

/// A lane's lock, held (shared or alone). Released on drop.
#[must_use = "the lock is released when this is dropped"]
pub struct LaneHold {
    _file: Option<File>,
}

impl LaneHold {
    /// Whether a lock is actually held (none outside a Pons repo, or for a
    /// name no lane can have).
    pub fn is_held(&self) -> bool {
        self._file.is_some()
    }
}

fn lock_file(root: &Path, lane: &str) -> Result<Option<File>> {
    let pons = root.join(".pons");
    // Not a Pons repo, or not a lane's name: nothing to keep in step with.
    if !pons.is_dir() || pons_core::validate_lane_name(lane).is_err() {
        return Ok(None);
    }
    let dir = pons.join("locks");
    std::fs::create_dir_all(&dir).map_err(io_err(format!("creating {}", dir.display())))?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{lane}.lock")))
        .map(Some)
        .map_err(io_err(format!("opening lane {lane}'s lock")))
}

/// Wait (up to `wait`) for the lock: `false` when it stayed taken.
fn acquire(file: &File, shared: bool, wait: Duration) -> Result<bool> {
    let deadline = Instant::now() + wait;
    loop {
        let tried = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match tried {
            Ok(()) => return Ok(true),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(io_err("locking the lane")(e));
            }
        }
    }
}

/// Hold lane `lane`'s lock, shared, while changing it or starting work in
/// it. Waits while a cleanup checks and moves its build output, and fails
/// if that takes too long.
pub fn hold_lane(root: &Path, lane: &str) -> Result<LaneHold> {
    let Some(file) = lock_file(root, lane)? else {
        return Ok(LaneHold { _file: None });
    };
    let wait = Duration::from_millis(HOLD_WAIT_MS.load(Ordering::Relaxed));
    if acquire(&file, true, wait)? {
        Ok(LaneHold { _file: Some(file) })
    } else {
        Err(Error::Busy(format!(
            "lane {lane} is having its build output cleaned; try again in a moment"
        )))
    }
}

/// Take lane `lane`'s lock alone, for a cleanup's last check and moves:
/// `None` when something else still holds it after `wait`.
pub fn reserve_lane(root: &Path, lane: &str, wait: Duration) -> Result<Option<LaneHold>> {
    let Some(file) = lock_file(root, lane)? else {
        return Ok(None);
    };
    Ok(acquire(&file, false, wait)?.then_some(LaneHold { _file: Some(file) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_share_the_lock_and_a_cleanup_waits_for_them() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // Not a Pons repo: nothing to hold.
        assert!(!hold_lane(root, "a").unwrap().is_held());
        std::fs::create_dir(root.join(".pons")).unwrap();
        // Nor for a name no lane can have.
        assert!(!hold_lane(root, "../a").unwrap().is_held());
        assert!(!root.join("a.lock").exists());

        let first = hold_lane(root, "a").unwrap();
        let second = hold_lane(root, "a").unwrap();
        assert!(first.is_held() && second.is_held());
        // Another lane is free.
        assert!(reserve_lane(root, "b", Duration::ZERO).unwrap().is_some());
        assert!(reserve_lane(root, "a", Duration::ZERO).unwrap().is_none());
        drop(first);
        assert!(reserve_lane(root, "a", Duration::ZERO).unwrap().is_none());
        drop(second);
        // A lock outlives its drop for a moment when another thread forks
        // just then (the child shares it until it execs): wait a little,
        // as the real callers do.
        let soon = Duration::from_secs(5);
        let cleanup = reserve_lane(root, "a", soon).unwrap().unwrap();
        // While a cleanup has it, a change waits, then gives up.
        set_lane_hold_wait(Duration::from_millis(50));
        let err = hold_lane(root, "a").err().unwrap();
        set_lane_hold_wait(Duration::from_secs(120));
        assert!(matches!(err, Error::Busy(_)), "{err}");
        assert!(err.to_string().contains("cleaned"), "{err}");
        drop(cleanup);
        let file = lock_file(root, "a").unwrap().unwrap();
        assert!(acquire(&file, true, soon).unwrap());
    }
}
