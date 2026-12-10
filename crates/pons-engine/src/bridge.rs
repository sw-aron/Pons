//! The git bridge: keeping trunk in step with plain git and with remotes.
//!
//! - **Adopting.** Commits made with plain git in the main checkout (whose
//!   HEAD Pons keeps detached) are brought onto trunk: fast-forwarded when
//!   they sit on top of it, rebased when trunk has moved on, and left alone
//!   (and reported) if that rebase conflicts. Moving the trunk branch with
//!   git (`git pull`, a commit on a checked-out trunk) is picked up too, and
//!   a trunk tip replaced outside Pons (re-authored, amended, reset) is
//!   followed: what sat on it moves to the new tip, nothing is rebased onto it.
//!   Merge commits are adopted like any other commit: trunk's history is its
//!   first-parent line, so a merge is one landing, and rebasing it keeps the
//!   branches it merged as its other parents.
//! - **Remotes.** `fetch` brings in the remote's trunk; `push` sends ours.
//!   Under `authority = "git"` the remote is the source of truth: landing
//!   fetches first and pushes after, and local landings that raced a push are
//!   rebased onto the remote. Under `authority = "local"` Pons is the source
//!   of truth and the remote is a mirror that only moves when you push.
//!
//! - **PR mode.** With `land_via = "pr"`, landing doesn't push; `pons publish`
//!   squash-merges each landing through a pull request, and fetch swaps the
//!   remote's squash commit in for the local landing (see `publish.rs`).
//!
//! For now this shells out to the git CLI for network operations and
//! ancestry questions, which is fast and uses the user's git credentials.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use jj_lib::backend::CommitId;
use jj_lib::commit::Commit;
use jj_lib::git;
use jj_lib::object_id::ObjectId as _;
use jj_lib::op_store::RefTarget;
use jj_lib::ref_name::{RefName, WorkspaceName, WorkspaceNameBuf};
use jj_lib::repo::Repo as _;
use jj_lib::rewrite::rebase_commit;
use jj_lib::transaction::Transaction;
use pons_core::config::{Authority, LandVia};
use pons_core::{Actor, Landing, Provenance};
use serde::{Deserialize, Serialize};

use crate::checks::git_output;
use crate::error::{Context, Error, Result};
use crate::repo::{PonsRepo, import_options, now};

