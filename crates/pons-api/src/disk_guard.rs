//! The disk guard (lane storage, stage 2): watch free space on the volumes
//! that hold lanes and main checkouts, warn before it gets low, and clean
//! finished lanes' build output when it does.
//!
//! - **Where.** `~/.pons/lanes`, and each registered repo's main checkout
//!   and lanes folder, grouped by volume.
//! - **When.** `ponsd` checks every 5 minutes; an agent start checks the
//!   repo's volumes first, and so does creating a lane.
//! - **Levels** (`pons_core::disk_guard`): below the warning line the owner
//!   gets a notification (once per streak) and the app a banner saying how
//!   much finished lanes' build output would free. Below the action line,
//!   finished lanes on that volume are cleaned, oldest landing first, until
//!   free space is back above the warning line. Cleaning is stage 1's, lane
//!   by lane ([`crate::lane_clean::clean_finished_lane`]): its rules, lock
//!   and checks, so a lane with unlanded work, an agent running or queued,
//!   follow-ups or a preview is never touched, and repos with automatic
//!   cleanup off are left alone. If that doesn't bring free space back
//!   above the action line, the owner is told and agent starts are refused
//!   until it is, or until the owner's override.
//!
//! Notifications go through an inbox in the guard's state file
//! (`~/.pons/disk-guard.json`), which the notification watchers (the app's
//! and `ponsd`'s) turn into [`NotifyKind::DiskSpace`] notifications, as
//! red-trunk alerts are.
//!
//! Free space comes from `pons_platform::disk`, or, for tests in debug
//! builds, from the file `$PONS_DISK_FAKE` names (see [`Fake`]; the test
//! kit gives every test command a roomy one): tests never read the real
//! disk's state.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pons_core::disk_guard::{GuardSettings, Level};
use pons_core::notify::{Notification, NotifyKind};
use serde::{Deserialize, Serialize};

use crate::lane_clean::{LaneCleanResult, human_bytes};

/// How long a reclaimable figure stays good before it's measured again.
const RECLAIM_TTL_SECS: i64 = 10 * 60;
/// How many notifications the inbox keeps.
const MAX_EVENTS: usize = 20;
/// How long the owner's override lasts unless they say otherwise.
pub const DEFAULT_OVERRIDE_MINUTES: u64 = 60;

fn now() -> i64 {
    pons_core::trunk::now()
}

// ---------- what's reported ----------

/// One place on a volume the guard watches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuardPlace {
    pub path: String,
    /// `lanes` (Pons's lanes folder), `repo_lanes` or `main_checkout`.
    pub kind: String,
    /// The repo's name, for a repo's places.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// One volume's state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuardVolume {
    /// Which volume (a device number, or a volume root on Windows).
    pub volume: String,
    pub places: Vec<GuardPlace>,
    pub total: u64,
    pub free: u64,
    /// Below this, the owner is told (none: warning is off).
    pub warn_below: Option<u64>,
    /// Below this, finished lanes are cleaned (none: acting is off).
    pub act_below: Option<u64>,
    pub level: Level,
    /// What cleaning finished lanes on this volume would free now, in
    /// repos cleaned automatically; `None` until it's been measured.
    #[serde(default)]
    pub reclaimable: Option<u64>,
    /// How many finished lanes that is.
    #[serde(default)]
    pub reclaimable_lanes: usize,
    /// Finished lanes' build output in repos with automatic cleanup off:
    /// only `pons lane clean` there frees it.
    #[serde(default)]
    pub reclaimable_by_hand: u64,
    /// When `reclaimable` was measured (unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaimable_at: Option<i64>,
}

/// One lane the guard cleaned.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuardCleaned {
    pub repo: String,
    pub lane: String,
    pub bytes: u64,
    /// Why it was left alone (a skipped lane).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What the guard's last cleanup did.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuardCleanup {
    pub at: i64,
    pub volume: String,
    pub free_before: u64,
    pub free_after: u64,
    /// The build output deleted, as cleanup counted it.
    pub freed: u64,
    pub lanes: Vec<GuardCleaned>,
    /// Lanes it left, and why (busy, unlanded work, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<GuardCleaned>,
    /// Free space ended above the action line.
    pub enough: bool,
    pub message: String,
}

/// The guard's state: `pons disk-guard`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiskGuardReport {
    pub settings: GuardSettings,
    /// The lowest level across the volumes.
    pub level: Level,
    pub volumes: Vec<GuardVolume>,
    /// Agent starts are refused (free space below the action line and no
    /// override); `message` says why and what to do.
    pub starts_refused: bool,
    /// The owner's override is letting agents start.
    pub starts_overridden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cleanup: Option<GuardCleanup>,
    /// Cleanups this check ran (`pons disk-guard clean`, or below the
    /// action line).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanups: Vec<GuardCleanup>,
    /// Places that couldn't be measured, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    pub checked_at: i64,
}

// ---------- free space ----------

/// One volume's size and free space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Space {
    pub total: u64,
    pub free: u64,
    pub volume: String,
}

pub(crate) type Measure<'a> = &'a dyn Fn(&Path) -> Result<Space, String>;

/// A fake free-space source for tests, from the JSON file `$PONS_DISK_FAKE`
/// names, read on every measurement:
///
/// ```json
/// {"volumes": [{"prefix": "/tmp/x", "total": 100000000000,
///               "free": 20000000000, "count": ["/tmp/x/lanes/a/target"],
///               "scale": 1000000}]}
/// ```
///
/// A path is on the volume with the longest `prefix` it starts with (an
/// empty prefix takes the rest). Its free space is `free` less `scale`
/// times the bytes in the `count` paths now, so deleting build output there
/// frees space as it would on a disk.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Fake {
    volumes: Vec<FakeVolume>,
}

#[derive(Debug, Clone, Deserialize)]
struct FakeVolume {
    #[serde(default)]
    prefix: String,
    total: u64,
    free: u64,
    #[serde(default)]
    count: Vec<PathBuf>,
    #[serde(default = "one")]
    scale: u64,
}

fn one() -> u64 {
    1
}

impl Fake {
    fn load(file: &Path) -> Result<Fake, String> {
        let text = std::fs::read_to_string(file)
            .map_err(|e| format!("reading the fake disk {}: {e}", file.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))
    }

