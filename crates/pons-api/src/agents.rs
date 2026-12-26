//! Coding agents started by Pons: each gets its own lane and runs in the
//! background (Claude Code or Codex, non-interactive), so you can review and
//! land its work later like any other lane.
//!
//! Runs are tracked as JSON files in `~/.pons/agents/`, with the agent's
//! output in a log file next to them. Agents are ordinary processes, not
//! children of the daemon, so they keep running if the CLI or app exits.
//! When a new run starts in a lane that had one before, the earlier run's
//! files move to `~/.pons/agents/history/`.
//!
//! Claude Code runs with `--output-format stream-json` and Codex with
//! `--json`, so the log is one JSON event per line. [`agent_log`] renders it
//! as readable text; the raw log stays on disk. When a run has finished, its
//! tokens, cost and time are parsed from the log and recorded in the repo's
//! metadata against the change it worked on (see [`sync_runs`]), which is how
//! landings, reviews and `pons cost` know what a change cost.

mod codex_lane;
use crate::titles::short_intent;
pub use codex_lane::check_codex_lane_binding;
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pons_core::agent_settings::ApprovalMode;
use pons_core::broker::{self, Injection, SecretRef};
use pons_core::runs::{AgentRunRecord, RunUsage};
use pons_platform::process::{self, Background, Run, pid_alive};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Request, dispatch};

/// A coding agent run, as recorded when it started plus its live state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    /// Read-time progress, including queued steps; never persisted in run records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress: Vec<crate::progress::Progress>,
    /// The repo root.
    pub repo: String,
    pub lane: String,
    pub lane_path: String,
    /// "claude" or "codex".
    pub agent: String,
    pub model: Option<String>,
    pub task: String,
    pub pid: u32,
    /// The raw output (JSON events for claude and codex).
    pub log: String,
    /// Unix seconds.
    pub started_at: i64,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Unique id of this run.
    #[serde(default)]
    pub id: String,
    /// "task" (`pons agent start`) or "fix" (auto-fix after failing checks).
    #[serde(default = "task_kind")]
    pub kind: String,
    /// The lane's change when the run started; its cost is recorded against it.
    #[serde(default)]
    pub change_id: Option<String>,
    /// Unix seconds; set once the run has finished.
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Tokens and cost, once the run has finished (claude: tokens and USD;
    /// codex: tokens only).
    #[serde(default)]
    pub usage: Option<RunUsage>,
    /// Whether the finished run has been stored in the repo's metadata.
    #[serde(default)]
    pub recorded: bool,
    /// The lane's scope when the agent started; empty means unrestricted.
    #[serde(default)]
    pub scope: Vec<String>,
    /// Secrets injected as environment variables (names and versions, never
    /// values). A run whose version is older than the secret's is stale.
    #[serde(default)]
    pub secrets: Vec<SecretRef>,
    /// Whether injected values have been scrubbed from the finished raw log.
    #[serde(default)]
    pub scrubbed: bool,
    /// The Claude Code session this run started (`--session-id`) or resumed
    /// (`--resume`, a follow-up message; see `agent_chat`). None for codex.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The effort level it was started with (`--effort` for claude,
    /// `model_reasoning_effort` for codex); None is the CLI's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The role it was started with: an agent settings role (orchestrator,
    /// coordinator or worker, #90), or its step's role in the lane's agent
    /// queue (#80: `coder`, `tester`, `reviewer` or any other word; such
    /// steps serve as workers). Follow-up turns keep their step's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// How the subscription was picked, when Pons picked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<String>,
    /// Warnings from the agent settings when it started (soft cap, a
    /// subscription at its limit).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// The tier the step asked for (a name, recorded; agent settings
    /// presets pick models, #90).
    #[serde(default)]
    pub tier: Option<String>,
    /// When this step fails, the lane's agent queue starts the next step
    /// anyway instead of pausing.
    #[serde(default)]
    pub continue_on_failure: bool,
    /// The queued agent this run started from (`q<n>`), if any.
    #[serde(default)]
    pub queue_id: Option<String>,
    /// Whether it runs in Pons's sandbox (Settings › Agents). A Codex agent
    /// outside Full access keeps Codex's own instead.
    #[serde(default)]
    pub sandboxed: bool,
    /// Started outside the sandbox while agents run in one: the owner chose
    /// it for this run ([`AgentStartOptions::without_sandbox`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub without_sandbox: bool,
}

/// What a run is as a step of the lane's agent queue (#80).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub continue_on_failure: bool,
    #[serde(default)]
    pub queue_id: Option<String>,
}

impl Step {
    /// The step of a run (a follow-up continues its step).
    pub(crate) fn of(run: &AgentRun) -> Step {
        Step {
            role: run.role.clone(),
            tier: run.tier.clone(),
            continue_on_failure: run.continue_on_failure,
            queue_id: run.queue_id.clone(),
        }
    }
}

fn task_kind() -> String {
    "task".to_owned()
}

pub(crate) fn agents_dir() -> PathBuf {
    pons_core::registry::pons_home().join("agents")
}

pub(crate) fn history_dir() -> PathBuf {
    agents_dir().join("history")
}

pub(crate) fn key(repo: &str, lane: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    repo.hash(&mut h);
    format!("{:012x}-{lane}", h.finish() & 0xffff_ffff_ffff)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Wrap instructions with what every agent working in a lane needs to know:
/// where it is, the handoff note, and the lane's scope (empty means anything).
pub(crate) fn lane_prompt(body: &str, lane_path: &str, scope: &[String]) -> String {
    let mut text = format!(
        "{body}\n\n\
         You are working in a Pons lane: an isolated checkout at {lane_path}. Make your changes there only. \
         Your edits are recorded automatically; don't commit, push or switch branches. Someone will review \
         and land the change after you finish, so end with a short summary of what you changed and how you \
         checked it. Before you finish, leave a handoff note for whoever picks this lane up next (what's done, \
         what's next, gotchas) with the `pons_note` MCP tool or `pons note <lane> \"...\"`. \
         Keep private notes and reports (anything for the owner that isn't part of the change) in the lane's \
         `{private}/` folder: it's git-ignored, kept when build output is cleaned, and archived when the lane is \
         removed. Never keep them under `target/` or other build folders, which get cleaned (by Pons once the lane is \
         finished, by `cargo clean`, or by hand).",
        private = pons_engine::LANE_PRIVATE_DIR,
    );
    if !scope.is_empty() {
        text.push_str(&format!(
            "\n\nThis lane's scope is: {}. Only change files matching these paths (relative to the lane). \
             Files outside the scope are read-only, and a change that touches them can't land.",
            scope.join(", ")
        ));
    }
    text
}

/// The lane's normalized scope globs, as the engine stored them.
pub(crate) fn lane_scope(view: &pons_engine::LaneView) -> Vec<String> {
    view.scope
        .as_ref()
        .map(|s| s.globs.clone())
        .unwrap_or_default()
}

/// Claude Code settings for a lane agent: file edits allowed inside the
/// scope (with `--permission-mode default` in print mode, any edit not
/// allowed here goes to the prompt tool or is refused), and, in every
/// approval mode, the Pons tools no run may use and Pons's own state denied
/// (#144).
fn claude_scope_settings(scope: &[String]) -> Result<String, String> {
    // The private folder is writable in any scope (it's never part of the change).
    let private = format!("{}/**", pons_engine::LANE_PRIVATE_DIR);
    let allow: Vec<String> = scope
        .iter()
        .chain((!scope.is_empty()).then_some(&private))
        .flat_map(|glob| {
            ["Edit", "Write", "MultiEdit", "NotebookEdit"]
                .iter()
                .map(move |tool| format!("{tool}({glob})"))
        })
        .collect();
    let mut deny: Vec<String> = crate::chat::approvals::OWNER_ONLY
        .iter()
        .chain(crate::chat::approvals::PROMPT_TOOLS)
        .chain(crate::chat::approvals::DECISION_TOOLS)
        .chain(crate::chat::approvals::CHAT_SESSION_TOOLS)
        .map(|t| format!("mcp__pons__{t}"))
        .collect();
    deny.extend(crate::chat::approvals::pons_state_denies()?);
    // AskUserQuestion always goes to the permission prompt (the owner
    // answers it in the agent's chat, #157).
    Ok(serde_json::json!({
        "permissions": {
            "allow": allow,
            "deny": deny,
            "ask": [crate::chat::approvals::QUESTION_TOOL],
        }
    })
    .to_string())
}

/// The approval flags for a lane agent in `mode` (#144).
///
/// - Claude Code: Ask keeps the old behaviour (`acceptEdits`, or `default`
///   with the scope's allow rules when the lane is scoped); Auto is Claude
///   Code's `auto` (its classifier runs safe actions, risky ones reach the
///   prompt tool and so a person); Full access is `bypassPermissions`.
/// - Codex (`codex exec` never asks a person): Ask is the
///   `workspace-write` sandbox (anything outside it fails); Auto is
///   `--approve-for-me` (approval requests go to Codex's automatic review,
///   still in the workspace-write sandbox); Full access is
///   `--dangerously-bypass-approvals-and-sandbox`.
pub(crate) fn approval_flags(agent: &str, mode: ApprovalMode, scoped: bool) -> Vec<String> {
    let flags: &[&str] = match (agent, mode) {
        ("claude", ApprovalMode::Ask) if scoped => &["--permission-mode", "default"],
        ("claude", ApprovalMode::Ask) => &["--permission-mode", "acceptEdits"],
        ("claude", ApprovalMode::Auto) => &["--permission-mode", "auto"],
        ("claude", ApprovalMode::Full) => &["--permission-mode", "bypassPermissions"],
        (_, ApprovalMode::Ask) => &["--sandbox", "workspace-write"],
        (_, ApprovalMode::Auto) => &["--approve-for-me"],
        (_, ApprovalMode::Full) => &["--dangerously-bypass-approvals-and-sandbox"],
    };
    flags.iter().map(|f| (*f).to_owned()).collect()
}

fn actor_for(agent: &str, model: Option<&str>) -> String {
    match model {
        Some(m) => format!("agent:{agent}@{m}"),
        None => format!("agent:{agent}"),
    }
}

pub(crate) fn check_agent(agent: &str) -> Result<(), String> {
    match agent {
        // Before a lane is made or an agent queued for it.
        "claude" => pons_platform::paths::claude_rules(),
        "codex" => pons_platform::paths::codex_agents(),
        other => Err(format!(
            "unknown agent {other:?} (use \"claude\" or \"codex\")"
        )),
    }
}

/// Create a lane for `task` and start an agent working in it.
pub async fn agent_start(
    repo: &Path,
    lane: &str,
    task: &str,
    agent: &str,
    model: Option<&str>,
) -> Result<AgentRun, String> {
    agent_start_scoped(repo, lane, task, agent, model, &[], false).await
}

/// [`agent_start`] with the lane limited to `scope` (path globs; empty means
/// anything). Claude Code gets permission rules allowing edits only there;
/// both agents are told the scope in their prompt, and files outside it are
/// read-only in the lane either way.
pub async fn agent_start_scoped(
    repo: &Path,
    lane: &str,
    task: &str,
    agent: &str,
    model: Option<&str>,
    scope: &[String],
    exclusive: bool,
) -> Result<AgentRun, String> {
    agent_start_with(
        repo,
        &AgentStartOptions {
            lane: lane.to_owned(),
            task: task.to_owned(),
            agent: agent.to_owned(),
            model: model.map(str::to_owned),
            scope: scope.to_vec(),
            exclusive,
            ..Default::default()
        },
    )
    .await
}

/// Everything `pons agent start` takes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentStartOptions {
    pub lane: String,
    /// What the agent should do. May be empty with `issue`: the issue is the task.
    pub task: String,
    /// The subscription: "claude" or "codex". Empty: use `subscription`, or
    /// let the agent settings pick (balancing across the allowed ones).
    pub agent: String,
    /// Model; omitted: the subscription's default from the agent settings.
    pub model: Option<String>,
    pub scope: Vec<String>,
    pub exclusive: bool,
    /// The issue to work on (`#42`, `42` or `L3`). The lane is linked to it,
    /// its title is the intent when there's no task, and the agent's prompt
    /// gets the issue's title and body.
    pub issue: Option<String>,
    /// Same as `agent` (the name agent settings use); give one or the other.
    #[serde(default)]
    pub subscription: Option<String>,
    /// low, medium, high, xhigh or max; omitted: the subscription's default.
    #[serde(default)]
    pub effort: Option<String>,
    /// A named preset from the agent settings (fills what's not given).
    #[serde(default)]
    pub preset: Option<String>,
    /// The role: an agent settings role (orchestrator, coordinator or
    /// worker; default worker), or a step role for the lane's agent queue
    /// (`coder`, `tester`, `reviewer`, any other word, #80), which runs as
    /// a worker. Recorded on the run.
    #[serde(default)]
    pub role: Option<String>,
    /// The tier asked for, recorded on the run (agent settings presets pick
    /// models, #90).
    #[serde(default)]
    pub tier: Option<String>,
    /// Queue behind the lane's running agent instead of refusing; the lane
    /// may already exist (see `agent_start_queued`). Ignored by
    /// [`agent_start_with`].
    #[serde(default)]
    pub queue: bool,
    /// If this step fails, start the next queued agent anyway.
    #[serde(default)]
    pub continue_on_failure: bool,
    /// Start this agent outside the sandbox, when agents run in one: the
    /// owner's choice for one run (in the app, or `pons` in their own
    /// terminal), refused from a chat or an agent's run. Only for an agent
    /// that starts now: queued agents, follow-up messages and fixers run in
    /// the sandbox.
    #[serde(default)]
    pub without_sandbox: bool,
}

