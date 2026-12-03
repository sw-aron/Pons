//! Publishing landings through pull requests (`land_via = "pr"`).
//!
//! Landing stays local and instant. Publishing happens afterwards, one
//! landing at a time, oldest first: push the landing's commit to a branch,
//! open a pull request, wait for CI, squash-merge it, then fetch. `fetch`
//! recognizes the squash commit as the landing (by its `Pons-Change` trailer,
//! or by an identical tree on the same base) and swaps it in for the local
//! commit instead of rebasing onto it (see `rebase_trunk_onto`).
//!
//! The engine only does the repo-side steps (what's unpublished, pushing a
//! branch, remembering PR state). Talking to GitHub through `gh` happens in
//! the caller's process (`pons_api::publish`), like checks do, so the daemon's
//! repo thread never waits on the network for long.
//!
//! PR state lives in `.pons/publish.json` (keyed by change id) rather than in
//! SQLite, so it needs no metadata migration.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;

use pons_core::config::{Authority, LandVia};
use pons_core::{Landing, PONS_DIR};
use serde::{Deserialize, Serialize};

use crate::checks::git_output;
use crate::error::{Error, Result, io_err};
use crate::repo::{PonsRepo, now};

/// Where a landing stands on its way to the remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishState {
    /// No pull request yet (it waits for the landings before it).
    Unpublished,
    /// A pull request is open and its checks are still running.
    ChecksPending,
    /// A check failed on the pull request; publishing stops here.
    ChecksFailed,
    /// GitHub refused to merge (e.g. a review is required), or the pull
    /// request was closed without merging.
    Blocked,
    /// Squash-merged; trunk has (or will have, after the next fetch) the
    /// squash commit in place of the local one.
    Merged,
}

impl PublishState {
    pub fn as_str(self) -> &'static str {
        match self {
            PublishState::Unpublished => "unpublished",
            PublishState::ChecksPending => "checks_pending",
            PublishState::ChecksFailed => "checks_failed",
            PublishState::Blocked => "blocked",
            PublishState::Merged => "merged",
        }
    }
}

/// What Pons remembers about a landing's pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRecord {
    pub number: u64,
    pub url: String,
    /// The head branch on the remote, `pons/<lane>-<change>`.
    pub branch: String,
    /// The commit last pushed to `branch`. When the landing is rebased (the
    /// remote moved on), the branch is pushed again.
    pub head_commit: String,
    pub state: PublishState,
    /// Failed check names, the merge error, and so on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The squash commit on the remote, once merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_commit: Option<String>,
    /// Unix seconds.
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PublishFile {
    /// Change id -> its pull request.
    #[serde(default)]
    prs: BTreeMap<String, PrRecord>,
}

/// One landing that is on local trunk but not on the remote yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnpublishedLanding {
    pub change_id: String,
    pub lane: String,
    pub commit_id: String,
    pub intent: String,
    /// The commit's full message (intent plus Pons trailers).
    pub message: String,
    pub state: PublishState,
    #[serde(default)]
    pub pr: Option<PrRecord>,
    /// The GitHub issue the landing's lane worked on; the pull request
    /// body gets `Closes #N`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishStatus {
    pub land_via: LandVia,
    pub authority: Authority,
    pub remote: Option<String>,
    pub trunk: String,
    /// Where `gh` should run (the repo root).
    pub root: PathBuf,
    /// Oldest first: the order they're published in.
    pub landings: Vec<UnpublishedLanding>,
    /// Why fetching failed, when it was asked for and failed.
    #[serde(default)]
    pub fetch_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchPush {
    pub remote: String,
    pub branch: String,
    pub commit_id: String,
}

/// A landing plus where it stands on the remote, for `pons log`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    #[serde(flatten)]
    pub landing: Landing,
    /// Whether the remote's trunk has it. None without a remote (or before
    /// the first fetch).
    #[serde(default)]
    pub published: Option<bool>,
    /// PR mode: where its pull request stands.
    #[serde(default)]
    pub publish_state: Option<PublishState>,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub publish_detail: Option<String>,
}

impl PonsRepo {
    fn publish_file_path(&self) -> PathBuf {
        self.root.join(PONS_DIR).join("publish.json")
    }

