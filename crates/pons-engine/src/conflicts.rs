//! Landing conflicts (#197).
//!
//! - **Union merges.** Files listed as add-only (`[merge] union` in trunk's
//!   `pons.toml`, or `merge=union` in trunk's `.gitattributes`) never stop a
//!   landing or a sync: where both sides changed the same lines, both
//!   sides' lines are kept, trunk's first ([`union_resolve`]).
//! - **Conflict context.** What a person or a fixer agent needs to resolve a
//!   conflicted lane: each conflicted region's base, trunk and lane text, both
//!   sides' diffs, and the trunk changes (with their intents) that touched
//!   the file since the lane's base ([`PonsRepo::conflict_context`]).
//! - **Early warnings.** Which open lanes edit the same lines, found by
//!   merging their changes in memory before either lands
//!   ([`PonsRepo::overlaps`]). Each lane pair's answer is cached by the
//!   commits involved, and binary or big files aren't line-diffed, since
//!   reviews ask for overlaps every few seconds (#248).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use futures::StreamExt;
use jj_lib::backend::{CommitId, CopyId, FileId, TreeValue};
use jj_lib::commit::Commit;
use jj_lib::conflicts::{extract_as_single_hunk, try_materialize_file_conflict_value};
use jj_lib::diff::{ContentDiff, DiffHunkKind};
use jj_lib::diff_presentation::LineCompareMode;
use jj_lib::diff_presentation::unified::{DiffLineType, unified_diff_hunks};
use jj_lib::files::{self, MergeOptions, MergeResult};
use jj_lib::matchers::EverythingMatcher;
use jj_lib::merge::{Diff, Merge};
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::object_id::ObjectId as _;
use jj_lib::ref_name::WorkspaceNameBuf;
use jj_lib::repo::{ReadonlyRepo, Repo as _};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::rewrite::merge_commit_trees;
use jj_lib::store::Store;
use pons_core::LaneStatus;
use pons_core::scope::glob_matches;
use serde::{Deserialize, Serialize};

use crate::error::{Context, Result};
use crate::repo::{PonsRepo, parent_commits};

/// How far back trunk's history is searched for the changes on the other
/// side of a conflict.
const TRUNK_WALK_LIMIT: usize = 200;
/// Cap on each diff and each conflicted region's text in a
/// [`ConflictContext`]; the rest is cut with a marker.
const TEXT_LIMIT: usize = 8 * 1024;
/// Files bigger than this (on any side) aren't line-diffed for overlap
/// ranges: the overlap names the file without lines.
const OVERLAP_DIFF_LIMIT: usize = 1024 * 1024;
/// How much of a file is searched for a NUL byte to call it binary.
const BINARY_SNIFF: usize = 8 * 1024;
/// How many lane pairs' overlaps are remembered (by the commits involved).
const OVERLAP_CACHE_SIZE: usize = 512;

