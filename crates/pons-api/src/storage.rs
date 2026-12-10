//! The storage view (lane storage, stage 3): what each lane takes on disk,
//! split into source, build output and private notes, with its status and
//! what cleanup would free; and the repo's trash and private-notes archive.
//!
//! Sizes take a walk of every lane, which can run for minutes on big build
//! folders, so they're measured on a thread of their own (in `ponsd` when
//! it runs) and kept in `.pons/storage.json`; a request answers at once
//! from that cache with the lanes' live status, and starts a new
//! measurement when it's older than [`STALE_SECS`] (or when asked). Only
//! `wait` makes a request wait for one.
//!
//! What counts as build output is stage 1's planner
//! (`pons_engine::lane_clean_plan`, the repo's `lane_clean` rules, only
//! git-ignored and untracked entries), so "what cleanup would free" is what
//! `pons lane clean` would delete. Nothing here deletes anything: cleaning
//! and removing go through `lane_clean` and `lane_remove`.
//!
//! Copy-on-write lanes share blocks with the main checkout and each other,
//! so sizes are allocated blocks (an upper bound: "up to"), with APFS's
//! count of the blocks only those files hold where it gives one (see
//! `pons_platform::usage`). Hard-linked files count once per walk, and
//! only count as these files' own when every one of their names is in the
//! same set (all in the lane's build output, say): a name elsewhere (a
//! package manager's cache, the source) keeps the blocks when the set
//! goes, so such files are `shared`, never part of `own`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use pons_core::LaneStatus;
use pons_engine::PonsRepo;
use pons_platform::fs::FileId;
use serde::{Deserialize, Serialize};

/// A measurement older than this is redone in the background when the
/// view is shown.
pub const STALE_SECS: i64 = 15 * 60;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- sizes ----------

/// What a set of files takes on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    /// Allocated bytes. Blocks a file shares with clones elsewhere (the
    /// main checkout, other lanes) are counted in full, so this is an
    /// upper bound ("up to") unless `own` equals it.
    pub bytes: u64,
    /// Bytes only these files hold, which deleting them frees at once,
    /// where the file system says (APFS); absent where it can't tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<u64>,
    /// Files and folders counted.
    pub entries: u64,
    /// Allocated bytes (in `bytes`, never in `own`) of hard-linked files
    /// with a name outside this set, or names that weren't all found:
    /// deleting this set frees none of it while those names stay.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shared: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Size {
    fn empty() -> Size {
        Size {
            bytes: 0,
            own: Some(0),
            entries: 0,
            shared: 0,
        }
    }

    /// Count an entry; `own`: what of it is these files' own (`None`:
    /// unknown).
    fn count(&mut self, allocated: u64, own: Option<u64>) {
        self.bytes += allocated;
        self.own = self.own.zip(own).map(|(a, b)| a + b);
        self.entries += 1;
    }

    fn plus(self, other: Size) -> Size {
        Size {
            bytes: self.bytes + other.bytes,
            own: self.own.zip(other.own).map(|(a, b)| a + b),
            entries: self.entries + other.entries,
            shared: self.shared + other.shared,
        }
    }

    /// Whether `bytes` is exact: every block counted is these files' own.
    pub fn exact(&self) -> bool {
        self.own == Some(self.bytes)
    }
}

/// A hard-linked file met in a walk: counted (allocated) in the set where
/// its first name was found; its own bytes wait for [`Walk::settle`].
struct Linked {
    /// The set its first name was in.
    set: usize,
    /// All its names found so far were in that set.
    one_set: bool,
    /// Names found.
    found: u64,
    /// Names it has.
    links: u64,
    allocated: u64,
    own: Option<u64>,
}

/// One walk's state: hard-linked files met (counted once) and the newest
/// change seen. Each [`Walk::add`] names the set it adds to (a lane's
/// source, build output, private notes); [`Walk::settle`] then decides
/// whose own bytes the hard-linked files are.
struct Walk {
    linked: HashMap<FileId, Linked>,
    newest: Option<i64>,
}

