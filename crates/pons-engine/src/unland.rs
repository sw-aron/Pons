//! Rolling back a landing: what `pons set land` does in the repos it
//! already landed when a later repo fails.
//!
//! A landing is one jj operation (`pons: land <lane>`): the lane's change
//! is rewritten with trailers and becomes trunk, and the lane moves on to a
//! fresh empty change. Rolling back is a new operation that reverses it, so
//! the op log keeps both: trunk goes back to the commit it had, and the
//! lane's change (same change id, original message, plus anything edited in
//! the lane since) is the lane's working copy again, on that commit.
//!
//! Only the latest landing can be rolled back, and only while it hasn't
//! reached the remote: a landing that was pushed is the remote's now, and
//! undoing it would need a force push, which Pons never does.

use std::path::PathBuf;

use jj_lib::git;
use jj_lib::object_id::ObjectId as _;
use jj_lib::op_store::RefTarget;
use jj_lib::ref_name::{RefName, WorkspaceNameBuf};
use jj_lib::repo::Repo as _;
use pons_core::LaneStatus;
use pons_core::issues::IssueState;
use serde::{Deserialize, Serialize};

use crate::checks::git_output;
use crate::error::{Context, Error, Result};
use crate::repo::{PonsRepo, now};

/// Result of [`PonsRepo::unland`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlandOutcome {
    pub lane: String,
    /// The change that is back in the lane.
    pub change_id: String,
    /// The landed commit that was taken off trunk.
    pub unlanded_commit_id: String,
    /// Trunk's tip again (the commit before the landing).
    pub trunk_commit_id: String,
    /// The lane's working-copy commit now.
    pub commit_id: String,
}

impl PonsRepo {
    /// Take the latest landing of `change_id` (from `lane`) off trunk and
    /// put the change back in the lane, as if it had never landed.
    ///
    /// Refuses when trunk has moved past the landing, the landing is on the
    /// remote already, or the lane has moved off it (synced elsewhere).
    pub async fn unland(&self, lane: &str, change_id: &str) -> Result<UnlandOutcome> {
        let record = self.require_lane(lane)?;
        let _hold = self.hold_lane(lane)?;
        // An empty change id means the lane's most recent landing.
        let latest;
        let change_id = if change_id.trim().is_empty() {
            latest = self
                .meta
                .recent_landings(200)?
                .into_iter()
                .find(|l| l.lane == lane)
                .ok_or_else(|| {
                    Error::Invalid(format!("lane {lane:?} has no landing to roll back"))
                })?
                .change_id;
            latest.as_str()
        } else {
            change_id
        };
        let landing = self.meta.landing_for_change(change_id)?.ok_or_else(|| {
            Error::Invalid(format!("change {change_id} has no landing to roll back"))
        })?;
        if landing.lane != lane {
            return Err(Error::Invalid(format!(
                "change {change_id} was landed from lane {:?}, not {lane:?}",
                landing.lane
            )));
        }
        let lane_path = PathBuf::from(&record.path);
        // Edits made in the lane since the landing come along.
        self.snapshot_path(&lane_path).await?;
        let mut lane_ws = self.load_workspace(&lane_path)?;
        let repo = lane_ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;

        let trunk = self.trunk_commit(&repo).await?;
        if trunk.id().hex() != landing.commit_id {
            return Err(Error::Invalid(format!(
                "can't roll back {}: trunk has moved on to {} since it landed",
                short(&landing.commit_id),
                short(&trunk.id().hex())
            )));
        }
        if self.syncs_with_remote()
            && let Some(remote) = self.remote()
            && let Some(remote_tip) =
                crate::bridge::remote_trunk(&self.root, &remote, &self.trunk_name())
            && (remote_tip == landing.commit_id
                || git_output(
                    &self.root,
                    &[
                        "merge-base",
                        "--is-ancestor",
                        &landing.commit_id,
                        &remote_tip,
                    ],
                )
                .is_ok())
        {
            return Err(Error::Invalid(format!(
                "can't roll back {}: it is already on {remote}/{}, and Pons never force-pushes; \
                 revert it with a new landing instead",
                short(&landing.commit_id),
                self.trunk_name()
            )));
        }
        let [base_id] = trunk.parent_ids() else {
            return Err(Error::Invalid(format!(
                "can't roll back {}: it is a merge commit",
                short(&landing.commit_id)
            )));
        };
        let base_id = base_id.clone();

        let ws_name = WorkspaceNameBuf::from(lane);
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::NoSuchLane(lane.to_owned()))?;
        let wc = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        if wc.parent_ids() != std::slice::from_ref(trunk.id()) {
            return Err(Error::Invalid(format!(
                "can't roll back {}: lane {lane:?} has moved off it since it landed",
                short(&landing.commit_id)
            )));
        }