/// Landings recorded for commits that reached trunk through plain git.
const GIT_LANE: &str = "(git)";
/// Landings recorded for commits that came from the remote.
const REMOTE_LANE: &str = "(remote)";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdoptOutcome {
    /// Commits that reached trunk, oldest first (after any rebase).
    pub adopted: Vec<String>,
    /// Whether they had to be rebased because trunk had moved on.
    pub rebased: bool,
    /// Commits in the main checkout that couldn't be brought onto trunk, and why.
    pub pending: Option<String>,
    pub trunk_commit_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteStatus {
    pub authority: Authority,
    /// None when the repo has no git remote.
    pub remote: Option<String>,
    pub trunk: String,
    pub trunk_commit_id: String,
    /// The remote's trunk as of the last fetch.
    pub remote_commit_id: Option<String>,
    /// Commits on our trunk that the remote doesn't have.
    pub ahead: usize,
    /// Commits on the remote's trunk that we don't have.
    pub behind: usize,
    /// How landings reach the remote under git authority: "push" or "pr".
    #[serde(default)]
    pub land_via: LandVia,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchOutcome {
    /// Trunk moved forward to the remote's.
    pub fast_forwarded: bool,
    /// Local landings rebased onto the remote's new commits (git authority).
    pub rebased: usize,
    /// Both sides have commits the other lacks and they weren't reconciled:
    /// under local authority (by design) or because the rebase conflicted.
    pub diverged: bool,
    pub conflict: Option<String>,
    #[serde(flatten)]
    pub status: RemoteStatus,
    /// Local landings the remote now has as squash commits (merged pull
    /// requests): their commits were replaced, not rebased.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adopted: Vec<AdoptedMerge>,
}

/// A local landing replaced by its squash-merged counterpart on the remote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptedMerge {
    pub change_id: String,
    /// The local commit that was dropped.
    pub old_commit_id: String,
    /// The remote's squash commit, now the landing's commit.
    pub commit_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushOutcome {
    pub remote: String,
    /// False when the remote already had our trunk.
    pub pushed: bool,
    pub commit_id: String,
}

impl PonsRepo {
    // ---------- adopting plain git commits ----------

    /// Bring git changes into Pons: refs moved by git, and commits made with
    /// plain git in the main checkout. Cheap when nothing changed.
    pub async fn adopt(&self) -> Result<AdoptOutcome> {
        let trunk_name = self.trunk_name();
        // Which branch the main checkout is on, read before and after
        // importing HEAD: a user switching back from a branch in between must
        // not get that branch's commits adopted as if made on trunk.
        let branch_before = symbolic_head(&self.root);
        let old_trunk = {
            let repo = self.load_repo().await?;
            self.trunk_commit(&repo).await.ok().map(|c| c.id().hex())
        };

        // Trunk moved by git somewhere that doesn't contain its old tip (the
        // tip re-authored or amended, or the branch reset): Pons follows the
        // move, carrying lanes and the main checkout over. Their working
        // copies get rewritten below, so capture unrecorded edits first.
        let moved = match &old_trunk {
            Some(old) => self.trunk_moved_outside(old),
            None => None,
        };
        // Lanes move below: none while a cleanup checks it (see
        // `lane_lock`), from these snapshots through the checkouts.
        let mut holds = Vec::new();
        if moved.is_some() {
            holds = self.hold_all_lanes()?;
            self.snapshot_path(&self.root).await?;
            for lane in self.meta.list_lanes()? {
                self.snapshot_path(Path::new(&lane.path)).await?;
            }
        }

        // Phase 1: import git's refs and HEAD, and put the main checkout's
        // working-copy commit on top of whatever git HEAD now is.
        let mut ws = self.load_workspace(&self.root)?;
        let repo = ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let before: BTreeMap<WorkspaceNameBuf, CommitId> = repo.view().wc_commit_ids().clone();
        let parent_before = match before.get(WorkspaceName::DEFAULT) {
            Some(id) => repo
                .store()
                .get_commit_async(id)
                .await
                .ctx("reading working copy")?
                .parent_ids()
                .first()
                .cloned(),
            None => None,
        };
        let mut tx = repo.start_transaction();
        git::import_refs(tx.repo_mut(), &import_options())
            .await
            .ctx("importing git refs")?;
        if let Some(moved) = &moved {
            let imported = tx
                .repo_mut()
                .view()
                .get_local_bookmark(RefName::new(&trunk_name))
                .as_normal()
                .cloned();
            if imported.as_ref() == Some(&moved.new) {
                follow_moved_trunk(&mut tx, moved).await?;
            }
        }
        // Commits git no longer reaches are abandoned by the import; anything
        // on them (working copies) must be rebased before committing.
        if tx.repo_mut().has_rewrites() {
            tx.repo_mut()
                .rebase_descendants()
                .await
                .ctx("rebasing after import")?;
        }
        git::import_head(tx.repo_mut(), WorkspaceName::DEFAULT, &self.root)
            .await
            .ctx("importing git HEAD")?;
        let head = tx
            .repo_mut()
            .view()
            .git_head(WorkspaceName::DEFAULT)
            .as_normal()
            .cloned();
        let old_wc = default_wc(&tx).await?;
        // git HEAD still where Pons left it while the import rewrote the
        // commit under the main checkout: HEAD follows the rewrite.
        let followed = before
            .get(WorkspaceName::DEFAULT)
            .is_some_and(|id| id != old_wc.id())
            && head.is_some()
            && head == parent_before;
        let mut new_wc = None;
        if let Some(head_id) = head
            && !followed
            && old_wc.parent_ids().first() != Some(&head_id)
        {
            let head_commit = tx
                .repo_mut()
                .store()
                .get_commit_async(&head_id)
                .await
                .ctx("reading git HEAD")?;
            let parent_tree = match old_wc.parent_ids().first() {
                Some(p) => Some(
                    tx.repo_mut()
                        .store()
                        .get_commit_async(p)
                        .await
                        .ctx("reading parent")?
                        .tree_ids()
                        .clone(),
                ),
                None => None,
            };
            // jj abandons an empty, undescribed working-copy commit by
            // itself; anything else is recaptured by the next snapshot, since
            // the files on disk are untouched.
            let discardable =
                old_wc.description().is_empty() && parent_tree.as_ref() == Some(old_wc.tree_ids());
            let wc = tx
                .repo_mut()
                .check_out(WorkspaceName::DEFAULT.to_owned(), &head_commit)
                .await
                .ctx("following git HEAD")?;
            if !discardable {
                tx.repo_mut().record_abandoned_commit(&old_wc);
            }
            tx.repo_mut()
                .rebase_descendants()
                .await
                .ctx("rebasing descendants")?;
            new_wc = Some(wc);
        }
        // Working copies the import rewrote: point their git HEADs at the new
        // commits and update their files after committing. The main checkout
        // is recorded below instead when it followed git HEAD itself.
        let mut rewritten = before;
        if new_wc.is_some() {
            rewritten.remove(WorkspaceName::DEFAULT);
        }
        // Moving a lane (rarely, without a moved trunk) holds the lanes too,
        // from here through the checkouts; otherwise nothing waits.
        let lanes_move = rewritten.iter().any(|(name, id)| {
            name.as_str() != WorkspaceName::DEFAULT.as_str()
                && tx.repo_mut().view().get_wc_commit_id(name) != Some(id)
        });
        if lanes_move && holds.is_empty() {
            holds.extend(self.hold_all_lanes()?);
        }
        let rewritten = self.move_workspaces(&mut tx, &rewritten).await?;
        if tx.repo_mut().has_changes() {
            let repo = tx
                .commit("pons: import git changes")
                .await
                .ctx("committing git import")?;
            self.check_out_moved(&repo, rewritten).await?;
            if let Some(wc) = &new_wc {
                let mut locked = ws
                    .start_working_copy_mutation()
                    .await
                    .ctx("locking working copy")?;
                locked
                    .locked_wc()
                    .reset(wc)
                    .await
                    .ctx("recording working copy")?;
                locked
                    .finish(repo.op_id().clone())
                    .await
                    .ctx("saving working copy")?;
            }
        }

        let mut outcome = AdoptOutcome::default();
        // Trunk moved by git itself (a commit on a checked-out trunk, `git pull`).
        let repo = self.load_repo().await?;
        let trunk = self.trunk_commit(&repo).await?;
        if let Some(old) = &old_trunk
            && *old != trunk.id().hex()
            && is_ancestor(&self.root, old, &trunk.id().hex())
        {
            let ids = rev_list(
                &self.root,
                &format!("--first-parent {old}..{}", trunk.id().hex()),
            )?;
            self.record_git_landings(&ids, GIT_LANE)?;
            outcome.adopted.extend(ids);
        }

        // Phase 2: commits in the main checkout that aren't on trunk yet.
        if let Some(branch) = [symbolic_head(&self.root), branch_before]
            .into_iter()
            .flatten()
            .find(|b| *b != trunk_name)
        {
            outcome.trunk_commit_id = trunk.id().hex();
            let ahead = rev_list(&self.root, &format!("{}..HEAD", trunk.id().hex()))?;
            if !ahead.is_empty() {
                outcome.pending = Some(format!(
                    "the main checkout is on branch {branch:?}; Pons only adopts commits made on {trunk_name} or a detached HEAD"
                ));
            }
            return Ok(outcome);
        }
        let wc = self.default_wc_commit(&repo).await?;
        let Some(parent) = wc.parent_ids().first().map(|p| p.hex()) else {
            outcome.trunk_commit_id = trunk.id().hex();
            return Ok(outcome);
        };
        // Merges count once: trunk's history is its first-parent line, and
        // the branches they merge ride along as the merges' other parents.
        // A trunk tip just replaced outside Pons isn't one of them: only git
        // commits made on top of it are carried over.
        let replaced = moved
            .as_ref()
            .map(|m| format!(" ^{}", m.old.hex()))
            .unwrap_or_default();
        let pending = rev_list(
            &self.root,
            &format!("--first-parent {}..{parent}{replaced}", trunk.id().hex()),
        )?;
        if pending.is_empty() {
            outcome.trunk_commit_id = trunk.id().hex();
            return Ok(outcome);
        }

        if is_ancestor(&self.root, &trunk.id().hex(), &parent) {
            // Fast-forward: the commits sit right on top of trunk.
            let mut tx = repo.start_transaction();
            tx.repo_mut().set_local_bookmark_target(
                RefName::new(&trunk_name),
                RefTarget::normal(cid(&parent)?),
            );
            export(&mut tx)?;
            tx.commit("pons: adopt git commits")
                .await
                .ctx("committing adoption")?;
            self.record_git_landings(&pending, GIT_LANE)?;
            outcome.adopted.extend(pending);
            outcome.trunk_commit_id = parent;
            return Ok(outcome);
        }

        // Trunk moved on (e.g. a lane landed): rebase the commits onto it.
        self.snapshot_path(&self.root).await?;
        let mut ws = self.load_workspace(&self.root)?;
        let repo = ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let trunk = self.trunk_commit(&repo).await?;
        let old_wc = self.default_wc_commit(&repo).await?;
        let first = repo
            .store()
            .get_commit_async(&cid(&pending[0])?)
            .await
            .ctx("reading commit")?;
        let new_parents = rebased_parents(&self.root, &first, trunk.id())?;
        let mut tx = repo.start_transaction();
        rebase_commit(tx.repo_mut(), first, new_parents)
            .await
            .ctx("rebasing onto trunk")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        let new_wc = default_wc(&tx).await?;
        let new_head = new_wc.parent_ids()[0].clone();
        if chain_has_conflict(&tx, &new_head, trunk.id()).await? || new_wc.tree().has_conflict() {
            outcome.pending = Some(format!(
                "{} git commit(s) in the main checkout conflict with trunk; run `git rebase {trunk_name}` there, resolve, and Pons will pick them up",
                pending.len()
            ));
            outcome.trunk_commit_id = trunk.id().hex();
            return Ok(outcome);
        }
        // The main checkout's files follow: that mustn't overwrite edits
        // under frozen paths (L132) that no snapshot recorded.
        crate::case_freeze::refuse_overwrite(
            repo.as_ref(),
            &self.root,
            "rebase the main checkout's git commits onto trunk",
            &old_wc,
            &new_wc.tree(),
        )
        .await?;
        tx.repo_mut().set_local_bookmark_target(
            RefName::new(&trunk_name),
            RefTarget::normal(new_head.clone()),
        );
        git::reset_head(
            tx.repo_mut(),
            WorkspaceName::DEFAULT,
            &self.root,
            (Some(&old_wc), &new_wc),
        )
        .await
        .ctx("setting git HEAD")?;
        export(&mut tx)?;
        let repo = tx
            .commit("pons: adopt git commits (rebased)")
            .await
            .ctx("committing adoption")?;
        ws.check_out(repo.op_id().clone(), None, &new_wc)
            .await
            .ctx("updating files")?;
        let ids = rev_list(
            &self.root,
            &format!("--first-parent {}..{}", trunk.id().hex(), new_head.hex()),
        )?;
        self.record_git_landings(&ids, GIT_LANE)?;
        outcome.adopted.extend(ids);
        outcome.rebased = true;
        outcome.trunk_commit_id = new_head.hex();
        Ok(outcome)
    }

    async fn default_wc_commit(
        &self,
        repo: &std::sync::Arc<jj_lib::repo::ReadonlyRepo>,
    ) -> Result<Commit> {
        let id = repo
            .view()
            .get_wc_commit_id(WorkspaceName::DEFAULT)
            .cloned()
            .ok_or_else(|| Error::Invalid("the main checkout has no working-copy commit".into()))?;
        repo.store()
            .get_commit_async(&id)
            .await
            .ctx("reading working copy")
    }

    /// Record commits that reached trunk outside a lane, with their git author.
    fn record_git_landings(&self, ids: &[String], lane: &str) -> Result<()> {
        for id in ids {
            if self.meta.landing_for_commit(id)?.is_some() {
                continue;
            }
            let info = git_output(&self.root, &["log", "-1", "--format=%an%x00%s", id])?;
            let (author, subject) = info.trim_end().split_once('\0').unwrap_or(("unknown", ""));
            // Commits Pons landed elsewhere carry their own change id (a
            // batch's squash commit one per landing, #165); plain git commits
            // get the commit id.
            let message =
                git_output(&self.root, &["show", "-s", "--format=%B", id]).unwrap_or_default();
            let mut changes = crate::publish::trailer_values(&message, "Pons-Change");
            if changes.is_empty() {
                changes.push(id.clone());
            }
            for change_id in changes {
                self.meta.insert_landing(&Landing {
                    change_id,
                    lane: lane.to_owned(),
                    commit_id: id.clone(),
                    intent: subject.to_owned(),
                    provenance: Provenance {
                        actor: Actor::human(author),
                        thread: None,
                    },
                    landed_at: now(),
                })?;
            }
        }
        Ok(())
    }

    // ---------- remotes ----------

    /// The git remote trunk syncs with: the configured one, else `origin`.
    pub fn remote(&self) -> Option<String> {
        if let Some(remote) = self.config.borrow().remote.clone() {
            return Some(remote);
        }
        let remotes = git_output(&self.root, &["remote"]).unwrap_or_default();
        remotes
            .lines()
            .any(|r| r == "origin")
            .then(|| "origin".to_owned())
    }

    // ---------- git account ----------

    /// Which git account this repo uses (`pons account use`), and why.
    pub fn account(&self) -> Result<pons_core::accounts::RepoAccount> {
        let mut resolved = pons_core::accounts::resolve(self.config.borrow().account.as_deref())
            .map_err(Error::Invalid)?;
        resolved.identity = Some(self.commit_identity()?);
        Ok(resolved)
    }

    /// Assign a git account to this repo (`Some("system")`: the global git
    /// setup; `None`: back to the default account). New commits use its
    /// name and email from now on.
    pub fn set_account(&self, account: Option<String>) -> Result<pons_core::accounts::RepoAccount> {
        let account = account
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty());
        let mut resolved =
            pons_core::accounts::resolve(account.as_deref()).map_err(Error::Invalid)?;
        self.update_config(|c| c.account = account)?;
        self.refresh_identity(true)?;
        resolved.identity = Some(self.identity.borrow().identity.clone());
        Ok(resolved)
    }

    /// The repo's account's credentials, `None` for the global setup.
    /// A GitHub App installation token (#135) replaces the account's token
    /// when the app covers the repo's remote.
    pub(crate) fn credentials(&self) -> Result<Option<pons_core::accounts::Credentials>> {
        let base = match self.account()?.account {
            Some(account) => {
                Some(pons_core::accounts::Credentials::load(&account).map_err(Error::Invalid)?)
            }
            None => None,
        };
        Ok(pons_core::accounts::Credentials::with_app_for_root(
            base, &self.root,
        ))
    }

    /// Before pushing to `remote` as the repo's account: refuse if GitHub
    /// says the account can't push there.
    pub(crate) fn check_push(
        &self,
        creds: Option<&pons_core::accounts::Credentials>,
        remote: &str,
    ) -> Result<()> {
        let Some(creds) = creds else {
            return Ok(());
        };
        let Ok(url) = git_output(&self.root, &["remote", "get-url", remote]) else {
            return Ok(());
        };
        pons_core::accounts::check_push(pons_core::accounts::http(), creds, url.trim())
            .map_err(Error::Invalid)
    }

    pub(crate) fn require_remote(&self) -> Result<String> {
        self.remote().ok_or_else(|| {
            Error::Invalid(
                "this repo has no git remote; add one with `git remote add origin <url>`".into(),
            )
        })
    }

    /// Add a git remote (`git remote add <name> <url>`, name defaults to
    /// `origin`). Doesn't fetch or change authority; returns the new status.
    pub async fn add_remote(&self, name: Option<String>, url: &str) -> Result<RemoteStatus> {
        let name = name.unwrap_or_else(|| "origin".to_owned());
        let url = url.trim();
        if url.is_empty() {
            return Err(Error::Invalid("the remote's URL is empty".into()));
        }
        if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_whitespace) {
            return Err(Error::Invalid(format!(
                "{name:?} isn't a valid remote name"
            )));
        }
        if url.starts_with('-') {
            return Err(Error::Invalid(format!("{url:?} isn't a valid remote URL")));
        }
        if git_output(&self.root, &["remote", "get-url", &name]).is_ok() {
            return Err(Error::Invalid(format!(
                "this repo already has a git remote named {name:?}"
            )));
        }
        git_output(&self.root, &["remote", "add", &name, url])?;
        if name != "origin" {
            self.update_config(|c| c.remote = Some(name))?;
        }
        self.remote_status().await
    }

    /// Where trunk stands against the remote, as of the last fetch.
    pub async fn remote_status(&self) -> Result<RemoteStatus> {
        let repo = self.load_repo().await?;
        let trunk = self.trunk_commit(&repo).await?.id().hex();
        let remote = self.remote();
        let remote_commit = remote
            .as_ref()
            .and_then(|r| remote_trunk(&self.root, r, &self.trunk_name()));
        let (ahead, behind) = match &remote_commit {
            Some(r) => (
                count(&self.root, &format!("{r}..{trunk}")),
                count(&self.root, &format!("{trunk}..{r}")),
            ),
            None => (0, 0),
        };
        Ok(RemoteStatus {
            authority: self.config.borrow().authority,
            remote,
            trunk: self.trunk_name(),
            trunk_commit_id: trunk,
            remote_commit_id: remote_commit,
            ahead,
            behind,
            land_via: self.config.borrow().land_via,
        })
    }

    /// Fetch the remote and bring trunk up to date with it.
    pub async fn fetch(&self) -> Result<FetchOutcome> {
        let remote = self.require_remote()?;
        self.adopt().await?;
        let creds = self.credentials()?;
        let env = cloud_env(&self.root, &remote)?;
        let out = pons_core::accounts::git_command(creds.as_ref())
            .args(["fetch", "--quiet", &remote])
            .envs(env)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .map_err(crate::error::io_err("running git fetch"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr = creds
                .as_ref()
                .map_or(stderr.to_string(), |c| c.redact(&stderr));
            return Err(Error::Invalid(format!(
                "fetching from {remote} failed: `git fetch --quiet {remote}` failed: {}",
                stderr.trim()
            )));
        }
        let repo = self.load_repo().await?;
        let mut tx = repo.start_transaction();
        git::import_refs(tx.repo_mut(), &import_options())
            .await
            .ctx("importing fetched refs")?;
        if tx.repo_mut().has_changes() {
            tx.commit(format!("pons: fetch {remote}"))
                .await
                .ctx("committing fetch")?;
        }

        let trunk_name = self.trunk_name();
        let mut outcome = FetchOutcome {
            fast_forwarded: false,
            rebased: 0,
            diverged: false,
            conflict: None,
            status: self.remote_status().await?,
            adopted: Vec::new(),
        };
        let Some(theirs) = outcome.status.remote_commit_id.clone() else {
            return Ok(outcome);
        };
        let ours = outcome.status.trunk_commit_id.clone();
        if theirs == ours || is_ancestor(&self.root, &theirs, &ours) {
            return Ok(outcome);
        }
        if is_ancestor(&self.root, &ours, &theirs) {
            let repo = self.load_repo().await?;
            let mut tx = repo.start_transaction();
            tx.repo_mut().set_local_bookmark_target(
                RefName::new(&trunk_name),
                RefTarget::normal(cid(&theirs)?),
            );
            export(&mut tx)?;
            tx.commit(format!("pons: fast-forward {trunk_name} to {remote}"))
                .await
                .ctx("committing fast-forward")?;
            self.record_git_landings(
                &rev_list(&self.root, &format!("--first-parent {ours}..{theirs}"))?,
                REMOTE_LANE,
            )?;
            outcome.fast_forwarded = true;
        } else if self.config.borrow().authority == Authority::Git {
            match self.rebase_trunk_onto(&theirs).await? {
                Ok((n, adopted)) => {
                    outcome.rebased = n;
                    outcome.adopted = adopted;
                }
                Err(why) => {
                    outcome.diverged = true;
                    outcome.conflict = Some(why);
                }
            }
        } else {
            outcome.diverged = true;
        }
        outcome.status = self.remote_status().await?;
        Ok(outcome)
    }

    /// Rebase our trunk-only commits onto `onto` (the remote's trunk),
    /// carrying lanes and the main checkout along. Returns how many commits
    /// were rebased plus the landings that were replaced by their squash
    /// commits, or why it couldn't (a conflict) with nothing changed.
    ///
    /// A local landing whose squash-merged pull request is on the remote
    /// (matched by its `Pons-Change` trailer, or by the same tree on the same
    /// base tree) is not rebased: that would leave an empty duplicate.
    /// Instead it is replaced by the squash commit, so lanes on it move there.
    /// A batch's landings (#165) are all replaced by its one squash commit.
    async fn rebase_trunk_onto(
        &self,
        onto: &str,
    ) -> Result<std::result::Result<(usize, Vec<AdoptedMerge>), String>> {
        // Every lane may move: none while a cleanup checks it (see
        // `lane_lock`), from these snapshots through the checkouts.
        let _holds = self.hold_all_lanes()?;
        // Capture unrecorded edits everywhere first; working copies get rewritten below.
        self.snapshot_path(&self.root).await?;
        for lane in self.meta.list_lanes()? {
            self.snapshot_path(Path::new(&lane.path)).await?;
        }
        let repo = self.load_repo().await?;
        let trunk = self.trunk_commit(&repo).await?;
        // Trunk's own line only: merged branches stay where they are.
        let ours = rev_list(
            &self.root,
            &format!("--first-parent {onto}..{}", trunk.id().hex()),
        )?;
        let matched = self.match_squash_merges(&ours, &trunk.id().hex(), onto)?;
        let rest = &ours[matched.len()..];
        let before: BTreeMap<WorkspaceNameBuf, CommitId> = repo.view().wc_commit_ids().clone();
        let onto_id = cid(onto)?;
        let mut tx = repo.start_transaction();
        if let Some(first) = rest.first() {
            let first = repo
                .store()
                .get_commit_async(&cid(first)?)
                .await
                .ctx("reading commit")?;
            let new_parents = rebased_parents(&self.root, &first, &onto_id)?;
            rebase_commit(tx.repo_mut(), first, new_parents)
                .await
                .ctx("rebasing onto the remote")?;
        }
        for (i, (old, squash)) in matched.iter().enumerate() {
            // With nothing left to rebase, whatever sat on the newest adopted
            // landing (lanes, trunk) moves to the remote's tip.
            let target = if rest.is_empty() && i + 1 == matched.len() {
                onto_id.clone()
            } else {
                cid(&squash.commit_id)?
            };
            tx.repo_mut().set_rewritten_commit(cid(old)?, target);
        }
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        // The trunk bookmark follows its rewritten commit automatically.
        let new_trunk = tx
            .repo_mut()
            .view()
            .get_local_bookmark(RefName::new(&self.trunk_name()))
            .as_normal()
            .cloned()
            .ok_or_else(|| Error::TrunkConflicted(self.trunk_name()))?;
        if chain_has_conflict(&tx, &new_trunk, &onto_id).await? {
            return Ok(Err(format!(
                "your unpushed landings conflict with new commits on the remote ({} commit(s)); nothing was changed",
                rest.len()
            )));
        }
        let moved = self.move_workspaces(&mut tx, &before).await?;
        export(&mut tx)?;
        let repo = tx
            .commit("pons: rebase trunk onto remote")
            .await
            .ctx("committing rebase")?;
        self.check_out_moved(&repo, moved).await?;
        let mut adopted = Vec::new();
        for (old, squash) in matched {
            self.meta.update_landing_commit(&old, &squash.commit_id)?;
            self.mark_published(&squash.change_id, &squash.commit_id)?;
            adopted.push(squash);
        }
        let new_ids = rev_list(
            &self.root,
            &format!("--first-parent {onto}..{}", new_trunk.hex()),
        )?;
        for (old, new) in rest.iter().zip(&new_ids) {
            self.meta.update_landing_commit(old, new)?;
        }
        // Everyone else's commits on the remote.
        let theirs = rev_list(
            &self.root,
            &format!("--first-parent {}..{onto}", trunk.id().hex()),
        )?;
        self.record_git_landings(&theirs, REMOTE_LANE)?;
        Ok(Ok((rest.len(), adopted)))
    }

    /// The leading run of `ours` (local-only trunk commits, oldest first)
    /// that the remote already has as squash commits, paired with them.
    fn match_squash_merges(
        &self,
        ours: &[String],
        trunk: &str,
        onto: &str,
    ) -> Result<Vec<(String, AdoptedMerge)>> {
        let theirs = rev_list(&self.root, &format!("{trunk}..{onto}"))?;
        if theirs.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_change = BTreeMap::new();
        let mut by_trees = BTreeMap::new();
        for id in &theirs {
            let message = git_output(&self.root, &["show", "-s", "--format=%B", id])?;
            // Every trailer: a batch's squash commit carries one per landing (#165).
            for change in crate::publish::trailer_values(&message, "Pons-Change") {
                by_change.entry(change).or_insert_with(|| id.clone());
            }
            if let Some(trees) = trees_of(&self.root, id) {
                by_trees.entry(trees).or_insert_with(|| id.clone());
            }
        }
        let change_of = |id: &str| -> Result<Option<String>> {
            Ok(match self.meta.landing_for_commit(id)? {
                Some(l) => Some(l.change_id),
                None => {
                    let message = git_output(&self.root, &["show", "-s", "--format=%B", id])?;
                    crate::publish::trailer(&message, "Pons-Change")
                }
            })
        };
        let adopted = |id: &str, change: Option<String>, squash: &str| {
            (
                id.to_owned(),
                AdoptedMerge {
                    change_id: change.unwrap_or_else(|| id.to_owned()),
                    old_commit_id: id.to_owned(),
                    commit_id: squash.to_owned(),
                },
            )
        };
        let mut matched = Vec::new();
        let mut i = 0;
        while i < ours.len() {
            let id = &ours[i];
            let change = change_of(id)?;
            if let Some(squash) = change.as_ref().and_then(|c| by_change.get(c)) {
                matched.push(adopted(id, change, squash));
                i += 1;
                continue;
            }
            // No trailer (someone edited the squash message on GitHub): the
            // same tree on the same base tree. A batch's squash commit has
            // the tree of its newest landing on the base of its oldest, so
            // look for the shortest run ours[i..=j] that ends on S's trees.
            let base = trees_of(&self.root, id)
                .map(|(_, base)| base)
                .filter(|base| by_trees.keys().any(|(_, b)| b == base));
            let run = base.and_then(|base| {
                (i..ours.len()).find_map(|j| {
                    let (tree, _) = trees_of(&self.root, &ours[j])?;
                    by_trees
                        .get(&(tree, base.clone()))
                        .map(|squash| (j, squash.clone()))
                })
            });
            let Some((j, squash)) = run else {
                // Only a leading run can be swapped in; later landings are
                // rebased as usual.
                break;
            };
            for id in &ours[i..=j] {
                let change = change_of(id)?;
                matched.push(adopted(id, change, &squash));
            }
            i = j + 1;
        }
        Ok(matched)
    }

    /// After a rewrite, point each moved workspace's git HEAD at its new
    /// change and return the working copies whose files need updating (with
    /// the lane's name; none for the main checkout).
    async fn move_workspaces(
        &self,
        tx: &mut Transaction,
        before: &BTreeMap<WorkspaceNameBuf, CommitId>,
    ) -> Result<Vec<(Option<String>, PathBuf, Commit)>> {
        let after = tx.repo_mut().view().wc_commit_ids().clone();
        let mut moved = Vec::new();
        for (name, new_id) in &after {
            let Some(old_id) = before.get(name) else {
                continue;
            };
            if old_id == new_id {
                continue;
            }
            let (lane, path) = if name.as_str() == WorkspaceName::DEFAULT.as_str() {
                (None, self.root.clone())
            } else {
                match self.meta.get_lane(name.as_str())? {
                    Some(lane) => (Some(lane.name), PathBuf::from(lane.path)),
                    None => continue,
                }
            };
            let store = tx.repo_mut().store().clone();
            let old = store
                .get_commit_async(old_id)
                .await
                .ctx("reading working copy")?;
            let new = store
                .get_commit_async(new_id)
                .await
                .ctx("reading working copy")?;
            // Its files follow: that mustn't overwrite edits under frozen
            // paths (L132) that no snapshot recorded. Nothing is committed
            // yet, so refusing changes nothing.
            let doing = match &lane {
                Some(lane) => format!("move lane {lane} onto the new trunk"),
                None => "move the main checkout onto the new trunk".to_owned(),
            };
            crate::case_freeze::refuse_overwrite(tx.repo_mut(), &path, &doing, &old, &new.tree())
                .await?;
            git::reset_head(tx.repo_mut(), name, &path, (Some(&old), &new))
                .await
                .ctx("setting git HEAD")?;
            moved.push((lane, path, new));
        }
        Ok(moved)
    }

    /// Send our trunk to the remote. Never forces.
    pub async fn push(&self) -> Result<PushOutcome> {
        let remote = self.require_remote()?;
        let status = self.remote_status().await?;
        if status.remote_commit_id.as_deref() == Some(status.trunk_commit_id.as_str()) {
            return Ok(PushOutcome {
                remote,
                pushed: false,
                commit_id: status.trunk_commit_id,
            });
        }
        let refspec = format!("{}:refs/heads/{}", status.trunk_commit_id, status.trunk);
        let creds = self.credentials()?;
        self.check_push(creds.as_ref(), &remote)?;
        let env = cloud_env(&self.root, &remote)?;
        let out = pons_core::accounts::git_command(creds.as_ref())
            .args(["push", "--quiet", "--porcelain", &remote, &refspec])
            .env("LC_ALL", "C")
            .envs(env)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .map_err(crate::error::io_err("running git push"))?;
        if !out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stdout = creds
                .as_ref()
                .map_or(stdout.to_string(), |c| c.redact(&stdout));
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr = creds
                .as_ref()
                .map_or(stderr.to_string(), |c| c.redact(&stderr));
            return Err(push_failure(remote, status.trunk, &stdout, &stderr));
        }
        // Keep the remote-tracking ref current without another fetch.
        let _ = git_output(
            &self.root,
            &[
                "update-ref",
                &format!("refs/remotes/{remote}/{}", status.trunk),
                &status.trunk_commit_id,
            ],
        );
        self.post_check_runs_after_push(&status.trunk_commit_id);
        Ok(PushOutcome {
            remote,
            pushed: true,
            commit_id: status.trunk_commit_id,
        })
    }

    /// Whether landing should push trunk (git authority, push mode).
    pub(crate) fn pushes_on_land(&self) -> bool {
        self.config.borrow().land_via == LandVia::Push
    }

    /// Whether landing should talk to the remote.
    pub(crate) fn syncs_with_remote(&self) -> bool {
        self.config.borrow().authority == Authority::Git && self.remote().is_some()
    }

    /// Show, or switch, who owns trunk: the git remote or Pons.
    pub async fn set_authority(
        &self,
        authority: Option<Authority>,
        remote: Option<String>,
    ) -> Result<RemoteStatus> {
        self.set_authority_with(authority, remote, None).await
    }

    /// Like [`set_authority`](Self::set_authority), and also switch how
    /// landings reach the remote: pushing trunk, or pull requests.
    pub async fn set_authority_with(
        &self,
        authority: Option<Authority>,
        remote: Option<String>,
        land_via: Option<LandVia>,
    ) -> Result<RemoteStatus> {
        if let Some(land_via) = land_via {
            self.update_config(|c| c.land_via = land_via)?;
        }
        if let Some(remote) = remote {
            git_output(&self.root, &["remote", "get-url", &remote])
                .map_err(|_| Error::Invalid(format!("no git remote named {remote:?}")))?;
            self.update_config(|c| c.remote = Some(remote))?;
        }
        match authority {
            Some(Authority::Git) => {
                self.require_remote()?;
                self.update_config(|c| c.authority = Authority::Git)?;
                // Line trunk up with the remote, then publish what only we have.
                let fetched = self.fetch().await?;
                if let Some(conflict) = fetched.conflict {
                    return Err(Error::Invalid(format!(
                        "switched to git authority, but trunk couldn't be lined up with the remote: {conflict}"
                    )));
                }
                if fetched.status.ahead > 0 && self.config.borrow().land_via == LandVia::Push {
                    self.push().await?;
                }
            }
            Some(Authority::Local) => {
                self.update_config(|c| c.authority = Authority::Local)?;
                if self.remote().is_some() {
                    // Take what the remote has (fast-forward only) before going our own way.
                    let _ = self.fetch().await;
                }
            }
            None => {}
        }
        self.remote_status().await
    }
}

