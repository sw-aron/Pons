//! Desktop notifications (agent finished, checks failed, lane ready,
//! approval needed, landed, queue failed, trunk red, a chat's approval about
//! to expire).
//!
//! A background task runs `pons_api::NotifyWatcher` every few seconds (Pons
//! has no push channel: agents, checks and queue runs live in other
//! processes) and shows what it finds through the OS, filtered by the
//! `pons notify` settings. Clicking one brings the window to the front and
//! opens its lane (`pons://open-lane`). Changes the person just made in the
//! app (a land, a test, an approval) aren't announced back to them.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use pons_core::notify::{Notification, NotifyKind};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_notification::NotificationExt;

/// How often the watcher looks at every registered repo.
const POLL: Duration = Duration::from_secs(8);
/// Changes within this long of an action taken in the app aren't announced.
const QUIET_AFTER_ACTION: Duration = Duration::from_secs(30);

/// (repo, lane) → when the app last acted on it. `lane: None` covers the repo.
type Acted = Mutex<HashMap<(String, Option<String>), Instant>>;

fn acted() -> &'static Acted {
    static ACTED: OnceLock<Acted> = OnceLock::new();
    ACTED.get_or_init(Default::default)
}

/// Record that the person acted on a lane (or a whole repo) in the app.
/// Called when a write command starts and again when it ends, so the quiet
/// period covers long commands' results too.
pub fn record_action(repo: &str, lane: Option<&str>) {
    let mut map = acted().lock().expect("acted poisoned");
    map.retain(|_, at| at.elapsed() < QUIET_AFTER_ACTION);
    map.insert((repo.to_owned(), lane.map(str::to_owned)), Instant::now());
}

/// Like [`record_action`], with the lane read from a pons-api request's
/// params (`{"method": ..., "params": {"lane": ...}}`), if it has one.
pub fn record_request(repo: &str, request: &pons_api::Request) {
    if !request.is_write() {
        return;
    }
    let value = serde_json::to_value(request).unwrap_or_default();
    record_action(repo, value["params"]["lane"].as_str());
}

fn quiet(n: &Notification) -> bool {
    // An approval about to expire (L119) isn't anyone's doing.
    if n.kind == NotifyKind::ChatApproval {
        return false;
    }
    let map = acted().lock().expect("acted poisoned");
    let recent = |key: &(String, Option<String>)| {
        map.get(key)
            .is_some_and(|at| at.elapsed() < QUIET_AFTER_ACTION)
    };
    recent(&(n.repo.clone(), None)) || recent(&(n.repo.clone(), n.lane.clone()))
}

/// Where a click on a notification goes.
#[derive(Clone, Debug, Serialize)]
pub struct Target {
    pub repo: String,
    pub lane: Option<String>,
    /// The repo tab to open when it isn't about a lane (default: the
    /// chat). A red trunk (#166) opens Activity, where the revert is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<&'static str>,
}

fn targets() -> &'static Mutex<HashMap<i32, Target>> {
    static TARGETS: OnceLock<Mutex<HashMap<i32, Target>>> = OnceLock::new();
    TARGETS.get_or_init(Default::default)
}

fn next_id() -> i32 {
    use std::sync::atomic::{AtomicI32, Ordering};
    static NEXT: AtomicI32 = AtomicI32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Show one notification through the OS and remember where a click goes.
pub fn show<R: Runtime>(app: &AppHandle<R>, n: &Notification) -> Result<(), String> {
    let id = next_id();
    {
        let mut map = targets().lock().expect("targets poisoned");
        if map.len() > 200 {
            map.clear();
        }
        map.insert(
            id,
            // The general chat has every project's approvals (L119).
            if n.kind == NotifyKind::ChatApproval && !n.repo.is_empty() {
                Target {
                    repo: pons_api::chat::general::GENERAL_ID.into(),
                    lane: None,
                    tab: None,
                }
            } else {
                Target {
                    repo: n.repo.clone(),
                    lane: n.lane.clone(),
                    tab: (n.kind == NotifyKind::TrunkRed).then_some("activity"),
                }
            },
        );
    }
    let title = if n.repo_name.is_empty() {
        n.title.clone()
    } else {
        format!("{} · {}", n.title, n.repo_name)
    };
    app.notification()
        .builder()
        .id(id)
        .title(title)
        .body(&n.body)
        .show()
        .map_err(|e| e.to_string())
}

/// Bring the window forward and tell the UI to open the target.
fn open<R: Runtime>(app: &AppHandle<R>, target: Target) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
    if !target.repo.is_empty() {
        let _ = app.emit("pons://open-lane", target);
    }
}

/// Start the click handler and the watcher. Call once from `setup`.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let _ = app.notification().on_action(move |action| {
        if action.action_id() != "tap" {
            return;
        }
        let target = action
            .notification()
            .and_then(|n| targets().lock().ok()?.get(&n.id()).cloned());
        match target {
            Some(target) => open(&handle, target),
            None => open(
                &handle,
                Target {
                    repo: String::new(),
                    lane: None,
                    tab: None,
                },
            ),
        }
    });

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut watcher = pons_api::NotifyWatcher::new();
        loop {
            for n in watcher.poll().await {
                if quiet(&n) {
                    continue;
                }
                if let Err(e) = show(&handle, &n) {
                    eprintln!("pons: notification failed: {e}");
                }
            }
            tokio::time::sleep(POLL).await;
        }
    });
}

/// Every kind with its switch (`pons notify list`).
#[tauri::command]
pub fn notify_list() -> Result<serde_json::Value, String> {
    serde_json::to_value(pons_api::notify_list()?).map_err(|e| e.to_string())
}

/// Switch a kind on or off (`pons notify set`). Turning one on asks the OS
/// for permission first, where the OS needs asking.
#[tauri::command]
pub fn notify_set<R: Runtime>(
    app: AppHandle<R>,
    kind: String,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    if enabled {
        let _ = app.notification().request_permission();
    }
    serde_json::to_value(pons_api::notify_set(&kind, enabled)?).map_err(|e| e.to_string())
}

/// Show a sample notification of a kind through the app.
#[tauri::command]
pub fn notify_test<R: Runtime>(app: AppHandle<R>, kind: Option<String>) -> Result<(), String> {
    let _ = app.notification().request_permission();
    let test = pons_api::notify_test(kind.as_deref(), true)?;
    show(&app, &test.notification)
}
