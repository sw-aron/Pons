use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use jj_lib::commit::Commit;
use jj_lib::default_backend_factories::{
    default_backend_factories, default_working_copy_factories, default_working_copy_factory,
};
use jj_lib::fsmonitor::FsmonitorSettings;
use jj_lib::git::{self, GitImportOptions, GitSubprocessOptions};
use jj_lib::gitignore::GitIgnoreFile;
use jj_lib::local_working_copy::LockedLocalWorkingCopy;
use jj_lib::matchers::{EverythingMatcher, NothingMatcher};
use jj_lib::object_id::ObjectId as _;
use jj_lib::op_store::RefTarget;
use jj_lib::ref_name::{RefName, WorkspaceName, WorkspaceNameBuf};
use jj_lib::repo::{ReadonlyRepo, Repo as _};
use jj_lib::repo_path::RepoPath;
use jj_lib::rewrite::{merge_commit_trees, rebase_commit};
use jj_lib::settings::UserSettings;
use jj_lib::working_copy::SnapshotOptions;
use jj_lib::workspace::{DefaultWorkspaceLoaderFactory, Workspace, WorkspaceLoaderFactory};
use pons_core::config::RepoConfig;
use pons_core::meta::MetaStore;
use pons_core::{
    LANE_ROOT_POINTER, Landing, Lane, LaneStatus, PONS_DIR, Provenance, validate_lane_name,
};
use serde::{Deserialize, Serialize};

use crate::error::{Context, Error, Result, io_err};
use crate::fsmonitor::{FsMonitor, fsmonitor_paths, tree_key};
use crate::settings::IdentityCache;

/// New untracked files larger than this are left untracked (jj's default).
const MAX_NEW_FILE_SIZE: u64 = 1 << 20;

/// A Pons-managed repository, opened from its root or from inside a lane.
pub struct PonsRepo {
    pub(crate) root: PathBuf,
    /// Behind a RefCell so settings like the authority can change while the
    /// daemon has the repo open.
    pub(crate) config: std::cell::RefCell<RepoConfig>,
    pub(crate) meta: MetaStore,
    /// Behind a RefCell so switching the repo's git account, or editing
    /// its git config, takes effect while the daemon has the repo open.
    /// Rebuilt by [`PonsRepo::refresh_identity`].
    pub(crate) settings: std::cell::RefCell<UserSettings>,
    /// Who `settings` commits as, and the files that answer came from.
    pub(crate) identity: std::cell::RefCell<IdentityCache>,
    /// The daemon's file watcher, when there is one: it lets snapshots look
    /// only at changed paths. See [`crate::fsmonitor`].
    pub(crate) fsmonitor: Option<Arc<dyn FsMonitor>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotOutcome {
    /// Whether the working copy had changes that weren't recorded yet.
    pub changed: bool,
    pub change_id: String,
    pub commit_id: String,
    /// How many changed paths a file watcher supplied, when the snapshot
    /// only looked at those (through `ponsd`). Absent after a full scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watched_paths: Option<usize>,
    /// Edits on disk under frozen paths (L132) that this snapshot found and
    /// didn't record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen_edits: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    /// "added", "modified", "deleted" or "conflict".
    pub kind: String,
}

/// A lane plus its live state in the repo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaneView {
    #[serde(flatten)]
    pub lane: Lane,
    pub commit_id: String,
    /// Files changed relative to the lane's parent (normally trunk).
    pub files: Vec<FileChange>,
    pub has_conflict: bool,
    /// Whether the lane's change is based on the current trunk tip.
    pub on_trunk_tip: bool,
    /// The paths the lane may change; None means anything.
    #[serde(default)]
    pub scope: Option<pons_core::scope::LaneScope>,
    /// The lane's handoff note (what's done, what's next), if any.
    #[serde(default)]
    pub note: Option<pons_core::HandoffNote>,
    /// The issue the lane works on (`pons lane new --issue`), with its labels.
    #[serde(default)]
    pub issue: Option<pons_core::issues::IssueRef>,
    /// Paths that differ only by case in the lane's trunk, when the lane is
    /// on a file system that ignores case (L132): groups of names that are
    /// one entry there, folders ending in `/`. They and everything under
    /// them are frozen: snapshots never record a change to them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen_paths: Vec<Vec<String>>,
    /// Frozen paths whose contents on disk differ from trunk's, as of the
    /// last snapshot: edits that won't be recorded. Landing refuses while
    /// there are any, unless told to land without them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen_edits: Vec<String>,
}

impl LaneView {
    /// The warning for a lane with frozen paths (L132), naming them.
    pub fn frozen_warning(&self) -> Option<String> {
        frozen_warning(&self.frozen_paths)
    }

    /// The warning for edits under frozen paths that won't be recorded.
    pub fn frozen_edits_warning(&self) -> Option<String> {
        frozen_edits_warning(&self.frozen_edits)
    }
}

/// See [`LaneView::frozen_warning`].
pub fn frozen_warning(groups: &[Vec<String>]) -> Option<String> {
    if groups.is_empty() {
        return None;
    }
    let groups: Vec<String> = groups.iter().map(|group| group.join(" / ")).collect();
    Some(format!(
        "frozen paths: {}. These paths differ only by case; this file system ignores case, \
         so they can't be changed on this disk (Pons won't record any change to them, or to \
         anything under them). Edit them on a case-sensitive one.",
        groups.join(", ")
    ))
}

/// See [`LaneView::frozen_edits_warning`].
pub fn frozen_edits_warning(edits: &[String]) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    const SHOWN: usize = 10;
    let mut list = edits[..edits.len().min(SHOWN)].join(", ");
    if edits.len() > SHOWN {
        list.push_str(&format!(" and {} more", edits.len() - SHOWN));
    }
    Some(format!(
        "{} edit{} under frozen paths won't be recorded: {list}. Landing refuses until they're \
         undone; `pons land --drop-frozen-edits` lands the rest without them.",
        edits.len(),
        if edits.len() == 1 { "" } else { "s" },
    ))
}

/// Options for [`PonsRepo::land_with`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LandOptions {
    /// Secret-scan findings to waive, as `path:line` (or `path` for a whole file).
    #[serde(default)]
    pub allow_secrets: Vec<String>,
    /// The version the waivers were given for: refused if the lane has
    /// another by now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waived_version: Option<crate::LaneVersion>,
    /// The change set this landing belongs to (`pons set land`), recorded
    /// as a `Pons-Set` trailer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    /// Land although the lane has edits under frozen paths (L132), without
    /// them: trunk keeps its version of every frozen path.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drop_frozen_edits: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncOutcome {
    /// The lane name, or "main checkout".
    pub target: String,
    /// False when it was already on the trunk tip.
    pub moved: bool,
    /// Conflicts were written into the working copy and need resolving.
    pub has_conflict: bool,
    pub trunk_commit_id: String,
    /// Add-only files (`[merge] union`) where both sides' lines were kept
    /// instead of conflicting (#197).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub union_merged: Vec<String>,
}

/// What became of a lane a landing or removal was for
/// ([`PonsRepo::lane_fate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneFate {
    /// Still there with its change, which isn't on trunk: nothing happened.
    Open,
    /// Landed (its change on trunk in jj or git) or removed.
    Closed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandOutcome {
    pub lane: String,
    pub change_id: String,
    /// The new trunk tip (also the git commit SHA).
    pub commit_id: String,
    pub trunk: String,
    /// The fresh, empty change the lane continues with.
    pub next_change_id: String,
    /// The remote it was pushed to (git authority).
    #[serde(default)]
    pub pushed_to: Option<String>,
    /// Why pushing failed; the change is still landed locally.
    #[serde(default)]
    pub push_error: Option<String>,
    /// Landed locally, waiting for `pons publish` (PR mode or a protected-branch refusal).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub publish_pending: bool,
    /// The issue the lane worked on: commented on, and closed unless the
    /// landing waits on a pull request (`pons issue sync` sends both).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<pons_core::issues::IssueRef>,
    /// Add-only files (`[merge] union`) where both sides' lines were kept
    /// instead of conflicting (#197).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub union_merged: Vec<String>,
}

