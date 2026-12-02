//! One owner thread per repo.
//!
//! The thread opens the repo, runs every request for it in order (so there is
//! exactly one writer), and watches the main checkout and each lane. When
//! files change, it snapshots the affected workspace after a short quiet
//! period. The engine's futures aren't `Send`, so the thread runs its own
//! single-threaded runtime and talks to the rest of the daemon over channels.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use notify_debouncer_full::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use pons_api::{Request, execute};
use pons_engine::PonsRepo;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::log;

enum Msg {
    Call(Box<Request>, oneshot::Sender<Result<Value, String>>),
    FilesChanged(Vec<PathBuf>),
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

type Watcher = Debouncer<RecommendedWatcher, RecommendedCache>;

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
    let repo = match PonsRepo::open(&root) {
        Ok(repo) => repo,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    let mut watcher = match new_debouncer(debounce, None, move |result: DebounceEventResult| {
        if let Ok(events) = result {
            let paths: Vec<PathBuf> = events
                .into_iter()
                .flat_map(|e| e.event.paths.clone())
                .collect();
            if !paths.is_empty() {
                let _ = tx.send(Msg::FilesChanged(paths));
            }
        }
    }) {
        Ok(watcher) => watcher,
        Err(e) => {
            let _ = ready.send(Err(format!("starting file watcher: {e}")));
            return;
        }
    };
    let mut watched = Watched::new();
    reconcile_watches(&repo, &mut watcher, &mut watched);
    let _ = ready.send(Ok(()));

    runtime.block_on(async {
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Call(request, reply) => {
                    let is_write = request.is_write();
                    let method = serde_json::to_value(&*request)
                        .ok()
                        .and_then(|v| v["method"].as_str().map(str::to_owned));
                    let result = execute(&repo, *request).await;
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
                        reconcile_watches(&repo, &mut watcher, &mut watched);
                    }
                    let _ = reply.send(result);
                }
                Msg::FilesChanged(paths) => {
                    // Plain git moved HEAD or a branch (a commit, pull or
                    // checkout in the main checkout): bring it onto trunk.
                    // Also before snapshotting the main checkout, which would
                    // otherwise adopt the same commits without saying so.
                    let affected = affected_workspaces(&paths, &watched);
                    if paths.iter().any(|p| moves_git_refs(p, &root))
                        || affected.iter().any(Option::is_none)
                    {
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
                    for lane in affected {
                        match repo.snapshot(lane.as_deref()).await {
                            Ok(outcome) if outcome.changed => {
                                log(&format!(
                                    "{}: snapshotted {}",
                                    root.display(),
                                    lane.as_deref().unwrap_or("main checkout")
                                ));
                                crate::events::emit(serde_json::json!({
                                    "type": "snapshot",
                                    "repo": root,
                                    "lane": lane,
                                }));
                            }
                            Ok(_) => {}
                            Err(e) => log(&format!(
                                "{}: snapshot of {} failed: {e}",
                                root.display(),
                                lane.as_deref().unwrap_or("main checkout")
                            )),
                        }
                    }
                }
            }
        }
    });
}

/// Watch the main checkout and every lane that exists, and stop watching
/// lanes that are gone.
fn reconcile_watches(repo: &PonsRepo, watcher: &mut Watcher, watched: &mut Watched) {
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
}

/// Which workspaces the changed paths belong to. Changes inside `.jj` and
/// `.git` are Pons's and git's own bookkeeping and are ignored.
fn affected_workspaces(paths: &[PathBuf], watched: &Watched) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = Vec::new();
    for path in paths {
        if is_bookkeeping(path) {
            continue;
        }
        // The most specific workspace wins, in case a lane lives inside the repo.
        let owner = watched
            .iter()
            .filter(|(dir, _)| path.starts_with(dir))
            .max_by_key(|(dir, _)| dir.components().count())
            .map(|(_, lane)| lane.clone());
        if let Some(lane) = owner
            && !out.contains(&lane)
        {
            out.push(lane);
        }
    }
    out
}

/// Whether a change under the repo's `.git` moved HEAD or a ref.
fn moves_git_refs(path: &Path, root: &Path) -> bool {
    match path.strip_prefix(root.join(".git")) {
        Ok(rel) => {
            rel == Path::new("HEAD") || rel == Path::new("packed-refs") || rel.starts_with("refs")
        }
        Err(_) => false,
    }
}

fn is_bookkeeping(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(name) => name == ".jj" || name == ".git" || name == ".pons",
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_git_ref_moves() {
        let root = Path::new("/repo");
        assert!(moves_git_refs(Path::new("/repo/.git/HEAD"), root));
        assert!(moves_git_refs(
            Path::new("/repo/.git/refs/heads/main"),
            root
        ));
        assert!(!moves_git_refs(
            Path::new("/repo/.git/objects/ab/cdef"),
            root
        ));
        assert!(!moves_git_refs(Path::new("/repo/src/HEAD"), root));
    }

    #[test]
    fn maps_changes_to_workspaces() {
        let mut watched = Watched::new();
        watched.insert("/repo".into(), None);
        watched.insert("/lanes/a".into(), Some("a".into()));
        watched.insert("/repo/inner-lane".into(), Some("inner".into()));
        let paths: Vec<PathBuf> = [
            "/lanes/a/src/main.rs",
            "/lanes/a/.jj/working_copy/tree_state",
            "/repo/.git/index",
            "/repo/README.md",
            "/repo/inner-lane/x.txt",
            "/elsewhere/file",
            "/lanes/a/other.rs",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let affected = affected_workspaces(&paths, &watched);
        assert_eq!(affected, vec![Some("a".into()), None, Some("inner".into())]);
    }
}
