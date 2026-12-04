//! GitHub App events (#135): the webhook receiver on the remote listener
//! (`POST /v1/github/webhook`) and, when deliveries aren't arriving, an
//! issue-sync poll.
//!
//! A delivery is checked in this order: an app is set up, the body's
//! `X-Hub-Signature-256` matches the webhook secret, then
//! `pons_core::github_app::classify_event` decides, comparing the sender's
//! numeric id with the owner stored at setup (and the allowlist). Issue
//! events only ever sync issues (data); a check re-run, which runs code, is
//! honored only for a trusted sender on one of Pons's own check runs, and
//! only re-tests the local lane when its tree is exactly the commit's, so a
//! commit someone else pushed never runs here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hyper::StatusCode;
use hyper::body::Bytes;
use hyper::header::HeaderMap;
use pons_core::accounts::remote_repo;
use pons_core::github_app::{self, CheckReport, EventAction};
use serde_json::{Value, json};

use crate::log;

/// Webhook-triggered syncs of one repo are at least this far apart; one
/// more runs after the gap if events kept coming (so a burst of comments,
/// anyone's, costs one sync).
const SYNC_GAP: Duration = Duration::from_secs(30);
/// While a verified delivery arrived this recently, don't poll.
const WEBHOOK_FRESH: Duration = Duration::from_secs(30 * 60);

/// Handle one delivery. Returns the status and a small JSON body.
pub async fn webhook(headers: &HeaderMap, body: Bytes) -> (StatusCode, Value) {
    let app = match github_app::load() {
        Ok(Some(app)) => app,
        Ok(None) => return (StatusCode::NOT_FOUND, json!({"error": "no GitHub App"})),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, json!({"error": e})),
    };
    let secret = match github_app::webhook_secret() {
        Ok(Some(s)) => s,
        Ok(None) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "the GitHub App has no webhook secret"}),
            );
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, json!({"error": e})),
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if !github_app::verify_signature(&secret, &body, header("x-hub-signature-256")) {
        log("github: refused a webhook delivery with a bad signature");
        return (StatusCode::UNAUTHORIZED, json!({"error": "bad signature"}));
    }
    let event = header("x-github-event").unwrap_or_default().to_owned();
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                json!({"error": format!("bad JSON: {e}")}),
            );
        }
    };
    let action = github_app::classify_event(&app, &event, &payload);
    github_app::record_webhook(&event, &action);
    match &action {
        EventAction::IssueSync { repo } => {
            for root in roots_for(&app.host, repo) {
                schedule_sync(root);
            }
        }
        EventAction::RerunCheck {
            repo,
            lane,
            head_sha,
            ..
        } => match roots_for(&app.host, repo).into_iter().next() {
            Some(root) => {
                let (lane, sha) = (lane.clone(), head_sha.clone());
                tokio::spawn(async move { rerun(root, lane, sha).await });
            }
            None => log(&format!(
                "github: re-run for {repo}, which isn't registered here"
            )),
        },
        EventAction::Ignore { .. } => {}
    }
    (
        StatusCode::ACCEPTED,
        json!({ "event": event, "result": action }),
    )
}

/// Registered repos whose remote is `full_name` on `host`.
fn roots_for(host: &str, full_name: &str) -> Vec<PathBuf> {
    pons_api::registered_repos()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            pons_engine::git_remote(Path::new(&entry.path))
                .and_then(|(_, url)| remote_repo(&url))
                .is_some_and(|(h, owner, name)| {
                    h == host && format!("{owner}/{name}").eq_ignore_ascii_case(full_name)
                })
        })
        .map(|entry| PathBuf::from(entry.path))
        .collect()
}

#[derive(Default)]
struct SyncState {
    last: Option<Instant>,
    running: bool,
    again: bool,
}

fn syncs() -> &'static Mutex<HashMap<PathBuf, SyncState>> {
    static SYNCS: std::sync::OnceLock<Mutex<HashMap<PathBuf, SyncState>>> =
        std::sync::OnceLock::new();
    SYNCS.get_or_init(Default::default)
}

