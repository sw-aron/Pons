//! Checkpoints and undo.
//!
//! Every snapshot rewrites a lane's working-copy commit, and jj records the
//! old commit as the new one's predecessor in the operation log (its
//! "evolution log"). Those predecessors are the lane's checkpoints. Undo
//! restores one of them as a new snapshot, so nothing is destroyed and an
//! undo can itself be undone.

use std::path::PathBuf;
use std::sync::Arc;

use futures::{StreamExt as _, TryStreamExt as _};
use jj_lib::commit::Commit;
use jj_lib::evolution::walk_predecessors;
use jj_lib::matchers::EverythingMatcher;
use jj_lib::merge::Merge;
use jj_lib::merged_tree::MergedTree;
use jj_lib::object_id::ObjectId as _;
use jj_lib::ref_name::WorkspaceNameBuf;
use jj_lib::repo::{ReadonlyRepo, Repo as _};
use jj_lib::rewrite::merge_commit_trees;
use serde::{Deserialize, Serialize};

use crate::error::{Context, Error, Result};
use crate::repo::{FileChange, PonsRepo, parent_commits};

/// How far back `checkpoints` looks.
const MAX_CHECKPOINTS: usize = 500;

/// One earlier (or the current) state of a lane's change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub commit_id: String,
    /// When this state was recorded (Unix seconds).
    pub time: i64,
    /// The Pons operation that recorded it, e.g. "pons: snapshot auth-fix".
    pub operation: String,
    /// Files changed relative to the state's base (trunk at the time).
    pub files: Vec<FileChange>,
    /// What changed since the checkpoint before it, in a few words.
    pub summary: String,
    /// This is the lane's state right now.
    pub current: bool,
}

/// Result of `pons checkpoints`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointList {
    pub lane: String,
    pub change_id: String,
    /// Newest first; the first entry is the current state.
    pub checkpoints: Vec<Checkpoint>,
}

/// Result of `pons undo`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoOutcome {
    pub lane: String,
    pub change_id: String,
    /// The checkpoint whose files were restored.
    pub restored: String,
    /// The lane's state before the undo (undo again, or `--to` this, to go back).
    pub previous_commit_id: String,
    /// The new snapshot holding the restored files.
    pub commit_id: String,
    /// Files changed relative to the lane's base after the undo.
    pub files: Vec<FileChange>,
    /// The restored files conflict with trunk changes made since the
    /// checkpoint (only possible when the lane was synced in between).
    pub has_conflict: bool,
}

struct State {
    commit: Commit,
    time: i64,
    operation: String,
}

impl PonsRepo {
    /// Earlier states of a lane's current change, newest first.
    pub async fn checkpoints(&self, lane: &str) -> Result<CheckpointList> {
        let (repo, commit, _) = self.lane_commit(lane).await?;
        let states = evolution(&repo, &commit).await?;
        let mut checkpoints = Vec::with_capacity(states.len());
        for (i, state) in states.iter().enumerate() {
            let base = base_tree(&repo, &state.commit).await?;
            let files = diff_files(&base, &state.commit.tree()).await?;
            let summary = match states.get(i + 1) {
                Some(older) => {
                    summarize(&diff_files(&older.commit.tree(), &state.commit.tree()).await?)
                }
                None => "start of the change".to_owned(),
            };
            checkpoints.push(Checkpoint {
                commit_id: state.commit.id().hex(),
                time: state.time,
                operation: state.operation.clone(),
                files,
                summary,
                current: i == 0,
            });
        }
        Ok(CheckpointList {
            lane: lane.to_owned(),
            change_id: commit.change_id().reverse_hex(),
            checkpoints,
        })
    }

    /// Restore a lane's files to an earlier checkpoint (by commit id prefix),
    /// or by default to the most recent state that differs from now. The
    /// result is a new snapshot; the state it replaces stays a checkpoint.
    pub async fn undo(&self, lane: &str, to: Option<&str>) -> Result<UndoOutcome> {
        let record = self.require_lane(lane)?;
        let _hold = self.hold_lane(lane)?;
        let lane_path = PathBuf::from(&record.path);
        // Record what's on disk first, so the undo itself never loses edits.
        self.snapshot_path(&lane_path).await?;

        // Load through the lane's own workspace, so the commits we write and
        // the working copy we update share one store.
        let mut ws = self.load_workspace(&lane_path)?;
        let repo = ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let ws_name = WorkspaceNameBuf::from(lane);
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::NoSuchLane(lane.to_owned()))?;
        let current = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        let states = evolution(&repo, &current).await?;

