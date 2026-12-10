//! Deleting build output from finished lanes, and each lane's private folder.
//!
//! Lanes start as copy-on-write clones of the main checkout, ignored build
//! output included, and builds in them grow on their own. Once a lane is
//! finished (landed, nothing unlanded left, no agent running or queued; the
//! caller checks the agents), its build output can go: what the repo's
//! `lane_clean` rules name inside build folders (`target/debug`, never
//! `target/` itself, so notes someone keeps there survive), where git
//! ignores it and tracks nothing.
//!
//! The boundary, all of it fail-closed:
//!
//! - The lane root is checked first ([`LaneRoot`]): a real folder (not a
//!   link), directly in the repo's lanes folder once links are resolved, the
//!   owner's, and neither the main checkout nor holding it. Everything after
//!   uses that resolved path and its identity.
//! - The walk never follows a symlink, never looks into `.git`, `.jj`,
//!   `.pons` or the private folder at any depth, and never into a nested
//!   repository (a folder with its own `.git`): the lane's git index says
//!   nothing about another repository's files. Those names are matched
//!   however a file system may spell them ([`protected`]).
//! - A candidate's whole tree is inspected: one holding any of those names,
//!   or crossing into another file system (a mount), is left alone. The
//!   caller checks again right before the move, under the lane's lock
//!   ([`recheck`]).
//! - Each candidate is moved out of the lane into a trash folder next to it
//!   with one rename relative to folders held open from `/`
//!   ([`pons_platform::fs::Dir`]), checking that the lane root and the entry
//!   are still what was planned and no folder on the way is a link. A rename
//!   that fails leaves the entry where it is, and the result says so;
//!   nothing is ever deleted in place.
//! - The trash is deleted through the same held folders, the trash folder
//!   reached through the lanes folder (the owner's real folders):
//!   [`pons_platform::fs::Dir::remove`] never follows a link, never leaves
//!   the file system, and leaves any folder holding a protected name as it
//!   is, which the result reports.
//!
//! An interrupted delete leaves only trash, which the next cleanup empties.
//! Windows has no `openat`, so cleanup isn't supported there yet: every
//! lane is left, saying so.
//!
//! The private folder ([`LANE_PRIVATE_DIR`]) is ignored by both jj (a base
//! ignore) and git (its own `.gitignore`), is never cleaned, and moves to
//! `~/.pons/private/<repo id>/` when the lane is removed, links in it kept as
//! links.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use jj_lib::object_id::ObjectId as _;
use jj_lib::ref_name::WorkspaceNameBuf;
use jj_lib::repo::Repo as _;
use pons_core::LaneStatus;
pub use pons_core::config::LANE_PRIVATE_DIR;
use pons_platform::fs::{Dir, FileId};
use serde::{Deserialize, Serialize};

use crate::error::{Context, Error, Result, io_err};
use crate::repo::{PonsRepo, now, parent_commits};

/// Where taken-out build output waits to be deleted: in the lanes folder
/// (lane names can't start with a dot, so it's never a lane).
pub(crate) const TRASH_DIR: &str = ".pons-trash";

/// Names the walk never looks into or takes, at any depth. A candidate
/// holding one anywhere is left alone (`.git` as a file is a submodule or
/// worktree).
const NEVER: &[&str] = &[".git", ".jj", ".pons", LANE_PRIVATE_DIR];

/// Why a lane is left on Windows.
const UNSUPPORTED: &str = "cleaning build output isn't supported on Windows yet";

/// What `.gitignore` in the private folder says.
const PRIVATE_GITIGNORE: &str =
    "# Pons: this lane's private notes. Never committed, never cleaned.\n*\n";

/// One folder (or file) of build output in a lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanItem {
    /// Relative to the lane, `/`-separated.
    pub path: String,
    /// Total size of the files in it (shared copy-on-write blocks are only
    /// freed once no other lane uses them).
    pub bytes: u64,
    /// What it was when planned; it's only moved if it still is.
    #[serde(skip)]
    pub(crate) id: Option<FileId>,
    /// Its name in the lane's trash folder, once [`take_out`] moved it.
    #[serde(skip)]
    pub(crate) trash: Option<String>,
}

/// Something cleanup left where it was, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanLeft {
    /// Relative to the lane (or the trash folder), `/`-separated.
    pub path: String,
    pub reason: String,
}

/// What [`plan`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanPlan {
    pub items: Vec<CleanItem>,
    /// Matched a rule but must stay (a protected folder or nested
    /// repository inside, another file system, unreadable).
    pub left: Vec<CleanLeft>,
}

/// What [`take_out`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TakeOut {
    /// Moved out of the lane; [`delete_taken`] deletes them.
    pub taken: Vec<CleanItem>,
    /// Still in the lane.
    pub left: Vec<CleanLeft>,
}

/// Whether a lane may have its build output deleted, as far as the engine
/// can tell (agents are the caller's to check).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaneCleanState {
    pub lane: String,
    pub path: PathBuf,
    /// The lane's current change.
    pub change_id: String,
    /// The lane's last change landed and it hasn't started another.
    pub landed: bool,
    /// Why it must be left alone, if it must.
    pub blocker: Option<String>,
}

/// A lane folder that passed the checks in [`PonsRepo::lane_root`]: its
/// resolved path, what it is, and where its trash goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneRoot {
    path: PathBuf,
    id: FileId,
    pub(crate) lanes: PathBuf,
    pub(crate) lanes_id: FileId,
    pub(crate) name: String,
}

impl LaneRoot {
    /// The lane folder, links resolved.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the folder at its path is still the one that was checked.
    pub fn unchanged(&self) -> bool {
        pons_platform::fs::id(&self.path).is_ok_and(|id| id == self.id)
            && pons_platform::paths::canonicalize(&self.path).is_ok_and(|p| p == self.path)
    }
}