/// Git's porcelain status distinguishes a local non-fast-forward rejection
/// from a server hook/rule refusal. Remote prose alone isn't evidence that
/// fetching will help (even when a hook happens to mention "fetch first").
fn push_failure(remote: String, trunk: String, stdout: &str, stderr: &str) -> Error {
    let summary = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("!\t"))
        .find_map(|line| line.split_once('\t').map(|(_, summary)| summary))
        .unwrap_or_default();
    if matches!(
        summary,
        "[rejected] (non-fast-forward)" | "[rejected] (fetch first)"
    ) {
        return Error::PushRejected { remote };
    }

    // Keep both the ref's rejection reason and the remote's explanation,
    // already redacted with the credentials used for the push.
    let reason = [summary.trim(), stderr.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let lower = reason.to_ascii_lowercase();
    if [
        "gh006",
        "gh013",
        "protected branch",
        "repository rule violation",
        "changes must be made through a pull request",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return Error::PushProtected {
            remote,
            trunk,
            reason,
        };
    }
    Error::Invalid(format!("pushing to {remote} failed: {reason}"))
}

/// Trunk's branch moved by git to a commit that doesn't contain its old tip.
struct MovedTrunk {
    old: CommitId,
    new: CommitId,
    /// Another local branch or tag still contains the old tip, so it stays.
    kept: bool,
}

