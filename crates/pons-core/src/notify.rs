//! Notifications: what's worth telling a person about, and whether they want
//! to hear it.
//!
//! - [`NotifyKind`]: the kinds of event (an agent finished, checks failed, a
//!   lane is ready, an approval is needed, a landing, a queue failure, two
//!   lanes changing the same lines).
//! - Settings: one on/off switch per kind in `~/.pons/notify.toml` (or
//!   `$PONS_HOME/notify.toml`). Every kind is on unless switched off.
//! - [`derive`]: compares two [`RepoSnapshot`]s of the same repo and returns
//!   what changed in between, as [`Notification`]s. Pure, so the app, the
//!   daemon and tests share one definition of "worth a notification".
//!
//! Gathering a snapshot needs the engine and lives in `pons-api`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ParseError;
use crate::registry::pons_home;

/// A kind of notification. Serialized as `snake_case`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyKind {
    /// An agent run ended (with its exit code and cost).
    AgentFinished,
    /// A check failed or errored on a lane's current change.
    ChecksFailed,
    /// A lane has changes, its checks pass, nothing blocks landing and no
    /// agent is working in it.
    LaneReady,
    /// A lane touches protected paths and waits for a person's approval.
    ApprovalNeeded,
    /// A lane's change landed on trunk.
    Landed,
    /// The landing queue couldn't land a lane.
    QueueFailed,
    /// A task's status changed (`pons task`, #79): an agent or sub-task
    /// finished or failed, a step became ready, the task landed.
    TaskStatus,
    /// A main-chat turn ended (the chat replied, or failed). Phone pushes
    /// only: the app shows the chat itself.
    ChatReply,
    /// The chat or a lane agent asks a person to allow something (#68).
    /// A phone push, as the app shows the card in the chat; a few minutes
    /// before it expires unanswered (L119), a notification everywhere.
    ChatApproval,
    /// CI failed on trunk after a merge (#166), on this machine or on a
    /// paired device that told this one (`pons_core::trunk`).
    TrunkRed,
    /// Two open lanes now change the same lines, so whichever lands second
    /// will conflict (#197).
    LanesOverlap,
    /// Free space is low on a volume holding lanes, the disk guard cleaned
    /// finished lanes' build output, or it couldn't free enough and agent
    /// starts are paused (lane storage, stage 2). From the guard's inbox
    /// (`pons_api::disk_guard`), not about a repo.
    DiskSpace,
}

impl NotifyKind {
    pub const ALL: [NotifyKind; 12] = [
        NotifyKind::AgentFinished,
        NotifyKind::ChecksFailed,
        NotifyKind::LaneReady,
        NotifyKind::ApprovalNeeded,
        NotifyKind::Landed,
        NotifyKind::QueueFailed,
        NotifyKind::TaskStatus,
        NotifyKind::ChatReply,
        NotifyKind::ChatApproval,
        NotifyKind::TrunkRed,
        NotifyKind::LanesOverlap,
        NotifyKind::DiskSpace,
    ];

