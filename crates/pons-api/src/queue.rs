//! `pons queue run`: land queued lanes one at a time.
//!
//! The queue itself lives in the repo's metadata (see `Request::QueueAdd`
//! and friends). Running it happens here, in the caller's process, like
//! `pons test`: each lane is synced onto trunk, tested if the repo has
//! checks, and landed if green, all through [`dispatch`]. The daemon only
//! sees short requests, so a long check never blocks other agents.
//!
//! Two runners at once would race for trunk, so a run holds
//! `.pons/queue.lock` (with its pid; a lock left by a dead process is
//! taken over).

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use pons_core::{QueueEntry, QueueStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Request, decode, dispatch, land_tested};

/// What happened to one lane in a run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueLaneResult {
    pub lane: String,
    pub landed: bool,
    /// The new trunk commit when it landed.
    pub commit_id: Option<String>,
    /// Why it didn't land (it stays in the queue as failed).
    pub reason: Option<String>,
    /// Check results, when the repo has checks.
    pub test: Option<pons_engine::TestOutcome>,
}

/// Result of `pons queue run`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueRun {
    /// One entry per lane tried, in order.
    pub results: Vec<QueueLaneResult>,
    /// The queue afterwards (failed lanes, and anything added meanwhile
    /// that this run didn't reach).
    pub queue: Vec<QueueEntry>,
}

/// Land every queued lane in order: sync, test (when checks are
/// configured), land; a lane that fails is marked failed with the reason and
/// the run moves on.
pub async fn queue_run(repo: &Path) -> Result<QueueRun, String> {
    let root = pons_engine::find_root(repo).map_err(|e| e.to_string())?;
    let _lock = QueueLock::acquire(&root)?;
    let mut tried: HashSet<String> = HashSet::new();
    let mut results = Vec::new();
    loop {
        let queue: Vec<QueueEntry> = decode(dispatch(repo, Request::QueueList).await?)?;
        let Some(next) = queue
            .into_iter()
            .find(|e| e.status == QueueStatus::Queued && !tried.contains(&e.lane))
        else {
            break;
        };
        let lane = next.lane;
        tried.insert(lane.clone());
        let result = land_one(repo, &lane).await;
        if result.landed {
            dispatch(repo, Request::QueueRemove { lane: lane.clone() }).await?;
        } else {
            dispatch(
                repo,
                Request::QueueFail {
                    lane: lane.clone(),
                    reason: result.reason.clone().unwrap_or_default(),
                },
            )
            .await?;
        }
        results.push(result);
    }
    let queue = decode(dispatch(repo, Request::QueueList).await?)?;
    Ok(QueueRun { results, queue })
}

async fn land_one(repo: &Path, lane: &str) -> QueueLaneResult {
    let mut result = QueueLaneResult {
        lane: lane.to_owned(),
        landed: false,
        commit_id: None,
        reason: None,
        test: None,
    };
    // Whether trunk has checks decides between `land --test` and a plain
    // sync and land.
    let review = match dispatch(
        repo,
        Request::Review {
            lane: lane.to_owned(),
        },
    )
    .await
    {
        Ok(review) => review,
        Err(e) => {
            result.reason = Some(e);
            return result;
        }
    };
    let has_checks = review["configured_checks"]
        .as_array()
        .is_some_and(|c| !c.is_empty());
    if has_checks {
        match land_tested(repo, lane).await {
            Ok(tested) => {
                if let Some(landed) = &tested.land {
                    result.landed = true;
                    result.commit_id = Some(landed.commit_id.clone());
                } else {
                    let failing: Vec<&str> = tested
                        .test
                        .results
                        .iter()
                        .filter(|r| r.status != pons_core::CheckStatus::Pass)
                        .map(|r| r.name.as_str())
                        .collect();
                    result.reason = Some(format!("checks did not pass: {}", failing.join(", ")));
                }
                result.test = Some(tested.test);
            }
            Err(e) => result.reason = Some(e),
        }
        return result;
    }
    let synced = dispatch(
        repo,
        Request::Sync {
            lane: Some(lane.to_owned()),
        },
    )
    .await;
    match synced {
        Ok(sync) if sync["has_conflict"] == Value::Bool(true) => {
            result.reason = Some(format!(
                "conflicts with trunk after syncing; resolve them in lane {lane:?} and queue it again"
            ));
            return result;
        }
        Ok(_) => {}
        Err(e) => {
            result.reason = Some(e);
            return result;
        }
    }
    match dispatch(
        repo,
        Request::Land {
            lane: lane.to_owned(),
            allow_secrets: Vec::new(),
            drop_frozen_edits: false,
            waived_version: None,
            set: None,
        },
    )
    .await
    .and_then(decode::<pons_engine::LandOutcome>)
    {
        Ok(landed) => {
            result.landed = true;
            result.commit_id = Some(landed.commit_id);
        }
        Err(e) => result.reason = Some(e),
    }
    result
}

/// `.pons/queue.lock`, removed on drop.
struct QueueLock {
    path: PathBuf,
}

impl QueueLock {
    fn acquire(root: &Path) -> Result<Self, String> {
        let path = root.join(pons_core::PONS_DIR).join("queue.lock");
        for _ in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    let _ = write!(file, "{}", std::process::id());
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let holder = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok());
                    match holder {
                        Some(pid) if pons_platform::process::pid_alive(pid) => {
                            return Err(format!(
                                "the landing queue is already being run (pid {pid}); wait for it, or remove {} if that's wrong",
                                path.display()
                            ));
                        }
                        // Left behind by a runner that died: take it over.
                        _ => {
                            let _ = std::fs::remove_file(&path);
                        }
                    }
                }
                Err(e) => return Err(format!("creating {}: {e}", path.display())),
            }
        }
        Err(format!("couldn't take {}", path.display()))
    }
}

impl Drop for QueueLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_and_recovers_from_dead_holders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(pons_core::PONS_DIR)).unwrap();
        let lock = QueueLock::acquire(dir.path()).unwrap();
        let err = QueueLock::acquire(dir.path()).err().unwrap();
        assert!(err.contains("already being run"), "{err}");
        drop(lock);
        let lock_path = dir.path().join(pons_core::PONS_DIR).join("queue.lock");
        assert!(!lock_path.exists());
        // A pid that can't be running.
        std::fs::write(&lock_path, "999999999").unwrap();
        let _lock = QueueLock::acquire(dir.path()).unwrap();
    }
}
