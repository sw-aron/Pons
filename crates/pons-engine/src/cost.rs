//! What a lane costs on disk (`pons lane cost`): files, folders, bytes and
//! blocks in its folder, its build output separately, and the per-lane
//! bookkeeping (jj's stat cache, the lane's git index).
//!
//! Clones share blocks. A copy-on-write lane's files mostly share theirs
//! with the main checkout and other lanes, so the sizes the file system
//! reports per file (what `du` adds up) overstate what the lane really
//! takes. Where the file system can say how much of a file no other file
//! shares (APFS's private size), the report adds that up
//! ([`BlocksShared::Measured`]); where there are no clones (ext4, HFS+,
//! Windows, where Pons doesn't clone) allocated blocks are real
//! ([`BlocksShared::None`]); elsewhere (btrfs, XFS, ...) the report says it
//! can't tell ([`BlocksShared::Unknown`]) and allocated blocks are an
//! upper bound. None of these count the file system's own records for the
//! files (inodes, extent maps), which is what a clone of an unchanged file
//! costs: the file and folder counts stand for that.
//!
//! A file with several names (hard links; cargo makes them in `target/`)
//! counts once per name in the counts and data bytes, but its blocks count
//! once. Its private blocks only count where every name is in the measured
//! set: a name elsewhere keeps the blocks alive.
//!
//! A size that couldn't be read for some entry, or some lane, is absent
//! from the sum rather than added as zero: a figure that's there covers
//! everything it says it does.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::repo::PonsRepo;

/// Whether the file system lets the report see how much clones share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlocksShared {
    /// Private bytes are measured (APFS): blocks no other file shares.
    Measured,
    /// No clones on this file system: allocated bytes are what it takes.
    None,
    /// Clones may share blocks and the file system doesn't say how many:
    /// allocated bytes are an upper bound.
    Unknown,
}

/// Counts and sizes for a set of files. [`CostTally::empty`] is a
/// measured empty set; `Default` has no sizes (nothing measured), so that
/// adding it leaves the sum's sizes absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostTally {
    pub files: u64,
    pub folders: u64,
    /// Symbolic links (not followed).
    pub links: u64,
    /// The files' sizes added up (per name: a file with several names
    /// counts once for each).
    pub bytes: u64,
    /// Blocks allocated to them, shared ones counted in full, a file with
    /// several names once. Absent where the file system isn't asked
    /// (Windows) or some entry's couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocated_bytes: Option<u64>,
    /// Blocks no other file shares (APFS only): roughly what deleting them
    /// would free, file system metadata aside. A file with a name outside
    /// the set adds nothing. Absent where some file's couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_bytes: Option<u64>,
}

impl CostTally {
    /// A measured empty set: sizes zero, not absent.
    pub fn empty() -> Self {
        CostTally {
            allocated_bytes: Some(0),
            private_bytes: Some(0),
            ..Default::default()
        }
    }

    /// Files, folders and links: one file system entry (inode) each.
    pub fn entries(&self) -> u64 {
        self.files + self.folders + self.links
    }

    pub fn add(&mut self, other: &CostTally) {
        self.files += other.files;
        self.folders += other.folders;
        self.links += other.links;
        self.bytes += other.bytes;
        self.allocated_bytes = add_opt(self.allocated_bytes, other.allocated_bytes);
        self.private_bytes = add_opt(self.private_bytes, other.private_bytes);
    }

    /// Count one entry; `blocks` false for a file with several names,
    /// whose blocks are counted once, after the walk.
    fn count(
        &mut self,
        meta: &std::fs::Metadata,
        usage: &pons_platform::disk::Usage,
        blocks: bool,
    ) {
        let kind = meta.file_type();
        if kind.is_symlink() {
            self.links += 1;
        } else if kind.is_dir() {
            self.folders += 1;
        } else {
            self.files += 1;
            self.bytes += meta.len();
        }
        if !blocks {
            return;
        }
        self.allocated_bytes = add_opt(self.allocated_bytes, usage.allocated);
        if kind.is_file() {
            self.private_bytes = add_opt(self.private_bytes, usage.private);
        }
    }
}

/// Adds two figures, absent if either is: a sum that misses a part isn't
/// the sum.
fn add_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    Some(a?.saturating_add(b?))
}