    /// The kinds the notification watchers find (and that can wake a main
    /// chat): [`derive`] compares snapshots, and `trunk_red` comes from the
    /// trunk alert inbox (`pons_core::trunk`). The chat kinds come from the
    /// chat itself.
    pub const DERIVED: [NotifyKind; 9] = [
        NotifyKind::AgentFinished,
        NotifyKind::ChecksFailed,
        NotifyKind::LaneReady,
        NotifyKind::ApprovalNeeded,
        NotifyKind::Landed,
        NotifyKind::QueueFailed,
        NotifyKind::TaskStatus,
        NotifyKind::TrunkRed,
        NotifyKind::LanesOverlap,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            NotifyKind::AgentFinished => "agent_finished",
            NotifyKind::ChecksFailed => "checks_failed",
            NotifyKind::LaneReady => "lane_ready",
            NotifyKind::ApprovalNeeded => "approval_needed",
            NotifyKind::Landed => "landed",
            NotifyKind::QueueFailed => "queue_failed",
            NotifyKind::TaskStatus => "task_status",
            NotifyKind::ChatReply => "chat_reply",
            NotifyKind::ChatApproval => "chat_approval",
            NotifyKind::TrunkRed => "trunk_red",
            NotifyKind::LanesOverlap => "lanes_overlap",
            NotifyKind::DiskSpace => "disk_space",
        }
    }

    /// What the switch is for, in plain words.
    pub fn description(self) -> &'static str {
        match self {
            NotifyKind::AgentFinished => "An agent finished (exit code and cost)",
            NotifyKind::ChecksFailed => "A check failed on a lane",
            NotifyKind::LaneReady => "A lane is ready to land (checks pass, nothing blocks it)",
            NotifyKind::ApprovalNeeded => "A lane touches protected paths and needs your approval",
            NotifyKind::Landed => "A lane landed on trunk",
            NotifyKind::QueueFailed => "The landing queue couldn't land a lane",
            NotifyKind::TaskStatus => {
                "A task's status changed (done, failed, ready for its next step, landed)"
            }
            NotifyKind::ChatReply => "The main chat replied (phone pushes)",
            NotifyKind::ChatApproval => {
                "The chat or an agent asks you to allow something (phone pushes), or that's about to expire"
            }
            NotifyKind::TrunkRed => {
                "CI failed on trunk after a merge (here or on a paired machine)"
            }
            NotifyKind::LanesOverlap => {
                "Two lanes change the same lines (whichever lands second will conflict)"
            }
            NotifyKind::DiskSpace => {
                "Free space is low, Pons cleaned finished lanes' build output, or agent starts are paused"
            }
        }
    }
}

impl fmt::Display for NotifyKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NotifyKind {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let wanted = s.trim().replace('-', "_");
        NotifyKind::ALL
            .into_iter()
            .find(|k| k.as_str() == wanted)
            .ok_or_else(|| {
                ParseError(format!(
                    "unknown notification kind {s:?} (expected one of: {})",
                    NotifyKind::ALL.map(|k| k.as_str()).join(", ")
                ))
            })
    }
}

// ---------------------------------------------------------------------------
// Settings

#[derive(Debug, Default, Serialize, Deserialize)]
struct NotifyFile {
    /// Kind name → on/off. Missing kinds are on; unknown names are kept so a
    /// newer Pons's settings survive an older one writing the file.
    #[serde(default)]
    kinds: BTreeMap<String, bool>,
}

/// Per-kind switches. Every kind is on unless switched off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotifySettings {
    off: BTreeSet<NotifyKind>,
}

impl NotifySettings {
    pub fn enabled(&self, kind: NotifyKind) -> bool {
        !self.off.contains(&kind)
    }

    pub fn set(&mut self, kind: NotifyKind, on: bool) {
        if on {
            self.off.remove(&kind);
        } else {
            self.off.insert(kind);
        }
    }

    /// Every kind with its switch, in [`NotifyKind::ALL`] order.
    pub fn list(&self) -> Vec<KindSetting> {
        NotifyKind::ALL
            .into_iter()
            .map(|kind| KindSetting {
                kind,
                enabled: self.enabled(kind),
                description: kind.description().to_owned(),
            })
            .collect()
    }

    /// Keep only the notifications whose kind is on.
    pub fn filter(&self, notifications: Vec<Notification>) -> Vec<Notification> {
        notifications
            .into_iter()
            .filter(|n| self.enabled(n.kind))
            .collect()
    }
}

/// One row of `pons notify list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindSetting {
    pub kind: NotifyKind,
    pub enabled: bool,
    pub description: String,
}

pub fn settings_path() -> PathBuf {
    pons_home().join("notify.toml")
}