impl Walk {
    fn new() -> Walk {
        Walk {
            linked: HashMap::new(),
            newest: None,
        }
    }

    /// Add up `top` and everything under it into set `set` (an index the
    /// caller picks), without following links or crossing into another
    /// file system, leaving out `skip` (absolute paths). Entries that
    /// vanish or can't be read are left out. Hard-linked files' own bytes
    /// are left out until [`Walk::settle`].
    fn add(&mut self, set: usize, top: &Path, skip: &HashSet<PathBuf>) -> Size {
        let mut size = Size::empty();
        let Ok(meta) = std::fs::symlink_metadata(top) else {
            return size;
        };
        let device = pons_platform::usage::usage(top, &meta).id.device;
        let mut stack = vec![(top.to_path_buf(), meta)];
        while let Some((path, meta)) = stack.pop() {
            let u = pons_platform::usage::usage(&path, &meta);
            if u.id.device != device {
                continue; // a mount: not this lane's
            }
            if u.links > 1 && !meta.is_dir() {
                match self.linked.get_mut(&u.id) {
                    // Another name of a file already counted.
                    Some(seen) => {
                        seen.found += 1;
                        seen.one_set &= seen.set == set;
                        continue;
                    }
                    None => {
                        self.linked.insert(
                            u.id,
                            Linked {
                                set,
                                one_set: true,
                                found: 1,
                                links: u.links,
                                allocated: u.allocated,
                                own: u.own,
                            },
                        );
                        // Its own bytes, if any, once settled; unknown stays
                        // unknown.
                        size.count(u.allocated, u.own.map(|_| 0));
                    }
                }
            } else {
                size.count(u.allocated, u.own);
            }
            self.newest = Some(self.newest.map_or(u.modified, |n| n.max(u.modified)));
            if !meta.is_dir() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                let child = entry.path();
                if skip.contains(&child) {
                    continue;
                }
                if let Ok(meta) = std::fs::symlink_metadata(&child) {
                    stack.push((child, meta));
                }
            }
        }
        size
    }

    /// Settle the hard-linked files met into `sets` (indexed as passed to
    /// [`Walk::add`]): a file whose names were all found, all in one set,
    /// is that set's own; any other is `shared` in the set that counted it
    /// (a name elsewhere keeps its blocks).
    fn settle(&mut self, sets: &mut [&mut Size]) {
        for linked in std::mem::take(&mut self.linked).into_values() {
            let Some(size) = sets.get_mut(linked.set) else {
                continue;
            };
            if linked.one_set && linked.found >= linked.links {
                size.own = size.own.zip(linked.own).map(|(a, b)| a + b);
            } else {
                size.shared += linked.allocated;
            }
        }
    }
}

/// One lane's sizes, as last measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneSizes {
    /// When (Unix seconds).
    pub measured_at: i64,
    /// The lane's change then.
    pub change_id: String,
    /// Everything that's neither build output nor private notes: the
    /// checkout, Pons's and git's files in it, and anything else kept
    /// there.
    pub source: Size,
    /// What stage 1's rules name (what `pons lane clean` would delete).
    pub build: Size,
    /// `.pons-private/`: the lane's notes, archived when it's removed.
    pub private: Size,
    /// The newest change to anything in the lane (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest: Option<i64>,
    /// Why it couldn't be measured, if it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl LaneSizes {
    pub fn total(&self) -> Size {
        self.source.plus(self.build).plus(self.private)
    }
}