    fn measure(&self, path: &Path) -> Result<Space, String> {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let starts = |prefix: &str| {
            prefix.is_empty() || {
                let p = Path::new(prefix);
                let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                path.starts_with(p) || real.starts_with(&canon)
            }
        };
        let (index, volume) = self
            .volumes
            .iter()
            .enumerate()
            .filter(|(_, v)| starts(&v.prefix))
            .max_by_key(|(_, v)| v.prefix.len())
            .ok_or_else(|| format!("no fake volume holds {}", path.display()))?;
        let used: u64 = volume.count.iter().map(|p| tree_bytes(p)).sum();
        Ok(Space {
            total: volume.total,
            free: volume
                .free
                .saturating_sub(used.saturating_mul(volume.scale)),
            volume: format!("fake:{index}"),
        })
    }
}

/// Bytes in the files under `path`, links not followed.
fn tree_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| tree_bytes(&e.path()))
                .sum::<u64>()
        })
        .unwrap_or(0)
}

/// The closest folder that exists at or above `path`.
fn existing(path: &Path) -> &Path {
    let mut at = path;
    while !at.exists() {
        match at.parent() {
            Some(parent) => at = parent,
            None => break,
        }
    }
    at
}

/// Measure the volume holding `path` (or its closest existing folder): the
/// disk, or the fake one tests set up.
///
/// Only debug builds read `$PONS_DISK_FAKE`: in a shipped build a run
/// can't fake room to get past a refusal. This crate's own unit tests
/// never measure the disk (they pass their own measure, or get plenty).
pub(crate) fn measure(path: &Path) -> Result<Space, String> {
    let at = existing(path);
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("PONS_DISK_FAKE").filter(|f| !f.is_empty()) {
        return Fake::load(Path::new(&file))?.measure(at);
    }
    if cfg!(test) {
        return Ok(Space {
            total: 1000 * 1_000_000_000,
            free: 500 * 1_000_000_000,
            volume: "test".into(),
        });
    }
    pons_platform::disk::space(at)
        .map(|s| Space {
            total: s.total,
            free: s.free,
            volume: s.volume,
        })
        .map_err(|e| format!("measuring free space at {}: {e}", at.display()))
}

// ---------- where ----------

/// A place the guard watches.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub path: PathBuf,
    pub kind: &'static str,
    /// The repo's root and name, for a repo's places.
    pub repo: Option<(PathBuf, String)>,
}

/// A repo's lanes folder, from its config (as `PonsRepo::lanes_dir`).
fn lanes_dir(root: &Path) -> Option<PathBuf> {
    let config =
        pons_core::config::RepoConfig::load(&root.join(".pons").join("config.toml")).ok()?;
    Some(match config.lanes_dir {
        Some(dir) => root.join(dir),
        None => pons_platform::home_dir()?
            .join(".pons")
            .join("lanes")
            .join(&config.repo_id),
    })
}

/// A repo's places: its main checkout and its lanes folder.
fn repo_places(root: &Path, name: &str) -> Vec<Place> {
    let repo = Some((root.to_path_buf(), name.to_owned()));
    let mut out = vec![Place {
        path: root.to_path_buf(),
        kind: "main_checkout",
        repo: repo.clone(),
    }];
    if let Some(dir) = lanes_dir(root) {
        out.push(Place {
            path: dir,
            kind: "repo_lanes",
            repo,
        });
    }
    out
}

/// Every place on this machine: `~/.pons/lanes` and each registered repo's.
pub(crate) fn places() -> Vec<Place> {
    let mut out = vec![Place {
        path: pons_core::registry::pons_home().join("lanes"),
        kind: "lanes",
        repo: None,
    }];
    for entry in pons_core::registry::list().unwrap_or_default() {
        let root = PathBuf::from(&entry.path);
        if root.join(".pons").is_dir() {
            out.extend(repo_places(&root, &entry.name));
        }
    }
    out
}

// ---------- the state file ----------

/// What the guard remembers between checks.
#[derive(Debug, Default, Serialize, Deserialize)]
struct GuardFile {
    /// By volume.
    #[serde(default)]
    volumes: BTreeMap<String, VolumeMemo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_cleanup: Option<GuardCleanup>,
    /// Notifications for the watchers, newest last.
    #[serde(default)]
    events: Vec<GuardEvent>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct VolumeMemo {
    /// The level at the last check (`None`: never checked).
    #[serde(default)]
    level: Option<Level>,
    /// The owner was told cleanup couldn't free enough (this streak).
    #[serde(default)]
    short: bool,
    #[serde(default)]
    reclaimable: Option<u64>,
    #[serde(default)]
    reclaimable_lanes: usize,
    #[serde(default)]
    reclaimable_by_hand: u64,
    #[serde(default)]
    reclaimable_at: Option<i64>,
}

/// One notification in the inbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuardEvent {
    pub id: String,
    pub at: i64,
    pub title: String,
    pub body: String,
}

impl GuardEvent {
    fn notification(&self) -> Notification {
        Notification {
            completion_id: None,
            kind: NotifyKind::DiskSpace,
            repo: String::new(),
            repo_name: String::new(),
            lane: None,
            title: self.title.clone(),
            body: self.body.clone(),
        }
    }
}

/// One read-change-write of the state file at a time in this process.
static STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn state_path() -> PathBuf {
    pons_core::registry::pons_home().join("disk-guard.json")
}

