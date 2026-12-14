//! Tasks (#79): a recursive task tree on top of lanes, agent runs and
//! change sets (`pons task ...`).
//!
//! A task is `{ agent (with status), tasks[] }`: a goal, the agent working
//! on it, and its sub-tasks. Depth is capped at three agent layers (the
//! person is layer 0):
//!
//! 1. **Root.** The main chat (or a person) owns it and does small,
//!    self-contained work itself, in its own lane if any.
//! 2. **Root → workers.** The root splits the work into problems, one
//!    worker lane (and agent) each.
//! 3. **Root → coordinators → workers.** For big sub-tasks the root starts
//!    a coordinator (an agent chat in its own lane, #67) that splits its
//!    sub-task across its own workers.
//!
//! Every node is a task labelled by its goal; "coordinator" is only the
//! name of the agent running a sub-task. Rules, enforced here so every
//! surface (CLI, MCP, remote) gets them:
//!
//! - depth ≤ 3; workers can't create tasks or start agents; coordinators
//!   may only create worker sub-tasks of their own task (the caller's lane,
//!   `$PONS_LANE`, says who is asking, like #67's loop guard);
//! - a failed worker gets at most `max_attempts` attempts (the task's, else
//!   the agent settings' `max_attempts`, default 2):
//!   attempt B is a fresh lane like the failed one (same goal and scope)
//!   with a fresh agent told what failed;
//! - soft caps on concurrent agents (the tree's `max_agents`, the agent
//!   settings' `soft_cap`) only warn: the warnings come back in the
//!   result's `warnings` so the caller can say so (#82).
//!
//! Statuses are derived from lanes, agent runs and sub-tasks every time the
//! tree is read ([`refresh`]), so the tree updates itself; the derived
//! status is stored, and the notification watcher turns a change into a
//! `task_status` notification (desktop sidebar #81, `/v1/events`, waking
//! the main chat #65).
//!
//! When all of a task's sub-tasks are done, its task-level steps (tester,
//! reviewer) can run on the combined result: the sub-task lanes' changes
//! are copied into one combined lane where the step agents work. Landing a
//! task lands its result as one unit through a change set
//! (`crate::sets::set_land`): the combined lane if there is one, else every
//! sub-task lane together, all or nothing.
//!
//! Tasks are stored per repo in `~/.pons/tasks/<repo key>.json`. Like
//! change sets, everything here runs in the caller's process; each repo
//! request goes through [`dispatch`].

use crate::titles::short_intent;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use pons_core::sets::{self, ChangeSet, SetMember, SetStatus};
use pons_engine::LaneView;
use serde::{Deserialize, Serialize};

use crate::agents::{self, AgentRun};
use crate::{Request, decode, dispatch};

/// Agent layers below the person: root, coordinators, workers.
pub const MAX_LAYER: u8 = 3;
/// Attempts per problem unless the agent settings (`max_attempts`) or the
/// task say otherwise.
pub use pons_core::agent_settings::DEFAULT_MAX_ATTEMPTS;
/// Step roles, shared with the per-lane agent queue (#80).
pub const STEP_ROLES: [&str; 3] = ["coder", "tester", "reviewer"];
/// Task-level step roles: they run on the combined result.
pub const TASK_STEP_ROLES: [&str; 2] = ["tester", "reviewer"];

/// What a task's agent is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Layer 1: the main chat (or a person) itself, maybe in its own lane.
    Root,
    /// Layer 2 in a three-layer tree: an agent that splits its sub-task
    /// across workers.
    Coordinator,
    /// The agent doing one problem in one lane. Starts no agents.
    Worker,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Root => "root",
            TaskKind::Coordinator => "coordinator",
            TaskKind::Worker => "worker",
        }
    }
}

/// Where a task is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Nothing is working on it yet (or its coordinator is still planning).
    #[default]
    Planning,
    /// An agent (`step` says which: coder, tester, reviewer) or its
    /// sub-tasks (`step` = "subtasks") are working.
    Running,
    /// Its sub-tasks are done and its next task-level step (`step`) can start.
    Ready,
    /// Done and waiting to land.
    Done,
    /// The agent or a sub-task failed (`reason`); see `can_retry`.
    Failed,
    /// On trunk.
    Landed,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Planning => "planning",
            TaskStatus::Running => "running",
            TaskStatus::Ready => "ready",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
            TaskStatus::Landed => "landed",
        }
    }
}

/// One attempt at a worker's (or coordinator's) problem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    /// 1 for the first attempt, 2 for attempt B, ...
    pub n: u32,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Unix seconds.
    pub started_at: i64,
    /// What the previous attempt's failure was, as told to this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_failure: Option<String>,
}

/// A task-level step agent started on the task's result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepRun {
    /// "tester", "reviewer" (or "coder").
    pub role: String,
    pub lane: String,
    pub run_id: String,
    pub started_at: i64,
}

/// A status set by hand (`pons task step <id> --done|--fail`), e.g. for
/// work the main chat does itself. Overrides the derived one until the
/// task changes again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskMark {
    /// Done or failed.
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub by: String,
    pub at: i64,
}

/// One node of the tree, as stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    /// `t1`, `t2`, ... unique in the repo.
    pub id: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// 1 (root), 2 or 3.
    pub layer: u8,
    pub kind: TaskKind,
    /// The lane the task's agent works in (the current attempt's), or the
    /// root's own lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// "claude" or "codex" when named for the task's agents; None lets the
    /// agent settings (#90) pick for each agent start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Effort for the task's agents (low ... max); None: the settings'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// A tier label; stored and recorded on the task's runs, not
    /// interpreted (agent settings presets pick models, #90).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Path globs the task's lanes may change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<String>,
    /// Task-level steps to run on the combined result once the sub-tasks
    /// are done, in order (e.g. ["tester", "reviewer"]). Empty for a small
    /// task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_runs: Vec<StepRun>,
    /// The lane holding the sub-tasks' combined changes, once a task-level
    /// step started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combined_lane: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
    pub max_attempts: u32,
    /// Soft cap on concurrent agents in the repo while this tree runs
    /// (root tasks only): starting more warns, never refuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agents: Option<u32>,
    /// Last derived status (see [`refresh`]).
    #[serde(default)]
    pub status: TaskStatus,
    /// What is running or comes next: "planning", "coder", "tester",
    /// "reviewer" or "subtasks".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// Why it failed (or what's blocking).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<TaskMark>,
    /// The change set the task landed through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_at: Option<i64>,
    /// Unix seconds.
    pub created_at: i64,
    pub updated_at: i64,
    /// `kind:name[@model]` of whoever created it.
    pub created_by: String,
}

impl Task {
    /// The number of the current attempt (0 before the first).
    pub fn attempt(&self) -> u32 {
        self.attempts.last().map(|a| a.n).unwrap_or(0)
    }

    /// Whether `lane` is one of this task's lanes (its own, an attempt's,
    /// the combined lane).
    fn owns_lane(&self, lane: &str) -> bool {
        self.lane.as_deref() == Some(lane)
            || self.combined_lane.as_deref() == Some(lane)
            || self.attempts.iter().any(|a| a.lane == lane)
            || self.step_runs.iter().any(|s| s.lane == lane)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TasksFile {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    tasks: Vec<Task>,
}

impl TasksFile {
    fn get(&self, id: &str) -> Result<&Task, String> {
        let id = normalize_id(id);
        self.tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| format!("no task {id:?}; `pons task tree` lists them"))
    }

    fn get_mut(&mut self, id: &str) -> Result<&mut Task, String> {
        let id = normalize_id(id);
        self.tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| format!("no task {id:?}; `pons task tree` lists them"))
    }

    fn children(&self, id: &str) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.parent.as_deref() == Some(id))
            .collect()
    }

    /// `id` and everything under it, parents before children.
    fn subtree(&self, id: &str) -> Vec<String> {
        let mut out = vec![id.to_owned()];
        let mut i = 0;
        while i < out.len() {
            let next: Vec<String> = self
                .children(&out[i])
                .into_iter()
                .map(|t| t.id.clone())
                .collect();
            out.extend(next);
            i += 1;
        }
        out
    }

    fn root_of(&self, id: &str) -> Option<&Task> {
        let mut task = self.get(id).ok()?;
        while let Some(parent) = task.parent.as_deref() {
            task = self.get(parent).ok()?;
        }
        Some(task)
    }

    fn new_id(&mut self) -> String {
        let used: BTreeSet<&str> = self.tasks.iter().map(|t| t.id.as_str()).collect();
        loop {
            self.next_id += 1;
            let id = format!("t{}", self.next_id);
            if !used.contains(id.as_str()) {
                return id;
            }
        }
    }
}

/// `t3`, `T3` or `3` → `t3`.
fn normalize_id(id: &str) -> String {
    let id = id.trim();
    let digits = id.trim_start_matches(['t', 'T']);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        format!("t{digits}")
    } else {
        id.to_owned()
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn root_of(repo: &Path) -> Result<PathBuf, String> {
    pons_engine::find_root(repo).map_err(|e| e.to_string())
}

fn tasks_path(root: &Path) -> PathBuf {
    pons_core::registry::pons_home().join("tasks").join(format!(
        "{}.json",
        agents::key(&root.to_string_lossy(), "tasks")
    ))
}

fn read_file(root: &Path) -> Result<TasksFile, String> {
    let path = tasks_path(root);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TasksFile::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

/// Read-modify-write the repo's tasks under a lock. Nothing is saved if `f`
/// fails.
fn update<T>(
    root: &Path,
    f: impl FnOnce(&mut TasksFile) -> Result<T, String>,
) -> Result<T, String> {
    let path = tasks_path(root);
    let dir = path.parent().expect("tasks file has a directory");
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|e| format!("opening the tasks lock: {e}"))?;
    lock.lock()
        .map_err(|e| format!("locking the tasks file: {e}"))?;
    let mut file = read_file(root)?;
    let out = f(&mut file)?;
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    pons_platform::private::write(
        &tmp,
        serde_json::to_string_pretty(&file).expect("tasks serialize"),
    )
    .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("writing {}: {e}", path.display()))?;
    drop(lock);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Who is asking

/// Who is calling: the actor, and the lane of the agent calling (from
/// `$PONS_LANE` in its tools' environment; `None` for a person or the main
/// chat).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskCaller {
    /// `kind:name[@model]`; defaults to `$PONS_ACTOR`, else the local user.
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub from_lane: Option<String>,
}

