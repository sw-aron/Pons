//! Deleting build output from finished lanes (`pons lane clean`, after a
//! landing, and the daemon's sweep). The engine decides what counts as
//! build output, whether the lane's work is all landed, how it's moved out
//! and deleted safely (`pons_engine::clean`), and keeps the lane's lock
//! (`pons_engine::hold_lane`); this adds what only this layer knows: agents
//! running or queued in the lane, a preview serving from it, and follow-ups
//! waiting in its chat.
//!
//! Every path goes through [`clean_lane`], dry run included: check the lane
//! and plan without the lock, stop there for a dry run, then take the
//! lane's lock alone and, under it, check the lane folder, scan each
//! planned entry again (still the same, still ignored and untracked,
//! nothing protected inside), and after that last scan check the lane
//! itself (a fresh snapshot: same change, still finished, nothing new;
//! agents, queues, follow-ups, previews) right before the moves. Everything
//! that changes a lane (landing, unlanding, syncing, undoing, removing it,
//! recording new work) holds the same lock, shared, in the engine, and so
//! does whatever starts work in it (an agent, a queued agent or follow-up,
//! a preview) while it marks the lane busy ([`hold`]): each waits for the
//! moves, or happens before the last check and shows up in it. The moved
//! entries are then deleted, and what deleting keeps is reported with its
//! entry, never as cleaned.
//!
//! Automatic cleanup is internal, never a request: after a landing it only
//! queues the lane ([`after_land`]); the checks, the walk and the deletion
//! run on a background thread with its own repo handle, one cleanup at a
//! time, so neither the landing nor the daemon's repo thread waits for them.
//! `ponsd` runs `lane_clean` requests on a thread of their own too
//! ([`serve`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use pons_engine::{CleanItem, CleanLeft, PonsRepo};
use serde::{Deserialize, Serialize};

/// One lane's result in a [`LaneCleanReport`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaneCleanResult {
    pub lane: String,
    pub path: String,
    /// `cleaned`, `would_clean` (dry run), `nothing` (no build output) or
    /// `skipped` (see `reason`).
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The folders deleted (or that would be).
    #[serde(default)]
    pub items: Vec<CleanItem>,
    pub bytes: u64,
    /// What a rule named but stays, and why: a protected folder or nested
    /// repository inside it, another file system, a rename that failed, an
    /// entry that changed since it was planned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<CleanLeft>,
    /// Of `items` (counted in `bytes` too: out of the lane all the same),
    /// the Cargo profile folders kept as the build cache's seed for new
    /// lanes instead of deleted (when the build cache is on).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seeded: Vec<String>,
}

/// Result of [`crate::Request::LaneClean`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaneCleanReport {
    pub dry_run: bool,
    pub lanes: Vec<LaneCleanResult>,
    /// Total over `lanes`.
    pub bytes: u64,
}

/// Result of [`crate::Request::LaneCleanup`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaneCleanupSettings {
    /// Finished lanes are cleaned automatically.
    pub auto: bool,
    /// The build output list in effect.
    pub paths: Vec<String>,
    /// `paths` is the default list (the repo hasn't set its own).
    pub default: bool,
    /// Where removed lanes' private folders are archived.
    pub archive: String,
    /// What cleanup moved or meant to delete but kept, and why: the latest
    /// for each lane, and what's stuck in the trash folder.
    #[serde(default)]
    pub kept: Vec<CleanupKept>,
}

/// Something cleanup couldn't delete (see [`LaneCleanupSettings::kept`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CleanupKept {
    /// The lane it's from; none for leftover trash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// Relative to the lane (or the lanes folder, for leftover trash).
    pub path: String,
    pub reason: String,
}

pub(crate) fn settings(repo: &PonsRepo) -> LaneCleanupSettings {
    let config = repo.config();
    LaneCleanupSettings {
        auto: config.lane_clean_auto,
        paths: config.lane_clean_paths(),
        default: config.lane_clean.is_none(),
        archive: repo.private_archive_dir().to_string_lossy().into_owned(),
        kept: kept(repo),
    }
}

// ---------- what cleanup kept ----------

/// One read-change-write of the kept list at a time in this process.
static KEPT: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn kept_file(root: &Path) -> PathBuf {
    root.join(".pons").join("cleanup-kept.json")
}