impl AgentStartOptions {
    /// The settings request for this start; refuses `agent` and
    /// `subscription` naming different subscriptions. A queue step role
    /// (not an agent settings role) asks for a worker.
    pub fn request(&self) -> Result<crate::agent_options::AgentRequest, String> {
        let agent = Some(self.agent.trim().to_owned()).filter(|a| !a.is_empty());
        let sub = clean(&self.subscription);
        if let (Some(a), Some(s)) = (&agent, &sub)
            && a != s
        {
            return Err(format!(
                "agent {a:?} and subscription {s:?} disagree; give one of them"
            ));
        }
        Ok(crate::agent_options::AgentRequest {
            subscription: agent.or(sub),
            model: self.model.clone(),
            effort: self.effort.clone(),
            preset: self.preset.clone(),
            role: settings_role(&self.role),
        })
    }

    pub(crate) fn step(&self) -> Step {
        Step {
            role: clean(&self.role),
            tier: clean(&self.tier),
            continue_on_failure: self.continue_on_failure,
            queue_id: None,
        }
    }
}

/// The agent settings role in `role`, if it is one (orchestrator,
/// coordinator, worker); other words are queue step roles.
fn settings_role(role: &Option<String>) -> Option<String> {
    clean(role).filter(|r| pons_core::agent_settings::ROLES.contains(&r.as_str()))
}

fn clean(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// [`agent_start_scoped`], optionally from an issue.
pub async fn agent_start_with(
    repo: &Path,
    options: &AgentStartOptions,
) -> Result<AgentRun, String> {
    start_bound(repo, options, None).await
}

pub(crate) async fn start_bound(
    repo: &Path,
    options: &AgentStartOptions,
    owner: Option<&crate::chat::threads::Launch>,
) -> Result<AgentRun, String> {
    let receipt = crate::chat::tool_policy::worker_launch();
    let task = options.task.trim();
    let issue: Option<pons_core::issues::Issue> = match &options.issue {
        Some(i) => Some(crate::decode(
            dispatch(repo, Request::IssueShow { issue: i.clone() }).await?,
        )?),
        None => None,
    };
    if task.is_empty() && issue.is_none() {
        return Err("give the agent a task (or an issue to work on)".into());
    }
    if options.without_sandbox {
        refuse_without_sandbox_in_runs()?;
    }
    // Agent settings (#90): fill in subscription, model and effort, check
    // them, and balance when no subscription was named.
    let choice = crate::agent_options::resolve_agent(Some(repo), &options.request()?)?;
    check_agent(&choice.subscription)?;
    // Free space: low is a warning; below the disk guard's action line
    // (after it cleans finished lanes) a refusal, unless the owner overrides.
    let disk = crate::disk_guard::before_agent_start(repo).await?;
    if choice.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(choice.delay_ms)).await;
    }
    let options = &AgentStartOptions {
        agent: choice.subscription.clone(),
        model: choice.model.clone(),
        effort: choice.effort.clone(),
        // A queue step role (tester, ...) is kept; it runs as a worker.
        role: clean(&options.role).or_else(|| Some(choice.role.clone())),
        ..options.clone()
    };
    let lane = options.lane.as_str();
    let model = options.model.as_deref();
    let intent = match &issue {
        Some(i) if task.is_empty() => i.title.clone(),
        // The agent still gets the whole task; the lane and run get a short
        // form of it (L114).
        _ => short_intent(task),
    };
    if let Some(owner) = owner {
        owner.check(repo)?;
    }
    let view: pons_engine::LaneView = crate::decode(
        dispatch(
            repo,
            Request::LaneNew {
                name: lane.to_owned(),
                intent: intent.clone(),
                actor: actor_for(&options.agent, model),
                thread: Some(format!("pons:agent/{lane}")),
                scope: options.scope.clone(),
                exclusive: options.exclusive,
                issue: issue.as_ref().map(|i| format!("L{}", i.id)),
            },
        )
        .await?,
    )?;
    let body = match &issue {
        Some(i) => issue_prompt(i, task),
        None => task.to_owned(),
    };
    let needs = crate::fix::trunk_project(repo).await.secrets.needs;
    let run = spawn_with_policy(
        &view,
        &needs,
        SpawnSpec {
            prompt: lane_prompt(&body, &view.lane.path, &lane_scope(&view)),
            task: intent,
            agent: options.agent.clone(),
            model: model.map(str::to_owned),
            kind: "task".to_owned(),
            effort: options.effort.clone(),
            step: options.step(),
            without_sandbox: options.without_sandbox,
        },
        None,
        owner.map(|launch| launch.worker_mode()),
        || match owner {
            Some(owner) => owner.reserve(&view),
            None => Ok(None),
        },
    )?;
    let run = AgentRun {
        picked: (choice.reason != "requested").then(|| choice.reason.clone()),
        warnings: choice.warnings.iter().cloned().chain(disk).collect(),
        ..run
    };
    if run.picked.is_some() || !run.warnings.is_empty() {
        save_launch_metadata(&run)?;
    }
    // A new agent in the lane starts a new chat (an older one, from a lane
    // of the same name, moves to history).
    crate::agent_chat::started(&run, &body, true);
    if let Some(record) = receipt {
        record(&run);
    }
    Ok(run)
}

/// An error from inside a chat or an agent's run: only the owner starts an
/// agent outside the sandbox.
fn refuse_without_sandbox_in_runs() -> Result<(), String> {
    if crate::chat::approvals::in_run() {
        return Err("only the owner can start an agent without the sandbox (in the app, or with `pons` in their own terminal): the main chat and agents can't".into());
    }
    Ok(())
}

