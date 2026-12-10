//! Notifications (see `pons_core::notify` for the model): gathering repo
//! snapshots, watching registered repos for changes, and the settings
//! behind `pons notify` and its MCP tools.
//!
//! Pons has no push channel for "an agent finished" (agents are separate
//! processes; checks and queue runs happen in callers' processes), so
//! notifications are derived by polling: [`NotifyWatcher::poll`] snapshots
//! each registered repo and compares it with the previous snapshot. The app
//! and `ponsd` (for `/v1/events`) both run one.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use pons_core::notify::{
    self, AgentState, KindSetting, LandingState, LaneState, Notification, NotifyKind, OverlapState,
    QueueFailure, RepoSnapshot,
};
use serde::Serialize;
use serde_json::Value;

use crate::chat::{now_ms, waiting::Expiring};
use crate::{Request, agent_list, dispatch};

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// One repo's state as far as notifications care. Each open lane with
/// changes is reviewed (checks, blockers, protected paths).
pub async fn snapshot(repo: &Path) -> Result<RepoSnapshot, String> {
    let lanes = dispatch(repo, Request::Lanes).await?;
    let mut lane_states = Vec::new();
    for lane in lanes.as_array().into_iter().flatten() {
        if lane["status"] != "open" {
            continue;
        }
        let name = text(&lane["name"]);
        let has_changes = lane["files"].as_array().is_some_and(|f| !f.is_empty());
        let mut state = LaneState {
            lane: name.clone(),
            intent: text(&lane["intent"]),
            commit_id: text(&lane["commit_id"]),
            has_changes,
            ..Default::default()
        };
        if has_changes {
            // A lane removed between the two requests just drops out.
            let Ok(review) = dispatch(repo, Request::Review { lane: name }).await else {
                continue;
            };
            state.ready = review["ready"].as_bool().unwrap_or(false);
            state.configured_checks = strings(&review["configured_checks"]);
            for check in review["checks"].as_array().into_iter().flatten() {
                let check_name = text(&check["name"]);
                match check["status"].as_str() {
                    Some("pass") => state.passed_checks.push(check_name),
                    Some(_) => state.failed_checks.push(check_name),
                    None => {}
                }
            }
            if review["approval"].is_null() {
                state.awaiting_approval = strings(&review["protected_files"]);
            }
            let overlaps: Vec<pons_engine::LaneOverlap> =
                serde_json::from_value(review["overlaps"].clone()).unwrap_or_default();
            state.overlaps = overlaps
                .iter()
                .map(|o| OverlapState {
                    lane: o.other(&state.lane).to_owned(),
                    files: o.describe_files(),
                })
                .collect();
        }
        lane_states.push(state);
    }

    let queue = dispatch(repo, Request::QueueList).await?;
    let queue_failures = queue
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["status"] == "failed")
        .map(|e| QueueFailure {
            lane: text(&e["lane"]),
            reason: e["reason"].as_str().map(str::to_owned),
            updated_at: e["updated_at"].as_i64().unwrap_or(0),
        })
        .collect();

    let log = dispatch(repo, Request::Log { limit: 10 }).await?;
    let landings = log
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| LandingState {
            change_id: text(&l["change_id"]),
            lane: text(&l["lane"]),
            intent: text(&l["intent"]),
        })
        .collect();

    // Runs that just moved to history count too: a queued step (#80) that
    // starts right after one finishes moves it there before a poll sees it.
    let root_s = pons_engine::find_root(repo)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo.to_string_lossy().into_owned());
    let agents = agent_list(Some(repo))
        .unwrap_or_default()
        .into_iter()
        .chain(crate::agents::recent_history(repo, 600))
        .map(|a| {
            let queued = crate::agent_queue::queued_count(&root_s, &a.lane);
            AgentState {
                id: a.id,
                lane: a.lane,
                agent: a.agent,
                kind: a.kind,
                running: a.running,
                exit_code: a.exit_code,
                cost_usd: a.usage.and_then(|u| u.cost_usd),
                duration_ms: a.duration_ms,
                role: a.role,
                queued,
                continue_on_failure: a.continue_on_failure,
            }
        })
        .collect();

    let root = repo.display().to_string();
    let name = repo_display_name(repo);
    let tasks = crate::tasks::states(repo).await;
    Ok(RepoSnapshot {
        repo: root,
        name,
        lanes: lane_states,
        agents,
        queue_failures,
        landings,
        tasks,
    })
}