impl PonsRepo {
    /// Check a lane's folder before anything in it is deleted: a real
    /// folder (not a link), directly in this repo's lanes folder with links
    /// resolved, the owner's, and neither the main checkout nor holding it.
    /// The error says why it must be left alone.
    pub fn lane_root(&self, name: &str) -> std::result::Result<LaneRoot, String> {
        let lane = self.require_lane(name).map_err(|e| e.to_string())?;
        verify_root(self.root(), &self.lanes_dir(), Path::new(&lane.path))
    }

    /// Snapshot a lane and say whether its build output may go: never with
    /// unlanded work, conflicts, a change on commits that aren't on trunk,
    /// or a folder that fails [`PonsRepo::lane_root`].
    pub async fn lane_clean_state(&self, name: &str) -> Result<LaneCleanState> {
        self.clean_state(name, true).await
    }

    /// [`PonsRepo::lane_clean_state`] for a cleanup that holds the lane's
    /// lock alone ([`crate::reserve_lane`]), so its snapshot doesn't wait
    /// for that lock.
    pub async fn lane_clean_state_held(
        &self,
        name: &str,
        reserved: &crate::LaneHold,
    ) -> Result<LaneCleanState> {
        self.clean_state(name, !reserved.is_held()).await
    }

    async fn clean_state(&self, name: &str, lock: bool) -> Result<LaneCleanState> {
        let lane = self.require_lane(name)?;
        let path = PathBuf::from(&lane.path);
        let mut state = LaneCleanState {
            lane: name.to_owned(),
            path: path.clone(),
            change_id: lane.change_id.clone(),
            landed: lane.status == LaneStatus::Landed,
            blocker: None,
        };
        if !path.is_dir() {
            state.blocker = Some("its folder is missing".into());
            return Ok(state);
        }
        if let Err(why) = verify_root(self.root(), &self.lanes_dir(), &path) {
            state.blocker = Some(why);
            return Ok(state);
        }
        if lock {
            self.snapshot_path(&path).await?;
        } else {
            self.snapshot_path_held(&path).await?;
        }
        let repo = self.load_repo().await?;
        let view = self.view_lane(&repo, lane).await?;
        state.change_id = view.lane.change_id.clone();
        if view.has_conflict {
            state.blocker = Some("it has conflicts".into());
        } else if !view.files.is_empty() {
            state.blocker = Some(format!(
                "it has unlanded work ({} file{})",
                view.files.len(),
                if view.files.len() == 1 { "" } else { "s" }
            ));
        } else if !view.on_trunk_tip {
            // An empty change on top of commits that never landed still
            // carries unlanded work.
            let ws = WorkspaceNameBuf::from(name);
            let wc_id = repo
                .view()
                .get_wc_commit_id(&ws)
                .cloned()
                .ok_or_else(|| Error::NoSuchLane(name.to_owned()))?;
            let commit = repo
                .store()
                .get_commit_async(&wc_id)
                .await
                .ctx("reading lane change")?;
            let trunk = self.trunk_commit(&repo).await?.id().hex();
            for parent in parent_commits(&repo, &commit).await? {
                if !crate::bridge::is_ancestor(self.root(), &parent.id().hex(), &trunk) {
                    state.blocker = Some("it has commits that aren't on trunk".into());
                    break;
                }
            }
        }
        Ok(state)
    }

    /// Turn automatic cleanup on or off and/or set the build output list
    /// (`reset`: back to the default list). Returns the resulting config.
    pub fn set_lane_cleanup(
        &self,
        auto: Option<bool>,
        paths: Option<Vec<String>>,
        reset: bool,
    ) -> Result<pons_core::config::RepoConfig> {
        let paths = paths.map(|list| {
            list.into_iter()
                .map(|p| p.trim().trim_matches('/').to_owned())
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
        });
        if let Some(problem) = paths.iter().flatten().find_map(|p| rule_problem(p)) {
            return Err(Error::Invalid(problem));
        }
        self.update_config(|c| {
            if let Some(auto) = auto {
                c.lane_clean_auto = auto;
            }
            if reset {
                c.lane_clean = None;
            }
            if let Some(paths) = paths {
                c.lane_clean = Some(paths);
            }
        })?;
        Ok(self.config())
    }

    /// The change a lane's build output was last cleaned at, if any.
    pub fn lane_cleaned_at(&self, lane: &str) -> Option<String> {
        std::fs::read_to_string(self.cleaned_marker(lane))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    /// Remember that a lane was cleaned at `change_id`, so the daemon's
    /// sweep doesn't walk it again until it moves on.
    pub fn record_lane_cleaned(&self, lane: &str, change_id: &str) -> Result<()> {
        let marker = self.cleaned_marker(lane);
        if let Some(dir) = marker.parent() {
            std::fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
        }
        std::fs::write(&marker, change_id)
            .map_err(io_err(format!("recording that lane {lane} was cleaned")))
    }

    pub(crate) fn forget_lane_cleaned(&self, lane: &str) {
        let _ = std::fs::remove_file(self.cleaned_marker(lane));
    }

    fn cleaned_marker(&self, lane: &str) -> PathBuf {
        self.root().join(".pons").join("cleaned").join(lane)
    }

    /// Where a removed lane's private folder goes.
    pub fn private_archive_dir(&self) -> PathBuf {
        pons_core::registry::pons_home()
            .join("private")
            .join(&self.config().repo_id)
    }

    /// Move a lane's private folder to the repo's archive, before the lane
    /// is deleted. Nothing to keep (no folder, or only its `.gitignore`):
    /// `Ok(None)`. Anything that can't be archived faithfully (an unreadable
    /// entry, a link that can't be recreated) is an error, and the lane
    /// stays.
    pub(crate) fn archive_private_dir(
        &self,
        lane: &str,
        lane_path: &Path,
    ) -> Result<Option<PathBuf>> {
        let from = lane_path.join(LANE_PRIVATE_DIR);
        let meta = match std::fs::symlink_metadata(&from) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(format!("reading {}", from.display()))(e)),
        };
        if meta.is_dir() {
            let mut has_notes = false;
            for entry in
                std::fs::read_dir(&from).map_err(io_err(format!("reading {}", from.display())))?
            {
                let entry = entry.map_err(io_err(format!("reading {}", from.display())))?;
                has_notes |= entry.file_name() != ".gitignore";
            }
            if !has_notes {
                return Ok(None);
            }
        }
        let archive = self.private_archive_dir();
        std::fs::create_dir_all(&archive)
            .map_err(io_err(format!("creating {}", archive.display())))?;
        let stamp = now();
        let mut to = archive.join(format!("{lane}-{stamp}"));
        let mut n = 1;
        while std::fs::symlink_metadata(&to).is_ok() {
            n += 1;
            to = archive.join(format!("{lane}-{stamp}-{n}"));
        }
        if std::fs::rename(&from, &to).is_err() {
            // Another volume: copy, then the lane's deletion removes the original.
            copy_entry(&from, &to).map_err(io_err(format!(
                "archiving {} to {}",
                from.display(),
                to.display()
            )))?;
        }
        Ok(Some(to))
    }
}