/// Two open lanes that change the same lines: landing one makes the other
/// conflict. Found by [`PonsRepo::overlaps`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneOverlap {
    /// The two lanes, in name order.
    pub lanes: Vec<String>,
    pub files: Vec<OverlapFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlapFile {
    pub path: String,
    /// Where both lanes change lines, as line ranges in trunk's version of
    /// the file (1-based, inclusive). Empty when the clash isn't about lines
    /// (e.g. one lane deletes the file), or for binary or big files.
    pub lines: Vec<LineRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRange {
    pub start: usize,
    pub end: usize,
}

impl LaneOverlap {
    /// The other lane, seen from `lane`.
    pub fn other(&self, lane: &str) -> &str {
        if self.lanes[0] == lane {
            &self.lanes[1]
        } else {
            &self.lanes[0]
        }
    }

    /// `path` or `path:12-20, 31` for each file, joined with ", ".
    pub fn describe_files(&self) -> String {
        self.files
            .iter()
            .map(OverlapFile::describe)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl OverlapFile {
    pub fn describe(&self) -> String {
        if self.lines.is_empty() {
            return self.path.clone();
        }
        let ranges: Vec<String> = self
            .lines
            .iter()
            .map(|r| {
                if r.start == r.end {
                    r.start.to_string()
                } else {
                    format!("{}-{}", r.start, r.end)
                }
            })
            .collect();
        format!("{}:{}", self.path, ranges.join(","))
    }
}

/// Everything needed to resolve a conflicted lane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictContext {
    pub lane: String,
    /// The lane's intent (or its change's description).
    pub intent: String,
    pub lane_path: String,
    pub trunk_commit_id: String,
    /// Conflicted text files.
    pub files: Vec<ConflictFile>,
    /// Other conflicted paths (a file against a folder or symlink, binary
    /// files, conflicts of more than two sides): named, not shown.
    pub other: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictFile {
    pub path: String,
    /// The conflicted regions, in file order.
    pub hunks: Vec<ConflictHunk>,
    /// Unified diff of the file from the common base to trunk's side.
    pub trunk_diff: String,
    /// Unified diff of the file from the common base to the lane's side.
    pub lane_diff: String,
    /// Trunk commits that changed the file since the lane's base, newest
    /// first (searched back at most 200 commits).
    pub trunk_changes: Vec<TrunkChange>,
}

/// One conflicted region: what it was at the base, and each side's version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictHunk {
    pub base: String,
    pub trunk: String,
    pub lane: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrunkChange {
    pub commit_id: String,
    /// The lane it landed from, when Pons landed it.
    pub lane: Option<String>,
    /// The landing's intent, else the commit's subject line.
    pub intent: String,
}

/// Resolve conflicts in add-only files by keeping both sides: for each
/// conflicted region, every side's lines in order (trunk's first after a
/// rebase), each distinct text once. Files that a side deleted, binary
/// files, and non-file conflicts are left alone. Returns the new tree and
/// the paths it resolved (the tree is unchanged when there are none).
pub(crate) async fn union_resolve(
    tree: &MergedTree,
    globs: &[String],
) -> Result<(MergedTree, Vec<String>)> {
    if globs.is_empty() || !tree.has_conflict() {
        return Ok((tree.clone(), Vec::new()));
    }
    let store = tree.store().clone();
    let mut builder = MergedTreeBuilder::new(tree.clone());
    let mut resolved = Vec::new();
    let mut conflicts = tree.conflicts();
    while let Some((path, value)) = conflicts.next().await {
        let value = value.ctx("reading conflict")?;
        let name = path.as_internal_file_string().to_owned();
        if !globs.iter().any(|g| glob_matches(g, &name)) {
            continue;
        }
        let Some(file) = try_materialize_file_conflict_value(&store, &path, &value, tree.labels())
            .await
            .ctx("reading conflicted file")?
        else {
            continue;
        };
        let Some(executable) = file.executable else {
            continue;
        };
        if file.ids.adds().any(Option::is_none) || file.contents.iter().any(|c| c.contains(&0)) {
            continue;
        }
        let content = union_content(&file.contents, store.merge_options());
        let id = store
            .write_file(&path, &mut content.as_slice())
            .await
            .ctx("writing merged file")?;
        builder.set_or_remove(
            path,
            Some(TreeValue::File {
                id,
                executable,
                copy_id: CopyId::placeholder(),
            }),
        );
        resolved.push(name);
    }
    drop(conflicts);
    if resolved.is_empty() {
        return Ok((tree.clone(), resolved));
    }
    let tree = builder.write_tree().await.ctx("writing merged tree")?;
    Ok((tree, resolved))
}

/// A union merge of one file's sides (see [`union_resolve`]).
pub(crate) fn union_content<T: AsRef<[u8]>>(
    contents: &Merge<T>,
    options: &MergeOptions,
) -> Vec<u8> {
    let hunks = match files::merge_hunks(contents, options) {
        MergeResult::Resolved(text) => return text.to_vec(),
        MergeResult::Conflict(hunks) => hunks,
    };
    let mut out: Vec<u8> = Vec::new();
    for hunk in hunks {
        if let Some(text) = hunk.as_resolved() {
            out.extend_from_slice(text);
            continue;
        }
        let mut seen: Vec<&[u8]> = Vec::new();
        for side in hunk.adds() {
            let side: &[u8] = side.as_ref();
            if side.is_empty() || seen.contains(&side) {
                continue;
            }
            // A side that ended without a newline (end of file) mustn't run
            // into the next side's first line.
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(side);
            seen.push(side);
        }
    }
    out
}

/// The text of a resolved file value, or None for anything else.
async fn file_text(store: &Store, path: &RepoPath, id: Option<&FileId>) -> Result<Vec<u8>> {
    let merge = Merge::resolved(id.cloned());
    let contents = extract_as_single_hunk(&merge, store, path)
        .await
        .ctx("reading file")?;
    Ok(contents.first().to_vec())
}

/// The file id at a resolved tree value: `Ok(None)` for absent, `Err(())`
/// for a conflict or a non-file.
fn file_id(value: &jj_lib::backend::MergedTreeValue) -> std::result::Result<Option<FileId>, ()> {
    match value.as_resolved() {
        Some(None) => Ok(None),
        Some(Some(TreeValue::File { id, .. })) => Ok(Some(id.clone())),
        _ => Err(()),
    }
}

fn lossy(bytes: &[u8]) -> String {
    cut(String::from_utf8_lossy(bytes).into_owned())
}

fn cut(mut text: String) -> String {
    if text.len() > TEXT_LIMIT {
        let mut end = TEXT_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n… (cut)\n");
    }
    text
}

/// A unified diff of one file's two versions (3 lines of context).
fn unified(path: &str, before: &[u8], after: &[u8]) -> String {
    let hunks = unified_diff_hunks(
        Diff::new(before.into(), after.into()),
        3,
        LineCompareMode::Exact,
    );
    if hunks.is_empty() {
        return String::new();
    }
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for hunk in hunks {
        let left = &hunk.left_line_range;
        let right = &hunk.right_line_range;
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            left.start + 1,
            left.len(),
            right.start + 1,
            right.len()
        ));
        for (kind, tokens) in &hunk.lines {
            out.push(match kind {
                DiffLineType::Context => ' ',
                DiffLineType::Removed => '-',
                DiffLineType::Added => '+',
            });
            let line: Vec<u8> = tokens.iter().flat_map(|(_, t)| t.iter().copied()).collect();
            out.push_str(&String::from_utf8_lossy(&line));
            if !line.ends_with(b"\n") {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
        if out.len() > TEXT_LIMIT {
            break;
        }
    }
    cut(out)
}

/// The line ranges (0-based, half-open, in `base`) that `after` changes.
/// A plain line diff: unlike a displayed diff, nothing here needs the
/// word-level detail inside changed lines.
fn changed_ranges(base: &[u8], after: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut line = 0;
    for hunk in ContentDiff::by_line([base, after]).hunks() {
        let left: &[u8] = hunk.contents[0].as_ref();
        let lines = left.split_inclusive(|b| *b == b'\n').count();
        if hunk.kind == DiffHunkKind::Different {
            out.push((line, line + lines));
        }
        line += lines;
    }
    out
}

/// Whether a file's text is worth line-diffing for overlap ranges: not too
/// big, no NUL byte near the start, valid UTF-8.
fn line_diffable(text: &[u8]) -> bool {
    text.len() <= OVERLAP_DIFF_LIMIT
        && !text[..text.len().min(BINARY_SNIFF)].contains(&0)
        && std::str::from_utf8(text).is_ok()
}

/// How the overlap cache has done for one repo (see
/// [`PonsRepo::overlap_cache_stats`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlapCacheStats {
    /// Lane pairs answered from the cache.
    pub hits: u64,
    /// Lane pairs worked out (and then cached).
    pub misses: u64,
    /// Files line-diffed while working pairs out.
    pub line_diffs: u64,
}

/// One lane pair: the repo, trunk's commit, and each lane's commit (in
/// name order). Everything a pair's overlap depends on is in these.
type PairKey = (PathBuf, CommitId, CommitId, CommitId);

/// A bounded, least-recently-used map from lane pairs to their overlapping
/// files, shared by every open repo in the process (the CLI opens a repo
/// per request; the daemon keeps them open).
#[derive(Default)]
struct OverlapCache {
    entries: HashMap<PairKey, (Vec<OverlapFile>, u64)>,
    clock: u64,
    stats: HashMap<PathBuf, (OverlapCacheStats, u64)>,
}

impl OverlapCache {
    fn stats_mut(&mut self, root: &Path) -> &mut OverlapCacheStats {
        // Repositories come and go too: diagnostics must not grow forever
        // after their pair entries have been evicted.
        if self.stats.len() >= OVERLAP_CACHE_SIZE
            && !self.stats.contains_key(root)
            && let Some(oldest) = self
                .stats
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(root, _)| root.clone())
        {
            self.stats.remove(&oldest);
        }
        let (stats, used) = self.stats.entry(root.to_owned()).or_default();
        *used = self.clock;
        stats
    }

    fn get(&mut self, key: &PairKey) -> Option<Vec<OverlapFile>> {
        self.clock += 1;
        let clock = self.clock;
        let found = self.entries.get_mut(key).map(|(files, used)| {
            *used = clock;
            files.clone()
        });
        let stats = self.stats_mut(&key.0);
        if found.is_some() {
            stats.hits += 1;
        } else {
            stats.misses += 1;
        }
        found
    }

    fn put(&mut self, key: PairKey, files: Vec<OverlapFile>) {
        self.clock += 1;
        if self.entries.len() >= OVERLAP_CACHE_SIZE
            && !self.entries.contains_key(&key)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (files, self.clock));
    }
}