impl PonsRepo {
    /// Whether git moved trunk's branch somewhere other than forward from
    /// `old` (Pons's trunk tip): re-authored or amended outside Pons, or
    /// reset. Forward moves (`git pull`, a commit on trunk) are adopted as
    /// landings instead.
    fn trunk_moved_outside(&self, old: &str) -> Option<MovedTrunk> {
        let trunk = self.trunk_name();
        let new = git_output(
            &self.root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{trunk}^{{commit}}"),
            ],
        )
        .ok()?
        .trim()
        .to_owned();
        if new.is_empty() || new == old || is_ancestor(&self.root, old, &new) {
            return None;
        }
        let own = format!("refs/heads/{trunk}");
        let kept = git_output(
            &self.root,
            &[
                "for-each-ref",
                "--contains",
                old,
                "--format=%(refname)",
                "refs/heads",
                "refs/tags",
            ],
        )
        .map(|out| out.lines().any(|r| !r.is_empty() && r != own))
        .unwrap_or(true);
        Some(MovedTrunk {
            old: cid(old).ok()?,
            new: cid(&new).ok()?,
            kept,
        })
    }

    /// Check out the working copies `move_workspaces` moved, once the
    /// transaction that moved them is committed.
    async fn check_out_moved(
        &self,
        repo: &std::sync::Arc<jj_lib::repo::ReadonlyRepo>,
        moved: Vec<(Option<String>, PathBuf, Commit)>,
    ) -> Result<()> {
        for (lane, path, commit) in moved {
            if let Some(lane) = &lane {
                crate::lane_lock::before_lane_write(&self.root, lane);
            }
            // Each workspace's own store (jj requires one store per comparison).
            let mut ws = self.load_workspace(&path)?;
            let ws_repo = ws
                .repo_loader()
                .load_at_head(None)
                .await
                .ctx("loading repo")?;
            let commit = ws_repo
                .store()
                .get_commit_async(commit.id())
                .await
                .ctx("reading working copy")?;
            ws.check_out(repo.op_id().clone(), None, &commit)
                .await
                .ctx("updating working copy")?;
        }
        Ok(())
    }
}