impl PonsRepo {
    /// Turn an existing directory into a Pons repo. Runs `git init` first if
    /// it isn't a git repo yet.
    pub async fn init(path: &Path) -> Result<Self> {
        let root = dunce_canonicalize(path)?;
        let pons_dir = root.join(PONS_DIR);
        if pons_dir.exists() {
            return Err(Error::AlreadyInitialized(root));
        }
        if root.join(".jj").exists() {
            return Err(Error::ExistingJj(root));
        }
        let git_dir = root.join(".git");
        if !git_dir.exists() {
            run_git(&root, &["init", "--quiet"])?;
        }
        if !git_dir.is_dir() {
            return Err(Error::Invalid(format!(
                "{} is a git worktree or submodule (.git is a file); run pons init in the main checkout",
                root.display()
            )));
        }

        let identity = IdentityCache::resolve(&root, None);
        let settings = identity.user_settings()?;
        let (mut workspace, repo) =
            Workspace::init_external_git(&settings, &root, WorkspaceName::DEFAULT, &git_dir)
                .await
                .ctx("initializing jj workspace")?;

        ignore_jj_dir(&root)?;

        // Bring in the existing git history and branches, then put the default
        // workspace's working-copy commit on top of git HEAD.
        let mut tx = repo.start_transaction();
        git::import_head(tx.repo_mut(), WorkspaceName::DEFAULT, &root)
            .await
            .ctx("importing git HEAD")?;
        git::import_refs(tx.repo_mut(), &import_options())
            .await
            .ctx("importing git refs")?;
        let head_id = tx
            .repo_mut()
            .view()
            .git_head(WorkspaceName::DEFAULT)
            .as_normal()
            .cloned();
        let wc_commit = match head_id {
            Some(head_id) => {
                let head = tx
                    .repo_mut()
                    .store()
                    .get_commit_async(&head_id)
                    .await
                    .ctx("reading HEAD")?;
                let wc = tx
                    .repo_mut()
                    .check_out(WorkspaceName::DEFAULT.to_owned(), &head)
                    .await
                    .ctx("checking out HEAD")?;
                // Detach git HEAD onto the working-copy parent, as jj does in a
                // colocated repo, so moving the trunk branch later never
                // changes what `git status` shows in this checkout.
                git::reset_head(tx.repo_mut(), WorkspaceName::DEFAULT, &root, (None, &wc))
                    .await
                    .ctx("detaching git HEAD")?;
                Some(wc)
            }
            None => None,
        };
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing after import")?;
        let repo = tx.commit("pons: init").await.ctx("committing init")?;
        if let Some(wc) = &wc_commit {
            // The files on disk already match HEAD; only record the new commit.
            let mut locked = workspace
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

        let trunk = detect_trunk(&root, &repo);
        std::fs::create_dir(&pons_dir)
            .map_err(io_err(format!("creating {}", pons_dir.display())))?;
        // Ignore everything in .pons, including this file (like jj's .jj/.gitignore).
        std::fs::write(pons_dir.join(".gitignore"), "/*\n")
            .map_err(io_err("writing .pons/.gitignore"))?;
        let config = RepoConfig::new(new_repo_id(&root), trunk);
        config.save(&pons_dir.join("config.toml"))?;
        let meta = MetaStore::open(&pons_dir.join("pons.db"))?;
        let repo = Self {
            root,
            config: config.into(),
            meta,
            settings: settings.into(),
            identity: identity.into(),
            fsmonitor: None,
        };
        // `reset` above records the files without stat data, so the first
        // snapshot hashes every file (1.6 s on the Linux kernel). Pay that
        // once here rather than in the first `lane new`. Best effort: a
        // failure only means the next snapshot is slow.
        let _ = repo.snapshot_path(&repo.root).await;
        Ok(repo)
    }

    /// Open the repo containing `start`, which may be the repo root, a
    /// directory below it, or a lane.
    pub fn open(start: &Path) -> Result<Self> {
        Self::load(find_root(start)?)
    }

    fn load(root: PathBuf) -> Result<Self> {
        let pons_dir = root.join(PONS_DIR);
        let config = RepoConfig::load(&pons_dir.join("config.toml"))?;
        let meta = MetaStore::open(&pons_dir.join("pons.db"))?;
        let identity = IdentityCache::resolve(&root, config.account.as_deref());
        let settings = identity.user_settings()?;
        Ok(Self {
            root,
            config: config.into(),
            meta,
            settings: settings.into(),
            identity: identity.into(),
            fsmonitor: None,
        })
    }

    /// Let snapshots of watched workspaces look only at the paths `monitor`
    /// reports as changed. Used by `ponsd`, which watches every workspace.
    pub fn set_fsmonitor(&mut self, monitor: Arc<dyn FsMonitor>) {
        self.fsmonitor = Some(monitor);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Re-read the commit identity when the account store or a git config
    /// file it came from changed since it was last read (`force`: always),
    /// and rebuild jj's settings if it is different now. Every workspace
    /// load runs this, so an edited `~/.gitconfig` or `git config user.email`
    /// in the repo applies to the next operation without restarting ponsd
    /// (#179).
    pub(crate) fn refresh_identity(&self, force: bool) -> Result<()> {
        if !force && self.identity.borrow().is_current() {
            return Ok(());
        }
        let fresh = IdentityCache::resolve(&self.root, self.config.borrow().account.as_deref());
        if fresh.identity != self.identity.borrow().identity {
            *self.settings.borrow_mut() = fresh.user_settings()?;
        }
        *self.identity.borrow_mut() = fresh;
        Ok(())
    }

    /// Who this repo's commits are authored and committed as right now,
    /// and where that comes from.
    pub fn commit_identity(&self) -> Result<pons_core::accounts::CommitIdentity> {
        self.refresh_identity(false)?;
        Ok(self.identity.borrow().identity.clone())
    }

    /// A copy of the current repo config.
    pub fn config(&self) -> RepoConfig {
        self.config.borrow().clone()
    }

    pub(crate) fn trunk_name(&self) -> String {
        self.config.borrow().trunk.clone()
    }

    /// Change the config and save it.
    pub(crate) fn update_config(&self, change: impl FnOnce(&mut RepoConfig)) -> Result<()> {
        let mut config = self.config.borrow_mut();
        change(&mut config);
        config.save(&self.root.join(PONS_DIR).join("config.toml"))?;
        Ok(())
    }

    /// Change where new lanes are created (existing lanes stay where they are).
    pub fn set_lanes_dir(&mut self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
        let dir = dunce_canonicalize(dir)?;
        self.update_config(|c| c.lanes_dir = Some(dir.to_string_lossy().into_owned()))
    }

    /// Turn copy-on-write lanes on or off, and/or set the top-level folders
    /// left out of the clone. Returns the resulting config.
    pub fn set_lane_clone(
        &self,
        on: Option<bool>,
        skip: Option<Vec<String>>,
    ) -> Result<RepoConfig> {
        self.update_config(|c| {
            if let Some(on) = on {
                c.lane_clone = on;
            }
            if let Some(skip) = skip {
                c.lane_clone_skip = skip;
            }
        })?;
        Ok(self.config())
    }

    /// Set (`Some`) or clear (`None`) the repo's deploy command (#129). An
    /// empty command clears it.
    pub fn set_deploy(&self, command: Option<String>) -> Result<RepoConfig> {
        let command = command
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        self.update_config(|c| c.deploy = command)?;
        Ok(self.config())
    }

    /// Directory that holds lane working copies.
    pub fn lanes_dir(&self) -> PathBuf {
        lanes_dir_of(&self.config.borrow())
    }

    /// Create a lane: a new workspace whose working copy starts at trunk, with
    /// one change described by `intent`.
    pub async fn lane_new(
        &self,
        name: &str,
        intent: &str,
        provenance: Provenance,
    ) -> Result<LaneView> {
        validate_lane_name(name).map_err(|e| Error::Invalid(e.0))?;
        if intent.trim().is_empty() {
            return Err(Error::Invalid(
                "a lane needs an intent (what the change is for)".into(),
            ));
        }
        let mut t = crate::timing::Phases::new("lane new");
        // Start from trunk including any plain git commits made meanwhile.
        self.adopt().await?;
        t.mark("adopt");
        if self.meta.get_lane(name)?.is_some() {
            return Err(Error::LaneExists(name.to_owned()));
        }
        let path = self.lanes_dir().join(name);
        if path.exists() {
            return Err(Error::Invalid(format!("{} already exists", path.display())));
        }
        // Copy-on-write lanes clone the main checkout's files and its stat
        // cache. The main checkout isn't snapshotted first: wherever its
        // cache is stale, the verifying snapshot below sees the stat
        // mismatch and hashes that file, which is the same work a snapshot
        // here would do, minus one full stat walk. `pons init` fills the
        // cache and later snapshots (the daemon's included) keep it fresh.
        let clone = self.config.borrow().lane_clone && crate::cow::enabled();
        std::fs::create_dir_all(&path).map_err(io_err(format!("creating {}", path.display())))?;

        let main_ws = self.load_workspace(&self.root)?;
        let repo = main_ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let trunk = self.trunk_commit(&repo).await?;
        t.mark("load repo");
        // Back the lane with a real git worktree, so git, editors and agents
        // that expect a git repo work inside it.
        git::create_worktree(repo.store(), self.git_subprocess_options()?, &path)
            .ctx("creating git worktree for lane")?;
        t.mark("git worktree");
        let ws_name = WorkspaceNameBuf::from(name);
        let (mut lane_ws, repo) = Workspace::init_workspace_with_existing_repo(
            &path,
            main_ws.repo_path(),
            &repo,
            &*default_working_copy_factory(),
            ws_name.clone(),
            None,
        )
        .await
        .ctx("creating lane workspace")?;
        t.mark("workspace init");

        let mut tx = repo.start_transaction();
        tx.set_attribute("pons.lane".into(), name.into());
        tx.set_attribute("pons.actor".into(), provenance.actor.to_string());
        let wc = tx
            .repo_mut()
            .new_commit(vec![trunk.id().clone()], trunk.tree())
            .set_description(intent)
            .write()
            .await
            .ctx("creating lane change")?;
        tx.repo_mut()
            .edit(ws_name.clone(), &wc)
            .await
            .ctx("pointing lane at its change")?;
        // `edit` abandons the placeholder commit the new workspace started on.
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        t.mark("lane change");
        git::reset_head(tx.repo_mut(), &ws_name, &path, (None, &wc))
            .await
            .ctx("setting lane git HEAD")?;
        // jj writes the lane's whole git index from trunk's tree here.
        t.mark("git index write");
        let repo = tx
            .commit(format!("pons: new lane {name}"))
            .await
            .ctx("committing lane")?;
        t.mark("commit op");
        // Paths where the files on disk may not match trunk even though jj's
        // stat cache vouches for them (see `lane_index`). None: unknown, so
        // the git index gets no stat data at all.
        let mut differs = Some(HashSet::new());
        if clone && self.clone_main_checkout(&path, &mut t) {
            // The lane now holds the main checkout's files and believes it
            // has the main checkout's tree. Checking out trunk rewrites only
            // what differs (the main checkout's own edits).
            let mut locked = lane_ws
                .start_working_copy_mutation()
                .await
                .ctx("locking lane working copy")?;
            locked
                .locked_wc()
                .check_out(&wc)
                .await
                .ctx("writing lane files")?;
            t.mark("check out");
            // Anything that changed in the main checkout since its last
            // snapshot (or during the clone) shows up here; put trunk's
            // version back.
            let base_ignores = self.base_ignores()?;
            let options = SnapshotOptions {
                base_ignores,
                progress: None,
                start_tracking_matcher: &EverythingMatcher,
                force_tracking_matcher: &NothingMatcher,
                max_new_file_size: MAX_NEW_FILE_SIZE,
            };
            let (tree, _) = locked
                .locked_wc()
                .snapshot(&options)
                .await
                .ctx("checking cloned lane")?;
            t.mark("verify snapshot");
            if tree.tree_ids() != wc.tree().tree_ids() {
                differs = crate::lane_index::changed_paths(&tree, &wc.tree())
                    .await
                    .ok();
                locked
                    .locked_wc()
                    .check_out(&wc)
                    .await
                    .ctx("repairing cloned lane")?;
            }
            locked
                .finish(repo.op_id().clone())
                .await
                .ctx("saving lane working copy")?;
            t.mark("save wc");
        } else {
            lane_ws
                .check_out(repo.op_id().clone(), None, &wc)
                .await
                .ctx("writing lane files")?;
            t.mark("full check out");
        }
        if let Some(differs) = differs {
            self.fill_lane_git_index(&path, &wc, differs).await;
        }
        t.mark("index fill");
        ignore_jj_dir(&path)?;
        // Best effort: agents are told to keep private notes here.
        let _ = crate::clean::ensure_private_dir(&path);
        // Opt-in: Cargo profile folders the lane lacks, from the seed.
        crate::build_cache::seed_checkout(&self.root, &self.config(), &path);
        t.mark("build seed");
        let pointer = path.join(".jj").join(LANE_ROOT_POINTER);
        std::fs::write(&pointer, self.root.to_string_lossy().as_bytes())
            .map_err(io_err(format!("writing {}", pointer.display())))?;
        t.mark("lane files");

        let lane = Lane {
            name: name.to_owned(),
            path: path.to_string_lossy().into_owned(),
            change_id: wc.change_id().reverse_hex(),
            intent: intent.to_owned(),
            provenance,
            status: LaneStatus::Open,
            created_at: now(),
        };
        self.meta.insert_lane(&lane)?;
        t.mark("metadata");
        // The view lists frozen paths (L132), if any.
        let view = self.view_lane(&repo, lane).await;
        t.mark("view");
        view
    }

    /// Record whatever is on disk in a lane (or the main checkout when `lane`
    /// is None) into its working-copy commit.
    pub async fn snapshot(&self, lane: Option<&str>) -> Result<SnapshotOutcome> {
        let path = match lane {
            Some(name) => PathBuf::from(self.require_lane(name)?.path),
            None => {
                // Plain `git commit`s in the main checkout go onto trunk first.
                self.adopt().await?;
                self.root.clone()
            }
        };
        self.snapshot_path(&path).await
    }

    pub(crate) async fn snapshot_path(&self, path: &Path) -> Result<SnapshotOutcome> {
        self.snapshot_path_as(path, true).await
    }

    /// [`PonsRepo::snapshot_path`] for a caller that already holds the
    /// lane's lock alone (a cleanup's last check), so it isn't taken again.
    pub(crate) async fn snapshot_path_held(&self, path: &Path) -> Result<SnapshotOutcome> {
        self.snapshot_path_as(path, false).await
    }

    async fn snapshot_path_as(&self, path: &Path, lock: bool) -> Result<SnapshotOutcome> {
        let mut t = crate::timing::Phases::new("snapshot");
        let mut ws = self.load_workspace(path)?;
        // Recording new work changes a lane: never while a cleanup checks
        // it and moves its build output out (see `lane_lock`).
        let _hold = match ws.workspace_name() {
            name if lock && name != WorkspaceName::DEFAULT => Some(self.hold_lane(name.as_str())?),
            _ => None,
        };
        let repo = ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let ws_name = ws.workspace_name().to_owned();
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "workspace {} has no working-copy commit",
                    ws_name.as_str()
                ))
            })?;
        let wc_commit = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading working-copy commit")?;
        t.mark("load");

        let mut locked = ws
            .start_working_copy_mutation()
            .await
            .ctx("locking working copy")?;
        if locked.locked_wc().old_tree().tree_ids() != wc_commit.tree().tree_ids() {
            return Err(Error::Invalid(format!(
                "the working copy at {} is out of date with its change (it was rewritten elsewhere); \
                 run `pons lane refresh` (not yet implemented) or recreate the lane",
                path.display()
            )));
        }
        t.mark("lock");

        // With a file watcher, only look at what it saw change. From here on
        // the monitor has handed over its list, so it must hear how this ends.
        let mut watched_paths = None;
        if let Some(monitor) = &self.fsmonitor {
            let changed = monitor.begin_snapshot(path, &tree_key(locked.locked_wc().old_tree()));
            t.mark("watcher sync");
            // With frozen paths (L132) every snapshot looks at all of them
            // again, to keep counting the edits under them it won't record;
            // the watcher reports a file only once. An error here mustn't
            // skip `end_snapshot`, so it counts as frozen: a full scan.
            let frozen = match changed {
                Some(_) => frozen_in(&repo, &wc_commit, path).await.unwrap_or(true),
                None => false,
            };
            if let Some(changed) = changed.filter(|_| !frozen) {
                // Anything but jj's local working copy scans everything.
                if let Some(local) = locked.locked_wc().downcast_mut::<LockedLocalWorkingCopy>() {
                    watched_paths = Some(changed.len());
                    local.replace_fsmonitor_settings(FsmonitorSettings::Test {
                        changed_files: fsmonitor_paths(&changed),
                    });
                }
            }
        }
        let result = self
            .finish_snapshot(&repo, &ws_name, &wc_commit, locked, path, &mut t)
            .await;
        if let Some(monitor) = &self.fsmonitor {
            match &result {
                Ok((_, tree)) => monitor.end_snapshot(path, Some(tree)),
                Err(_) => monitor.end_snapshot(path, None),
            }
        }
        let (mut outcome, _) = result?;
        outcome.watched_paths = watched_paths;
        Ok(outcome)
    }

    /// The rest of [`PonsRepo::snapshot_path`], with the working copy locked:
    /// scan, record a new snapshot if anything changed, save the working
    /// copy. Also returns the [`tree_key`] the working copy records after.
    async fn finish_snapshot(
        &self,
        repo: &Arc<ReadonlyRepo>,
        ws_name: &WorkspaceName,
        wc_commit: &Commit,
        mut locked: jj_lib::workspace::LockedWorkspace<'_>,
        path: &Path,
        t: &mut crate::timing::Phases,
    ) -> Result<(SnapshotOutcome, String)> {
        let base_ignores = self.base_ignores()?;
        let options = SnapshotOptions {
            base_ignores,
            progress: None,
            start_tracking_matcher: &EverythingMatcher,
            force_tracking_matcher: &NothingMatcher,
            max_new_file_size: MAX_NEW_FILE_SIZE,
        };
        let (new_tree, _stats) = locked
            .locked_wc()
            .snapshot(&options)
            .await
            .ctx("snapshotting")?;
        t.mark("scan");
        // On a file system that ignores case, paths that differ only by case
        // in trunk are frozen (L132): put trunk's version of each back, and
        // remember the edits on disk under them that this drops. The working
        // copy then records the frozen tree too, so it matches its commit
        // (and the next snapshot looks at those paths again).
        // Failing to record those edits fails the snapshot (nothing is
        // recorded): status, landing and checkouts rely on them.
        let mut frozen_tree = false;
        let mut frozen_edits = Vec::new();
        let new_tree = if new_tree.tree_ids() == wc_commit.tree().tree_ids() {
            new_tree
        } else {
            let parents = parent_commits(repo, wc_commit).await?;
            let trunk_tree = merge_commit_trees(repo.as_ref(), &parents)
                .await
                .ctx("merging parents")?;
            match crate::case_freeze::frozen(&trunk_tree, path).await? {
                Some(frozen) => {
                    let freeze =
                        crate::case_freeze::freeze(&trunk_tree, &new_tree, &frozen, Some(path))
                            .await?;
                    frozen_edits = freeze.edits;
                    frozen_tree = freeze.tree.tree_ids() != new_tree.tree_ids();
                    t.mark("freeze");
                    freeze.tree
                }
                None => new_tree,
            }
        };
        // Only where frozen paths can exist: a case-sensitive file system
        // never reads the record.
        if crate::case_freeze::ignores_case(path) {
            crate::case_freeze::save_edits(path, &frozen_edits)?;
        }
        let key = tree_key(&new_tree);
        if new_tree.tree_ids() == wc_commit.tree().tree_ids() {
            if frozen_tree {
                locked
                    .locked_wc()
                    .reset(wc_commit)
                    .await
                    .ctx("keeping frozen paths")?;
            }
            // Still save the working-copy state: its stat cache may have changed.
            locked
                .finish(repo.op_id().clone())
                .await
                .ctx("saving working copy")?;
            t.mark("save");
            return Ok((
                SnapshotOutcome {
                    changed: false,
                    change_id: wc_commit.change_id().reverse_hex(),
                    commit_id: wc_commit.id().hex(),
                    watched_paths: None,
                    frozen_edits,
                },
                key,
            ));
        }

        let mut tx = repo.start_transaction();
        let new_commit = tx
            .repo_mut()
            .rewrite_commit(wc_commit)
            .set_tree(new_tree)
            .write()
            .await
            .ctx("recording snapshot")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        let repo = tx
            .commit(format!("pons: snapshot {}", ws_name.as_str()))
            .await
            .ctx("committing snapshot")?;
        if frozen_tree {
            locked
                .locked_wc()
                .reset(&new_commit)
                .await
                .ctx("keeping frozen paths")?;
        }
        locked
            .finish(repo.op_id().clone())
            .await
            .ctx("saving working copy")?;
        t.mark("record");
        Ok((
            SnapshotOutcome {
                changed: true,
                change_id: new_commit.change_id().reverse_hex(),
                commit_id: new_commit.id().hex(),
                watched_paths: None,
                frozen_edits,
            },
            key,
        ))
    }

    /// All lanes that haven't been removed, with their live state. Snapshots
    /// each lane first so the view matches what's on disk.
    pub async fn lanes(&self) -> Result<Vec<LaneView>> {
        // Keep "behind trunk" honest after plain git commits. A problem here
        // shouldn't hide the lanes, so errors are ignored.
        let _ = self.adopt().await;
        let lanes = self.meta.list_lanes()?;
        for lane in &lanes {
            self.snapshot_path(Path::new(&lane.path)).await?;
        }
        let repo = self.load_repo().await?;
        let mut views = Vec::with_capacity(lanes.len());
        for lane in lanes {
            views.push(self.view_lane(&repo, lane).await?);
        }
        Ok(views)
    }

    pub async fn lane(&self, name: &str) -> Result<LaneView> {
        let lane = self.require_lane(name)?;
        self.snapshot_path(Path::new(&lane.path)).await?;
        let repo = self.load_repo().await?;
        self.view_lane(&repo, lane).await
    }

    /// Put a lane's change on trunk. Under git authority with a remote, this
    /// fetches first and pushes after (retrying if someone pushed meanwhile).
    /// With `land_via = "pr"` it fetches but doesn't push: `pons publish`
    /// sends the landing through a pull request later.
    pub async fn land(&self, name: &str) -> Result<LandOutcome> {
        self.land_with(name, &LandOptions::default()).await
    }

    /// [`PonsRepo::land`] with options (e.g. secret-scan waivers).
    pub async fn land_with(&self, name: &str, options: &LandOptions) -> Result<LandOutcome> {
        let _hold = self.hold_lane(name)?;
        self.adopt().await?;
        let remote = self.syncs_with_remote();
        if remote {
            // Best effort: offline, the change still lands locally and the
            // push error is reported.
            let _ = self.fetch().await;
        }
        let actor = self.require_lane(name)?.provenance.actor.to_string();
        let mut outcome = self.land_local(name, options).await?;
        // PR mode: the landing stays local until `pons publish`.
        if remote && !self.pushes_on_land() {
            outcome.publish_pending = true;
        }
        if remote && self.pushes_on_land() {
            let mut attempts = 0;
            loop {
                attempts += 1;
                match self.push().await {
                    Ok(pushed) => {
                        outcome.pushed_to = Some(pushed.remote);
                        outcome.commit_id = pushed.commit_id;
                        break;
                    }
                    Err(Error::PushRejected { .. }) if attempts < 3 => {
                        // Someone pushed first: rebase onto theirs and try again.
                        let fetched = self
                            .fetch()
                            .await
                            .map_err(Error::after_commit::<Error>(name, "landed"))?;
                        if let Some(conflict) = fetched.conflict {
                            outcome.push_error = Some(conflict);
                            break;
                        }
                    }
                    Err(e) => {
                        if matches!(e, Error::PushProtected { .. }) {
                            outcome.publish_pending = true;
                        }
                        outcome.push_error = Some(e.to_string());
                        break;
                    }
                }
            }
        }
        // The change is on trunk either way; issue bookkeeping can't undo that.
        outcome.issue = self.issue_after_land(&outcome, &actor).unwrap_or(None);
        Ok(outcome)
    }

    async fn land_local(&self, name: &str, options: &LandOptions) -> Result<LandOutcome> {
        let lane = self.require_lane(name)?;
        let lane_path = PathBuf::from(&lane.path);
        // The edits under frozen paths this snapshot found (L132), from it
        // directly rather than its record.
        let frozen_edits = self.snapshot_path(&lane_path).await?.frozen_edits;

        let mut lane_ws = self.load_workspace(&lane_path)?;
        let repo = lane_ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let ws_name = WorkspaceNameBuf::from(name);
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::NoSuchLane(name.to_owned()))?;
        let wc_commit = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        let parents = parent_commits(&repo, &wc_commit).await?;
        let parent_tree = merge_commit_trees(repo.as_ref(), &parents)
            .await
            .ctx("merging parents")?;
        // Edits on disk under frozen paths (L132) are never recorded, and
        // never dropped silently: landing without them is an explicit call.
        if !frozen_edits.is_empty()
            && !options.drop_frozen_edits
            && crate::case_freeze::ignores_case(&lane_path)
        {
            return Err(Error::Invalid(format!(
                "lane {name} has {} under frozen paths that won't be recorded: {}. Those paths \
                 differ only by case on trunk and this file system ignores case, so Pons can't \
                 tell real edits there from the file system's. Undo them, or make them on a \
                 case-sensitive file system; `pons land {name} --drop-frozen-edits` lands the \
                 rest of the lane without them",
                match frozen_edits.len() {
                    1 => "an edit".to_owned(),
                    n => format!("{n} edits"),
                },
                frozen_edits.join(", ")
            )));
        }
        if parent_tree.tree_ids() == wc_commit.tree().tree_ids() {
            return Err(Error::NothingToLand {
                lane: name.to_owned(),
            });
        }

        let trunk = self.trunk_commit(&repo).await?;
        let project = self.project_config_at(&trunk.id().hex())?;
        self.enforce_lane_rules(name, &repo, &wc_commit, &project)
            .await?;
        if project.land.require_checks && !project.checks.is_empty() {
            self.enforce_check_gate(&project, name, &wc_commit, &trunk)?;
        }
        // A protected-path approval also pins the version, including when
        // a later edit removes all protected paths from the diff.
        self.check_version(name, &wc_commit, options.waived_version.as_ref())?;
        self.enforce_secret_scan(name, &wc_commit, &project, &options.allow_secrets)?;
        let mut tx = repo.start_transaction();
        tx.set_attribute("pons.lane".into(), name.into());
        let mut commit = wc_commit.clone();
        if commit.parent_ids() != [trunk.id().clone()] {
            commit = rebase_commit(tx.repo_mut(), commit, vec![trunk.id().clone()])
                .await
                .ctx("rebasing lane onto trunk")?;
            tx.repo_mut()
                .rebase_descendants()
                .await
                .ctx("rebasing descendants")?;
        }
        // Add-only files keep both sides instead of conflicting.
        let (commit, union_merged) = self.union_rewrite(&mut tx, commit, &trunk).await?;
        if commit.tree().has_conflict() {
            // Writing the conflicts mustn't overwrite unrecorded edits.
            crate::case_freeze::refuse_overwrite(
                repo.as_ref(),
                &lane_path,
                &format!("land lane {name}"),
                &wc_commit,
                &commit.tree(),
            )
            .await?;
            // Keep the rebase so the lane can resolve the conflicts in place.
            git::reset_head(
                tx.repo_mut(),
                &ws_name,
                &lane_path,
                (Some(&wc_commit), &commit),
            )
            .await
            .ctx("setting lane git HEAD")?;
            let repo = tx
                .commit(format!("pons: rebase lane {name} (conflicted)"))
                .await
                .ctx("committing rebase")?;
            crate::lane_lock::before_lane_write(&self.root, name);
            lane_ws
                .check_out(repo.op_id().clone(), None, &commit)
                .await
                .ctx("updating lane files")?;
            return Err(Error::LandConflict {
                lane: name.to_owned(),
                path: lane_path,
            });
        }

        // Trunk's version of every path frozen there (L132) lands unchanged.
        // Snapshots never record changes to them, but a lane recorded by an
        // older Pons, or one that changed a path trunk has since given a
        // case twin, may hold some.
        let commit = match crate::case_freeze::frozen(&trunk.tree(), &lane_path).await? {
            Some(frozen) => {
                let changed =
                    crate::case_freeze::changes(&trunk.tree(), &commit.tree(), &frozen).await?;
                if changed.is_empty() {
                    commit
                } else if !options.drop_frozen_edits {
                    return Err(Error::Invalid(format!(
                        "lane {name} changes frozen paths: {}. They differ only by case on trunk \
                         and this file system ignores case, so Pons won't land changes to them; \
                         make them on a case-sensitive file system. \
                         `pons land {name} --drop-frozen-edits` lands the rest of the lane with \
                         trunk's version of them",
                        changed.join(", ")
                    )));
                } else {
                    let tree =
                        crate::case_freeze::freeze(&trunk.tree(), &commit.tree(), &frozen, None)
                            .await?
                            .tree;
                    if tree.tree_ids() == trunk.tree().tree_ids() {
                        return Err(Error::NothingToLand {
                            lane: name.to_owned(),
                        });
                    }
                    let commit = tx
                        .repo_mut()
                        .rewrite_commit(&commit)
                        .set_tree(tree)
                        .write()
                        .await
                        .ctx("keeping frozen paths")?;
                    tx.repo_mut()
                        .rebase_descendants()
                        .await
                        .ctx("rebasing descendants")?;
                    commit
                }
            }
            None => commit,
        };
        // The lane's files become what lands: that mustn't overwrite edits
        // under frozen paths no snapshot recorded (landed without them).
        crate::case_freeze::refuse_overwrite(
            repo.as_ref(),
            &lane_path,
            &format!("land lane {name}"),
            &wc_commit,
            &commit.tree(),
        )
        .await?;

        let base = if commit.description().trim().is_empty() {
            if lane.intent.trim().is_empty() {
                // Landed without `lane describe`; still give git a subject line.
                format!("Changes from lane {name}")
            } else {
                lane.intent.clone()
            }
        } else {
            commit.description().to_owned()
        };
        let change_id = commit.change_id().reverse_hex();
        let mut description = with_trailers(&base, &change_id, name, &lane.provenance);
        if let Some(set) = &options.set {
            description.push_str(&format!("Pons-Set: {set}\n"));
        }
        // Record checks that passed on exactly what's landing.
        for check in self.passing_checks_for(&commit)? {
            description.push_str(&format!("Pons-Check: {} pass\n", check.name));
        }
        let landed = tx
            .repo_mut()
            .rewrite_commit(&commit)
            .set_description(description)
            .write()
            .await
            .ctx("writing landed commit")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        let trunk_name_owned = self.trunk_name();
        let trunk_name = RefName::new(&trunk_name_owned);
        tx.repo_mut()
            .set_local_bookmark_target(trunk_name, RefTarget::normal(landed.id().clone()));
        let next = tx
            .repo_mut()
            .new_commit(vec![landed.id().clone()], landed.tree())
            .write()
            .await
            .ctx("creating next lane change")?;
        tx.repo_mut()
            .edit(ws_name.clone(), &next)
            .await
            .ctx("pointing lane at next change")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        git::reset_head(
            tx.repo_mut(),
            &ws_name,
            &lane_path,
            (Some(&wc_commit), &next),
        )
        .await
        .ctx("setting lane git HEAD")?;
        let export = git::export_refs(tx.repo_mut()).ctx("exporting to git")?;
        if !export.failed_bookmarks.is_empty() {
            return Err(Error::Backend {
                context: "exporting to git",
                message: format!("could not update git refs: {:?}", export.failed_bookmarks),
            });
        }
        // From the commit on, the change is on trunk: a later error says so
        // (callers close the lane anyway, e.g. revoke its secrets).
        let landed_err = Error::after_commit::<Error>(name, "landed");
        let meta_err = Error::after_commit::<pons_core::meta::MetaError>(name, "landed");
        let repo = tx
            .commit(format!("pons: land {name}"))
            .await
            .ctx("committing landing")
            .map_err(&landed_err)?;
        crate::lane_lock::before_lane_write(&self.root, name);
        lane_ws
            .check_out(repo.op_id().clone(), None, &next)
            .await
            .ctx("updating lane files")
            .map_err(&landed_err)?;
        // Files jj rewrote are writable again; keep out-of-scope ones read-only.
        self.reapply_scope_permissions(name).await;

        self.meta
            .insert_landing(&Landing {
                change_id: change_id.clone(),
                lane: name.to_owned(),
                commit_id: landed.id().hex(),
                intent: lane.intent.clone(),
                provenance: lane.provenance.clone(),
                landed_at: now(),
            })
            .map_err(&meta_err)?;
        let next_change_id = next.change_id().reverse_hex();
        self.meta
            .update_lane(name, &next_change_id, "", LaneStatus::Landed)
            .map_err(&meta_err)?;
        Ok(LandOutcome {
            lane: name.to_owned(),
            change_id,
            commit_id: landed.id().hex(),
            trunk: self.trunk_name(),
            next_change_id,
            pushed_to: None,
            push_error: None,
            publish_pending: false,
            issue: None,
            union_merged,
        })
    }

    /// Give a lane a new intent, e.g. to start the next change after landing.
    pub async fn lane_describe(&self, name: &str, intent: &str) -> Result<LaneView> {
        let lane = self.require_lane(name)?;
        let repo = self.load_repo().await?;
        let ws_name = WorkspaceNameBuf::from(name);
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::NoSuchLane(name.to_owned()))?;
        let wc = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        let mut tx = repo.start_transaction();
        tx.repo_mut()
            .rewrite_commit(&wc)
            .set_description(intent)
            .write()
            .await
            .ctx("describing lane change")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        let repo = tx
            .commit(format!("pons: describe lane {name}"))
            .await
            .ctx("committing")?;
        self.meta
            .update_lane(name, &lane.change_id, intent, LaneStatus::Open)?;
        let lane = self.require_lane(name)?;
        self.view_lane(&repo, lane).await
    }

    /// Remove a lane: forget its workspace, abandon its change if empty, and
    /// delete its working copy. Unlanded work in it is kept in the operation
    /// log but no longer visible.
    pub async fn lane_remove(&self, name: &str) -> Result<()> {
        self.require_lane(name)?;
        let _hold = self.hold_lane(name)?;
        self.remove_lane(name).await
    }

    /// [`PonsRepo::lane_remove`] for a caller that holds the lane's lock
    /// alone ([`crate::reserve_lane`]) and has just checked the lane under
    /// it, so nothing changes it or starts in it between that check and
    /// the removal. Without the lock held (`reserved` holds none outside a
    /// Pons repo), takes it shared like [`PonsRepo::lane_remove`].
    pub async fn lane_remove_held(&self, name: &str, reserved: &crate::LaneHold) -> Result<()> {
        if !reserved.is_held() {
            return self.lane_remove(name).await;
        }
        self.remove_lane(name).await
    }

    async fn remove_lane(&self, name: &str) -> Result<()> {
        let lane = self.require_lane(name)?;
        let path = PathBuf::from(&lane.path);
        let deletes = path.starts_with(self.lanes_dir()) && path.exists();
        // The private folder outlives the lane. Before anything else, so a
        // failure leaves the lane as it was.
        if deletes {
            self.archive_private_dir(name, &path)?;
        }
        let repo = self.load_repo().await?;
        let ws_name = WorkspaceNameBuf::from(name);
        let mut tx = repo.start_transaction();
        tx.repo_mut()
            .remove_workspace(&ws_name)
            .await
            .ctx("removing lane workspace")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        // From the commit on, the lane is gone: a later error says so
        // (callers close the lane anyway, e.g. revoke its secrets).
        let removed = Error::after_commit::<Error>(name, "removed");
        let meta_err = Error::after_commit::<pons_core::meta::MetaError>(name, "removed");
        let repo = tx
            .commit(format!("pons: remove lane {name}"))
            .await
            .ctx("committing")
            .map_err(&removed)?;
        repo.loader()
            .workspace_store()
            .forget(&[&ws_name])
            .ctx("forgetting lane workspace")
            .map_err(&removed)?;
        // Best effort: a failure here only leaves stale git bookkeeping.
        let options = self.git_subprocess_options().map_err(&removed)?;
        let _ = git::unlink_worktree(repo.store(), options, &path);
        if deletes {
            std::fs::remove_dir_all(&path)
                .map_err(io_err(format!("deleting {}", path.display())))
                .map_err(&removed)?;
            crate::clean::empty_trash(&self.lanes_dir(), name);
        }
        self.forget_lane_cleaned(name);
        self.meta.delete_lane(name).map_err(&meta_err)?;
        // Releases the lane's lock, if its scope was exclusive.
        self.meta.delete_lane_scope(name).map_err(&meta_err)?;
        self.meta.clear_note(name).map_err(&meta_err)?;
        self.meta.queue_remove(name).map_err(&meta_err)?;
        self.meta.unlink_lane_issue(name).map_err(&meta_err)?;
        Ok(())
    }

    /// Move a lane (or the main checkout, when `lane` is None) onto the
    /// current trunk tip, carrying its unlanded work along. Conflicts are
    /// written into the working copy to resolve in place.
    pub async fn sync(&self, lane: Option<&str>) -> Result<SyncOutcome> {
        let _hold = lane.map(|name| self.hold_lane(name)).transpose()?;
        let adopted = self.adopt().await?;
        if lane.is_none()
            && let Some(pending) = adopted.pending
        {
            return Err(Error::Invalid(format!(
                "can't sync the main checkout: {pending}"
            )));
        }
        if self.syncs_with_remote() {
            let _ = self.fetch().await;
        }
        let (path, label) = match lane {
            Some(name) => (
                PathBuf::from(self.require_lane(name)?.path),
                name.to_owned(),
            ),
            None => (self.root.clone(), "main checkout".to_owned()),
        };
        self.snapshot_path(&path).await?;
        let mut ws = self.load_workspace(&path)?;
        let repo = ws
            .repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")?;
        let ws_name = ws.workspace_name().to_owned();
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::Invalid(format!("{label} has no working-copy commit")))?;
        let wc_commit = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading working-copy commit")?;
        let trunk = self.trunk_commit(&repo).await?;
        if wc_commit.parent_ids() == [trunk.id().clone()] {
            return Ok(SyncOutcome {
                target: label,
                moved: false,
                has_conflict: wc_commit.tree().has_conflict(),
                trunk_commit_id: trunk.id().hex(),
                union_merged: Vec::new(),
            });
        }
        let mut tx = repo.start_transaction();
        let rebased = rebase_commit(tx.repo_mut(), wc_commit.clone(), vec![trunk.id().clone()])
            .await
            .ctx("rebasing onto trunk")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        // Add-only files keep both sides instead of conflicting.
        let (rebased, union_merged) = self.union_rewrite(&mut tx, rebased, &trunk).await?;
        // Moving the files mustn't overwrite edits under frozen paths (L132)
        // that no snapshot recorded.
        crate::case_freeze::refuse_overwrite(
            repo.as_ref(),
            &path,
            &format!("sync {label}"),
            &wc_commit,
            &rebased.tree(),
        )
        .await?;
        git::reset_head(tx.repo_mut(), &ws_name, &path, (Some(&wc_commit), &rebased))
            .await
            .ctx("setting git HEAD")?;
        let repo = tx
            .commit(format!("pons: sync {label}"))
            .await
            .ctx("committing sync")?;
        if let Some(name) = lane {
            crate::lane_lock::before_lane_write(&self.root, name);
        }
        ws.check_out(repo.op_id().clone(), None, &rebased)
            .await
            .ctx("updating files")?;
        if let Some(name) = lane {
            self.reapply_scope_permissions(name).await;
        }
        Ok(SyncOutcome {
            target: label,
            moved: true,
            has_conflict: rebased.tree().has_conflict(),
            trunk_commit_id: trunk.id().hex(),
            union_merged,
        })
    }

    /// When each lane last landed (unix seconds), by lane name.
    pub fn lane_landed_times(&self) -> Result<std::collections::HashMap<String, i64>> {
        Ok(self.meta.last_landed_at()?)
    }

    /// Lanes as recorded, without touching their working copies.
    pub fn lane_records(&self) -> Result<Vec<Lane>> {
        Ok(self.meta.list_lanes()?)
    }

    /// What became of lane `name` and its change `change` (as in
    /// [`Lane::change_id`] before a landing or removal), from the repos
    /// themselves, whichever error a landing or removal ended with (L120).
    /// [`LaneFate::Open`] only when the lane is still there with that
    /// change and the change is on trunk neither in jj nor in git: a
    /// landing writes git's refs one by one before jj records it, so git's
    /// trunk may have it when jj's doesn't. An error means it can't be told.
    pub async fn lane_fate(&self, name: &str, change: &str) -> Result<LaneFate> {
        // Gone, or on to another change (the next one after a landing, or
        // a lane made again under the name): the change's lane closed.
        match self.meta.get_lane(name)? {
            Some(lane) if lane.change_id == change => {}
            _ => return Ok(LaneFate::Closed),
        }
        let repo = self.load_repo().await?;
        let Some(wc_id) = repo
            .view()
            .get_wc_commit_id(&WorkspaceNameBuf::from(name))
            .cloned()
        else {
            return Ok(LaneFate::Closed);
        };
        let wc = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        if wc.change_id().reverse_hex() != change {
            return Ok(LaneFate::Closed);
        }
        let trunk = self.trunk_name();
        let mut tips: Vec<String> = repo
            .view()
            .get_local_bookmark(RefName::new(&trunk))
            .adds()
            .flatten()
            .map(|id| id.hex())
            .collect();
        // `for-each-ref` succeeds with no output only when the branch isn't
        // there; any failure (unlike `rev-parse --verify`, whose exit 1 also
        // means "couldn't read it") is an error, so absence is never assumed.
        let git_trunk = pons_platform::git::command()
            .args(["for-each-ref", "--format=%(objectname)"])
            .arg(format!("refs/heads/{trunk}"))
            .current_dir(&self.root)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(io_err("running git"))?;
        let listed = String::from_utf8_lossy(&git_trunk.stdout).trim().to_owned();
        if git_trunk.status.code() != Some(0) || !git_trunk.stderr.is_empty() {
            return Err(Error::Backend {
                context: "reading git trunk",
                message: String::from_utf8_lossy(&git_trunk.stderr).trim().to_owned(),
            });
        }
        match listed.lines().collect::<Vec<_>>().as_slice() {
            // No such branch in git: not on git's trunk.
            [] => {}
            [id] if id.len() >= 40 && id.chars().all(|c| c.is_ascii_hexdigit()) => {
                tips.push((*id).to_owned())
            }
            _ => {
                return Err(Error::Backend {
                    context: "reading git trunk",
                    message: format!("unexpected answer: {listed}"),
                });
            }
        }
        // A landing's commit says which change it is (`with_trailers`).
        let trailer = format!("--grep=Pons-Change: {change}");
        for tip in tips {
            let found = crate::checks::git_output(
                &self.root,
                &[
                    "rev-list",
                    "-n",
                    "1",
                    "--fixed-strings",
                    &trailer,
                    &tip,
                    "--",
                ],
            )?;
            if !found.trim().is_empty() {
                return Ok(LaneFate::Closed);
            }
        }
        Ok(LaneFate::Open)
    }

    pub fn recent_landings(&self, limit: usize) -> Result<Vec<Landing>> {
        Ok(self.meta.recent_landings(limit)?)
    }

    // ---- internals ----

    /// How jj runs git: as Pons runs it ([`pons_platform::git`]).
    fn git_subprocess_options(&self) -> Result<GitSubprocessOptions> {
        let mut options = GitSubprocessOptions::from_settings(&self.settings.borrow())
            .ctx("reading git settings")?;
        let given: Vec<_> = options.environment.clone().into_iter().collect();
        options.environment.extend(pons_platform::git::env(&given));
        Ok(options)
    }

    /// Snapshot a lane, then return the repo and the lane's current commit.
    pub(crate) async fn lane_commit(
        &self,
        name: &str,
    ) -> Result<(Arc<ReadonlyRepo>, Commit, Lane)> {
        let lane = self.require_lane(name)?;
        self.snapshot_path(Path::new(&lane.path)).await?;
        let repo = self.load_repo().await?;
        let ws_name = WorkspaceNameBuf::from(name);
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::NoSuchLane(name.to_owned()))?;
        let commit = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        Ok((repo, commit, lane))
    }

    /// Hold lane `name`'s lock, shared, while changing it: waits while a
    /// cleanup checks it and moves its build output out (see `lane_lock`).
    pub(crate) fn hold_lane(&self, name: &str) -> Result<crate::LaneHold> {
        crate::lane_lock::hold_lane(&self.root, name)
    }

    /// Hold every lane's lock, shared, in name order: for a rewrite that
    /// can move any lane (adopting git's changes, rebasing trunk onto the
    /// remote), from its snapshots through its checkouts.
    pub(crate) fn hold_all_lanes(&self) -> Result<Vec<crate::LaneHold>> {
        let mut names: Vec<String> = self
            .meta
            .list_lanes()?
            .into_iter()
            .map(|l| l.name)
            .collect();
        names.sort();
        names.dedup();
        names.iter().map(|name| self.hold_lane(name)).collect()
    }

    pub(crate) fn require_lane(&self, name: &str) -> Result<Lane> {
        self.meta
            .get_lane(name)?
            .ok_or_else(|| Error::NoSuchLane(name.to_owned()))
    }

    fn base_ignores(&self) -> Result<Arc<GitIgnoreFile>> {
        // A lane's private folder is never part of its change, even before
        // its own `.gitignore` exists (an agent may create it by hand).
        let private = format!("/{}/\n", crate::clean::LANE_PRIVATE_DIR);
        GitIgnoreFile::empty()
            .chain(RepoPath::root(), Path::new(""), private.as_bytes())
            .ctx("ignoring the private folder")?
            .chain_with_file(
                RepoPath::root(),
                self.root.join(".git").join("info").join("exclude"),
            )
            .ctx("reading .git/info/exclude")
    }

    /// Fill an empty lane directory with copy-on-write clones of the main
    /// checkout (ignored files too, so builds start warm) plus its jj stat
    /// cache. Returns false, leaving the lane empty again, when the
    /// filesystem can't clone; the caller then does a normal checkout.
    fn clone_main_checkout(&self, lane: &Path, t: &mut crate::timing::Phases) -> bool {
        let config = self.config();
        let mut skip: Vec<&str> = vec![".git", ".jj", ".pons", crate::clean::LANE_PRIVATE_DIR];
        skip.extend(config.lane_clone_skip.iter().map(String::as_str));
        let lanes_dir = canonical(&self.lanes_dir());
        // Never clone a folder that contains the lanes themselves.
        let keep_out = |p: &Path| lanes_dir.starts_with(canonical(p));
        let state = |root: &Path| root.join(".jj").join("working_copy").join("tree_state");
        let cloned = crate::cow::clone_dir_contents(&self.root, lane, &skip, &keep_out);
        t.mark("clone");
        let result = cloned.and_then(|_| std::fs::copy(state(&self.root), state(lane)).map(|_| ()));
        match result {
            Ok(()) => {
                t.mark("tree_state copy");
                true
            }
            Err(_) => {
                let _ = crate::cow::clear_dir(lane, &[".git", ".jj"]);
                t.mark("clone refused");
                false
            }
        }
    }

    pub(crate) fn load_workspace(&self, path: &Path) -> Result<Workspace> {
        self.refresh_identity(false)?;
        let loader = DefaultWorkspaceLoaderFactory
            .create(path)
            .ctx("finding workspace")?;
        loader
            .load(
                &self.settings.borrow(),
                &default_backend_factories(),
                &default_working_copy_factories(),
            )
            .ctx("loading workspace")
    }

    pub(crate) async fn load_repo(&self) -> Result<Arc<ReadonlyRepo>> {
        let ws = self.load_workspace(&self.root)?;
        ws.repo_loader()
            .load_at_head(None)
            .await
            .ctx("loading repo")
    }

    pub(crate) async fn trunk_commit(&self, repo: &Arc<ReadonlyRepo>) -> Result<Commit> {
        let trunk_name = self.trunk_name();
        let target = repo.view().get_local_bookmark(RefName::new(&trunk_name));
        if !target.is_resolved() {
            return Err(Error::TrunkConflicted(trunk_name));
        }
        let id = match target.as_normal() {
            Some(id) => id.clone(),
            None => repo
                .view()
                .git_head(WorkspaceName::DEFAULT)
                .as_normal()
                .cloned()
                .ok_or_else(|| Error::NoTrunk(trunk_name.clone()))?,
        };
        repo.store()
            .get_commit_async(&id)
            .await
            .ctx("reading trunk")
    }

    pub(crate) async fn view_lane(&self, repo: &Arc<ReadonlyRepo>, lane: Lane) -> Result<LaneView> {
        let ws_name = WorkspaceNameBuf::from(lane.name.as_str());
        let wc_id = repo
            .view()
            .get_wc_commit_id(&ws_name)
            .cloned()
            .ok_or_else(|| Error::NoSuchLane(lane.name.clone()))?;
        let commit = repo
            .store()
            .get_commit_async(&wc_id)
            .await
            .ctx("reading lane change")?;
        let parents = parent_commits(repo, &commit).await?;
        let parent_tree = merge_commit_trees(repo.as_ref(), &parents)
            .await
            .ctx("merging parents")?;
        let tree = commit.tree();
        let mut files = Vec::new();
        let mut diff = parent_tree.diff(&tree, &EverythingMatcher);
        while let Some(entry) = diff.next().await {
            let values = entry.values.ctx("diffing lane")?;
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
        let scope = self.meta.get_lane_scope(&lane.name)?;
        let on_trunk_tip = match self.trunk_commit(repo).await {
            Ok(trunk) => commit.parent_ids() == [trunk.id().clone()],
            Err(_) => false,
        };
        let note = self.meta.get_note(&lane.name)?;
        let issue = self.lane_issue(&lane.name)?;
        // Frozen paths come from the lane's trunk, not from what's on disk.
        let lane_path = Path::new(&lane.path);
        let (frozen_paths, frozen_edits) = match crate::case_freeze::frozen(&parent_tree, lane_path)
            .await?
        {
            // An unreadable record isn't "no edits": status says so.
            Some(frozen) => (
                frozen.groups,
                crate::case_freeze::saved_edits(lane_path).unwrap_or_else(|e| vec![e.to_string()]),
            ),
            None => (Vec::new(), Vec::new()),
        };
        Ok(LaneView {
            lane: Lane {
                change_id: commit.change_id().reverse_hex(),
                ..lane
            },
            commit_id: commit.id().hex(),
            files,
            has_conflict: tree.has_conflict(),
            on_trunk_tip,
            scope,
            note,
            issue,
            frozen_paths,
            frozen_edits,
        })
    }
}

