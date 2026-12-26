//! Notifications (see `pons_core::notify` for the model): gathering repo
//! snapshots, watching registered repos for changes, and the settings
//! behind `pons notify` and its MCP tools.
//!
//! Pons has no push channel for "an agent finished" (agents are separate
//! processes; checks and queue runs happen in callers' processes), so
//! notifications are derived by polling: [`NotifyWatcher::poll`] snapshots
//! each registered repo and compares it with the previous snapshot. The app
//! and `ponsd` (for `/v1/events`) both run one. The daemon delivers agent
//! completions through [`AgentNotifyWatcher`] independently, so full repository
//! snapshots cannot hold up their delivery.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use pons_core::notify::{
    self, AgentState, KindSetting, LandingState, LaneState, Notification, NotifyKind, OverlapState,
    QueueFailure, RepoSnapshot,
};
use serde::Serialize;
use serde_json::Value;

use crate::chat::{now_ms, waiting::Expiring};
use crate::{Request, dispatch};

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

    let agents = agent_states(repo);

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

/// Agent completion reads must not wait for snapshots, reviews, queue advancement
/// or progress transcript rendering. The wrapper's exit file is authoritative.
fn agent_states(repo: &Path) -> Vec<AgentState> {
    // Runs that just moved to history count too: a queued step (#80) that
    // starts right after one finishes moves it there before a poll sees it.
    let current = crate::agents::agent_list_facts(Some(repo)).unwrap_or_default();
    let recent = crate::agents::recent_history(repo, 600);
    agent_states_of(&root_string(repo), current.iter().chain(&recent))
}

fn root_string(repo: &Path) -> String {
    pons_engine::find_root(repo)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo.to_string_lossy().into_owned())
}

/// `root`'s runs among `runs` (current first, then recent history).
fn agent_states_of<'a>(
    root: &str,
    runs: impl Iterator<Item = &'a crate::agents::AgentRun>,
) -> Vec<AgentState> {
    let mut seen = BTreeSet::new();
    // Independently owned launches never wake the legacy project chat.
    runs.filter(|run| run.repo == root && !crate::chat::threads::independent(run))
        // A queue handoff can archive the run between the two reads.
        .filter(|run| seen.insert(run.id.clone()))
        .map(|a| AgentState {
            id: a.id.clone(),
            lane: a.lane.clone(),
            agent: a.agent.clone(),
            kind: a.kind.clone(),
            running: a.running,
            exit_code: a.exit_code,
            cost_usd: a.usage.as_ref().and_then(|u| u.cost_usd),
            duration_ms: a.duration_ms,
            role: a.role.clone(),
            queued: crate::agent_queue::queued_count(root, &a.lane),
            continue_on_failure: a.continue_on_failure,
        })
        .collect()
}

/// The daemon's independent, file-only completion watcher (L162). Full repo
/// snapshots can wait minutes for an actor; that must not hold up these events.
#[derive(Default)]
pub struct AgentNotifyWatcher {
    running: HashMap<String, Vec<String>>,
    prev: HashMap<String, RepoSnapshot>,
    /// The agent folders and registered repos at the last full read, and
    /// when that was.
    read: Option<(AgentStamp, std::time::Instant)>,
}

/// What changes when a run's state does: a wrapper renames its exit file
/// into the agents folder, a queue handoff moves a run into history, and
/// starting a run writes its record there. Appending to a log doesn't.
#[derive(PartialEq)]
struct AgentStamp {
    agents: Option<std::time::SystemTime>,
    history: Option<std::time::SystemTime>,
    repos: Vec<String>,
}

impl AgentStamp {
    fn now(repos: &[pons_core::registry::RepoEntry]) -> Self {
        let modified =
            |dir: std::path::PathBuf| std::fs::metadata(dir).and_then(|m| m.modified()).ok();
        Self {
            agents: modified(crate::agents::agents_dir()),
            history: modified(crate::agents::history_dir()),
            repos: repos.iter().map(|r| r.path.clone()).collect(),
        }
    }

    /// Changed within the last couple of seconds: on file systems with
    /// whole-second times, a second change in the same second keeps the
    /// stamp, so keep reading until the folders have been quiet.
    fn recent(&self) -> bool {
        let fresh = |t: Option<std::time::SystemTime>| {
            t.is_some_and(|t| {
                !t.elapsed()
                    .is_ok_and(|age| age >= std::time::Duration::from_secs(2))
            })
        };
        fresh(self.agents) || fresh(self.history)
    }
}

impl AgentNotifyWatcher {
    /// A full read at least this often, for what leaves the folders alone
    /// (a wrapper killed before it wrote its exit file).
    const FULL_READ: std::time::Duration = std::time::Duration::from_secs(10);

    /// Like `NotifyWatcher`, first observations only establish a baseline.
    /// Retain it while a repo is registered, even when its chat is idle.
    /// Cheap when nothing changed: two folder stats and the registry.
    pub fn poll(&mut self) -> Vec<Notification> {
        let repos = pons_core::registry::list().unwrap_or_default();
        let mut out = Vec::new();
        // Taken before reading, so a change during the read shows next time.
        let stamp = AgentStamp::now(&repos);
        let unchanged = self.read.as_ref().is_some_and(|(seen, at)| {
            *seen == stamp && !stamp.recent() && at.elapsed() < Self::FULL_READ
        });
        if unchanged {
            return out;
        }
        self.read = Some((stamp, std::time::Instant::now()));
        self.running.clear();
        self.prev
            .retain(|root, _| repos.iter().any(|r| &r.path == root));
        if repos.is_empty() {
            return out;
        }
        // Read the agent folders once per poll, not once per repo: this runs
        // every second, and history holds every run ever archived.
        let current = crate::agents::agent_list_facts(None).unwrap_or_default();
        let recent = crate::agents::recent_history_all(600);
        for repo in repos {
            let root = root_string(Path::new(&repo.path));
            let next = RepoSnapshot {
                agents: agent_states_of(&root, current.iter().chain(&recent)),
                repo: repo.path.clone(),
                name: repo.name,
                ..Default::default()
            };
            if next.agents.iter().any(|a| a.running) {
                let ids = crate::chat::threads::running_receipts(Path::new(&repo.path), &current);
                if !ids.is_empty() {
                    self.running.insert(repo.path.clone(), ids);
                }
            }
            if let Some(prev) = self.prev.get(&repo.path) {
                out.extend(notify::derive(prev, &next));
            }
            self.prev.insert(repo.path, next);
        }
        out
    }

    /// Opaque launch identities only, from the same sample as the exit poll.
    pub fn running_chats(&self) -> &HashMap<String, Vec<String>> {
        &self.running
    }

    /// Derive local chat results separately from subscriber notifications.
    /// Recheck the launch against the current slot after taking the baseline.
    pub fn offline_results(&self, root: &Path, observed: &[String]) -> Vec<Notification> {
        let Some(repo) = self.prev.get(root.to_string_lossy().as_ref()) else {
            return Vec::new();
        };
        let finished = crate::chat::threads::finished_receipts(root, observed);
        let next = RepoSnapshot {
            name: repo.name.clone(),
            repo: repo.repo.clone(),
            agents: agent_states_of(&repo.repo, finished.iter()),
            ..Default::default()
        };
        notify::derive(&RepoSnapshot::default(), &next)
    }

    pub fn reset(&mut self) {
        self.running.clear();
        self.prev.clear();
        self.read = None;
    }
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