// All processes using one lane share the same live log, exit marker and
// state file. The build cleanup hold is shared between launches, so it
// cannot serialize replacement of these files.
fn slot_file(dir: &Path, key: &str) -> Result<std::fs::File, String> {
    if key.contains(['/', '\\']) {
        return Err("invalid worker key".into());
    }
    pons_platform::private::append(&dir.join(format!("{key}.lock")))
        .map_err(|e| format!("opening worker lock: {e}"))
}

fn lock_slot(dir: &Path, key: &str) -> Result<std::fs::File, String> {
    let file = slot_file(dir, key)?;
    file.lock().map_err(|e| format!("locking worker: {e}"))?;
    Ok(file)
}

fn same_launch(a: &AgentRun, b: &AgentRun) -> bool {
    a.id == b.id
        && a.pid == b.pid
        && a.repo == b.repo
        && a.lane == b.lane
        && a.change_id == b.change_id
        && a.log == b.log
}

fn lock_current(run: &AgentRun) -> Result<(std::fs::File, AgentRun), String> {
    let dir = agents_dir();
    let key = key(&run.repo, &run.lane);
    let lock = lock_slot(&dir, &key)?;
    let current = read_state(&dir.join(format!("{key}.json")))
        .filter(|r| same_launch(r, run))
        .ok_or("worker changed, refresh the lane")?;
    Ok((lock, current))
}

/// Late launch metadata must not overwrite a completed run or its successor.
/// Returning success on replacement avoids retrying an already started job.
pub(crate) fn save_launch_metadata(run: &AgentRun) -> Result<(), String> {
    let dir = agents_dir();
    let key = key(&run.repo, &run.lane);
    let _lock = lock_slot(&dir, &key)?;
    let path = dir.join(format!("{key}.json"));
    let Some(mut current) = read_state(&path).filter(|r| same_launch(r, run)) else {
        return Ok(());
    };
    current.picked.clone_from(&run.picked);
    current.warnings.clone_from(&run.warnings);
    write_state(&path, &current)
}

#[cfg(test)]
pub(crate) fn save_run(run: &AgentRun) -> Result<(), String> {
    let state = agents_dir().join(format!("{}.json", key(&run.repo, &run.lane)));
    write_state(&state, run)
}

/// The task text for an agent working on an issue.
pub(crate) fn issue_prompt(issue: &pons_core::issues::Issue, task: &str) -> String {
    let mut text = format!("Work on issue {}: {}", issue.key, issue.title);
    if let Some(url) = &issue.url {
        text.push_str(&format!(" ({url})"));
    }
    if !issue.labels.is_empty() {
        text.push_str(&format!("\nLabels: {}", issue.labels.join(", ")));
    }
    if !issue.body.trim().is_empty() {
        text.push_str(&format!("\n\n{}", issue.body.trim()));
    }
    if !task.is_empty() {
        text.push_str(&format!("\n\nYour task: {task}"));
    }
    text
}

/// What to run in a lane.
pub(crate) struct SpawnSpec {
    /// The full prompt given to the agent (see [`lane_prompt`]).
    pub prompt: String,
    /// Short description kept with the run.
    pub task: String,
    pub agent: String,
    pub model: Option<String>,
    pub kind: String,
    /// Effort level (see `agent_options::effort_args`); None: the CLI's default.
    pub effort: Option<String>,
    /// Its step in the lane's agent queue (role, tier).
    pub step: Step,
    /// Outside the sandbox, if agents run in one: the owner's choice for
    /// this run ([`AgentStartOptions::without_sandbox`]).
    pub without_sandbox: bool,
}