impl TaskCaller {
    fn actor(&self) -> String {
        self.actor
            .clone()
            .filter(|a| !a.trim().is_empty())
            .or_else(|| std::env::var("PONS_ACTOR").ok())
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string())
    }

    fn lane(&self) -> Option<&str> {
        self.from_lane.as_deref().filter(|l| !l.trim().is_empty())
    }
}

/// The caller's place in the tree.
#[derive(Debug, Clone, PartialEq)]
enum Role {
    /// A person or the main chat (layer 0/1): anything the rules allow.
    Top,
    /// The coordinator of this task.
    Coordinator(String),
    /// A worker or step agent of this task.
    Worker(String),
    /// A lane agent that isn't part of any task.
    LaneAgent(String),
}

fn role_of(file: &TasksFile, caller: &TaskCaller) -> Role {
    let Some(lane) = caller.lane() else {
        return Role::Top;
    };
    // A coordinator's own lane makes it the coordinator; any other lane of
    // a task (attempts, combined lane, step agents) is worker-level.
    if let Some(t) = file
        .tasks
        .iter()
        .find(|t| t.kind == TaskKind::Coordinator && t.lane.as_deref() == Some(lane))
    {
        return Role::Coordinator(t.id.clone());
    }
    match file.tasks.iter().find(|t| t.owns_lane(lane)) {
        Some(t) => Role::Worker(t.id.clone()),
        None => Role::LaneAgent(lane.to_owned()),
    }
}

/// What a caller wants to do, for [`check_rules`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    /// Create a root task.
    New,
    /// Create sub-tasks of `target` (`coordinators`: some are coordinators).
    Split { coordinators: bool },
    /// Steps, retries, marks, landing, removing within `target`'s subtree.
    Manage,
}

/// The tree rules for a caller (who may do what) and the depth rules.
fn check_rules(
    file: &TasksFile,
    caller: &TaskCaller,
    op: Op,
    target: Option<&Task>,
) -> Result<(), String> {
    match role_of(file, caller) {
        Role::Top => {}
        Role::Worker(id) => {
            return Err(format!(
                "workers can't create or manage tasks or start agents (this agent works on task {id}); \
                 finish your problem and say what's left in your handoff note"
            ));
        }
        Role::LaneAgent(lane) => {
            return Err(format!(
                "lane agents can't create or manage tasks (this one runs in lane {lane:?}, which is no task's \
                 coordinator); only people, the main chat and coordinators can"
            ));
        }
        Role::Coordinator(id) => match (op, target) {
            (Op::New, _) => {
                return Err(format!(
                    "coordinators can't create root tasks; split your own task with `pons task split {id}`"
                ));
            }
            (Op::Split { coordinators: true }, _) => {
                return Err("coordinators may only start workers, not other coordinators".into());
            }
            (Op::Split { .. }, Some(t)) if t.id != id => {
                return Err(format!(
                    "a coordinator may only split its own task ({id}), not {}",
                    t.id
                ));
            }
            (Op::Manage, Some(t)) if !file.subtree(&id).contains(&t.id) => {
                return Err(format!(
                    "task {} isn't under your task ({id}); coordinators only manage their own sub-tasks",
                    t.id
                ));
            }
            _ => {}
        },
    }
    if let (Op::Split { coordinators }, Some(parent)) = (op, target) {
        if parent.kind == TaskKind::Worker {
            return Err(format!(
                "task {} is a worker; workers can't have sub-tasks",
                parent.id
            ));
        }
        if parent.layer >= MAX_LAYER {
            return Err(format!(
                "task {} is at layer {}; the tree is at most {MAX_LAYER} agent layers deep",
                parent.id, parent.layer
            ));
        }
        if coordinators && parent.kind != TaskKind::Root {
            return Err(format!(
                "only a root task can have coordinators (task {} is a {}); coordinators start only workers",
                parent.id,
                parent.kind.as_str()
            ));
        }
        if parent.status == TaskStatus::Landed {
            return Err(format!("task {} has already landed", parent.id));
        }
    }
    Ok(())
}