/// One lane's cost on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCost {
    pub lane: String,
    pub path: String,
    /// The file system holding the lane (`apfs`, `ext4`, ...), where it can
    /// be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
    pub blocks_shared: BlocksShared,
    /// Everything in the lane folder except its `.git` file and `.jj`
    /// folder (the private folder and build output included).
    pub total: CostTally,
    /// The part of `total` that is build output: what the repo's cleanup
    /// rules (`pons lane-cleanup`) name, where git ignores it. Without sizes
    /// when build output couldn't be told apart.
    pub build_output: CostTally,
    /// The build output folders, relative to the lane.
    #[serde(default)]
    pub build_output_paths: Vec<String>,
    /// Why build output couldn't be told apart, when it couldn't (it's then
    /// counted in `total` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_output_unknown: Option<String>,
    /// jj's stat cache for the lane (`.jj/working_copy/tree_state`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_state_bytes: Option<u64>,
    /// The lane's git index (in the main repo's `.git/worktrees/<lane>/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_index_bytes: Option<u64>,
    /// Entries that couldn't be read (skipped, not counted).
    #[serde(default)]
    pub unreadable: u64,
    /// Entries on another file system (a mount inside the lane), not
    /// entered.
    #[serde(default)]
    pub other_filesystems: u64,
}

impl PonsRepo {
    /// Measure lane `name` on disk. Reads only; takes no lock (a lane that
    /// changes meanwhile gives a figure from somewhere in between).
    pub fn lane_cost(&self, name: &str) -> Result<LaneCost> {
        let mut t = crate::timing::Phases::new("lane cost");
        let lane = self.require_lane(name)?;
        let path = PathBuf::from(&lane.path);
        let patterns = self.config().lane_clean_paths();
        let (build, build_output_unknown) = match self.lane_root(name) {
            Ok(root) => {
                let plan = crate::clean::plan(&root, &patterns);
                (plan.items.into_iter().map(|i| i.path).collect(), None)
            }
            Err(why) => (Vec::new(), Some(why)),
        };
        t.mark("build output plan");
        let cost = measure(name, &path, build, build_output_unknown);
        t.mark("walk");
        Ok(cost)
    }
}

/// Measure the lane folder at `path`, `build` (relative, `/`-separated)
/// being its build output.
pub(crate) fn measure(
    name: &str,
    path: &Path,
    build: Vec<String>,
    build_output_unknown: Option<String>,
) -> LaneCost {
    let filesystem = pons_platform::disk::fs_name(path);
    let mut cost = LaneCost {
        lane: name.to_owned(),
        path: path.to_string_lossy().into_owned(),
        filesystem: filesystem.clone(),
        blocks_shared: BlocksShared::Unknown,
        total: CostTally::empty(),
        build_output: CostTally::empty(),
        build_output_paths: build.clone(),
        build_output_unknown,
        tree_state_bytes: file_len(&path.join(".jj").join("working_copy").join("tree_state")),
        git_index_bytes: git_dir(path).and_then(|d| file_len(&d.join("index"))),
        unreadable: 0,
        other_filesystems: 0,
    };
    let build: HashSet<PathBuf> = build.iter().map(PathBuf::from).collect();
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let device = pons_platform::disk::usage(path, &meta).device;
            let mut walk = Walk {
                build: &build,
                device,
                cost: &mut cost,
                linked: HashMap::new(),
            };
            walk.folder(path, Path::new(""), false);
            walk.add_linked();
        }
        _ => {
            cost.unreadable += 1;
            cost.total = CostTally::default();
            cost.build_output = CostTally::default();
        }
    }
    if cost.build_output_unknown.is_some() {
        cost.build_output = CostTally::default();
    }
    cost.blocks_shared =
        if cost.total.private_bytes.is_some() && filesystem.as_deref() == Some("apfs") {
            BlocksShared::Measured
        } else if cfg!(windows) || filesystem.as_deref().is_some_and(no_clones) {
            BlocksShared::None
        } else {
            BlocksShared::Unknown
        };
    if cost.blocks_shared != BlocksShared::Measured {
        cost.total.private_bytes = None;
        cost.build_output.private_bytes = None;
    }
    cost
}

/// File systems with no block sharing between files.
fn no_clones(fs: &str) -> bool {
    matches!(
        fs,
        "ext2" | "ext3" | "ext4" | "hfs" | "tmpfs" | "nfs" | "msdos" | "exfat" | "ntfs" | "cifs"
    )
}

struct Walk<'a> {
    build: &'a HashSet<PathBuf>,
    device: Option<u64>,
    cost: &'a mut LaneCost,
    /// Files with several names, by device and inode.
    linked: HashMap<(u64, u64), Linked>,
}