fn read_state(path: &Path) -> GuardFile {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Change the state file. Best effort: the guard works without it.
fn update_state(path: &Path, change: impl FnOnce(&mut GuardFile)) {
    let _one = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = read_state(path);
    change(&mut file);
    let excess = file.events.len().saturating_sub(MAX_EVENTS);
    file.events.drain(..excess);
    let Ok(bytes) = serde_json::to_vec_pretty(&file) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn event(title: String, body: String) -> GuardEvent {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let at = now();
    GuardEvent {
        id: format!(
            "{at}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ),
        at,
        title,
        body,
    }
}

/// The guard's notifications still in the inbox, oldest first (for the
/// notification watchers).
pub fn events() -> Vec<GuardEvent> {
    read_state(&state_path()).events
}

/// The guard's notifications among `events` that aren't in `seen`, as
/// notifications.
pub(crate) fn new_notifications(
    events: &[GuardEvent],
    seen: &BTreeSet<String>,
) -> Vec<Notification> {
    events
        .iter()
        .filter(|e| !seen.contains(&e.id))
        .map(GuardEvent::notification)
        .collect()
}

// ---------- the guard ----------

/// What one check works with: the settings, the places, how free space is
/// measured and where the state is kept. Built from this machine
/// ([`Guard::here`]), or by tests.
pub(crate) struct Guard<'a> {
    pub settings: GuardSettings,
    pub places: Vec<Place>,
    pub measure: Measure<'a>,
    pub state: PathBuf,
}

/// What a check does besides measuring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Measure, and use the remembered reclaimable figures.
    Look,
    /// Measure and also work out what's reclaimable where it's stale.
    Reclaimable,
    /// A check proper: record levels, tell the owner, and clean volumes
    /// below the action line (`only`: just these volumes).
    Check { only: Option<BTreeSet<String>> },
    /// Clean every volume below the warning line now (`pons disk-guard
    /// clean`), whatever the action line says.
    CleanNow,
}

/// Places grouped by volume, measured.
struct Measured {
    volumes: BTreeMap<String, (Space, Vec<Place>)>,
    errors: Vec<String>,
}

impl Guard<'_> {
    fn measure_all(&self) -> Measured {
        let mut volumes: BTreeMap<String, (Space, Vec<Place>)> = BTreeMap::new();
        let mut errors = Vec::new();
        for place in &self.places {
            match (self.measure)(&place.path) {
                Ok(space) => volumes
                    .entry(space.volume.clone())
                    .or_insert_with(|| (space, Vec::new()))
                    .1
                    .push(place.clone()),
                Err(e) => errors.push(e),
            }
        }
        Measured { volumes, errors }
    }

    /// Repos whose lanes folder is among `places` (where cleaning frees
    /// space on that volume).
    fn lane_repos(places: &[Place]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = places
            .iter()
            .filter(|p| p.kind == "repo_lanes")
            .filter_map(|p| p.repo.as_ref().map(|(root, _)| root.clone()))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Run a check. Must not be called from inside an async runtime (it
    /// runs cleanup, which has its own).
    pub fn run(&self, mode: Mode) -> DiskGuardReport {
        let at = now();
        let measured = self.measure_all();
        let memo = read_state(&self.state);
        let mut volumes = Vec::new();
        let mut cleanups = Vec::new();
        let mut events = Vec::new();
        let mut memos: BTreeMap<String, VolumeMemo> = BTreeMap::new();
        for (key, (space, places)) in measured.volumes {
            let mut space = space;
            let mut mine = memo.volumes.get(&key).cloned().unwrap_or_default();
            let before = mine.level;
            let mut level = self.settings.level(space.total, space.free);
            let repos = Self::lane_repos(&places);
            let checking = matches!(mode, Mode::Check { .. } | Mode::CleanNow);
            let acting = self.settings.enabled
                && match &mode {
                    Mode::Check { only } => {
                        level == Level::Act && only.as_ref().is_none_or(|o| o.contains(&key))
                    }
                    Mode::CleanNow => level >= Level::Warn,
                    _ => false,
                };
            if acting {
                let cleanup = self.clean_volume(&key, &space, &repos, &places[0].path);
                if let Ok(after) = (self.measure)(&places[0].path) {
                    space = after;
                }
                level = self.settings.level(space.total, space.free);
                // Measured again below.
                mine.reclaimable_at = None;
                if !cleanup.lanes.is_empty() {
                    events.push(event(
                        format!("Pons freed {} of build output", human_bytes(cleanup.freed)),
                        format!(
                            "From {}, oldest first. {} free now.",
                            plural(cleanup.lanes.len(), "finished lane"),
                            human_bytes(space.free)
                        ),
                    ));
                }
                cleanups.push(cleanup);
            }
            let stale = mine
                .reclaimable_at
                .is_none_or(|t| at - t >= RECLAIM_TTL_SECS);
            let wants = match &mode {
                Mode::Look => false,
                Mode::Reclaimable => true,
                Mode::Check { .. } | Mode::CleanNow => level >= Level::Warn,
            };
            if stale && wants {
                let found = reclaimable(&repos);
                mine.reclaimable = Some(found.bytes);
                mine.reclaimable_lanes = found.lanes;
                mine.reclaimable_by_hand = found.by_hand;
                mine.reclaimable_at = Some(at);
            }
            if checking && self.settings.enabled {
                let entered = level >= Level::Warn && before.is_none_or(|b| b == Level::Ok);
                if entered {
                    events.push(low_event(&space, &mine));
                }
                if level == Level::Act && acting && !mine.short {
                    mine.short = true;
                    let freed = cleanups.last().map(|c| c.freed).unwrap_or(0);
                    events.push(event(
                        "Disk space is critically low: agent starts are paused".into(),
                        format!(
                            "{} free; cleaning finished lanes freed {}, not enough. Free some space, or let agents start anyway (pons disk-guard override).",
                            human_bytes(space.free),
                            human_bytes(freed)
                        ),
                    ));
                }
                if level < Level::Act {
                    mine.short = false;
                }
                mine.level = Some(level);
            }
            volumes.push(GuardVolume {
                volume: key.clone(),
                places: places
                    .iter()
                    .map(|p| GuardPlace {
                        path: p.path.to_string_lossy().into_owned(),
                        kind: p.kind.to_owned(),
                        repo: p.repo.as_ref().map(|(_, name)| name.clone()),
                    })
                    .collect(),
                total: space.total,
                free: space.free,
                warn_below: self.settings.warn_below(space.total),
                act_below: self.settings.act_below(space.total),
                level,
                reclaimable: mine.reclaimable,
                reclaimable_lanes: mine.reclaimable_lanes,
                reclaimable_by_hand: mine.reclaimable_by_hand,
                reclaimable_at: mine.reclaimable_at,
            });
            memos.insert(key, mine);
        }
        let last_cleanup = cleanups.last().cloned().or(memo.last_cleanup);
        if mode != Mode::Look {
            let (last, done) = (last_cleanup.clone(), cleanups.clone());
            update_state(&self.state, |file| {
                for (key, mine) in memos {
                    file.volumes.insert(key, mine);
                }
                if !done.is_empty() {
                    file.last_cleanup = last;
                }
                file.events.extend(events);
            });
        }
        self.report(volumes, cleanups, last_cleanup, measured.errors, at)
    }

    fn report(
        &self,
        volumes: Vec<GuardVolume>,
        cleanups: Vec<GuardCleanup>,
        last_cleanup: Option<GuardCleanup>,
        errors: Vec<String>,
        at: i64,
    ) -> DiskGuardReport {
        let level = if self.settings.enabled {
            volumes.iter().map(|v| v.level).max().unwrap_or(Level::Ok)
        } else {
            Level::Ok
        };
        let low: Vec<&GuardVolume> = volumes.iter().filter(|v| v.level == Level::Act).collect();
        let overridden =
            self.settings.enabled && !low.is_empty() && self.settings.starts_allowed(at);
        let refused = self.settings.enabled && !low.is_empty() && !overridden;
        let message = if !self.settings.enabled {
            Some("The disk guard is off (pons disk-guard set on).".to_owned())
        } else if let Some(v) = low.first() {
            // What cleanup just did there: this run's, or the one a start
            // ran a moment ago (then looked again).
            let cleaned = cleanups
                .iter()
                .rev()
                .chain(last_cleanup.as_ref())
                .find(|c| c.volume == v.volume && at - c.at <= RECENT_CLEANUP_SECS);
            Some(refusal(
                v,
                overridden.then_some(self.settings.starts_allowed_until),
                cleaned,
            ))
        } else {
            volumes.iter().find(|v| v.level == Level::Warn).map(warning)
        };
        DiskGuardReport {
            settings: self.settings.clone(),
            level,
            volumes,
            starts_refused: refused,
            starts_overridden: overridden,
            message,
            last_cleanup,
            cleanups,
            errors,
            checked_at: at,
        }
    }

    /// Clean finished lanes whose lanes folder is on volume `key`, oldest
    /// landing first, until free space is back above the warning line.
    /// `probe`: a path on the volume, to measure it again.
    fn clean_volume(
        &self,
        key: &str,
        space: &Space,
        repos: &[PathBuf],
        probe: &Path,
    ) -> GuardCleanup {
        let target = self
            .settings
            .warn_below(space.total)
            .or(self.settings.act_below(space.total))
            .unwrap_or(0);
        let mut free = space.free;
        let mut lanes = Vec::new();
        let mut skipped = Vec::new();
        let mut freed = 0;
        let again = |free: &mut u64| {
            if let Ok(now) = (self.measure)(probe) {
                *free = now.free;
            }
        };
        // Leftover trash first: it's already out of the lanes. Repos with
        // automatic cleanup off keep theirs, as they keep their lanes'.
        for root in repos {
            crate::lane_clean::empty_trash(root);
        }
        again(&mut free);
        for candidate in candidates(repos) {
            if free >= target {
                break;
            }
            let done: LaneCleanResult =
                crate::lane_clean::clean_finished_lane(&candidate.root, &candidate.lane);
            let item = GuardCleaned {
                repo: candidate.root.to_string_lossy().into_owned(),
                lane: candidate.lane.clone(),
                bytes: done.bytes,
                reason: done.reason.clone(),
            };
            match done.status.as_str() {
                "cleaned" => {
                    freed += done.bytes;
                    lanes.push(item);
                }
                "skipped" => skipped.push(item),
                _ => {}
            }
            again(&mut free);
        }
        let act = self.settings.act_below(space.total).unwrap_or(0);
        let enough = free >= act;
        let message = if lanes.is_empty() && enough {
            "Nothing needed cleaning.".to_owned()
        } else if lanes.is_empty() {
            format!(
                "No finished lane had build output to delete; {} free.",
                human_bytes(free)
            )
        } else {
            format!(
                "Deleted {} of build output from {}; {} free now{}.",
                human_bytes(freed),
                plural(lanes.len(), "finished lane"),
                human_bytes(free),
                if enough { "" } else { ", still not enough" }
            )
        };
        GuardCleanup {
            at: now(),
            volume: key.to_owned(),
            free_before: space.free,
            free_after: free,
            freed,
            lanes,
            skipped,
            enough,
            message,
        }
    }
}

/// A finished lane the guard may clean.
struct Candidate {
    root: PathBuf,
    lane: String,
    landed_at: i64,
}

/// Finished lanes in `repos` with automatic cleanup on, oldest landing
/// first. Whether each may really be cleaned now is stage 1's to say,
/// under the lane's lock. Lanes already cleaned at their change are walked
/// again: a build after landing keeps the change, and space is short.
fn candidates(repos: &[PathBuf]) -> Vec<Candidate> {
    let mut out = Vec::new();
    for root in repos {
        let Ok(repo) = pons_engine::PonsRepo::open(root) else {
            continue;
        };
        if !repo.config().lane_clean_auto {
            continue;
        }
        let landed = repo.lane_landed_times().unwrap_or_default();
        for record in repo.lane_records().unwrap_or_default() {
            if record.status != pons_core::LaneStatus::Landed {
                continue;
            }
            out.push(Candidate {
                root: root.clone(),
                landed_at: landed
                    .get(&record.name)
                    .copied()
                    .unwrap_or(record.created_at),
                lane: record.name,
            });
        }
    }
    out.sort_by(|a, b| (a.landed_at, &a.root, &a.lane).cmp(&(b.landed_at, &b.root, &b.lane)));
    out
}

/// What finished lanes in `repos` would free now.
#[derive(Default)]
struct Found {
    bytes: u64,
    lanes: usize,
    by_hand: u64,
}

/// Stage 1's dry run over every finished lane in `repos` (changes nothing).
fn reclaimable(repos: &[PathBuf]) -> Found {
    let mut found = Found::default();
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return found;
    };
    for root in repos {
        let Ok(repo) = pons_engine::PonsRepo::open(root) else {
            continue;
        };
        let auto = repo.config().lane_clean_auto;
        let Ok(report) = runtime.block_on(crate::lane_clean::clean(&repo, None, true, true)) else {
            continue;
        };
        for lane in report.lanes.iter().filter(|l| l.status == "would_clean") {
            if auto {
                found.bytes += lane.bytes;
                found.lanes += 1;
            } else {
                found.by_hand += lane.bytes;
            }
        }
    }
    found
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// Where a volume is, for messages: its first place.
fn where_(v: &GuardVolume) -> String {
    v.places
        .first()
        .map(|p| p.path.clone())
        .unwrap_or_else(|| v.volume.clone())
}

fn reclaim_text(reclaimable: Option<u64>, lanes: usize, by_hand: u64) -> String {
    let mut text = match reclaimable {
        Some(bytes) if bytes > 0 => format!(
            " Finished lanes' build output would free {} ({}).",
            human_bytes(bytes),
            plural(lanes, "lane")
        ),
        _ => String::new(),
    };
    if by_hand > 0 {
        text.push_str(&format!(
            " {} more is in finished lanes of projects with automatic cleanup off (pons lane clean --finished there).",
            human_bytes(by_hand)
        ));
    }
    text
}

fn low_event(space: &Space, memo: &VolumeMemo) -> GuardEvent {
    let body = match memo.reclaimable {
        Some(bytes) if bytes > 0 => format!(
            "Finished lanes' build output would free {}. Open Pons to clean it.",
            human_bytes(bytes)
        ),
        _ => "Pons has no finished lanes' build output to clean there; free some space.".to_owned(),
    };
    event(
        format!("Disk space is low: {} free", human_bytes(space.free)),
        body,
    )
}

fn warning(v: &GuardVolume) -> String {
    format!(
        "Free space is low: {} free on the volume holding {} (warning below {}).{}",
        human_bytes(v.free),
        where_(v),
        human_bytes(v.warn_below.unwrap_or(0)),
        reclaim_text(v.reclaimable, v.reclaimable_lanes, v.reclaimable_by_hand)
    )
}

/// How long a cleanup counts as just now, for a refusal saying what it
/// freed.
const RECENT_CLEANUP_SECS: i64 = 600;

/// What cleanup freed (and left alone), for a refusal.
fn cleaned_text(c: &GuardCleanup) -> String {
    let mut text = format!(" Cleaning finished lanes freed {}", human_bytes(c.freed));
    if !c.lanes.is_empty() {
        text.push_str(&format!(" ({})", plural(c.lanes.len(), "lane")));
    }
    text.push('.');
    for s in &c.skipped {
        text.push_str(&format!(
            " Lane {} was left alone: {}.",
            s.lane,
            s.reason.as_deref().unwrap_or("it's busy")
        ));
    }
    text
}

fn refusal(
    v: &GuardVolume,
    overridden_until: Option<i64>,
    cleaned: Option<&GuardCleanup>,
) -> String {
    let head = format!(
        "Free space is critically low: {} free on the volume holding {} (Pons cleans finished lanes below {}).{}",
        human_bytes(v.free),
        where_(v),
        human_bytes(v.act_below.unwrap_or(0)),
        cleaned.map(cleaned_text).unwrap_or_default(),
    );
    match overridden_until {
        Some(until) => format!(
            "{head} Agents start anyway: the owner's override lasts {} more minute(s).",
            ((until - now()).max(0) + 59) / 60
        ),
        None => format!(
            "{head}{} Agent starts are refused until there's more room: free some space, or let agents start anyway with `pons disk-guard override` (the owner's; lasts an hour).",
            reclaim_text(v.reclaimable, v.reclaimable_lanes, v.reclaimable_by_hand)
        ),
    }
}

// ---------- this machine ----------

impl Guard<'static> {
    /// The guard for this machine: its settings, its places, the disk (or
    /// the fake one tests set up) and `~/.pons/disk-guard.json`.
    fn here() -> Result<Self, String> {
        Ok(Guard {
            settings: pons_core::disk_guard::read_settings()?,
            places: places(),
            measure: &measure,
            state: state_path(),
        })
    }
}

/// The machine-wide lock a cleaning check holds, so two processes don't
/// clean at once: `None` when another still has it after `wait`.
fn guard_lock(wait: Duration) -> Option<std::fs::File> {
    let dir = pons_core::registry::pons_home().join("locks");
    std::fs::create_dir_all(&dir).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("disk-guard.lock"))
        .ok()?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

/// Run `mode` for this machine on the calling thread (not inside an async
/// runtime). Cleaning modes wait (up to two minutes) for another process's
/// cleaning check, then only look if it's still going.
fn run_here(mode: Mode) -> Result<DiskGuardReport, String> {
    let guard = Guard::here()?;
    let cleans = matches!(mode, Mode::Check { .. } | Mode::CleanNow);
    if !cleans {
        return Ok(guard.run(mode));
    }
    match guard_lock(Duration::from_secs(120)) {
        Some(_held) => Ok(guard.run(mode)),
        None => Ok(guard.run(Mode::Reclaimable)),
    }
}

/// Run `work` on a thread of its own (cleanup has its own runtime, and the
/// repos it opens aren't `Send`).
async fn on_own_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pons-disk-guard".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|e| e.to_string())?;
    rx.await
        .map_err(|_| "the disk guard's thread vanished".to_owned())?
}