/// Follow trunk's tip being replaced outside Pons: whatever sat on the old
/// tip moves onto the new one as is, so a same-tree rewrite changes nothing
/// but the commit underneath. Without this, jj's import drops it onto the
/// old tip's parent, and a main checkout still on the old tip looks like a
/// git commit to rebase, which stacks an empty duplicate on the new tip
/// (#180). When another branch or tag still holds the old tip it stays, and
/// only the working copies on it move.
async fn follow_moved_trunk(tx: &mut Transaction, moved: &MovedTrunk) -> Result<()> {
    if !moved.kept {
        tx.repo_mut()
            .set_rewritten_commit(moved.old.clone(), moved.new.clone());
        return Ok(());
    }
    let wcs: Vec<CommitId> = tx
        .repo_mut()
        .view()
        .wc_commit_ids()
        .values()
        .cloned()
        .collect();
    for id in wcs {
        let wc = tx
            .repo_mut()
            .store()
            .get_commit_async(&id)
            .await
            .ctx("reading working copy")?;
        if !wc.parent_ids().contains(&moved.old) {
            continue;
        }
        let parents = wc
            .parent_ids()
            .iter()
            .map(|p| {
                if *p == moved.old {
                    moved.new.clone()
                } else {
                    p.clone()
                }
            })
            .collect();
        rebase_commit(tx.repo_mut(), wc, parents)
            .await
            .ctx("moving working copy onto the new trunk")?;
    }
    Ok(())
}