/// A repo's display name: the registry's name, else the folder name.
pub(crate) fn repo_display_name(repo: &Path) -> String {
    let root = repo.display().to_string();
    pons_core::registry::list()
        .ok()
        .and_then(|repos| repos.into_iter().find(|r| r.path == root))
        .map(|r| r.name)
        .unwrap_or_else(|| {
            repo.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(root)
        })
}

/// Watches every registered repo and reports what changed between polls.
#[derive(Default)]
pub struct NotifyWatcher {
    prev: HashMap<String, RepoSnapshot>,
    /// Red-trunk alerts already seen (`pons_core::trunk`); `None` until the
    /// first poll, which only records.
    seen_alerts: Option<BTreeSet<String>>,
    /// Approvals already warned about (L119) and when they expire; `None`
    /// until the first poll, which only records.
    warned: Option<HashMap<(String, u64, i64), i64>>,
    /// The disk guard's notifications already seen; `None` until the first
    /// poll, which only records.
    seen_disk: Option<BTreeSet<String>>,
}

impl NotifyWatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot each registered repo and return what changed since the last
    /// poll, filtered by the settings. A repo's first poll only records its
    /// state, so starting a watcher never replays old events. Repos that
    /// can't be read are skipped this time.
    pub async fn poll(&mut self) -> Vec<Notification> {
        let out = self.poll_all().await;
        match notify::read_settings() {
            Ok(settings) => settings.filter(out),
            Err(_) => out,
        }
    }

    /// [`poll`](Self::poll) without the `pons notify` filter (the main chat
    /// has its own switches, see `chat::events`).
    pub async fn poll_all(&mut self) -> Vec<Notification> {
        let repos = pons_core::registry::list().unwrap_or_default();
        let local: BTreeSet<String> = repos.iter().map(|r| r.path.clone()).collect();
        let mut out = Vec::new();
        let mut seen = HashMap::new();
        for entry in repos {
            let Ok(next) = snapshot(Path::new(&entry.path)).await else {
                if let Some(prev) = self.prev.remove(&entry.path) {
                    seen.insert(entry.path.clone(), prev);
                }
                continue;
            };
            if let Some(prev) = self.prev.get(&entry.path) {
                out.extend(notify::derive(prev, &next));
            }
            seen.insert(entry.path.clone(), next);
        }
        self.prev = seen;
        out.extend(self.new_alerts(&local));
        out.extend(self.new_disk_events(crate::disk_guard::events()));
        let now = now_ms();
        out.extend(self.new_warnings(now, crate::chat::waiting::expiring(now)));
        out
    }

    /// Approvals about to expire unanswered (L119), each told about once.
    fn new_warnings(&mut self, now: i64, due: Vec<Expiring>) -> Vec<Notification> {
        let first = self.warned.is_none();
        let warned = self.warned.get_or_insert_default();
        warned.retain(|_, expires_at| *expires_at > now);
        due.into_iter()
            .filter(|d| warned.insert(d.key.clone(), d.expires_at).is_none() && !first)
            .map(|d| d.notification)
            .collect()
    }

    /// Red-trunk alerts (#166) that reached the inbox since the last poll:
    /// raised here by `pons_api::trunk_check`, or sent by a paired device.
    fn new_alerts(&mut self, local: &BTreeSet<String>) -> Vec<Notification> {
        let alerts = pons_core::trunk::alerts();
        let ids: BTreeSet<String> = alerts.iter().map(|a| a.id.clone()).collect();
        let Some(seen) = self.seen_alerts.replace(ids) else {
            return Vec::new();
        };
        alerts
            .into_iter()
            .filter(|a| !seen.contains(&a.id))
            .map(|a| a.notification(a.from.is_none() && local.contains(&a.repo)))
            .collect()
    }

    /// The disk guard's notifications that reached its inbox since the
    /// last poll.
    fn new_disk_events(&mut self, events: Vec<crate::disk_guard::GuardEvent>) -> Vec<Notification> {
        let ids: BTreeSet<String> = events.iter().map(|e| e.id.clone()).collect();
        let Some(seen) = self.seen_disk.replace(ids) else {
            return Vec::new();
        };
        crate::disk_guard::new_notifications(&events, &seen)
    }

    /// Forget every snapshot (the next poll only records).
    pub fn reset(&mut self) {
        self.prev.clear();
        self.seen_alerts = None;
        self.warned = None;
        self.seen_disk = None;
    }
}