/// `pons disk-guard`: free space, thresholds and what's reclaimable,
/// changing nothing but the remembered reclaimable figures.
/// `reclaimable`: work out what finished lanes would free where that's
/// stale (otherwise only on volumes below the warning line, and from what
/// was remembered).
pub async fn show(reclaimable: bool) -> Result<DiskGuardReport, String> {
    on_own_thread(move || {
        let guard = Guard::here()?;
        let low = guard
            .measure_all()
            .volumes
            .values()
            .any(|(s, _)| guard.settings.level(s.total, s.free) >= Level::Warn);
        Ok(guard.run(if reclaimable || low {
            Mode::Reclaimable
        } else {
            Mode::Look
        }))
    })
    .await
}

/// A check now (`ponsd`'s every few minutes): record levels, tell the
/// owner, and clean volumes below the action line.
pub async fn check() -> Result<DiskGuardReport, String> {
    on_own_thread(|| run_here(Mode::Check { only: None })).await
}

/// `pons disk-guard clean`: clean finished lanes on every volume below the
/// warning line now, oldest first, until it's back above it.
pub async fn clean_now() -> Result<DiskGuardReport, String> {
    on_own_thread(|| run_here(Mode::CleanNow)).await
}

/// What `pons disk-guard set` changes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuardChange {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub warn_percent: Option<f64>,
    #[serde(default)]
    pub warn_gb: Option<f64>,
    #[serde(default)]
    pub act_percent: Option<f64>,
    #[serde(default)]
    pub act_gb: Option<f64>,
    /// Back to the default thresholds (and on).
    #[serde(default)]
    pub reset: bool,
    /// Let agents start for this many minutes even below the action line.
    #[serde(default)]
    pub allow_starts_minutes: Option<u64>,
    /// End the override.
    #[serde(default)]
    pub end_override: bool,
}