async fn default_wc(tx: &Transaction) -> Result<Commit> {
    let id = tx
        .base_repo()
        .view()
        .get_wc_commit_id(WorkspaceName::DEFAULT)
        .cloned();
    let id = match tx_view_wc(tx) {
        Some(id) => id,
        None => {
            id.ok_or_else(|| Error::Invalid("the main checkout has no working-copy commit".into()))?
        }
    };
    tx.base_repo()
        .store()
        .get_commit_async(&id)
        .await
        .ctx("reading working copy")
}

fn tx_view_wc(tx: &Transaction) -> Option<CommitId> {
    tx.repo()
        .view()
        .get_wc_commit_id(WorkspaceName::DEFAULT)
        .cloned()
}

/// Whether any commit from `head` back to (not including) `base` is conflicted.
async fn chain_has_conflict(tx: &Transaction, head: &CommitId, base: &CommitId) -> Result<bool> {
    let store = tx.base_repo().store().clone();
    let mut id = head.clone();
    for _ in 0..10_000 {
        if &id == base {
            return Ok(false);
        }
        let commit = store.get_commit_async(&id).await.ctx("reading commit")?;
        if commit.tree().has_conflict() {
            return Ok(true);
        }
        match commit.parent_ids().first() {
            Some(parent) => id = parent.clone(),
            None => return Ok(false),
        }
    }
    Ok(false)
}