/// Start an agent in an existing lane, in the background.
pub(crate) async fn spawn_in_lane(
    repo: &Path,
    lane: &str,
    spec: SpawnSpec,
) -> Result<AgentRun, String> {
    check_agent(&spec.agent)?;
    // A new agent (a fixer): refused below the disk guard's action line;
    // low space is a warning on its run.
    let disk = crate::disk_guard::before_agent_start(repo).await?;
    let view: pons_engine::LaneView = crate::decode(
        dispatch(
            repo,
            Request::Status {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    let needs = crate::fix::trunk_project(repo).await.secrets.needs;
    let task = spec.task.clone();
    let run = with_warnings(spawn(&view, &needs, spec)?, disk)?;
    crate::agent_chat::started(&run, &task, false);
    Ok(run)
}

/// `run` with `warnings` (the disk guard's, at its start) added and saved.
pub(crate) fn with_warnings(mut run: AgentRun, warnings: Vec<String>) -> Result<AgentRun, String> {
    if !warnings.is_empty() {
        run.warnings.extend(warnings);
        save_launch_metadata(&run)?;
    }
    Ok(run)
}

/// The secrets an agent started by Pons gets: those granted to its actor
/// (`agent:<name>[@model]`, `all-agents`) or its lane, in this repo's scope.
pub(crate) fn agent_injection(root: &Path, actor: &str, lane: &str) -> Result<Injection, String> {
    let secrets = broker::select(
        Some(root),
        &broker::Who {
            actor,
            lane: Some(lane),
        },
    )?;
    Injection::load(&secrets)
}

/// What the agent's prompt says about secrets: the names it has, and the
/// names the project needs that it doesn't.
fn secrets_prompt(injection: &Injection, needs: &[String]) -> String {
    let mut text = String::new();
    let names = injection.names();
    if !names.is_empty() {
        text.push_str(&pons_engine::broker_prompt(&names));
    }
    let lacking: Vec<&str> = needs
        .iter()
        .filter(|n| !names.contains(n))
        .map(String::as_str)
        .collect();
    if !lacking.is_empty() {
        text.push_str(&format!(
            "\n\nThis project's pons.toml says it needs these secrets, which you don't have: {}. \
             Don't hard-code substitutes; if you need one, ask the owner with `pons_secret_ask` (they fill it into a card; use it with `pons_secret_run` and `secrets`) or say so in your summary (a person can grant it with `pons secret grant`).",
            lacking.join(", ")
        ));
    }
    text
}

fn spawn(
    view: &pons_engine::LaneView,
    needs: &[String],
    spec: SpawnSpec,
) -> Result<AgentRun, String> {
    spawn_with(view, needs, spec, None)
}

/// [`spawn`], resuming Claude Code session `resume` when given: a follow-up
/// message to a lane agent (see `agent_chat`). The prompt is then just the
/// message; the lane instructions are already in the session.
pub(crate) fn spawn_with(
    view: &pons_engine::LaneView,
    needs: &[String],
    spec: SpawnSpec,
    resume: Option<&str>,
) -> Result<AgentRun, String> {
    spawn_reserved(view, needs, spec, resume, || Ok(None))
}

/// A queue reserves the run id under its lock at the last point before
/// process creation. Other launches keep their existing id format.
pub(crate) fn spawn_reserved(
    view: &pons_engine::LaneView,
    needs: &[String],
    spec: SpawnSpec,
    resume: Option<&str>,
    reserve: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<AgentRun, String> {
    spawn_with_policy(view, needs, spec, resume, None, reserve)
}

fn spawn_with_policy(
    view: &pons_engine::LaneView,
    needs: &[String],
    spec: SpawnSpec,
    resume: Option<&str>,
    worker_mode: Option<ApprovalMode>,
    reserve: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<AgentRun, String> {
    // Also check saved queues and follow-ups, before archiving an earlier run.
    check_agent(&spec.agent)?;
    // Whether it runs in the sandbox, read for every run, Codex's in its
    // own sandbox too: saved queue entries and fixers come here without
    // `resolve_agent`. If it can't be told, the run doesn't start.
    let sandbox_on = crate::sandbox::applies()?;
    let lane = view.lane.name.as_str();
    let root = pons_engine::find_root(Path::new(&view.lane.path)).map_err(|e| e.to_string())?;
    let repo_str = root.to_string_lossy().into_owned();
    // Until the run is recorded: a cleanup of the lane's build output
    // either sees it or has finished moving things out.
    let _hold = crate::lane_clean::hold(&root, lane)?;

    let dir = agents_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let key = key(&repo_str, lane);
    let _slot = lock_slot(&dir, &key)?;
    let model = spec.model.as_deref();
    let actor = actor_for(&spec.agent, model);
    let injection = agent_injection(&root, &actor, lane)?;
    let scope = lane_scope(view);
    // Conversation launches carry their reviewed mode through reservation.
    let mode = worker_mode.unwrap_or_else(|| crate::chat::approval_mode(&root));
    let agent_name = if spec.agent == "claude" {
        "claude"
    } else {
        "codex"
    };
    let mut argv: Vec<String> = match agent_name {
        "claude" => vec!["claude".to_owned()],
        _ => vec![
            "codex".to_owned(),
            "exec".to_owned(),
            "--ephemeral".to_owned(),
        ],
    };
    // In Ask, a scoped lane's edits outside the scope must be refused, not
    // auto-accepted (`default` with the scope's allow rules).
    argv.extend(approval_flags(agent_name, mode, !scope.is_empty()));
    if agent_name == "claude" {
        argv.extend(["--output-format", "stream-json", "--verbose"].map(str::to_owned));
        argv.push("--settings".to_owned());
        argv.push(claude_scope_settings(&scope)?);
    } else {
        argv.push("--json".to_owned());
    }
    if let Some(m) = model {
        argv.push(
            if spec.agent == "claude" {
                "--model"
            } else {
                "-m"
            }
            .to_owned(),
        );
        argv.push(m.to_owned());
    }
    if let Some(e) = spec.effort.as_deref() {
        argv.extend(crate::agent_options::effort_args(&spec.agent, e));
    }
    // Claude Code: start a known session (so follow-ups can resume it at
    // once), or resume one for a follow-up.
    let session_id = match (spec.agent.as_str(), resume) {
        ("claude", Some(id)) => {
            argv.push("--resume".to_owned());
            argv.push(id.to_owned());
            Some(id.to_owned())
        }
        ("claude", None) => {
            let id = crate::chat::new_session_id();
            argv.push("--session-id".to_owned());
            argv.push(id.clone());
            Some(id)
        }
        (_, Some(_)) => return Err("only Claude Code agents can take follow-up messages".into()),
        _ => None,
    };
    let identity = [
        ("PONS_ACTOR", actor.clone()),
        ("PONS_THREAD", format!("pons:agent/{lane}")),
        ("PONS_LANE", lane.to_owned()),
        ("PONS_AGENT_REPO", repo_str.clone()),
        ("PONS_AGENT_KIND", spec.kind.clone()),
    ];
    // In the sandbox when the owner says so; Codex keeps its own but in
    // Full access (one doesn't start inside another).
    let wraps = sandbox_on && (agent_name == "claude" || mode == ApprovalMode::Full);
    // Unless the owner chose otherwise for this run.
    let without_sandbox = wraps && spec.without_sandbox;
    let sandboxed = if wraps && !without_sandbox {
        crate::sandbox::for_agent(
            crate::sandbox::Work::Lane(Path::new(&view.lane.path)),
            &identity,
        )?
    } else {
        None
    };
    let approvals = spec.agent == "claude" && crate::chat::approvals::agent_approvals_enabled();
    if approvals {
        // Permission prompts go to Pons (#68): the policy allows lane work,
        // a person answers the rest in the chat.
        argv.extend(crate::chat::approvals::prompt_tool_args());
    }
    match (&sandboxed, agent_name) {
        // Its Pons tools, and no other MCP servers: through its own
        // connection, which says who it is.
        (Some(sandboxed), "claude") => {
            argv.push("--strict-mcp-config".to_owned());
            argv.push("--mcp-config".to_owned());
            argv.push(sandboxed.mcp_config().to_string());
        }
        (sandbox, "codex") => {
            if injection
                .names()
                .iter()
                .any(|key| codex_lane::reserved(key))
            {
                return Err("A lane secret cannot change Codex identity or routing".into());
            }
            argv.extend(codex_lane::args(
                &codex_lane::inventory()?,
                Path::new(&view.lane.path),
                &root,
                sandbox.as_ref().map(|s| s.mcp_command()),
                &identity,
            )?);
            argv.push("--".into());
        }
        // The `pons` server gets the agent's identity and lane.
        (None, _) if approvals => {
            argv.push("--mcp-config".to_owned());
            argv.push(crate::chat::approvals::pons_mcp_config(&identity).to_string());
        }
        (None, _) => {}
        (Some(_), _) => return Err("unsupported sandbox agent".into()),
    }
    if spec.agent == "claude" {
        argv.push("-p".to_owned());
    }
    if resume.is_some() {
        argv.push(spec.prompt.clone());
    } else {
        let note = match sandboxed {
            Some(_) => format!("\n\n{}", crate::sandbox::LANE_NOTE),
            None => String::new(),
        };
        argv.push(format!(
            "{}{}{note}",
            spec.prompt,
            secrets_prompt(&injection, needs)
        ));
    }

    // A wrapper waits for the agent and writes its exit code, so status
    // survives this process exiting.
    let run: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let run = match &sandboxed {
        Some(sandboxed) => sandboxed.argv(&run)?,
        None => run,
    };
    archive_previous(&dir, &repo_str, lane)?;
    let log = dir.join(format!("{key}.log"));
    let exit_file = dir.join(format!("{key}.exit"));
    let _ = std::fs::remove_file(&exit_file);
    let log_file =
        pons_platform::private::create(&log).map_err(|e| format!("creating log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

    let args = &run[1..];
    let mut command = Background {
        run: Run::Program(&run[0], args),
        exit: &exit_file,
        exit_var: "PONS_AGENT_EXIT",
        stdin: None,
    }
    .command(&crate::chat::pons_bin())?;
    command
        .current_dir(&view.lane.path)
        .env("PONS_ACTOR", &actor)
        .env("PONS_THREAD", format!("pons:agent/{lane}"))
        .env("PONS_AGENT_KIND", &spec.kind)
        .env("PONS_LANE", lane)
        .env("PONS_AGENT_REPO", &repo_str)
        .stdin(Stdio::null())
        .stdout(log_file)
        .stderr(log_err);
    injection.apply(&mut command);
    pons_platform::run_env::clear(&mut command);
    if sandboxed.is_none() {
        // sccache, when the repo's build cache is on (never in a sandbox).
        pons_engine::build_cache::apply_compiler_cache(
            &mut command,
            &pons_engine::build_cache::compiler_cache_env_at(Path::new(&repo_str)),
        );
    }
    if approvals {
        crate::chat::approvals::claude_env(&mut command);
    }
    guard_agent_billing(&mut command, agent_name);
    crate::agent_guard::check_command(&command, OsStr::new(&argv[0]))?;
    let reserved_id = reserve()?;
    if reserved_id
        .as_deref()
        .is_some_and(|id| id.starts_with("thread-v1-"))
    {
        // Also cover the interval before the worker slot is published.
        command.env("PONS_CONVERSATION_WORKER", "1");
    }
    let child = process::spawn_detached(&mut command).map_err(|e| {
        if let Some(id) = reserved_id
            .as_deref()
            .filter(|id| id.starts_with("thread-v1-"))
        {
            crate::chat::threads::abandon_worker(id);
        }
        format!("could not start {}: {e}", spec.agent)
    })?;

    let started_at = now();
    let run = AgentRun {
        progress: Vec::new(),
        id: reserved_id.unwrap_or_else(|| format!("{key}-{started_at}-{}", child.id())),
        repo: repo_str,
        lane: lane.to_owned(),
        lane_path: view.lane.path.clone(),
        agent: spec.agent,
        model: spec.model,
        task: spec.task,
        pid: child.id(),
        log: log.to_string_lossy().into_owned(),
        started_at,
        running: true,
        exit_code: None,
        kind: spec.kind,
        change_id: Some(view.lane.change_id.clone()),
        ended_at: None,
        duration_ms: None,
        usage: None,
        recorded: false,
        scope,
        secrets: injection.refs(),
        scrubbed: false,
        session_id,
        effort: spec.effort,
        role: spec.step.role,
        picked: None,
        warnings: Vec::new(),
        tier: spec.step.tier,
        continue_on_failure: spec.step.continue_on_failure,
        queue_id: spec.step.queue_id,
        sandboxed: sandboxed.is_some(),
        without_sandbox,
    };
    write_state(&dir.join(format!("{key}.json")), &run)?;
    Ok(run)
}

fn write_state(path: &Path, run: &AgentRun) -> Result<(), String> {
    let mut saved = run.clone();
    saved.progress.clear();
    pons_platform::private::write(path, serde_json::to_string_pretty(&saved).unwrap())
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

/// Move a lane's earlier run out of the way, refusing if it's still going.
fn archive_previous(dir: &Path, repo: &str, lane: &str) -> Result<(), String> {
    let key = key(repo, lane);
    let state = dir.join(format!("{key}.json"));
    if !state
        .try_exists()
        .map_err(|e| format!("checking worker state: {e}"))?
    {
        return Ok(());
    }
    let old =
        read_state(&state).ok_or("cannot verify the previous worker, preserving its files")?;
    if old.lane != lane || old.repo != repo {
        return Err("previous worker belongs to a different lane".into());
    }
    let old = with_live_state(old);
    if old.running {
        return Err(format!(
            "an agent is still running in lane {lane:?}; wait for it or stop it with `pons agent stop {lane}`"
        ));
    }
    crate::chat::threads::deliver_worker(&old)?;
    let history = history_dir();
    std::fs::create_dir_all(&history)
        .map_err(|e| format!("creating {}: {e}", history.display()))?;
    // Multiple short steps can finish in the same second.
    let stem = format!("{key}.{}.{}", old.started_at, crate::chat::new_session_id());
    for ext in ["log", "exit"] {
        let _ = std::fs::rename(
            dir.join(format!("{key}.{ext}")),
            history.join(format!("{stem}.{ext}")),
        );
    }
    let archived = AgentRun {
        log: history
            .join(format!("{stem}.log"))
            .to_string_lossy()
            .into_owned(),
        ..old
    };
    write_state(&history.join(format!("{stem}.json")), &archived)?;
    let _ = std::fs::remove_file(&state);
    Ok(())
}

fn read_state(path: &Path) -> Option<AgentRun> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut run: AgentRun = serde_json::from_str(&text).ok()?;
    if run.id.is_empty() {
        // Runs recorded before ids existed.
        run.id = format!(
            "{}-{}-{}",
            key(&run.repo, &run.lane),
            run.started_at,
            run.pid
        );
    }
    Some(run)
}

/// Validate ownership before touching the process or exit file. Status polls
/// never parse the worker output, even for finished runs.
pub(crate) fn observed_run(
    repo: &str,
    lane: &str,
    owns: impl FnOnce(&AgentRun) -> bool,
) -> Option<AgentRun> {
    let path = agents_dir().join(format!("{}.json", key(repo, lane)));
    let run = read_state(&path).filter(owns)?;
    let refreshed = refresh_run(run, false);
    // A fast replacement can reuse the exit file during a status poll.
    // Keep reads nonblocking and discard observations across that boundary.
    same_launch(&refreshed, &read_state(&path)?).then_some(refreshed)
}

pub(crate) fn lock_finished(run: &AgentRun) -> Result<(std::fs::File, AgentRun), String> {
    let slot = slot_file(&agents_dir(), &key(&run.repo, &run.lane))?;
    slot.try_lock().map_err(|_| "worker busy")?;
    let current =
        observed_run(&run.repo, &run.lane, |r| same_launch(run, r)).ok_or("worker changed")?;
    if current.running {
        return Err("worker still running".into());
    }
    Ok((slot, current))
}

// Only the provider's final answer. Never copy stderr, tool calls or raw logs.
pub(crate) fn worker_answer(run: &AgentRun) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let path = agents_dir().join(format!("{}.log", key(&run.repo, &run.lane)));
    if path != Path::new(&run.log) || !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let offset = file.metadata().ok()?.len().saturating_sub(512 * 1024);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    file.take(512 * 1024).read_to_end(&mut bytes).ok()?;
    let raw = String::from_utf8_lossy(&bytes);
    let raw = if offset == 0 {
        &raw
    } else {
        raw.split_once('\n')?.1
    };
    let answer = parse_usage(raw).answer?;
    Some(run_injection(run).ok()?.redact(answer.trim()))
}

fn with_live_state(run: AgentRun) -> AgentRun {
    refresh_run(run, true)
}

fn refresh_run(mut run: AgentRun, include_usage: bool) -> AgentRun {
    let exit_file = Path::new(&run.log).with_extension("exit");
    // An empty file is a write still in progress (older wrappers wrote it in
    // place), so it counts as no exit file yet.
    let read_exit = || {
        std::fs::read_to_string(&exit_file)
            .ok()
            .filter(|code| !code.trim().is_empty())
    };
    let code = match read_exit() {
        Some(code) => code,
        None if pid_alive(run.pid) => {
            run.running = true;
            return run;
        }
        // The wrapper may have written the file and exited between the first
        // read and the liveness check, so look once more before calling the
        // run dead without an exit code.
        None => match read_exit() {
            Some(code) => code,
            None => {
                run.running = false;
                return run;
            }
        },
    };
    run.running = false;
    run.exit_code = code.trim().parse().ok();
    if run.ended_at.is_none()
        && let Ok(modified) = std::fs::metadata(&exit_file).and_then(|m| m.modified())
        && let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        let ended_ms = since_epoch.as_millis() as i64;
        run.ended_at = Some(ended_ms / 1000);
        run.duration_ms = Some((ended_ms - run.started_at * 1000).max(0) as u64);
    }
    if include_usage && run.usage.is_none() {
        let text = std::fs::read(&run.log).unwrap_or_default();
        let parsed = parse_usage(&String::from_utf8_lossy(&text));
        run.usage = Some(parsed.usage);
        if run.model.is_none() {
            run.model = parsed.model;
        }
    }
    run
}

/// Environment variables that make Claude Code bill an Anthropic API key
/// instead of the person's subscription login.
pub const API_BILLING_VARS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// Whether agent runs and chat turns may bill an API key: only with
/// `PONS_ALLOW_API_BILLING=1` (or `true`/`yes`) in Pons's own environment.
pub fn api_billing_allowed() -> bool {
    std::env::var("PONS_ALLOW_API_BILLING")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Remove [`API_BILLING_VARS`] from a command Pons starts for an agent or a
/// chat turn, so an API key left in the shell (or granted as a secret) never
/// silently turns subscription use into per-token API charges. Call it after
/// everything else that sets the environment. Opt out with
/// `PONS_ALLOW_API_BILLING=1`.
pub(crate) fn guard_api_billing(command: &mut Command) {
    guard_agent_billing(command, "claude");
}

/// Apply after injection and before launching the background wrapper. A
/// Codex process also inherits OpenAI billing keys unless explicitly cleared.
/// Keep unrelated application secrets available to non-Codex workflows.
pub(crate) fn guard_agent_billing(command: &mut Command, agent: &str) {
    if api_billing_allowed() {
        return;
    }
    // An injected variable cannot opt a nested Pons process into billing.
    command.env_remove("PONS_ALLOW_API_BILLING");
    for var in API_BILLING_VARS {
        command.env_remove(var);
    }
    if agent == "codex" {
        command
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY");
    }
}

fn repo_root_string(repo: &Path) -> Result<String, String> {
    Ok(pons_engine::find_root(repo)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned())
}

fn states_in(dir: &Path) -> Vec<(PathBuf, AgentRun)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| read_state(&p).map(|r| (p, r)))
        .collect()
}

/// Agent runs, newest first; only for one repo if given. Lists each lane's
/// latest run (earlier ones are in [`agent_history`]).
pub fn agent_list(repo: Option<&Path>) -> Result<Vec<AgentRun>, String> {
    let settings = crate::progress::settings();
    let now = crate::chat::now_ms();
    let mut runs = agent_list_facts(repo)?;
    for run in &mut runs {
        run.progress = crate::progress::for_run(run, &settings, now);
    }
    Ok(runs)
}

pub(crate) fn agent_list_facts(repo: Option<&Path>) -> Result<Vec<AgentRun>, String> {
    let root = repo.map(repo_root_string).transpose()?;
    let mut runs: Vec<AgentRun> = states_in(&agents_dir())
        .into_iter()
        .map(|(_, r)| r)
        .filter(|r| root.as_ref().is_none_or(|root| &r.repo == root))
        .map(with_live_state)
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r.started_at));
    Ok(runs)
}

/// Every run in a lane, current and earlier, newest first.
pub(crate) fn lane_runs(repo: &Path, lane: &str) -> Result<Vec<AgentRun>, String> {
    let root = repo_root_string(repo)?;
    let mut runs: Vec<AgentRun> = states_in(&agents_dir())
        .into_iter()
        .chain(states_in(&history_dir()))
        .map(|(_, r)| r)
        .filter(|r| r.repo == root && r.lane == lane)
        .map(with_live_state)
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r.started_at));
    Ok(runs)
}