/// `pons notify list`: every kind with its switch.
pub fn notify_list() -> Result<Vec<KindSetting>, String> {
    Ok(notify::read_settings()?.list())
}

/// `pons notify set <kind> on|off`: the new list.
pub fn notify_set(kind: &str, on: bool) -> Result<Vec<KindSetting>, String> {
    let kind: NotifyKind = kind.parse().map_err(|e: pons_core::ParseError| e.0)?;
    Ok(notify::set_enabled(kind, on)?.list())
}

/// Result of [`notify_test`].
#[derive(Debug, Clone, Serialize)]
pub struct NotifyTest {
    pub notification: Notification,
    /// Whether this kind is switched on (a test is shown either way).
    pub enabled: bool,
    /// Whether it was handed to the OS.
    pub shown: bool,
    /// How it was shown, or why it wasn't.
    pub detail: String,
}

/// `pons notify test [kind]`: show a sample notification through the OS
/// (`osascript` on macOS, `notify-send` elsewhere). `dry_run` only builds it.
pub fn notify_test(kind: Option<&str>, dry_run: bool) -> Result<NotifyTest, String> {
    let kind: NotifyKind = match kind {
        Some(k) => k.parse().map_err(|e: pons_core::ParseError| e.0)?,
        None => NotifyKind::AgentFinished,
    };
    let enabled = notify::read_settings()?.enabled(kind);
    let notification = notify::sample(kind);
    let (shown, detail) = if dry_run {
        (false, "dry run: not shown".to_owned())
    } else {
        match show_os(&notification) {
            Ok(how) => (true, how),
            Err(e) => (false, e),
        }
    };
    Ok(NotifyTest {
        notification,
        enabled,
        shown,
        detail,
    })
}

/// Hand a notification to the OS from a command-line process. The app shows
/// its own through Tauri, which also brings it to the front on click.
pub fn show_os(n: &Notification) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        fn quote(s: &str) -> String {
            format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
        }
        let script = format!(
            "display notification {} with title {}",
            quote(&n.body),
            quote(&n.title)
        );
        let status = std::process::Command::new("osascript")
            .args(["-e", &script])
            .status()
            .map_err(|e| format!("running osascript: {e}"))?;
        if status.success() {
            Ok("shown with osascript".into())
        } else {
            Err(format!("osascript failed ({status})"))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let status = std::process::Command::new("notify-send")
            .args(["--app-name=Pons", &n.title, &n.body])
            .status()
            .map_err(|e| format!("running notify-send: {e}"))?;
        if status.success() {
            Ok("shown with notify-send".into())
        } else {
            Err(format!("notify-send failed ({status})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn due(id: u64) -> Expiring {
        Expiring {
            key: ("/r".into(), id, 0),
            expires_at: 1000,
            notification: notify::sample(NotifyKind::ChatApproval),
        }
    }

    /// Once per approval; a watcher that just started doesn't know whether
    /// it was told already, so it says nothing.
    #[test]
    fn an_expiring_approval_is_told_once() {
        let mut w = NotifyWatcher::new();
        assert!(w.new_warnings(1, vec![due(1)]).is_empty(), "only records");
        assert!(w.new_warnings(2, vec![due(1)]).is_empty());
        assert_eq!(w.new_warnings(3, vec![due(1), due(2)]).len(), 1);
        // Out of sight for a poll (its chat couldn't be read), not new.
        assert!(w.new_warnings(4, vec![]).is_empty());
        assert!(w.new_warnings(5, vec![due(1), due(2)]).is_empty());
    }
}