/// [`PonsRepo::lane_root`]'s checks, for `lane` registered at `path`.
fn verify_root(
    repo_root: &Path,
    lanes_dir: &Path,
    path: &Path,
) -> std::result::Result<LaneRoot, String> {
    if cfg!(windows) {
        return Err(UNSUPPORTED.into());
    }
    let gone = |e: std::io::Error| format!("its folder can't be checked ({e})");
    if !path.is_absolute() {
        return Err("its folder isn't an absolute path".into());
    }
    let meta = std::fs::symlink_metadata(path).map_err(gone)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("its folder is a link, not a folder".into());
    }
    let resolved = pons_platform::paths::canonicalize(path).map_err(gone)?;
    let lanes = pons_platform::paths::canonicalize(lanes_dir)
        .map_err(|e| format!("the lanes folder can't be checked ({e})"))?;
    let name = resolved
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|n| !n.starts_with('.'))
        .map(str::to_owned);
    let Some(name) = name.filter(|_| resolved.parent() == Some(lanes.as_path())) else {
        return Err("its folder isn't in the repo's lanes folder".into());
    };
    if path.file_name().and_then(OsStr::to_str) != Some(name.as_str()) {
        return Err("its folder isn't in the repo's lanes folder".into());
    }
    let main = pons_platform::paths::canonicalize(repo_root).unwrap_or_else(|_| repo_root.into());
    if resolved == main || main.starts_with(&resolved) {
        return Err("it is the main checkout".into());
    }
    if !pons_platform::fs::is_mine(&resolved).map_err(gone)? {
        return Err("its folder belongs to someone else".into());
    }
    let id = pons_platform::fs::id(&resolved).map_err(gone)?;
    let lanes_id = pons_platform::fs::id(&lanes)
        .map_err(|e| format!("the lanes folder can't be checked ({e})"))?;
    Ok(LaneRoot {
        path: resolved,
        id,
        lanes,
        lanes_id,
        name,
    })
}

/// Create a lane's private folder with the `.gitignore` that keeps git
/// from seeing it (jj ignores it through the base ignores either way).
pub fn ensure_private_dir(lane: &Path) -> std::io::Result<()> {
    let dir = lane.join(LANE_PRIVATE_DIR);
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        return Ok(()); // something else has the name; leave it be
    }
    std::fs::create_dir_all(&dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(ignore, PRIVATE_GITIGNORE)?;
    }
    Ok(())
}

/// One build output rule: `<folder>/<entry>`, e.g. `target/debug`,
/// `target/*-*/release` or `node_modules/*[package.json]`. The folder name
/// matches at any depth; the entry (one or more segments, `*` and `?`
/// within a segment) is what the tool itself creates inside it. A final
/// `[name]` keeps only folders that contain `name`. A rule always names
/// something inside a folder, never the folder itself, so whatever else
/// someone keeps in `target/` stays.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    folder: String,
    entry: Vec<String>,
    marker: Option<String>,
}

impl Rule {
    fn parse(text: &str) -> std::result::Result<Rule, String> {
        let text = text.trim();
        let mut parts: Vec<String> = text.split('/').map(str::to_owned).collect();
        if parts.len() < 2 {
            return Err(format!(
                "{text:?}: name what the tool creates inside a folder (e.g. target/debug), never a whole folder"
            ));
        }
        let mut marker = None;
        let last = parts.last_mut().expect("two parts");
        if let Some(open) = last.find('[')
            && last.ends_with(']')
        {
            let name = last[open + 1..last.len() - 1].to_owned();
            if name.is_empty() || name.contains(['/', '*', '?']) || name == "." || name == ".." {
                return Err(format!("{text:?}: [..] takes a plain file name"));
            }
            marker = Some(name);
            last.truncate(open);
        }
        for part in &parts {
            if part.is_empty()
                || part == "."
                || part == ".."
                || part.contains("**")
                || part.contains(['[', ']'])
            {
                return Err(format!(
                    "{text:?}: segments are names with * or ?, no empty, `.`, `..` or `**`"
                ));
            }
        }
        if parts[0].chars().all(|c| c == '*' || c == '?') {
            return Err(format!("{text:?}: the folder needs a name (e.g. target)"));
        }
        let folder = parts.remove(0);
        Ok(Rule {
            folder,
            entry: parts,
            marker,
        })
    }
}

/// Why a build output rule is refused, if it is.
pub(crate) fn rule_problem(text: &str) -> Option<String> {
    Rule::parse(text).err()
}