/// Measure one lane: its folder must pass stage 1's checks (a real folder
/// in the repo's lanes folder, the owner's).
fn measure_lane(repo: &PonsRepo, lane: &pons_core::Lane, patterns: &[String]) -> LaneSizes {
    let mut sizes = LaneSizes {
        measured_at: now(),
        change_id: lane.change_id.clone(),
        source: Size::empty(),
        build: Size::empty(),
        private: Size::empty(),
        newest: None,
        error: None,
    };
    let root = match repo.lane_root(&lane.name) {
        Ok(root) => root,
        Err(why) => {
            sizes.error = Some(why);
            return sizes;
        }
    };
    let dir = root.path().to_path_buf();
    let plan = pons_engine::lane_clean_plan(&root, patterns);
    let build: Vec<PathBuf> = plan.items.iter().map(|i| dir.join(&i.path)).collect();
    let private = dir.join(pons_engine::LANE_PRIVATE_DIR);
    let mut skip: HashSet<PathBuf> = build.iter().cloned().collect();
    skip.insert(private.clone());
    const SOURCE: usize = 0;
    const BUILD: usize = 1;
    const PRIVATE: usize = 2;
    let mut walk = Walk::new();
    sizes.source = walk.add(SOURCE, &dir, &skip);
    let none = HashSet::new();
    for item in &build {
        sizes.build = sizes.build.plus(walk.add(BUILD, item, &none));
    }
    if std::fs::symlink_metadata(&private).is_ok_and(|m| m.is_dir()) {
        sizes.private = walk.add(PRIVATE, &private, &none);
    }
    walk.settle(&mut [&mut sizes.source, &mut sizes.build, &mut sizes.private]);
    sizes.newest = walk.newest;
    sizes
}

/// A folder's size; none when it isn't there.
fn measure_dir(dir: &Path) -> Option<Size> {
    std::fs::symlink_metadata(dir)
        .ok()
        .filter(|m| m.is_dir())
        .map(|_| {
            let mut walk = Walk::new();
            let mut size = walk.add(0, dir, &HashSet::new());
            walk.settle(&mut [&mut size]);
            size
        })
}

// ---------- the cache ----------

/// `.pons/storage.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    /// When the last full pass ended.
    #[serde(default)]
    measured_at: Option<i64>,
    #[serde(default)]
    lanes: BTreeMap<String, LaneSizes>,
    #[serde(default)]
    trash: Option<Size>,
    #[serde(default)]
    archive: Option<Size>,
    #[serde(default)]
    archive_all: Option<Size>,
}

fn cache_file(root: &Path) -> PathBuf {
    root.join(".pons").join("storage.json")
}