/// A file with several names, seen in the walk.
struct Linked {
    /// Names it has in all.
    links: u64,
    /// Names the walk met, and how many of them in build output.
    seen: u64,
    seen_in_build: u64,
    usage: pons_platform::disk::Usage,
}

/// Device, inode and number of names of a regular file with more than
/// one name.
#[cfg(unix)]
fn hard_linked(meta: &std::fs::Metadata) -> Option<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (meta.is_file() && meta.nlink() > 1).then(|| (meta.dev(), meta.ino(), meta.nlink()))
}

/// Windows isn't asked for blocks, so there's nothing to count once.
#[cfg(not(unix))]
fn hard_linked(_: &std::fs::Metadata) -> Option<(u64, u64, u64)> {
    None
}

impl Walk<'_> {
    /// Count the blocks of files with several names, once each. Private
    /// blocks count where every name was seen (in build output: every
    /// name inside it); otherwise deleting these names frees nothing.
    fn add_linked(&mut self) {
        for l in self.linked.values() {
            let private = |all_here: bool| {
                if all_here {
                    l.usage.private
                } else {
                    l.usage.private.map(|_| 0)
                }
            };
            let total = &mut self.cost.total;
            total.allocated_bytes = add_opt(total.allocated_bytes, l.usage.allocated);
            total.private_bytes = add_opt(total.private_bytes, private(l.seen >= l.links));
            if l.seen_in_build > 0 {
                let build = &mut self.cost.build_output;
                build.allocated_bytes = add_opt(build.allocated_bytes, l.usage.allocated);
                build.private_bytes =
                    add_opt(build.private_bytes, private(l.seen_in_build >= l.links));
            }
        }
    }

    /// Count what's in folder `dir` (`rel` inside the lane), `in_build`
    /// when it's inside build output.
    fn folder(&mut self, dir: &Path, rel: &Path, in_build: bool) {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => {
                self.cost.unreadable += 1;
                return;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                self.cost.unreadable += 1;
                continue;
            };
            let name = entry.file_name();
            // The lane's `.git` file and `.jj` folder are bookkeeping,
            // reported separately; the private folder is counted.
            if rel.as_os_str().is_empty() && (name == ".git" || name == ".jj") {
                continue;
            }
            let path = entry.path();
            let child = rel.join(&name);
            // The entry's own metadata (a link isn't followed), read
            // relative to the open folder where the platform can.
            let Ok(meta) = entry.metadata() else {
                self.cost.unreadable += 1;
                continue;
            };
            let in_build = in_build || self.build.contains(&child);
            let linked = hard_linked(&meta);
            let usage = match linked.and_then(|(dev, ino, _)| self.linked.get(&(dev, ino))) {
                // Asked once per file, not per name.
                Some(seen) => seen.usage,
                None => pons_platform::disk::usage(&path, &meta),
            };
            if let Some((dev, ino, links)) = linked {
                let l = self.linked.entry((dev, ino)).or_insert(Linked {
                    links,
                    seen: 0,
                    seen_in_build: 0,
                    usage,
                });
                l.seen += 1;
                l.seen_in_build += u64::from(in_build);
            }
            let mut one = CostTally::empty();
            one.count(&meta, &usage, linked.is_none());
            self.cost.total.add(&one);
            if in_build {
                self.cost.build_output.add(&one);
            }
            if meta.is_dir() {
                let same_fs = match (self.device, usage.device) {
                    (Some(d), Some(here)) => here == d,
                    _ => true,
                };
                if same_fs {
                    self.folder(&path, &child, in_build);
                } else {
                    self.cost.other_filesystems += 1;
                }
            }
        }
    }
}