impl GuardChange {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.warn_percent.is_none()
            && self.warn_gb.is_none()
            && self.act_percent.is_none()
            && self.act_gb.is_none()
            && !self.reset
            && self.allow_starts_minutes.is_none()
            && !self.end_override
    }
}

/// `pons disk-guard set` / `override`: change this machine's settings (the
/// owner's: refused inside the main chat and agent runs), then show.
pub async fn set(change: GuardChange) -> Result<DiskGuardReport, String> {
    if !change.is_empty() {
        crate::chat::approvals::refuse_owner_only_in_runs("the disk guard's settings")?;
        let mut s = pons_core::disk_guard::read_settings()?;
        if change.reset {
            s = GuardSettings {
                starts_allowed_until: s.starts_allowed_until,
                ..GuardSettings::default()
            };
        }
        if let Some(v) = change.enabled {
            s.enabled = v;
        }
        if let Some(v) = change.warn_percent {
            s.warn_percent = v;
        }
        if let Some(v) = change.warn_gb {
            s.warn_gb = v;
        }
        if let Some(v) = change.act_percent {
            s.act_percent = v;
        }
        if let Some(v) = change.act_gb {
            s.act_gb = v;
        }
        if let Some(minutes) = change.allow_starts_minutes {
            let secs = i64::try_from(minutes.max(1).saturating_mul(60)).unwrap_or(i64::MAX);
            s.starts_allowed_until = now().saturating_add(secs);
        }
        if change.end_override {
            s.starts_allowed_until = 0;
        }
        pons_core::disk_guard::save_settings(&s)?;
    }
    show(false).await
}