/// The build output in a checked lane: what `patterns` (see [`Rule`])
/// name inside matching folders, kept only where git ignores it and tracks
/// nothing in it and its whole tree passes [`inspect`], with sizes. Symlinks
/// are neither followed nor matched; rules that don't parse are skipped, so a
/// whole folder is never a candidate.
pub fn plan(root: &LaneRoot, patterns: &[String]) -> CleanPlan {
    let rules: Vec<Rule> = patterns
        .iter()
        .filter_map(|p| Rule::parse(p).ok())
        .collect();
    if rules.is_empty() {
        return CleanPlan::default();
    }
    let lane = root.path();
    let mut found = Vec::new();
    walk(lane, lane, &rules, &mut found);
    let mut out = CleanPlan::default();
    for (rel, reason) in git_filter(lane, &found) {
        let path = lane.join(&rel);
        if let Some(reason) = reason {
            out.left.push(CleanLeft { path: rel, reason });
            continue;
        }
        match inspect(&path, root.id.device) {
            Ok(bytes) => out.items.push(CleanItem {
                id: pons_platform::fs::id(&path).ok(),
                path: rel,
                bytes,
                trash: None,
            }),
            Err(reason) => out.left.push(CleanLeft { path: rel, reason }),
        }
    }
    out
}

/// Right before taking them out (under the lane's lock): the planned items
/// that are still what was planned, still ignored and untracked, and whose
/// whole tree still passes [`inspect`] (with their sizes now); the rest
/// are left where they are, with why.
pub fn recheck(root: &LaneRoot, items: &[CleanItem]) -> (Vec<CleanItem>, Vec<CleanLeft>) {
    let mut left = Vec::new();
    if !root.unchanged() {
        let left = items
            .iter()
            .map(|i| CleanLeft {
                path: i.path.clone(),
                reason: "the lane folder changed since it was checked".into(),
            })
            .collect();
        return (Vec::new(), left);
    }
    let same: Vec<&CleanItem> = items
        .iter()
        .filter(|item| {
            let now = pons_platform::fs::id(&root.path.join(&item.path)).ok();
            let same = item.id.is_some() && now == item.id;
            if !same {
                left.push(CleanLeft {
                    path: item.path.clone(),
                    reason: "it changed since it was planned".into(),
                });
            }
            same
        })
        .collect();
    let paths: Vec<String> = same.iter().map(|i| i.path.clone()).collect();
    let verdicts: std::collections::HashMap<String, Option<String>> =
        git_filter(root.path(), &paths).into_iter().collect();
    let mut ok = Vec::new();
    for item in same {
        match verdicts.get(&item.path) {
            // Something protected may have turned up inside since planning.
            Some(None) => match inspect(&root.path.join(&item.path), root.id.device) {
                Ok(bytes) => ok.push(CleanItem {
                    bytes,
                    ..item.clone()
                }),
                Err(reason) => left.push(CleanLeft {
                    path: item.path.clone(),
                    reason,
                }),
            },
            Some(Some(reason)) => left.push(CleanLeft {
                path: item.path.clone(),
                reason: reason.clone(),
            }),
            None => left.push(CleanLeft {
                path: item.path.clone(),
                reason: "git couldn't say".into(),
            }),
        }
    }
    (ok, left)
}

/// A name the walk, [`inspect`] and deleting never go into or take: one of
/// [`NEVER`], however it's spelled. File systems that don't tell names
/// apart by case (APFS, NTFS) give a repository's `.git` or the private
/// folder other spellings too, and APFS folds case the Unicode way (`ſ` is
/// `s`), so names are compared with Unicode case folding, which covers
/// ASCII case, and without the characters HFS+ ignores in names (the list
/// git checks for `.git`). Matching too much only keeps an entry.
pub(crate) fn protected(name: &OsStr) -> bool {
    let folded = fold(name);
    NEVER
        .iter()
        .any(|n| folded.as_deref() == Some(*n) || ascii_eq(name, n))
}

/// A folder's entry that makes it a repository of its own (or a worktree,
/// or a submodule): `.git`, however it's spelled.
fn repo_marker(name: &OsStr) -> bool {
    fold(name).as_deref() == Some(".git") || ascii_eq(name, ".git")
}

/// `name` case-folded without what HFS+ ignores; `None` when it isn't
/// Unicode (compared byte for byte, ASCII case aside, instead).
fn fold(name: &OsStr) -> Option<String> {
    let name = name.to_str()?;
    Some(
        name.chars()
            .filter(|c| !hfs_ignored(*c))
            .flat_map(char::to_uppercase)
            .flat_map(char::to_lowercase)
            .collect(),
    )
}

/// Characters HFS+ leaves out when it compares names (the list git checks
/// for `.git`).
fn hfs_ignored(c: char) -> bool {
    matches!(
        c,
        '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
    )
}

fn ascii_eq(name: &OsStr, reserved: &str) -> bool {
    name.as_encoded_bytes()
        .eq_ignore_ascii_case(reserved.as_bytes())
}

/// The entries of a folder, unless it's a repository of its own (one of
/// them is a `.git`) or can't be read.
fn entries_unless_repo(dir: &Path) -> Option<Vec<std::fs::DirEntry>> {
    let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir).ok()?.flatten().collect();
    (!entries.iter().any(|e| repo_marker(&e.file_name()))).then_some(entries)
}

/// Look for rule folders; a matching folder is searched with [`inside`]
/// and not walked further. Never into protected folders or nested
/// repositories, at any depth.
fn walk(lane: &Path, dir: &Path, rules: &[Rule], found: &mut Vec<String>) {
    // The lane itself has a `.git` (it's a worktree); any folder below with
    // one is another repository.
    let entries = if dir == lane {
        std::fs::read_dir(dir).ok().map(|e| e.flatten().collect())
    } else {
        entries_unless_repo(dir)
    };
    let Some(entries) = entries else {
        return;
    };
    for entry in entries {
        // `file_type` doesn't follow symlinks.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        // Names that aren't Unicode can't be told to git faithfully.
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let path = entry.path();
        if protected(&file_name) {
            continue;
        }
        let here: Vec<&Rule> = rules
            .iter()
            .filter(|r| crate::secrets::glob_match(&r.folder, name))
            .collect();
        if here.is_empty() {
            walk(lane, &path, rules, found);
        } else {
            inside(lane, &path, &here, 0, found);
        }
    }
}

