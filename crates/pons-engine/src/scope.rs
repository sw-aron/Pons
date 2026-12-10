//! Lane scopes, exclusive scopes (locks) and protected paths.
//!
//! - A lane's **scope** lists the paths it may change. Snapshots still record
//!   everything (nothing is ever lost); `review` lists out-of-scope files as
//!   a blocker and `land` refuses them with [`Error::OutOfScope`]. Tracked
//!   files outside the scope are also made read-only in the lane's working
//!   copy, and agents Pons starts are told (and, for Claude Code, permitted)
//!   to edit only inside it.
//! - An **exclusive** scope is a lock: it can't overlap another lane's
//!   exclusive scope. It's released when the lane is removed or its scope
//!   cleared; landing keeps it, since the lane continues.
//! - **Protected paths** (`[protect] paths` in trunk's `pons.toml`) can only
//!   land after a human approves exactly that version of the change (its
//!   tree on its parent, like check results), so any later edit needs a new
//!   approval.

use std::path::Path;
use std::sync::Arc;

use futures::StreamExt as _;
use jj_lib::commit::Commit;
use jj_lib::matchers::EverythingMatcher;
use jj_lib::object_id::ObjectId as _;
use jj_lib::repo::ReadonlyRepo;
use jj_lib::rewrite::merge_commit_trees;
use pons_core::project::ProjectConfig;
use pons_core::scope::{Approval, LaneScope};
use pons_core::{Actor, ActorKind};
use serde::{Deserialize, Serialize};

use crate::checks::{first_parent, git_output, tree_of};
use crate::error::{Context as _, Error, Result, io_err};
use crate::repo::{LaneView, PonsRepo, now, parent_commits};

/// Exactly what a lane's change is: its git tree, on its parent. Approvals
/// and waivers are for one version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneVersion {
    pub tree_id: String,
    pub parent_id: String,
}

/// What a lane's scope and trunk's protected paths say about its change.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaneRules {
    /// Changed files outside the lane's scope (blocks landing).
    #[serde(default)]
    pub out_of_scope: Vec<String>,
    /// Changed files under a protected path.
    #[serde(default)]
    pub protected_files: Vec<String>,
    /// A human's approval of exactly this version, if there is one.
    #[serde(default)]
    pub approval: Option<Approval>,
}

impl LaneRules {
    /// Why these rules block landing, in plain words.
    pub fn blockers(&self, lane: &str, scope: Option<&LaneScope>) -> Vec<String> {
        let mut out = Vec::new();
        if !self.out_of_scope.is_empty() {
            out.push(format!(
                "out of scope ({}): {}",
                scope.map(|s| s.globs.join(", ")).unwrap_or_default(),
                self.out_of_scope.join(", ")
            ));
        }
        if !self.protected_files.is_empty() && self.approval.is_none() {
            out.push(format!(
                "needs human approval: {}; a human runs `pons approve {lane}`",
                self.protected_files.join(", ")
            ));
        }
        out
    }
}

impl PonsRepo {
    /// Create a lane, optionally limited to a scope. An exclusive scope that
    /// overlaps another lane's is refused before anything is created.
    pub async fn lane_new_scoped(
        &self,
        name: &str,
        intent: &str,
        provenance: pons_core::Provenance,
        scope: Option<LaneScope>,
    ) -> Result<LaneView> {
        let Some(scope) = scope else {
            return self.lane_new(name, intent, provenance).await;
        };
        let mut t = crate::timing::Phases::new("lane new scoped");
        self.check_exclusive(name, &scope)?;
        t.mark("exclusive check");
        self.lane_new(name, intent, provenance).await?;
        t.mark("lane new");
        self.meta.set_lane_scope(name, &scope, now())?;
        self.apply_scope_permissions(name).await?;
        t.mark("scope permissions");
        let view = self.lane(name).await;
        t.mark("view");
        view
    }