// ---------- before starting work ----------

/// Before an agent starts in repo `repo`: measure its volumes, and if one
/// is below the action line, clean finished lanes there first. Still below
/// it: refused (saying why and what to do) unless the owner's override is
/// on. Otherwise warnings to pass on, if free space is low.
pub(crate) async fn before_agent_start(repo: &Path) -> Result<Vec<String>, String> {
    let root = pons_engine::find_root(repo).unwrap_or_else(|_| repo.to_path_buf());
    on_own_thread(move || {
        let settings = pons_core::disk_guard::read_settings()?;
        if !settings.enabled {
            return Ok(Vec::new());
        }
        let name = crate::notify::repo_display_name(&root);
        let mine = Guard {
            settings: settings.clone(),
            places: repo_places(&root, &name),
            measure: &measure,
            state: state_path(),
        };
        let first = mine.run(Mode::Look);
        let low: BTreeSet<String> = first
            .volumes
            .iter()
            .filter(|v| v.level == Level::Act)
            .map(|v| v.volume.clone())
            .collect();
        let report = if low.is_empty() {
            first
        } else {
            // Clean (every repo's finished lanes on those volumes), then
            // look again at this repo's.
            run_here(Mode::Check { only: Some(low) })?;
            Guard {
                settings: pons_core::disk_guard::read_settings()?,
                ..mine
            }
            .run(Mode::Look)
        };
        if report.starts_refused {
            return Err(format!(
                "Not starting an agent. {}",
                report.message.unwrap_or_default()
            ));
        }
        Ok(report.message.into_iter().collect())
    })
    .await
}