/// Entries of a rule folder that match segment `depth` of a rule's entry:
/// a full match is a candidate, a partial one is looked into.
fn inside(lane: &Path, dir: &Path, rules: &[&Rule], depth: usize, found: &mut Vec<String>) {
    let Some(entries) = entries_unless_repo(dir) else {
        return;
    };
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if protected(&file_name) {
            continue;
        }
        let path = entry.path();
        let here: Vec<&Rule> = rules
            .iter()
            .copied()
            .filter(|r| r.entry.len() > depth && crate::secrets::glob_match(&r.entry[depth], name))
            .collect();
        let whole = here.iter().any(|r| {
            r.entry.len() == depth + 1
                && r.marker.as_ref().is_none_or(|m| {
                    kind.is_dir() && std::fs::symlink_metadata(path.join(m)).is_ok()
                })
        });
        if whole {
            if let Some(rel) = rel_of(lane, &path) {
                found.push(rel);
            }
            continue;
        }
        let deeper: Vec<&Rule> = here
            .into_iter()
            .filter(|r| r.entry.len() > depth + 1)
            .collect();
        if kind.is_dir() && !deeper.is_empty() {
            inside(lane, &path, &deeper, depth + 1, found);
        }
    }
}

fn rel_of(lane: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(lane).ok()?;
    rel.to_str()?;
    Some(pons_platform::paths::to_slash(rel))
}

/// Walk a candidate's whole tree without following links: its total size,
/// or why it must stay (a protected name or nested repository anywhere in
/// it, a folder on another file system than `device`, something
/// unreadable).
fn inspect(path: &Path, device: u64) -> std::result::Result<u64, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("it can't be read ({e})"))?;
    if meta.file_type().is_symlink() {
        return Err("it is a link".into());
    }
    if !meta.is_dir() {
        return if meta.is_file() {
            Ok(meta.len())
        } else {
            Err("it isn't a plain file or folder".into())
        };
    }
    let id = pons_platform::fs::id(path).map_err(|e| format!("it can't be read ({e})"))?;
    if id.device != device {
        return Err("it is on another file system (a mount)".into());
    }
    let mut total = 0;
    let entries = std::fs::read_dir(path).map_err(|e| format!("it can't be read ({e})"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("it can't be read ({e})"))?;
        if protected(&entry.file_name()) {
            return Err(format!(
                "it holds {} (a repository or Pons's own folder)",
                entry.file_name().to_string_lossy()
            ));
        }
        let kind = entry
            .file_type()
            .map_err(|e| format!("it can't be read ({e})"))?;
        if kind.is_symlink() {
            continue; // the link goes, never what it points to
        }
        total += inspect(&entry.path(), device)?;
    }
    Ok(total)
}

/// For each of `paths` (lane-relative), `None` when git ignores it and
/// tracks nothing in it, otherwise why it stays. When git fails, everything
/// stays.
fn git_filter(lane: &Path, paths: &[String]) -> Vec<(String, Option<String>)> {
    if paths.is_empty() {
        return Vec::new();
    }
    let (Some(ignored), Some(tracked)) = (git_ignored(lane, paths), tracked_files(lane)) else {
        return paths
            .iter()
            .map(|p| {
                (
                    p.clone(),
                    Some("git couldn't say whether it's ignored".into()),
                )
            })
            .collect();
    };
    paths
        .iter()
        .map(|p| {
            let why = if !ignored.contains(p) {
                Some("git doesn't ignore it".into())
            } else if holds_tracked(p, &tracked) {
                Some("git tracks files in it".into())
            } else {
                None
            };
            (p.clone(), why)
        })
        .collect()
}