fn read_cache(root: &Path) -> Cache {
    std::fs::read(cache_file(root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_cache(root: &Path, cache: &Cache) {
    let file = cache_file(root);
    let tmp = file.with_extension("json.tmp");
    let Ok(bytes) = serde_json::to_vec_pretty(cache) else {
        return;
    };
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

/// A measurement going on in this process.
#[derive(Default)]
struct Measuring {
    /// The lane being walked.
    lane: Option<String>,
    /// Asked for again while it ran (after a cleanup, say): measure once
    /// more when this pass ends, so nothing measured before the change is
    /// the last word.
    again: bool,
}

/// Repos being measured in this process.
static MEASURING: Mutex<BTreeMap<PathBuf, Measuring>> = Mutex::new(BTreeMap::new());

/// `Some(lane being walked)` while the repo is being measured.
fn measuring(root: &Path) -> Option<Option<String>> {
    MEASURING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        .map(|m| m.lane.clone())
}

fn set_measuring(root: &Path, lane: Option<String>) {
    if let Some(m) = MEASURING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(root)
    {
        m.lane = lane;
    }
}

/// Measure every lane of the repo at `root`, its trash and the archive,
/// writing the cache after each lane so the view fills in as it goes.
fn measure_all(root: &Path) {
    let Ok(repo) = PonsRepo::open(root) else {
        return;
    };
    let patterns = repo.config().lane_clean_paths();
    let records: Vec<pons_core::Lane> = repo
        .lane_records()
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.status != LaneStatus::Abandoned)
        .collect();
    for lane in &records {
        set_measuring(root, Some(lane.name.clone()));
        let sizes = measure_lane(&repo, lane, &patterns);
        let mut cache = read_cache(root);
        cache.lanes.insert(lane.name.clone(), sizes);
        write_cache(root, &cache);
    }
    set_measuring(root, None);
    let archive_dir = repo.private_archive_dir();
    let trash = measure_dir(&repo.lanes_dir().join(TRASH_DIR));
    let archive = measure_dir(&archive_dir);
    let archive_all = archive_dir.parent().and_then(measure_archive_all);
    let mut cache = read_cache(root);
    let names: HashSet<&str> = records.iter().map(|l| l.name.as_str()).collect();
    cache.lanes.retain(|name, _| names.contains(name.as_str()));
    cache.trash = trash;
    cache.archive = archive;
    cache.archive_all = archive_all;
    cache.measured_at = Some(now());
    write_cache(root, &cache);
}

/// How long one walk of the machine-wide archive (`~/.pons/private`,
/// every repo's) answers for every repo: the storage view measures all
/// its projects at once, and each would walk the same folder otherwise.
const ARCHIVE_ALL_FRESH: Duration = Duration::from_secs(60);

/// The last walk of each machine-wide archive. Held while walking, so
/// repos measured at the same time wait for that one walk and reuse it.
static ARCHIVE_ALL: Mutex<BTreeMap<PathBuf, (std::time::Instant, Option<Size>)>> =
    Mutex::new(BTreeMap::new());

/// The machine-wide archive's size, walked at most once per
/// [`ARCHIVE_ALL_FRESH`] in this process.
fn measure_archive_all(dir: &Path) -> Option<Size> {
    let mut last = ARCHIVE_ALL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, size)) = last.get(dir)
        && at.elapsed() < ARCHIVE_ALL_FRESH
    {
        return *size;
    }
    let size = measure_dir(dir);
    last.insert(dir.to_path_buf(), (std::time::Instant::now(), size));
    size
}

/// Where stage 1 moves build output before deleting it (in the lanes
/// folder; see `pons_engine::clean`).
const TRASH_DIR: &str = ".pons-trash";

/// Start measuring the repo at `root` on a thread of its own. If that's
/// already going in this process, `again` has it measure once more when
/// the current pass ends. Returns whether a measurement is going.
fn start(root: &Path, again: bool) -> bool {
    {
        let mut busy = MEASURING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = busy.get_mut(root) {
            m.again |= again;
            return true;
        }
        busy.insert(root.to_path_buf(), Measuring::default());
    }
    let owned = root.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("pons-storage".into())
        .spawn(move || {
            // Whatever happens in the walk, the repo isn't left marked busy.
            struct Done(PathBuf);
            impl Drop for Done {
                fn drop(&mut self) {
                    MEASURING
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&self.0);
                }
            }
            let _done = Done(owned.clone());
            loop {
                measure_all(&owned);
                let mut busy = MEASURING.lock().unwrap_or_else(|e| e.into_inner());
                match busy.get_mut(&owned) {
                    Some(m) if m.again => *m = Measuring::default(),
                    _ => break,
                }
            }
        });
    if spawned.is_err() {
        MEASURING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(root);
        return false;
    }
    true
}

// ---------- the report ----------

/// One lane in a [`StorageReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneStorage {
    pub lane: String,
    pub path: String,
    pub intent: String,
    /// `open` (being worked on, or not landed) or `landed` (its last change
    /// is on trunk), as recorded.
    pub status: String,
    /// Why something is using the lane right now (an agent running or
    /// queued, chat follow-ups, a preview), if it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<String>,
    /// Unix seconds: the latest of its creation, its last landing and the
    /// newest change to anything in it (as last measured).
    pub last_activity: i64,
    /// As last measured; absent until it has been.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizes: Option<LaneSizes>,
    /// What cleaning its build output would free: only for a landed lane
    /// nothing is using. `pons lane clean` checks again (a fresh snapshot,
    /// under the lane's lock) before it deletes anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub would_free: Option<Size>,
    /// Why it can't be cleaned or removed from the storage view, if it
    /// can't: it hasn't landed, or it's busy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
}

