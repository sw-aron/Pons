//! What the file watcher saw, per workspace, for snapshots that only look at
//! changed paths (see `pons_engine::FsMonitor`).
//!
//! The watcher's event handler (on notify's thread) records every changed
//! path into the [`Tracker`] as it arrives, with no debounce. The repo thread
//! reads it in two ways:
//!
//! - **Auto-snapshots.** [`Tracker::take_ready`] says which workspaces have
//!   been quiet for the debounce period (or busy for too long), so the repo
//!   thread can snapshot them.
//! - **Every snapshot of a watched workspace**, auto or requested, calls
//!   [`FsMonitor::begin_snapshot`], which hands over the paths changed since
//!   the last snapshot. Before that it syncs with the watcher: it writes a
//!   cookie file into the workspace's `.jj` and waits until the watcher
//!   reports it, so every change made before the snapshot started has been
//!   recorded (watchman does the same). An edit followed immediately by
//!   `pons snapshot` is never missed.
//!
//! A workspace falls back to a full scan when the tracker can't vouch for
//! its list: before its first snapshot (nothing recorded what changed while
//! nobody watched), after a watcher error, a rescan notice (inotify queue
//! overflow, FSEvents dropping events), a `.gitignore` or
//! `.git/info/exclude` change, more than [`MAX_PATHS`] pending paths, a
//! cookie that never arrived, a failed snapshot, or when the working copy's
//! tree isn't the one the last watched snapshot left (a checkout, sync or
//! land rewrote it). The repo thread also schedules a full scan of every
//! workspace every [`FULL_SCAN_EVERY`] as a safety net against events the
//! OS lost without saying so.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use notify_debouncer_full::notify::event::{AccessKind, AccessMode, EventKind};
use notify_debouncer_full::notify::{self, Event};

/// More pending paths than this and a full scan is cheaper than a long list.
pub const MAX_PATHS: usize = 20_000;

/// How often every watched workspace gets a full scan anyway.
pub const FULL_SCAN_EVERY: Duration = Duration::from_secs(15 * 60);

/// How long a snapshot waits for its cookie before scanning everything.
const COOKIE_TIMEOUT: Duration = Duration::from_secs(2);

/// Auto-snapshot a workspace that never goes quiet at least this often,
/// in debounce periods.
const MAX_DELAY_FACTOR: u32 = 10;

const COOKIE_PREFIX: &str = "pons-watch-cookie-";

/// Test hooks (only with `PONS_WATCH_TEST_HOOKS=1`): creating
/// `.jj/pons-test-<name>` in a workspace acts as if the OS had sent a rescan
/// notice, or pauses/resumes recording events, as if the OS dropped them.
const TEST_RESCAN: &str = "pons-test-rescan";
const TEST_PAUSE: &str = "pons-test-pause";
const TEST_RESUME: &str = "pons-test-resume";

#[derive(Debug)]
struct Workspace {
    lane: Option<String>,
    /// Paths (relative to the workspace) changed since the last snapshot
    /// began.
    pending: BTreeSet<PathBuf>,
    /// Why the next snapshot must scan everything, if it must.
    full: Option<&'static str>,
    /// The tree the working copy recorded after the last watched snapshot.
    tree: Option<String>,
    /// For auto-snapshots: when the first and the latest unsnapshotted
    /// events arrived.
    dirty_since: Option<Instant>,
    last_event: Option<Instant>,
    paused: bool,
}

impl Workspace {
    fn new(lane: Option<String>) -> Self {
        Self {
            lane,
            pending: BTreeSet::new(),
            full: Some("first snapshot since watching"),
            tree: None,
            dirty_since: None,
            last_event: None,
            paused: false,
        }
    }

    fn mark_full(&mut self, reason: &'static str) {
        if self.full.is_none() {
            self.full = Some(reason);
        }
        self.pending.clear();
    }

    fn touch(&mut self, now: Instant) {
        self.dirty_since.get_or_insert(now);
        self.last_event = Some(now);
    }
}

