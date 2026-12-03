//! One owner thread per repo.
//!
//! The thread opens the repo, runs every request for it in order (so there is
//! exactly one writer), and watches the main checkout and each lane. When
//! files change, it snapshots the affected workspace after a short quiet
//! period. The engine's futures aren't `Send`, so the thread runs its own
//! single-threaded runtime and talks to the rest of the daemon over channels.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use notify_debouncer_full::notify::{self, RecommendedWatcher, RecursiveMode, Watcher as _};
use pons_api::{Request, execute};
use pons_engine::PonsRepo;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::log;
use crate::watch::{FULL_SCAN_EVERY, Tracker};

enum Msg {
    Call(Box<Request>, oneshot::Sender<Result<Value, String>>),
    /// The watcher recorded changes; an auto-snapshot may be due.
    Wake,
}

#[derive(Clone)]
pub struct RepoHandle {
    tx: mpsc::UnboundedSender<Msg>,
}

impl RepoHandle {
    /// Open the repo on a new owner thread. Returns once it's open (or failed to open).
    pub fn start(root: PathBuf, debounce: Duration) -> Result<Self, String> {
        let (tx, rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let actor_tx = tx.clone();
        std::thread::Builder::new()
            .name("pons-repo".into())
            .spawn(move || run(root, debounce, actor_tx, rx, ready_tx))
            .map_err(|e| format!("starting repo thread: {e}"))?;
        ready_rx
            .recv()
            .map_err(|_| "repo thread exited during startup".to_owned())??;
        Ok(Self { tx })
    }

    pub fn is_alive(&self) -> bool {
        !self.tx.is_closed()
    }

    pub async fn call(&self, request: Request) -> Result<Value, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Msg::Call(Box::new(request), reply_tx))
            .map_err(|_| "repo thread has stopped".to_owned())?;
        reply_rx
            .await
            .map_err(|_| "repo thread dropped the request".to_owned())?
    }
}

/// Watched workspace directories, mapped to their lane (None = main checkout).
type Watched = HashMap<PathBuf, Option<String>>;

fn run(
    root: PathBuf,
    debounce: Duration,
    tx: mpsc::UnboundedSender<Msg>,
    mut rx: mpsc::UnboundedReceiver<Msg>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let _ = ready.send(Err(format!("starting runtime: {e}")));
            return;
        }
    };
    let mut repo = match PonsRepo::open(&root) {
        Ok(repo) => repo,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    // The watcher records every changed path as it arrives (no debounce),
    // so snapshots can look at just those; see `watch`.
    let tracker = Arc::new(Tracker::new(root.clone()));
    repo.set_fsmonitor(tracker.clone());
    let handler_tracker = tracker.clone();
    // At most one Wake in flight, however busy the disk is.
    let wake_sent = Arc::new(AtomicBool::new(false));
    let handler_wake_sent = wake_sent.clone();
    let mut watcher = match notify::recommended_watcher(move |event| {
        if handler_tracker.record(event, Instant::now())
            && !handler_wake_sent.swap(true, Ordering::AcqRel)
        {
            let _ = tx.send(Msg::Wake);
        }
    }) {
        Ok(watcher) => watcher,
        Err(e) => {
            let _ = ready.send(Err(format!("starting file watcher: {e}")));
            return;
        }
    };
    let mut watched = Watched::new();
    reconcile_watches(&repo, &mut watcher, &mut watched, &tracker);
    let _ = ready.send(Ok(()));

    runtime.block_on(async {
        let mut full_scans = tokio::time::interval_at(
            tokio::time::Instant::now() + FULL_SCAN_EVERY,
            FULL_SCAN_EVERY,
        );
        full_scans.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let due = tracker.next_due(debounce);
            let sleep = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            };
            let msg = tokio::select! {
                msg = rx.recv() => match msg {
                    Some(msg) => msg,
                    None => break,
                },
                _ = sleep => {
                    auto_snapshot(&repo, &root, &tracker, debounce).await;
                    continue;
                }
                _ = full_scans.tick() => {
                    tracker.schedule_full_scans(Instant::now());
                    continue;
                }
            };
            match msg {
                Msg::Call(request, reply) => {
                    let is_write = request.is_write();
                    let method = serde_json::to_value(&*request)
                        .ok()
                        .and_then(|v| v["method"].as_str().map(str::to_owned));
                    // Recorded check results go out as a `check` event with
                    // where they ran: the hook for GitHub check runs (#135).
                    let check_run = match &*request {
                        Request::CheckRecord {
                            plan,
                            results,
                            device,
                        } => Some(pons_api::devices::CheckRun::new(
                            plan,
                            results,
                            device.clone(),
                        )),
                        _ => None,
                    };
                    let result = execute(&repo, *request).await;
                    if let (Some(run), Ok(_)) = (check_run, &result) {
                        crate::events::emit(serde_json::json!({
                            "type": "check",
                            "repo": root,
                            "run": run,
                        }));
                    }
                    if is_write {
                        crate::events::emit(serde_json::json!({
                            "type": "request",
                            "repo": root,
                            "method": method,
                            "ok": result.is_ok(),
                        }));
                    }
                    // Watch new lanes before replying: a caller may write into
                    // a lane as soon as it hears back, and inotify (Linux)
                    // doesn't report events from before a watch exists.
                    if is_write {
                        reconcile_watches(&repo, &mut watcher, &mut watched, &tracker);
                    }
                    let _ = reply.send(result);
                }
                // The loop recomputes when the next auto-snapshot is due.
                Msg::Wake => wake_sent.store(false, Ordering::Release),
            }
        }
    });
}