        let mut tx = repo.start_transaction();
        tx.set_attribute("pons.lane".into(), lane.into());
        // The landed commit becomes the lane's change again: original
        // message (trailers dropped), the lane's current files.
        let restored = tx
            .repo_mut()
            .rewrite_commit(&trunk)
            .set_tree(wc.tree())
            .set_description(strip_trailers(trunk.description()))
            .write()
            .await
            .ctx("restoring lane change")?;
        // Move trunk back first, so the rewrite above doesn't carry it along.
        let trunk_name = self.trunk_name();
        tx.repo_mut()
            .set_local_bookmark_target(RefName::new(&trunk_name), RefTarget::normal(base_id));
        tx.repo_mut()
            .edit(ws_name.clone(), &restored)
            .await
            .ctx("pointing lane at its change")?;
        if wc.tree().tree_ids() != trunk.tree().tree_ids() {
            // Edits after landing: `restored` has them now, so the old
            // working-copy commit goes (`edit` only drops empty ones).
            tx.repo_mut().record_abandoned_commit(&wc);
        }
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        git::reset_head(tx.repo_mut(), &ws_name, &lane_path, (Some(&wc), &restored))
            .await
            .ctx("setting lane git HEAD")?;
        let export = git::export_refs(tx.repo_mut()).ctx("exporting to git")?;
        if !export.failed_bookmarks.is_empty() {
            return Err(Error::Backend {
                context: "exporting to git",
                message: format!("could not update git refs: {:?}", export.failed_bookmarks),
            });
        }
        let repo = tx
            .commit(format!(
                "pons: roll back landing of {lane} ({})",
                short(&landing.commit_id)
            ))
            .await
            .ctx("committing rollback")?;
        crate::lane_lock::before_lane_write(&self.root, lane);
        lane_ws
            .check_out(repo.op_id().clone(), None, &restored)
            .await
            .ctx("updating lane files")?;
        self.reapply_scope_permissions(lane).await;

        self.meta
            .delete_landing(&landing.change_id, &landing.commit_id)?;
        self.meta.update_lane(
            lane,
            &restored.change_id().reverse_hex(),
            &landing.intent,
            LaneStatus::Open,
        )?;
        // The issue link goes back to the lane, and an issue the landing
        // closed is reopened.
        if let Some(issue_id) = self.meta.landing_issue(&landing.change_id)? {
            self.meta.unlink_landing_issue(&landing.change_id)?;
            self.meta.link_lane_issue(lane, issue_id)?;
            if let Some(issue) = self.meta.get_issue(issue_id)? {
                let actor = record.provenance.actor.to_string();
                self.meta.add_issue_comment(
                    issue_id,
                    &actor,
                    &format!("Landing {} was rolled back", short(&landing.commit_id)),
                    now(),
                )?;
                if issue.state == IssueState::Closed {
                    let mut fields = issue.fields();
                    fields.state = IssueState::Open;
                    self.meta.update_issue_fields(issue_id, &fields, now())?;
                }
            }
        }
        Ok(UnlandOutcome {
            lane: lane.to_owned(),
            change_id: restored.change_id().reverse_hex(),
            unlanded_commit_id: landing.commit_id,
            trunk_commit_id: restored.parent_ids()[0].hex(),
            commit_id: restored.id().hex(),
        })
    }
}

/// A landed message without its trailing paragraph of `Pons-` trailers.
fn strip_trailers(message: &str) -> String {
    let message = message.trim_end();
    match message.rsplit_once("\n\n") {
        Some((body, last)) if last.lines().all(|l| l.starts_with("Pons-")) => body.to_owned(),
        _ => message.to_owned(),
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(12)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_the_trailer_paragraph_only() {
        assert_eq!(
            strip_trailers("Fix it\n\nMore.\n\nPons-Change: abc\nPons-Lane: l\nPons-Set: set-1\n"),
            "Fix it\n\nMore."
        );
        assert_eq!(strip_trailers("Fix it"), "Fix it");
        assert_eq!(
            strip_trailers("Fix it\n\nNot: a trailer"),
            "Fix it\n\nNot: a trailer"
        );
    }
}
