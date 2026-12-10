//! Paths that differ only by case, on a file system that ignores case
//! (L132): they're frozen.
//!
//! On APFS and NTFS (case-insensitive by default) `a/Foo.h` and `a/foo.h`
//! are one file, so a checkout holds only one of them, and folders collide
//! the same way (`Dir/one.txt` and `dir/two.txt` share one folder on disk),
//! as do a file and a folder (`Foo` and `foo/child`). What a snapshot sees
//! there can't be told apart from real edits: the twin that isn't on disk
//! looks deleted, a file in the other spelling's folder looks renamed.
//! Earlier versions tried to infer which of those changes were real; every
//! review found another case where the inference lost a change. So the rule
//! is now strict and simple:
//!
//! - The colliding groups come from trunk's tracked paths alone: entries of
//!   one folder whose names are equal after case folding ([`fold`]). Every
//!   tracked path at or under such an entry is **frozen**, and so is any
//!   path whose folded form falls inside one ([`Frozen`]).
//! - A snapshot never records a change to a frozen path: [`freeze`] puts
//!   trunk's version of every frozen path back, and leaves out new ones.
//! - What's on disk under frozen paths is still compared with trunk, so an
//!   edit there is reported (`pons status`) and landing refuses it, never
//!   silently drops it. Only an explicit flag lands without such edits.
//!
//! Case-sensitive file systems never get here, and nor do trees without
//! colliding names: nothing is frozen there.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures::StreamExt as _;
use jj_lib::backend::{MergedTreeValue, TreeValue};
use jj_lib::matchers::{Matcher, Visit, VisitDirs, VisitFiles};
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::repo_path::{RepoPath, RepoPathBuf, RepoPathComponent};
use jj_lib::tree::Tree;

use crate::error::{Context, Result};

/// Whether the file system holding `dir` ignores case, probed once per
/// folder for the life of the process (a folder doesn't change volumes).
/// Fails closed: "doesn't ignore case" turns freezing off, so only a probe
/// that answers says so. When the probe can't write (a read-only `.jj`),
/// names already there are looked up in the other case instead; when that
/// can't tell either, the answer is "ignores case" (and isn't remembered):
/// freezing paths that needn't be is loud, losing them isn't.
pub(crate) fn ignores_case(dir: &Path) -> bool {
    ignores_case_with(dir, &pons_platform::fs::ignores_case)
}

/// The answers [`ignores_case`] remembers, by folder.
static PROBED: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);

/// Forget whether the file system holding `dir` ignores case, so the next
/// look probes it again (tests that change what the probe can do).
#[doc(hidden)]
pub fn forget_case_probe(dir: &Path) {
    if let Some(probed) = PROBED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        probed.remove(dir);
    }
}

/// [`ignores_case`] with the writing probe given, so tests can fail it.
fn ignores_case_with(dir: &Path, write_probe: &dyn Fn(&Path) -> std::io::Result<bool>) -> bool {
    let mut probed = PROBED.lock().unwrap_or_else(|e| e.into_inner());
    let probed = probed.get_or_insert_with(HashMap::new);
    if let Some(&known) = probed.get(dir) {
        return known;
    }
    // Probe inside `.jj`: same volume, and a snapshot running meanwhile
    // (another process's) never sees the probe file there.
    let jj = dir.join(".jj");
    let probe_in = if jj.is_dir() { &jj } else { dir };
    let answer = match write_probe(probe_in) {
        Ok(answer) => Some(answer),
        Err(_) => pons_platform::fs::ignores_case_read_only(probe_in)
            .or_else(|| pons_platform::fs::ignores_case_read_only(dir)),
    };
    match answer {
        Some(answer) => {
            probed.insert(dir.to_owned(), answer);
            answer
        }
        None => true,
    }
}

/// How names compare on a file system that ignores case: Unicode full case
/// folding, as APFS does (`ß.txt` and `ss.txt`, `ſ.txt` and `S.txt`, `ς.txt`
/// and `Σ.txt` are one file there). NTFS compares upper cases, which equates
/// no names full folding keeps apart (the table adds dotless i for that).
/// Folding a little too much only freezes a little more, loudly. Names that
/// differ only in Unicode normalization (NFC/NFD) aren't equated here.
pub(crate) fn fold(name: &str) -> Cow<'_, str> {
    // Most names are lower-case ASCII already.
    if name
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        return Cow::Borrowed(name);
    }
    let mut folded = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii() {
            folded.push(c.to_ascii_lowercase());
        } else {
            match crate::case_fold_table::FULL.binary_search_by_key(&c, |&(from, _)| from) {
                Ok(i) => folded.push_str(crate::case_fold_table::FULL[i].1),
                Err(_) => folded.push(c),
            }
        }
    }
    Cow::Owned(folded)
}