fn read_file() -> Result<NotifyFile, String> {
    let path = settings_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NotifyFile::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

/// The current settings (all on when there's no file).
pub fn read_settings() -> Result<NotifySettings, String> {
    let file = read_file()?;
    let mut settings = NotifySettings::default();
    for (name, on) in &file.kinds {
        if let Ok(kind) = name.parse() {
            settings.set(kind, *on);
        }
    }
    Ok(settings)
}

/// Switch one kind on or off and return the new settings. Written by rename,
/// so a reader never sees half a file.
pub fn set_enabled(kind: NotifyKind, on: bool) -> Result<NotifySettings, String> {
    let mut file = read_file()?;
    file.kinds.insert(kind.as_str().to_owned(), on);
    let path = settings_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = toml::to_string(&file).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("writing {}: {e}", path.display()))?;
    read_settings()
}

// ---------------------------------------------------------------------------
// Snapshots and derivation

/// What notifications care about in one lane.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LaneState {
    pub lane: String,
    pub intent: String,
    pub commit_id: String,
    /// The lane's change has files.
    pub has_changes: bool,
    /// `pons land` would go through now (no blockers).
    pub ready: bool,
    /// Checks configured in trunk's `pons.toml`.
    pub configured_checks: Vec<String>,
    /// Checks that passed on exactly this change.
    pub passed_checks: Vec<String>,
    /// Checks that failed or errored on exactly this change.
    pub failed_checks: Vec<String>,
    /// Changed files under protected paths, without an approval of this version.
    pub awaiting_approval: Vec<String>,
    /// Other open lanes that change the same lines as this one (#197).
    #[serde(default)]
    pub overlaps: Vec<OverlapState>,
}

/// Another lane that changes the same lines as a lane.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlapState {
    /// The other lane.
    pub lane: String,
    /// Where, e.g. `src/app.rs:12-20, docs/SPEC.md:40`.
    pub files: String,
}

impl LaneState {
    /// Every configured check passed (true when none are configured).
    fn checks_pass(&self) -> bool {
        self.configured_checks
            .iter()
            .all(|c| self.passed_checks.contains(c))
    }
}

/// What notifications care about in one agent run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentState {
    pub id: String,
    pub lane: String,
    /// "claude" or "codex".
    pub agent: String,
    /// "task" or "fix".
    pub kind: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    /// The step's role in the lane's agent queue (#80).
    #[serde(default)]
    pub role: Option<String>,
    /// Agents waiting in the lane's queue.
    #[serde(default)]
    pub queued: usize,
    /// A failure of this run doesn't pause the lane's agent queue.
    #[serde(default)]
    pub continue_on_failure: bool,
}

/// A failed entry in the landing queue.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QueueFailure {
    pub lane: String,
    pub reason: Option<String>,
    /// Unix seconds; a new failure of the same lane has a new time.
    pub updated_at: i64,
}

/// A recent landing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LandingState {
    pub change_id: String,
    pub lane: String,
    pub intent: String,
}

/// What notifications care about in one task (`pons task`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskState {
    pub id: String,
    pub goal: String,
    /// "planning", "running", "ready", "done", "failed" or "landed".
    pub status: String,
    /// The step running or next ("coder", "tester", "reviewer", "subtasks").
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub lane: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
}

/// One repo's state, as far as notifications are concerned.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoSnapshot {
    /// The repo root.
    pub repo: String,
    /// Its display name (the registry's name, else the folder name).
    pub name: String,
    /// Open lanes.
    pub lanes: Vec<LaneState>,
    pub agents: Vec<AgentState>,
    pub queue_failures: Vec<QueueFailure>,
    /// Recent landings, newest first.
    pub landings: Vec<LandingState>,
    /// Tasks with their derived status.
    #[serde(default)]
    pub tasks: Vec<TaskState>,
}

/// Something worth telling a person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    /// Local run identity from the watcher. Never accept it from the wire.
    #[serde(skip)]
    pub completion_id: Option<String>,
    pub kind: NotifyKind,
    /// The repo root.
    pub repo: String,
    pub repo_name: String,
    /// The lane it's about; clicking the notification opens it.
    pub lane: Option<String>,
    pub title: String,
    pub body: String,
}