#[derive(Default)]
struct State {
    /// Keyed by the workspace directory exactly as Pons records it (the repo
    /// root, or the lane's path), which is what snapshots are asked for.
    workspaces: HashMap<PathBuf, Workspace>,
    /// Prefixes events may arrive under (the key, and its canonical form,
    /// since FSEvents reports `/private/var/...` for `/var/...`), most
    /// specific first.
    prefixes: Vec<(PathBuf, PathBuf)>,
    /// Cookies a snapshot is waiting for, and whether they've arrived.
    cookies: HashMap<String, bool>,
    /// Plain git moved HEAD or a ref in the main checkout.
    refs_moved: Option<Instant>,
}

/// Which workspaces to auto-snapshot now.
#[derive(Debug, Default, PartialEq)]
pub struct Ready {
    pub lanes: Vec<Option<String>>,
    pub refs_moved: bool,
}

pub struct Tracker {
    root: PathBuf,
    state: Mutex<State>,
    cookie_arrived: Condvar,
    next_cookie: AtomicU64,
    test_hooks: bool,
}

impl Tracker {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            state: Mutex::default(),
            cookie_arrived: Condvar::new(),
            next_cookie: AtomicU64::new(0),
            test_hooks: std::env::var("PONS_WATCH_TEST_HOOKS").as_deref() == Ok("1"),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Track exactly these workspaces (directory -> lane, None for the main
    /// checkout). New ones start out needing a full scan.
    pub fn set_workspaces(&self, desired: &HashMap<PathBuf, Option<String>>) {
        let mut state = self.lock();
        state.workspaces.retain(|dir, _| desired.contains_key(dir));
        for (dir, lane) in desired {
            state
                .workspaces
                .entry(dir.clone())
                .or_insert_with(|| Workspace::new(lane.clone()));
        }
        let mut prefixes = Vec::new();
        for dir in desired.keys() {
            prefixes.push((dir.clone(), dir.clone()));
            if let Ok(canonical) = pons_platform::paths::canonicalize(dir)
                && &canonical != dir
            {
                prefixes.push((canonical, dir.clone()));
            }
        }
        prefixes.sort_by_key(|(prefix, _)| std::cmp::Reverse(prefix.components().count()));
        state.prefixes = prefixes;
    }

    /// Record one watcher event. Returns whether an auto-snapshot may be due.
    pub fn record(&self, event: notify::Result<Event>, now: Instant) -> bool {
        let mut state = self.lock();
        let event = match event {
            Ok(event) => event,
            Err(_) => {
                // We don't know what was lost.
                for ws in state.workspaces.values_mut() {
                    ws.mark_full("watcher error");
                    ws.touch(now);
                }
                return true;
            }
        };
        if matches!(event.kind, EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write))
        {
            // Reads (including our own snapshots hashing files) change nothing.
            return false;
        }
        if event.need_rescan() || event.paths.is_empty() {
            let mut matched = false;
            for path in &event.paths {
                if let Some((key, _)) = owner(&state, path) {
                    let ws = state.workspaces.get_mut(&key).expect("owner exists");
                    ws.mark_full("watcher rescan");
                    ws.touch(now);
                    matched = true;
                }
            }
            if !matched {
                for ws in state.workspaces.values_mut() {
                    ws.mark_full("watcher rescan");
                    ws.touch(now);
                }
            }
            return true;
        }
        let mut wake = false;
        let mut cookie_arrived = false;
        for path in &event.paths {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or("");
            let in_jj = path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n == ".jj");
            if in_jj && name.starts_with(COOKIE_PREFIX) {
                if let Some(seen) = state.cookies.get_mut(name) {
                    *seen = true;
                    cookie_arrived = true;
                }
                continue;
            }
            if in_jj && self.test_hooks && name.starts_with("pons-test-") {
                if let Some((key, _)) = owner(&state, path) {
                    let ws = state.workspaces.get_mut(&key).expect("owner exists");
                    match name {
                        TEST_RESCAN => {
                            ws.mark_full("watcher rescan");
                            ws.touch(now);
                            wake = true;
                        }
                        TEST_PAUSE => ws.paused = true,
                        TEST_RESUME => ws.paused = false,
                        _ => {}
                    }
                }
                continue;
            }
            if let Ok(rel) = path.strip_prefix(self.root.join(".git")) {
                if rel == Path::new("HEAD")
                    || rel == Path::new("packed-refs")
                    || rel.starts_with("refs")
                {
                    state.refs_moved.get_or_insert(now);
                    wake = true;
                } else if rel == Path::new("info/exclude") {
                    // Every workspace's base ignores come from here.
                    for ws in state.workspaces.values_mut() {
                        ws.mark_full(".git/info/exclude changed");
                        ws.touch(now);
                    }
                    wake = true;
                }
                continue;
            }
            let Some((key, rel)) = owner(&state, path) else {
                continue;
            };
            if is_bookkeeping(&rel) {
                continue;
            }
            let ws = state.workspaces.get_mut(&key).expect("owner exists");
            if ws.paused {
                continue;
            }
            if rel.file_name().is_some_and(|n| n == ".gitignore") {
                ws.mark_full(".gitignore changed");
            } else if ws.full.is_none() {
                ws.pending.insert(rel);
                if ws.pending.len() > MAX_PATHS {
                    ws.mark_full("too many changed paths");
                }
            }
            ws.touch(now);
            wake = true;
        }
        drop(state);
        if cookie_arrived {
            self.cookie_arrived.notify_all();
        }
        wake
    }

    /// When the next auto-snapshot is due, if any workspace has unsnapshotted
    /// events.
    pub fn next_due(&self, debounce: Duration) -> Option<Instant> {
        let state = self.lock();
        let max_delay = debounce * MAX_DELAY_FACTOR;
        state
            .workspaces
            .values()
            .filter_map(|ws| Some((ws.last_event? + debounce).min(ws.dirty_since? + max_delay)))
            .chain(state.refs_moved.map(|t| t + debounce))
            .min()
    }

    /// Workspaces that are due for an auto-snapshot: quiet for `debounce`, or
    /// busy for ten times that. Clears their due state.
    pub fn take_ready(&self, debounce: Duration, now: Instant) -> Ready {
        let mut state = self.lock();
        let max_delay = debounce * MAX_DELAY_FACTOR;
        let mut ready = Ready::default();
        if state.refs_moved.is_some_and(|t| now >= t + debounce) {
            state.refs_moved = None;
            ready.refs_moved = true;
        }
        for ws in state.workspaces.values_mut() {
            let (Some(first), Some(last)) = (ws.dirty_since, ws.last_event) else {
                continue;
            };
            if now >= last + debounce || now >= first + max_delay {
                ws.dirty_since = None;
                ws.last_event = None;
                ready.lanes.push(ws.lane.clone());
            }
        }
        // Main checkout first (it adopts git commits), then lanes by name.
        ready.lanes.sort();
        ready
    }

    /// The periodic safety net: scan every workspace in full, now.
    pub fn schedule_full_scans(&self, now: Instant) {
        let mut state = self.lock();
        for ws in state.workspaces.values_mut() {
            ws.mark_full("periodic full scan");
            ws.touch(now);
        }
    }

    /// Wait until the watcher has reported everything that happened in
    /// `workspace` before now, by writing a cookie and waiting to see it.
    fn sync(&self, workspace: &Path) -> bool {
        let n = self.next_cookie.fetch_add(1, Ordering::Relaxed);
        let name = format!("{COOKIE_PREFIX}{}-{n}", std::process::id());
        let path = workspace.join(".jj").join(&name);
        self.lock().cookies.insert(name.clone(), false);
        let mut arrived = std::fs::write(&path, b"").is_ok();
        if arrived {
            let state = self.lock();
            let (state, timeout) = self
                .cookie_arrived
                .wait_timeout_while(state, COOKIE_TIMEOUT, |s| {
                    s.cookies.get(&name) == Some(&false)
                })
                .unwrap_or_else(|e| e.into_inner());
            arrived = !timeout.timed_out() || state.cookies.get(&name) == Some(&true);
        }
        self.lock().cookies.remove(&name);
        let _ = std::fs::remove_file(&path);
        arrived
    }

    /// For logs: why the next snapshot of `workspace` will be a full scan.
    pub fn full_reason(&self, workspace: &Path) -> Option<&'static str> {
        let state = self.lock();
        match state.workspaces.get(workspace) {
            Some(ws) => ws.full,
            None => Some("not watched"),
        }
    }

    /// The directory of a lane (None: the main checkout).
    pub fn workspace_dir(&self, lane: Option<&str>) -> Option<PathBuf> {
        let state = self.lock();
        state
            .workspaces
            .iter()
            .find(|(_, ws)| ws.lane.as_deref() == lane)
            .map(|(dir, _)| dir.clone())
    }

    fn take_changes(&self, workspace: &Path, tree: &str) -> Option<Vec<PathBuf>> {
        let mut state = self.lock();
        let ws = state.workspaces.get_mut(workspace)?;
        let pending = std::mem::take(&mut ws.pending);
        let full = ws.full.take();
        if full.is_some() || ws.tree.as_deref() != Some(tree) {
            return None;
        }
        Some(pending.into_iter().collect())
    }
}

