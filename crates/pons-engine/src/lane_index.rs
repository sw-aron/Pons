//! Fill a new lane's git index with stat information.
//!
//! jj writes a worktree's git index from trunk's tree with no stat data
//! (`git::reset_head`), so the first `git status` in a new lane has to hash
//! every file to learn that nothing changed: about 14 s on the Linux kernel.
//! When the lane was just checked out or verified by a jj snapshot, jj's own
//! stat cache already vouches that each file on disk matches its tree, so
//! the git index can take the files' stat data directly and `git status` is
//! fast from the start.
//!
//! An entry gets stat data only when everything lines up: jj has a file
//! state for the path, the file on disk still has that state's size and
//! mtime, the kind (file or symlink) matches, and the path isn't one where
//! jj's tree and the index's tree disagree (the caller's `vouch` decides the
//! first and last). Everything else keeps git's "unknown" stat, so git
//! checks its contents as before. Getting this wrong in the other direction
//! (stat data for a file whose contents differ) would make `git status` hide
//! a change, so the checks only ever skip.

use std::collections::HashSet;
use std::path::Path;
use std::time::SystemTime;

use futures::StreamExt as _;
use jj_lib::commit::Commit;
use jj_lib::local_working_copy::{FileType, LocalWorkingCopy};
use jj_lib::matchers::EverythingMatcher;
use jj_lib::merged_tree::MergedTree;
use jj_lib::repo_path::RepoPath;
use jj_lib::working_copy::WorkingCopy as _;

use crate::error::{Context, Error, Result};
use crate::repo::PonsRepo;

/// What jj's stat cache says about a file whose contents match the tree the
/// git index was built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Vouched {
    pub symlink: bool,
    /// Milliseconds since the epoch, as jj records it.
    pub mtime_ms: i64,
    pub size: u64,
}

/// Give every entry of the git index at `workdir` that `vouch` vouches for
/// the file's current stat data, if the file on disk still matches what was
/// vouched. `vouch` maps a repo path to the stat cache's record for it, and
/// must return None for any path whose contents may differ from the index.
/// Returns how many entries got stat data.
pub(crate) fn fill_git_index_stats(
    workdir: &Path,
    vouch: &(dyn Fn(&str) -> Option<Vouched> + Sync),
) -> Result<usize> {
    let index_path = git_index_path(workdir)?;
    let mut index = gix::index::File::at(
        &index_path,
        gix::hash::Kind::Sha1,
        false,
        gix::index::decode::Options::default(),
    )
    .map_err(|e| Error::Invalid(format!("reading {}: {e}", index_path.display())))?;

    let (entries, paths) = index.entries_mut_and_pathbacking();
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16);
    let chunk = entries.len().div_ceil(threads).max(1);
    let filled: usize = std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .chunks_mut(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut filled = 0;
                    for entry in part {
                        let path: &[u8] = entry.path_in(paths);
                        let Ok(path) = std::str::from_utf8(path) else {
                            continue;
                        };
                        if let Some(stat) = vouched_stat(workdir, entry, path, vouch) {
                            entry.stat = stat;
                            filled += 1;
                        }
                    }
                    filled
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(0)).sum()
    });
    if filled > 0 {
        index
            .write(gix::index::write::Options::default())
            .map_err(|e| Error::Invalid(format!("writing {}: {e}", index_path.display())))?;
    }
    Ok(filled)
}

fn vouched_stat(
    workdir: &Path,
    entry: &gix::index::Entry,
    path: &str,
    vouch: &(dyn Fn(&str) -> Option<Vouched> + Sync),
) -> Option<gix::index::entry::Stat> {
    use gix::index::entry::{Flags, Mode};
    if entry.stage_raw() != 0
        || entry
            .flags
            .intersects(Flags::INTENT_TO_ADD | Flags::SKIP_WORKTREE)
    {
        return None;
    }
    let vouched = vouch(path)?;
    let kind_matches = if vouched.symlink {
        entry.mode == Mode::SYMLINK
    } else {
        entry.mode == Mode::FILE || entry.mode == Mode::FILE_EXECUTABLE
    };
    if !kind_matches {
        return None;
    }
    let meta = gix::index::fs::Metadata::from_path_no_follow(&workdir.join(path)).ok()?;
    if meta.is_dir()
        || meta.is_symlink() != vouched.symlink
        || meta.len() != vouched.size
        || millis(meta.modified()?)? != vouched.mtime_ms
    {
        return None;
    }
    gix::index::entry::Stat::from_fs(&meta).ok()
}