/// The parents for `first`, the oldest commit on trunk's first-parent line
/// that's being moved onto `base`: `base` replaces its first parent, and a
/// merge keeps its other parents (the branches it merged) unless `base`
/// already contains them.
fn rebased_parents(root: &Path, first: &Commit, base: &CommitId) -> Result<Vec<CommitId>> {
    let mut parents = vec![base.clone()];
    for other in first.parent_ids().iter().skip(1) {
        if other != base && !is_ancestor(root, &other.hex(), &base.hex()) {
            parents.push(other.clone());
        }
    }
    Ok(parents)
}

fn cid(hex: &str) -> Result<CommitId> {
    CommitId::try_from_hex(hex).ok_or_else(|| Error::Invalid(format!("not a commit id: {hex:?}")))
}

fn export(tx: &mut Transaction) -> Result<()> {
    let stats = git::export_refs(tx.repo_mut()).ctx("exporting to git")?;
    if !stats.failed_bookmarks.is_empty() {
        return Err(Error::Backend {
            context: "exporting to git",
            message: format!("could not update git refs: {:?}", stats.failed_bookmarks),
        });
    }
    Ok(())
}

/// The cloud host's headers for network git commands against `remote`, when
/// it is a connected Pons cloud host (see `pons_core::cloud`).
pub(crate) fn cloud_env(root: &Path, remote: &str) -> Result<Vec<(String, String)>> {
    pons_core::cloud::git_env(root, remote).map_err(|e| Error::Invalid(e.to_string()))
}