/// Find the root of the Pons repo containing `start` (the repo root, a
/// directory below it, or a lane) without opening it.
pub fn find_root(start: &Path) -> Result<PathBuf> {
    // Relative to some directory it would be a legal path.
    if pons_core::peers::refuse_remote_repo(start).is_err() {
        return Err(Error::NotARepo(start.to_owned()));
    }
    let start = dunce_canonicalize(start)?;
    for dir in start.ancestors() {
        if dir.join(PONS_DIR).join("config.toml").is_file() {
            return Ok(dir.to_owned());
        }
        let pointer = dir.join(".jj").join(LANE_ROOT_POINTER);
        if pointer.is_file() {
            let root = std::fs::read_to_string(&pointer)
                .map_err(io_err(format!("reading {}", pointer.display())))?;
            return Ok(PathBuf::from(root.trim()));
        }
    }
    Err(Error::NotARepo(start))
}

/// Whether the checkout at `path`, on `commit`, has frozen paths (L132).
async fn frozen_in(repo: &Arc<ReadonlyRepo>, commit: &Commit, path: &Path) -> Result<bool> {
    let parents = parent_commits(repo, commit).await?;
    let trunk_tree = merge_commit_trees(repo.as_ref(), &parents)
        .await
        .ctx("merging parents")?;
    Ok(crate::case_freeze::frozen(&trunk_tree, path)
        .await?
        .is_some())
}