/// Result of [`crate::Request::Storage`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageReport {
    /// The repo's main checkout.
    pub repo: String,
    /// When the last full measurement ended; absent before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_at: Option<i64>,
    /// A measurement is going now (in the process that answered).
    pub measuring: bool,
    /// The lane being walked, while measuring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measuring_lane: Option<String>,
    pub lanes: Vec<LaneStorage>,
    /// Every measured lane together.
    pub total: Size,
    /// What cleaning every finished lane's build output would free (the
    /// lanes with `would_free`).
    pub reclaimable: Size,
    /// Build output stage 1 moved out and hasn't deleted yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash: Option<Size>,
    pub trash_path: String,
    /// Removed lanes' private notes from this repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<Size>,
    pub archive_path: String,
    /// Every repo's archived private notes on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_all: Option<Size>,
    pub archive_all_path: String,
    /// Finished lanes are cleaned automatically in this repo.
    pub auto_clean: bool,
}

/// Why something is using the lane, from stage 1's own check.
fn busy(root: &Path, lane: &str) -> Option<String> {
    crate::lane_clean::in_use(root, lane)
}

fn report(repo: &PonsRepo) -> Result<StorageReport, String> {
    let root = repo.root();
    let cache = read_cache(root);
    let landed = repo.lane_landed_times().unwrap_or_default();
    let mut lanes = Vec::new();
    let mut total = Size::empty();
    let mut reclaimable = Size::empty();
    for record in repo.lane_records().map_err(|e| e.to_string())? {
        if record.status == LaneStatus::Abandoned {
            continue;
        }
        let sizes = cache.lanes.get(&record.name).cloned();
        let busy = busy(root, &record.name);
        let finished = record.status == LaneStatus::Landed;
        let blocked = if !finished {
            Some("it hasn't landed".to_owned())
        } else {
            busy.clone()
        };
        let would_free = match (&blocked, &sizes) {
            (None, Some(s)) if s.error.is_none() => Some(s.build),
            _ => None,
        };
        if let Some(s) = &sizes {
            total = total.plus(s.total());
        }
        if let Some(w) = would_free {
            reclaimable = reclaimable.plus(w);
        }
        let last_activity = [
            Some(record.created_at),
            landed.get(&record.name).copied(),
            sizes.as_ref().and_then(|s| s.newest),
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(0);
        lanes.push(LaneStorage {
            lane: record.name.clone(),
            path: record.path.clone(),
            intent: record.intent.clone(),
            status: record.status.as_str().to_owned(),
            busy,
            last_activity,
            sizes,
            would_free,
            blocked,
        });
    }
    // Biggest first: that's what the view is for.
    lanes.sort_by(|a, b| {
        let size = |l: &LaneStorage| l.sizes.as_ref().map_or(0, |s| s.total().bytes);
        size(b).cmp(&size(a)).then_with(|| a.lane.cmp(&b.lane))
    });
    let archive_dir = repo.private_archive_dir();
    let now_measuring = measuring(root);
    Ok(StorageReport {
        repo: root.to_string_lossy().into_owned(),
        measured_at: cache.measured_at,
        measuring: now_measuring.is_some(),
        measuring_lane: now_measuring.flatten(),
        lanes,
        total,
        reclaimable,
        trash: cache.trash,
        trash_path: repo
            .lanes_dir()
            .join(TRASH_DIR)
            .to_string_lossy()
            .into_owned(),
        archive: cache.archive,
        archive_path: archive_dir.to_string_lossy().into_owned(),
        archive_all: cache.archive_all,
        archive_all_path: archive_dir
            .parent()
            .unwrap_or(&archive_dir)
            .to_string_lossy()
            .into_owned(),
        auto_clean: repo.config().lane_clean_auto,
    })
}

/// Whether the cache needs measuring again: never measured, older than
/// [`STALE_SECS`], or missing a lane.
fn stale(report: &StorageReport) -> bool {
    report.measured_at.is_none_or(|at| now() - at > STALE_SECS)
        || report.lanes.iter().any(|l| l.sizes.is_none())
}

/// Run `work` with a repo handle of its own on a thread of its own (repo
/// handles aren't `Send`).
async fn on_own_thread<T: Send + 'static>(
    root: &Path,
    work: impl FnOnce(&PonsRepo) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let root = root.to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pons-storage-report".into())
        .spawn(move || {
            let run = || {
                let repo = PonsRepo::open(&root).map_err(|e| e.to_string())?;
                work(&repo)
            };
            let _ = tx.send(run());
        })
        .map_err(|e| e.to_string())?;
    rx.await
        .map_err(|_| "the storage thread vanished".to_owned())?
}