impl PonsRepo {
    /// Give the lane's git index (built from `wc`'s parent, trunk, with no
    /// stat data) the stat data of every file jj's stat cache in the lane
    /// vouches for, so the first `git status` in the lane doesn't hash every
    /// file. Best effort: without it git is still correct, only slow once.
    /// `differs` lists more paths to leave alone.
    pub(crate) async fn fill_lane_git_index(
        &self,
        lane: &Path,
        wc: &Commit,
        mut differs: HashSet<String>,
    ) {
        let Ok(ws) = self.load_workspace(lane) else {
            return;
        };
        let Some(local) = ws.working_copy().downcast_ref::<LocalWorkingCopy>() else {
            return;
        };
        let (Ok(states), Ok(tree)) = (local.file_states(), local.tree()) else {
            return;
        };
        // The cache describes the tree it was recorded for. Where that tree
        // and trunk differ, the files on disk are (or are about to be) not
        // trunk's, so those paths get no stat data.
        let (ids, labels) = tree.tree_ids_and_labels();
        let tree = MergedTree::new(wc.store().clone(), ids.clone(), labels.clone());
        let Ok(more) = changed_paths(&tree, &wc.tree()).await else {
            return;
        };
        differs.extend(more);
        let vouch = |path: &str| {
            if differs.contains(path) {
                return None;
            }
            let state = states.get(RepoPath::from_internal_string(path).ok()?)?;
            let symlink = match state.file_type {
                FileType::Normal { .. } => false,
                FileType::Symlink => true,
                FileType::GitSubmodule => return None,
            };
            Some(Vouched {
                symlink,
                mtime_ms: state.mtime.0,
                size: state.size,
            })
        };
        let _ = fill_git_index_stats(lane, &vouch);
    }
}

/// Paths whose contents differ between two trees.
pub(crate) async fn changed_paths(from: &MergedTree, to: &MergedTree) -> Result<HashSet<String>> {
    let mut paths = HashSet::new();
    let mut diff = from.diff(to, &EverythingMatcher);
    while let Some(entry) = diff.next().await {
        entry.values.ctx("diffing")?;
        paths.insert(entry.path.as_internal_file_string().to_owned());
    }
    Ok(paths)
}

/// Milliseconds since the epoch, as jj records mtimes.
fn millis(time: SystemTime) -> Option<i64> {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).ok(),
        Err(e) => i64::try_from(e.duration().as_millis()).ok().map(|m| -m),
    }
}

/// The index file of the git worktree (or main checkout) at `workdir`.
fn git_index_path(workdir: &Path) -> Result<std::path::PathBuf> {
    let dot_git = workdir.join(".git");
    if dot_git.is_dir() {
        return Ok(dot_git.join("index"));
    }
    let link = std::fs::read_to_string(&dot_git)
        .map_err(|e| Error::Invalid(format!("reading {}: {e}", dot_git.display())))?;
    let dir = link
        .strip_prefix("gitdir:")
        .map(str::trim)
        .ok_or_else(|| Error::Invalid(format!("{} is not a gitlink", dot_git.display())))?;
    let dir = Path::new(dir);
    let dir = if dir.is_absolute() {
        dir.to_owned()
    } else {
        workdir.join(dir)
    };
    Ok(dir.join("index"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn stat_of(dir: &Path, path: &str) -> Vouched {
        let meta = std::fs::symlink_metadata(dir.join(path)).unwrap();
        Vouched {
            symlink: false,
            mtime_ms: millis(meta.modified().unwrap()).unwrap(),
            size: meta.len(),
        }
    }

    /// Change a file's contents but keep its size and mtime, so only a
    /// content check can tell.
    fn sneaky_edit(dir: &Path, path: &str, contents: &str) {
        let file = dir.join(path);
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, contents).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    /// Whether the index entry for `path` has stat data.
    fn has_stat(dir: &Path, path: &str) -> bool {
        let debug = git(dir, &["ls-files", "--debug", "--", path]);
        !debug.contains("mtime: 0:0")
    }

    #[test]
    fn fills_only_vouched_unchanged_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "--quiet"]);
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        for name in ["ok.txt", "differs.txt", "stale.txt", "unknown.txt"] {
            std::fs::write(dir.join(name), "same size\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(dir.join(name))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "--quiet", "-m", "c"]);
        // An index with no stat data, as jj writes for a new worktree.
        git(dir, &["read-tree", "HEAD"]);
        assert!(!has_stat(dir, "ok.txt"));

        let ok = stat_of(dir, "ok.txt");
        let stale = Vouched {
            mtime_ms: ok.mtime_ms - 1,
            ..ok
        };
        // differs.txt: vouched for by the stat cache, but the caller knows
        // its tree differs, so `vouch` says no. stale.txt: the cache's
        // record doesn't match the disk.
        sneaky_edit(dir, "differs.txt", "SAME SIZE\n");
        sneaky_edit(dir, "stale.txt", "SAME SIZE\n");
        let vouch = |path: &str| match path {
            "ok.txt" => Some(ok),
            "stale.txt" => Some(stale),
            _ => None,
        };
        assert_eq!(fill_git_index_stats(dir, &vouch).unwrap(), 1);
        assert!(has_stat(dir, "ok.txt"));
        assert!(!has_stat(dir, "differs.txt"));
        assert!(!has_stat(dir, "stale.txt"));
        assert!(!has_stat(dir, "unknown.txt"));

        // git still sees both hidden edits, and nothing else.
        let status = git(dir, &["status", "--porcelain"]);
        let mut lines: Vec<&str> = status.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, [" M differs.txt", " M stale.txt"]);
    }
}