/// The lane's current (latest) run with its live state, if it has one.
/// `repo` is the repo root as a string.
pub(crate) fn current_run(repo: &str, lane: &str) -> Option<AgentRun> {
    read_state(&agents_dir().join(format!("{}.json", key(repo, lane)))).map(with_live_state)
}

/// Whether a finished run failed: a non-zero exit (stopped counts), no exit
/// code at all, or Claude reporting an error in its result.
pub(crate) fn run_failed(run: &AgentRun) -> bool {
    if run.exit_code != Some(0) {
        return true;
    }
    let text = std::fs::read(&run.log).unwrap_or_default();
    parse_usage(&String::from_utf8_lossy(&text)).is_error
}

/// This repo's runs that finished in the last `window_secs` and moved to
/// history since (a queued step started after them). Notifications look at
/// these too, so a step that ends just before the next one starts still
/// reports `agent_finished`.
pub(crate) fn recent_history(repo: &Path, window_secs: i64) -> Vec<AgentRun> {
    let Ok(root) = repo_root_string(repo) else {
        return Vec::new();
    };
    recent_history_in(Some(&root), window_secs)
}

/// [`recent_history`] for every repo, in one pass over the history folder.
pub(crate) fn recent_history_all(window_secs: i64) -> Vec<AgentRun> {
    recent_history_in(None, window_secs)
}

fn recent_history_in(root: Option<&str>, window_secs: i64) -> Vec<AgentRun> {
    let since = now() - window_secs;
    let cutoff =
        std::time::SystemTime::now() - std::time::Duration::from_secs(window_secs.max(0) as u64);
    let Ok(entries) = std::fs::read_dir(history_dir()) else {
        return Vec::new();
    };
    // Only files archived within the window (history grows forever).
    entries
        .flatten()
        .filter(|e| {
            e.path().extension().is_some_and(|x| x == "json")
                && e.metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= cutoff)
        })
        .filter_map(|e| read_state(&e.path()))
        .filter(|r| {
            root.is_none_or(|root| r.repo == root) && r.ended_at.is_some_and(|t| t >= since)
        })
        .map(with_live_state)
        .filter(|r| !r.running)
        .collect()
}

fn find(repo: &Path, lane: &str) -> Result<AgentRun, String> {
    agent_list(Some(repo))?
        .into_iter()
        .find(|r| r.lane == lane)
        .ok_or_else(|| format!("no agent was started in lane {lane:?}"))
}

/// The end of an agent's output (up to `max_bytes`), rendered as readable
/// text: the agent's messages, one line per tool call, and the result. The
/// raw JSON events stay in the file at `log`.
pub fn agent_log(repo: &Path, lane: &str, max_bytes: usize) -> Result<AgentLog, String> {
    let (_slot, current) = lock_current(&find(repo, lane)?)?;
    let mut run = with_live_state(current);
    // Injected values are replaced with `[secret:NAME]`, in what we show
    // and, once the run is over, in the raw file too.
    let injected = run_injection(&run)?;
    if !run.running && !run.scrubbed && !run.secrets.is_empty() {
        scrub_file(Path::new(&run.log), &injected);
        run.scrubbed = true;
        let state = agents_dir().join(format!("{}.json", key(&run.repo, &run.lane)));
        if read_state(&state).is_some_and(|r| r.id == run.id) {
            let _ = write_state(&state, &run);
        }
    }
    let bytes = std::fs::read(&run.log).unwrap_or_default();
    // Render a generous window of the raw log (JSON events are verbose),
    // then keep the end of the rendered text.
    let window = max_bytes.saturating_mul(16).max(4 << 20);
    let start = bytes.len().saturating_sub(window);
    let raw = String::from_utf8_lossy(&bytes[start..]);
    let raw = if start > 0 {
        // Drop the partial first line.
        raw.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        &raw
    };
    let rendered = injected.redact(&render_log(raw));
    let (activity, stderr) = render_log_split(raw);
    let (activity, stderr) = (injected.redact(&activity), injected.redact(&stderr));
    let answer = parse_usage(raw)
        .answer
        .map(|a| injected.redact(a.trim()))
        .filter(|a| !a.is_empty());
    let (output, cut_output) = tail(&rendered, max_bytes);
    let (activity, cut_activity) = tail(&activity, max_bytes);
    let (stderr, _) = tail(&stderr, max_bytes);
    Ok(AgentLog {
        output,
        truncated: start > 0 || cut_output,
        activity,
        activity_truncated: start > 0 || cut_activity,
        stderr,
        answer,
        run,
    })
}