/// Before a lane is created in repo `root`: if one of its volumes is below
/// the action line, start cleaning finished lanes in the background (a
/// lane is cheap; it's created either way).
pub(crate) fn before_lane_new(root: &Path) {
    let Ok(settings) = pons_core::disk_guard::read_settings() else {
        return;
    };
    if !settings.enabled {
        return;
    }
    let name = crate::notify::repo_display_name(root);
    let low: BTreeSet<String> = repo_places(root, &name)
        .iter()
        .filter_map(|p| measure(&p.path).ok())
        .filter(|s| settings.level(s.total, s.free) == Level::Act)
        .map(|s| s.volume)
        .collect();
    if low.is_empty() {
        return;
    }
    crate::lane_clean::in_background("disk-guard", move || {
        if let Err(e) = run_here(Mode::Check { only: Some(low) }) {
            eprintln!("pons: disk guard: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1_000_000_000;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A scratch repo with landed lanes, each holding `bytes` of build
    /// output in `target/debug/app`, landed in the order given; and
    /// `open` lanes with unlanded work and the same output.
    async fn repo_with(
        landed: &[(&str, usize)],
        open: &[&str],
    ) -> (tempfile::TempDir, PathBuf, PathBuf) {
        crate::chat::tests::temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("app.txt"), "one\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let mut repo = pons_engine::PonsRepo::init(&root).await.unwrap();
        let lanes = tmp.path().join("lanes");
        repo.set_lanes_dir(&lanes).unwrap();
        let who = || pons_core::Provenance {
            actor: pons_core::Actor::agent("claude", None),
            thread: None,
        };
        let all: Vec<(&str, usize)> = landed
            .iter()
            .copied()
            .chain(open.iter().map(|n| (*n, 1000)))
            .collect();
        for (name, bytes) in all {
            let view = repo.lane_new(name, "a change", who()).await.unwrap();
            let lane = PathBuf::from(&view.lane.path);
            std::fs::write(lane.join(format!("{name}.txt")), "work\n").unwrap();
            std::fs::create_dir_all(lane.join("target/debug")).unwrap();
            std::fs::write(lane.join("target/debug/app"), vec![b'x'; bytes]).unwrap();
        }
        for (name, _) in landed {
            repo.land(name).await.unwrap();
            // Landing queues stage 1's own cleanup; let it finish, then put
            // the build output back (a lane built again after landing, or
            // one automatic cleanup missed).
            crate::lane_clean::wait_for_background();
            // Landing times are whole seconds: keep the order clear.
            std::thread::sleep(Duration::from_millis(1100));
        }
        for (name, bytes) in landed {
            let lane = lanes.join(name);
            std::fs::create_dir_all(lane.join("target/debug")).unwrap();
            std::fs::write(lane.join("target/debug/app"), vec![b'x'; *bytes]).unwrap();
        }
        let lanes = std::fs::canonicalize(lanes).unwrap();
        (tmp, root, lanes)
    }

    /// One fake volume holding everything: `free` when the lanes' build
    /// output is gone, less a gigabyte per kilobyte of it.
    fn disk(lanes: &Path, total: u64, free: u64) -> impl Fn(&Path) -> Result<Space, String> {
        let lanes = lanes.to_path_buf();
        move |_path: &Path| {
            let used: u64 = std::fs::read_dir(&lanes)
                .unwrap()
                .flatten()
                .map(|e| tree_bytes(&e.path().join("target")))
                .sum();
            Ok(Space {
                total,
                free: free.saturating_sub(used * 1_000_000),
                volume: "v".into(),
            })
        }
    }

    fn guard<'a>(
        root: &Path,
        state: &Path,
        measure: Measure<'a>,
        settings: GuardSettings,
    ) -> Guard<'a> {
        Guard {
            settings,
            places: repo_places(root, "repo"),
            measure,
            state: state.to_path_buf(),
        }
    }

    /// Below the action line: finished lanes go oldest first, only until
    /// free space is back above the warning line; a lane with unlanded
    /// work is never touched; the owner hears what was freed.
    #[tokio::test(flavor = "multi_thread")]
    async fn below_the_action_line_the_oldest_finished_lanes_go_until_above_warning() {
        let (tmp, root, lanes) = repo_with(
            &[("old", 10_000), ("mid", 10_000), ("new", 10_000)],
            &["busy"],
        )
        .await;
        let state = tmp.path().join("state.json");
        let (root2, lanes2, state2) = (root.clone(), lanes.clone(), state.clone());
        let report = on_own_thread(move || {
            // 1000 GB; build output is 30 GB of lanes plus 1 GB unlanded:
            // 40 GB free once it's gone, 9 GB now (below 15 GB).
            let measure = disk(&lanes2, 1000 * G, 40 * G);
            let g = guard(&root2, &state2, &measure, GuardSettings::default());
            Ok(g.run(Mode::Check { only: None }))
        })
        .await
        .unwrap();
        let cleanup = &report.cleanups[0];
        let names: Vec<&str> = cleanup.lanes.iter().map(|l| l.lane.as_str()).collect();
        // 9 → 19 → 29 (still below 30) → 39: all three, oldest first.
        assert_eq!(names, ["old", "mid", "new"], "{report:#?}");
        assert!(
            cleanup.enough && cleanup.free_after >= 30 * G,
            "{cleanup:?}"
        );
        assert_eq!(cleanup.freed, 30_000);
        assert!(lanes.join("busy/target/debug/app").exists());
        assert_eq!(report.level, Level::Ok);
        assert!(!report.starts_refused);
        let events = read_state(&state).events;
        assert!(
            events.iter().any(|e| e.title.contains("freed")),
            "{events:?}"
        );
    }

    /// Only as much as it takes: with room enough after one lane, the
    /// newer ones keep their build output.
    #[tokio::test(flavor = "multi_thread")]
    async fn cleaning_stops_once_above_the_warning_line() {
        let (tmp, root, lanes) = repo_with(&[("old", 20_000), ("new", 20_000)], &[]).await;
        let state = tmp.path().join("state.json");
        let (root2, lanes2) = (root.clone(), lanes.clone());
        let report = on_own_thread(move || {
            // 54 GB free once it's gone; 14 GB now; 34 GB after one lane.
            let measure = disk(&lanes2, 1000 * G, 54 * G);
            Ok(guard(&root2, &state, &measure, GuardSettings::default())
                .run(Mode::Check { only: None }))
        })
        .await
        .unwrap();
        let names: Vec<&str> = report.cleanups[0]
            .lanes
            .iter()
            .map(|l| l.lane.as_str())
            .collect();
        assert_eq!(names, ["old"], "{report:#?}");
        assert!(lanes.join("new/target/debug/app").exists());
        assert!(!lanes.join("old/target/debug").exists());
    }

    /// Cleanup can't free enough: the owner is told once, starts are
    /// refused with what to do, and the override lets them through.
    #[tokio::test(flavor = "multi_thread")]
    async fn not_enough_refuses_starts_until_the_override() {
        let (tmp, root, lanes) = repo_with(&[("done", 1_000)], &["busy"]).await;
        let state = tmp.path().join("state.json");
        let (root2, lanes2, state2) = (root.clone(), lanes.clone(), state.clone());
        let (first, second, overridden) = on_own_thread(move || {
            // 5 GB free at best: below 15 GB whatever is cleaned.
            let measure = disk(&lanes2, 1000 * G, 7 * G);
            let g = guard(&root2, &state2, &measure, GuardSettings::default());
            let first = g.run(Mode::Check { only: None });
            let second = g.run(Mode::Check { only: None });
            let over = guard(
                &root2,
                &state2,
                &measure,
                GuardSettings {
                    starts_allowed_until: now() + 600,
                    ..GuardSettings::default()
                },
            )
            .run(Mode::Look);
            Ok((first, second, over))
        })
        .await
        .unwrap();
        assert!(first.starts_refused, "{first:#?}");
        let message = first.message.clone().unwrap();
        assert!(
            message.contains("critically low") && message.contains("pons disk-guard override"),
            "{message}"
        );
        // It says what cleanup managed: the one finished lane's 1 GB.
        assert_eq!(first.cleanups[0].freed, 1_000);
        assert!(
            message.contains("Cleaning finished lanes freed 1.0 KB"),
            "{message}"
        );
        assert!(!first.cleanups[0].enough);
        assert!(lanes.join("busy/target/debug/app").exists());
        assert!(second.starts_refused);
        let paused = read_state(&state)
            .events
            .iter()
            .filter(|e| e.title.contains("paused"))
            .count();
        assert_eq!(paused, 1, "told once per streak");
        assert!(!overridden.starts_refused && overridden.starts_overridden);
        assert!(
            overridden.message.unwrap().contains("override"),
            "says why agents still start"
        );
    }

    /// Below the warning line: told once, with what finished lanes would
    /// free, and nothing is deleted.
    #[tokio::test(flavor = "multi_thread")]
    async fn below_the_warning_line_warns_once_and_deletes_nothing() {
        let (tmp, root, lanes) = repo_with(&[("done", 5_000)], &[]).await;
        let state = tmp.path().join("state.json");
        let (root2, lanes2, state2) = (root.clone(), lanes.clone(), state.clone());
        let (first, second) = on_own_thread(move || {
            // 20 GB free (below 30, above 15).
            let measure = disk(&lanes2, 1000 * G, 25 * G);
            let g = guard(&root2, &state2, &measure, GuardSettings::default());
            Ok((
                g.run(Mode::Check { only: None }),
                g.run(Mode::Check { only: None }),
            ))
        })
        .await
        .unwrap();
        assert_eq!(first.level, Level::Warn);
        assert!(first.cleanups.is_empty() && !first.starts_refused);
        assert_eq!(first.volumes[0].reclaimable, Some(5_000));
        assert_eq!(first.volumes[0].reclaimable_lanes, 1);
        assert!(first.message.unwrap().contains("would free"));
        assert_eq!(second.level, Level::Warn);
        let events = read_state(&state).events;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].body.contains("would free"), "{events:?}");
        assert!(lanes.join("done/target/debug/app").exists());
    }

    /// Off: nothing cleaned or refused, however low.
    #[tokio::test(flavor = "multi_thread")]
    async fn off_does_nothing() {
        let (tmp, root, lanes) = repo_with(&[("done", 1_000)], &[]).await;
        let state = tmp.path().join("state.json");
        let lanes2 = lanes.clone();
        let report = on_own_thread(move || {
            let measure = disk(&lanes2, 1000 * G, 2 * G);
            let off = GuardSettings {
                enabled: false,
                ..GuardSettings::default()
            };
            Ok(guard(&root, &state, &measure, off).run(Mode::Check { only: None }))
        })
        .await
        .unwrap();
        assert!(!report.starts_refused && report.cleanups.is_empty());
        assert!(lanes.join("done/target/debug/app").exists());
    }

    /// Repos with automatic cleanup off are left alone; what they hold is
    /// reported apart.
    #[tokio::test(flavor = "multi_thread")]
    async fn repos_with_automatic_cleanup_off_are_left_alone() {
        let (tmp, root, lanes) = repo_with(&[("done", 3_000)], &[]).await;
        let repo = pons_engine::PonsRepo::open(&root).unwrap();
        repo.set_lane_cleanup(Some(false), None, false).unwrap();
        drop(repo);
        let state = tmp.path().join("state.json");
        let lanes2 = lanes.clone();
        let report = on_own_thread(move || {
            let measure = disk(&lanes2, 1000 * G, 10 * G);
            Ok(guard(&root, &state, &measure, GuardSettings::default())
                .run(Mode::Check { only: None }))
        })
        .await
        .unwrap();
        assert!(report.cleanups[0].lanes.is_empty(), "{report:#?}");
        assert_eq!(report.volumes[0].reclaimable_by_hand, 3_000);
        assert!(report.message.unwrap().contains("automatic cleanup off"));
        assert!(lanes.join("done/target/debug/app").exists());
    }

    /// Automatic cleanup off covers everything the guard deletes, leftover
    /// trash included.
    #[tokio::test(flavor = "multi_thread")]
    async fn automatic_cleanup_off_keeps_leftover_trash() {
        let (tmp, root, lanes) = repo_with(&[("done", 3_000)], &[]).await;
        let repo = pons_engine::PonsRepo::open(&root).unwrap();
        repo.set_lane_cleanup(Some(false), None, false).unwrap();
        drop(repo);
        let trash = lanes.join(".pons-trash/old/target");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(trash.join("app"), vec![b'x'; 2_000]).unwrap();
        let state = tmp.path().join("state.json");
        let lanes2 = lanes.clone();
        let report = on_own_thread(move || {
            let measure = disk(&lanes2, 1000 * G, 10 * G);
            Ok(guard(&root, &state, &measure, GuardSettings::default()).run(Mode::CleanNow))
        })
        .await
        .unwrap();
        assert!(report.cleanups[0].lanes.is_empty(), "{report:#?}");
        assert!(trash.join("app").exists(), "trash kept");
        assert!(lanes.join("done/target/debug/app").exists());
    }

    /// With automatic cleanup on, the guard does empty leftover trash.
    #[tokio::test(flavor = "multi_thread")]
    async fn leftover_trash_goes_when_cleanup_is_on() {
        let (tmp, root, lanes) = repo_with(&[("done", 3_000)], &[]).await;
        let trash = lanes.join(".pons-trash/old/target");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(trash.join("app"), vec![b'x'; 2_000]).unwrap();
        let state = tmp.path().join("state.json");
        let lanes2 = lanes.clone();
        on_own_thread(move || {
            let measure = disk(&lanes2, 1000 * G, 10 * G);
            Ok(guard(&root, &state, &measure, GuardSettings::default()).run(Mode::CleanNow))
        })
        .await
        .unwrap();
        assert!(!trash.join("app").exists());
    }

    /// The per-lane cleanup reads the opt-out again under its lock: a lane
    /// listed before the owner turned cleanup off keeps its output.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_listed_lane_is_kept_once_cleanup_is_turned_off() {
        let (_tmp, root, lanes) = repo_with(&[("done", 3_000)], &[]).await;
        let listed = candidates(std::slice::from_ref(&root));
        assert_eq!(listed.len(), 1);
        let repo = pons_engine::PonsRepo::open(&root).unwrap();
        repo.set_lane_cleanup(Some(false), None, false).unwrap();
        drop(repo);
        let done = on_own_thread(move || {
            Ok(crate::lane_clean::clean_finished_lane(
                &listed[0].root,
                &listed[0].lane,
            ))
        })
        .await
        .unwrap();
        assert_eq!(done.status, "skipped", "{done:?}");
        assert!(lanes.join("done/target/debug/app").exists());
    }

    /// The review's case: with the action line's percentage left out of a
    /// hand-edited file, a small volume above its warning line isn't
    /// acted on, and below it cleanup still frees what it can.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_left_out_action_part_neither_refuses_nor_skips_cleanup() {
        let (tmp, root, lanes) = repo_with(&[("done", 5_000)], &[]).await;
        let state = tmp.path().join("state.json");
        let hand_edited = GuardSettings {
            act_percent: 0.0,
            ..GuardSettings::default()
        };
        let (root2, lanes2, state2) = (root.clone(), lanes.clone(), state.clone());
        let settings = hand_edited.clone();
        let above = on_own_thread(move || {
            // 50 GB volume, 10 GB free: above its 7.5 GB warning line.
            let measure = disk(&lanes2, 50 * G, 15 * G);
            Ok(guard(&root2, &state2, &measure, settings).run(Mode::Check { only: None }))
        })
        .await
        .unwrap();
        assert_eq!(above.level, Level::Ok, "{above:#?}");
        assert!(!above.starts_refused);
        let lanes2 = lanes.clone();
        let below = on_own_thread(move || {
            // 2 GB free, below the 7.5 GB line: the lane's 5 GB goes.
            let measure = disk(&lanes2, 50 * G, 7 * G);
            Ok(guard(&root, &state, &measure, hand_edited).run(Mode::Check { only: None }))
        })
        .await
        .unwrap();
        assert_eq!(below.cleanups[0].freed, 5_000, "{below:#?}");
        assert!(!lanes.join("done/target/debug").exists());
    }

    /// A fake disk frees what's deleted under its counted paths.
    #[test]
    fn the_fake_disk_counts_what_is_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("lane/target");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("app"), vec![0u8; 2_000]).unwrap();
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let fake: Fake = serde_json::from_value(serde_json::json!({
            "volumes": [
                {"prefix": "", "total": 100 * G, "free": 50 * G},
                {"prefix": tmp.path().join("lane"), "total": 100 * G, "free": 10 * G,
                 "count": [out], "scale": 1_000_000}
            ]
        }))
        .unwrap();
        let lane = fake.measure(&tmp.path().join("lane")).unwrap();
        assert_eq!(lane.free, 8 * G);
        assert_eq!(fake.measure(&other).unwrap().volume, "fake:0");
        std::fs::remove_file(tmp.path().join("lane/target/app")).unwrap();
        assert_eq!(fake.measure(&tmp.path().join("lane")).unwrap().free, 10 * G);
    }

    /// The watchers turn each new inbox entry into one notification.
    #[test]
    fn inbox_entries_become_notifications_once() {
        let events = vec![
            event("one".into(), "a".into()),
            event("two".into(), "b".into()),
        ];
        let seen: BTreeSet<String> = [events[0].id.clone()].into();
        let out = new_notifications(&events, &seen);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, NotifyKind::DiskSpace);
        assert_eq!(out[0].title, "two");
    }
}