/// The frozen paths of a tree: those at or under a colliding entry, by
/// folded form, so a path in any spelling is caught. A jj matcher, so trees
/// can be walked and restored through it.
#[derive(Debug, Clone)]
pub(crate) struct Frozen {
    /// The colliding entries, for people: each group's names, sorted, with
    /// a `/` after folders (`["Dir/", "dir/"]`, `["a/Foo.h", "a/foo.h"]`).
    pub groups: Vec<Vec<String>>,
    /// The folded paths of the colliding entries (`dir`, `a/foo.h`).
    roots: HashSet<String>,
    /// The folded paths of the folders above them (`a`).
    above: HashSet<String>,
}

impl Frozen {
    /// None when there's nothing to freeze.
    fn new(groups: Vec<Vec<String>>) -> Option<Self> {
        if groups.is_empty() {
            return None;
        }
        let mut roots = HashSet::new();
        let mut above = HashSet::new();
        for path in groups.iter().flatten() {
            let mut key = String::new();
            for (i, name) in path.trim_end_matches('/').split('/').enumerate() {
                if i > 0 {
                    above.insert(key.clone());
                    key.push('/');
                }
                key.push_str(&fold(name));
            }
            roots.insert(key);
        }
        Some(Self {
            groups,
            roots,
            above,
        })
    }

    /// Whether `path` is frozen: some folded prefix of it (or all of it) is
    /// a colliding entry's.
    pub fn covers(&self, path: &RepoPath) -> bool {
        let mut key = String::new();
        for component in path.components() {
            if !key.is_empty() {
                key.push('/');
            }
            key.push_str(&fold(component.as_internal_str()));
            if self.roots.contains(&key) {
                return true;
            }
        }
        false
    }
}

impl Matcher for Frozen {
    fn matches(&self, file: &RepoPath) -> bool {
        self.covers(file)
    }

    fn visit(&self, dir: &RepoPath) -> Visit {
        let all = Visit::Specific {
            dirs: VisitDirs::All,
            files: VisitFiles::All,
        };
        if dir.is_root() {
            return all;
        }
        if self.covers(dir) {
            return Visit::AllRecursively;
        }
        if self.above.contains(&folded(dir)) {
            all
        } else {
            Visit::Nothing
        }
    }
}

/// `path` folded, component by component, joined with `/`.
fn folded(path: &RepoPath) -> String {
    path.components()
        .map(|c| fold(c.as_internal_str()))
        .collect::<Vec<_>>()
        .join("/")
}

/// What's frozen in `tree` (normally trunk) for the checkout at `root`:
/// None on a file system that keeps case apart, or when nothing collides.
pub(crate) async fn frozen(tree: &MergedTree, root: &Path) -> Result<Option<Frozen>> {
    if !ignores_case(root) {
        return Ok(None);
    }
    Ok(Frozen::new(fold_groups(tree).await?))
}

/// What [`freeze`] made of a snapshot.
pub(crate) struct Freeze {
    /// The snapshot's tree with trunk's version of every frozen path.
    pub tree: MergedTree,
    /// Frozen paths whose contents on disk trunk can't account for: edits
    /// that won't be recorded. Sorted. Empty when no checkout was given.
    pub edits: Vec<String>,
}

/// Put `trunk`'s version of every frozen path into the snapshot tree `raw`
/// (and leave out frozen paths trunk lacks), and, when `raw` was taken of
/// the checkout at `disk`, list the edits there under frozen paths that
/// this drops.
pub(crate) async fn freeze(
    trunk: &MergedTree,
    raw: &MergedTree,
    frozen: &Frozen,
    disk: Option<&Path>,
) -> Result<Freeze> {
    let ours = frozen_entries(trunk, frozen).await?;
    let on_disk_now = frozen_entries(raw, frozen).await?;
    let edits = match disk {
        Some(root) => unexplained(&ours, &on_disk_now, &|path| probe(root, path)),
        None => Vec::new(),
    };
    let disk = on_disk_now;
    let in_trunk: HashMap<&RepoPath, &MergedTreeValue> =
        ours.iter().map(|(p, v)| (p.as_ref(), v)).collect();
    let on_disk: HashMap<&RepoPath, &MergedTreeValue> =
        disk.iter().map(|(p, v)| (p.as_ref(), v)).collect();
    let mut builder = MergedTreeBuilder::new(raw.clone());
    let mut fits = true;
    for (path, _) in &disk {
        if !in_trunk.contains_key(path.as_ref()) {
            builder.set_or_remove(path.clone(), None);
        }
    }
    for (path, value) in &ours {
        if on_disk.get(path.as_ref()) != Some(&value) {
            fits &= builder
                .set_or_remove_merge(path.clone(), value.clone())
                .is_ok();
        }
    }
    let tree = if fits {
        builder.write_tree().await
    } else {
        // A conflicted trunk value with another number of sides than the
        // snapshot's: merge the trees instead.
        jj_lib::rewrite::restore_tree(trunk, raw, "trunk".into(), "working copy".into(), frozen)
            .await
    }
    .ctx("freezing paths that differ only by case")?;
    Ok(Freeze { tree, edits })
}