fn read_kept(root: &Path) -> Vec<CleanupKept> {
    std::fs::read(kept_file(root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// What cleanup kept, for lanes that still exist and the trash.
fn kept(repo: &PonsRepo) -> Vec<CleanupKept> {
    let _one = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let lanes: Vec<String> = repo
        .lane_records()
        .map(|r| r.into_iter().map(|l| l.name).collect())
        .unwrap_or_default();
    read_kept(repo.root())
        .into_iter()
        .filter(|k| k.lane.as_ref().is_none_or(|l| lanes.contains(l)))
        .collect()
}

/// Replace what's recorded as kept from `lane` (none: the trash) with
/// `left`. Best effort: the cleanup's own report has it either way.
fn remember_kept(root: &Path, lane: Option<&str>, left: &[CleanLeft]) {
    let _one = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read_kept(root);
    let before = all.len();
    all.retain(|k| k.lane.as_deref() != lane);
    if before == all.len() && left.is_empty() {
        return;
    }
    all.extend(left.iter().map(|l| CleanupKept {
        lane: lane.map(str::to_owned),
        path: l.path.clone(),
        reason: l.reason.clone(),
    }));
    let file = kept_file(root);
    let tmp = file.with_extension("json.tmp");
    let Ok(bytes) = serde_json::to_vec_pretty(&all) else {
        return;
    };
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

/// Log what a cleanup kept (ponsd's log, or the terminal).
fn log_kept(lane: Option<&str>, left: &[CleanLeft]) {
    for l in left {
        match lane {
            Some(lane) => eprintln!("pons: cleanup kept {} in lane {lane}: {}", l.path, l.reason),
            None => eprintln!("pons: cleanup kept {}: {}", l.path, l.reason),
        }
    }
}

// ---------- the lane's lock ----------

/// How long (ms) a cleanup waits for whatever is changing the lane or
/// starting work in it before leaving the lane for next time.
static RESERVE_WAIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(10_000);

/// Hold lane `lane`'s lock, shared, while starting work in it (an agent, a
/// queued agent or follow-up, a preview), so a cleanup either sees the work
/// in its last check or runs after it has started. Waits while a cleanup
/// checks the lane and moves its build output out.
pub(crate) fn hold(root: &Path, lane: &str) -> Result<pons_engine::LaneHold, String> {
    pons_engine::hold_lane(root, lane).map_err(|e| e.to_string())
}

/// Take lane `lane`'s lock alone for the last check and moves: `None` when
/// something is changing the lane or starting in it (or another cleanup has
/// it).
fn reserve(root: &Path, lane: &str) -> Result<Option<pons_engine::LaneHold>, String> {
    let wait = Duration::from_millis(RESERVE_WAIT_MS.load(std::sync::atomic::Ordering::Relaxed));
    pons_engine::reserve_lane(root, lane, wait).map_err(|e| e.to_string())
}

// ---------- one lane ----------

/// Why something else is using the lane right now, if it is.
pub(crate) fn in_use(root: &Path, lane: &str) -> Option<String> {
    let repo = root.to_string_lossy();
    if crate::agents::current_run(&repo, lane).is_some_and(|r| r.running) {
        return Some("an agent is running in it".into());
    }
    if !crate::agent_queue::agent_queue_items(root, lane).is_empty() {
        return Some("an agent is queued for it".into());
    }
    if crate::agent_chat::has_queued_messages(&repo, lane) {
        return Some("messages are waiting in its chat".into());
    }
    let preview_runs = crate::preview::preview_list(Some(root))
        .unwrap_or_default()
        .into_iter()
        .any(|p| p.lane == lane && p.running);
    if preview_runs {
        return Some("its preview is running".into());
    }
    None
}

fn result(lane: &str, path: &Path, status: &str) -> LaneCleanResult {
    LaneCleanResult {
        lane: lane.to_owned(),
        path: path.to_string_lossy().into_owned(),
        status: status.into(),
        reason: None,
        items: Vec::new(),
        bytes: 0,
        left: Vec::new(),
        seeded: Vec::new(),
    }
}

fn skipped(lane: &str, path: &Path, reason: impl Into<String>) -> LaneCleanResult {
    LaneCleanResult {
        reason: Some(reason.into()),
        ..result(lane, path, "skipped")
    }
}

/// Why the lane must be left alone now, if it must.
fn refusal(root: &Path, state: &pons_engine::LaneCleanState, finished: bool) -> Option<String> {
    if finished && !state.landed {
        return Some("it hasn't landed".into());
    }
    state.blocker.clone().or_else(|| in_use(root, &state.lane))
}

/// Clean one lane, or with `dry_run` only say what would go. `finished`:
/// only if it landed. Unless it's a dry run, records the lane as checked at
/// its change when nothing was found or anything was deleted, so the sweep
/// leaves it until it moves on.
async fn clean_lane(
    repo: &PonsRepo,
    name: &str,
    patterns: &[String],
    finished: bool,
    dry_run: bool,
) -> Result<LaneCleanResult, String> {
    let err = |e: pons_engine::Error| e.to_string();
    // Check and plan, without the lock.
    let state = repo.lane_clean_state(name).await.map_err(err)?;
    let path = state.path.clone();
    if let Some(why) = refusal(repo.root(), &state, finished) {
        return Ok(skipped(name, &path, why));
    }
    let root = match repo.lane_root(name) {
        Ok(root) => root,
        Err(why) => return Ok(skipped(name, &path, why)),
    };
    let plan = pons_engine::lane_clean_plan(&root, patterns);
    if plan.items.is_empty() {
        if !dry_run {
            // Checked at this change: the sweep needn't walk it again.
            let _ = repo.record_lane_cleaned(name, &state.change_id);
            remember_kept(repo.root(), Some(name), &plan.left);
        }
        return Ok(LaneCleanResult {
            left: plan.left,
            ..result(name, &path, "nothing")
        });
    }
    if dry_run {
        return Ok(LaneCleanResult {
            bytes: plan.items.iter().map(|i| i.bytes).sum(),
            items: plan.items,
            left: plan.left,
            ..result(name, &path, "would_clean")
        });
    }

    #[cfg(test)]
    tests::phase("planned", repo.root(), name);
    // Under the lane's lock, which whatever changes the lane or starts work
    // in it also takes: everything again, right before the moves.
    let Some(hold) = reserve(repo.root(), name)? else {
        return Ok(skipped(
            name,
            &path,
            "something is changing it or starting in it",
        ));
    };
    if repo.lane_root(name).ok().as_ref() != Some(&root) {
        return Ok(skipped(
            name,
            &path,
            "its folder changed while it was being checked",
        ));
    }
    // Each entry: still what was planned, ignored and untracked, and with
    // nothing protected inside (it stays in the lane otherwise).
    let (ready, mut left) = pons_engine::lane_clean_recheck(&root, &plan.items);
    #[cfg(test)]
    tests::phase("scanned", repo.root(), name);
    // After that last scan, the lane itself: the same change, still
    // finished, nothing new in it, nothing running or waiting.
    let again = repo.lane_clean_state_held(name, &hold).await.map_err(err)?;
    if again.change_id != state.change_id {
        return Ok(skipped(
            name,
            &path,
            "it changed while it was being checked",
        ));
    }
    if let Some(why) = refusal(repo.root(), &again, finished) {
        return Ok(skipped(name, &path, why));
    }
    let out = pons_engine::lane_clean_take_out(&root, &ready);
    drop(hold);
    #[cfg(test)]
    tests::phase("moved", repo.root(), name);
    left.extend(out.left);
    // Out of the lane. With the build cache on, its Cargo profile folders
    // become the seed for new lanes rather than being deleted.
    let (taken, seeded) = repo.keep_build_seed(&root, out.taken);
    // Deleting is the slow part. What it keeps (a protected folder that
    // turned up inside, say) stays in the trash and is reported with its
    // entry.
    let (mut deleted, kept) = pons_engine::lane_clean_delete(&root, taken);
    let seeded_paths: Vec<String> = seeded.iter().map(|i| i.path.clone()).collect();
    deleted.extend(seeded);
    // Whatever stayed in the trash: the sweep tries the lane again (and
    // the trash collection reports what still can't go).
    if !deleted.is_empty() && kept.is_empty() {
        let _ = repo.record_lane_cleaned(name, &again.change_id);
    }
    left.extend(kept);
    let mut all_left = plan.left;
    all_left.extend(left);
    remember_kept(repo.root(), Some(name), &all_left);
    Ok(LaneCleanResult {
        bytes: deleted.iter().map(|i| i.bytes).sum(),
        items: deleted,
        left: all_left,
        seeded: seeded_paths,
        ..result(name, &path, "cleaned")
    })
}

// ---------- removing a finished lane ----------

/// Remove lane `name` only if it's finished, checked at the moment of
/// removal (`lane_remove_finished`, the storage view's Remove):
/// under the lane's lock alone, the one a cleanup's last check takes, a
/// fresh snapshot says it landed with nothing unlanded or conflicted, and
/// nothing runs or waits in it (agents, queues, follow-ups, previews).
/// Whatever starts work in the lane or changes it waits for that lock, so
/// nothing slips in between the check and the removal. Refused otherwise,
/// whatever the caller was shown before.
pub(crate) async fn remove_finished(
    repo: &PonsRepo,
    name: &str,
) -> Result<serde_json::Value, String> {
    let refused = |why: &str| format!("lane {name} wasn't removed: {why}");
    let Some(hold) = reserve(repo.root(), name)? else {
        return Err(refused("something is changing it or starting in it"));
    };
    #[cfg(test)]
    tests::phase("reserved", repo.root(), name);
    let state = repo
        .lane_clean_state_held(name, &hold)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(why) = refusal(repo.root(), &state, true) {
        return Err(refused(&why));
    }
    // No removal without a record of it for the lane's secrets (L120).
    let close = crate::begin_lane_close(repo, name).await?;
    let removed = match crate::preview::forget_lane(repo.root(), name) {
        Ok(()) => repo
            .lane_remove_held(name, &hold)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    drop(hold);
    crate::settle_lane_close(repo, close, "removed", removed).await?;
    Ok(serde_json::json!({ "removed": name }))
}

// ---------- requests ----------

/// Cleanup threads that haven't been waited for (see [`wait_for_background`]).
static PENDING: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

/// One automatic cleanup at a time in this process.
static AUTO: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn in_background(name: &str, work: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name(format!("pons-clean-{name}"))
        .spawn(work);
    if let Ok(handle) = spawned {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|h| !h.is_finished());
        pending.push(handle);
    }
}

/// Wait for cleanup started on other threads (after a landing). A request
/// run in-process (no daemon) calls this before it returns, since the
/// process may exit right after and cut a deletion short; ponsd never
/// waits.
pub(crate) fn wait_for_background() {
    loop {
        let pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
        if pending.is_empty() {
            return;
        }
        for handle in pending {
            let _ = handle.join();
        }
    }
}

/// `pons lane clean`: one lane (`lane`), or every finished lane. A dry run
/// changes nothing at all.
pub(crate) async fn clean(
    repo: &PonsRepo,
    lane: Option<String>,
    finished: bool,
    dry_run: bool,
) -> Result<LaneCleanReport, String> {
    let patterns = repo.config().lane_clean_paths();
    let records = repo.lane_records().map_err(|e| e.to_string())?;
    let names: Vec<String> = match (lane, finished) {
        (Some(lane), _) => vec![lane],
        (None, true) => records
            .iter()
            .filter(|l| l.status == pons_core::LaneStatus::Landed)
            .map(|l| l.name.clone())
            .collect(),
        (None, false) => {
            return Err("name a lane, or pass --finished for every finished lane".into());
        }
    };
    let mut report = LaneCleanReport {
        dry_run,
        lanes: Vec::new(),
        bytes: 0,
    };
    let many = names.len() > 1;
    for name in names {
        let done = match clean_lane(repo, &name, &patterns, finished, dry_run).await {
            Ok(done) => done,
            // One broken lane doesn't stop the others.
            Err(e) if many => {
                let path = records
                    .iter()
                    .find(|l| l.name == name)
                    .map(|l| PathBuf::from(&l.path))
                    .unwrap_or_default();
                skipped(&name, &path, e)
            }
            Err(e) => return Err(e),
        };
        report.bytes += done.bytes;
        report.lanes.push(done);
    }
    Ok(report)
}

/// Automatic cleanup (on in the repo's settings) of `lanes`, or of every
/// finished lane plus leftover trash: lanes that landed and haven't been
/// cleaned at their current change. Runs on the calling thread with its
/// own repo handle, after any other automatic cleanup in this process.
fn auto_clean(root: &Path, lanes: Option<Vec<String>>) -> Result<LaneCleanReport, String> {
    let _one = AUTO.lock().unwrap_or_else(|e| e.into_inner());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let mut report = LaneCleanReport {
            dry_run: false,
            lanes: Vec::new(),
            bytes: 0,
        };
        let repo = PonsRepo::open(root).map_err(|e| e.to_string())?;
        let config = repo.config();
        if !config.lane_clean_auto {
            return Ok(report);
        }
        let patterns = config.lane_clean_paths();
        if lanes.is_none() {
            // Leftovers of cleanups a process exit cut short (or that
            // deleting kept): what still stays is logged and kept in view.
            let left = pons_engine::empty_all_trash(&repo.lanes_dir());
            log_kept(None, &left);
            remember_kept(root, None, &left);
            // A build cache left behind after it was turned off, or what an
            // interrupted capture left in one.
            pons_engine::build_cache::sweep(root, &config);
        }
        for record in repo.lane_records().map_err(|e| e.to_string())? {
            let wanted = lanes.as_ref().is_none_or(|l| l.contains(&record.name));
            let fresh = repo.lane_cleaned_at(&record.name).as_deref() == Some(&record.change_id);
            if !wanted || fresh || record.status != pons_core::LaneStatus::Landed {
                continue;
            }
            let done = clean_lane(&repo, &record.name, &patterns, true, false)
                .await
                .unwrap_or_else(|e| skipped(&record.name, Path::new(&record.path), e));
            report.bytes += done.bytes;
            report.lanes.push(done);
        }
        Ok(report)
    })
}

/// The disk guard's cleanup of one finished lane (see `crate::disk_guard`):
/// stage 1's, exactly as automatic cleanup runs it (the same checks, lock
/// and deletion), on the calling thread with its own repo handle, after any
/// other automatic cleanup in this process. Must not be called from inside
/// an async runtime.
pub(crate) fn clean_finished_lane(root: &Path, lane: &str) -> LaneCleanResult {
    let _one = AUTO.lock().unwrap_or_else(|e| e.into_inner());
    let run = || -> Result<LaneCleanResult, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(async {
            let repo = PonsRepo::open(root).map_err(|e| e.to_string())?;
            let config = repo.config();
            // Read again under the lock: the owner may have turned it off
            // since the guard listed this lane.
            if !config.lane_clean_auto {
                return Ok(skipped(
                    lane,
                    Path::new(""),
                    "automatic cleanup is off in this project",
                ));
            }
            let patterns = config.lane_clean_paths();
            clean_lane(&repo, lane, &patterns, true, false).await
        })
    };
    let done = run().unwrap_or_else(|e| skipped(lane, Path::new(""), e));
    log_kept(Some(lane), &done.left);
    done
}

/// Delete what interrupted cleanups left in the repo's trash folder now
/// (the disk guard, before it cleans lanes), if automatic cleanup is on
/// there: what stays is logged and kept in view, as the sweep does.
pub(crate) fn empty_trash(root: &Path) {
    let _one = AUTO.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(repo) = PonsRepo::open(root) else {
        return;
    };
    if !repo.config().lane_clean_auto {
        return;
    }
    let left = pons_engine::empty_all_trash(&repo.lanes_dir());
    log_kept(None, &left);
    remember_kept(repo.root(), None, &left);
}

/// After a landing: queue the lane for automatic cleanup, if that's on.
/// Reads the settings and nothing else; never fails or slows the landing.
pub(crate) fn after_land(repo: &PonsRepo, lane: &str) {
    if !repo.config().lane_clean_auto {
        return;
    }
    let root = repo.root().to_path_buf();
    let name = lane.to_owned();
    in_background(lane, move || {
        match auto_clean(&root, Some(vec![name.clone()])) {
            Ok(report) => {
                for done in &report.lanes {
                    log_kept(Some(&done.lane), &done.left);
                }
            }
            Err(e) => eprintln!("pons: cleaning lane {name} after landing: {e}"),
        }
    });
}

/// Run a `lane_clean` request (`pons lane clean`) for `ponsd` on a thread
/// of its own with its own repo handle: the walk and the deletion can take
/// a while, and every other request for the repo waits on its thread.
pub async fn serve(root: &Path, request: crate::Request) -> Result<serde_json::Value, String> {
    let crate::Request::LaneClean {
        lane,
        finished,
        dry_run,
    } = request
    else {
        return Err("not a lane_clean request".into());
    };
    let root = root.to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pons-clean".into())
        .spawn(move || {
            let run = || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                runtime.block_on(async {
                    let repo = PonsRepo::open(&root).map_err(|e| e.to_string())?;
                    clean(&repo, lane, finished, dry_run).await
                })
            };
            let _ = tx.send(run());
        })
        .map_err(|e| e.to_string())?;
    let report = rx
        .await
        .map_err(|_| "the cleanup thread vanished".to_owned())??;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

/// The daemon's sweep for one repo: finished lanes skipped earlier (an
/// agent that landed its own lane was still running then), and leftover
/// trash. Runs on its own thread, not the repo's.
pub async fn sweep(root: &Path) -> Result<LaneCleanReport, String> {
    let root = root.to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pons-clean-sweep".into())
        .spawn(move || {
            let _ = tx.send(auto_clean(&root, None));
        })
        .map_err(|e| e.to_string())?;
    rx.await
        .map_err(|_| "the cleanup thread vanished".to_owned())?
}

/// Readable sizes for reports: `1.4 GB`, `320 MB`, `12 KB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[cfg(unix)]
    use std::time::Instant;

    type Hook = Box<dyn Fn(&str, &Path, &str)>;

    thread_local! {
        /// Runs at each phase of a cleanup on this thread: `planned`
        /// (before the lane's lock), `scanned` (under it, after the last
        /// scan of the build output) and `moved` (entries in the trash,
        /// not yet deleted); and `reserved` when removing a finished lane
        /// (under the lane's lock, before the last check).
        static HOOK: RefCell<Option<Hook>> = RefCell::new(None);
    }

    pub(super) fn phase(name: &str, root: &Path, lane: &str) {
        HOOK.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook(name, root, lane);
            }
        });
    }

    /// Run `f` (with the repo root and the lane) at `phase` of cleanups on
    /// this thread, until [`off`].
    #[cfg(unix)]
    fn on(phase: &'static str, f: impl Fn(&Path, &str) + 'static) {
        HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |at: &str, root: &Path, lane: &str| {
                if at == phase {
                    f(root, lane);
                }
            }))
        });
    }

    #[cfg(unix)]
    fn off() {
        HOOK.with(|hook| *hook.borrow_mut() = None);
    }

    #[cfg(unix)]
    fn lane_dir(root: &Path, lane: &str) -> PathBuf {
        root.parent().unwrap().join("lanes").join(lane)
    }

    #[cfg(unix)]
    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A repo with a landed lane `done` holding a build's worth of output
    /// (`files` installed packages).
    #[cfg(unix)]
    async fn landed_lane(files: usize) -> (tempfile::TempDir, PonsRepo, PathBuf) {
        crate::chat::tests::temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
        std::fs::write(root.join("app.txt"), "one\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let mut repo = PonsRepo::init(&root).await.unwrap();
        repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
        let who = pons_core::Provenance {
            actor: pons_core::Actor::agent("claude", None),
            thread: None,
        };
        let view = repo.lane_new("done", "a change", who).await.unwrap();
        let lane = PathBuf::from(&view.lane.path);
        std::fs::write(lane.join("app.txt"), "two\n").unwrap();
        std::fs::create_dir_all(lane.join("target/debug")).unwrap();
        std::fs::write(lane.join("target/debug/app"), "bin").unwrap();
        for i in 0..files {
            let pkg = lane.join(format!("node_modules/p{i}"));
            std::fs::create_dir_all(&pkg).unwrap();
            std::fs::write(pkg.join("package.json"), "{}").unwrap();
            std::fs::write(pkg.join("index.js"), "x").unwrap();
        }
        (tmp, repo, lane)
    }

    /// The tests that change how long a cleanup waits, one at a time.
    #[cfg(unix)]
    async fn wait_lock() -> tokio::sync::MutexGuard<'static, ()> {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        LOCK.lock().await
    }

    /// New work in the lane after planning: the last check (a fresh
    /// snapshot under the lock) sees it, and nothing goes.
    #[cfg(unix)]
    #[tokio::test]
    async fn work_that_starts_during_planning_stops_the_cleanup() {
        let (_tmp, repo, lane) = landed_lane(2).await;
        repo.land("done").await.unwrap();
        let dry = clean(&repo, Some("done".into()), false, true)
            .await
            .unwrap();
        assert_eq!(dry.lanes[0].status, "would_clean", "{dry:?}");

        on("planned", |root, lane| {
            std::fs::write(lane_dir(root, lane).join("new.txt"), "new work\n").unwrap();
        });
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        off();
        let done = &report.lanes[0];
        assert_eq!(done.status, "skipped", "{done:?}");
        assert!(
            done.reason.as_deref().unwrap().contains("unlanded"),
            "{done:?}"
        );
        assert!(lane.join("target/debug/app").exists());
        assert!(lane.join("node_modules/p0/index.js").exists());
        assert_eq!(repo.lane_cleaned_at("done"), None);
    }

    /// Something starting in the lane (it holds the lock while it marks
    /// the lane busy) during planning: the cleanup leaves the lane.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_during_planning_stops_the_cleanup() {
        let _one = wait_lock().await;
        RESERVE_WAIT_MS.store(200, std::sync::atomic::Ordering::Relaxed);
        let (_tmp, repo, lane) = landed_lane(2).await;
        repo.land("done").await.unwrap();
        let held: std::rc::Rc<RefCell<Option<pons_engine::LaneHold>>> = Default::default();
        let keep = held.clone();
        on("planned", move |root, lane| {
            *keep.borrow_mut() = Some(hold(root, lane).unwrap());
        });
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        off();
        assert_eq!(report.lanes[0].status, "skipped", "{report:?}");
        assert!(lane.join("target/debug/app").exists());
        drop(held);
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        assert_eq!(report.lanes[0].status, "cleaned", "{report:?}");
        assert!(!lane.join("target/debug").exists());
        wait_for_background();
        RESERVE_WAIT_MS.store(10_000, std::sync::atomic::Ordering::Relaxed);
    }

    /// A dry run changes nothing: no move, no trash emptied, nothing
    /// recorded, whatever else the request says.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dry_run_changes_nothing() {
        let (tmp, repo, lane) = landed_lane(2).await;
        repo.land("done").await.unwrap();
        let leftover = tmp.path().join("lanes/.pons-trash/done/old/file");
        std::fs::create_dir_all(leftover.parent().unwrap()).unwrap();
        std::fs::write(&leftover, "from an interrupted cleanup").unwrap();
        for (lane_arg, finished) in [(Some("done".to_owned()), false), (None, true)] {
            let report = clean(&repo, lane_arg, finished, true).await.unwrap();
            assert!(report.dry_run);
            assert_eq!(report.lanes[0].status, "would_clean", "{report:?}");
            assert!(report.bytes > 0);
        }
        wait_for_background();
        assert!(lane.join("target/debug/app").exists());
        assert!(leftover.exists());
        assert_eq!(repo.lane_cleaned_at("done"), None);
        // And a request that still says `auto` (older clients) is just a dry run.
        let req: crate::Request = serde_json::from_value(serde_json::json!({
            "method": "lane_clean",
            "params": {"lane": "done", "dry_run": true, "auto": true}
        }))
        .unwrap();
        assert!(!req.is_write());
        let value = crate::execute(&repo, req).await.unwrap();
        assert_eq!(value["lanes"][0]["status"], "would_clean");
        wait_for_background();
        assert!(lane.join("target/debug/app").exists());
        assert!(leftover.exists());
    }

    /// Removing a finished lane checks it again when it removes, whatever
    /// a check before the owner's confirmation said: work written after
    /// that check (here, right as the removal takes the lane's lock) keeps
    /// the lane.
    #[cfg(unix)]
    #[tokio::test]
    async fn work_after_the_check_stops_removing_a_finished_lane() {
        let (_tmp, repo, lane) = landed_lane(1).await;
        repo.land("done").await.unwrap();
        // What the storage view checks before asking.
        let dry = clean(&repo, Some("done".into()), true, true).await.unwrap();
        assert_eq!(dry.lanes[0].status, "would_clean", "{dry:?}");

        on("reserved", |root, lane| {
            std::fs::write(lane_dir(root, lane).join("new.txt"), "new work\n").unwrap();
        });
        let err = remove_finished(&repo, "done").await.unwrap_err();
        off();
        assert!(err.contains("unlanded"), "{err}");
        assert!(lane.join("new.txt").exists());
        assert!(
            repo.lane_records()
                .unwrap()
                .iter()
                .any(|l| l.name == "done")
        );
    }

    /// Something starting in the lane between the check and the removal:
    /// still starting (it holds the lock), the removal is refused; and
    /// once the removal has the lane, a start waits until the lane is gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_after_the_check_stops_removing_a_finished_lane() {
        let _one = wait_lock().await;
        RESERVE_WAIT_MS.store(200, std::sync::atomic::Ordering::Relaxed);
        let (_tmp, repo, lane) = landed_lane(1).await;
        repo.land("done").await.unwrap();
        let starting = hold(repo.root(), "done").unwrap();
        let err = remove_finished(&repo, "done").await.unwrap_err();
        assert!(err.contains("starting in it"), "{err}");
        assert!(lane.exists());
        drop(starting);

        // A start that comes while the removal checks: it gets the lane
        // only after the lane is gone.
        let (tx, rx) = std::sync::mpsc::channel();
        on("reserved", move |root, name| {
            let (root, name, tx) = (root.to_owned(), name.to_owned(), tx.clone());
            std::thread::spawn(move || {
                let started = hold(&root, &name);
                let _ = tx.send((started.is_ok(), lane_dir(&root, &name).exists()));
            });
            // Give it time to try.
            std::thread::sleep(Duration::from_millis(200));
        });
        let removed = remove_finished(&repo, "done").await;
        off();
        RESERVE_WAIT_MS.store(10_000, std::sync::atomic::Ordering::Relaxed);
        assert!(removed.is_ok(), "{removed:?}");
        let (started, lane_there) = rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(started);
        assert!(!lane_there, "a start got in before the removal");
        assert!(!lane.exists());
    }

    /// A lane that hasn't landed is never removed as finished.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unlanded_lane_is_not_removed_as_finished() {
        let (_tmp, repo, lane) = landed_lane(0).await;
        let err = remove_finished(&repo, "done").await.unwrap_err();
        assert!(
            err.contains("hasn't landed") || err.contains("unlanded"),
            "{err}"
        );
        assert!(lane.join("app.txt").exists());
    }

    /// Landing only queues the cleanup: it returns while the cleanup still
    /// waits (here for a starter holding the lane), however much output
    /// there is; the cleanup finishes once the lane is free.
    #[cfg(unix)]
    #[tokio::test]
    async fn landing_does_not_wait_for_cleanup() {
        let _one = wait_lock().await;
        let (_tmp, repo, lane) = landed_lane(3000).await;
        let starter = hold(repo.root(), "done").unwrap();
        let started = Instant::now();
        crate::execute(
            &repo,
            crate::Request::Land {
                lane: "done".into(),
                allow_secrets: Vec::new(),
                drop_frozen_edits: false,
                waived_version: None,
                set: None,
            },
        )
        .await
        .unwrap();
        let took = started.elapsed();
        // The cleanup hasn't moved anything yet: it's waiting for the lane.
        assert!(lane.join("target/debug/app").exists());
        assert!(lane.join("node_modules/p2999/index.js").exists());
        drop(starter);
        let waited = Instant::now();
        wait_for_background();
        assert!(!lane.join("target/debug").exists());
        assert!(!lane.join("node_modules/p2999").exists());
        assert!(
            repo.lane_cleaned_at("done").is_some(),
            "recorded once it ran"
        );
        eprintln!(
            "landing took {took:?}; the cleanup after it {:?}",
            waited.elapsed()
        );
    }

    /// New work written after the last scan of the build output, while
    /// the cleanup holds the lane: the final check (a fresh snapshot) runs
    /// after that scan, right before the moves, and sees it.
    #[cfg(unix)]
    #[tokio::test]
    async fn work_written_during_the_final_scan_stops_the_cleanup() {
        let (_tmp, repo, lane) = landed_lane(2).await;
        repo.land("done").await.unwrap();
        on("scanned", |root, lane| {
            std::fs::write(lane_dir(root, lane).join("late.txt"), "new work\n").unwrap();
        });
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        off();
        let done = &report.lanes[0];
        assert_eq!(done.status, "skipped", "{done:?}");
        assert!(
            done.reason.as_deref().unwrap().contains("unlanded"),
            "{done:?}"
        );
        assert!(lane.join("target/debug/app").exists());
        assert!(lane.join("node_modules/p0/index.js").exists());
        assert_eq!(repo.lane_cleaned_at("done"), None);
    }

    /// Unland changes the lane, so it takes the lane's lock like a start
    /// does: it waits while a cleanup checks and moves (here, held in the
    /// middle of that), and the cleanup's moves happen while the lane is
    /// still landed. The unland goes ahead once the cleanup is done.
    #[cfg(unix)]
    #[tokio::test]
    async fn unland_waits_while_a_cleanup_holds_the_lane() {
        let (_tmp, repo, lane) = landed_lane(2).await;
        let landed = repo.land("done").await.unwrap();
        let change = landed.change_id.clone();
        type Unland = std::thread::JoinHandle<Result<(), String>>;
        let unland: std::rc::Rc<RefCell<Option<Unland>>> = Default::default();
        let waited: std::rc::Rc<std::cell::Cell<bool>> = Default::default();
        let (thread, saw) = (unland.clone(), waited.clone());
        on("scanned", move |root, lane| {
            let (root, lane, change) = (root.to_path_buf(), lane.to_owned(), change.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            *thread.borrow_mut() = Some(std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let result = runtime.block_on(async {
                    let repo = PonsRepo::open(&root).map_err(|e| e.to_string())?;
                    repo.unland(&lane, &change)
                        .await
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                });
                let _ = tx.send(());
                result
            }));
            // While the cleanup holds the lane, the unland can't finish.
            saw.set(rx.recv_timeout(Duration::from_secs(2)).is_err());
        });
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        off();
        assert!(
            waited.get(),
            "the unland finished while the cleanup held the lane"
        );
        let done = &report.lanes[0];
        assert_eq!(done.status, "cleaned", "{done:?}");
        assert!(!lane.join("target/debug").exists());
        let unlanded = unland.borrow_mut().take().unwrap().join().unwrap();
        assert!(unlanded.is_ok(), "{unlanded:?}");
    }

    /// A protected folder that turns up in a planned entry after planning:
    /// the last check, under the lane's lock, looks inside each entry again
    /// right before the move, and the entry stays whole in the lane.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_entry_that_gains_a_protected_folder_stays_in_the_lane() {
        let (_tmp, repo, lane) = landed_lane(2).await;
        repo.land("done").await.unwrap();
        on("planned", |root, lane| {
            let note = lane_dir(root, lane).join("target/debug/new/.pons-private/note.md");
            std::fs::create_dir_all(note.parent().unwrap()).unwrap();
            std::fs::write(note, "mine\n").unwrap();
        });
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        off();
        let done = &report.lanes[0];
        assert_eq!(done.status, "cleaned", "{done:?}");
        assert!(
            done.items.iter().all(|i| i.path != "target/debug"),
            "{done:?}"
        );
        assert!(
            done.left
                .iter()
                .any(|l| l.path == "target/debug" && l.reason.contains(".pons-private")),
            "{done:?}"
        );
        assert_eq!(
            std::fs::read_to_string(lane.join("target/debug/new/.pons-private/note.md")).unwrap(),
            "mine\n"
        );
        assert!(lane.join("target/debug/app").exists());
        assert!(!lane.join("node_modules/p0").exists());
    }

    /// What deleting the trash keeps (here a repository that turned up in an
    /// entry after it was moved out) is reported with that entry and why,
    /// never as cleaned.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_the_trash_keeps_is_reported_not_cleaned() {
        let (tmp, repo, lane) = landed_lane(2).await;
        repo.land("done").await.unwrap();
        on("moved", |root, lane| {
            let trash = root.parent().unwrap().join("lanes/.pons-trash").join(lane);
            let entry = std::fs::read_dir(&trash)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.join("app").exists())
                .unwrap();
            std::fs::create_dir_all(entry.join("inner/.git")).unwrap();
            std::fs::write(entry.join("inner/.git/HEAD"), "ref\n").unwrap();
        });
        let report = clean(&repo, Some("done".into()), false, false)
            .await
            .unwrap();
        off();
        wait_for_background();
        let done = &report.lanes[0];
        assert_eq!(done.status, "cleaned", "{done:?}");
        assert!(
            done.items.iter().all(|i| i.path != "target/debug"),
            "{done:?}"
        );
        assert_eq!(done.bytes, done.items.iter().map(|i| i.bytes).sum::<u64>());
        let kept = done
            .left
            .iter()
            .find(|l| l.path == "target/debug")
            .unwrap_or_else(|| panic!("target/debug isn't reported: {done:?}"));
        assert!(
            kept.reason.contains(".git") && kept.reason.contains(".pons-trash"),
            "{kept:?}"
        );
        // The repository is still there, in the trash, and nothing else is.
        let trash = tmp.path().join("lanes/.pons-trash/done");
        let entries: Vec<PathBuf> = std::fs::read_dir(&trash)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(entries[0].join("inner/.git/HEAD").exists());
        assert!(!lane.join("target/debug").exists());
    }

    /// Automatic cleanup keeps what it couldn't delete where the owner sees
    /// it (`pons lane-cleanup`, the desktop's build output row): after a
    /// landing, with the lane's entry (and the lane is tried again); then
    /// what the sweep's trash collection keeps, until it's gone.
    #[cfg(unix)]
    #[test]
    fn automatic_cleanup_keeps_what_it_could_not_delete_in_view() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (tmp, repo, _lane) = runtime.block_on(landed_lane(1));
        runtime.block_on(repo.land("done")).unwrap();
        let root = repo.root().to_path_buf();
        // A repository turns up in the moved-out target/debug.
        on("moved", |root, lane| {
            let trash = root.parent().unwrap().join("lanes/.pons-trash").join(lane);
            let entry = std::fs::read_dir(&trash)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.join("app").exists())
                .unwrap();
            std::fs::create_dir_all(entry.join("inner/.git")).unwrap();
        });
        // As after a landing (on this thread, for the hook).
        auto_clean(&root, Some(vec!["done".into()])).unwrap();
        off();
        let kept = settings(&repo).kept;
        assert!(
            kept.iter().any(|k| k.lane.as_deref() == Some("done")
                && k.path == "target/debug"
                && k.reason.contains(".pons-trash")),
            "{kept:?}"
        );
        assert_eq!(repo.lane_cleaned_at("done"), None, "tried again later");

        // The sweep: the trash still can't be emptied, and says so; the
        // lane itself has nothing left.
        auto_clean(&root, None).unwrap();
        let kept = settings(&repo).kept;
        assert!(
            kept.len() == 1
                && kept[0].lane.is_none()
                && kept[0].path.starts_with(".pons-trash/done/")
                && kept[0].reason.contains(".git"),
            "{kept:?}"
        );
        assert!(repo.lane_cleaned_at("done").is_some());

        // Once the owner deals with it, the next sweep forgets it.
        let trash = tmp.path().join("lanes/.pons-trash/done");
        for entry in std::fs::read_dir(&trash).unwrap() {
            std::fs::remove_dir_all(entry.unwrap().path().join("inner")).unwrap();
        }
        auto_clean(&root, None).unwrap();
        assert_eq!(settings(&repo).kept, Vec::new());
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_bytes(12), "12 B");
        assert_eq!(human_bytes(1_400_000_000), "1.4 GB");
        assert_eq!(human_bytes(320_000_000), "320 MB");
    }

    /// What starts work in a lane holds the same lock as everything that
    /// changes it: shared, so starts don't wait for each other, and a
    /// cleanup waits for them.
    #[test]
    fn starts_share_the_lane_lock_with_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join(".pons")).unwrap();
        let first = hold(root, "a").unwrap();
        let second = pons_engine::hold_lane(root, "a").unwrap();
        assert!(first.is_held() && second.is_held());
        assert!(reserve_with(root, "a", Duration::ZERO).is_none());
        drop((first, second));
        assert!(reserve_with(root, "a", Duration::from_secs(5)).is_some());
    }

    fn reserve_with(root: &Path, lane: &str, wait: Duration) -> Option<pons_engine::LaneHold> {
        pons_engine::reserve_lane(root, lane, wait).unwrap()
    }
}
