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
        self.publish_batch_branch(change_id, None).await
    }

    /// Push a batch of unpublished landings, the oldest (`change_id`)
    /// through `through`, to one PR branch: the branch is `through`'s commit,
    /// so the pull request's diff is every landing in between. A batch of
    /// one (`through` None or equal to `change_id`) is
    /// [`publish_branch`](Self::publish_branch); a longer one goes to
    /// `pons/batch-<first 8 of change id>`. Never touches the remote's trunk.
    pub async fn publish_batch_branch(
        &self,
        change_id: &str,
        through: Option<&str>,
    ) -> Result<BranchPush> {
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
        let last = match through.filter(|t| *t != change_id) {
            None => first,
            Some(through) => status
                .landings
                .iter()
                .find(|l| l.change_id == through)
                .ok_or_else(|| {
                    Error::Invalid(format!("{through} isn't waiting to be published"))
                })?,
        };
        let branch = if last.change_id == first.change_id {
            pr_branch(&first.lane, &first.change_id)
        } else {
            batch_branch(&first.change_id)
        };
        let refspec = format!("{}:refs/heads/{branch}", last.commit_id);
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
        self.post_check_runs_after_push(&last.commit_id);
        Ok(BranchPush {
            remote,
            branch,
            commit_id: last.commit_id.clone(),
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

/// The PR head branch for a batch of landings (#165), named after the
/// oldest: `pons/batch-<first 8 of its change id>`.
pub(crate) fn batch_branch(change_id: &str) -> String {
    let short: String = change_id.chars().take(8).collect();
    format!("pons/batch-{short}")
}

/// Every value of a trailer in any trailer paragraph of a commit message (a
/// paragraph whose lines all look like `Key: value`), in order. A batch's
/// squash commit (#165) has one trailer paragraph per landing; prose that
/// merely mentions `Pons-Change: x` inside a sentence doesn't count.
pub(crate) fn trailer_values(message: &str, key: &str) -> Vec<String> {
    let is_trailer = |line: &str| {
        line.split_once(": ").is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
    };
    let mut values = Vec::new();
    for paragraph in message.split("\n\n") {
        let lines: Vec<&str> = paragraph
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() || !lines.iter().all(|l| is_trailer(l)) {
            continue;
        }
        for line in lines {
            if let Some((k, v)) = line.split_once(": ")
                && k == key
                && !values.iter().any(|x: &String| x == v.trim())
            {
                values.push(v.trim().to_owned());
            }
        }
    }
    values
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

    #[test]
    fn every_trailer_paragraph_counts_for_batches() {
        let msg = "A; B (#9)\n\n2 landings, published together:\n\n1. A\n2. B\n\n1. A\n\n\
                   Pons-Change: aaa\nPons-Lane: a\n\n2. B\n\nCloses #4\n\n\
                   Pons-Change: bbb\nPons-Lane: b\n";
        assert_eq!(trailer_values(msg, "Pons-Change"), ["aaa", "bbb"]);
        assert_eq!(trailer_values(msg, "Pons-Lane"), ["a", "b"]);
        // Prose mentioning a trailer isn't one.
        assert!(trailer_values("Fix\n\nsee Pons-Change: x in the log", "Pons-Change").is_empty());
        assert_eq!(
            trailer_values("Fix\n\nPons-Change: x\nPons-Change: x", "Pons-Change"),
            ["x"]
        );
        assert_eq!(batch_branch("kxyzabcdefgh"), "pons/batch-kxyzabcd");
    }

    mod batches {
        //! #165: several landings published as one pull request come back
        //! from the squash merge as one commit that every one of them adopts.

        use std::path::Path;
        use std::process::Command;

        use pons_core::config::LandVia;
        use pons_core::{Actor, Provenance};

        use crate::PonsRepo;

        fn git(dir: &Path, args: &[&str]) -> String {
            let out = Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        async fn fixture() -> (tempfile::TempDir, PonsRepo) {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("repo");
            std::fs::create_dir(&root).unwrap();
            git(&root, &["init", "--quiet", "-b", "main"]);
            std::fs::write(root.join("app.txt"), "one\n").unwrap();
            git(&root, &["add", "."]);
            git(&root, &["commit", "--quiet", "-m", "initial"]);
            let origin = tmp.path().join("origin.git");
            let origin = origin.to_str().unwrap();
            git(
                tmp.path(),
                &["init", "--quiet", "--bare", "-b", "main", origin],
            );
            git(&root, &["remote", "add", "origin", origin]);
            git(&root, &["push", "--quiet", "-u", "origin", "main"]);
            let mut repo = PonsRepo::init(&root).await.unwrap();
            repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
            repo.set_authority_with(None, None, Some(LandVia::Pr))
                .await
                .unwrap();
            (tmp, repo)
        }

        async fn land(repo: &PonsRepo, lane: &str) -> String {
            let me = Provenance {
                actor: Actor::agent("claude", Some("claude-opus-5-5".into())),
                thread: None,
            };
            let view = repo
                .lane_new(lane, &format!("add {lane}"), me)
                .await
                .unwrap();
            std::fs::write(Path::new(&view.lane.path).join(format!("{lane}.txt")), lane).unwrap();
            repo.land(lane).await.unwrap().change_id
        }

        /// GitHub's "squash and merge" of `branch` onto main.
        fn squash_merge(origin: &Path, branch: &str, message: &str) -> String {
            let tree = git(origin, &["rev-parse", &format!("{branch}^{{tree}}")]);
            let squash = git(origin, &["commit-tree", &tree, "-p", "main", "-m", message]);
            git(origin, &["update-ref", "refs/heads/main", &squash]);
            squash
        }

        /// The landings' messages, the way `pons publish` writes a batch.
        async fn batch_message(repo: &PonsRepo, n: usize) -> String {
            let status = repo.publish_status(false).await.unwrap();
            let mut message = String::from("Batch (#5)\n\n");
            for (i, l) in status.landings.iter().take(n).enumerate() {
                message.push_str(&format!("{}. {}\n\n", i + 1, l.message.trim()));
            }
            message
        }

        #[tokio::test]
        async fn a_squashed_batch_is_adopted_by_every_landing() {
            let (tmp, repo) = fixture().await;
            let origin = tmp.path().join("origin.git");
            let root = tmp.path().join("repo");
            let a = land(&repo, "a").await;
            let b = land(&repo, "b").await;
            let c = land(&repo, "c").await;
            let later = land(&repo, "d").await;

            let pushed = repo.publish_batch_branch(&a, Some(&c)).await.unwrap();
            assert_eq!(pushed.branch, super::super::batch_branch(&a));
            let status = repo.publish_status(false).await.unwrap();
            assert_eq!(
                pushed.commit_id, status.landings[2].commit_id,
                "the branch ends at c"
            );
            // Only the oldest landing starts a batch.
            assert!(repo.publish_batch_branch(&b, Some(&c)).await.is_err());

            let message = batch_message(&repo, 3).await;
            let squash = squash_merge(&origin, &pushed.branch, &message);
            let fetched = repo.fetch().await.unwrap();
            let adopted: Vec<&str> = fetched
                .adopted
                .iter()
                .map(|m| m.change_id.as_str())
                .collect();
            assert_eq!(adopted, [a.as_str(), b.as_str(), c.as_str()], "{fetched:?}");
            assert!(fetched.adopted.iter().all(|m| m.commit_id == squash));
            assert_eq!(fetched.rebased, 1, "only d is rebased");

            // Trunk: the squash commit, then d. No empty duplicates of a-c.
            assert_eq!(git(&root, &["rev-parse", "main^"]), squash);
            assert_eq!(
                git(&root, &["rev-list", "--count", "origin/main..main"]),
                "1"
            );
            let status = repo.publish_status(false).await.unwrap();
            assert_eq!(status.landings.len(), 1);
            assert_eq!(status.landings[0].change_id, later);
            assert_eq!(
                git(&root, &["diff", "--name-only", "main^", "main"]),
                "d.txt",
                "d's commit has only d's change"
            );

            // Every landing keeps its provenance, pointing at the squash commit.
            let log = repo.log(10).await.unwrap();
            for change in [&a, &b, &c] {
                let entry = log.iter().find(|l| &l.landing.change_id == change).unwrap();
                assert_eq!(entry.landing.commit_id, squash);
                assert_eq!(entry.published, Some(true));
            }
        }

        #[tokio::test]
        async fn a_batch_squashed_without_trailers_is_matched_by_tree() {
            let (tmp, repo) = fixture().await;
            let origin = tmp.path().join("origin.git");
            let root = tmp.path().join("repo");
            let a = land(&repo, "a").await;
            let b = land(&repo, "b").await;
            let pushed = repo.publish_batch_branch(&a, Some(&b)).await.unwrap();
            // Someone rewrote the message on GitHub.
            let squash = squash_merge(&origin, &pushed.branch, "a and b (#6)");
            let fetched = repo.fetch().await.unwrap();
            assert_eq!(fetched.adopted.len(), 2, "{fetched:?}");
            assert_eq!(fetched.rebased, 0);
            assert_eq!(git(&root, &["rev-parse", "main"]), squash);
            assert!(
                repo.publish_status(false)
                    .await
                    .unwrap()
                    .landings
                    .is_empty()
            );
        }

        #[tokio::test]
        async fn another_clone_records_each_landing_of_a_batch() {
            let (tmp, repo) = fixture().await;
            let origin = tmp.path().join("origin.git");
            let a = land(&repo, "a").await;
            let b = land(&repo, "b").await;
            let pushed = repo.publish_batch_branch(&a, Some(&b)).await.unwrap();
            let message = batch_message(&repo, 2).await;
            let squash = squash_merge(&origin, &pushed.branch, &message);

            let other = tmp.path().join("other");
            git(
                tmp.path(),
                &[
                    "clone",
                    "--quiet",
                    origin.to_str().unwrap(),
                    other.to_str().unwrap(),
                ],
            );
            git(&other, &["reset", "--quiet", "--hard", "HEAD^"]);
            let mut other_repo = PonsRepo::init(&other).await.unwrap();
            other_repo
                .set_lanes_dir(&tmp.path().join("other-lanes"))
                .unwrap();
            other_repo.fetch().await.unwrap();
            let log = other_repo.log(10).await.unwrap();
            for change in [&a, &b] {
                let entry = log.iter().find(|l| &l.landing.change_id == change);
                assert_eq!(
                    entry.map(|e| e.landing.commit_id.as_str()),
                    Some(squash.as_str())
                );
            }
        }
    }
}