fn agent_line(agent: &AgentState) -> String {
    let mut parts = vec![match agent.exit_code {
        Some(0) => format!("{} finished", agent.agent),
        Some(code) => format!("{} exited with {code}", agent.agent),
        None => format!("{} stopped", agent.agent),
    }];
    if let Some(role) = &agent.role {
        parts[0] = format!("{role}: {}", parts[0]);
    }
    if let Some(cost) = agent.cost_usd {
        parts.push(format!("${cost:.2}"));
    }
    if let Some(ms) = agent.duration_ms {
        let mins = ms / 60_000;
        parts.push(if mins == 0 {
            format!("{}s", ms / 1000)
        } else {
            format!("{mins} min")
        });
    }
    if agent.queued > 0 {
        let failed = agent.exit_code != Some(0);
        let n = agent.queued;
        let s = if n == 1 { "" } else { "s" };
        parts.push(if failed && !agent.continue_on_failure {
            format!("queue paused, {n} agent{s} waiting")
        } else {
            format!("{n} queued agent{s} next")
        });
    }
    parts.join(" · ")
}

fn lane_label(lane: &LaneState) -> &str {
    if lane.intent.trim().is_empty() {
        &lane.lane
    } else {
        lane.intent.lines().next().unwrap_or(&lane.lane)
    }
}