    fn load_publish_file(&self) -> Result<PublishFile> {
        let path = self.publish_file_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| Error::Invalid(format!("reading {}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PublishFile::default()),
            Err(e) => Err(io_err(format!("reading {}", path.display()))(e)),
        }
    }

    fn save_publish_file(&self, file: &PublishFile) -> Result<()> {
        let path = self.publish_file_path();
        let text = serde_json::to_string_pretty(file)
            .map_err(|e| Error::Invalid(format!("writing {}: {e}", path.display())))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(io_err(format!("writing {}", tmp.display())))?;
        std::fs::rename(&tmp, &path).map_err(io_err(format!("writing {}", path.display())))
    }

    /// The pull request recorded for a change, if any.
    pub fn pr_record(&self, change_id: &str) -> Result<Option<PrRecord>> {
        Ok(self.load_publish_file()?.prs.get(change_id).cloned())
    }

    /// Remember (or, with None, forget) a change's pull request.
    pub fn record_pr(&self, change_id: &str, pr: Option<PrRecord>) -> Result<()> {
        let mut file = self.load_publish_file()?;
        match pr {
            Some(mut pr) => {
                pr.updated_at = now();
                file.prs.insert(change_id.to_owned(), pr);
            }
            None => {
                file.prs.remove(change_id);
            }
        }
        self.save_publish_file(&file)
    }

    /// Called by fetch when the remote's squash commit took a landing's place.
    pub(crate) fn mark_published(&self, change_id: &str, squash: &str) -> Result<()> {
        let mut file = self.load_publish_file()?;
        if let Some(pr) = file.prs.get_mut(change_id) {
            pr.state = PublishState::Merged;
            pr.merged_commit = Some(squash.to_owned());
            pr.detail = None;
            pr.updated_at = now();
            self.save_publish_file(&file)?;
        }
        Ok(())
    }

    /// Commits on local trunk that the remote's trunk doesn't have, oldest
    /// first. None when there's no remote or it was never fetched.
    fn unpublished_commits(&self, trunk_commit: &str) -> Result<Option<Vec<String>>> {
        let Some(remote) = self.remote() else {
            return Ok(None);
        };
        let Some(theirs) = crate::bridge::remote_trunk(&self.root, &remote, &self.trunk_name())
        else {
            return Ok(None);
        };
        let ids = git_output(
            &self.root,
            &[
                "rev-list",
                "--reverse",
                "--first-parent",
                &format!("{theirs}..{trunk_commit}"),
            ],
        )?;
        Ok(Some(ids.lines().map(str::to_owned).collect()))
    }

    /// Landings waiting to be published, oldest first, with their PR state.
    /// With `fetch`, fetches the remote first so the list is current (and
    /// merged pull requests are adopted).
    pub async fn publish_status(&self, fetch: bool) -> Result<PublishStatus> {
        let mut fetch_error = None;
        if fetch {
            self.require_pr_mode()?;
            if let Err(e) = self.fetch().await {
                fetch_error = Some(e.to_string());
            }
        }
        let repo = self.load_repo().await?;
        let trunk = {
            use jj_lib::object_id::ObjectId as _;
            self.trunk_commit(&repo).await?.id().hex()
        };
        let file = self.load_publish_file()?;
        let mut landings = Vec::new();
        for commit in self.unpublished_commits(&trunk)?.unwrap_or_default() {
            let message = git_output(&self.root, &["show", "-s", "--format=%B", &commit])?;
            let landing = self.meta.landing_for_commit(&commit)?;
            let (change_id, lane, intent) = match landing {
                Some(l) => (l.change_id, l.lane, l.intent),
                None => (
                    trailer(&message, "Pons-Change").unwrap_or_else(|| commit.clone()),
                    trailer(&message, "Pons-Lane").unwrap_or_else(|| "(git)".to_owned()),
                    message.lines().next().unwrap_or("").to_owned(),
                ),
            };
            let pr = file.prs.get(&change_id).cloned();
            let state = pr.as_ref().map_or(PublishState::Unpublished, |p| p.state);
            let issue = self.landing_issue_number(&change_id)?;
            landings.push(UnpublishedLanding {
                change_id,
                lane,
                commit_id: commit,
                intent,
                message: message.trim_end().to_owned(),
                state,
                pr,
                issue,
            });
        }
        let config = self.config();
        Ok(PublishStatus {
            land_via: config.land_via,
            authority: config.authority,
            remote: self.remote(),
            trunk: config.trunk,
            root: self.root.clone(),
            landings,
            fetch_error,
        })
    }

    fn require_pr_mode(&self) -> Result<()> {
        let config = self.config();
        if config.authority != Authority::Git {
            return Err(Error::Invalid(
                "publishing through pull requests needs git authority (`pons authority git`)"
                    .into(),
            ));
        }
        if config.land_via != LandVia::Pr {
            return Err(Error::Invalid(
                "this repo pushes trunk on every land; switch to pull requests with `pons authority --land-via pr`".into(),
            ));
        }
        Ok(())
    }

    /// Push the oldest unpublished landing to its PR branch on the remote
    /// (`pons/<lane>-<change>`), force-pushing over an older version of it.
    /// Never touches the remote's trunk.
    pub async fn publish_branch(&self, change_id: &str) -> Result<BranchPush> {
        self.require_pr_mode()?;
        let remote = self.remote().ok_or_else(|| {
            Error::Invalid(
                "this repo has no git remote; add one with `git remote add origin <url>`".into(),
            )
        })?;
        let status = self.publish_status(false).await?;
        let first = status.landings.first().ok_or_else(|| {
            Error::Invalid("nothing to publish: the remote has every landing".into())
        })?;
        if first.change_id != change_id {
            return Err(Error::Invalid(format!(
                "landings publish oldest first; the next one is {} ({}), not {change_id}",
                first.change_id,
                first.intent.lines().next().unwrap_or("")
            )));
        }
        let branch = pr_branch(&first.lane, &first.change_id);
        let refspec = format!("{}:refs/heads/{branch}", first.commit_id);
        let creds = self.credentials()?;
        self.check_push(creds.as_ref(), &remote)?;
        let out = pons_core::accounts::git_command(creds.as_ref())
            .args(["push", "--quiet", "--force", &remote, &refspec])
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .map_err(io_err("running git push"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr = creds
                .as_ref()
                .map_or(stderr.to_string(), |c| c.redact(&stderr));
            return Err(Error::Invalid(format!(
                "pushing {branch} to {remote} failed: {}",
                stderr.trim()
            )));
        }
        self.post_check_runs_after_push(&first.commit_id);
        Ok(BranchPush {
            remote,
            branch,
            commit_id: first.commit_id.clone(),
        })
    }

    /// Recent landings with whether (and how) each reached the remote.
    pub async fn log(&self, limit: usize) -> Result<Vec<LogEntry>> {
        let landings = self.meta.recent_landings(limit)?;
        let repo = self.load_repo().await?;
        let trunk = {
            use jj_lib::object_id::ObjectId as _;
            self.trunk_commit(&repo).await.ok().map(|c| c.id().hex())
        };
        let unpublished = match &trunk {
            Some(t) => self.unpublished_commits(t).unwrap_or(None),
            None => None,
        };
        let file = self.load_publish_file().unwrap_or_default();
        Ok(landings
            .into_iter()
            .map(|landing| {
                let pr = file.prs.get(&landing.change_id);
                let published = unpublished
                    .as_ref()
                    .map(|u| !u.contains(&landing.commit_id));
                let publish_state = match (pr, published) {
                    (Some(pr), _) => Some(pr.state),
                    (None, Some(false)) if self.config.borrow().land_via == LandVia::Pr => {
                        Some(PublishState::Unpublished)
                    }
                    _ => None,
                };
                LogEntry {
                    published,
                    publish_state,
                    pr_url: pr.map(|p| p.url.clone()),
                    pr_number: pr.map(|p| p.number),
                    publish_detail: pr.and_then(|p| p.detail.clone()),
                    landing,
                }
            })
            .collect())
    }
}

/// The PR head branch for a landing: `pons/<lane>-<first 8 of change id>`.
pub fn pr_branch(lane: &str, change_id: &str) -> String {
    let lane: String = lane
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let lane = lane.trim_matches(|c| c == '-' || c == '.');
    let lane = if lane.is_empty() { "landing" } else { lane };
    let short: String = change_id.chars().take(8).collect();
    format!("pons/{lane}-{short}")
}

/// The value of a trailer in a commit message's last paragraph.
pub(crate) fn trailer(message: &str, key: &str) -> Option<String> {
    let last = message.trim_end().rsplit("\n\n").next().unwrap_or("");
    last.lines().find_map(|line| {
        let (k, v) = line.split_once(": ")?;
        (k == key).then(|| v.trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_are_git_safe() {
        assert_eq!(
            pr_branch("auth-fix", "kxyzabcdefgh"),
            "pons/auth-fix-kxyzabcd"
        );
        assert_eq!(pr_branch("(git)", "abc"), "pons/git-abc");
        assert_eq!(pr_branch("()", "abc"), "pons/landing-abc");
    }

    #[test]
    fn trailers_from_the_last_paragraph() {
        let msg = "Fix it (#3)\n\nBody text\n\nPons-Change: abc\nPons-Lane: l\n";
        assert_eq!(trailer(msg, "Pons-Change").as_deref(), Some("abc"));
        assert_eq!(trailer(msg, "Pons-Actor"), None);
        assert_eq!(trailer("Pons-Change: x\n\nbody", "Pons-Change"), None);
    }
}