    /// Show or change a lane's scope. `set` replaces the globs, `clear`
    /// removes the scope (and its lock), `exclusive` switches between a lock
    /// and a shared scope. With none of them, just returns the lane.
    pub async fn lane_set_scope(
        &self,
        name: &str,
        set: Option<Vec<String>>,
        clear: bool,
        exclusive: Option<bool>,
    ) -> Result<LaneView> {
        self.require_lane(name)?;
        let current = self.meta.get_lane_scope(name)?;
        let next = match (clear, set, exclusive) {
            (true, Some(_), _) | (true, _, Some(_)) => {
                return Err(Error::Invalid(
                    "--clear can't be combined with --set, --exclusive or --shared".into(),
                ));
            }
            (true, None, None) => None,
            (false, Some(globs), exclusive) => {
                let exclusive =
                    exclusive.unwrap_or_else(|| current.as_ref().is_some_and(|c| c.exclusive));
                Some(LaneScope::new(&globs, exclusive).map_err(|e| Error::Invalid(e.0))?)
            }
            (false, None, Some(exclusive)) => match &current {
                Some(c) => Some(LaneScope {
                    exclusive,
                    ..c.clone()
                }),
                None => {
                    return Err(Error::Invalid(format!(
                        "lane {name:?} has no scope; give it one with --set <glob>"
                    )));
                }
            },
            (false, None, None) => current.clone(),
        };
        if next != current {
            match &next {
                Some(scope) => {
                    self.check_exclusive(name, scope)?;
                    self.meta.set_lane_scope(name, scope, now())?;
                }
                None => self.meta.delete_lane_scope(name)?,
            }
            self.apply_scope_permissions(name).await?;
        }
        self.lane(name).await
    }

    /// Refuse an exclusive scope that overlaps another lane's exclusive scope.
    fn check_exclusive(&self, name: &str, scope: &LaneScope) -> Result<()> {
        if !scope.exclusive {
            return Ok(());
        }
        for (other, theirs) in self.meta.list_lane_scopes()? {
            if other == name || !theirs.exclusive || self.meta.get_lane(&other)?.is_none() {
                continue;
            }
            if let Some((ours, theirs)) = scope.overlap(&theirs) {
                return Err(Error::ScopeLocked {
                    other,
                    ours,
                    theirs,
                });
            }
        }
        Ok(())
    }

    /// Make tracked files outside the lane's scope read-only in its working
    /// copy, and give every other tracked file its owner write bit back.
    /// Directories are left alone, so new files can still be created in
    /// scope. jj replaces files rather than writing into them, so syncing
    /// and landing still work; they call this again afterwards.
    pub(crate) async fn apply_scope_permissions(&self, name: &str) -> Result<()> {
        let lane = self.require_lane(name)?;
        let scope = self.meta.get_lane_scope(name)?;
        let (_, commit, _) = self.lane_commit(name).await?;
        let listing = git_output(
            &self.root,
            &["ls-tree", "-r", "-z", "--name-only", &commit.id().hex()],
        )?;
        let dir = Path::new(&lane.path);
        for file in listing.split('\0').filter(|p| !p.is_empty()) {
            let read_only = scope.as_ref().is_some_and(|s| !s.allows(file));
            set_writable(&dir.join(file), !read_only)?;
        }
        Ok(())
    }

    /// The same, for callers that must not fail because of it (after a
    /// landing or sync has already happened).
    pub(crate) async fn reapply_scope_permissions(&self, name: &str) {
        if matches!(self.meta.get_lane_scope(name), Ok(Some(_))) {
            let _ = self.apply_scope_permissions(name).await;
        }
    }

    /// Scope and protected-path findings for a lane's change, given its
    /// changed files and trunk's project config.
    pub(crate) fn lane_rules(
        &self,
        lane: &str,
        files: &[String],
        project: &ProjectConfig,
        commit: &Commit,
    ) -> Result<LaneRules> {
        let out_of_scope = match self.meta.get_lane_scope(lane)? {
            Some(scope) => files.iter().filter(|f| !scope.allows(f)).cloned().collect(),
            None => Vec::new(),
        };
        let protected_files = project.protect.protected(files.iter().map(String::as_str));
        let approval = if protected_files.is_empty() {
            None
        } else {
            self.approval_for_commit(commit)?
        };
        Ok(LaneRules {
            out_of_scope,
            protected_files,
            approval,
        })
    }

    /// Refuse to land out-of-scope or unapproved protected changes.
    pub(crate) async fn enforce_lane_rules(
        &self,
        lane: &str,
        repo: &Arc<ReadonlyRepo>,
        commit: &Commit,
        project: &ProjectConfig,
    ) -> Result<()> {
        let files = changed_paths(repo, commit).await?;
        let rules = self.lane_rules(lane, &files, project, commit)?;
        if !rules.out_of_scope.is_empty() {
            let scope = self
                .meta
                .get_lane_scope(lane)?
                .map(|s| s.globs)
                .unwrap_or_default();
            return Err(Error::OutOfScope {
                lane: lane.to_owned(),
                files: rules.out_of_scope,
                scope,
            });
        }
        if !rules.protected_files.is_empty() && rules.approval.is_none() {
            return Err(Error::ApprovalRequired {
                lane: lane.to_owned(),
                files: rules.protected_files,
            });
        }
        Ok(())
    }

