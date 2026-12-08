//! Saving a lane's unfinished work on the git remote (`pons push --lane`,
//! used by a paused exit, #129): the lane's current files go to the branch
//! `pons/wip/<lane>`, never trunk, and never with a force push.
//!
//! A lane's change is rewritten on every snapshot, so pushing its commit
//! again later usually isn't a fast-forward. When the branch already exists
//! and the lane's commit doesn't descend from it, Pons pushes a checkpoint
//! commit instead: the lane's tree on top of the branch's tip. The branch
//! only ever moves forward, so nobody's copy of it is clobbered.

use std::process::Stdio;

use serde::{Deserialize, Serialize};

use crate::bridge::cloud_env;
use crate::checks::git_output;
use crate::error::{Error, Result, io_err};
use crate::repo::PonsRepo;

/// The branch a lane is saved to: `pons/wip/<lane>` (characters git
/// refuses in a branch name become `-`).
pub fn wip_branch(lane: &str) -> String {
    let lane: String = lane
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let lane = lane.trim_matches(|c| c == '-' || c == '.' || c == '/');
    let lane = if lane.is_empty() { "lane" } else { lane };
    format!("pons/wip/{lane}")
}

/// What [`PonsRepo::push_lane`] did.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LanePush {
    pub lane: String,
    pub remote: String,
    pub branch: String,
    /// The commit the branch now points at.
    pub commit_id: String,
    /// False when the branch already had exactly this.
    pub pushed: bool,
    /// The branch existed and had moved on, so a checkpoint commit (the
    /// lane's files on top of the branch's tip) was pushed.
    pub checkpoint: bool,
}

impl PonsRepo {
    /// Push a lane's current work to `pons/wip/<lane>` on the git remote.
    /// Never forces and never touches trunk.
    pub async fn push_lane(&self, lane: &str) -> Result<LanePush> {
        let remote = self.require_remote()?;
        let view = self.lane(lane).await?;
        let commit = view.commit_id.clone();
        let branch = wip_branch(lane);
        let creds = self.credentials()?;
        self.check_push(creds.as_ref(), &remote)?;
        let env = cloud_env(&self.root, &remote)?;
        let redact = |text: &[u8]| {
            let text = String::from_utf8_lossy(text).trim().to_owned();
            creds.as_ref().map_or(text.clone(), |c| c.redact(&text))
        };
        let git = |args: &[&str]| {
            pons_core::accounts::git_command(creds.as_ref())
                .args(args)
                .envs(env.clone())
                .current_dir(&self.root)
                .stdin(Stdio::null())
                .output()
                .map_err(io_err("running git"))
        };

        let refname = format!("refs/heads/{branch}");
        let listed = git(&["ls-remote", &remote, &refname])?;
        if !listed.status.success() {
            return Err(Error::Invalid(format!(
                "reading {branch} on {remote} failed: {}",
                redact(&listed.stderr)
            )));
        }
        let existing = String::from_utf8_lossy(&listed.stdout)
            .split_whitespace()
            .next()
            .map(str::to_owned);
        let mut checkpoint = false;
        let target = match existing.as_deref() {
            None => commit.clone(),
            Some(tip) if tip == commit => {
                return Ok(LanePush {
                    lane: lane.to_owned(),
                    remote,
                    branch,
                    commit_id: commit,
                    pushed: false,
                    checkpoint: false,
                });
            }
            Some(tip) => {
                let fetched = git(&["fetch", "--quiet", "--no-tags", &remote, &refname])?;
                if !fetched.status.success() {
                    return Err(Error::Invalid(format!(
                        "fetching {branch} from {remote} failed: {}",
                        redact(&fetched.stderr)
                    )));
                }
                let descends = std::process::Command::new("git")
                    .args(["merge-base", "--is-ancestor", tip, &commit])
                    .current_dir(&self.root)
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if descends {
                    commit.clone()
                } else {
                    let tree =
                        git_output(&self.root, &["rev-parse", &format!("{commit}^{{tree}}")])?;
                    let tip_tree =
                        git_output(&self.root, &["rev-parse", &format!("{tip}^{{tree}}")])?;
                    if tree.trim() == tip_tree.trim() {
                        // Same files already saved.
                        return Ok(LanePush {
                            lane: lane.to_owned(),
                            remote,
                            branch,
                            commit_id: tip.to_owned(),
                            pushed: false,
                            checkpoint: false,
                        });
                    }
                    checkpoint = true;
                    self.checkpoint_commit(tree.trim(), tip, lane, &view.lane.intent)?
                }
            }
        };
        let refspec = format!("{target}:{refname}");
        let out = git(&["push", "--quiet", &remote, &refspec])?;
        if !out.status.success() {
            let stderr = redact(&out.stderr);
            if stderr.contains("rejected")
                || stderr.contains("non-fast-forward")
                || stderr.contains("fetch first")
            {
                return Err(Error::Invalid(format!(
                    "{remote} refused {branch}: it moved while saving; Pons never force-pushes, so try again"
                )));
            }
            return Err(Error::Invalid(format!(
                "pushing {branch} to {remote} failed: {stderr}"
            )));
        }
        Ok(LanePush {
            lane: lane.to_owned(),
            remote,
            branch,
            commit_id: target,
            pushed: true,
            checkpoint,
        })
    }

    /// A commit with `tree` on top of `parent`, as the repo's identity.
    fn checkpoint_commit(
        &self,
        tree: &str,
        parent: &str,
        lane: &str,
        intent: &str,
    ) -> Result<String> {
        self.refresh_identity(false)?;
        let (name, email) = {
            let settings = self.settings.borrow();
            (
                settings.user_name().to_owned(),
                settings.user_email().to_owned(),
            )
        };
        let message = format!("Pons: save lane {lane}\n\n{}", intent.trim());
        let out = std::process::Command::new("git")
            .args(["commit-tree", tree, "-p", parent, "-m", &message])
            .env("GIT_AUTHOR_NAME", &name)
            .env("GIT_AUTHOR_EMAIL", &email)
            .env("GIT_COMMITTER_NAME", &name)
            .env("GIT_COMMITTER_EMAIL", &email)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .map_err(io_err("running git commit-tree"))?;
        if !out.status.success() {
            return Err(Error::Invalid(format!(
                "making a checkpoint commit for {lane} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wip_branch_names() {
        assert_eq!(wip_branch("fix-login"), "pons/wip/fix-login");
        assert_eq!(wip_branch("a b:c"), "pons/wip/a-b-c");
        assert_eq!(wip_branch("--"), "pons/wip/lane");
    }
}