pub(crate) fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> bool {
    pons_platform::git::command()
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `git rev-list --reverse <args>`, oldest first. `args` may include flags.
fn rev_list(root: &Path, args: &str) -> Result<Vec<String>> {
    let mut argv = vec!["rev-list", "--reverse"];
    argv.extend(args.split_whitespace());
    Ok(git_output(root, &argv)?
        .lines()
        .map(str::to_owned)
        .collect())
}

fn count(root: &Path, range: &str) -> usize {
    git_output(root, &["rev-list", "--count", range])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

pub(crate) fn remote_trunk(root: &Path, remote: &str, trunk: &str) -> Option<String> {
    git_output(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{remote}/{trunk}"),
        ],
    )
    .ok()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
}

/// A commit's tree and its first parent's tree, for recognizing a squash
/// commit that has exactly a landing's changes on the same base.
fn trees_of(root: &Path, id: &str) -> Option<(String, String)> {
    let out = git_output(
        root,
        &[
            "rev-parse",
            &format!("{id}^{{tree}}"),
            &format!("{id}^^{{tree}}"),
        ],
    )
    .ok()?;
    let mut lines = out.lines();
    Some((lines.next()?.to_owned(), lines.next()?.to_owned()))
}

/// The branch git HEAD is attached to, or None when detached.
fn symbolic_head(root: &Path) -> Option<String> {
    git_output(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// A repo's git remote and its URL, found without opening the repo: the one
/// `.pons/config.toml` names, else `origin`, else the first remote. Reads git
/// config only (no network), so listings can call it for every repo. `None`
/// when the repo has no git remote (or its directory is gone).
pub fn git_remote(root: &Path) -> Option<(String, String)> {
    // `--get-regexp` exits 1 when nothing matches: no remotes.
    let out = git_output(root, &["config", "--get-regexp", r"^remote\..*\.url$"]).ok()?;
    let remotes: Vec<(String, String)> = out
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_owned(), url.trim().to_owned()))
        })
        .collect();
    let configured =
        pons_core::config::RepoConfig::load(&root.join(pons_core::PONS_DIR).join("config.toml"))
            .ok()
            .and_then(|c| c.remote);
    let pick = |name: &str| remotes.iter().find(|(n, _)| n == name).cloned();
    configured
        .as_deref()
        .and_then(pick)
        .or_else(|| pick("origin"))
        .or_else(|| remotes.first().cloned())
}