/// The last `max_bytes` of `text` (on a char boundary), and whether it was cut.
fn tail(text: &str, max_bytes: usize) -> (String, bool) {
    let cut = text.len().saturating_sub(max_bytes);
    let cut = (cut..=text.len())
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(text.len());
    (text[cut..].to_owned(), cut > 0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLog {
    #[serde(flatten)]
    pub run: AgentRun,
    pub output: String,
    pub truncated: bool,
    /// `output` without the lines that weren't agent events (stderr).
    #[serde(default)]
    pub activity: String,
    #[serde(default)]
    pub activity_truncated: bool,
    /// The lines that weren't agent events: the tool's warnings on stderr.
    /// Empty for agents that write plain text.
    #[serde(default)]
    pub stderr: String,
    /// The agent's final answer (claude's result, codex's last message).
    #[serde(default)]
    pub answer: Option<String>,
}

/// Stop a running agent (and anything it started). Its lane and edits stay.
pub fn agent_stop(repo: &Path, lane: &str) -> Result<AgentRun, String> {
    let (_slot, current) = lock_current(&find(repo, lane)?)?;
    stop_run(with_live_state(current), process::terminate)
}

/// Stop the observed launch only. Revalidate the caller's receipt and
/// project access after waiting for any concurrent lane replacement.
pub(crate) fn stop_observed(
    run: &AgentRun,
    authorized: impl FnOnce() -> bool,
) -> Result<AgentRun, String> {
    let (_slot, current) = lock_current(run)?;
    if !authorized() {
        return Err("worker access changed".into());
    }
    stop_run(refresh_run(current, false), process::terminate)
}

/// [`agent_stop`] with `end` ending the run's processes. If that fails the
/// run still counts as running, and its approvals stay.
fn stop_run(
    run: AgentRun,
    end: impl FnOnce(u32) -> std::io::Result<()>,
) -> Result<AgentRun, String> {
    if run.running {
        crate::stopping::stop(
            &format!("the agent in lane {:?}", run.lane),
            run.pid,
            &Path::new(&run.log).with_extension("exit"),
            end,
        )?;
        crate::chat::approvals::cancel_lane(
            Path::new(&run.repo),
            &run.lane,
            "the agent was stopped",
        );
    }
    Ok(with_live_state(run))
}

/// The current values of the secrets a run was given, for redaction. Values
/// of removed secrets are gone (they were scrubbed from logs on removal).
pub(crate) fn run_injection(run: &AgentRun) -> Result<Injection, String> {
    if run.secrets.is_empty() {
        return Ok(Injection::default());
    }
    let names: Vec<String> = run.secrets.iter().map(|s| s.name.clone()).collect();
    let metas: Vec<_> = broker::list()?
        .into_iter()
        .filter(|s| names.contains(&s.name))
        .collect();
    Injection::load(&metas).map_err(|e| format!("can't read secrets to redact the log: {e}"))
}

/// Replace injected values in a file, in place (best effort).
fn scrub_file(path: &Path, injection: &Injection) {
    if injection.is_empty() {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    let scrubbed = injection.redact(&text);
    if scrubbed != text {
        // In place, so it keeps its permissions.
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .and_then(|mut file| file.write_all(scrubbed.as_bytes()));
    }
}

/// Replace `injection`'s values in every agent log, current and archived.
/// Called before a value disappears from the keychain (rotate, rm), since
/// afterwards nothing could redact it.
pub(crate) fn scrub_all_logs(injection: &Injection) {
    for dir in [agents_dir(), history_dir(), crate::preview::logs_dir()] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_some_and(|x| x == "log") {
                scrub_file(&path, injection);
            }
        }
    }
}

/// Capacity checks need only current process liveness, never log contents.
pub(crate) fn live_conversation_workers() -> usize {
    states_in(&agents_dir())
        .into_iter()
        .filter(|(_, run)| crate::chat::threads::independent(run))
        .map(|(_, run)| refresh_run(run, false))
        .filter(|run| run.running)
        .count()
}

/// Runs still going, everywhere (for stale-secret reporting).
pub(crate) fn running_runs() -> Vec<AgentRun> {
    states_in(&agents_dir())
        .into_iter()
        .map(|(_, r)| with_live_state(r))
        .filter(|r| r.running)
        .collect()
}

/// Store this repo's finished, not yet recorded runs in its metadata.
/// Called before answering requests that show cost (log, review, why, cost,
/// land). Best effort: unreadable files are skipped.
pub(crate) fn sync_runs(repo: &pons_engine::PonsRepo) {
    let root = repo.root().to_string_lossy().into_owned();
    for (path, run) in states_in(&agents_dir())
        .into_iter()
        .chain(states_in(&history_dir()))
    {
        if run.repo != root || run.recorded {
            continue;
        }
        // Called under the repository lock. Skip a busy slot rather than
        // waiting for a launcher that may itself need repository access.
        let Ok(slot) = slot_file(&agents_dir(), &key(&run.repo, &run.lane)) else {
            continue;
        };
        if slot.try_lock().is_err() {
            continue;
        }
        let Some(current) = read_state(&path).filter(|r| same_launch(r, &run)) else {
            continue;
        };
        if current.recorded {
            continue;
        }
        let mut run = with_live_state(current);
        if run.running {
            continue;
        }
        if !run.scrubbed
            && !run.secrets.is_empty()
            && let Ok(injected) = run_injection(&run)
        {
            scrub_file(Path::new(&run.log), &injected);
            run.scrubbed = true;
            let _ = write_state(&path, &run);
        }
        let Some(change_id) = run.change_id.clone() else {
            continue; // started before runs were attributed to changes
        };
        let record = AgentRunRecord {
            id: run.id.clone(),
            lane: run.lane.clone(),
            change_id,
            agent: run.agent.clone(),
            model: run.model.clone(),
            kind: run.kind.clone(),
            task: run.task.clone(),
            started_at: run.started_at,
            ended_at: run.ended_at,
            duration_ms: run.duration_ms,
            exit_code: run.exit_code,
            usage: run.usage.clone().unwrap_or_default(),
        };
        if repo.record_run(&record).is_ok() {
            let _ = write_state(
                &path,
                &AgentRun {
                    recorded: true,
                    ..run
                },
            );
        }
    }
    crate::chat::sync_runs(repo);
}

/// What an agent's output says about its usage.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ParsedUsage {
    pub usage: RunUsage,
    pub model: Option<String>,
    /// The final answer: claude's `result`, or codex's last agent message.
    pub answer: Option<String>,
    /// Claude reported `is_error` in its result.
    pub is_error: bool,
}

fn add(slot: &mut Option<u64>, value: Option<u64>) {
    if let Some(v) = value {
        *slot = Some(slot.unwrap_or(0) + v);
    }
}