fn file_len(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// The lane's git folder: what its `.git` file points to (`gitdir: ...`),
/// relative paths taken from the lane.
fn git_dir(lane: &Path) -> Option<PathBuf> {
    let dot_git = lane.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let dir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let dir = Path::new(dir);
    Some(if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        lane.join(dir)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::LANE_PRIVATE_DIR;

    #[test]
    fn counts_files_folders_links_and_build_output() {
        let tmp = tempfile::tempdir().unwrap();
        let lane = tmp.path().join("lane");
        std::fs::create_dir_all(lane.join("src")).unwrap();
        std::fs::create_dir_all(lane.join("target/debug/deps")).unwrap();
        std::fs::create_dir_all(lane.join(".jj/working_copy")).unwrap();
        std::fs::create_dir_all(lane.join(LANE_PRIVATE_DIR)).unwrap();
        std::fs::write(lane.join("src/main.rs"), b"fn main() {}\n").unwrap();
        std::fs::write(lane.join("target/debug/deps/a.rlib"), vec![1u8; 5000]).unwrap();
        // APFS counts a file's own blocks once its data is written out.
        std::fs::File::open(lane.join("target/debug/deps/a.rlib"))
            .unwrap()
            .sync_all()
            .unwrap();
        std::fs::write(lane.join("target/notes.txt"), b"keep").unwrap();
        std::fs::write(lane.join(".jj/working_copy/tree_state"), vec![0u8; 77]).unwrap();
        std::fs::write(lane.join(format!("{LANE_PRIVATE_DIR}/n.md")), b"hi").unwrap();
        let gitdir = tmp.path().join("main/.git/worktrees/lane");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("index"), vec![0u8; 123]).unwrap();
        std::fs::write(lane.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("src/main.rs", lane.join("link")).unwrap();

        let cost = measure("lane", &lane, vec!["target/debug".into()], None);
        // src, target, target/debug, target/debug/deps, private folder.
        assert_eq!(cost.total.folders, 5, "{cost:?}");
        // main.rs, a.rlib, notes.txt, n.md: not .git, not .jj.
        assert_eq!(cost.total.files, 4, "{cost:?}");
        assert_eq!(cost.total.bytes, 13 + 5000 + 4 + 2);
        assert_eq!(cost.total.links, u64::from(cfg!(unix)));
        // target/debug and below.
        assert_eq!(cost.build_output.folders, 2);
        assert_eq!(cost.build_output.files, 1);
        assert_eq!(cost.build_output.bytes, 5000);
        assert_eq!(cost.tree_state_bytes, Some(77));
        assert_eq!(cost.git_index_bytes, Some(123));
        assert_eq!(cost.unreadable, 0);
        if cfg!(unix) {
            assert!(cost.total.allocated_bytes.unwrap() >= 5000);
        }
        if cost.filesystem.as_deref() == Some("apfs") {
            // Nothing here is a clone: every block is the lane's own.
            assert_eq!(cost.blocks_shared, BlocksShared::Measured);
            assert!(cost.build_output.private_bytes.unwrap() >= 5000);
        } else {
            assert_eq!(cost.total.private_bytes, None);
        }
    }

    #[test]
    fn a_missing_folder_is_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let cost = measure("gone", &tmp.path().join("gone"), Vec::new(), None);
        assert_eq!(cost.unreadable, 1);
        assert_eq!(cost.total, CostTally::default());
        assert_eq!(cost.tree_state_bytes, None);
    }

    fn sizes(allocated: Option<u64>, private: Option<u64>) -> CostTally {
        CostTally {
            files: 1,
            bytes: 10,
            allocated_bytes: allocated,
            private_bytes: private,
            ..Default::default()
        }
    }

    /// An empty tally is measured zero; a size missing on either side,
    /// in either order, leaves the sum's absent.
    #[test]
    fn tallies_add() {
        let mut a = CostTally::empty();
        a.add(&sizes(Some(4096), Some(0)));
        assert_eq!(a.files, 1);
        assert_eq!(a.allocated_bytes, Some(4096));
        assert_eq!(a.private_bytes, Some(0), "measured zero stays measured");

        // Some + None.
        let mut a = sizes(Some(4096), Some(100));
        a.add(&sizes(Some(8192), None));
        assert_eq!(a.files, 2);
        assert_eq!(a.entries(), 2);
        assert_eq!(a.bytes, 20);
        assert_eq!(a.allocated_bytes, Some(12288));
        assert_eq!(a.private_bytes, None);
        // None + Some: still absent, whatever comes after.
        let mut b = sizes(None, None);
        b.add(&sizes(Some(4096), Some(100)));
        b.add(&CostTally::empty());
        assert_eq!((b.allocated_bytes, b.private_bytes), (None, None));
        assert_eq!(b.files, 2);

        // An unmeasured lane (`Default`) in a sum of lanes, first or last.
        for unmeasured_first in [true, false] {
            let mut sum = CostTally::empty();
            let parts = [sizes(Some(1), Some(1)), CostTally::default()];
            let order: Vec<_> = if unmeasured_first {
                parts.iter().rev().collect()
            } else {
                parts.iter().collect()
            };
            for p in order {
                sum.add(p);
            }
            assert_eq!(
                sum.allocated_bytes, None,
                "unmeasured_first={unmeasured_first}"
            );
            assert_eq!(
                sum.private_bytes, None,
                "unmeasured_first={unmeasured_first}"
            );
        }
    }

    /// An empty lane folder is measured: sizes zero, not absent.
    #[test]
    fn an_empty_lane_is_measured_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let cost = measure("empty", tmp.path(), Vec::new(), None);
        assert_eq!(cost.total.entries(), 0);
        if cfg!(unix) {
            assert_eq!(cost.total.allocated_bytes, Some(0), "{cost:?}");
        }
        if cost.filesystem.as_deref() == Some("apfs") {
            assert_eq!(cost.blocks_shared, BlocksShared::Measured);
            assert_eq!(cost.total.private_bytes, Some(0));
        }
    }

    /// Build output that couldn't be told apart has no sizes, so a sum of
    /// lanes doesn't take it for none.
    #[test]
    fn unknown_build_output_has_no_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("f"), b"x").unwrap();
        let cost = measure("l", tmp.path(), Vec::new(), Some("can't".into()));
        assert_eq!(cost.build_output.allocated_bytes, None);
        assert_eq!(cost.build_output.private_bytes, None);
    }

    /// Two names for one file (cargo hard-links artifacts): counted per
    /// name, blocks once; private blocks only where no name is elsewhere.
    #[cfg(unix)]
    #[test]
    fn hard_links_count_blocks_once() {
        const BIG: usize = 1 << 20;
        let tmp = tempfile::tempdir().unwrap();
        let lane = tmp.path().join("lane");
        let deps = lane.join("target/debug/deps");
        std::fs::create_dir_all(&deps).unwrap();
        // Every folder is made before the first measurement: on ext4 a new
        // folder takes a block of its own, which isn't what this measures.
        std::fs::create_dir_all(lane.join("bin")).unwrap();
        let file = deps.join("libx-123.rlib");
        std::fs::write(&file, vec![3u8; BIG]).unwrap();
        std::fs::File::open(&file).unwrap().sync_all().unwrap();
        let one = measure("lane", &lane, vec!["target".into()], None);

        std::fs::hard_link(&file, lane.join("target/debug/libx.rlib")).unwrap();
        let two = measure("lane", &lane, vec!["target".into()], None);
        assert_eq!(two.total.files, 2);
        assert_eq!(two.total.bytes, 2 * BIG as u64, "data bytes are per name");
        assert_eq!(
            two.total.allocated_bytes, one.total.allocated_bytes,
            "{two:?}"
        );
        assert_eq!(two.total.private_bytes, one.total.private_bytes, "{two:?}");
        assert_eq!(
            two.build_output.allocated_bytes,
            one.build_output.allocated_bytes
        );
        assert_eq!(
            two.build_output.private_bytes,
            one.build_output.private_bytes
        );
        assert!(two.total.allocated_bytes.unwrap() >= BIG as u64);
        assert!(two.total.allocated_bytes.unwrap() < 2 * BIG as u64);
        if two.blocks_shared == BlocksShared::Measured {
            assert!(two.total.private_bytes.unwrap() >= BIG as u64, "{two:?}");
        }

        // A name outside build output: deleting build output frees nothing
        // of it, removing the lane still does.
        std::fs::hard_link(&file, lane.join("bin/x")).unwrap();
        let three = measure("lane", &lane, vec!["target".into()], None);
        assert_eq!(three.total.allocated_bytes, one.total.allocated_bytes);
        assert_eq!(
            three.build_output.allocated_bytes,
            one.build_output.allocated_bytes
        );
        if three.blocks_shared == BlocksShared::Measured {
            assert_eq!(three.total.private_bytes, one.total.private_bytes);
            assert!(
                three.build_output.private_bytes.unwrap() < BIG as u64,
                "{three:?}"
            );
        }

        // A name outside the lane: the lane's blocks aren't its own.
        std::fs::hard_link(&file, tmp.path().join("outside")).unwrap();
        let four = measure("lane", &lane, vec!["target".into()], None);
        assert_eq!(four.total.allocated_bytes, one.total.allocated_bytes);
        if four.blocks_shared == BlocksShared::Measured {
            assert!(four.total.private_bytes.unwrap() < BIG as u64, "{four:?}");
        }
    }
}