/// What happened between two snapshots of the same repo. Only transitions
/// count, so a state that persists is reported once; lanes that weren't in
/// `prev` (just created) are skipped. Callers filter by [`NotifySettings`].
pub fn derive(prev: &RepoSnapshot, next: &RepoSnapshot) -> Vec<Notification> {
    let mut out = Vec::new();
    let make = |kind, lane: Option<&str>, title: String, body: String| Notification {
        completion_id: None,
        kind,
        repo: next.repo.clone(),
        repo_name: next.name.clone(),
        lane: lane.map(str::to_owned),
        title,
        body,
    };

    // Agents: a run that was running and isn't any more, or one that started
    // and finished between the two snapshots.
    let prev_agents: HashMap<&str, &AgentState> =
        prev.agents.iter().map(|a| (a.id.as_str(), a)).collect();
    for agent in next.agents.iter().filter(|a| !a.running) {
        let finished_now = match prev_agents.get(agent.id.as_str()) {
            Some(before) => before.running,
            None => true,
        };
        if !finished_now || agent.id.is_empty() {
            continue;
        }
        let failed = agent.exit_code != Some(0);
        let what = if agent.kind == "fix" {
            "Fixer"
        } else {
            "Agent"
        };
        let title = format!(
            "{what} {} in {}",
            if failed { "failed" } else { "finished" },
            agent.lane
        );
        let mut finished = make(
            NotifyKind::AgentFinished,
            Some(&agent.lane),
            title,
            agent_line(agent),
        );
        finished.completion_id = Some(agent.id.clone());
        out.push(finished);
    }

    let running: BTreeSet<&str> = next
        .agents
        .iter()
        .filter(|a| a.running)
        .map(|a| a.lane.as_str())
        .collect();
    let prev_lanes: HashMap<&str, &LaneState> =
        prev.lanes.iter().map(|l| (l.lane.as_str(), l)).collect();
    for lane in &next.lanes {
        let Some(before) = prev_lanes.get(lane.lane.as_str()) else {
            continue;
        };
        // Checks: a new set of failures on a version (results are per
        // version, so an edit clears them and a re-run can report again).
        if !lane.failed_checks.is_empty()
            && (before.commit_id != lane.commit_id || before.failed_checks != lane.failed_checks)
        {
            out.push(make(
                NotifyKind::ChecksFailed,
                Some(&lane.lane),
                format!("Checks failed in {}", lane.lane),
                format!(
                    "{} failed: {}",
                    lane.failed_checks.join(", "),
                    lane_label(lane)
                ),
            ));
        }
        // Approval: newly waiting for a person.
        if !lane.awaiting_approval.is_empty() && before.awaiting_approval.is_empty() {
            out.push(make(
                NotifyKind::ApprovalNeeded,
                Some(&lane.lane),
                format!("Approval needed for {}", lane.lane),
                format!("Protected: {}", lane.awaiting_approval.join(", ")),
            ));
        }
        // Ready: newly landable with checks green and nobody working in it.
        let is_ready = |l: &LaneState, agent_running: bool| {
            l.has_changes && l.ready && l.checks_pass() && !agent_running
        };
        let was_ready = is_ready(
            before,
            prev.agents
                .iter()
                .any(|a| a.running && a.lane == before.lane),
        );
        if is_ready(lane, running.contains(lane.lane.as_str())) && !was_ready {
            out.push(make(
                NotifyKind::LaneReady,
                Some(&lane.lane),
                format!("{} is ready to land", lane.lane),
                lane_label(lane).to_owned(),
            ));
        }
    }

    // Overlaps: a pair of lanes that newly change the same lines. Reported
    // once per pair, for the lane that changed to cause it (the first by
    // name when both or neither did), so a chat's own edit in a lane is
    // recognized as its own doing.
    let mut overlap_pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
    for lane in &next.lanes {
        let Some(before) = prev_lanes.get(lane.lane.as_str()) else {
            continue;
        };
        for overlap in &lane.overlaps {
            if before.overlaps.iter().any(|o| o.lane == overlap.lane) {
                continue;
            }
            let pair = if lane.lane <= overlap.lane {
                (lane.lane.as_str(), overlap.lane.as_str())
            } else {
                (overlap.lane.as_str(), lane.lane.as_str())
            };
            if !overlap_pairs.insert(pair) {
                continue;
            }
            let other_changed = next
                .lanes
                .iter()
                .find(|l| l.lane == overlap.lane)
                .zip(prev_lanes.get(overlap.lane.as_str()))
                .is_some_and(|(now, then)| now.commit_id != then.commit_id);
            let this_changed = lane.commit_id != before.commit_id;
            let culprit = if this_changed != other_changed {
                if this_changed {
                    lane.lane.as_str()
                } else {
                    overlap.lane.as_str()
                }
            } else {
                pair.0
            };
            out.push(make(
                NotifyKind::LanesOverlap,
                Some(culprit),
                format!("{} and {} change the same lines", pair.0, pair.1),
                format!(
                    "{}. Whichever lands second will conflict: coordinate, or land one and sync the other.",
                    overlap.files
                ),
            ));
        }
    }

    // Queue: a lane that newly failed (or failed again).
    let prev_failures: HashMap<&str, i64> = prev
        .queue_failures
        .iter()
        .map(|f| (f.lane.as_str(), f.updated_at))
        .collect();
    for failure in &next.queue_failures {
        if prev_failures.get(failure.lane.as_str()) == Some(&failure.updated_at) {
            continue;
        }
        out.push(make(
            NotifyKind::QueueFailed,
            Some(&failure.lane),
            format!("Queue couldn't land {}", failure.lane),
            failure
                .reason
                .clone()
                .unwrap_or_else(|| "no reason given".into()),
        ));
    }

    // Landings: changes that weren't in the previous log. With an empty
    // previous log, only the newest counts (a first landing).
    let prev_landed: BTreeSet<&str> = prev.landings.iter().map(|l| l.change_id.as_str()).collect();
    let fresh = next
        .landings
        .iter()
        .filter(|l| !prev_landed.contains(l.change_id.as_str()));
    for landing in fresh.take(if prev.landings.is_empty() {
        1
    } else {
        usize::MAX
    }) {
        out.push(make(
            NotifyKind::Landed,
            Some(&landing.lane),
            format!("Landed {}", landing.lane),
            landing.intent.lines().next().unwrap_or("").to_owned(),
        ));
    }

    // Tasks: a status (or step) that changed. New tasks only record.
    let prev_tasks: HashMap<&str, &TaskState> =
        prev.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    for task in &next.tasks {
        let Some(before) = prev_tasks.get(task.id.as_str()) else {
            continue;
        };
        if before.status == task.status && before.step == task.step {
            continue;
        }
        let what = match (task.status.as_str(), task.step.as_deref()) {
            ("running", Some("subtasks")) => "sub-tasks running".to_owned(),
            ("running", Some(step)) => format!("{step} running"),
            ("ready", Some(step)) => format!("ready for its {step}"),
            (status, _) => status.to_owned(),
        };
        out.push(make(
            NotifyKind::TaskStatus,
            task.lane.as_deref(),
            format!("Task {} {what}", task.id),
            task.goal.lines().next().unwrap_or("").to_owned(),
        ));
    }
    out
}