        let target = match to {
            Some(prefix) => {
                let prefix = prefix.trim().to_ascii_lowercase();
                if prefix.is_empty() {
                    return Err(Error::Invalid("--to needs a commit id prefix".into()));
                }
                let matches: Vec<&State> = states
                    .iter()
                    .filter(|s| s.commit.id().hex().starts_with(&prefix))
                    .collect();
                match matches.as_slice() {
                    [one] => one.commit.clone(),
                    [] => {
                        return Err(Error::Invalid(format!(
                            "no checkpoint of lane {lane:?} starts with {prefix:?}; see `pons checkpoints {lane}`"
                        )));
                    }
                    _ => {
                        return Err(Error::Invalid(format!(
                            "{prefix:?} matches {} checkpoints of lane {lane:?}; use more characters",
                            matches.len()
                        )));
                    }
                }
            }
            None => states
                .iter()
                .skip(1)
                .find(|s| s.commit.tree().tree_ids() != current.tree().tree_ids())
                .map(|s| s.commit.clone())
                .ok_or_else(|| {
                    Error::Invalid(format!("lane {lane:?} has no earlier state to go back to"))
                })?,
        };
        if target.tree().tree_ids() == current.tree().tree_ids() {
            return Err(Error::Invalid(format!(
                "lane {lane:?} already has the files of checkpoint {}",
                short(&target.id().hex())
            )));
        }

        // Same base: take the checkpoint's tree as is. If the lane was synced
        // since, replay the checkpoint's changes onto the current base so
        // trunk's newer commits aren't reverted.
        let new_tree = if target.parent_ids() == current.parent_ids() {
            target.tree()
        } else {
            let current_base = base_tree(&repo, &current).await?;
            let target_base = base_tree(&repo, &target).await?;
            MergedTree::merge(Merge::from_vec(vec![
                (current_base, "current base".to_owned()),
                (target_base, "checkpoint base".to_owned()),
                (target.tree(), "checkpoint".to_owned()),
            ]))
            .await
            .ctx("replaying checkpoint onto the current base")?
        };

        // Restoring files mustn't overwrite edits under frozen paths (L132)
        // that no snapshot recorded.
        crate::case_freeze::refuse_overwrite(
            repo.as_ref(),
            &lane_path,
            &format!("undo lane {lane}"),
            &current,
            &new_tree,
        )
        .await?;

        let mut tx = repo.start_transaction();
        tx.set_attribute("pons.lane".into(), lane.into());
        let restored = tx
            .repo_mut()
            .rewrite_commit(&current)
            .set_tree(new_tree)
            .write()
            .await
            .ctx("writing restored snapshot")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        let repo = tx
            .commit(format!(
                "pons: undo lane {lane} to {}",
                short(&target.id().hex())
            ))
            .await
            .ctx("committing undo")?;
        crate::lane_lock::before_lane_write(&self.root, lane);
        ws.check_out(repo.op_id().clone(), None, &restored)
            .await
            .ctx("updating lane files")?;

        let base = base_tree(&repo, &restored).await?;
        Ok(UndoOutcome {
            lane: lane.to_owned(),
            change_id: restored.change_id().reverse_hex(),
            restored: target.id().hex(),
            previous_commit_id: current.id().hex(),
            commit_id: restored.id().hex(),
            files: diff_files(&base, &restored.tree()).await?,
            has_conflict: restored.tree().has_conflict(),
        })
    }
}

/// The commit and its predecessors, newest first, without repeats.
async fn evolution(repo: &Arc<ReadonlyRepo>, commit: &Commit) -> Result<Vec<State>> {
    let entries: Vec<_> = walk_predecessors(repo, std::slice::from_ref(commit.id()))
        .take(MAX_CHECKPOINTS)
        .try_collect()
        .await
        .ctx("reading the lane's history")?;
    let mut seen = std::collections::HashSet::new();
    let mut states = Vec::new();
    for entry in entries {
        if !seen.insert(entry.commit.id().clone()) {
            continue;
        }
        let (time, operation) = match &entry.operation {
            Some(op) => (
                op.metadata().time.end.timestamp.0 / 1000,
                op.metadata().description.clone(),
            ),
            None => (
                entry.commit.committer().timestamp.timestamp.0 / 1000,
                String::new(),
            ),
        };
        states.push(State {
            commit: entry.commit,
            time,
            operation,
        });
    }
    Ok(states)
}

async fn base_tree(repo: &Arc<ReadonlyRepo>, commit: &Commit) -> Result<MergedTree> {
    let parents = parent_commits(repo, commit).await?;
    merge_commit_trees(repo.as_ref(), &parents)
        .await
        .ctx("merging parents")
}

async fn diff_files(from: &MergedTree, to: &MergedTree) -> Result<Vec<FileChange>> {
    let mut files = Vec::new();
    let mut diff = from.diff(to, &EverythingMatcher);
    while let Some(entry) = diff.next().await {
        let values = entry.values.ctx("diffing")?;
        let kind = if !values.after.is_resolved() {
            "conflict"
        } else if values.before.is_absent() {
            "added"
        } else if values.after.is_absent() {
            "deleted"
        } else {
            "modified"
        };
        files.push(FileChange {
            path: entry.path.as_internal_file_string().to_owned(),
            kind: kind.to_owned(),
        });
    }
    Ok(files)
}

/// "modified app.txt, added b.txt and 2 more".
fn summarize(files: &[FileChange]) -> String {
    if files.is_empty() {
        return "no file changes (rebased or described)".to_owned();
    }
    let mut parts: Vec<String> = files
        .iter()
        .take(3)
        .map(|f| format!("{} {}", f.kind, f.path))
        .collect();
    if files.len() > 3 {
        parts.push(format!("and {} more", files.len() - 3));
    }
    parts.join(", ")
}

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}