/// `pons storage`: the cached sizes with the lanes' live status, at once.
/// Starts measuring in the background when the cache is stale or
/// `refresh` asks; `wait` answers only once that's done.
pub async fn show(root: &Path, refresh: bool, wait: bool) -> Result<StorageReport, String> {
    let mut now_report = on_own_thread(root, report).await?;
    if (refresh || stale(&now_report)) && start(root, refresh) {
        now_report.measuring = true;
    }
    if !wait {
        return Ok(now_report);
    }
    while measuring(root).is_some() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    on_own_thread(root, report).await
}

/// Run a `storage` request for `ponsd` off the repo's thread: a waiting
/// request can take minutes.
pub async fn serve(root: &Path, request: crate::Request) -> Result<serde_json::Value, String> {
    let crate::Request::Storage { refresh, wait } = request else {
        return Err("not a storage request".into());
    };
    let report = show(root, refresh, wait).await?;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_add_up_and_own_is_only_known_when_every_part_is() {
        let a = Size {
            bytes: 10,
            own: Some(4),
            entries: 1,
            shared: 0,
        };
        let b = Size {
            bytes: 5,
            own: None,
            entries: 2,
            shared: 3,
        };
        assert_eq!(
            a.plus(a),
            Size {
                bytes: 20,
                own: Some(8),
                entries: 2,
                shared: 0,
            }
        );
        assert_eq!(a.plus(b).own, None);
        assert_eq!(a.plus(b).shared, 3);
        assert!(!a.exact());
        assert!(Size::empty().exact());
    }

    #[cfg(unix)]
    #[test]
    fn a_walk_counts_hard_links_once_never_follows_links_and_skips_what_it_is_told() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("lane");
        std::fs::create_dir_all(top.join("keep")).unwrap();
        std::fs::create_dir_all(top.join("skip")).unwrap();
        std::fs::write(top.join("keep/a"), vec![1u8; 200_000]).unwrap();
        std::fs::hard_link(top.join("keep/a"), top.join("keep/b")).unwrap();
        std::fs::write(top.join("skip/big"), vec![1u8; 2_000_000]).unwrap();
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, vec![1u8; 3_000_000]).unwrap();
        std::os::unix::fs::symlink(&outside, top.join("keep/link")).unwrap();
        let skip: HashSet<PathBuf> = [top.join("skip")].into_iter().collect();
        let mut walk = Walk::new();
        let mut size = walk.add(0, &top, &skip);
        walk.settle(&mut [&mut size]);
        // a once (not twice), not the 2 MB skipped, not the 3 MB linked.
        assert!(size.bytes >= 200_000, "{size:?}");
        assert!(size.bytes < 400_000 + 64 * 1024, "{size:?}");
        // lane, keep, a (b is the same file), link.
        assert_eq!(size.entries, 4, "{size:?}");
        assert!(walk.newest.is_some());
        // Both of a's names are here: nothing shared.
        assert_eq!(size.shared, 0, "{size:?}");
        let skipped = Walk::new().add(0, &top.join("skip"), &HashSet::new());
        assert!(skipped.bytes >= 2_000_000, "{skipped:?}");
    }

    /// A file with a name outside the set (a package cache's, say) frees
    /// nothing when the set goes: it's `shared`, never `own`, and the size
    /// isn't exact. Names all in one set are that set's own; names split
    /// between two sets are shared in both senses.
    #[cfg(unix)]
    #[test]
    fn a_hard_link_kept_elsewhere_is_shared_not_freed() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("lane/node_modules");
        let source = tmp.path().join("lane/src");
        let cache = tmp.path().join("cache");
        for dir in [&build, &source, &cache] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Linked to a cache outside the lane.
        std::fs::write(cache.join("pkg"), vec![1u8; 1_000_000]).unwrap();
        std::fs::hard_link(cache.join("pkg"), build.join("pkg")).unwrap();
        let mut walk = Walk::new();
        let mut size = walk.add(0, &build, &HashSet::new());
        walk.settle(&mut [&mut size]);
        assert!(size.bytes >= 1_000_000, "{size:?}");
        assert!(size.shared >= 1_000_000, "{size:?}");
        assert!(size.own.is_none_or(|own| own < 100_000), "{size:?}");
        assert!(!size.exact(), "{size:?}");

        // Both names in the build output: its own, where the file system
        // says.
        std::fs::remove_file(cache.join("pkg")).unwrap();
        std::fs::hard_link(build.join("pkg"), build.join("pkg2")).unwrap();
        let mut walk = Walk::new();
        let mut size = walk.add(0, &build, &HashSet::new());
        walk.settle(&mut [&mut size]);
        assert_eq!(size.shared, 0, "{size:?}");
        if let Some(own) = size.own {
            assert!(own >= 1_000_000, "{size:?}");
        }

        // One name in the build output, one in the source: cleaning the
        // build output frees none of it.
        std::fs::remove_file(build.join("pkg2")).unwrap();
        std::fs::hard_link(build.join("pkg"), source.join("pkg")).unwrap();
        let mut walk = Walk::new();
        let mut src = walk.add(0, &source, &HashSet::new());
        let mut out = walk.add(1, &build, &HashSet::new());
        walk.settle(&mut [&mut src, &mut out]);
        let counted = if src.bytes >= 1_000_000 { &src } else { &out };
        assert!(counted.shared >= 1_000_000, "{src:?} {out:?}");
        assert!(out.own.is_none_or(|own| own < 100_000), "{out:?}");
    }

    /// A refresh asked for during a measurement gets a pass of its own
    /// after it, and the repo isn't left marked as measuring.
    #[test]
    fn a_refresh_during_a_measurement_measures_again() {
        let tmp = tempfile::tempdir().unwrap();
        // Not a repo: each pass ends at once, finding nothing.
        let root = tmp.path().join("not-a-repo");
        assert!(start(&root, false));
        assert!(start(&root, true), "joins the running measurement");
        for _ in 0..200 {
            if measuring(&root).is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("still marked as measuring");
    }

    /// Repos measured together walk the machine-wide archive once.
    #[test]
    fn the_machine_wide_archive_is_walked_once_for_every_repo() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), vec![1u8; 10_000]).unwrap();
        let first = measure_archive_all(tmp.path()).unwrap();
        // Grown since, but a repo measured right after reuses the walk.
        std::fs::write(tmp.path().join("b"), vec![1u8; 10_000]).unwrap();
        assert_eq!(measure_archive_all(tmp.path()), Some(first));
        assert_eq!(measure_dir(tmp.path()).unwrap().entries, first.entries + 1);
    }

    #[test]
    fn a_missing_folder_has_no_size() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(measure_dir(&tmp.path().join("nope")), None);
        let there = measure_dir(tmp.path()).unwrap();
        assert_eq!(there.entries, 1);
    }
}