/// The frozen paths `to` changes relative to `from`, in path order.
pub(crate) async fn changes(
    from: &MergedTree,
    to: &MergedTree,
    frozen: &Frozen,
) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    let mut diff = from.diff(to, frozen);
    while let Some(entry) = diff.next().await {
        entry.values.ctx("diffing frozen paths")?;
        changed.push(entry.path.as_internal_file_string().to_owned());
    }
    Ok(changed)
}

/// The frozen files of `tree`, with their values, in path order.
async fn frozen_entries(
    tree: &MergedTree,
    frozen: &Frozen,
) -> Result<Vec<(RepoPathBuf, MergedTreeValue)>> {
    let mut entries = Vec::new();
    let mut stream = tree.entries_matching(frozen);
    while let Some((path, value)) = stream.next().await {
        let value = value.ctx("reading frozen paths")?;
        if frozen.covers(&path) && value.is_present() {
            entries.push((path, value));
        }
    }
    Ok(entries)
}

/// What's at a path on disk, looked up by its exact name (so the file
/// system decides which names are one entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    /// Nothing by that name.
    Missing,
    /// A file (or link) sits where one of its folders would be.
    UnderFile,
    /// An entry: whether it's a folder, and which one it is.
    Entry {
        dir: bool,
        id: pons_platform::fs::FileId,
    },
    /// Couldn't look.
    Unknown,
}

/// What's at `path` in the checkout at `root`, by its exact name.
fn probe(root: &Path, path: &RepoPath) -> Probe {
    let at = |path: &RepoPath| path.to_fs_path(root).ok();
    let Some(fs_path) = at(path) else {
        return Probe::Unknown;
    };
    match std::fs::symlink_metadata(&fs_path) {
        Ok(meta) => match pons_platform::fs::id(&fs_path) {
            Ok(id) => Probe::Entry {
                dir: meta.is_dir(),
                id,
            },
            Err(_) => Probe::Unknown,
        },
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            // The nearest folder on the way that's there: a file instead?
            for above in path.ancestors().skip(1) {
                if above.is_root() {
                    break;
                }
                let Some(above) = at(above) else {
                    return Probe::Unknown;
                };
                match std::fs::symlink_metadata(above) {
                    Ok(meta) if meta.is_dir() => return Probe::Missing,
                    Ok(_) => return Probe::UnderFile,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {}
                    Err(_) => return Probe::Unknown,
                }
            }
            Probe::Missing
        }
        Err(_) => Probe::Unknown,
    }
}