pub(crate) async fn parent_commits(
    repo: &Arc<ReadonlyRepo>,
    commit: &Commit,
) -> Result<Vec<Commit>> {
    let mut parents = Vec::new();
    for id in commit.parent_ids() {
        parents.push(
            repo.store()
                .get_commit_async(id)
                .await
                .ctx("reading parent")?,
        );
    }
    Ok(parents)
}

pub(crate) fn import_options() -> GitImportOptions {
    GitImportOptions {
        abandon_unreachable_commits: true,
        record_synthetic_predecessors: false,
        remote_auto_track_bookmarks: Default::default(),
    }
}

/// Provenance goes into the git commit itself as trailers, so it survives
/// even if `.pons/` is lost while git is the source of truth.
fn with_trailers(
    description: &str,
    change_id: &str,
    lane: &str,
    provenance: &Provenance,
) -> String {
    let mut out = description.trim_end().to_owned();
    out.push_str("\n\n");
    out.push_str(&format!("Pons-Change: {change_id}\n"));
    out.push_str(&format!("Pons-Lane: {lane}\n"));
    out.push_str(&format!("Pons-Actor: {}\n", provenance.actor));
    if let Some(thread) = &provenance.thread {
        out.push_str(&format!("Pons-Thread: {thread}\n"));
    }
    out
}