static OVERLAP_CACHE: LazyLock<Mutex<OverlapCache>> = LazyLock::new(Mutex::default);

fn overlap_cache() -> std::sync::MutexGuard<'static, OverlapCache> {
    // The cache holds no invariants a panic could break.
    OVERLAP_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where two sides' changes to `base` touch or overlap, as 1-based inclusive
/// line ranges in `base`. An insertion between two lines counts as touching
/// the line after it.
pub(crate) fn overlapping_lines(base: &[u8], a: &[u8], b: &[u8]) -> Vec<LineRange> {
    let a = changed_ranges(base, a);
    let b = changed_ranges(base, b);
    let mut found: Vec<(usize, usize)> = Vec::new();
    for &(a_start, a_end) in &a {
        for &(b_start, b_end) in &b {
            if a_start <= b_end && b_start <= a_end {
                found.push((a_start.min(b_start), a_end.max(b_end)));
            }
        }
    }
    found.sort_unstable();
    let mut merged: Vec<LineRange> = Vec::new();
    for (start, end) in found {
        let range = LineRange {
            start: start + 1,
            end: end.max(start + 1),
        };
        match merged.last_mut() {
            Some(last) if range.start <= last.end + 1 => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// One open lane's change, moved onto trunk in memory.
struct LaneSide {
    name: String,
    /// The lane's working-copy commit.
    commit: CommitId,
    tree: MergedTree,
    changed: BTreeSet<RepoPathBuf>,
}

impl PonsRepo {
    /// The add-only globs in force: trunk's `[merge] union` plus trunk's
    /// `.gitattributes` `merge=union` patterns. An unreadable `pons.toml`
    /// counts as none.
    pub(crate) fn union_globs_at(&self, commit: &str) -> Vec<String> {
        let project = self.project_config_at(commit).unwrap_or_default();
        let spec = format!("{commit}:.gitattributes");
        let attributes = crate::checks::git_ok(&self.root, &["cat-file", "-e", &spec])
            .then(|| crate::checks::git_output(&self.root, &["show", &spec]).ok())
            .flatten();
        project.merge.union_globs(attributes.as_deref())
    }

    /// Apply [`union_resolve`] to a freshly rebased commit inside `tx`:
    /// returns the rewritten commit (descendants rebased) and the paths it
    /// merged, or the commit unchanged.
    pub(crate) async fn union_rewrite(
        &self,
        tx: &mut jj_lib::transaction::Transaction,
        commit: Commit,
        trunk: &Commit,
    ) -> Result<(Commit, Vec<String>)> {
        if !commit.tree().has_conflict() {
            return Ok((commit, Vec::new()));
        }
        let globs = self.union_globs_at(&trunk.id().hex());
        let (tree, merged) = union_resolve(&commit.tree(), &globs).await?;
        if merged.is_empty() {
            return Ok((commit, merged));
        }
        let rewritten = tx
            .repo_mut()
            .rewrite_commit(&commit)
            .set_tree(tree)
            .write()
            .await
            .ctx("writing union merge")?;
        tx.repo_mut()
            .rebase_descendants()
            .await
            .ctx("rebasing descendants")?;
        Ok((rewritten, merged))
    }

    /// Lanes with unlanded changes that change the same lines, so landing
    /// one would make the other conflict. Add-only files (see
    /// [`union_resolve`]) don't count, nor do conflicts a lane already has
    /// with trunk on its own. With `lane`, only pairs that include it.
    /// Snapshots the lanes first. (A lane that landed may keep going with a
    /// new change, so only abandoned lanes are skipped.)
    pub async fn overlaps(&self, lane: Option<&str>) -> Result<Vec<LaneOverlap>> {
        for record in self.meta.list_lanes()? {
            if record.status != LaneStatus::Abandoned {
                self.snapshot_path(Path::new(&record.path)).await?;
            }
        }
        let repo = self.load_repo().await?;
        self.overlaps_in(&repo, lane).await
    }

    /// [`PonsRepo::overlaps`] at a loaded repo, without snapshotting.
    pub(crate) async fn overlaps_in(
        &self,
        repo: &Arc<ReadonlyRepo>,
        only: Option<&str>,
    ) -> Result<Vec<LaneOverlap>> {
        let trunk = self.trunk_commit(repo).await?;
        let trunk_tree = trunk.tree();
        let globs = self.union_globs_at(&trunk.id().hex());
        let mut sides: Vec<LaneSide> = Vec::new();
        for record in self.meta.list_lanes()? {
            if record.status == LaneStatus::Abandoned {
                continue;
            }
            let ws_name = WorkspaceNameBuf::from(record.name.as_str());
            let Some(wc_id) = repo.view().get_wc_commit_id(&ws_name).cloned() else {
                continue;
            };
            let commit = repo
                .store()
                .get_commit_async(&wc_id)
                .await
                .ctx("reading lane change")?;
            let tree = commit.tree();
            if tree.has_conflict() {
                continue;
            }
            let parents = parent_commits(repo, &commit).await?;
            let parent_tree = merge_commit_trees(repo.as_ref(), &parents)
                .await
                .ctx("merging parents")?;
            let mut changed = BTreeSet::new();
            let mut diff = parent_tree.diff(&tree, &EverythingMatcher);
            while let Some(entry) = diff.next().await {
                entry.values.ctx("diffing lane")?;
                let name = entry.path.as_internal_file_string();
                if !globs.iter().any(|g| glob_matches(g, name)) {
                    changed.insert(entry.path);
                }
            }
            drop(diff);
            if changed.is_empty() {
                continue;
            }
            let tree = if commit.parent_ids() == [trunk.id().clone()] {
                tree
            } else {
                MergedTree::merge(Merge::from_vec(vec![
                    (trunk_tree.clone(), "trunk".to_owned()),
                    (parent_tree, "base".to_owned()),
                    (tree, record.name.clone()),
                ]))
                .await
                .ctx("moving lane onto trunk")?
            };
            sides.push(LaneSide {
                name: record.name,
                commit: wc_id,
                tree,
                changed,
            });
        }
        sides.sort_by(|a, b| a.name.cmp(&b.name));

        let store = repo.store().clone();
        let mut out = Vec::new();
        for (i, a) in sides.iter().enumerate() {
            for b in &sides[i + 1..] {
                if only.is_some_and(|l| l != a.name && l != b.name) {
                    continue;
                }
                let shared: Vec<&RepoPathBuf> = a.changed.intersection(&b.changed).collect();
                if shared.is_empty() {
                    continue;
                }
                let key = (
                    self.root.clone(),
                    trunk.id().clone(),
                    a.commit.clone(),
                    b.commit.clone(),
                );
                let cached = overlap_cache().get(&key);
                let files = match cached {
                    Some(files) => files,
                    None => {
                        let files = self
                            .pair_overlap(&store, &trunk_tree, a, b, &shared)
                            .await?;
                        overlap_cache().put(key, files.clone());
                        files
                    }
                };
                if !files.is_empty() {
                    out.push(LaneOverlap {
                        lanes: vec![a.name.clone(), b.name.clone()],
                        files,
                    });
                }
            }
        }
        Ok(out)
    }

    /// The files two lanes both change that wouldn't merge, each with the
    /// lines where they clash (none for binary or big files, or when it isn't
    /// about lines).
    async fn pair_overlap(
        &self,
        store: &Arc<Store>,
        trunk_tree: &MergedTree,
        a: &LaneSide,
        b: &LaneSide,
        shared: &[&RepoPathBuf],
    ) -> Result<Vec<OverlapFile>> {
        let merged = MergedTree::merge(Merge::from_vec(vec![
            (a.tree.clone(), a.name.clone()),
            (trunk_tree.clone(), "trunk".to_owned()),
            (b.tree.clone(), b.name.clone()),
        ]))
        .await
        .ctx("merging lanes")?;
        let mut files = Vec::new();
        for &path in shared {
            let value = merged.path_value(path).await.ctx("reading merge")?;
            if value.is_resolved() {
                continue;
            }
            let a_value = a.tree.path_value(path).await.ctx("reading lane")?;
            let b_value = b.tree.path_value(path).await.ctx("reading lane")?;
            // A lane that conflicts with trunk by itself is its own
            // problem (sync shows it), not an overlap.
            if !a_value.is_resolved() || !b_value.is_resolved() {
                continue;
            }
            let base_value = trunk_tree.path_value(path).await.ctx("reading trunk")?;
            let lines = match (file_id(&base_value), file_id(&a_value), file_id(&b_value)) {
                (Ok(base), Ok(Some(a_id)), Ok(Some(b_id))) => {
                    let base = file_text(store, path, base.as_ref()).await?;
                    let a_text = file_text(store, path, Some(&a_id)).await?;
                    let b_text = file_text(store, path, Some(&b_id)).await?;
                    if [&base, &a_text, &b_text].iter().all(|t| line_diffable(t)) {
                        overlap_cache().stats_mut(&self.root).line_diffs += 1;
                        overlapping_lines(&base, &a_text, &b_text)
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            };
            files.push(OverlapFile {
                path: path.as_internal_file_string().to_owned(),
                lines,
            });
        }
        Ok(files)
    }

    /// How the in-memory overlap cache has done for this repo: pairs answered
    /// from it, pairs worked out, and files line-diffed along the way.
    /// Counters reset on process restart or eviction from the diagnostics'
    /// own LRU (at most 512 repositories).
    pub fn overlap_cache_stats(&self) -> OverlapCacheStats {
        overlap_cache()
            .stats
            .get(&self.root)
            .map(|(stats, _)| *stats)
            .unwrap_or_default()
    }

    /// What a person or a fixer agent needs to resolve a conflicted lane:
    /// each conflicted file's regions (base, trunk, lane), both sides'
    /// diffs, and the trunk changes behind the other side. Empty `files`
    /// and `other` when the lane has no conflicts.
    pub async fn conflict_context(&self, lane_name: &str) -> Result<ConflictContext> {
        let (repo, commit, lane) = self.lane_commit(lane_name).await?;
        let trunk = self.trunk_commit(&repo).await?;
        let store = repo.store().clone();
        let tree = commit.tree();
        let intent = if lane.intent.trim().is_empty() {
            commit.description().trim().to_owned()
        } else {
            lane.intent.clone()
        };
        let mut context = ConflictContext {
            lane: lane_name.to_owned(),
            intent,
            lane_path: lane.path.clone(),
            trunk_commit_id: trunk.id().hex(),
            files: Vec::new(),
            other: Vec::new(),
        };
        let mut found: Vec<(RepoPathBuf, jj_lib::backend::MergedTreeValue)> = Vec::new();
        let mut conflicts = tree.conflicts();
        while let Some((path, value)) = conflicts.next().await {
            found.push((path, value.ctx("reading conflict")?));
        }
        drop(conflicts);
        for (path, value) in found {
            let name = path.as_internal_file_string().to_owned();
            let file = try_materialize_file_conflict_value(&store, &path, &value, tree.labels())
                .await
                .ctx("reading conflicted file")?;
            let Some(file) = file.filter(|f| {
                f.contents.num_sides() == 2 && !f.contents.iter().any(|c| c.contains(&0))
            }) else {
                context.other.push(name);
                continue;
            };
            let base = file.contents.get_remove(0).expect("two sides have a base");
            let ours = file.contents.get_add(0).expect("two sides");
            let theirs = file.contents.get_add(1).expect("two sides");
            let mut hunks = Vec::new();
            if let MergeResult::Conflict(parts) =
                files::merge_hunks(&file.contents, store.merge_options())
            {
                for part in parts.iter().filter(|p| !p.is_resolved()) {
                    hunks.push(ConflictHunk {
                        base: lossy(part.get_remove(0).map_or(&[][..], |b| b.as_ref())),
                        trunk: lossy(part.get_add(0).map_or(&[][..], |b| b.as_ref())),
                        lane: lossy(part.get_add(1).map_or(&[][..], |b| b.as_ref())),
                    });
                }
            }
            let base_id = file.ids.get_remove(0).cloned().flatten();
            let trunk_changes = self
                .trunk_changes_since(&repo, &trunk, &path, base_id.as_ref())
                .await?;
            context.files.push(ConflictFile {
                trunk_diff: unified(&name, base, ours),
                lane_diff: unified(&name, base, theirs),
                path: name,
                hunks,
                trunk_changes,
            });
        }
        Ok(context)
    }

    /// Trunk commits (first-parent line, newest first) that changed `path`,
    /// back to the one where it had `base` (its content at the lane's base).
    async fn trunk_changes_since(
        &self,
        repo: &Arc<ReadonlyRepo>,
        trunk: &Commit,
        path: &RepoPath,
        base: Option<&FileId>,
    ) -> Result<Vec<TrunkChange>> {
        let mut out = Vec::new();
        let mut current = trunk.clone();
        let mut value = file_id(&current.tree().path_value(path).await.ctx("reading trunk")?);
        for _ in 0..TRUNK_WALK_LIMIT {
            if value.as_ref().is_ok_and(|id| id.as_ref() == base) {
                break;
            }
            let Some(parent_id) = current.parent_ids().first().cloned() else {
                break;
            };
            let parent = repo
                .store()
                .get_commit_async(&parent_id)
                .await
                .ctx("reading trunk history")?;
            let parent_value = file_id(&parent.tree().path_value(path).await.ctx("reading trunk")?);
            if parent_value != value {
                let commit_id = current.id().hex();
                let landing = self.meta.landing_for_commit(&commit_id).ok().flatten();
                out.push(TrunkChange {
                    lane: landing.as_ref().map(|l| l.lane.clone()),
                    intent: landing
                        .map(|l| l.intent)
                        .filter(|i| !i.trim().is_empty())
                        .unwrap_or_else(|| {
                            current
                                .description()
                                .lines()
                                .next()
                                .unwrap_or("")
                                .to_owned()
                        }),
                    commit_id,
                });
            }
            current = parent;
            value = parent_value;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> MergeOptions {
        MergeOptions {
            hunk_level: files::FileMergeHunkLevel::Line,
            same_change: jj_lib::merge::SameChange::Accept,
        }
    }

    fn union(base: &str, ours: &str, theirs: &str) -> String {
        let merge = Merge::from_vec(vec![ours, base, theirs]);
        String::from_utf8(union_content(&merge, &options())).unwrap()
    }

    #[test]
    fn union_keeps_both_appends() {
        assert_eq!(
            union("a\nb\n", "a\nb\nfrom trunk\n", "a\nb\nfrom lane\n"),
            "a\nb\nfrom trunk\nfrom lane\n"
        );
        // Same addition on both sides: once.
        assert_eq!(union("a\n", "a\nx\n", "a\nx\n"), "a\nx\n");
        // No trailing newline on trunk's side.
        assert_eq!(union("a\n", "a\nt", "a\nl\n"), "a\nt\nl\n");
        // Edits elsewhere merge as usual.
        assert_eq!(
            union("a\nb\nc\n", "A\nb\nc\nt\n", "a\nb\nc\nl\n"),
            "A\nb\nc\nt\nl\n"
        );
    }

    #[test]
    fn overlapping_line_ranges() {
        let base = "1\n2\n3\n4\n5\n6\n7\n8\n";
        // Both edit line 3 (one also line 4).
        assert_eq!(
            overlapping_lines(
                base.as_bytes(),
                b"1\n2\nA\nB\n5\n6\n7\n8\n",
                b"1\n2\nC\n4\n5\n6\n7\n8\n"
            ),
            vec![LineRange { start: 3, end: 4 }]
        );
        // Far apart: nothing.
        assert!(
            overlapping_lines(
                base.as_bytes(),
                b"X\n2\n3\n4\n5\n6\n7\n8\n",
                b"1\n2\n3\n4\n5\n6\n7\nY\n"
            )
            .is_empty()
        );
        // Both append at the end.
        assert_eq!(
            overlapping_lines(
                base.as_bytes(),
                b"1\n2\n3\n4\n5\n6\n7\n8\na\n",
                b"1\n2\n3\n4\n5\n6\n7\n8\nb\n"
            ),
            vec![LineRange { start: 9, end: 9 }]
        );
    }

    #[test]
    fn changed_line_ranges() {
        let base = b"1\n2\n3\n4\n";
        // Replaced line 2 (0-based 1).
        assert_eq!(changed_ranges(base, b"1\nX\n3\n4\n"), vec![(1, 2)]);
        // Inserted before line 3: an empty range there.
        assert_eq!(changed_ranges(base, b"1\n2\nnew\n3\n4\n"), vec![(2, 2)]);
        // Deleted lines 1-2, and changed a last line with no newline.
        assert_eq!(changed_ranges(base, b"3\n4"), vec![(0, 2), (3, 4)]);
        // From and to nothing.
        assert_eq!(changed_ranges(b"", b"a\nb\n"), vec![(0, 0)]);
        assert_eq!(changed_ranges(base, b""), vec![(0, 4)]);
        assert!(changed_ranges(base, base).is_empty());
    }

    #[test]
    fn line_ranges_match_the_previous_unified_diff() {
        // Repeated/blank lines, CRLF, words shared inside changed lines,
        // Unicode and missing final newlines exercise the old refinement.
        let mut texts = vec![String::new()];
        for _ in 0..3 {
            let previous = texts.clone();
            for prefix in previous {
                for line in ["\n", "a\n", "a b\n", "a c\r\n", "é\n"] {
                    texts.push(format!("{prefix}{line}"));
                }
            }
        }
        texts.sort();
        texts.dedup();
        texts.extend(texts.clone().into_iter().map(|mut text| {
            text.pop();
            text
        }));
        for base in &texts {
            for after in &texts {
                let previous: Vec<_> = unified_diff_hunks(
                    Diff::new(base.as_bytes().into(), after.as_bytes().into()),
                    0,
                    LineCompareMode::Exact,
                )
                .into_iter()
                .map(|h| (h.left_line_range.start, h.left_line_range.end))
                .collect();
                assert_eq!(
                    changed_ranges(base.as_bytes(), after.as_bytes()),
                    previous,
                    "base={base:?}, after={after:?}"
                );
            }
        }
    }

    #[test]
    fn binary_and_big_files_are_not_line_diffed() {
        assert!(line_diffable(b"plain text\n"));
        assert!(line_diffable("caf\u{e9}\n".as_bytes()));
        assert!(!line_diffable(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        // Latin-1, not UTF-8.
        assert!(!line_diffable(b"caf\xe9\n"));
        let big = "x\n".repeat(OVERLAP_DIFF_LIMIT / 2 + 1);
        assert!(!line_diffable(big.as_bytes()));
    }

    #[test]
    fn cache_forgets_the_least_recently_used_pair() {
        let key = |n: usize| {
            let id = CommitId::new(n.to_le_bytes().to_vec());
            (PathBuf::from("/repo"), id.clone(), id.clone(), id)
        };
        let mut cache = OverlapCache::default();
        for n in 0..OVERLAP_CACHE_SIZE {
            cache.put(key(n), Vec::new());
        }
        // Use pair 0, then add one more: pair 1 is now the oldest and goes.
        assert!(cache.get(&key(0)).is_some());
        cache.put(key(OVERLAP_CACHE_SIZE), Vec::new());
        assert_eq!(cache.entries.len(), OVERLAP_CACHE_SIZE);
        assert!(cache.get(&key(0)).is_some());
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(OVERLAP_CACHE_SIZE)).is_some());
        let stats = cache.stats[&PathBuf::from("/repo")].0;
        assert_eq!((stats.hits, stats.misses), (3, 1));
    }

    #[test]
    fn cache_statistics_are_bounded_too() {
        let key = |n| {
            let id = CommitId::new(vec![1]);
            (
                PathBuf::from(format!("/repo-{n}")),
                id.clone(),
                id.clone(),
                id,
            )
        };
        let mut cache = OverlapCache::default();
        for n in 0..OVERLAP_CACHE_SIZE {
            assert!(cache.get(&key(n)).is_none());
            cache.put(key(n), Vec::new());
        }
        assert!(cache.get(&key(0)).is_some());
        assert!(cache.get(&key(OVERLAP_CACHE_SIZE)).is_none());
        cache.put(key(OVERLAP_CACHE_SIZE), Vec::new());
        assert_eq!(cache.entries.len(), OVERLAP_CACHE_SIZE);
        assert_eq!(cache.stats.len(), OVERLAP_CACHE_SIZE);
        assert!(cache.stats.contains_key(&key(0).0));
        assert!(!cache.stats.contains_key(&key(1).0));
        assert!(cache.stats.contains_key(&key(OVERLAP_CACHE_SIZE).0));
    }

    #[test]
    fn describes_files() {
        let overlap = LaneOverlap {
            lanes: vec!["a".into(), "b".into()],
            files: vec![
                OverlapFile {
                    path: "x.rs".into(),
                    lines: vec![
                        LineRange { start: 3, end: 4 },
                        LineRange { start: 9, end: 9 },
                    ],
                },
                OverlapFile {
                    path: "y.rs".into(),
                    lines: vec![],
                },
            ],
        };
        assert_eq!(overlap.describe_files(), "x.rs:3-4,9, y.rs");
        assert_eq!(overlap.other("a"), "b");
        assert_eq!(overlap.other("b"), "a");
    }
}