/// Whether any of `tracked` is `path` or inside it. Compared without case,
/// so a file tracked as `Target/Debug/x` protects `target/debug` on a file
/// system that doesn't tell them apart.
fn holds_tracked(path: &str, tracked: &[String]) -> bool {
    let path = path.to_lowercase();
    tracked.iter().any(|f| {
        f == &path
            || f.strip_prefix(path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Every file git tracks in the lane, lowercased. The whole index rather
/// than pathspecs, so no name is ever read as a pattern. `None` when git
/// fails.
fn tracked_files(lane: &Path) -> Option<Vec<String>> {
    let out = pons_platform::git::command()
        .args(["ls-files", "-z"])
        .current_dir(lane)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(
        out.stdout
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_lowercase())
            .collect(),
    )
}

/// Which of `paths` (lane-relative) git ignores, each taken literally:
/// sent as `./<path>`, so a leading `:` is never read as pathspec magic
/// (check-ignore refuses `--literal-pathspecs`, and doesn't glob its
/// paths). `None` when git fails.
pub(crate) fn git_ignored(
    lane: &Path,
    paths: &[String],
) -> Option<std::collections::HashSet<String>> {
    use std::io::Write;
    let mut child = pons_platform::git::command()
        .args(["check-ignore", "-z", "--stdin"])
        .current_dir(lane)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let input: Vec<u8> = paths
        .iter()
        .flat_map(|p| "./".bytes().chain(p.bytes()).chain(std::iter::once(0)))
        .collect();
    // Written on its own thread: git answers as it reads, and a long list
    // would otherwise fill both pipes.
    let stdin = child.stdin.take()?;
    let writer = std::thread::spawn(move || {
        let mut stdin = stdin;
        stdin.write_all(&input).is_ok()
    });
    let out = child.wait_with_output().ok()?;
    if !writer.join().unwrap_or(false) {
        return None;
    }
    // 0: some are ignored; 1: none are; anything else is an error.
    match out.status.code() {
        Some(0) => Some(
            out.stdout
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let s = String::from_utf8_lossy(s);
                    s.strip_prefix("./").unwrap_or(&s).to_owned()
                })
                .collect(),
        ),
        Some(1) => Some(Default::default()),
        _ => None,
    }
}

/// A lane's trash folder, `<lanes>/.pons-trash/<lane>`, held open with
/// the folders above it: reached from `/` without links, the owner's real
/// folders, on the lanes folder's file system.
pub(crate) struct Trash {
    lanes: Dir,
    top: Dir,
    pub(crate) dir: Dir,
    lane: String,
}

impl Trash {
    /// Open (or with `create`, make) lane `lane`'s trash folder in the
    /// lanes folder `lanes` (links resolved), which must still be
    /// `lanes_id` when given. `Ok(None)`: it isn't there.
    pub(crate) fn open(
        lanes: &Path,
        lanes_id: Option<FileId>,
        lane: &str,
        create: bool,
    ) -> std::result::Result<Option<Trash>, String> {
        let top_dir =
            Dir::open(lanes).map_err(|e| format!("the lanes folder can't be opened ({e})"))?;
        if lanes_id.is_some_and(|id| id != top_dir.id()) {
            return Err("the lanes folder changed since it was checked".into());
        }
        let child = |dir: &Dir, name: &str| {
            let name = OsStr::new(name);
            let opened = if create {
                dir.make_child(name)
            } else {
                dir.open_child(name)
            };
            match opened {
                Ok(child) if child.is_mine() => Ok(Some(child)),
                Ok(_) => Err("the trash folder belongs to someone else".to_owned()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!(
                    "the trash folder must be the owner's real folder, not a link ({e})"
                )),
            }
        };
        let Some(top) = child(&top_dir, TRASH_DIR)? else {
            return Ok(None);
        };
        let Some(dir) = child(&top, lane)? else {
            return Ok(None);
        };
        Ok(Some(Trash {
            lanes: top_dir,
            top,
            dir,
            lane: lane.to_owned(),
        }))
    }

    /// Delete the entry `name` in it (which must be `expect`, when given),
    /// leaving any folder that holds a protected name (the reason is the
    /// error).
    pub(crate) fn remove(&self, name: &OsStr, expect: Option<FileId>) -> std::io::Result<()> {
        #[cfg(test)]
        tests::before_delete();
        let keep = |name: &OsStr| {
            protected(name).then(|| {
                format!(
                    "it holds {} (a repository or Pons's own folder)",
                    name.to_string_lossy()
                )
            })
        };
        self.dir.remove(name, expect, &keep)
    }

    /// Remove the lane's trash folder, and the one above it, once empty.
    pub(crate) fn tidy(self) {
        let Trash {
            lanes,
            top,
            dir,
            lane,
        } = self;
        drop(dir);
        let _ = top.remove_empty(OsStr::new(&lane));
        let _ = lanes.remove_empty(OsStr::new(TRASH_DIR));
    }
}

/// Move each planned item out of the lane into its trash folder, each with
/// one rename relative to folders held open ([`Dir::move_out`]). An item
/// that is no longer what was planned, or whose rename fails, stays where
/// it is and is reported; nothing is deleted in place.
pub fn take_out(root: &LaneRoot, items: &[CleanItem]) -> TakeOut {
    let mut out = TakeOut::default();
    let leave_all = |out: &mut TakeOut, reason: String| {
        out.left.extend(items.iter().map(|i| CleanLeft {
            path: i.path.clone(),
            reason: reason.clone(),
        }));
    };
    if items.is_empty() {
        return out;
    }
    let lane = match Dir::open(&root.path) {
        Ok(lane) if lane.id() == root.id => lane,
        Ok(_) => {
            leave_all(
                &mut out,
                "the lane folder changed since it was checked".into(),
            );
            return out;
        }
        Err(e) => {
            leave_all(&mut out, format!("the lane folder can't be opened ({e})"));
            return out;
        }
    };
    let trash = match Trash::open(&root.lanes, Some(root.lanes_id), &root.name, true) {
        Ok(Some(trash)) => trash,
        Ok(None) => {
            leave_all(&mut out, "the trash folder can't be made".into());
            return out;
        }
        Err(why) => {
            leave_all(&mut out, why);
            return out;
        }
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for (i, item) in items.iter().enumerate() {
        let Some(expect) = item.id else {
            out.left.push(CleanLeft {
                path: item.path.clone(),
                reason: "it wasn't planned".into(),
            });
            continue;
        };
        let rel: Vec<&OsStr> = item.path.split('/').map(OsStr::new).collect();
        let name = format!("{stamp}-{i}");
        match lane.move_out(&rel, expect, &trash.dir, OsStr::new(&name)) {
            Ok(()) => out.taken.push(CleanItem {
                trash: Some(name),
                ..item.clone()
            }),
            Err(e) => out.left.push(CleanLeft {
                path: item.path.clone(),
                reason: format!("it couldn't be moved out ({e})"),
            }),
        }
    }
    out
}

/// Delete what [`take_out`] moved out of the lane: each entry in the trash
/// folder held open ([`Trash`]), only while it's still the entry that was
/// moved, with [`Dir::remove`]. Returns what was deleted, and what wasn't,
/// with why (an entry that turned out to hold a protected name stays in the
/// trash folder, and the reason says where).
pub fn delete_taken(root: &LaneRoot, taken: Vec<CleanItem>) -> (Vec<CleanItem>, Vec<CleanLeft>) {
    let mut deleted = Vec::new();
    let mut kept = Vec::new();
    if taken.is_empty() {
        return (deleted, kept);
    }
    let trash = match Trash::open(&root.lanes, Some(root.lanes_id), &root.name, false) {
        Ok(Some(trash)) => trash,
        failed => {
            let why = failed
                .err()
                .unwrap_or_else(|| "the trash folder is gone".to_owned());
            kept.extend(taken.iter().map(|i| CleanLeft {
                path: i.path.clone(),
                reason: format!("it was moved out but not deleted: {why}"),
            }));
            return (deleted, kept);
        }
    };
    for item in taken {
        let Some(name) = item.trash.clone() else {
            kept.push(CleanLeft {
                path: item.path.clone(),
                reason: "it wasn't moved out".into(),
            });
            continue;
        };
        match trash.remove(OsStr::new(&name), item.id) {
            Ok(()) => deleted.push(item),
            Err(e) => kept.push(CleanLeft {
                path: item.path.clone(),
                reason: format!(
                    "it was moved out to {TRASH_DIR}/{}/{name} and kept there: {e}",
                    root.name
                ),
            }),
        }
    }
    trash.tidy();
    (deleted, kept)
}

/// Delete what's left in lane `lane`'s trash folder (an interrupted
/// cleanup's), through the folders held open, like [`delete_taken`]. What
/// stays is reported by its name in the trash folder.
pub fn empty_trash(lanes_dir: &Path, lane: &str) -> Vec<CleanLeft> {
    let left = |reason: String| {
        vec![CleanLeft {
            path: format!("{TRASH_DIR}/{lane}"),
            reason,
        }]
    };
    let lanes = match pons_platform::paths::canonicalize(lanes_dir) {
        Ok(lanes) => lanes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return left(format!("the lanes folder can't be checked ({e})")),
    };
    let trash = match Trash::open(&lanes, None, lane, false) {
        Ok(Some(trash)) => trash,
        Ok(None) => return Vec::new(),
        Err(why) => return left(why),
    };
    let names = match trash.dir.names() {
        Ok(names) => names,
        Err(e) => return left(format!("the trash folder can't be read ({e})")),
    };
    let mut kept = Vec::new();
    for name in names {
        if let Err(e) = trash.remove(&name, None) {
            kept.push(CleanLeft {
                path: format!("{TRASH_DIR}/{lane}/{}", name.to_string_lossy()),
                reason: e.to_string(),
            });
        }
    }
    trash.tidy();
    kept
}

/// Empty every lane's leftover trash in a lanes folder.
pub fn empty_all_trash(lanes_dir: &Path) -> Vec<CleanLeft> {
    let Ok(lanes) = pons_platform::paths::canonicalize(lanes_dir) else {
        return Vec::new();
    };
    let names = Dir::open(&lanes).and_then(|dir| dir.open_child(OsStr::new(TRASH_DIR)));
    let names = match names.and_then(|top| top.names()) {
        Ok(names) => names,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            return vec![CleanLeft {
                path: TRASH_DIR.into(),
                reason: format!("the trash folder must be the owner's real folder ({e})"),
            }];
        }
    };
    names
        .iter()
        .filter_map(|name| name.to_str())
        .flat_map(|name| empty_trash(lanes_dir, name))
        .collect()
}

/// Copy a private folder's entry faithfully: folders and files as they
/// are, links as links (never what they point to). Any entry that can't be
/// read or recreated is an error.
fn copy_entry(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        pons_platform::fs::copy_link(from, to)
    } else if meta.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        std::fs::copy(from, to).map(|_| ())
    } else {
        Err(std::io::Error::other(format!(
            "{} isn't a file, folder or link",
            from.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        /// Runs once the trash folder and an entry in it were checked,
        /// right before the entry is deleted.
        static BEFORE_DELETE: RefCell<Option<Box<dyn Fn()>>> = RefCell::new(None);
    }

    pub(super) fn before_delete() {
        BEFORE_DELETE.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
    }

    /// Spellings a file system may treat as the same name (`.GIT` and
    /// `.PONS-PRIVATE` on a case-insensitive one; APFS also folds `ſ` to
    /// `s`) are protected like the names themselves, at any depth: in a
    /// candidate's tree and in the walk.
    #[test]
    fn protected_names_match_however_they_are_spelled() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let device = pons_platform::fs::id(root).unwrap().device;
        for (i, name) in [
            ".GIT",
            ".Git",
            ".JJ",
            ".PONS",
            ".PONS-PRIVATE",
            ".Pons-Private",
            ".pon\u{17f}-private",
            // HFS+ ignores zero-width characters in names.
            ".g\u{200c}it",
        ]
        .into_iter()
        .enumerate()
        {
            let cand = root.join(format!("cand-{i}"));
            std::fs::create_dir_all(cand.join("pkg/deeper").join(name)).unwrap();
            let err = inspect(&cand, device).unwrap_err();
            assert!(err.contains(name), "{name}: {err}");
        }
        let lane = root.join("lane");
        for d in [
            ".PONS-PRIVATE/target/debug",
            "app/.Jj/target/debug",
            "app/.GIT/target/debug",
            "notes/.pon\u{17f}-private/target/debug",
        ] {
            std::fs::create_dir_all(lane.join(d)).unwrap();
        }
        let rules = vec![Rule::parse("target/debug").unwrap()];
        let mut found = Vec::new();
        walk(&lane, &lane, &rules, &mut found);
        assert!(found.is_empty(), "{found:?}");
        // And deleting the trash never takes them either.
        assert!(protected(OsStr::new(".Git")));
        assert!(protected(OsStr::new(".pon\u{17f}-private")));
        assert!(!protected(OsStr::new(".github")));
        assert!(!protected(OsStr::new("git")));
    }

    /// Emptying the trash deletes through the folder it checked, held
    /// open: the trash folder swapped for a link to somewhere else after
    /// the check (here, right before an entry goes) deletes nothing there.
    #[cfg(unix)]
    #[test]
    fn emptying_the_trash_never_follows_a_swapped_folder() {
        let dir = tempfile::tempdir().unwrap();
        let lanes = dir.path().join("lanes");
        let trash = lanes.join(TRASH_DIR).join("gone");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(trash.join("1-0/deps")).unwrap();
        std::fs::write(trash.join("1-0/deps/lib.rlib"), "build output").unwrap();
        std::fs::create_dir_all(outside.join("1-0/deps")).unwrap();
        std::fs::write(outside.join("1-0/deps/precious"), "not trash").unwrap();
        let (moved, link) = (dir.path().join("moved"), trash.clone());
        let to = outside.clone();
        BEFORE_DELETE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if !moved.exists() {
                    std::fs::rename(&link, &moved).unwrap();
                    std::os::unix::fs::symlink(&to, &link).unwrap();
                }
            }))
        });
        let left = empty_trash(&lanes, "gone");
        BEFORE_DELETE.with(|hook| *hook.borrow_mut() = None);
        assert_eq!(
            std::fs::read_to_string(outside.join("1-0/deps/precious")).unwrap(),
            "not trash",
            "{left:?}"
        );
    }

    #[test]
    fn rules_name_entries_inside_folders_never_folders() {
        assert!(Rule::parse("target").is_err());
        assert!(Rule::parse("*/debug").is_err());
        assert!(Rule::parse("target/**").is_err());
        assert!(Rule::parse("target/../x").is_err());
        assert!(Rule::parse("node_modules/*[a/b]").is_err());
        let r = Rule::parse("node_modules/*[package.json]").unwrap();
        assert_eq!(r.folder, "node_modules");
        assert_eq!(r.entry, vec!["*"]);
        assert_eq!(r.marker.as_deref(), Some("package.json"));
    }

    #[test]
    fn walk_finds_only_what_the_rules_name() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path();
        for d in [
            "target/debug/deps",
            "target/aarch64-apple-darwin/release",
            "target/aarch64-apple-darwin/notes",
            "target/reports",
            "app/node_modules/dep",
            "app/node_modules/stray",
            ".git/target/debug",
            ".pons-private/target/debug",
            // Protected names and nested repositories at any depth.
            "app/.pons-private/target/debug",
            "app/.jj/target/debug",
            "target/x/.git/y",
            "vendor/sub/.git",
            "vendor/sub/target/debug",
            "vendor/sub/node_modules/pkg",
        ] {
            std::fs::create_dir_all(lane.join(d)).unwrap();
        }
        std::fs::write(lane.join("target/notes.md"), "mine").unwrap();
        std::fs::write(lane.join("target/CACHEDIR.TAG"), "tag").unwrap();
        std::fs::write(lane.join("app/node_modules/dep/package.json"), "{}").unwrap();
        std::fs::write(lane.join("vendor/sub/node_modules/pkg/package.json"), "{}").unwrap();
        // A submodule's `.git` is a file.
        std::fs::create_dir_all(lane.join("mods/sm/target/debug")).unwrap();
        std::fs::write(lane.join("mods/sm/.git"), "gitdir: ../../.git/modules/sm\n").unwrap();
        let rules: Vec<Rule> = pons_core::config::DEFAULT_LANE_CLEAN
            .iter()
            .map(|r| Rule::parse(r).unwrap())
            .collect();
        let mut found = Vec::new();
        walk(lane, lane, &rules, &mut found);
        found.sort();
        assert_eq!(
            found,
            vec![
                "app/node_modules/dep",
                "target/CACHEDIR.TAG",
                "target/aarch64-apple-darwin/release",
                "target/debug",
            ]
        );
    }

    #[test]
    fn inspect_refuses_protected_names_anywhere_in_a_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let device = pons_platform::fs::id(root).unwrap().device;
        std::fs::create_dir_all(root.join("ok/deep")).unwrap();
        std::fs::write(root.join("ok/deep/a"), "12345").unwrap();
        assert_eq!(inspect(&root.join("ok"), device), Ok(5));
        for (inner, is_dir) in [
            (".git", true),
            (".git", false),
            (".jj", true),
            (".pons", true),
            (LANE_PRIVATE_DIR, true),
        ] {
            let cand = root.join(format!("c-{inner}-{is_dir}"));
            let at = cand.join("pkg/deeper").join(inner);
            if is_dir {
                std::fs::create_dir_all(&at).unwrap();
            } else {
                std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                std::fs::write(&at, "gitdir: x\n").unwrap();
            }
            let err = inspect(&cand, device).unwrap_err();
            assert!(err.contains(inner), "{inner}: {err}");
        }
        // Another file system is never entered.
        assert!(inspect(&root.join("ok"), device ^ 1).is_err());
    }

    #[test]
    fn tracked_files_protect_without_case_or_patterns() {
        let tracked = vec!["target/debug/keep".to_owned(), "dist/[ab]/x".to_owned()];
        assert!(holds_tracked("Target/Debug", &tracked));
        assert!(holds_tracked("dist/[ab]", &tracked));
        assert!(!holds_tracked("dist/a", &tracked));
        assert!(!holds_tracked("target/deb", &tracked));
    }

    /// Archiving to another volume copies links as links, never what they
    /// point to, and an unreadable entry is an error, not a gap.
    #[cfg(unix)]
    #[test]
    fn archive_copies_keep_links_and_fail_on_unreadable_entries() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("private");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("big"), "not copied").unwrap();
        std::fs::write(from.join("sub/note.md"), "note").unwrap();
        symlink(&outside, from.join("sub/to-outside")).unwrap();
        symlink("note.md", from.join("sub/relative")).unwrap();
        symlink("missing", from.join("dangling")).unwrap();
        let to = dir.path().join("archive");
        copy_entry(&from, &to).unwrap();
        assert_eq!(
            std::fs::read_to_string(to.join("sub/note.md")).unwrap(),
            "note"
        );
        for (link, target) in [
            ("sub/to-outside", outside.clone()),
            ("sub/relative", PathBuf::from("note.md")),
            ("dangling", PathBuf::from("missing")),
        ] {
            let at = to.join(link);
            assert!(
                std::fs::symlink_metadata(&at)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read_link(&at).unwrap(), target, "{link}");
        }

        let locked = from.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("secret"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&locked).is_ok();
        let copied = copy_entry(&from, &dir.path().join("archive-2"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert!(copied.is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn cleanup_is_refused_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let why = verify_root(dir.path(), dir.path(), &dir.path().join("lane")).unwrap_err();
        assert_eq!(why, UNSUPPORTED);
    }

    #[test]
    fn private_dir_gets_its_gitignore_once() {
        let dir = tempfile::tempdir().unwrap();
        ensure_private_dir(dir.path()).unwrap();
        let ignore = dir.path().join(LANE_PRIVATE_DIR).join(".gitignore");
        assert!(std::fs::read_to_string(&ignore).unwrap().contains('*'));
        std::fs::write(&ignore, "mine\n").unwrap();
        ensure_private_dir(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "mine\n");
    }
}