/// Snapshot the workspaces whose changes have settled.
async fn auto_snapshot(
    repo: &PonsRepo,
    root: &std::path::Path,
    tracker: &Tracker,
    debounce: Duration,
) {
    let ready = tracker.take_ready(debounce, Instant::now());
    // Plain git moved HEAD or a branch (a commit, pull or checkout in the
    // main checkout): bring it onto trunk. Also before snapshotting the main
    // checkout, which would otherwise adopt the same commits without saying
    // so.
    if ready.refs_moved || ready.lanes.iter().any(Option::is_none) {
        match repo.adopt().await {
            Ok(a) if !a.adopted.is_empty() => log(&format!(
                "{}: adopted {} git commit(s) onto trunk",
                root.display(),
                a.adopted.len()
            )),
            Ok(a) => {
                if let Some(pending) = a.pending {
                    log(&format!(
                        "{}: not adopting git commits: {pending}",
                        root.display()
                    ));
                }
            }
            Err(e) => log(&format!(
                "{}: adopting git commits failed: {e}",
                root.display()
            )),
        }
    }
    for lane in ready.lanes {
        let name = lane.as_deref().unwrap_or("main checkout");
        let full_reason = tracker
            .workspace_dir(lane.as_deref())
            .and_then(|dir| tracker.full_reason(&dir));
        let started = Instant::now();
        match repo.snapshot(lane.as_deref()).await {
            Ok(outcome) if outcome.changed => {
                let how = match (outcome.watched_paths, full_reason) {
                    (Some(n), _) => format!("{n} watched path(s)"),
                    (None, Some(reason)) => format!("full scan: {reason}"),
                    (None, None) => "full scan".to_owned(),
                };
                log(&format!(
                    "{}: snapshotted {name} ({how}, {} ms)",
                    root.display(),
                    started.elapsed().as_millis()
                ));
                crate::events::emit(serde_json::json!({
                    "type": "snapshot",
                    "repo": root,
                    "lane": lane,
                }));
            }
            Ok(_) => {}
            Err(e) => log(&format!(
                "{}: snapshot of {name} failed: {e}",
                root.display()
            )),
        }
    }
}

/// Watch the main checkout and every lane that exists, and stop watching
/// lanes that are gone.
fn reconcile_watches(
    repo: &PonsRepo,
    watcher: &mut RecommendedWatcher,
    watched: &mut Watched,
    tracker: &Tracker,
) {
    let mut desired = Watched::new();
    desired.insert(repo.root().to_owned(), None);
    match repo.lane_records() {
        Ok(lanes) => {
            for lane in lanes {
                let path = PathBuf::from(&lane.path);
                if path.is_dir() {
                    desired.insert(path, Some(lane.name));
                }
            }
        }
        Err(e) => log(&format!("listing lanes: {e}")),
    }
    // Track before watching, so no event from a new watch goes unrecorded.
    tracker.set_workspaces(&desired);
    let gone: Vec<PathBuf> = watched
        .keys()
        .filter(|p| !desired.contains_key(*p))
        .cloned()
        .collect();
    for path in gone {
        let _ = watcher.unwatch(&path);
        watched.remove(&path);
    }
    for (path, lane) in desired {
        if watched.contains_key(&path) {
            continue;
        }
        match watcher.watch(&path, RecursiveMode::Recursive) {
            Ok(()) => {
                watched.insert(path, lane);
            }
            Err(e) => log(&format!("watching {}: {e}", path.display())),
        }
    }
    tracker.set_workspaces(watched);
}