/// Sync `root`'s issues soon: now if none ran in the last [`SYNC_GAP`],
/// else once after it. Never two at a time.
fn schedule_sync(root: PathBuf) {
    let wait = {
        let mut map = syncs().lock().expect("sync state poisoned");
        let s = map.entry(root.clone()).or_default();
        if s.running {
            s.again = true;
            return;
        }
        s.running = true;
        s.last
            .map(|t| SYNC_GAP.saturating_sub(t.elapsed()))
            .unwrap_or_default()
    };
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        loop {
            let outcome = pons_api::issue_sync(&root).await;
            if let Err(e) = &outcome {
                log(&format!(
                    "github: issue sync of {} failed: {e}",
                    root.display()
                ));
            }
            let again = {
                let mut map = syncs().lock().expect("sync state poisoned");
                let s = map.entry(root.clone()).or_default();
                s.last = Some(Instant::now());
                let again = s.again;
                s.again = false;
                s.running = again;
                again
            };
            if !again {
                break;
            }
            tokio::time::sleep(SYNC_GAP).await;
        }
    });
}

/// Re-test `lane` and post the results on `sha`, but only when the lane's
/// current change has exactly `sha`'s tree: Pons runs its own lane, never
/// code fetched from GitHub.
async fn rerun(root: PathBuf, lane: String, sha: String) {
    let view: Result<pons_engine::LaneView, String> =
        pons_api::dispatch(&root, pons_api::Request::Status { lane: lane.clone() })
            .await
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()));
    let tree = |commit: &str| {
        std::process::Command::new("git")
            .args(["rev-parse", "--verify", &format!("{commit}^{{tree}}")])
            .current_dir(&root)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let view = match view {
        Ok(v) => v,
        Err(e) => {
            log(&format!("github: not re-running {lane}: {e}"));
            return;
        }
    };
    match (tree(&view.commit_id), tree(&sha)) {
        (Some(a), Some(b)) if a == b => {}
        _ => {
            log(&format!(
                "github: not re-running {lane}: its change isn't the commit {sha} (run `pons test {lane}` locally)"
            ));
            return;
        }
    }
    let outcome = match pons_api::test(&root, &lane).await {
        Ok(o) => o,
        Err(e) => {
            log(&format!("github: re-running checks of {lane} failed: {e}"));
            return;
        }
    };
    let device = github_app::local_device_name();
    let reports: Vec<CheckReport> = outcome
        .results
        .iter()
        .map(|r| CheckReport::from_result(r, device.clone()))
        .collect();
    let Some((_, url)) = pons_engine::git_remote(&root) else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || {
        github_app::post_reports(pons_core::accounts::http(), &url, &sha, &reports)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    github_app::record_check_post(&root, &outcome.commit_id, result);
}

/// Poll issues for covered repos while webhooks aren't arriving. Does
/// nothing (and costs nothing) until a GitHub App is set up.
pub async fn poll() {
    let mut last_poll: Option<Instant> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let Ok(Some(app)) = github_app::load() else {
            continue;
        };
        if github_app::webhooks_recent(WEBHOOK_FRESH) {
            continue;
        }
        if last_poll.is_some_and(|t| t.elapsed() < app.poll_interval()) {
            continue;
        }
        last_poll = Some(Instant::now());
        let roots: Vec<PathBuf> = tokio::task::spawn_blocking(move || {
            pons_api::registered_repos()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|entry| {
                    let (_, url) = pons_engine::git_remote(Path::new(&entry.path))?;
                    github_app::covers_remote(pons_core::accounts::http(), &url)?;
                    Some(PathBuf::from(entry.path))
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        let (mut ok, mut failed) = (0, Vec::new());
        for root in &roots {
            match pons_api::issue_sync(root).await {
                Ok(_) => ok += 1,
                Err(e) => failed.push(format!(
                    "{}: {e}",
                    root.file_name().unwrap_or_default().to_string_lossy()
                )),
            }
        }
        let detail = if failed.is_empty() {
            format!("synced issues of {ok} repo(s)")
        } else {
            format!("synced {ok}, failed: {}", failed.join("; "))
        };
        github_app::record_poll(failed.is_empty(), detail);
    }
}