/// The trunk is the branch git HEAD was on at init, else `main`.
fn detect_trunk(root: &Path, repo: &Arc<ReadonlyRepo>) -> String {
    let from_head = pons_platform::git::command()
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|name| !name.is_empty());
    if let Some(name) = from_head {
        return name;
    }
    for candidate in ["main", "master", "trunk"] {
        if repo
            .view()
            .get_local_bookmark(RefName::new(candidate))
            .is_present()
        {
            return candidate.to_owned();
        }
    }
    "main".to_owned()
}

fn canonical(path: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Keep `.jj/` out of git and out of snapshots (the jj CLI does the same).
fn ignore_jj_dir(workspace_root: &Path) -> Result<()> {
    let path = workspace_root.join(".jj").join(".gitignore");
    std::fs::write(&path, "/*\n").map_err(io_err(format!("writing {}", path.display())))
}

fn run_git(dir: &Path, args: &[&str]) -> Result<()> {
    let status = pons_platform::git::command()
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .status()
        .map_err(io_err("running git"))?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "`git {}` failed in {}",
            args.join(" "),
            dir.display()
        )))
    }
}

fn new_repo_id(root: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    root.hash(&mut hasher);
    SystemTime::now().hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The folder that holds a repo's lane working copies, by its config.
pub(crate) fn lanes_dir_of(config: &RepoConfig) -> PathBuf {
    match &config.lanes_dir {
        Some(dir) => PathBuf::from(dir),
        None => home_dir().join(".pons").join("lanes").join(&config.repo_id),
    }
}

fn home_dir() -> PathBuf {
    pons_platform::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn dunce_canonicalize(path: &Path) -> Result<PathBuf> {
    pons_platform::paths::canonicalize(path)
        .map_err(io_err(format!("resolving {}", path.display())))
}
