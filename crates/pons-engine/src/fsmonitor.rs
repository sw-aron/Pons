//! Snapshots that only look at the paths a file watcher saw change.
//!
//! A full snapshot stats every file in the workspace (0.4 s on the Linux
//! kernel). `ponsd` already watches every workspace, so it can tell the engine
//! which paths may have changed since the last snapshot, the way git's
//! `core.fsmonitor` and jj's watchman support do. The engine hands those paths
//! to jj-lib's working copy, which then only visits them.
//!
//! The monitor owns correctness: it must return `None` (scan everything)
//! whenever it can't vouch for its list, e.g. before its first snapshot of a
//! workspace, after it dropped events, or when the working copy was changed by
//! something other than a snapshot it saw finish. Without a monitor (the CLI
//! running in-process) every snapshot is a full one.

use std::path::{Path, PathBuf};

use jj_lib::object_id::ObjectId as _;

/// What a file watcher knows about the workspaces it watches.
pub trait FsMonitor {
    /// Called with `workspace`'s working copy locked, right before it's
    /// snapshotted. `tree` identifies the tree the working copy records now
    /// (see [`tree_key`]). Returns the paths, relative to the workspace, that
    /// may have changed on disk since the last snapshot this monitor saw finish
    /// for the workspace, or `None` to scan everything.
    ///
    /// Taking the list consumes it: anything that changes after this call
    /// must be reported by the next one.
    fn begin_snapshot(&self, workspace: &Path, tree: &str) -> Option<Vec<PathBuf>>;

    /// The snapshot that `begin_snapshot` started has finished and the working
    /// copy now records `tree`, or it failed (`None`), in which case the next
    /// snapshot of the workspace must be a full one.
    fn end_snapshot(&self, workspace: &Path, tree: Option<&str>);
}

/// An opaque, comparable key for a working-copy tree.
pub(crate) fn tree_key(tree: &jj_lib::merged_tree::MergedTree) -> String {
    tree.tree_ids()
        .iter()
        .map(|id| id.hex())
        .collect::<Vec<_>>()
        .join(",")
}

/// What to pass to jj-lib as the fsmonitor's changed files.
///
/// jj-lib matches the listed paths exactly, except that a changed
/// `.gitignore` rescans its whole directory. A watcher may report a
/// directory (created, renamed, moved away) whose contents never produced
/// events of their own, and a path that's gone may have been a directory of
/// tracked files, so every path has to cover everything under it too. Listing
/// `<path>/.gitignore` gets exactly that: jj-lib rescans `<path>` and all
/// below it, which for a plain file is just the file. (Real `.gitignore`
/// changes never get here; the monitor answers `None` for those.)
pub(crate) fn fsmonitor_paths(changed: &[PathBuf]) -> Vec<PathBuf> {
    changed.iter().map(|p| p.join(".gitignore")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_path_covers_its_subtree() {
        let paths = fsmonitor_paths(&["src/main.rs".into(), "docs".into()]);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("src/main.rs/.gitignore"),
                PathBuf::from("docs/.gitignore")
            ]
        );
    }
}