/// The frozen paths where what's on disk (`disk`, from a snapshot) isn't
/// something a checkout of trunk's frozen paths (`ours`) could have left
/// there. On this file system a checkout leaves one entry per name the file
/// system equates, spelled and filled like one of trunk's paths of that
/// name (jj keeps the first it writes, git the name of the first and the
/// contents of the last), and a file where trunk has a folder of that name
/// or the other way round. So, by folded path:
/// - a path on disk is unexplained unless each of its names is one trunk
///   spells that folded prefix with, its contents are one of trunk's for
///   that folded path, and it's the same entry on disk as one of trunk's
///   paths there;
/// - each of trunk's paths is looked up on disk by its exact name
///   (`probe`), so the file system, not [`fold`], says which of trunk's
///   names are one entry there (folding equates `I` and dotless `ı`, APFS
///   doesn't). Nothing by that name is an edit (a deletion). A file there
///   must hold the contents of one of trunk's paths that are that same
///   entry; a folder there must be one of trunk's folders of that name.
///   Each folder on the way is looked up by its exact name too: a file in
///   place of one must be the same entry as one of trunk's files (never
///   just a file whose name folds alike, with the same contents).
///
/// Anything else is an edit. An edit that turns a file into exactly the
/// contents of a twin the file system equates with it, or into another of
/// trunk's spellings of it, can't be seen, and loses nothing trunk doesn't
/// already hold.
fn unexplained(
    ours: &[(RepoPathBuf, MergedTreeValue)],
    disk: &[(RepoPathBuf, MergedTreeValue)],
    probe: &dyn Fn(&RepoPath) -> Probe,
) -> Vec<String> {
    // Each path looked up once.
    let probed = std::cell::RefCell::new(HashMap::<RepoPathBuf, Probe>::new());
    let look = |path: &RepoPath| -> Probe {
        if let Some(&known) = probed.borrow().get(path) {
            return known;
        }
        let found = probe(path);
        probed.borrow_mut().insert(path.to_owned(), found);
        found
    };
    // Folded prefix → the names trunk spells it with.
    let mut spellings: HashMap<String, HashSet<&str>> = HashMap::new();
    // Folded path → trunk's paths and values there.
    let mut classes: BTreeMap<String, Vec<(&RepoPath, &MergedTreeValue)>> = BTreeMap::new();
    // Folded path of each of trunk's folders → its spellings, in full.
    let mut their_folders: HashMap<String, BTreeSet<RepoPathBuf>> = HashMap::new();
    for (path, value) in ours {
        let mut key = String::new();
        let mut prefix = RepoPathBuf::root();
        for component in path.components() {
            if !key.is_empty() {
                their_folders
                    .entry(key.clone())
                    .or_default()
                    .insert(prefix.clone());
                key.push('/');
            }
            prefix = prefix.join(component);
            key.push_str(&fold(component.as_internal_str()));
            spellings
                .entry(key.clone())
                .or_default()
                .insert(component.as_internal_str());
        }
        classes.entry(key).or_default().push((path, value));
    }
    // Whether the entry at `path` on disk is one of trunk's files there:
    // the same entry as one of trunk's paths of that folded path, looked up
    // by its exact name. Folding equates names the file system may not
    // (`I` and dotless `ı`), so only the file system's answer counts.
    let trunks_file = |path: &RepoPath, key: &str| match look(path) {
        Probe::Entry { dir: false, id } => classes.get(key).is_some_and(|theirs| {
            theirs.iter().any(
                |(p, _)| matches!(look(p), Probe::Entry { dir: false, id: other } if other == id),
            )
        }),
        _ => false,
    };
    let mut edits = BTreeSet::new();
    // Folded path → the snapshot's paths and values there.
    let mut on_disk: HashMap<String, Vec<(&RepoPath, &MergedTreeValue)>> = HashMap::new();
    for (path, value) in disk {
        let mut key = String::new();
        let mut spelled = true;
        for component in path.components() {
            if !key.is_empty() {
                key.push('/');
            }
            key.push_str(&fold(component.as_internal_str()));
            spelled &= spellings
                .get(&key)
                .is_some_and(|names| names.contains(component.as_internal_str()));
        }
        let filled = classes
            .get(&key)
            .is_some_and(|theirs| theirs.iter().any(|(_, v)| *v == value));
        if !(spelled && filled && trunks_file(path, &key)) {
            edits.insert(path.as_internal_file_string().to_owned());
        }
        on_disk.entry(key).or_default().push((path, value));
    }
    // The folders on the way to one of trunk's paths, by exact name, from
    // the top: None when each is a folder (or the path stops being there);
    // Some(true) when a file sits in place of one and it's one of trunk's
    // files that the file system equates with that folder (as a checkout
    // leaves `Foo` for `foo/child`); Some(false) for anything else: a
    // folder trunk tracks turned into a file, or a lookup that failed.
    let blocked = |path: &RepoPath| -> Option<bool> {
        let mut above: Vec<&RepoPath> = path.ancestors().skip(1).filter(|a| !a.is_root()).collect();
        above.reverse();
        for folder in above {
            match look(folder) {
                Probe::Entry { dir: true, .. } => {}
                Probe::Entry { dir: false, .. } => {
                    return Some(trunks_file(folder, &folded(folder)));
                }
                Probe::Missing => return None,
                Probe::UnderFile | Probe::Unknown => return Some(false),
            }
        }
        None
    };
    // Already named by its spelling on disk.
    let named = edits.clone();
    for (key, theirs) in &classes {
        let mut missing = false;
        for &(path, _) in theirs {
            let explained = match blocked(path) {
                Some(twin) => twin,
                None => match look(path) {
                    // Several of trunk's names gone may be one entry gone:
                    // named once.
                    Probe::Missing => std::mem::replace(&mut missing, true),
                    // A file on the way the walk above didn't find.
                    Probe::UnderFile | Probe::Unknown => false,
                    Probe::Entry { dir, id } => {
                        // Trunk's names (and the snapshot's) that are this
                        // entry.
                        let same = |p: &RepoPath| matches!(look(p), Probe::Entry { id: other, .. } if other == id);
                        if dir {
                            their_folders
                                .get(key)
                                .is_some_and(|spelled| spelled.iter().any(|p| same(p)))
                        } else {
                            let values: Vec<&MergedTreeValue> = theirs
                                .iter()
                                .filter(|(p, _)| same(p))
                                .map(|(_, v)| *v)
                                .collect();
                            let here: Vec<_> = on_disk
                                .get(key)
                                .into_iter()
                                .flatten()
                                .filter(|(p, _)| same(p))
                                .collect();
                            // An entry already named as an edit isn't named
                            // again by trunk's spelling.
                            here.iter()
                                .any(|(p, _)| named.contains(p.as_internal_file_string()))
                                || (!here.is_empty()
                                    && here.iter().all(|(_, v)| values.contains(v)))
                        }
                    }
                },
            };
            if !explained {
                edits.insert(path.as_internal_file_string().to_owned());
            }
        }
    }
    edits.into_iter().collect()
}