/// A made-up notification of `kind`, for `pons notify test`.
pub fn sample(kind: NotifyKind) -> Notification {
    let (title, body) = match kind {
        NotifyKind::AgentFinished => (
            "Agent finished in fix-login",
            "claude finished · $0.42 · 6 min",
        ),
        NotifyKind::ChecksFailed => (
            "Checks failed in fix-login",
            "tests failed: Fix the login redirect",
        ),
        NotifyKind::LaneReady => ("fix-login is ready to land", "Fix the login redirect"),
        NotifyKind::ApprovalNeeded => (
            "Approval needed for fix-login",
            "Protected: .github/workflows/ci.yml",
        ),
        NotifyKind::Landed => ("Landed fix-login", "Fix the login redirect"),
        NotifyKind::QueueFailed => ("Queue couldn't land fix-login", "conflict in src/login.rs"),
        NotifyKind::TaskStatus => ("Task t2 done", "Fix the login redirect"),
        NotifyKind::ChatReply => ("The chat replied", "Open the chat to read it."),
        NotifyKind::ChatApproval => ("The chat wants to use Bash", "Allow or deny it in Pons."),
        NotifyKind::TrunkRed => (
            "Trunk is red: test failed on main · likely fix-login (#42)",
            "test failed on main. Likely culprit: fix-login: Fix the login redirect (#42).",
        ),
        NotifyKind::LanesOverlap => (
            "fix-login and auth-refresh change the same lines",
            "src/login.rs:40-52. Whichever lands second will conflict: coordinate, or land one and sync the other.",
        ),
        NotifyKind::DiskSpace => (
            "Disk space is low: 22 GB free",
            "Finished lanes' build output would free 41 GB. Open Pons to clean it.",
        ),
    };
    Notification {
        completion_id: None,
        kind,
        repo: String::new(),
        repo_name: "example".into(),
        lane: None,
        title: format!("Pons test: {title}"),
        body: body.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(name: &str) -> LaneState {
        LaneState {
            lane: name.into(),
            intent: format!("work on {name}"),
            commit_id: "c1".into(),
            ..Default::default()
        }
    }

    fn snap(lanes: Vec<LaneState>) -> RepoSnapshot {
        RepoSnapshot {
            repo: "/r".into(),
            name: "r".into(),
            lanes,
            ..Default::default()
        }
    }

    fn kinds(n: &[Notification]) -> Vec<NotifyKind> {
        n.iter().map(|n| n.kind).collect()
    }

    #[test]
    fn overlaps_reported_once_per_pair_for_the_lane_that_changed() {
        let before = snap(vec![lane("a"), lane("b"), lane("c")]);
        let mut a = lane("a");
        let mut b = lane("b");
        b.commit_id = "c2".into();
        a.overlaps = vec![OverlapState {
            lane: "b".into(),
            files: "x.rs:3".into(),
        }];
        b.overlaps = vec![OverlapState {
            lane: "a".into(),
            files: "x.rs:3".into(),
        }];
        let after = snap(vec![a, b, lane("c")]);
        let n = derive(&before, &after);
        assert_eq!(kinds(&n), vec![NotifyKind::LanesOverlap]);
        assert_eq!(n[0].lane.as_deref(), Some("b"), "b's edit caused it");
        assert_eq!(n[0].title, "a and b change the same lines");
        assert!(n[0].body.starts_with("x.rs:3. "));
        // Still overlapping: not again.
        assert!(derive(&after, &after).is_empty());
    }

    #[test]
    fn nothing_changes_nothing_reported() {
        let mut l = lane("a");
        l.failed_checks = vec!["tests".into()];
        l.awaiting_approval = vec!["pons.toml".into()];
        let s = snap(vec![l]);
        assert!(derive(&s, &s).is_empty());
    }

    #[test]
    fn agent_finished_with_cost() {
        let running = AgentState {
            id: "r1".into(),
            lane: "a".into(),
            agent: "claude".into(),
            kind: "task".into(),
            running: true,
            ..Default::default()
        };
        let mut prev = snap(vec![lane("a")]);
        prev.agents = vec![running.clone()];
        let mut next = prev.clone();
        next.agents = vec![AgentState {
            running: false,
            exit_code: Some(0),
            cost_usd: Some(0.4213),
            duration_ms: Some(360_000),
            ..running
        }];
        let n = derive(&prev, &next);
        assert_eq!(kinds(&n), [NotifyKind::AgentFinished]);
        assert_eq!(n[0].lane.as_deref(), Some("a"));
        assert_eq!(n[0].title, "Agent finished in a");
        assert_eq!(n[0].completion_id.as_deref(), Some("r1"));
        let mut wire = serde_json::to_value(&n[0]).unwrap();
        assert!(wire.get("completion_id").is_none());
        wire["completion_id"] = "forged".into();
        assert!(
            serde_json::from_value::<Notification>(wire)
                .unwrap()
                .completion_id
                .is_none()
        );
        assert_eq!(n[0].body, "claude finished · $0.42 · 6 min");
        // Reported once.
        assert!(derive(&next, &next).is_empty());

        next.agents[0].exit_code = Some(2);
        let n = derive(&prev, &next);
        assert_eq!(n[0].title, "Agent failed in a");
        assert!(n[0].body.starts_with("claude exited with 2"));

        // A queued step (#80): its role, and whether the queue paused.
        next.agents[0].role = Some("tester".into());
        next.agents[0].queued = 2;
        let n = derive(&prev, &next);
        assert!(
            n[0].body.starts_with("tester: claude exited with 2"),
            "{}",
            n[0].body
        );
        assert!(
            n[0].body.ends_with("queue paused, 2 agents waiting"),
            "{}",
            n[0].body
        );
        next.agents[0].exit_code = Some(0);
        let n = derive(&prev, &next);
        assert!(n[0].body.ends_with("2 queued agents next"), "{}", n[0].body);
    }

    #[test]
    fn checks_failed_once_per_version() {
        let prev = snap(vec![lane("a")]);
        let mut next = prev.clone();
        next.lanes[0].failed_checks = vec!["tests".into()];
        let n = derive(&prev, &next);
        assert_eq!(kinds(&n), [NotifyKind::ChecksFailed]);
        assert!(n[0].body.contains("tests failed"));
        assert!(derive(&next, &next).is_empty());
    }

    #[test]
    fn approval_needed_on_transition() {
        let prev = snap(vec![lane("a")]);
        let mut next = prev.clone();
        next.lanes[0].awaiting_approval = vec![".github/ci.yml".into()];
        assert_eq!(kinds(&derive(&prev, &next)), [NotifyKind::ApprovalNeeded]);
    }

    #[test]
    fn lane_ready_needs_changes_green_checks_and_no_agent() {
        let mut base = lane("a");
        base.has_changes = true;
        base.configured_checks = vec!["tests".into()];
        let prev = snap(vec![base.clone()]);

        // Landable but checks haven't passed: not ready.
        let mut next = prev.clone();
        next.lanes[0].ready = true;
        assert!(derive(&prev, &next).is_empty());

        // Checks pass: ready.
        next.lanes[0].passed_checks = vec!["tests".into()];
        let n = derive(&prev, &next);
        assert_eq!(kinds(&n), [NotifyKind::LaneReady]);
        assert_eq!(n[0].body, "work on a");

        // Not while an agent still works in it.
        next.agents = vec![AgentState {
            id: "r".into(),
            lane: "a".into(),
            running: true,
            ..Default::default()
        }];
        assert!(derive(&prev, &next).is_empty());

        // When it stops, both the finish and readiness are reported.
        let mut done = next.clone();
        done.agents[0].running = false;
        done.agents[0].exit_code = Some(0);
        assert_eq!(
            kinds(&derive(&next, &done)),
            [NotifyKind::AgentFinished, NotifyKind::LaneReady]
        );

        // No changes, no readiness.
        let mut empty = prev.clone();
        empty.lanes[0].has_changes = false;
        empty.lanes[0].ready = true;
        empty.lanes[0].configured_checks.clear();
        assert!(derive(&prev, &empty).is_empty());
    }

    #[test]
    fn new_lanes_are_skipped() {
        let prev = snap(vec![]);
        let mut l = lane("a");
        l.failed_checks = vec!["tests".into()];
        assert!(derive(&prev, &snap(vec![l])).is_empty());
    }

    #[test]
    fn landings_and_queue_failures() {
        let landing = |id: &str| LandingState {
            change_id: id.into(),
            lane: format!("lane-{id}"),
            intent: "did it".into(),
        };
        let mut prev = snap(vec![]);
        prev.landings = vec![landing("x")];
        let mut next = prev.clone();
        next.landings = vec![landing("z"), landing("y"), landing("x")];
        next.queue_failures = vec![QueueFailure {
            lane: "q".into(),
            reason: Some("conflict".into()),
            updated_at: 10,
        }];
        let n = derive(&prev, &next);
        assert_eq!(
            kinds(&n),
            [
                NotifyKind::QueueFailed,
                NotifyKind::Landed,
                NotifyKind::Landed
            ]
        );
        assert_eq!(n[0].body, "conflict");
        assert!(derive(&next, &next).is_empty());
        // Failing again (new time) reports again.
        let mut again = next.clone();
        again.queue_failures[0].updated_at = 20;
        assert_eq!(kinds(&derive(&next, &again)), [NotifyKind::QueueFailed]);
        // An empty previous log reports only the newest landing.
        let first = derive(&snap(vec![]), &next);
        assert_eq!(
            first
                .iter()
                .filter(|n| n.kind == NotifyKind::Landed)
                .count(),
            1
        );
    }

    #[test]
    fn task_status_changes_are_reported_once() {
        let task = |status: &str, step: Option<&str>| TaskState {
            id: "t2".into(),
            goal: "Fix login".into(),
            status: status.into(),
            step: step.map(str::to_owned),
            lane: Some("t2".into()),
            parent: Some("t1".into()),
        };
        let mut prev = snap(vec![]);
        let mut next = snap(vec![]);
        // A new task only records.
        next.tasks = vec![task("running", Some("coder"))];
        assert!(derive(&prev, &next).is_empty());
        prev.tasks = next.tasks.clone();
        assert!(derive(&prev, &next).is_empty());
        next.tasks = vec![task("done", None)];
        let n = derive(&prev, &next);
        assert_eq!(kinds(&n), [NotifyKind::TaskStatus]);
        assert_eq!(n[0].title, "Task t2 done");
        assert_eq!(n[0].lane.as_deref(), Some("t2"));
        prev.tasks = vec![task("running", Some("subtasks"))];
        next.tasks = vec![task("ready", Some("tester"))];
        assert_eq!(
            derive(&prev, &next)[0].title,
            "Task t2 ready for its tester"
        );
    }

    #[test]
    fn settings_filter_and_parse() {
        let mut s = NotifySettings::default();
        assert!(NotifyKind::ALL.iter().all(|k| s.enabled(*k)));
        s.set(NotifyKind::Landed, false);
        let all: Vec<_> = NotifyKind::ALL.iter().map(|k| sample(*k)).collect();
        let kept = s.filter(all);
        assert_eq!(kept.len(), NotifyKind::ALL.len() - 1);
        assert!(kept.iter().all(|n| n.kind != NotifyKind::Landed));
        assert_eq!(
            "lane-ready".parse::<NotifyKind>().unwrap(),
            NotifyKind::LaneReady
        );
        assert!("nope".parse::<NotifyKind>().is_err());
        assert!(!s.list()[4].enabled);
    }
}