/// Parse claude stream-json / json or codex `--json` output. Lines that
/// aren't JSON are ignored.
pub(crate) fn parse_usage(text: &str) -> ParsedUsage {
    let mut out = ParsedUsage::default();
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let u64_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
        match event.get("type").and_then(Value::as_str) {
            // Claude Code: the session's first event names the model.
            Some("system") if out.model.is_none() => {
                out.model = event
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            // Claude Code: the last event has the totals.
            Some("result") => {
                let u = &mut out.usage;
                if let Some(c) = event.get("total_cost_usd").and_then(Value::as_f64) {
                    u.cost_usd = Some(u.cost_usd.unwrap_or(0.0) + c);
                }
                add(&mut u.num_turns, u64_at(&event, "num_turns"));
                if let Some(usage) = event.get("usage") {
                    add(&mut u.input_tokens, u64_at(usage, "input_tokens"));
                    add(&mut u.output_tokens, u64_at(usage, "output_tokens"));
                    add(
                        &mut u.cache_read_tokens,
                        u64_at(usage, "cache_read_input_tokens"),
                    );
                    add(
                        &mut u.cache_write_tokens,
                        u64_at(usage, "cache_creation_input_tokens"),
                    );
                }
                if let Some(r) = event.get("result").and_then(Value::as_str) {
                    out.answer = Some(r.to_owned());
                }
                out.is_error |= event.get("is_error").and_then(Value::as_bool) == Some(true);
            }
            // Codex: each turn reports its usage; cached tokens are part of input.
            Some("turn.completed") => {
                if let Some(usage) = event.get("usage") {
                    let input = u64_at(usage, "input_tokens");
                    let cached = u64_at(usage, "cached_input_tokens");
                    let u = &mut out.usage;
                    add(
                        &mut u.input_tokens,
                        input.map(|i| i.saturating_sub(cached.unwrap_or(0))),
                    );
                    add(&mut u.cache_read_tokens, cached);
                    add(&mut u.output_tokens, u64_at(usage, "output_tokens"));
                    add(&mut u.num_turns, Some(1));
                }
            }
            Some("item.completed") => {
                let item = &event["item"];
                if item.get("type").and_then(Value::as_str) == Some("agent_message")
                    && let Some(text) = item.get("text").and_then(Value::as_str)
                {
                    out.answer = Some(text.to_owned());
                }
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn clip(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    if line.chars().count() > max {
        format!("{}…", line.chars().take(max).collect::<String>())
    } else if s.trim().lines().count() > 1 {
        format!("{line} …")
    } else {
        line.to_owned()
    }
}

/// One line for a tool call, e.g. `→ Edit src/x.rs` or `→ Bash cargo test`.
pub(crate) fn tool_line(name: &str, input: &Value) -> String {
    let detail = [
        "file_path",
        "path",
        "notebook_path",
        "command",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ]
    .iter()
    .find_map(|k| input.get(*k).and_then(Value::as_str))
    .map(|d| clip(d, 100));
    match detail {
        Some(d) => format!("→ {name} {d}"),
        None => format!("→ {name}"),
    }
}

/// Render an agent's raw output as readable text. Claude stream-json and
/// codex JSONL events become messages and one-line tool calls; anything
/// that isn't JSON is kept as it is.
pub fn render_log(raw: &str) -> String {
    let (lines, _) = render_lines(raw);
    join_lines(lines, raw)
}

/// Like [`render_log`], split in two: the agent's own events (messages, tool
/// calls, the result) and the lines that weren't events (stderr: warnings
/// from the tool, e.g. about settings files). Output with no JSON events at
/// all is an agent that writes plain text, so it all counts as events.
pub fn render_log_split(raw: &str) -> (String, String) {
    let (lines, plain) = render_lines(raw);
    if plain.len() == lines.len() {
        return (join_lines(lines, raw), String::new());
    }
    let mut events = Vec::new();
    let mut other = Vec::new();
    for (i, line) in lines.into_iter().enumerate() {
        if plain.contains(&i) {
            if !line.trim().is_empty() {
                other.push(line);
            }
        } else {
            events.push(line);
        }
    }
    (join_lines(events, raw), join_lines(other, raw))
}

fn join_lines(lines: Vec<String>, raw: &str) -> String {
    let mut text = lines.join("\n");
    if raw.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
    text
}

/// Rendered lines, and the indices of those that weren't JSON events.
fn render_lines(raw: &str) -> (Vec<String>, Vec<usize>) {
    let mut out: Vec<String> = Vec::new();
    let mut plain: Vec<usize> = Vec::new();
    for line in raw.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line.trim()) else {
            plain.push(out.len());
            out.push(line.to_owned());
            continue;
        };
        if !event.is_object() {
            plain.push(out.len());
            out.push(line.to_owned());
            continue;
        }
        let str_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => {
                if event.get("subtype").and_then(Value::as_str) == Some("init") {
                    let model = str_at(&event, "model").unwrap_or_else(|| "?".into());
                    out.push(format!("[started, model {model}]"));
                }
            }
            "assistant" => {
                let content = event["message"]["content"].as_array().cloned();
                for item in content.unwrap_or_default() {
                    match item.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = str_at(&item, "text")
                                && !t.trim().is_empty()
                            {
                                out.push(t.trim_end().to_owned());
                            }
                        }
                        Some("tool_use") => out.push(tool_line(
                            &str_at(&item, "name").unwrap_or_else(|| "tool".into()),
                            &item["input"],
                        )),
                        _ => {}
                    }
                }
            }
            "user" => {
                let content = event["message"]["content"].as_array().cloned();
                for item in content.unwrap_or_default() {
                    if item.get("is_error").and_then(Value::as_bool) == Some(true) {
                        let text = match &item["content"] {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        out.push(format!("  ✗ {}", clip(&text, 160)));
                    }
                }
            }
            "result" => {
                let parsed = parse_usage(line);
                let mut summary = vec![str_at(&event, "subtype").unwrap_or_else(|| "done".into())];
                if let Some(t) = parsed.usage.num_turns {
                    summary.push(format!("{t} turns"));
                }
                if let Some(c) = parsed.usage.cost_usd {
                    summary.push(format!("${c:.2}"));
                }
                if let Some(t) = parsed.usage.total_tokens() {
                    summary.push(format!("{} tokens", pons_core::runs::human_count(t)));
                }
                if let Some(ms) = event.get("duration_ms").and_then(Value::as_u64) {
                    summary.push(pons_core::runs::human_duration(ms));
                }
                if parsed.is_error
                    && let Some(r) = parsed.answer
                {
                    out.push(format!("error: {}", r.trim()));
                }
                out.push(format!("— finished: {}", summary.join(", ")));
            }
            // Codex.
            "item.started" | "item.completed" => {
                let completed = event["type"] == "item.completed";
                let item = &event["item"];
                match item.get("type").and_then(Value::as_str) {
                    Some("agent_message") if completed => {
                        if let Some(t) = str_at(item, "text") {
                            out.push(t.trim_end().to_owned());
                        }
                    }
                    Some("command_execution") if !completed => {
                        let cmd = str_at(item, "command").unwrap_or_default();
                        out.push(format!("→ Bash {}", clip(&cmd, 100)));
                    }
                    Some("command_execution") => {
                        if let Some(code) = item.get("exit_code").and_then(Value::as_i64)
                            && code != 0
                        {
                            out.push(format!("  ✗ exit {code}"));
                        }
                    }
                    Some("file_change") if completed => {
                        let paths: Vec<String> = item["changes"]
                            .as_array()
                            .map(|c| c.iter().filter_map(|c| str_at(c, "path")).collect())
                            .unwrap_or_default();
                        out.push(format!("→ Edit {}", paths.join(", ")));
                    }
                    Some("mcp_tool_call") if !completed => {
                        let tool = str_at(item, "tool").unwrap_or_else(|| "tool".into());
                        out.push(format!("→ {tool}"));
                    }
                    Some("web_search") if !completed => {
                        out.push(format!(
                            "→ WebSearch {}",
                            str_at(item, "query").unwrap_or_default()
                        ));
                    }
                    Some("error") => {
                        out.push(format!(
                            "error: {}",
                            str_at(item, "message").unwrap_or_default()
                        ));
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                let parsed = parse_usage(line);
                if let Some(t) = parsed.usage.total_tokens() {
                    out.push(format!(
                        "— turn finished: {} tokens",
                        pons_core::runs::human_count(t)
                    ));
                }
            }
            "turn.failed" | "error" => {
                let message = str_at(&event, "message")
                    .or_else(|| str_at(&event["error"], "message"))
                    .unwrap_or_else(|| event.to_string());
                out.push(format!("error: {message}"));
            }
            _ => {}
        }
    }
    (out, plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_keys_are_stripped_unless_allowed() {
        let removed = |c: &Command| -> Vec<String> {
            c.get_envs()
                .filter(|(_, v)| v.is_none())
                .map(|(k, _)| k.to_string_lossy().into_owned())
                .collect()
        };
        // SAFETY: only this test in the crate reads PONS_ALLOW_API_BILLING.
        unsafe { std::env::remove_var("PONS_ALLOW_API_BILLING") };
        let mut c = Command::new("true");
        c.env("ANTHROPIC_API_KEY", "sk-test");
        guard_api_billing(&mut c);
        let gone = removed(&c);
        assert!(gone.contains(&"ANTHROPIC_API_KEY".to_owned()), "{gone:?}");
        assert!(gone.contains(&"ANTHROPIC_AUTH_TOKEN".to_owned()));
        for agent in ["claude", "codex"] {
            let mut launch = Command::new("true");
            launch
                .env("PONS_ALLOW_API_BILLING", "yes")
                .env("CODEX_API_KEY", "synthetic")
                .env("OPENAI_API_KEY", "synthetic");
            guard_agent_billing(&mut launch, agent);
            assert!(removed(&launch).contains(&"PONS_ALLOW_API_BILLING".to_owned()));
            for name in ["CODEX_API_KEY", "OPENAI_API_KEY"] {
                assert_eq!(
                    removed(&launch).iter().any(|key| key == name),
                    agent == "codex"
                );
            }
        }
        let (shell, show) = if cfg!(windows) {
            let show = "if defined ANTHROPIC_API_KEY (echo %ANTHROPIC_API_KEY%) else echo unset";
            ("cmd", ["/d", "/c", show])
        } else {
            let show = "echo \"${ANTHROPIC_API_KEY:-unset}\"";
            ("sh", ["-c", show, "sh"])
        };
        let out = Command::new(shell)
            .args(show)
            .env("ANTHROPIC_API_KEY", "sk-test")
            .env_remove("PONS_ALLOW_API_BILLING")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "sk-test");
        let mut c = Command::new(shell);
        c.args(show).env("ANTHROPIC_API_KEY", "sk-test");
        guard_api_billing(&mut c);
        assert_eq!(
            String::from_utf8_lossy(&c.output().unwrap().stdout).trim(),
            "unset"
        );

        unsafe { std::env::set_var("PONS_ALLOW_API_BILLING", "1") };
        assert!(api_billing_allowed());
        let mut c = Command::new("true");
        guard_agent_billing(&mut c, "codex");
        assert!(removed(&c).is_empty());
        unsafe { std::env::remove_var("PONS_ALLOW_API_BILLING") };
    }

    const CLAUDE: &str = r#"{"type":"system","subtype":"init","model":"claude-opus-5-5","session_id":"s"}
{"type":"assistant","message":{"content":[{"type":"text","text":"Looking at the parser."},{"type":"tool_use","name":"Edit","input":{"file_path":"src/x.rs","old_string":"a","new_string":"b"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","is_error":true,"content":"no such file"}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test\necho hi"}}]}}
plain text from stderr
{"type":"result","subtype":"success","is_error":false,"duration_ms":360000,"num_turns":6,"result":"Fixed it.","total_cost_usd":0.42,"usage":{"input_tokens":30000,"output_tokens":8000,"cache_read_input_tokens":100,"cache_creation_input_tokens":20}}
"#;

    const CODEX: &str = r#"{"type":"thread.started","thread_id":"t"}
{"type":"item.started","item":{"id":"1","type":"command_execution","command":"ls src"}}
{"type":"item.completed","item":{"id":"1","type":"command_execution","command":"ls src","exit_code":2}}
{"type":"item.completed","item":{"id":"2","type":"file_change","changes":[{"path":"src/a.rs","kind":"update"}]}}
{"type":"item.completed","item":{"id":"3","type":"agent_message","text":"Done."}}
{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":50}}
"#;

    #[cfg(unix)]
    #[test]
    fn approval_modes_pick_agent_flags() {
        let f = |agent, mode, scoped| approval_flags(agent, mode, scoped).join(" ");
        assert_eq!(
            f("claude", ApprovalMode::Ask, false),
            "--permission-mode acceptEdits"
        );
        assert_eq!(
            f("claude", ApprovalMode::Ask, true),
            "--permission-mode default"
        );
        assert_eq!(
            f("claude", ApprovalMode::Auto, true),
            "--permission-mode auto"
        );
        assert_eq!(
            f("claude", ApprovalMode::Full, false),
            "--permission-mode bypassPermissions"
        );
        assert_eq!(
            f("codex", ApprovalMode::Ask, false),
            "--sandbox workspace-write"
        );
        assert_eq!(f("codex", ApprovalMode::Auto, false), "--approve-for-me");
        assert_eq!(
            f("codex", ApprovalMode::Full, false),
            "--dangerously-bypass-approvals-and-sandbox"
        );
        // Agents can't answer approvals or change the mode in any mode.
        let settings: serde_json::Value =
            serde_json::from_str(&claude_scope_settings(&[]).unwrap()).unwrap();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(deny.contains(&serde_json::json!("mcp__pons__pons_chat_answer")));
        assert!(deny.contains(&serde_json::json!("mcp__pons__pons_chat_mode")));
    }

    #[test]
    fn worker_slots_serialize_one_lane_and_ignore_late_metadata() {
        let root = crate::chat::tests::temp_home().join(crate::chat::new_session_id());
        let repo = root.to_string_lossy();
        let dir = agents_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let k = key(&repo, "one");
        let lock = lock_slot(&dir, &k).unwrap();
        assert!(slot_file(&dir, &k).unwrap().try_lock().is_err());
        assert!(
            slot_file(&dir, &key(&repo, "two"))
                .unwrap()
                .try_lock()
                .is_ok()
        );
        drop(lock);
        let log = dir.join(format!("{k}.log"));
        let state = dir.join(format!("{k}.json"));
        let first: AgentRun = serde_json::from_value(serde_json::json!({
            "repo": root, "lane": "one", "lane_path": root, "agent": "codex",
            "task": "test", "pid": std::process::id(), "log": log, "started_at": 1,
            "id":"first", "change_id":"change"
        }))
        .unwrap();
        std::fs::write(&state, "incomplete").unwrap();
        assert!(archive_previous(&dir, &repo, "one").is_err());
        for id in ["first", "second"] {
            let mut run = first.clone();
            run.id = id.into();
            write_state(&state, &run).unwrap();
            std::fs::write(&log, id).unwrap();
            assert!(archive_previous(&dir, &repo, "one").is_err());
            std::fs::write(log.with_extension("exit"), "0").unwrap();
            archive_previous(&dir, &repo, "one").unwrap();
        }
        let history: Vec<_> = states_in(&history_dir())
            .into_iter()
            .filter(|(_, r)| r.repo == repo)
            .collect();
        assert_eq!(history.len(), 2);
        for (_, r) in history {
            assert_eq!(std::fs::read_to_string(r.log).unwrap(), r.id);
        }
        let mut replacement = first.clone();
        replacement.id = "third".into();
        replacement.recorded = true;
        write_state(&state, &first).unwrap();
        assert!(
            observed_run(&repo, "one", |_| {
                write_state(&state, &replacement).unwrap();
                true
            })
            .is_none()
        );
        assert!(lock_current(&first).is_err());
        save_launch_metadata(&first).unwrap();
        assert_eq!(read_state(&state).unwrap().id, "third");
        replacement.warnings.push("late".into());
        replacement.recorded = false;
        save_launch_metadata(&replacement).unwrap();
        let saved = read_state(&state).unwrap();
        assert!(saved.recorded);
        assert_eq!(saved.warnings, ["late"]);
        std::fs::remove_file(state).unwrap();
    }

    /// A run whose processes couldn't be stopped still counts as running, and
    /// keeps its approvals.
    #[cfg(unix)]
    #[test]
    fn a_stop_that_fails_leaves_the_run_running() {
        use crate::chat::approvals::{self, ApprovalRequest, ApprovalStatus};
        let root = crate::chat::tests::temp_home().join("repo-agent-stop");
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("run.log");
        std::fs::write(&log, "").unwrap();
        let mut child = Command::new("sleep");
        let mut child = process::spawn_detached(child.arg("30")).unwrap();
        let run: AgentRun = serde_json::from_value(serde_json::json!({
            "repo": root, "lane": "l", "lane_path": root, "agent": "codex", "model": null,
            "task": "t", "pid": child.id(), "log": log, "started_at": 1, "running": true,
            "exit_code": null,
        }))
        .unwrap();
        crate::chat::send(
            &root,
            &crate::chat::ChatSendOptions {
                text: "hi".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let asked = approvals::request(
            &root,
            &ApprovalRequest {
                tool: "Bash".into(),
                requester: "agent".into(),
                lane: Some("l".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let approval = || approvals::get(&root, asked.id).unwrap().status;
        let state = root.join("run.json");
        write_state(&state, &run).unwrap();
        crate::chat::tests::assert_private(&state);

        let err = stop_run(run.clone(), crate::stopping::tests::denied).unwrap_err();
        assert!(err.contains("the agent in lane \"l\""), "{err}");
        assert!(!log.with_extension("exit").exists());
        assert!(with_live_state(run.clone()).running);
        assert_eq!(approval(), ApprovalStatus::Pending);

        let stopped = stop_run(run, process::terminate).unwrap();
        child.wait().unwrap();
        assert!(!stopped.running);
        assert_eq!(stopped.exit_code, Some(143));
        assert_eq!(approval(), ApprovalStatus::Cancelled);
    }

    /// Claude's deny rules aren't known to work on Windows, so no settings,
    /// and no agent, rely on them there.
    #[test]
    fn lane_agents_need_verified_path_protection() {
        assert_eq!(check_agent("codex").is_err(), cfg!(windows));
        assert_eq!(check_agent("claude").is_err(), cfg!(windows));
        assert_eq!(claude_scope_settings(&[]).is_err(), cfg!(windows));
    }

    #[cfg(unix)]
    #[test]
    fn claude_settings_allow_edits_only_in_scope() {
        let settings: serde_json::Value =
            serde_json::from_str(&claude_scope_settings(&["src/auth/**".to_owned()]).unwrap())
                .unwrap();
        let allow = settings["permissions"]["allow"].as_array().unwrap();
        assert!(allow.contains(&serde_json::json!("Edit(src/auth/**)")));
        assert!(allow.contains(&serde_json::json!("Write(src/auth/**)")));
        assert!(lane_prompt("t", "/l", &["docs/*.md".to_owned()]).contains("scope is: docs/*.md"));
        assert!(!lane_prompt("t", "/l", &[]).contains("scope"));
        assert!(lane_prompt("t", "/l", &[]).contains("pons_note"));
        assert!(lane_prompt("t", "/l", &[]).contains(".pons-private/"));
    }

    #[test]
    fn parses_claude_usage() {
        let p = parse_usage(CLAUDE);
        assert_eq!(p.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(p.usage.cost_usd, Some(0.42));
        assert_eq!(p.usage.input_tokens, Some(30000));
        assert_eq!(p.usage.output_tokens, Some(8000));
        assert_eq!(p.usage.cache_read_tokens, Some(100));
        assert_eq!(p.usage.cache_write_tokens, Some(20));
        assert_eq!(p.usage.num_turns, Some(6));
        assert_eq!(p.answer.as_deref(), Some("Fixed it."));
    }

    #[test]
    fn parses_codex_usage() {
        let p = parse_usage(CODEX);
        assert_eq!(p.usage.input_tokens, Some(600));
        assert_eq!(p.usage.cache_read_tokens, Some(400));
        assert_eq!(p.usage.output_tokens, Some(50));
        assert_eq!(p.usage.cost_usd, None);
        assert_eq!(p.answer.as_deref(), Some("Done."));
    }

    #[test]
    fn renders_readable_logs() {
        let text = render_log(CLAUDE);
        assert_eq!(
            text,
            "[started, model claude-opus-5-5]\nLooking at the parser.\n→ Edit src/x.rs\n  ✗ no such file\n\
             → Bash cargo test …\nplain text from stderr\n\
             — finished: success, 6 turns, $0.42, 38k tokens, 6 min\n"
        );
        let text = render_log(CODEX);
        assert_eq!(
            text,
            "→ Bash ls src\n  ✗ exit 2\n→ Edit src/a.rs\nDone.\n— turn finished: 1k tokens\n"
        );
    }

    #[test]
    fn splits_stderr_from_agent_events() {
        let (events, stderr) = render_log_split(CLAUDE);
        assert!(!events.contains("plain text from stderr"));
        assert!(events.contains("Looking at the parser."));
        assert_eq!(stderr, "plain text from stderr\n");
        // An agent that writes plain text keeps all of it as output.
        let (events, stderr) = render_log_split("hello\nworld\n");
        assert_eq!(events, "hello\nworld\n");
        assert_eq!(stderr, "");
    }
}