impl pons_engine::FsMonitor for Tracker {
    fn begin_snapshot(&self, workspace: &Path, tree: &str) -> Option<Vec<PathBuf>> {
        if !self.lock().workspaces.contains_key(workspace) {
            return None;
        }
        if !self.sync(workspace) {
            // Events may still be in flight; take the list (it's covered by
            // the full scan) and scan everything.
            let _ = self.take_changes(workspace, tree);
            return None;
        }
        self.take_changes(workspace, tree)
    }

    fn end_snapshot(&self, workspace: &Path, tree: Option<&str>) {
        let mut state = self.lock();
        if let Some(ws) = state.workspaces.get_mut(workspace) {
            match tree {
                Some(tree) => ws.tree = Some(tree.to_owned()),
                None => {
                    ws.tree = None;
                    ws.mark_full("previous snapshot failed");
                }
            }
        }
    }
}

/// The workspace that owns `path` (the most specific one, in case a lane
/// lives inside the repo), and the path relative to it.
fn owner(state: &State, path: &Path) -> Option<(PathBuf, PathBuf)> {
    state.prefixes.iter().find_map(|(prefix, key)| {
        path.strip_prefix(prefix)
            .ok()
            .map(|rel| (key.clone(), rel.to_owned()))
    })
}

/// Changes inside `.jj`, `.git` and `.pons` are Pons's and git's own
/// bookkeeping, never part of a snapshot.
pub fn is_bookkeeping(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(name) => name == ".jj" || name == ".git" || name == ".pons",
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use notify_debouncer_full::notify::event::{CreateKind, Flag, ModifyKind, RemoveKind};
    use pons_engine::FsMonitor;

    use super::*;

    fn tracker() -> Tracker {
        let t = Tracker::new("/repo".into());
        let mut ws = HashMap::new();
        ws.insert(PathBuf::from("/repo"), None);
        ws.insert(PathBuf::from("/lanes/a"), Some("a".to_owned()));
        ws.insert(PathBuf::from("/repo/inner"), Some("inner".to_owned()));
        t.set_workspaces(&ws);
        t
    }

    fn ev(kind: EventKind, paths: &[&str]) -> notify::Result<Event> {
        let mut e = Event::new(kind);
        for p in paths {
            e = e.add_path(PathBuf::from(p));
        }
        Ok(e)
    }

    fn modify(paths: &[&str]) -> notify::Result<Event> {
        ev(EventKind::Modify(ModifyKind::Any), paths)
    }

    /// Pretend a snapshot of `ws` finished at tree "t0", so lists are trusted.
    fn settle(t: &Tracker, ws: &str) {
        let _ = t.take_changes(Path::new(ws), "t0");
        t.end_snapshot(Path::new(ws), Some("t0"));
    }

    fn take(t: &Tracker, ws: &str) -> Option<Vec<PathBuf>> {
        t.take_changes(Path::new(ws), "t0")
    }

    fn paths(list: &[&str]) -> Option<Vec<PathBuf>> {
        Some(list.iter().map(PathBuf::from).collect())
    }

    #[test]
    fn first_snapshot_is_full_then_paths_accumulate() {
        let t = tracker();
        let now = Instant::now();
        assert!(t.record(modify(&["/lanes/a/src/x.rs"]), now));
        assert_eq!(take(&t, "/lanes/a"), None, "nothing vouches for the past");
        t.end_snapshot(Path::new("/lanes/a"), Some("t0"));

        t.record(modify(&["/lanes/a/src/x.rs", "/lanes/a/y.rs"]), now);
        t.record(
            ev(EventKind::Create(CreateKind::File), &["/lanes/a/new.txt"]),
            now,
        );
        t.record(
            ev(EventKind::Remove(RemoveKind::Any), &["/lanes/a/old"]),
            now,
        );
        assert_eq!(
            take(&t, "/lanes/a"),
            paths(&["new.txt", "old", "src/x.rs", "y.rs"])
        );
        // Taking consumes the list.
        assert_eq!(take(&t, "/lanes/a"), paths(&[]));
    }

    #[test]
    fn paths_go_to_the_most_specific_workspace() {
        let t = tracker();
        for ws in ["/repo", "/repo/inner", "/lanes/a"] {
            settle(&t, ws);
        }
        let now = Instant::now();
        t.record(
            modify(&["/repo/README.md", "/repo/inner/x.txt", "/elsewhere/f"]),
            now,
        );
        assert_eq!(take(&t, "/repo"), paths(&["README.md"]));
        assert_eq!(take(&t, "/repo/inner"), paths(&["x.txt"]));
        assert_eq!(take(&t, "/lanes/a"), paths(&[]));
    }

    #[test]
    fn bookkeeping_and_reads_are_ignored() {
        let t = tracker();
        settle(&t, "/lanes/a");
        let now = Instant::now();
        assert!(!t.record(
            modify(&[
                "/lanes/a/.jj/working_copy/tree_state",
                "/lanes/a/.git",
                "/repo/.git/objects/ab/cd"
            ]),
            now
        ));
        assert!(!t.record(
            ev(
                EventKind::Access(AccessKind::Close(AccessMode::Read)),
                &["/lanes/a/src/x.rs"]
            ),
            now
        ));
        assert_eq!(take(&t, "/lanes/a"), paths(&[]));
        assert_eq!(t.take_ready(Duration::ZERO, now), Ready::default());
    }

    #[test]
    fn gitignore_and_exclude_force_full_scans() {
        let t = tracker();
        settle(&t, "/lanes/a");
        settle(&t, "/repo");
        let now = Instant::now();
        t.record(modify(&["/lanes/a/sub/.gitignore", "/lanes/a/x"]), now);
        assert_eq!(take(&t, "/lanes/a"), None);
        assert_eq!(take(&t, "/repo"), paths(&[]));

        settle(&t, "/lanes/a");
        t.record(modify(&["/repo/.git/info/exclude"]), now);
        assert_eq!(take(&t, "/lanes/a"), None);
        assert_eq!(take(&t, "/repo"), None);
    }

    #[test]
    fn rescans_errors_and_overflow_force_full_scans() {
        let t = tracker();
        settle(&t, "/lanes/a");
        settle(&t, "/repo");
        let now = Instant::now();
        // A rescan notice for one workspace.
        t.record(
            Ok(Event::new(EventKind::Other)
                .set_flag(Flag::Rescan)
                .add_path("/lanes/a".into())),
            now,
        );
        assert_eq!(take(&t, "/lanes/a"), None);
        assert_eq!(take(&t, "/repo"), paths(&[]));

        // A rescan notice without paths (inotify queue overflow): all.
        settle(&t, "/lanes/a");
        settle(&t, "/repo");
        t.record(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)), now);
        assert_eq!(take(&t, "/lanes/a"), None);
        assert_eq!(take(&t, "/repo"), None);

        // A watcher error: all.
        settle(&t, "/lanes/a");
        t.record(Err(notify::Error::generic("boom")), now);
        assert_eq!(take(&t, "/lanes/a"), None);

        // Too many paths.
        settle(&t, "/lanes/a");
        for i in 0..=MAX_PATHS {
            t.record(modify(&[&format!("/lanes/a/f{i}")]), now);
        }
        assert_eq!(take(&t, "/lanes/a"), None);
    }

    #[test]
    fn a_rewritten_working_copy_or_failed_snapshot_forces_a_full_scan() {
        let t = tracker();
        settle(&t, "/lanes/a");
        let now = Instant::now();
        t.record(modify(&["/lanes/a/x"]), now);
        // Something else (a sync, a land) checked out another tree.
        assert_eq!(t.take_changes(Path::new("/lanes/a"), "t1"), None);

        settle(&t, "/lanes/a");
        t.end_snapshot(Path::new("/lanes/a"), None);
        assert_eq!(take(&t, "/lanes/a"), None);
    }

    #[test]
    fn events_during_a_snapshot_are_kept_for_the_next() {
        let t = tracker();
        settle(&t, "/lanes/a");
        let now = Instant::now();
        t.record(modify(&["/lanes/a/before"]), now);
        assert_eq!(take(&t, "/lanes/a"), paths(&["before"]));
        // The snapshot is running; an edit lands.
        t.record(modify(&["/lanes/a/during"]), now);
        t.end_snapshot(Path::new("/lanes/a"), Some("t0"));
        assert_eq!(take(&t, "/lanes/a"), paths(&["during"]));
    }

    #[test]
    fn workspaces_come_and_go() {
        let t = tracker();
        settle(&t, "/lanes/a");
        let mut ws = HashMap::new();
        ws.insert(PathBuf::from("/repo"), None);
        ws.insert(PathBuf::from("/lanes/b"), Some("b".to_owned()));
        t.set_workspaces(&ws);
        assert_eq!(t.full_reason(Path::new("/lanes/a")), Some("not watched"));
        assert!(t.full_reason(Path::new("/lanes/b")).is_some());
        assert_eq!(t.workspace_dir(Some("b")), Some(PathBuf::from("/lanes/b")));
        assert!(!t.record(modify(&["/lanes/a/x"]), Instant::now()));
    }

    #[test]
    fn auto_snapshots_wait_for_quiet_but_not_forever() {
        let t = tracker();
        let debounce = Duration::from_millis(100);
        let start = Instant::now();
        t.record(modify(&["/lanes/a/x"]), start);
        assert_eq!(t.next_due(debounce), Some(start + debounce));
        assert_eq!(t.take_ready(debounce, start), Ready::default());
        // Keeps getting events: not quiet, but due after ten periods.
        let mut now = start;
        for _ in 0..9 {
            now += Duration::from_millis(99);
            t.record(modify(&["/lanes/a/x"]), now);
            assert!(t.take_ready(debounce, now).lanes.is_empty());
        }
        now = start + debounce * 10;
        t.record(modify(&["/repo/.git/HEAD"]), now);
        let ready = t.take_ready(debounce, now);
        assert_eq!(ready.lanes, vec![Some("a".to_owned())]);
        assert!(!ready.refs_moved);
        let ready = t.take_ready(debounce, now + debounce);
        assert!(ready.refs_moved);
        assert_eq!(t.next_due(debounce), None);
    }

    #[cfg(unix)]
    #[test]
    fn canonical_paths_map_to_the_recorded_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("link");
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let t = Tracker::new("/repo".into());
        let mut ws = HashMap::new();
        ws.insert(link.clone(), Some("l".to_owned()));
        t.set_workspaces(&ws);
        settle(&t, link.to_str().unwrap());
        let event_path = std::fs::canonicalize(&real).unwrap().join("f.txt");
        t.record(modify(&[event_path.to_str().unwrap()]), Instant::now());
        assert_eq!(take(&t, link.to_str().unwrap()), paths(&["f.txt"]));
    }

    #[test]
    fn sync_waits_for_the_cookie() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().to_owned();
        std::fs::create_dir(ws_dir.join(".jj")).unwrap();
        let t = std::sync::Arc::new(Tracker::new("/repo".into()));
        let mut ws = HashMap::new();
        ws.insert(ws_dir.clone(), None);
        t.set_workspaces(&ws);
        // Play the watcher: report whatever cookie shows up.
        let watcher = {
            let t = t.clone();
            let jj = ws_dir.join(".jj");
            std::thread::spawn(move || {
                for _ in 0..200 {
                    if let Some(entry) = std::fs::read_dir(&jj).unwrap().flatten().next() {
                        t.record(
                            ev(
                                EventKind::Create(CreateKind::File),
                                &[entry.path().to_str().unwrap()],
                            ),
                            Instant::now(),
                        );
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                false
            })
        };
        assert!(t.sync(&ws_dir));
        assert!(watcher.join().unwrap());
        assert_eq!(std::fs::read_dir(ws_dir.join(".jj")).unwrap().count(), 0);
    }
}