/// Refuse `pons agent start` from an agent in a task: workers can't start
/// agents, and coordinators start workers only through `pons task split`
/// (so the tree stays the record of who runs what). Lanes outside tasks are
/// unaffected.
pub fn check_agent_start(repo: &Path, from_lane: Option<&str>) -> Result<(), String> {
    let Some(lane) = from_lane.filter(|l| !l.trim().is_empty()) else {
        return Ok(());
    };
    let Ok(root) = root_of(repo) else {
        return Ok(());
    };
    let file = read_file(&root)?;
    match role_of(
        &file,
        &TaskCaller {
            actor: None,
            from_lane: Some(lane.to_owned()),
        },
    ) {
        Role::Worker(id) => Err(format!(
            "workers can't start agents (this agent works on task {id})"
        )),
        Role::Coordinator(id) => Err(format!(
            "coordinators start workers with `pons task split {id}` (pons_task_split), not `pons agent start`"
        )),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Status derivation

/// What derivation looks at, gathered once per refresh.
#[derive(Debug, Default)]
pub(crate) struct Facts {
    /// Each lane's latest agent run.
    runs: HashMap<String, AgentRun>,
    /// Lanes that exist, with their status ("open", "landed", "abandoned").
    lanes: HashMap<String, String>,
}

impl Facts {
    async fn gather(root: &Path) -> Facts {
        let mut runs = HashMap::new();
        // Newest first: keep each lane's latest.
        for run in crate::agent_list(Some(root)).unwrap_or_default() {
            runs.entry(run.lane.clone()).or_insert(run);
        }
        let lanes = match dispatch(root, Request::Lanes).await {
            Ok(value) => value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| {
                    Some((
                        l["name"].as_str()?.to_owned(),
                        l["status"].as_str().unwrap_or("open").to_owned(),
                    ))
                })
                .collect(),
            Err(_) => HashMap::new(),
        };
        Facts { runs, lanes }
    }
}

/// A derived status: (status, step, reason).
type Derived = (TaskStatus, Option<String>, Option<String>);

fn run_failure(run: &AgentRun) -> String {
    match run.exit_code {
        Some(code) => format!(
            "the {} agent in lane {} exited with {code}",
            run.agent, run.lane
        ),
        None => format!("the {} agent in lane {} was stopped", run.agent, run.lane),
    }
}

/// The status of an agent working in `lane` as `step`.
fn lane_status(facts: &Facts, lane: &str, step: &str) -> Derived {
    let step = Some(step.to_owned());
    if facts.lanes.get(lane).is_some_and(|s| s == "landed") {
        return (TaskStatus::Landed, None, None);
    }
    match facts.runs.get(lane) {
        Some(run) if run.running => (TaskStatus::Running, step, None),
        Some(run) if run.exit_code == Some(0) => (TaskStatus::Done, None, None),
        Some(run) => (TaskStatus::Failed, step, Some(run_failure(run))),
        None if !facts.lanes.contains_key(lane) => (
            TaskStatus::Failed,
            step,
            Some(format!("lane {lane} is gone")),
        ),
        None => (TaskStatus::Planning, None, None),
    }
}

/// Derive one task's status from its children's (already derived) statuses
/// and the facts. Pure, so the rules are unit-testable.
pub(crate) fn derive(task: &Task, children: &[&Task], facts: &Facts) -> Derived {
    if task.landed_at.is_some() {
        return (TaskStatus::Landed, None, None);
    }
    if let Some(mark) = &task.mark {
        return (mark.status, None, mark.reason.clone());
    }
    // Its own work: an agent Pons started (every task below the root; its
    // subscription may be left to the agent settings), or the root's own
    // lane.
    let own: Option<Derived> = match (task.kind, &task.lane) {
        (TaskKind::Coordinator | TaskKind::Worker, Some(lane)) => Some(lane_status(
            facts,
            lane,
            if task.kind == TaskKind::Coordinator {
                "planning"
            } else {
                "coder"
            },
        )),
        _ => None,
    };
    if children.is_empty() {
        let own = match own {
            Some(own) => own,
            None => match &task.lane {
                // The main chat works in its own lane: running until it says
                // it's done (`pons task step <id> --done`).
                Some(lane) if facts.lanes.get(lane).is_some_and(|s| s == "landed") => {
                    (TaskStatus::Landed, None, None)
                }
                Some(_) => (TaskStatus::Running, Some("coder".into()), None),
                None => (TaskStatus::Planning, Some("planning".into()), None),
            },
        };
        // A coordinator that finished without splitting has nothing to land.
        if task.kind == TaskKind::Coordinator && own.0 == TaskStatus::Running {
            return (TaskStatus::Planning, Some("planning".into()), None);
        }
        return match own.0 {
            TaskStatus::Done | TaskStatus::Ready => steps_status(task, facts),
            _ => own,
        };
    }
    if children.iter().all(|c| c.status == TaskStatus::Landed) {
        return (TaskStatus::Landed, None, None);
    }
    if children.iter().any(|c| {
        matches!(
            c.status,
            TaskStatus::Running | TaskStatus::Planning | TaskStatus::Ready
        )
    }) {
        return (TaskStatus::Running, Some("subtasks".into()), None);
    }
    if let Some(failed) = children.iter().find(|c| c.status == TaskStatus::Failed) {
        let hint = if failed.kind == TaskKind::Worker && failed.attempt() < failed.max_attempts {
            format!("; retry it with `pons task retry {}`", failed.id)
        } else {
            String::new()
        };
        return (
            TaskStatus::Failed,
            Some("subtasks".into()),
            Some(format!(
                "sub-task {} failed: {}{hint}",
                failed.id,
                failed
                    .reason
                    .clone()
                    .unwrap_or_else(|| "no reason recorded".into())
            )),
        );
    }
    // Every sub-task is done (or landed): the task-level steps.
    steps_status(task, facts)
}

/// After the work is done: the task-level steps in order.
fn steps_status(task: &Task, facts: &Facts) -> Derived {
    // The latest run of each role.
    let mut latest: BTreeMap<&str, &StepRun> = BTreeMap::new();
    for run in &task.step_runs {
        latest.insert(run.role.as_str(), run);
    }
    for role in &task.steps {
        let Some(step) = latest.get(role.as_str()) else {
            return (TaskStatus::Ready, Some(role.clone()), None);
        };
        let run = facts
            .runs
            .get(&step.lane)
            .filter(|r| r.id == step.run_id || r.started_at >= step.started_at);
        match run {
            Some(r) if r.running => return (TaskStatus::Running, Some(role.clone()), None),
            Some(r) if r.exit_code == Some(0) => continue,
            Some(r) => {
                return (TaskStatus::Failed, Some(role.clone()), Some(run_failure(r)));
            }
            // The run's record is gone (lane removed): treat it as not run.
            None => return (TaskStatus::Ready, Some(role.clone()), None),
        }
    }
    // Steps started by hand that aren't in `steps` still count while running.
    if let Some(step) = task.step_runs.last()
        && let Some(r) = facts.runs.get(&step.lane)
        && r.running
    {
        return (TaskStatus::Running, Some(step.role.clone()), None);
    }
    (TaskStatus::Done, None, None)
}

/// Re-derive every task, children before parents, and store what changed.
/// Returns the tasks whose status, step or reason changed, as they are now.
fn apply(file: &mut TasksFile, facts: &Facts) -> Vec<Task> {
    // Deepest first, so parents see their children's new statuses.
    let mut order: Vec<usize> = (0..file.tasks.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(file.tasks[i].layer));
    let mut changed = Vec::new();
    for i in order {
        let task = &file.tasks[i];
        let children = file.children(&task.id);
        let (status, step, reason) = derive(task, &children, facts);
        let task = &mut file.tasks[i];
        if task.status != status || task.step != step || task.reason != reason {
            task.status = status;
            task.step = step;
            task.reason = reason;
            task.updated_at = now();
            changed.push(task.clone());
        }
    }
    changed
}

/// Bring every task's status up to date from lanes and agent runs. Returns
/// the tasks that changed.
pub async fn refresh(repo: &Path) -> Result<Vec<Task>, String> {
    let root = root_of(repo)?;
    if !tasks_path(&root).exists() {
        return Ok(Vec::new());
    }
    let facts = Facts::gather(&root).await;
    update(&root, |file| Ok(apply(file, &facts)))
}

/// Each task's id, goal, status and step, for notifications.
pub(crate) async fn states(repo: &Path) -> Vec<pons_core::notify::TaskState> {
    let _ = refresh(repo).await;
    let Ok(root) = root_of(repo) else {
        return Vec::new();
    };
    read_file(&root)
        .map(|f| {
            f.tasks
                .iter()
                .map(|t| pons_core::notify::TaskState {
                    id: t.id.clone(),
                    goal: t.goal.clone(),
                    status: t.status.as_str().to_owned(),
                    step: t.step.clone(),
                    lane: t.lane.clone(),
                    parent: t.parent.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Views

/// A task with what a caller needs to act on it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskView {
    #[serde(flatten)]
    pub task: Task,
    /// The current attempt (0 before the first).
    pub attempt: u32,
    /// A failed worker with attempts left.
    pub can_retry: bool,
    /// The task-level step that can start now, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    /// Whether `pons task land` would try now.
    pub can_land: bool,
    /// The sub-tasks, as views.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskView>,
    /// Things worth knowing (soft caps, superseded lanes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn view(file: &TasksFile, task: &Task) -> TaskView {
    let children: Vec<TaskView> = file
        .children(&task.id)
        .into_iter()
        .map(|c| view(file, c))
        .collect();
    TaskView {
        attempt: task.attempt(),
        can_retry: task.status == TaskStatus::Failed
            && task.kind == TaskKind::Worker
            && task.attempt() < task.max_attempts,
        next_step: (task.status == TaskStatus::Ready)
            .then(|| task.step.clone())
            .flatten(),
        can_land: matches!(task.status, TaskStatus::Done | TaskStatus::Ready),
        tasks: children,
        warnings: Vec::new(),
        task: task.clone(),
    }
}

/// One stored task as last derived (no refresh), e.g. for permission
/// checks.
pub fn task_get(repo: &Path, id: &str) -> Result<Task, String> {
    let root = root_of(repo)?;
    read_file(&root)?.get(id).cloned()
}

/// `pons task tree`: every root task with its sub-tasks, newest first.
pub async fn task_tree(repo: &Path) -> Result<Vec<TaskView>, String> {
    let root = root_of(repo)?;
    refresh(&root).await?;
    let file = read_file(&root)?;
    let mut roots: Vec<&Task> = file.tasks.iter().filter(|t| t.parent.is_none()).collect();
    roots.sort_by_key(|t| std::cmp::Reverse(t.created_at));
    Ok(roots.into_iter().map(|t| view(&file, t)).collect())
}

/// `pons task status <id>`: one task with its sub-tasks.
pub async fn task_status(repo: &Path, id: &str) -> Result<TaskView, String> {
    let root = root_of(repo)?;
    refresh(&root).await?;
    let file = read_file(&root)?;
    Ok(view(&file, file.get(id)?))
}

async fn view_of(root: &Path, id: &str, warnings: Vec<String>) -> Result<TaskView, String> {
    let mut v = task_status(root, id).await?;
    v.warnings = warnings;
    Ok(v)
}

// ---------------------------------------------------------------------------
// Creating tasks

/// `pons task new`: a root task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskNewOptions {
    pub goal: String,
    /// The root's own lane (the main chat works there): an existing lane is
    /// attached, a new name creates it.
    #[serde(default)]
    pub lane: Option<String>,
    /// Task-level steps once its sub-tasks are done ("tester", "reviewer").
    #[serde(default)]
    pub steps: Vec<String>,
    /// Attempts per problem in this tree (default: the agent settings'
    /// `max_attempts`, 2).
    #[serde(default)]
    pub max_attempts: Option<u32>,
    /// Soft cap on concurrent agents while this tree runs.
    #[serde(default)]
    pub max_agents: Option<u32>,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub caller: TaskCaller,
}

fn check_steps(steps: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for step in steps {
        let step = step.trim().to_ascii_lowercase();
        if !TASK_STEP_ROLES.contains(&step.as_str()) {
            return Err(format!(
                "unknown task step {step:?} (use {})",
                TASK_STEP_ROLES.join(" or ")
            ));
        }
        if !out.contains(&step) {
            out.push(step);
        }
    }
    Ok(out)
}

/// Create a root task (layer 1), owned by the caller (a person or the main
/// chat).
pub async fn task_new(repo: &Path, options: &TaskNewOptions) -> Result<TaskView, String> {
    let root = root_of(repo)?;
    let goal = options.goal.trim();
    if goal.is_empty() {
        return Err("a task needs a goal".into());
    }
    let steps = check_steps(&options.steps)?;
    if options.max_attempts == Some(0) {
        return Err("max attempts must be at least 1".into());
    }
    check_rules(&read_file(&root)?, &options.caller, Op::New, None)?;
    let max_attempts = match options.max_attempts {
        Some(n) => n,
        None => crate::agent_options::agent_settings(Some(&root))
            .map(|s| s.max_attempts)
            .unwrap_or(DEFAULT_MAX_ATTEMPTS)
            .max(1),
    };
    let actor = options.caller.actor();
    if let Some(lane) = &options.lane {
        let exists = dispatch(&root, Request::Status { lane: lane.clone() })
            .await
            .is_ok();
        if !exists {
            dispatch(
                &root,
                Request::LaneNew {
                    name: lane.clone(),
                    intent: short_intent(goal),
                    actor: actor.clone(),
                    thread: pons_core::thread_from_env(),
                    scope: options.scope.clone(),
                    exclusive: false,
                    issue: None,
                },
            )
            .await?;
        }
    }
    let id = update(&root, |file| {
        check_rules(file, &options.caller, Op::New, None)?;
        if let Some(lane) = &options.lane
            && let Some(other) = file.tasks.iter().find(|t| t.owns_lane(lane))
        {
            return Err(format!(
                "lane {lane:?} already belongs to task {}",
                other.id
            ));
        }
        let id = file.new_id();
        let at = now();
        file.tasks.push(Task {
            id: id.clone(),
            goal: goal.to_owned(),
            parent: None,
            layer: 1,
            kind: TaskKind::Root,
            lane: options.lane.clone(),
            agent: None,
            model: None,
            effort: None,
            tier: None,
            scope: options.scope.clone(),
            steps,
            step_runs: Vec::new(),
            combined_lane: None,
            attempts: Vec::new(),
            max_attempts,
            max_agents: options.max_agents,
            status: TaskStatus::Planning,
            step: None,
            reason: None,
            mark: None,
            set: None,
            landed_at: None,
            created_at: at,
            updated_at: at,
            created_by: actor.clone(),
        });
        Ok(id)
    })?;
    view_of(&root, &id, Vec::new()).await
}

/// One sub-task to create in [`task_split`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubTaskSpec {
    pub goal: String,
    /// A coordinator (it splits its sub-task across its own workers)
    /// instead of a worker. Only under a root task.
    #[serde(default)]
    pub coordinator: bool,
    /// Lane name (default: the task's id).
    #[serde(default)]
    pub lane: Option<String>,
    /// Path globs the lane may change (default: the parent's scope).
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub exclusive: bool,
    /// Task-level steps for a coordinator's sub-task.
    #[serde(default)]
    pub steps: Vec<String>,
}

/// `pons task split`: sub-tasks of a task, each with an agent started.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskSplitOptions {
    pub tasks: Vec<SubTaskSpec>,
    /// "claude" or "codex"; None: the agent settings (#90) pick one per
    /// sub-task, with the model and effort for its role.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// low, medium, high, xhigh or max; None: the settings' default.
    #[serde(default)]
    pub effort: Option<String>,
    /// A worker tier (#90); recorded on the sub-tasks.
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub caller: TaskCaller,
}

/// Result of [`task_split`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSplit {
    /// The parent, with its sub-tasks.
    pub task: TaskView,
    /// The agents started, one per new sub-task.
    pub runs: Vec<AgentRun>,
    /// Soft-cap warnings and the like.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A warning when starting `n` more agents goes past the tree's soft cap
/// (or `$PONS_MAX_AGENTS`). Never refuses.
fn soft_cap_warning(file: &TasksFile, root: &Path, task_id: &str, n: usize) -> Option<String> {
    let cap = file
        .root_of(task_id)
        .and_then(|t| t.max_agents)
        .or_else(|| {
            std::env::var("PONS_MAX_AGENTS")
                .ok()
                .and_then(|v| v.trim().parse().ok())
        })?;
    let running = crate::agent_list(Some(root))
        .unwrap_or_default()
        .iter()
        .filter(|r| r.running)
        .count();
    (running + n > cap as usize).then(|| {
        format!(
            "{} agents will be running in this repo, past the soft cap of {cap}; starting anyway \
             (wait for some to finish before starting more)",
            running + n
        )
    })
}

/// The main chat's sizing rules (#82), shortened for a coordinator.
pub const COORDINATOR_RULES: &str = "\n\nRules:\n\
- Size first: state your plan (problems, one line each, and who does what) before splitting. \
Use as few workers as the job needs; don't split what one worker can do.\n\
- Workers can't start agents or create tasks; you start only workers, never coordinators.\n\
- Pick a model and effort per worker from `pons_agent_options`: cheap and fast (small model, low \
effort) for simple or mechanical problems, the strongest model with high effort for hard ones. \
Pass `agent`, `model` and `effort` to pons_task_split / pons_task_retry.\n\
- A failed worker gets a retry (attempt B, a fresh lane) with `pons task retry <id>` while it has \
attempts left (default 2); past the cap, stop and report instead of retrying.\n\
- If a result carries `warnings` (a soft cap on running agents), mention it in your report and \
hold back on starting more until some finish. The soft cap never blocks you.";

/// Add an agent start's warnings (the agent settings' soft cap, a busy
/// subscription) to a result's, once each, so the caller sees them.
fn lift_warnings(warnings: &mut Vec<String>, run: &AgentRun) {
    for w in &run.warnings {
        if !warnings.contains(w) {
            warnings.push(w.clone());
        }
    }
}

fn worker_prompt(file: &TasksFile, task: &Task, previous_failure: Option<&str>) -> String {
    let mut text = task.goal.clone();
    let parent = task.parent.as_deref().and_then(|p| file.get(p).ok());
    match task.kind {
        TaskKind::Coordinator => {
            text.push_str(&format!(
                "\n\nYou are the coordinator of Pons task {id}. Split it into problems and start one worker \
                 for each with `pons task split {id} -g \"<goal>\"` (MCP: pons_task_split with task=\"{id}\"); \
                 workers get their own lanes. Watch them with `pons task status {id}`, retry a failed worker \
                 with `pons task retry <id>`, run the task-level steps with `pons task step {id}` once every \
                 sub-task is done, then land the whole task as one unit with `pons task land {id}` and report \
                 back. You may only start workers; you don't write the code yourself.{rules}",
                id = task.id,
                rules = COORDINATOR_RULES
            ));
        }
        _ => {
            text.push_str(&format!(
                "\n\nThis is Pons task {} (a worker). Workers don't start agents or create tasks: do this \
                 problem in your lane only.",
                task.id
            ));
        }
    }
    if let Some(parent) = parent {
        text.push_str(&format!(
            " It is part of task {}: {}.",
            parent.id,
            parent.goal.lines().next().unwrap_or("")
        ));
    }
    if let Some(failure) = previous_failure {
        text.push_str(&format!(
            "\n\nThis is attempt {} at this problem. The previous attempt failed: {failure}\n\
             Start fresh; avoid what went wrong.",
            task.attempt() + 1
        ));
    }
    text
}

/// Start an agent on `task` in a new lane `lane` (a new attempt).
async fn start_attempt(
    root: &Path,
    file: &TasksFile,
    task: &Task,
    lane: &str,
    previous_failure: Option<&str>,
) -> Result<AgentRun, String> {
    let body = worker_prompt(file, task, previous_failure);
    // The lane's intent is the goal; the prompt adds the task context. No
    // agent named: the agent settings (#90) pick the subscription, model
    // and effort for the task's role.
    let role = match task.kind {
        TaskKind::Coordinator => "coordinator",
        _ => "worker",
    };
    let run = crate::agent_start_with(
        root,
        &crate::AgentStartOptions {
            lane: lane.to_owned(),
            task: body,
            agent: task.agent.clone().unwrap_or_default(),
            model: task.model.clone(),
            effort: task.effort.clone(),
            scope: task.scope.clone(),
            exclusive: false,
            issue: None,
            role: Some(role.to_owned()),
            tier: task.tier.clone(),
            ..Default::default()
        },
    )
    .await?;
    let _ = dispatch(
        root,
        Request::LaneDescribe {
            lane: lane.to_owned(),
            intent: short_intent(&task.goal),
        },
    )
    .await;
    Ok(run)
}

/// Split a task into sub-tasks and start an agent on each: workers (a lane
/// each) or, under a root, coordinators. Enforces the depth and caller
/// rules first; nothing is created if they refuse.
pub async fn task_split(
    repo: &Path,
    id: &str,
    options: &TaskSplitOptions,
) -> Result<TaskSplit, String> {
    let root = root_of(repo)?;
    if options.tasks.is_empty() {
        return Err("give at least one sub-task goal".into());
    }
    if options.tasks.iter().any(|t| t.goal.trim().is_empty()) {
        return Err("every sub-task needs a goal".into());
    }
    // No agent named: the agent settings pick one per sub-task.
    let agent = options
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned);
    if let Some(agent) = &agent
        && !matches!(agent.as_str(), "claude" | "codex")
    {
        return Err(format!(
            "unknown agent {agent:?} (use \"claude\" or \"codex\")"
        ));
    }
    for spec in &options.tasks {
        check_steps(&spec.steps)?;
        if !spec.steps.is_empty() && !spec.coordinator {
            return Err(
                "task-level steps belong to tasks with sub-tasks (coordinators); a worker is one lane".into(),
            );
        }
    }
    let coordinators = options.tasks.iter().any(|t| t.coordinator);
    let actor = options.caller.actor();
    // Record the sub-tasks first (under the lock, rules checked again), then
    // start their agents.
    let (parent_id, created, warning) = update(&root, |file| {
        let parent = file.get(id)?.clone();
        check_rules(
            file,
            &options.caller,
            Op::Split { coordinators },
            Some(&parent),
        )?;
        let warning = soft_cap_warning(file, &root, &parent.id, options.tasks.len());
        let mut created = Vec::new();
        for spec in &options.tasks {
            let child_id = file.new_id();
            let lane = spec.lane.clone().unwrap_or_else(|| child_id.clone());
            pons_core::validate_lane_name(&lane).map_err(|e| e.0)?;
            if let Some(other) = file.tasks.iter().find(|t| t.owns_lane(&lane)) {
                return Err(format!(
                    "lane {lane:?} already belongs to task {}",
                    other.id
                ));
            }
            let at = now();
            let task = Task {
                id: child_id.clone(),
                goal: spec.goal.trim().to_owned(),
                parent: Some(parent.id.clone()),
                layer: parent.layer + 1,
                kind: if spec.coordinator {
                    TaskKind::Coordinator
                } else {
                    TaskKind::Worker
                },
                lane: Some(lane),
                agent: agent.clone(),
                model: options.model.clone(),
                effort: options.effort.clone(),
                tier: options.tier.clone(),
                scope: if spec.scope.is_empty() {
                    parent.scope.clone()
                } else {
                    spec.scope.clone()
                },
                steps: check_steps(&spec.steps)?,
                step_runs: Vec::new(),
                combined_lane: None,
                attempts: Vec::new(),
                max_attempts: parent.max_attempts,
                max_agents: None,
                status: TaskStatus::Planning,
                step: None,
                reason: None,
                mark: None,
                set: None,
                landed_at: None,
                created_at: at,
                updated_at: at,
                created_by: actor.clone(),
            };
            file.tasks.push(task.clone());
            created.push(task);
        }
        // Splitting a task that was marked done reopens it.
        file.get_mut(&parent.id)?.mark = None;
        Ok((parent.id, created, warning))
    })?;
    let mut runs = Vec::new();
    let mut warnings: Vec<String> = warning.into_iter().collect();
    for task in &created {
        let lane = task.lane.clone().expect("sub-tasks have lanes");
        let file = read_file(&root)?;
        match start_attempt(&root, &file, task, &lane, None).await {
            Ok(run) => {
                let run_id = run.id.clone();
                update(&root, |file| {
                    let t = file.get_mut(&task.id)?;
                    t.attempts.push(Attempt {
                        n: 1,
                        lane: lane.clone(),
                        run_id: Some(run_id),
                        started_at: now(),
                        previous_failure: None,
                    });
                    Ok(())
                })?;
                lift_warnings(&mut warnings, &run);
                runs.push(run);
            }
            Err(e) => {
                // Keep the record (it shows as failed) so it can be retried.
                update(&root, |file| {
                    let t = file.get_mut(&task.id)?;
                    t.mark = Some(TaskMark {
                        status: TaskStatus::Failed,
                        reason: Some(format!("couldn't start its agent: {e}")),
                        by: "pons".into(),
                        at: now(),
                    });
                    Ok(())
                })?;
                warnings.push(format!("task {}: couldn't start its agent: {e}", task.id));
            }
        }
    }
    let task = view_of(&root, &parent_id, Vec::new()).await?;
    Ok(TaskSplit {
        task,
        runs,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Retrying

/// `pons task retry`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskRetryOptions {
    /// What failed, in words, for the fresh agent (default: the recorded
    /// failure, the failed agent's last answer and its handoff note).
    #[serde(default)]
    pub reason: Option<String>,
    /// Override the agent, model or effort for the new attempt.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub caller: TaskCaller,
}

/// Result of [`task_retry`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRetried {
    pub task: TaskView,
    pub run: AgentRun,
    /// The failed attempt's lane, kept for reference.
    pub previous_lane: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The lane for attempt `n`: `<lane>-b`, `<lane>-c`, ...
fn attempt_lane(first: &str, n: u32) -> String {
    if n <= 1 {
        return first.to_owned();
    }
    let letter = (b'a' + ((n - 1) % 26) as u8) as char;
    format!("{first}-{letter}")
}

/// What failed in a lane, for the next attempt's prompt.
async fn failure_summary(root: &Path, task: &Task, lane: &str) -> String {
    let mut parts = vec![
        task.reason
            .clone()
            .unwrap_or_else(|| "it didn't finish".into()),
    ];
    if let Ok(log) = crate::agent_log(root, lane, 4096)
        && let Some(answer) = log.answer
    {
        parts.push(format!("Its last answer: {}", answer.trim()));
    }
    if let Ok(view) = dispatch(
        root,
        Request::Status {
            lane: lane.to_owned(),
        },
    )
    .await
    .and_then(decode::<LaneView>)
        && let Some(note) = view.note
    {
        parts.push(format!("Its handoff note: {}", note.text.trim()));
    }
    parts.join("\n")
}

/// Start attempt B (C, ...) of a failed worker: a fresh lane like the
/// failed one (same goal and scope, from trunk) and a fresh agent told what
/// failed. The failed lane is kept. Refused past `max_attempts`.
pub async fn task_retry(
    repo: &Path,
    id: &str,
    options: &TaskRetryOptions,
) -> Result<TaskRetried, String> {
    let root = root_of(repo)?;
    refresh(&root).await?;
    let file = read_file(&root)?;
    let task = file.get(id)?.clone();
    check_rules(&file, &options.caller, Op::Manage, Some(&task))?;
    if task.kind == TaskKind::Root {
        return Err(format!(
            "task {} is a root task (the main chat's own); retry its sub-tasks instead",
            task.id
        ));
    }
    if task.status != TaskStatus::Failed {
        return Err(format!(
            "task {} is {}, not failed; only a failed task can be retried",
            task.id,
            task.status.as_str()
        ));
    }
    if task.attempt() >= task.max_attempts {
        return Err(format!(
            "task {} has used all {} attempts (the attempt cap: `max_attempts` in the agent settings, or \
             `--max-attempts` on the root task); split the problem differently, fix it by hand, or ask the person",
            task.id, task.max_attempts
        ));
    }
    let previous_lane = task.lane.clone().unwrap_or_else(|| task.id.clone());
    let first_lane = task
        .attempts
        .first()
        .map(|a| a.lane.clone())
        .unwrap_or_else(|| previous_lane.clone());
    let n = task.attempt() + 1;
    let lane = attempt_lane(&first_lane, n);
    let failure = match options.reason.as_deref().filter(|r| !r.trim().is_empty()) {
        Some(r) => r.trim().to_owned(),
        None => failure_summary(&root, &task, &previous_lane).await,
    };
    let mut next = task.clone();
    if let Some(agent) = &options.agent {
        next.agent = Some(agent.clone());
    }
    if options.model.is_some() {
        next.model = options.model.clone();
    }
    if options.effort.is_some() {
        next.effort = options.effort.clone();
    }
    let mut warnings: Vec<String> = soft_cap_warning(&file, &root, &task.id, 1)
        .into_iter()
        .collect();
    let run = start_attempt(&root, &file, &next, &lane, Some(&failure)).await?;
    lift_warnings(&mut warnings, &run);
    let run_id = run.id.clone();
    update(&root, |file| {
        let t = file.get_mut(&task.id)?;
        t.agent = next.agent.clone();
        t.model = next.model.clone();
        t.effort = next.effort.clone();
        t.lane = Some(lane.clone());
        t.mark = None;
        t.attempts.push(Attempt {
            n,
            lane: lane.clone(),
            run_id: Some(run_id),
            started_at: now(),
            previous_failure: Some(failure.clone()),
        });
        Ok(())
    })?;
    Ok(TaskRetried {
        task: view_of(&root, &task.id, Vec::new()).await?,
        run,
        previous_lane,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Task-level steps

/// `pons task step`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskStepOptions {
    /// The step to start ("tester", "reviewer"); default the next one.
    #[serde(default)]
    pub role: Option<String>,
    /// Instead of starting a step, mark the task done or failed by hand
    /// (work the main chat did itself, or a step's verdict).
    #[serde(default)]
    pub mark: Option<TaskStatus>,
    /// Why (with `mark`), or extra instructions for the step agent.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// A worker tier (#90), recorded with the step.
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub caller: TaskCaller,
}

/// Result of [`task_step`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStepped {
    pub task: TaskView,
    /// The step agent started, unless this was a mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<AgentRun>,
    /// The lane the step runs in (the combined lane for a split task).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// Lanes whose changes were combined into `lane`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub combined: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The lanes holding a task's result: its combined lane if it has one,
/// else its sub-tasks' results (recursively) plus its own lane. Landed
/// sub-tasks are already on trunk and left out.
fn result_lanes(file: &TasksFile, task: &Task, facts: Option<&Facts>) -> Vec<String> {
    if task.status == TaskStatus::Landed {
        return Vec::new();
    }
    if let Some(lane) = &task.combined_lane {
        return vec![lane.clone()];
    }
    let mut out = Vec::new();
    let children = file.children(&task.id);
    // A coordinator's own lane is where it planned; its result is its
    // workers'. A worker's or root's own lane holds work.
    if (task.kind != TaskKind::Coordinator || children.is_empty())
        && let Some(lane) = &task.lane
        && facts.is_none_or(|f| f.lanes.get(lane).is_some_and(|s| s == "open"))
    {
        out.push(lane.clone());
    }
    for child in children {
        for lane in result_lanes(file, child, facts) {
            if !out.contains(&lane) {
                out.push(lane);
            }
        }
    }
    out
}

/// Copy every source lane's changes into `target` (a fresh lane): files
/// added or modified are copied, deleted ones removed. Two lanes changing
/// the same file differently is refused. Each source is synced onto trunk
/// first, so copying a whole file doesn't undo trunk's newer changes.
async fn combine_into(root: &Path, target_path: &Path, sources: &[String]) -> Result<(), String> {
    let mut seen: HashMap<String, (String, Option<Vec<u8>>)> = HashMap::new();
    let mut plan: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for lane in sources {
        let synced = dispatch(
            root,
            Request::Sync {
                lane: Some(lane.clone()),
            },
        )
        .await
        .and_then(decode::<pons_engine::SyncOutcome>)?;
        if synced.has_conflict {
            return Err(format!(
                "lane {lane} conflicts with trunk after syncing; resolve it there first"
            ));
        }
        let view: LaneView = decode(dispatch(root, Request::Status { lane: lane.clone() }).await?)?;
        let lane_path = PathBuf::from(&view.lane.path);
        for change in &view.files {
            if change.kind == "conflict" {
                return Err(format!("lane {lane} has a conflict in {}", change.path));
            }
            let content = if change.kind == "deleted" {
                None
            } else {
                Some(
                    std::fs::read(lane_path.join(&change.path))
                        .map_err(|e| format!("reading {} in lane {lane}: {e}", change.path))?,
                )
            };
            if let Some((other, before)) = seen.get(&change.path) {
                if before != &content {
                    return Err(format!(
                        "lanes {other} and {lane} both change {} differently; reconcile them (or split \
                         the work by path with scopes) before the task-level steps",
                        change.path
                    ));
                }
                continue;
            }
            seen.insert(change.path.clone(), (lane.clone(), content.clone()));
            plan.push((PathBuf::from(&change.path), content));
        }
    }
    for (path, content) in plan {
        let dest = target_path.join(&path);
        match content {
            Some(bytes) => {
                if let Some(dir) = dest.parent() {
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
                }
                std::fs::write(&dest, bytes)
                    .map_err(|e| format!("writing {}: {e}", dest.display()))?;
            }
            None => {
                let _ = std::fs::remove_file(&dest);
            }
        }
    }
    Ok(())
}

fn step_prompt(file: &TasksFile, task: &Task, role: &str, extra: Option<&str>) -> String {
    let subtasks: Vec<String> = file
        .children(&task.id)
        .iter()
        .map(|c| format!("- {} {}", c.id, c.goal.lines().next().unwrap_or("")))
        .collect();
    let what = if subtasks.is_empty() {
        "the work in this lane".to_owned()
    } else {
        format!(
            "the combined result of its sub-tasks, already merged into this lane:\n{}",
            subtasks.join("\n")
        )
    };
    let job = match role {
        "tester" => {
            "You are the tester. Run the project's checks and tests, add tests for what's missing, and fix \
             what breaks. End with a clear verdict: PASS or FAIL and why."
        }
        "reviewer" => {
            "You are the reviewer. Read the whole change for correctness, clarity and fit with the codebase; \
             fix small problems yourself. End with a clear verdict: APPROVE or CHANGES NEEDED and why."
        }
        _ => "Finish the work.",
    };
    let mut text = format!(
        "Pons task {}: {}\n\nThis step works on {what}\n\n{job} You are a step agent: don't start agents or \
         create tasks.",
        task.id, task.goal
    );
    if let Some(extra) = extra.filter(|e| !e.trim().is_empty()) {
        text.push_str(&format!("\n\n{}", extra.trim()));
    }
    text
}

/// Start a task's next task-level step (tester, reviewer) on its result, or
/// mark it done/failed by hand. For a task with sub-tasks, every sub-task
/// must be done; the first step combines their lanes into one lane, where
/// every step agent then works.
pub async fn task_step(
    repo: &Path,
    id: &str,
    options: &TaskStepOptions,
) -> Result<TaskStepped, String> {
    let root = root_of(repo)?;
    refresh(&root).await?;
    let file = read_file(&root)?;
    let task = file.get(id)?.clone();
    check_rules(&file, &options.caller, Op::Manage, Some(&task))?;
    if task.status == TaskStatus::Landed {
        return Err(format!("task {} has already landed", task.id));
    }
    if let Some(mark) = options.mark {
        if !matches!(mark, TaskStatus::Done | TaskStatus::Failed) {
            return Err("a task can only be marked done or failed".into());
        }
        let by = options.caller.actor();
        update(&root, |file| {
            file.get_mut(&task.id)?.mark = Some(TaskMark {
                status: mark,
                reason: options.reason.clone(),
                by,
                at: now(),
            });
            Ok(())
        })?;
        return Ok(TaskStepped {
            task: view_of(&root, &task.id, Vec::new()).await?,
            run: None,
            lane: None,
            combined: Vec::new(),
            warnings: Vec::new(),
        });
    }
    let role = match &options.role {
        Some(r) => {
            let r = r.trim().to_ascii_lowercase();
            if !STEP_ROLES.contains(&r.as_str()) {
                return Err(format!(
                    "unknown step {r:?} (use {})",
                    STEP_ROLES.join(", ")
                ));
            }
            r
        }
        None => match (task.status, &task.step) {
            (TaskStatus::Ready, Some(next)) => next.clone(),
            _ if task.steps.is_empty() => {
                return Err(format!(
                    "task {} has no task-level steps; name one (tester or reviewer)",
                    task.id
                ));
            }
            _ => {
                return Err(format!(
                    "task {} is {}{}; its next step can start once its work is done",
                    task.id,
                    task.status.as_str(),
                    task.step
                        .as_deref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default()
                ));
            }
        },
    };
    let children = file.children(&task.id);
    if let Some(busy) = children
        .iter()
        .find(|c| !matches!(c.status, TaskStatus::Done | TaskStatus::Landed))
    {
        return Err(format!(
            "sub-task {} is {}; task-level steps run once every sub-task is done",
            busy.id,
            busy.status.as_str()
        ));
    }
    if task.status == TaskStatus::Running {
        return Err(format!(
            "task {} is still running ({}); wait for it to finish",
            task.id,
            task.step.as_deref().unwrap_or("working")
        ));
    }
    let facts = Facts::gather(&root).await;
    let actor = options.caller.actor();
    let mut combined = Vec::new();
    let lane = if children.is_empty() {
        task.lane.clone().ok_or_else(|| {
            format!(
                "task {} has no lane and no sub-tasks: nothing to run a step on",
                task.id
            )
        })?
    } else if let Some(lane) = task.combined_lane.clone() {
        lane
    } else {
        let sources = result_lanes(&file, &task, Some(&facts));
        if sources.is_empty() {
            return Err(format!(
                "task {} has no open lanes with work to combine",
                task.id
            ));
        }
        let name = format!("{}-combined", task.id);
        let view: LaneView = decode(
            dispatch(
                &root,
                Request::LaneNew {
                    name: name.clone(),
                    intent: short_intent(&task.goal),
                    actor: actor.clone(),
                    thread: pons_core::thread_from_env(),
                    scope: task.scope.clone(),
                    exclusive: false,
                    issue: None,
                },
            )
            .await?,
        )?;
        if let Err(e) = combine_into(&root, Path::new(&view.lane.path), &sources).await {
            let _ = dispatch(&root, Request::LaneRemove { lane: name.clone() }).await;
            return Err(e);
        }
        dispatch(
            &root,
            Request::Snapshot {
                lane: Some(name.clone()),
            },
        )
        .await?;
        update(&root, |file| {
            file.get_mut(&task.id)?.combined_lane = Some(name.clone());
            Ok(())
        })?;
        combined = sources;
        name
    };
    let mut warnings: Vec<String> = soft_cap_warning(&file, &root, &task.id, 1)
        .into_iter()
        .collect();
    let prompt = step_prompt(&file, &task, &role, options.reason.as_deref());
    // The step is the next agent in the lane's queue (#80): its role is a
    // queue step role, it runs as a worker, and the agent settings pick its
    // subscription, model and effort unless named. The lane is idle here
    // (the task isn't running), so it starts now.
    let started = crate::agent_start_queued(
        &root,
        &crate::AgentStartOptions {
            lane: lane.clone(),
            task: prompt,
            agent: options
                .agent
                .clone()
                .or_else(|| task.agent.clone())
                .unwrap_or_default(),
            model: options.model.clone().or_else(|| task.model.clone()),
            effort: options.effort.clone().or_else(|| task.effort.clone()),
            role: Some(role.clone()),
            tier: options.tier.clone().or_else(|| task.tier.clone()),
            queue: true,
            ..Default::default()
        },
    )
    .await?;
    let run = match started {
        crate::AgentStartResult { run: Some(run), .. } => run,
        crate::AgentStartResult { item, paused, .. } => {
            // Other agents wait in the lane (or its queue is paused): don't
            // leave the step queued behind them.
            if let Some(item) = item {
                let _ = crate::agent_unqueue(&root, &lane, &item.id);
            }
            return Err(match paused {
                Some(p) => format!(
                    "lane {lane}'s agent queue is paused ({}); resume it with `pons agent queue {lane} --resume` \
                     or clear it, then start the step again",
                    p.reason
                ),
                None => format!(
                    "lane {lane} has other agents queued (`pons agent queue {lane}`); start the step once they're done"
                ),
            });
        }
    };
    lift_warnings(&mut warnings, &run);
    let run_id = run.id.clone();
    update(&root, |file| {
        let t = file.get_mut(&task.id)?;
        t.mark = None;
        t.step_runs.push(StepRun {
            role: role.clone(),
            lane: lane.clone(),
            run_id,
            started_at: now(),
        });
        if !t.steps.contains(&role) && role != "coder" {
            t.steps.push(role.clone());
        }
        Ok(())
    })?;
    Ok(TaskStepped {
        task: view_of(&root, &task.id, Vec::new()).await?,
        run: Some(run),
        lane: Some(lane),
        combined,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Landing and removing

/// `pons task land`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskLandOptions {
    /// PR mode: open the pull request(s) now.
    pub publish: bool,
    #[serde(default)]
    pub caller: TaskCaller,
}

impl Default for TaskLandOptions {
    fn default() -> Self {
        Self {
            publish: true,
            caller: TaskCaller::default(),
        }
    }
}

/// Result of [`task_land`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskLanded {
    pub task: TaskView,
    /// The change set landing (all or nothing).
    pub landing: crate::SetLandOutcome,
    /// Sub-task lanes whose work landed through the combined lane, now
    /// removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_lanes: Vec<String>,
}

/// Land a task's result as one unit, through a change set: its combined
/// lane if a task-level step made one, else every sub-task lane (and its
/// own) together, all or nothing (synced, checked, rolled back on failure;
/// see `sets`). Refused while it or a sub-task is still working or failed.
pub async fn task_land(
    repo: &Path,
    id: &str,
    options: &TaskLandOptions,
) -> Result<TaskLanded, String> {
    let root = root_of(repo)?;
    refresh(&root).await?;
    let file = read_file(&root)?;
    let task = file.get(id)?.clone();
    check_rules(&file, &options.caller, Op::Manage, Some(&task))?;
    match task.status {
        TaskStatus::Done | TaskStatus::Ready => {}
        TaskStatus::Landed => return Err(format!("task {} has already landed", task.id)),
        other => {
            return Err(format!(
                "task {} is {}{}; it lands once it's done",
                task.id,
                other.as_str(),
                task.reason
                    .as_deref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            ));
        }
    }
    let facts = Facts::gather(&root).await;
    let lanes = result_lanes(&file, &task, Some(&facts));
    if lanes.is_empty() {
        return Err(format!("task {} has no open lanes to land", task.id));
    }
    let root_str = root.to_string_lossy().into_owned();
    let repo_name = pons_core::registry::list()
        .ok()
        .and_then(|repos| repos.into_iter().find(|r| r.path == root_str))
        .map(|r| r.name)
        .unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| root_str.clone())
        });
    // A previous attempt's open set is reused (its members refreshed).
    let set_id = match task
        .set
        .as_deref()
        .and_then(|s| sets::find(s).ok())
        .filter(|s| s.status == SetStatus::Open)
    {
        Some(set) => set.id,
        None => {
            let set = sets::create(ChangeSet {
                id: sets::new_id(),
                name: format!("task-{}-{}", task.id, &sets::new_id()[4..]),
                intent: task.goal.clone(),
                status: SetStatus::Open,
                created_at: now(),
                landed_at: None,
                members: Vec::new(),
            })?;
            set.id
        }
    };
    sets::update(&set_id, |s| {
        s.members = lanes
            .iter()
            .map(|lane| SetMember {
                repo: root_str.clone(),
                repo_name: repo_name.clone(),
                lane: lane.clone(),
                change_id: None,
                commit_id: None,
                pr_url: None,
            })
            .collect();
    })?;
    update(&root, |file| {
        file.get_mut(&task.id)?.set = Some(set_id.clone());
        Ok(())
    })?;
    let landing = crate::set_land(
        &set_id,
        &crate::SetLandOptions {
            publish: options.publish,
        },
    )
    .await?;
    let mut removed_lanes = Vec::new();
    if landing.landed {
        let at = now();
        let subtree = file.subtree(&task.id);
        update(&root, |file| {
            for id in &subtree {
                let t = file.get_mut(id)?;
                if t.landed_at.is_none() {
                    t.landed_at = Some(at);
                    t.set.get_or_insert_with(|| set_id.clone());
                }
            }
            Ok(())
        })?;
        // Work that landed through the combined lane: its sources are done.
        if task.combined_lane.is_some() {
            let mut sources = Vec::new();
            for child in file.children(&task.id) {
                sources.extend(result_lanes(&file, child, Some(&facts)));
            }
            for lane in sources {
                if dispatch(&root, Request::LaneRemove { lane: lane.clone() })
                    .await
                    .is_ok()
                {
                    removed_lanes.push(lane);
                }
            }
        }
    }
    Ok(TaskLanded {
        task: view_of(&root, &task.id, Vec::new()).await?,
        landing,
        removed_lanes,
    })
}

/// `pons task rm`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskRemoveOptions {
    /// Also stop the subtree's running agents.
    #[serde(default)]
    pub stop: bool,
    #[serde(default)]
    pub caller: TaskCaller,
}

/// Result of [`task_rm`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRemoved {
    /// The ids forgotten (the task and its sub-tasks).
    pub removed: Vec<String>,
    /// Lanes whose agents were stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<String>,
    /// The subtree's lanes, kept (remove them with `pons lane rm`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<String>,
}

/// Forget a task and its sub-tasks. Lanes and landings are kept; `stop`
/// stops their running agents first.
pub async fn task_rm(
    repo: &Path,
    id: &str,
    options: &TaskRemoveOptions,
) -> Result<TaskRemoved, String> {
    let root = root_of(repo)?;
    let file = read_file(&root)?;
    let task = file.get(id)?.clone();
    check_rules(&file, &options.caller, Op::Manage, Some(&task))?;
    if let Role::Coordinator(own) = role_of(&file, &options.caller)
        && own == task.id
    {
        return Err("a coordinator can't remove its own task".into());
    }
    let subtree = file.subtree(&task.id);
    let mut lanes: Vec<String> = Vec::new();
    for id in &subtree {
        let t = file.get(id)?;
        for lane in t
            .lane
            .iter()
            .chain(t.combined_lane.iter())
            .chain(t.attempts.iter().map(|a| &a.lane))
        {
            if !lanes.contains(lane) {
                lanes.push(lane.clone());
            }
        }
    }
    let mut stopped = Vec::new();
    if options.stop {
        let running: BTreeSet<String> = crate::agent_list(Some(&root))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.running)
            .map(|r| r.lane)
            .collect();
        for lane in lanes.iter().filter(|l| running.contains(*l)) {
            // Not removed while its agent may still be running.
            crate::agent_stop(&root, lane)?;
            stopped.push(lane.clone());
        }
    }
    update(&root, |file| {
        file.tasks.retain(|t| !subtree.contains(&t.id));
        Ok(())
    })?;
    Ok(TaskRemoved {
        removed: subtree,
        stopped,
        lanes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn task_instructions_are_private() {
        let root = crate::chat::tests::temp_home().join("repo-private-tasks");
        update(&root, |file| {
            file.tasks.push(task("t1", None, 0, TaskKind::Root));
            Ok(())
        })
        .unwrap();
        assert_eq!(read_file(&root).unwrap().tasks[0].goal, "goal t1");
        crate::chat::tests::assert_private(&tasks_path(&root));
    }

    fn task(id: &str, parent: Option<&str>, layer: u8, kind: TaskKind) -> Task {
        Task {
            id: id.into(),
            goal: format!("goal {id}"),
            parent: parent.map(str::to_owned),
            layer,
            kind,
            lane: (kind != TaskKind::Root).then(|| id.to_owned()),
            agent: (kind != TaskKind::Root).then(|| "claude".to_owned()),
            model: None,
            effort: None,
            tier: None,
            scope: Vec::new(),
            steps: Vec::new(),
            step_runs: Vec::new(),
            combined_lane: None,
            attempts: Vec::new(),
            max_attempts: 2,
            max_agents: None,
            status: TaskStatus::Planning,
            step: None,
            reason: None,
            mark: None,
            set: None,
            landed_at: None,
            created_at: 0,
            updated_at: 0,
            created_by: "human:me".into(),
        }
    }

    fn file(tasks: Vec<Task>) -> TasksFile {
        TasksFile {
            next_id: tasks.len() as u64,
            tasks,
        }
    }

    fn from(lane: &str) -> TaskCaller {
        TaskCaller {
            actor: None,
            from_lane: Some(lane.into()),
        }
    }

    fn run(lane: &str, running: bool, exit: Option<i32>) -> AgentRun {
        AgentRun {
            progress: Vec::new(),
            repo: "/r".into(),
            lane: lane.into(),
            lane_path: format!("/lanes/{lane}"),
            agent: "claude".into(),
            model: None,
            task: "t".into(),
            pid: 1,
            log: String::new(),
            started_at: 10,
            running,
            exit_code: exit,
            id: format!("run-{lane}"),
            kind: "task".into(),
            change_id: None,
            ended_at: None,
            duration_ms: None,
            usage: None,
            recorded: false,
            scope: Vec::new(),
            secrets: Vec::new(),
            scrubbed: false,
            session_id: None,
            effort: None,
            role: None,
            picked: None,
            warnings: Vec::new(),
            tier: None,
            continue_on_failure: false,
            queue_id: None,
            sandboxed: false,
            without_sandbox: false,
        }
    }

    fn facts(runs: Vec<AgentRun>, lanes: &[&str]) -> Facts {
        Facts {
            runs: runs.into_iter().map(|r| (r.lane.clone(), r)).collect(),
            lanes: lanes
                .iter()
                .map(|l| ((*l).to_owned(), "open".to_owned()))
                .collect(),
        }
    }

    #[test]
    fn ids_normalize() {
        assert_eq!(normalize_id("3"), "t3");
        assert_eq!(normalize_id("T12"), "t12");
        assert_eq!(normalize_id(" t4 "), "t4");
        assert_eq!(normalize_id("weird"), "weird");
        assert_eq!(attempt_lane("t3", 1), "t3");
        assert_eq!(attempt_lane("t3", 2), "t3-b");
        assert_eq!(attempt_lane("t3", 3), "t3-c");
    }

    #[test]
    fn coordinators_get_the_short_sizing_rules() {
        for rule in [
            "Size first",
            "you start only workers, never coordinators",
            "pons_agent_options",
            "`effort`",
            "attempt B",
            "past the cap, stop",
            "soft cap",
            "never blocks you",
        ] {
            assert!(COORDINATOR_RULES.contains(rule), "lacks {rule:?}");
        }
    }

    #[test]
    fn depth_is_capped_at_three_layers() {
        let f = file(vec![
            task("t1", None, 1, TaskKind::Root),
            task("t2", Some("t1"), 2, TaskKind::Coordinator),
            task("t3", Some("t2"), 3, TaskKind::Worker),
            task("t4", Some("t1"), 2, TaskKind::Worker),
        ]);
        let top = TaskCaller::default();
        let split = |c| Op::Split { coordinators: c };
        // Root → workers and root → coordinators are fine.
        assert!(check_rules(&f, &top, split(false), Some(f.get("t1").unwrap())).is_ok());
        assert!(check_rules(&f, &top, split(true), Some(f.get("t1").unwrap())).is_ok());
        // Coordinator → workers is fine; coordinator → coordinators isn't.
        assert!(check_rules(&f, &top, split(false), Some(f.get("t2").unwrap())).is_ok());
        let e = check_rules(&f, &top, split(true), Some(f.get("t2").unwrap())).unwrap_err();
        assert!(e.contains("only a root task"), "{e}");
        // Workers have no sub-tasks, at any layer.
        let e = check_rules(&f, &top, split(false), Some(f.get("t3").unwrap())).unwrap_err();
        assert!(e.contains("worker"), "{e}");
        let e = check_rules(&f, &top, split(false), Some(f.get("t4").unwrap())).unwrap_err();
        assert!(e.contains("worker"), "{e}");
        // Even a mislabelled layer-3 node can't go deeper.
        let mut deep = task("t9", Some("t2"), 3, TaskKind::Coordinator);
        deep.lane = Some("t9".into());
        let e = check_rules(&f, &top, split(false), Some(&deep)).unwrap_err();
        assert!(e.contains("at most 3"), "{e}");
    }

    #[test]
    fn callers_are_limited_by_their_place_in_the_tree() {
        let f = file(vec![
            task("t1", None, 1, TaskKind::Root),
            task("t2", Some("t1"), 2, TaskKind::Coordinator),
            task("t3", Some("t2"), 3, TaskKind::Worker),
            task("t4", Some("t1"), 2, TaskKind::Coordinator),
        ]);
        let split = Op::Split {
            coordinators: false,
        };
        // A worker can't create anything, or start agents.
        let e = check_rules(&f, &from("t3"), Op::New, None).unwrap_err();
        assert!(e.contains("workers can't"), "{e}");
        let e = check_rules(&f, &from("t3"), split, Some(f.get("t3").unwrap())).unwrap_err();
        assert!(e.contains("workers can't"), "{e}");
        // A lane agent outside the tree can't either.
        let e = check_rules(&f, &from("elsewhere"), Op::New, None).unwrap_err();
        assert!(e.contains("lane agents can't"), "{e}");
        // A coordinator splits only its own task, into workers.
        assert!(check_rules(&f, &from("t2"), split, Some(f.get("t2").unwrap())).is_ok());
        let e = check_rules(&f, &from("t2"), split, Some(f.get("t4").unwrap())).unwrap_err();
        assert!(e.contains("only split its own"), "{e}");
        let e = check_rules(
            &f,
            &from("t2"),
            Op::Split { coordinators: true },
            Some(f.get("t2").unwrap()),
        )
        .unwrap_err();
        assert!(e.contains("only start workers"), "{e}");
        let e = check_rules(&f, &from("t2"), Op::New, None).unwrap_err();
        assert!(e.contains("root tasks"), "{e}");
        // ...and manages only its own subtree.
        assert!(check_rules(&f, &from("t2"), Op::Manage, Some(f.get("t3").unwrap())).is_ok());
        let e = check_rules(&f, &from("t2"), Op::Manage, Some(f.get("t1").unwrap())).unwrap_err();
        assert!(e.contains("isn't under your task"), "{e}");
        // A person or the main chat may do anything the depth rules allow.
        assert!(check_rules(&f, &TaskCaller::default(), Op::New, None).is_ok());
    }

    #[test]
    fn a_worker_follows_its_agent() {
        let w = task("t2", Some("t1"), 2, TaskKind::Worker);
        let d = |runs, lanes: &[&str]| derive(&w, &[], &facts(runs, lanes));
        assert_eq!(d(vec![], &["t2"]).0, TaskStatus::Planning);
        let (status, step, _) = d(vec![run("t2", true, None)], &["t2"]);
        assert_eq!(
            (status, step.as_deref()),
            (TaskStatus::Running, Some("coder"))
        );
        assert_eq!(
            d(vec![run("t2", false, Some(0))], &["t2"]).0,
            TaskStatus::Done
        );
        let (status, _, reason) = d(vec![run("t2", false, Some(3))], &["t2"]);
        assert_eq!(status, TaskStatus::Failed);
        assert!(reason.unwrap().contains("exited with 3"));
        let (status, _, reason) = d(vec![], &[]);
        assert_eq!(status, TaskStatus::Failed);
        assert!(reason.unwrap().contains("gone"));
        let mut landed = facts(vec![run("t2", false, Some(0))], &["t2"]);
        landed.lanes.insert("t2".into(), "landed".into());
        assert_eq!(derive(&w, &[], &landed).0, TaskStatus::Landed);
    }

    #[test]
    fn a_parent_follows_its_sub_tasks_then_its_steps() {
        let mut parent = task("t1", None, 1, TaskKind::Root);
        parent.steps = vec!["tester".into(), "reviewer".into()];
        let mut a = task("t2", Some("t1"), 2, TaskKind::Worker);
        let mut b = task("t3", Some("t1"), 2, TaskKind::Worker);
        let none = facts(vec![], &[]);

        a.status = TaskStatus::Running;
        b.status = TaskStatus::Done;
        let (s, step, _) = derive(&parent, &[&a, &b], &none);
        assert_eq!(
            (s, step.as_deref()),
            (TaskStatus::Running, Some("subtasks"))
        );

        a.status = TaskStatus::Failed;
        a.reason = Some("boom".into());
        a.attempts = vec![Attempt {
            n: 1,
            lane: "t2".into(),
            run_id: None,
            started_at: 0,
            previous_failure: None,
        }];
        let (s, _, reason) = derive(&parent, &[&a, &b], &none);
        assert_eq!(s, TaskStatus::Failed);
        let reason = reason.unwrap();
        assert!(reason.contains("t2 failed: boom"), "{reason}");
        assert!(reason.contains("pons task retry t2"), "{reason}");

        a.status = TaskStatus::Done;
        let (s, step, _) = derive(&parent, &[&a, &b], &none);
        assert_eq!((s, step.as_deref()), (TaskStatus::Ready, Some("tester")));

        // The tester runs in the combined lane, then passes: the reviewer is next.
        parent.combined_lane = Some("t1-combined".into());
        parent.step_runs.push(StepRun {
            role: "tester".into(),
            lane: "t1-combined".into(),
            run_id: "run-t1-combined".into(),
            started_at: 5,
        });
        let running = facts(vec![run("t1-combined", true, None)], &["t1-combined"]);
        let (s, step, _) = derive(&parent, &[&a, &b], &running);
        assert_eq!((s, step.as_deref()), (TaskStatus::Running, Some("tester")));
        let passed = facts(vec![run("t1-combined", false, Some(0))], &["t1-combined"]);
        let (s, step, _) = derive(&parent, &[&a, &b], &passed);
        assert_eq!((s, step.as_deref()), (TaskStatus::Ready, Some("reviewer")));
        let failed = facts(vec![run("t1-combined", false, Some(1))], &["t1-combined"]);
        assert_eq!(derive(&parent, &[&a, &b], &failed).0, TaskStatus::Failed);

        // Small task, no steps: done when the sub-tasks are.
        let small = task("t5", None, 1, TaskKind::Root);
        assert_eq!(derive(&small, &[&a, &b], &none).0, TaskStatus::Done);

        // All landed: landed.
        a.status = TaskStatus::Landed;
        b.status = TaskStatus::Landed;
        assert_eq!(derive(&small, &[&a, &b], &none).0, TaskStatus::Landed);
    }

    #[test]
    fn root_own_work_needs_a_mark_and_marks_win() {
        let mut root = task("t1", None, 1, TaskKind::Root);
        let none = facts(vec![], &["mine"]);
        assert_eq!(derive(&root, &[], &none).0, TaskStatus::Planning);
        root.lane = Some("mine".into());
        let (s, step, _) = derive(&root, &[], &none);
        assert_eq!((s, step.as_deref()), (TaskStatus::Running, Some("coder")));
        root.mark = Some(TaskMark {
            status: TaskStatus::Done,
            reason: None,
            by: "agent:main-chat".into(),
            at: 0,
        });
        assert_eq!(derive(&root, &[], &none).0, TaskStatus::Done);
        root.landed_at = Some(1);
        assert_eq!(derive(&root, &[], &none).0, TaskStatus::Landed);
    }

    #[test]
    fn refresh_derives_children_before_parents() {
        let mut f = file(vec![
            task("t1", None, 1, TaskKind::Root),
            task("t2", Some("t1"), 2, TaskKind::Coordinator),
            task("t3", Some("t2"), 3, TaskKind::Worker),
        ]);
        let all = facts(
            vec![run("t2", false, Some(0)), run("t3", false, Some(0))],
            &["t2", "t3"],
        );
        let changed = apply(&mut f, &all);
        assert_eq!(changed.len(), 3);
        assert!(
            f.tasks.iter().all(|t| t.status == TaskStatus::Done),
            "{:?}",
            f.tasks
        );
        // Nothing changes the second time.
        assert!(apply(&mut f, &all).is_empty());
        // The worker fails: everything above it fails too.
        let failed = facts(
            vec![run("t2", false, Some(0)), run("t3", false, Some(1))],
            &["t2", "t3"],
        );
        let changed: Vec<String> = apply(&mut f, &failed).into_iter().map(|t| t.id).collect();
        assert_eq!(changed, ["t3", "t2", "t1"]);
    }

    #[test]
    fn result_lanes_prefer_the_combined_lane() {
        let mut parent = task("t1", None, 1, TaskKind::Root);
        let f = file(vec![
            parent.clone(),
            task("t2", Some("t1"), 2, TaskKind::Worker),
            task("t3", Some("t1"), 2, TaskKind::Worker),
        ]);
        assert_eq!(result_lanes(&f, &parent, None), ["t2", "t3"]);
        parent.combined_lane = Some("t1-combined".into());
        assert_eq!(result_lanes(&f, &parent, None), ["t1-combined"]);
    }

    #[test]
    fn steps_are_checked() {
        assert_eq!(
            check_steps(&["Tester".into(), "reviewer".into(), "tester".into()]).unwrap(),
            ["tester", "reviewer"]
        );
        assert!(check_steps(&["coder".into()]).is_err());
    }
}