/// Where a checkout keeps its unrecorded edits under frozen paths, as of
/// its last snapshot.
fn edits_file(root: &Path) -> PathBuf {
    root.join(".jj").join("pons-frozen-edits.json")
}

/// Remember the unrecorded edits under frozen paths of the checkout at
/// `root` (none: forget them). Status, landing and checkouts read them, so
/// failing to is an error: never "no edits".
pub(crate) fn save_edits(root: &Path, edits: &[String]) -> Result<()> {
    let file = edits_file(root);
    let failed = |e: std::io::Error| {
        crate::error::Error::Invalid(format!(
            "can't tell whether frozen paths changed: couldn't record the edits under them in \
             {}: {e}",
            file.display()
        ))
    };
    if edits.is_empty() {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(e)),
            _ => Ok(()),
        };
    }
    let json = serde_json::to_vec(edits).map_err(|e| failed(std::io::Error::other(e)))?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(failed)?;
    std::fs::rename(&tmp, &file).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        failed(e)
    })
}

/// The unrecorded edits under frozen paths the last snapshot of the
/// checkout at `root` found. An unreadable record is an error, never "no
/// edits".
pub(crate) fn saved_edits(root: &Path) -> Result<Vec<String>> {
    let file = edits_file(root);
    let failed = |e: String| {
        crate::error::Error::Invalid(format!(
            "can't tell whether frozen paths changed: couldn't read the record of edits under \
             them, {}: {e}",
            file.display()
        ))
    };
    match std::fs::read(&file) {
        Ok(json) => serde_json::from_slice(&json).map_err(|e| failed(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(failed(e.to_string())),
    }
}

/// Refuse to check out `to` in the checkout at `root` (on `from`, its last
/// snapshot) when it has edits under frozen paths that no snapshot recorded
/// and the checkout changes frozen paths: it would overwrite them, and they
/// exist nowhere else. A checkout only writes the paths it changes, so
/// otherwise they stay on disk. `doing` says what for ("sync lane x").
pub(crate) async fn refuse_overwrite(
    repo: &dyn jj_lib::repo::Repo,
    root: &Path,
    doing: &str,
    from: &jj_lib::commit::Commit,
    to: &MergedTree,
) -> Result<()> {
    if !ignores_case(root) {
        return Ok(());
    }
    let edits = saved_edits(root)
        .map_err(|e| crate::error::Error::Invalid(format!("can't {doing}: {e}")))?;
    if edits.is_empty() {
        return Ok(());
    }
    let mut parents = Vec::new();
    for id in from.parent_ids() {
        parents.push(
            repo.store()
                .get_commit_async(id)
                .await
                .ctx("reading parent")?,
        );
    }
    let trunk = jj_lib::rewrite::merge_commit_trees(repo, &parents)
        .await
        .ctx("merging parents")?;
    // Edits recorded against frozen paths this trunk doesn't have: can't
    // tell what the checkout touches, so it touches them.
    let touched = match frozen(&trunk, root).await? {
        Some(frozen) => changes(&from.tree(), to, &frozen).await?,
        None => edits.clone(),
    };
    if touched.is_empty() {
        return Ok(());
    }
    Err(crate::error::Error::Invalid(format!(
        "can't {doing}: it would overwrite {} under frozen paths that no snapshot recorded ({}), \
         since it changes frozen paths ({}). Nothing was changed. Those paths differ only by \
         case and this file system ignores case, so Pons can't keep those edits; copy them \
         somewhere safe and undo them, or make them on a case-sensitive file system",
        match edits.len() {
            1 => "an edit".to_owned(),
            n => format!("{n} edits"),
        },
        edits.join(", "),
        touched.join(", "),
    )))
}

/// The groups of entries in `tree` whose names fold alike, each sorted, in
/// path order, with a `/` after folders.
async fn fold_groups(tree: &MergedTree) -> Result<Vec<Vec<String>>> {
    // Lanes mostly start from the same trunk, so remember the last few
    // answers: a tree's id names its contents, in any repo.
    static SEEN: Mutex<Vec<(String, Vec<Vec<String>>)>> = Mutex::new(Vec::new());
    let key = crate::fsmonitor::tree_key(tree);
    if let Some((_, groups)) = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == key)
    {
        return Ok(groups.clone());
    }
    let groups = walk_fold_groups(tree).await?;
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() >= 8 {
        seen.remove(0);
    }
    seen.push((key, groups.clone()));
    Ok(groups)
}

async fn walk_fold_groups(tree: &MergedTree) -> Result<Vec<Vec<String>>> {
    let roots: Vec<Tree> = tree
        .trees()
        .await
        .ctx("reading tree")?
        .into_iter()
        .collect();
    let mut groups = Vec::new();
    // Each folder with its trees (one per side of a conflict), so no
    // folder is looked up from the root again.
    let mut dirs = vec![(RepoPathBuf::root(), roots)];
    while let Some((dir, trees)) = dirs.pop() {
        // Folded name → the names (and whether each is a folder).
        let mut by_fold: HashMap<Cow<'_, str>, BTreeMap<&str, bool>> = HashMap::new();
        let mut subdirs: BTreeMap<&RepoPathComponent, Vec<Tree>> = BTreeMap::new();
        for tree in &trees {
            for entry in tree.entries_non_recursive() {
                let name = entry.name();
                let is_dir = matches!(entry.value(), TreeValue::Tree(_));
                *by_fold
                    .entry(fold(name.as_internal_str()))
                    .or_default()
                    .entry(name.as_internal_str())
                    .or_default() |= is_dir;
                if is_dir && let Some(sub) = tree.sub_tree(name).await.ctx("reading tree")? {
                    subdirs.entry(name).or_default().push(sub);
                }
            }
        }
        for group in by_fold.into_values().filter(|g| g.len() > 1) {
            let mut group = group
                .into_iter()
                .map(|(name, is_dir)| {
                    let path = dir.join(RepoPathComponent::new(name).ctx("path")?);
                    let mut path = path.as_internal_file_string().to_owned();
                    if is_dir {
                        path.push('/');
                    }
                    Ok(path)
                })
                .collect::<Result<Vec<_>>>()?;
            group.sort();
            groups.push(group);
        }
        for (name, trees) in subdirs {
            dirs.push((dir.join(name), trees));
        }
    }
    groups.sort();
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jj_lib::backend::FileId;
    use jj_lib::merge::Merge;

    #[test]
    fn folds_as_case_insensitive_file_systems_do() {
        // Each pair opens one file on APFS (probed on macOS 27).
        for (a, b) in [
            ("Foo.h", "foo.h"),
            ("S.txt", "\u{17f}.txt"),
            ("\u{3a3}", "\u{3c2}"),
            ("K", "\u{212a}"),
            ("\u{df}", "ss"),
            ("\u{1e9e}", "\u{df}"),
            ("\u{fb01}", "fi"),
            ("\u{1c5}", "\u{1c6}"),
            ("\u{2126}", "\u{3c9}"),
            ("\u{ab70}", "\u{13a0}"),
            ("\u{3d1}", "\u{3b8}"),
        ] {
            assert_eq!(fold(a), fold(b), "{a:?} {b:?}");
        }
        // And these are two files there.
        assert_ne!(fold("\u{130}"), fold("i"));
        assert_ne!(fold("a"), fold("b"));
    }

    #[test]
    fn the_table_is_sorted_for_binary_search() {
        let table = crate::case_fold_table::FULL;
        assert!(table.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(table.iter().all(|(c, _)| !c.is_ascii()));
    }

    fn path(p: &str) -> RepoPathBuf {
        RepoPathBuf::from_internal_string(p).unwrap()
    }

    #[test]
    fn frozen_covers_colliding_entries_in_any_spelling_and_nothing_else() {
        let frozen = Frozen::new(vec![
            vec!["Dir/".into(), "dir/".into()],
            vec!["a/Foo.h".into(), "a/foo.h".into()],
        ])
        .unwrap();
        for p in [
            "Dir/one.txt",
            "dir/two.txt",
            "DIR/new/deep",
            "a/FOO.H",
            "a/foo.h",
        ] {
            assert!(frozen.covers(&path(p)), "{p}");
            assert!(frozen.matches(&path(p)), "{p}");
        }
        for p in ["a/bar.h", "A/bar.h", "other.txt", "dirt/x", "a"] {
            assert!(!frozen.covers(&path(p)), "{p}");
        }
        assert_eq!(
            frozen.visit(&path("a")),
            Visit::Specific {
                dirs: VisitDirs::All,
                files: VisitFiles::All,
            }
        );
        assert_eq!(frozen.visit(&path("DIR")), Visit::AllRecursively);
        assert_eq!(frozen.visit(&path("b")), Visit::Nothing);
        assert!(Frozen::new(Vec::new()).is_none());
    }

    fn file(id: u8) -> MergedTreeValue {
        Merge::normal(TreeValue::File {
            id: FileId::new(vec![id]),
            executable: false,
            copy_id: jj_lib::backend::CopyId::placeholder(),
        })
    }

    fn entries(list: &[(&str, u8)]) -> Vec<(RepoPathBuf, MergedTreeValue)> {
        list.iter().map(|(p, id)| (path(p), file(*id))).collect()
    }

    /// Exact-name lookups in a checkout holding just `disk`, on a file
    /// system that equates names as `str::to_lowercase` does: like APFS,
    /// `Foo` and `foo` are one entry, `I` and dotless `ı` are two.
    fn apfs(disk: &[(RepoPathBuf, MergedTreeValue)]) -> impl Fn(&RepoPath) -> Probe {
        let mut ids: HashMap<String, (bool, u64)> = HashMap::new();
        for (p, _) in disk {
            let p = p.as_internal_file_string().to_lowercase();
            for (i, _) in p.match_indices('/') {
                let next = ids.len() as u64;
                ids.entry(p[..i].to_owned()).or_insert((true, next));
            }
            let next = ids.len() as u64;
            ids.entry(p).or_insert((false, next));
        }
        move |p: &RepoPath| {
            let p = p.as_internal_file_string().to_lowercase();
            if let Some(&(dir, inode)) = ids.get(&p) {
                return Probe::Entry {
                    dir,
                    id: pons_platform::fs::FileId { device: 1, inode },
                };
            }
            let on_the_way = p
                .match_indices('/')
                .any(|(i, _)| ids.get(&p[..i]).is_some_and(|(dir, _)| !dir));
            if on_the_way {
                Probe::UnderFile
            } else {
                Probe::Missing
            }
        }
    }

    fn edits(ours: &[(RepoPathBuf, MergedTreeValue)], disk: &[(&str, u8)]) -> Vec<String> {
        let disk = entries(disk);
        unexplained(ours, &disk, &apfs(&disk))
    }

    #[test]
    fn what_a_checkout_leaves_is_no_edit() {
        let ours = entries(&[("a/Foo.h", 1), ("a/foo.h", 2)]);
        // Either twin, and git's name-of-one-contents-of-the-other.
        for disk in [
            entries(&[("a/Foo.h", 1)]),
            entries(&[("a/foo.h", 2)]),
            entries(&[("a/Foo.h", 2)]),
        ] {
            assert!(unexplained(&ours, &disk, &apfs(&disk)).is_empty());
        }
        // Folders: the other spelling's files in the folder on disk.
        let ours = entries(&[("Dir/one.txt", 1), ("dir/two.txt", 2)]);
        let disk = entries(&[("Dir/one.txt", 1), ("Dir/two.txt", 2)]);
        assert!(unexplained(&ours, &disk, &apfs(&disk)).is_empty());
        // A file and a folder: either one on disk.
        let ours = entries(&[("Foo", 1), ("foo/child", 2)]);
        assert!(
            unexplained(
                &ours,
                &entries(&[("Foo", 1)]),
                &apfs(&entries(&[("Foo", 1)]))
            )
            .is_empty()
        );
        assert!(
            unexplained(
                &ours,
                &entries(&[("foo/child", 2)]),
                &apfs(&entries(&[("foo/child", 2)]))
            )
            .is_empty()
        );
    }

    #[test]
    fn edits_under_frozen_paths_are_found() {
        let ours = entries(&[("a/Foo.h", 1), ("a/foo.h", 2)]);
        // Changed contents, a new spelling, deleted, a new file.
        assert_eq!(edits(&ours, &[("a/foo.h", 3)]), ["a/foo.h"]);
        assert_eq!(edits(&ours, &[("a/FOO.h", 2)]), ["a/FOO.h"]);
        assert_eq!(edits(&ours, &[]), ["a/Foo.h"]);
        let ours = entries(&[("Dir/one.txt", 1), ("dir/two.txt", 2)]);
        let disk = entries(&[("Dir/one.txt", 1), ("Dir/new.txt", 9)]);
        assert_eq!(
            unexplained(&ours, &disk, &apfs(&disk)),
            ["Dir/new.txt", "dir/two.txt"]
        );
        // A file replaced by a folder, and the other way round.
        let ours = entries(&[("Dir/q", 1), ("dir/F", 2)]);
        let disk = entries(&[("Dir/q", 1), ("Dir/F/new", 3)]);
        assert_eq!(
            unexplained(&ours, &disk, &apfs(&disk)),
            ["Dir/F/new", "dir/F"]
        );
        let ours = entries(&[("Dir/q", 1), ("dir/F/child", 2)]);
        let disk = entries(&[("Dir/q", 1), ("Dir/F", 3)]);
        assert_eq!(
            unexplained(&ours, &disk, &apfs(&disk)),
            ["Dir/F", "dir/F/child"]
        );
    }

    #[test]
    fn distinct_entries_that_fold_alike_are_checked_one_by_one() {
        // APFS keeps `I` and dotless `ı` apart, folding doesn't (L132
        // review freeze-extra): the remaining one doesn't stand in for a
        // deleted or changed one.
        let ours = entries(&[("I", 1), ("\u{131}", 2)]);
        assert!(edits(&ours, &[("I", 1), ("\u{131}", 2)]).is_empty());
        assert_eq!(edits(&ours, &[("\u{131}", 2)]), ["I"]);
        assert_eq!(edits(&ours, &[("I", 1)]), ["\u{131}"]);
        assert_eq!(edits(&ours, &[("I", 2), ("\u{131}", 2)]), ["I"]);
        // A deleted folder too, and a file turned into a folder.
        let ours = entries(&[("I/x", 1), ("\u{131}/x", 2)]);
        assert_eq!(edits(&ours, &[("\u{131}/x", 2)]), ["I/x"]);
        let ours = entries(&[("I", 1), ("\u{131}/child", 2)]);
        assert!(edits(&ours, &[("I", 1), ("\u{131}/child", 2)]).is_empty());
        assert_eq!(
            edits(&ours, &[("I/new", 3), ("\u{131}/child", 2)]),
            ["I", "I/new"]
        );
    }

    #[test]
    fn a_folder_turned_into_a_file_is_checked_by_identity_not_folding() {
        // L132 recheck: `ı` (a folder) replaced by a file holding exactly
        // `I`'s contents. Folding equates the names, APFS keeps them apart,
        // so that file isn't `I`: the folder trunk tracks became a file.
        let ours = entries(&[("I", 1), ("\u{131}/child", 2)]);
        assert_eq!(
            edits(&ours, &[("I", 1), ("\u{131}", 1)]),
            ["\u{131}", "\u{131}/child"]
        );
        // And the other way round.
        let ours = entries(&[("I/child", 2), ("\u{131}", 1)]);
        assert_eq!(edits(&ours, &[("I", 1), ("\u{131}", 1)]), ["I", "I/child"]);
        // A file the file system equates with the folder still stands in
        // for it, as a checkout leaves it.
        let ours = entries(&[("Foo", 1), ("foo/child", 2)]);
        assert!(edits(&ours, &[("Foo", 1)]).is_empty());
        // A file in its place that no lookup can place: an edit.
        let disk = entries(&[("Foo", 1)]);
        let apfs = apfs(&disk);
        let unplaced = |p: &RepoPath| match p.as_internal_file_string() {
            "Foo" => Probe::Unknown,
            _ => apfs(p),
        };
        assert_eq!(unexplained(&ours, &disk, &unplaced), ["Foo", "foo/child"]);
    }

    #[test]
    fn a_case_probe_that_fails_never_says_case_is_kept_apart() {
        let failing = |_: &Path| -> std::io::Result<bool> {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        };
        // Nothing to look up instead: frozen, and not remembered.
        let tmp = tempfile::tempdir().unwrap();
        assert!(ignores_case_with(tmp.path(), &failing));
        assert!(!ignores_case_with(tmp.path(), &|_: &Path| Ok(false)));
        // Names already in `.jj`, looked up in the other case, answer as
        // the writing probe would.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".jj/repo")).unwrap();
        let truth = pons_platform::fs::ignores_case(tmp.path()).unwrap();
        assert_eq!(ignores_case_with(tmp.path(), &failing), truth);
    }

    #[test]
    fn a_lookup_that_fails_is_an_edit() {
        let ours = entries(&[("a/Foo.h", 1), ("a/foo.h", 2)]);
        let disk = entries(&[("a/Foo.h", 1)]);
        let unknown = |_: &RepoPath| Probe::Unknown;
        assert_eq!(unexplained(&ours, &disk, &unknown), ["a/Foo.h", "a/foo.h"]);
    }

    #[test]
    fn the_record_of_edits_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".jj")).unwrap();
        assert!(saved_edits(tmp.path()).unwrap().is_empty());
        save_edits(tmp.path(), &["a/foo.h".to_owned()]).unwrap();
        assert_eq!(saved_edits(tmp.path()).unwrap(), ["a/foo.h"]);
        save_edits(tmp.path(), &[]).unwrap();
        assert!(saved_edits(tmp.path()).unwrap().is_empty());
        // Something else where the record goes: neither saving nor reading
        // it says "no edits".
        std::fs::create_dir(edits_file(tmp.path())).unwrap();
        assert!(save_edits(tmp.path(), &["a/foo.h".to_owned()]).is_err());
        assert!(save_edits(tmp.path(), &[]).is_err());
        assert!(saved_edits(tmp.path()).is_err());
        std::fs::remove_dir(edits_file(tmp.path())).unwrap();
        std::fs::write(edits_file(tmp.path()), "not json").unwrap();
        assert!(saved_edits(tmp.path()).is_err());
    }
}