    /// Record a human's approval of a lane's current change. Agents can't
    /// approve. The approval covers exactly this version (tree on parent).
    pub async fn approve(&self, lane_name: &str, actor: Actor) -> Result<Approval> {
        self.approve_version(lane_name, actor, None).await
    }

    /// [`PonsRepo::approve`], refused if the lane isn't at `version` (what
    /// the person was shown) any more.
    pub async fn approve_version(
        &self,
        lane_name: &str,
        actor: Actor,
        version: Option<&LaneVersion>,
    ) -> Result<Approval> {
        if actor.kind != ActorKind::Human {
            return Err(Error::HumanRequired(format!(
                "{actor} is an agent; protected paths need a person's approval"
            )));
        }
        let (repo, commit, _) = self.lane_commit(lane_name).await?;
        self.check_version(lane_name, &commit, version)?;
        if commit.tree().has_conflict() {
            return Err(Error::Invalid(format!(
                "lane {lane_name:?} has conflicts; resolve them before approving"
            )));
        }
        let files = changed_paths(&repo, &commit).await?;
        if files.is_empty() {
            return Err(Error::NothingToLand {
                lane: lane_name.to_owned(),
            });
        }
        let trunk = self.trunk_commit(&repo).await?;
        let project = self.project_config_at(&trunk.id().hex())?;
        let commit_id = commit.id().hex();
        let LaneVersion { tree_id, parent_id } = self.version_of(&commit)?;
        let approval = Approval {
            lane: lane_name.to_owned(),
            change_id: commit.change_id().reverse_hex(),
            tree_id,
            parent_id,
            commit_id,
            actor,
            files: project.protect.protected(files.iter().map(String::as_str)),
            created_at: now(),
        };
        self.meta.insert_approval(&approval)?;
        Ok(approval)
    }

    fn approval_for_commit(&self, commit: &Commit) -> Result<Option<Approval>> {
        let version = self.version_of(commit)?;
        Ok(self
            .meta
            .approval_for(&version.tree_id, &version.parent_id)?)
    }

    pub(crate) fn version_of(&self, commit: &Commit) -> Result<LaneVersion> {
        Ok(LaneVersion {
            tree_id: tree_of(&self.root, &commit.id().hex())?,
            parent_id: first_parent(commit)?,
        })
    }

    /// Refuse a lane change other than `version`, when given.
    pub(crate) fn check_version(
        &self,
        lane: &str,
        commit: &Commit,
        version: Option<&LaneVersion>,
    ) -> Result<()> {
        match version {
            Some(v) if *v != self.version_of(commit)? => Err(Error::LaneChanged {
                lane: lane.to_owned(),
            }),
            _ => Ok(()),
        }
    }

    /// A lane's scope, if it has one.
    pub fn lane_scope(&self, lane: &str) -> Result<Option<LaneScope>> {
        Ok(self.meta.get_lane_scope(lane)?)
    }
}

/// Paths a commit changes relative to its parents.
async fn changed_paths(repo: &Arc<ReadonlyRepo>, commit: &Commit) -> Result<Vec<String>> {
    let parents = parent_commits(repo, commit).await?;
    let parent_tree = merge_commit_trees(repo.as_ref(), &parents)
        .await
        .ctx("merging parents")?;
    let tree = commit.tree();
    let mut diff = parent_tree.diff(&tree, &EverythingMatcher);
    let mut files = Vec::new();
    while let Some(entry) = diff.next().await {
        entry.values.ctx("diffing change")?;
        files.push(entry.path.as_internal_file_string().to_owned());
    }
    Ok(files)
}

/// Clear every write bit, or give the owner write access back. Symlinks and
/// missing files are skipped.
fn set_writable(path: &Path, writable: bool) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !meta.is_file() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode();
        let next = if writable {
            mode | 0o200
        } else {
            mode & !0o222
        };
        if next != mode {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(next)).map_err(
                io_err(format!("changing permissions of {}", path.display())),
            )?;
        }
    }
    #[cfg(not(unix))]
    {
        let mut perms = meta.permissions();
        if perms.readonly() == writable {
            perms.set_readonly(!writable);
            std::fs::set_permissions(path, perms).map_err(io_err(format!(
                "changing permissions of {}",
                path.display()
            )))?;
        }
    }
    Ok(())
}
