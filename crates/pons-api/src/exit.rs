//! Queued exit (#129): while agents run, a person queues an exit for a
//! repo; once the running work settles, the repo wraps up on its own.
//!
//! - **Finish** (every agent lane is clean): Pons tests and lands each
//!   finished agent lane and removes it, the main chat updates the docs,
//!   cleans up and closes or comments on issues, then Pons pushes trunk and
//!   runs the repo's deploy command if one is set.
//! - **Pause** (a failed or blocked agent, a conflict, failing checks): the
//!   main chat writes the handoff notes first, then Pons saves each
//!   unfinished lane to `pons/wip/<lane>` on the remote. Nothing lands and
//!   nothing deploys.
//!
//! Pons decides finish or pause from facts (agent runs, agent queues, lane
//! conflicts, check results), not the chat. Mechanical steps (testing,
//! landing, pushing, deploying) run here; the chat gets one wrap-up turn
//! for what needs judgment (docs, issues, handoff notes, the report).
//!
//! `ponsd` drives it: [`advance`] runs one step whenever its exit watcher
//! ticks. States: `queued` → `waiting` (for agents, the chat, approvals) →
//! `finishing` | `pausing` (stages `land` → `wrap_up` → `publish`) →
//! `done` | `failed`; `cancelled` while queued or waiting. Stored in the
//! chat's directory as `exit.json` (under `exit.lock`) and shown in
//! [`chat::ChatStatus::exit`] and `exit` events on `/v1/events`.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pons_core::CheckStatus;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Request, agent_chat, agent_queue, agents, chat, decode, dispatch};

const PROMPT: &str = include_str!("exit_prompt.md");

/// The chat message source (and event source) of an exit's wrap-up turn.
pub const EXIT_SOURCE: &str = "exit";

/// How long everything must stay settled before the exit starts, so an
/// agent's `agent_finished` event can still wake the chat (#65) and the
/// chat's follow-up can start. `$PONS_EXIT_SETTLE_MS` overrides.
const SETTLE: Duration = Duration::from_secs(20);

/// The longest a deploy command may run. `$PONS_EXIT_DEPLOY_TIMEOUT_SECS`
/// overrides.
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Where an exit stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitPhase {
    /// Just queued; not looked at yet.
    #[default]
    Queued,
    /// Waiting for running work to settle (`waiting_for` says what).
    Waiting,
    /// Everything was clean: landing, wrapping up, pushing, deploying.
    Finishing,
    /// Something can't finish: handoff notes, then saving lanes.
    Pausing,
    /// Finished or paused (see `outcome`).
    Done,
    /// A step went wrong (see `error`); what was done stays done.
    Failed,
    /// Cancelled before it started.
    Cancelled,
}

impl ExitPhase {
    /// Queued, waiting, finishing or pausing.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Waiting | Self::Finishing | Self::Pausing
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Waiting => "waiting",
            Self::Finishing => "finishing",
            Self::Pausing => "pausing",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// What the exit decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitOutcome {
    Finish,
    Pause,
}

/// The step within finishing or pausing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitStage {
    /// Testing and landing the finished lanes (finish only).
    Land,
    /// The main chat's wrap-up turn.
    WrapUp,
    /// Pushing trunk and deploying (finish), or saving lanes (pause).
    Publish,
}

/// What happens to a lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneExit {
    /// An agent's finished work, to land.
    Ready,
    /// Can't finish (`detail` says why).
    Blocked,
    Landed,
    /// Saved to its `pons/wip/` branch.
    Saved,
    /// Left alone: no changes, or a person's lane with no agent.
    Kept,
}

/// One lane in an exit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExitLane {
    pub lane: String,
    pub intent: String,
    /// The issue the lane works on (`#42`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// Files the lane changes.
    pub files: usize,
    pub state: LaneExit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A repo's queued exit (`exit.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExitState {
    pub repo: String,
    pub phase: ExitPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ExitOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<ExitStage>,
    /// Who queued it.
    pub queued_by: String,
    /// Unix milliseconds.
    pub queued_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    /// Since when nothing has been running (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_since: Option<i64>,
    /// What it waits for, in words ("agent running in fix-login").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for: Vec<String>,
    /// Why it pauses (`lane: reason`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<ExitLane>,
    /// The wrap-up message's id in the main chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u64>,
    /// The chat's report (its wrap-up turn's final answer, clipped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// What happened to trunk (finish) or the lanes (pause) on the remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<String>,
    /// What happened with the deploy step (finish).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy: Option<String>,
    /// One line on how it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn settle_ms() -> i64 {
    std::env::var("PONS_EXIT_SETTLE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(SETTLE.as_millis() as i64)
}

fn deploy_timeout() -> Duration {
    std::env::var("PONS_EXIT_DEPLOY_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEPLOY_TIMEOUT)
}

fn file(root: &Path) -> PathBuf {
    chat::chat_dir(root).join("exit.json")
}

/// The repo's exit: active, or the last one until it's dismissed.
pub fn status(root: &Path) -> Option<ExitState> {
    std::fs::read_to_string(file(root))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

/// Whether an exit is queued, waiting, finishing or pausing.
pub fn active(root: &Path) -> bool {
    status(root).is_some_and(|e| e.phase.is_active())
}

/// Whether the exit is finishing or pausing: notifications it causes
/// (landings, checks) shouldn't wake the chat as events.
pub fn suppresses_events(root: &Path) -> bool {
    status(root).is_some_and(|e| matches!(e.phase, ExitPhase::Finishing | ExitPhase::Pausing))
}

/// Whether the main chat is in an exit's wrap-up turn (it may then comment
/// on and close issues without asking; see `chat::approvals::decide`).
pub fn wrapping_up(root: &Path) -> bool {
    status(root).is_some_and(|e| {
        matches!(e.phase, ExitPhase::Finishing | ExitPhase::Pausing)
            && e.stage == Some(ExitStage::WrapUp)
    })
}

/// Registered repos with an active exit.
pub fn active_repos() -> Vec<PathBuf> {
    crate::registered_repos()
        .unwrap_or_default()
        .into_iter()
        .map(|r| PathBuf::from(r.path))
        .filter(|root| active(root))
        .collect()
}

/// Read-modify-write the exit under its lock. Nothing is saved if `f`
/// fails; `None` afterwards removes the file.
fn update<T>(
    root: &Path,
    f: impl FnOnce(&mut Option<ExitState>) -> Result<T, String>,
) -> Result<T, String> {
    let dir = chat::chat_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("exit.lock"))
        .map_err(|e| format!("opening exit lock: {e}"))?;
    lock.lock().map_err(|e| format!("locking exit: {e}"))?;
    let mut slot = status(root);
    let out = f(&mut slot)?;
    let path = file(root);
    match &slot {
        Some(state) => {
            let tmp = path.with_extension(format!("json.{}", std::process::id()));
            pons_platform::private::write(&tmp, serde_json::to_string_pretty(state).unwrap())
                .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &path).map_err(|e| format!("saving the exit: {e}"))?;
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
    drop(lock);
    Ok(out)
}

/// Queue an exit. Refused while one is active, and for agents: queueing an
/// exit is the person's call.
pub fn queue(root: &Path, from: Option<String>) -> Result<ExitState, String> {
    let from = from
        .filter(|f| !f.trim().is_empty())
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string());
    if from.starts_with("agent:") {
        return Err("only a person can queue an exit".into());
    }
    update(root, |slot| {
        if let Some(e) = slot.as_ref().filter(|e| e.phase.is_active()) {
            return Err(format!(
                "an exit is already {} (`pons exit status`)",
                e.phase.as_str()
            ));
        }
        let now = now_ms();
        let state = ExitState {
            repo: root.to_string_lossy().into_owned(),
            phase: ExitPhase::Queued,
            queued_by: from,
            queued_at: now,
            updated_at: now,
            ..Default::default()
        };
        *slot = Some(state.clone());
        Ok(state)
    })
}

/// Cancel an exit that hasn't started (it's kept as `cancelled`), or
/// dismiss one that ended (it's forgotten; returns `None`). Refused while
/// finishing or pausing.
pub fn cancel(root: &Path) -> Result<Option<ExitState>, String> {
    update(root, |slot| match slot {
        None => Err("no exit is queued".into()),
        Some(e) if matches!(e.phase, ExitPhase::Queued | ExitPhase::Waiting) => {
            let now = now_ms();
            e.phase = ExitPhase::Cancelled;
            e.waiting_for.clear();
            e.finished_at = Some(now);
            e.updated_at = now;
            e.summary = Some("Cancelled before it started.".into());
            Ok(Some(e.clone()))
        }
        Some(e) if e.phase.is_active() => Err(format!(
            "the exit is already {}, so it can't be cancelled; stop the main chat's turn to cut its wrap-up short",
            e.phase.as_str()
        )),
        Some(_) => {
            *slot = None;
            Ok(None)
        }
    })
}

/// The `/v1/events` event for a change: `{"type":"exit","repo","exit"}`.
pub fn event(root: &Path, state: Option<&ExitState>) -> Value {
    json!({
        "type": "exit",
        "repo": root.to_string_lossy(),
        "exit": state,
    })
}

type Emit<'a> = &'a (dyn Fn(Value) + Send + Sync);

/// Change the exit if it's still in `expect` (a cancel may have raced in),
/// stamp it and emit it.
fn commit(
    root: &Path,
    emit: Emit,
    expect: ExitPhase,
    f: impl FnOnce(&mut ExitState),
) -> Result<Option<ExitState>, String> {
    let out = update(root, |slot| match slot {
        Some(e) if e.phase == expect => {
            f(e);
            e.updated_at = now_ms();
            Ok(Some(e.clone()))
        }
        _ => Ok(None),
    })?;
    if let Some(state) = &out {
        emit(event(root, Some(state)));
    }
    Ok(out)
}

/// Run the exit's next step, if it has one. `emit` gets `exit` events (and
/// the chat entries the exit writes). Blocking parts (checks, the deploy
/// command) run on blocking threads; one call can take a while.
pub async fn advance(root: &Path, emit: Emit<'_>) -> Result<(), String> {
    let Some(state) = status(root) else {
        return Ok(());
    };
    let result = match (state.phase, state.stage) {
        (ExitPhase::Queued | ExitPhase::Waiting, _) => wait_step(root, &state, emit).await,
        (ExitPhase::Finishing, Some(ExitStage::Land)) => land_step(root, &state, emit).await,
        (ExitPhase::Finishing | ExitPhase::Pausing, Some(ExitStage::WrapUp) | None) => {
            wrap_up_step(root, &state, emit).await
        }
        (ExitPhase::Finishing | ExitPhase::Pausing, Some(ExitStage::Publish)) => {
            publish_step(root, &state, emit).await
        }
        (ExitPhase::Pausing, Some(ExitStage::Land)) => commit(root, emit, state.phase, |e| {
            e.stage = Some(ExitStage::WrapUp)
        })
        .map(|_| ()),
        _ => Ok(()),
    };
    if let Err(error) = &result
        && state.phase.is_active()
    {
        // Something broke underneath (the daemon, the repo): stop here and
        // say so rather than retrying a half-done step forever.
        let phase = status(root).map(|e| e.phase).unwrap_or(state.phase);
        if matches!(phase, ExitPhase::Finishing | ExitPhase::Pausing) {
            let error = error.clone();
            commit(root, emit, phase, |e| {
                e.phase = ExitPhase::Failed;
                e.finished_at = Some(now_ms());
                e.summary = Some(format!("The exit stopped: {error}"));
                e.error = Some(error.clone());
            })?;
            let _ = notice(root, &format!("Queued exit failed: {error}"), emit);
        }
    }
    result
}

/// What the repo looks like right now, for deciding.
#[derive(Debug, Default)]
struct Facts {
    waiting: Vec<String>,
    lanes: Vec<ExitLane>,
}

async fn facts(root: &Path) -> Result<Facts, String> {
    let mut views: Vec<pons_engine::LaneView> = decode(dispatch(root, Request::Lanes).await?)?;
    views.sort_by_key(|v| v.lane.created_at);
    let root_s = root.to_string_lossy().into_owned();
    let mut waiting = Vec::new();
    for run in agents::agent_list(Some(root))?.iter().filter(|r| r.running) {
        waiting.push(format!("agent running in {}", run.lane));
    }
    let chat = chat::status(root);
    if chat.running || !chat.queue.is_empty() {
        waiting.push("the main chat is working".into());
    }
    if !chat.approvals.is_empty() {
        let n = chat.approvals.len();
        waiting.push(format!(
            "{n} approval{} waiting for you",
            if n == 1 { "" } else { "s" }
        ));
    }
    let mut lanes = Vec::new();
    for view in views {
        let name = view.lane.name.clone();
        if agent_queue::pending(&root_s, &name) {
            waiting.push(format!("agents queued in {name}"));
        }
        if agent_chat::has_queued_messages(&root_s, &name) {
            waiting.push(format!("messages waiting for the agent in {name}"));
        }
        let latest = agents::lane_runs(root, &name)?.into_iter().next();
        let agent_made =
            latest.is_some() || view.lane.provenance.actor.to_string().starts_with("agent:");
        let mut blocked = None;
        if agent_made {
            if let Some(run) = latest
                .as_ref()
                .filter(|r| !r.running && agents::run_failed(r))
            {
                blocked = Some(match run.exit_code {
                    Some(code) => format!("its agent failed (exit {code})"),
                    None => "its agent failed".to_owned(),
                });
            }
            if let Some(pause) = agent_queue::read(&root_s, &name).paused {
                blocked = Some(format!("its agent queue is paused: {}", pause.reason));
            }
            if view.has_conflict {
                blocked = Some("it conflicts with trunk".into());
            }
        }
        let files = view.files.len();
        let (state, detail) = match blocked {
            Some(why) => (LaneExit::Blocked, Some(why)),
            None if files == 0 => (LaneExit::Kept, Some("no changes".to_owned())),
            None if !agent_made => (
                LaneExit::Kept,
                Some("a person's lane with no agent; left alone".to_owned()),
            ),
            None => (LaneExit::Ready, None),
        };
        lanes.push(ExitLane {
            lane: name,
            intent: view.lane.intent.lines().next().unwrap_or("").to_owned(),
            issue: view.issue.as_ref().map(|i| i.key.clone()),
            files,
            state,
            detail,
        });
    }
    Ok(Facts { waiting, lanes })
}

/// Finish when no lane is blocked, else pause with the reasons.
fn decide(lanes: &[ExitLane]) -> (ExitOutcome, Vec<String>) {
    let reasons = blocked_reasons(lanes);
    if reasons.is_empty() {
        (ExitOutcome::Finish, reasons)
    } else {
        (ExitOutcome::Pause, reasons)
    }
}

fn blocked_reasons(lanes: &[ExitLane]) -> Vec<String> {
    lanes
        .iter()
        .filter(|l| l.state == LaneExit::Blocked)
        .map(|l| format!("{}: {}", l.lane, l.detail.as_deref().unwrap_or("blocked")))
        .collect()
}

async fn wait_step(root: &Path, state: &ExitState, emit: Emit<'_>) -> Result<(), String> {
    let facts = facts(root).await?;
    let now = now_ms();
    if !facts.waiting.is_empty() {
        if state.phase != ExitPhase::Waiting
            || state.waiting_for != facts.waiting
            || state.settled_since.is_some()
        {
            commit(root, emit, state.phase, |e| {
                e.phase = ExitPhase::Waiting;
                e.waiting_for = facts.waiting;
                e.settled_since = None;
            })?;
        }
        return Ok(());
    }
    let Some(since) = state.settled_since else {
        commit(root, emit, state.phase, |e| {
            e.phase = ExitPhase::Waiting;
            e.waiting_for.clear();
            e.settled_since = Some(now);
        })?;
        return Ok(());
    };
    if now - since < settle_ms() {
        return Ok(());
    }
    let (outcome, reasons) = decide(&facts.lanes);
    commit(root, emit, state.phase, |e| {
        e.outcome = Some(outcome);
        (e.phase, e.stage) = match outcome {
            ExitOutcome::Finish => (ExitPhase::Finishing, Some(ExitStage::Land)),
            ExitOutcome::Pause => (ExitPhase::Pausing, Some(ExitStage::WrapUp)),
        };
        e.lanes = facts.lanes;
        e.reasons = reasons;
        e.started_at = Some(now);
        e.waiting_for.clear();
    })?;
    Ok(())
}

fn set_lane(e: &mut ExitState, lane: &str, state: LaneExit, detail: Option<String>) {
    if let Some(l) = e.lanes.iter_mut().find(|l| l.lane == lane) {
        l.state = state;
        l.detail = detail;
    }
}

/// Why a lane's checks didn't pass, in one line.
fn failing_checks(test: &pons_engine::TestOutcome) -> String {
    let failed: Vec<String> = test
        .results
        .iter()
        .filter(|r| r.status != CheckStatus::Pass)
        .map(|r| {
            let summary = r.summary.lines().next().unwrap_or("").trim();
            if summary.is_empty() {
                format!("{} ({})", r.name, r.status.as_str())
            } else {
                format!("{} ({}: {summary})", r.name, r.status.as_str())
            }
        })
        .collect();
    if failed.is_empty() {
        "its checks didn't pass".into()
    } else {
        format!("checks failed: {}", failed.join(", "))
    }
}

/// Test and land each finished lane, oldest first, removing it once it's
/// landed. A lane that doesn't pass (or conflicts, or needs an approval)
/// turns the finish into a pause.
async fn land_step(root: &Path, state: &ExitState, emit: Emit<'_>) -> Result<(), String> {
    let ready: Vec<String> = state
        .lanes
        .iter()
        .filter(|l| l.state == LaneExit::Ready)
        .map(|l| l.lane.clone())
        .collect();
    for lane in ready {
        commit(root, emit, ExitPhase::Finishing, |e| {
            set_lane(
                e,
                &lane,
                LaneExit::Ready,
                Some("testing and landing".into()),
            )
        })?;
        let (to, detail) = match crate::land_tested(root, &lane).await {
            Ok(tested) if tested.land.is_some() => {
                let removed = dispatch(root, Request::LaneRemove { lane: lane.clone() }).await;
                (
                    LaneExit::Landed,
                    match removed {
                        Ok(_) => "landed; lane removed".to_owned(),
                        Err(e) => format!("landed; removing the lane failed: {e}"),
                    },
                )
            }
            Ok(tested) => (LaneExit::Blocked, failing_checks(&tested.test)),
            Err(e) => (LaneExit::Blocked, e),
        };
        commit(root, emit, ExitPhase::Finishing, |e| {
            set_lane(e, &lane, to, Some(detail))
        })?;
    }
    commit(root, emit, ExitPhase::Finishing, |e| {
        let reasons = blocked_reasons(&e.lanes);
        if !reasons.is_empty() {
            e.phase = ExitPhase::Pausing;
            e.outcome = Some(ExitOutcome::Pause);
            e.reasons = reasons;
        }
        e.stage = Some(ExitStage::WrapUp);
    })?;
    Ok(())
}

/// Send the chat its wrap-up message once it's idle, then wait for the turn
/// that answers it.
async fn wrap_up_step(root: &Path, state: &ExitState, emit: Emit<'_>) -> Result<(), String> {
    let Some(id) = state.message else {
        let chat = chat::status(root);
        if chat.running || !chat.queue.is_empty() {
            let busy = vec!["the main chat to finish its turn".to_owned()];
            if state.waiting_for != busy {
                commit(root, emit, state.phase, |e| e.waiting_for = busy)?;
            }
            return Ok(());
        }
        let prompt = prompt(root, state).await?;
        let sent = chat::send(
            root,
            &chat::ChatSendOptions {
                text: prompt,
                from: Some("pons".into()),
                event: Some(EXIT_SOURCE.into()),
                ..Default::default()
            },
        )?;
        commit(root, emit, state.phase, |e| {
            e.message = Some(sent.id);
            e.stage = Some(ExitStage::WrapUp);
            e.waiting_for = vec!["the main chat's wrap-up".to_owned()];
        })?;
        return Ok(());
    };
    match chat::message_turn(root, id) {
        chat::MessageTurn::Pending => Ok(()),
        chat::MessageTurn::Ended { ok, error, result } => {
            commit(root, emit, state.phase, |e| {
                e.report = result.map(|r| crate::agents::clip(&r, 4000));
                if !ok {
                    e.error = Some(format!(
                        "the main chat's wrap-up didn't finish: {}",
                        error.unwrap_or_else(|| "it was stopped".into())
                    ));
                }
                e.waiting_for.clear();
                e.stage = Some(ExitStage::Publish);
            })?;
            Ok(())
        }
    }
}

/// Where the remote steps go, or why they're skipped.
enum RemotePlan {
    To(String),
    Skip(String),
}

fn remote_plan(remote: &pons_engine::RemoteStatus, trunk: bool) -> RemotePlan {
    match &remote.remote {
        None => RemotePlan::Skip("this repo has no git remote".into()),
        Some(_) if remote.authority == pons_core::config::Authority::Local => RemotePlan::Skip(
            "Pons owns this repo's trunk (local authority), so nothing goes to the remote".into(),
        ),
        Some(_) if trunk && remote.land_via == pons_core::config::LandVia::Pr => RemotePlan::Skip(
            "this repo publishes landings through pull requests (`pons publish`)".into(),
        ),
        Some(name) => RemotePlan::To(name.clone()),
    }
}

async fn remote_status(root: &Path) -> Result<pons_engine::RemoteStatus, String> {
    decode(
        dispatch(
            root,
            Request::Authority {
                set: None,
                remote: None,
                land_via: None,
            },
        )
        .await?,
    )
}

async fn deploy_command(root: &Path) -> Result<Option<String>, String> {
    let settings: crate::DeploySettings = decode(
        dispatch(
            root,
            Request::Deploy {
                set: None,
                clear: false,
            },
        )
        .await?,
    )?;
    Ok(settings.command)
}

/// Lanes a pause saves: unfinished work with changes.
fn unfinished(lanes: &[ExitLane]) -> impl Iterator<Item = &ExitLane> {
    lanes
        .iter()
        .filter(|l| matches!(l.state, LaneExit::Ready | LaneExit::Blocked) && l.files > 0)
}

fn bullets(lines: &[String], empty: &str) -> String {
    if lines.is_empty() {
        format!("- {empty}")
    } else {
        lines
            .iter()
            .map(|l| format!("- {l}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn lane_line(l: &ExitLane) -> String {
    let issue = l
        .issue
        .as_deref()
        .map(|i| format!(" ({i})"))
        .unwrap_or_default();
    let detail = l
        .detail
        .as_deref()
        .map(|d| format!(": {d}"))
        .unwrap_or_default();
    format!("`{}`{issue}, {}{detail}", l.lane, l.intent)
}

/// The wrap-up message for the chat.
async fn prompt(root: &Path, state: &ExitState) -> Result<String, String> {
    let remote = remote_status(root).await?;
    let (finish, pause) = PROMPT
        .split_once("<!-- pause -->")
        .expect("exit prompt has a pause section");
    let finish = finish.trim_start_matches("<!-- finish -->").trim();
    let pause = pause.trim();
    if state.outcome == Some(ExitOutcome::Finish) {
        let landed: Vec<String> = state
            .lanes
            .iter()
            .filter(|l| l.state == LaneExit::Landed)
            .map(|l| format!("Landed {}", lane_line(l)))
            .collect();
        let kept: Vec<String> = state
            .lanes
            .iter()
            .filter(|l| l.state == LaneExit::Kept)
            .map(|l| format!("Left alone {}", lane_line(l)))
            .collect();
        let push_plan = match remote_plan(&remote, true) {
            RemotePlan::To(name) => format!("pushes trunk to {name}"),
            RemotePlan::Skip(why) => format!("won't push trunk ({why})"),
        };
        let deploy_plan = match deploy_command(root).await? {
            Some(cmd) => format!("then runs the repo's deploy command (`{cmd}`)"),
            None => "skips deploying (no deploy command is set for this repo)".to_owned(),
        };
        Ok(finish
            .replace("{landed}", &bullets(&landed, "Nothing was ready to land."))
            .replace(
                "{left}",
                &if kept.is_empty() {
                    String::new()
                } else {
                    bullets(&kept, "")
                },
            )
            .replace("{push_plan}", &push_plan)
            .replace("{deploy_plan}", &deploy_plan))
    } else {
        let lanes: Vec<String> = state
            .lanes
            .iter()
            .filter(|l| matches!(l.state, LaneExit::Ready | LaneExit::Blocked))
            .map(lane_line)
            .collect();
        let save_plan = match remote_plan(&remote, false) {
            RemotePlan::To(name) => format!(
                "saves each lane with changes to its own `pons/wip/<lane>` branch on {name} (never trunk, never a force push)"
            ),
            RemotePlan::Skip(why) => {
                format!("can't save the lanes to a remote ({why}); they stay on this machine")
            }
        };
        Ok(pause
            .replace(
                "{reasons}",
                &bullets(&state.reasons, "(no reason recorded)"),
            )
            .replace("{lanes}", &bullets(&lanes, "(no unfinished lanes)"))
            .replace("{save_plan}", &save_plan))
    }
}

/// Finish: push trunk, then deploy. Pause: save the unfinished lanes.
async fn publish_step(root: &Path, state: &ExitState, emit: Emit<'_>) -> Result<(), String> {
    let remote = remote_status(root).await?;
    let wrapped = state.error.is_none();
    if state.outcome == Some(ExitOutcome::Finish) {
        let (push, pushed) = match remote_plan(&remote, true) {
            RemotePlan::Skip(why) => (format!("not pushed: {why}"), true),
            RemotePlan::To(_) => match dispatch(root, Request::Push)
                .await
                .and_then(decode::<pons_engine::PushOutcome>)
            {
                Ok(p) if p.pushed => (format!("pushed trunk to {}", p.remote), true),
                Ok(p) => (format!("{} already had trunk", p.remote), true),
                Err(e) => (format!("push failed: {e}"), false),
            },
        };
        let (deploy, deployed) = if !pushed {
            ("skipped: the push failed".to_owned(), true)
        } else if !wrapped {
            ("skipped: the wrap-up didn't finish".to_owned(), true)
        } else {
            match deploy_command(root).await? {
                None => (
                    "skipped: no deploy command is set for this repo".to_owned(),
                    true,
                ),
                Some(cmd) => run_deploy(root, &cmd).await,
            }
        };
        let landed: Vec<&str> = state
            .lanes
            .iter()
            .filter(|l| l.state == LaneExit::Landed)
            .map(|l| l.lane.as_str())
            .collect();
        let ok = pushed && deployed && wrapped;
        let summary = format!(
            "{} Landed: {}. Trunk: {push}. Deploy: {deploy}.",
            if ok {
                "Finished."
            } else {
                "Finished with problems."
            },
            if landed.is_empty() {
                "nothing".to_owned()
            } else {
                landed.join(", ")
            }
        );
        commit(root, emit, ExitPhase::Finishing, |e| {
            e.push = Some(push.clone());
            e.deploy = Some(deploy.clone());
            e.phase = if ok {
                ExitPhase::Done
            } else {
                ExitPhase::Failed
            };
            if e.error.is_none() && !ok {
                e.error = Some(if pushed { deploy.clone() } else { push.clone() });
            }
            e.finished_at = Some(now_ms());
            e.waiting_for.clear();
            e.summary = Some(summary.clone());
        })?;
        notice(root, &format!("Queued exit: {summary}"), emit)?;
        return Ok(());
    }

    let lanes: Vec<String> = unfinished(&state.lanes).map(|l| l.lane.clone()).collect();
    let mut saved = Vec::new();
    let mut problems = Vec::new();
    let mut results: Vec<(String, LaneExit, String)> = Vec::new();
    match remote_plan(&remote, false) {
        RemotePlan::Skip(why) => {
            if !lanes.is_empty() {
                problems.push(format!("lanes not saved: {why}"));
            }
        }
        RemotePlan::To(_) => {
            for lane in &lanes {
                let was = state
                    .lanes
                    .iter()
                    .find(|l| &l.lane == lane)
                    .and_then(|l| l.detail.clone());
                match dispatch(root, Request::PushLane { lane: lane.clone() })
                    .await
                    .and_then(decode::<pons_engine::LanePush>)
                {
                    Ok(p) => {
                        let place = format!("{}/{}", p.remote, p.branch);
                        saved.push(format!("{lane} → {place}"));
                        let detail = match was {
                            Some(why) => format!("{why}; saved to {place}"),
                            None => format!("saved to {place}"),
                        };
                        results.push((lane.clone(), LaneExit::Saved, detail));
                    }
                    Err(e) => {
                        problems.push(format!("saving {lane} failed: {e}"));
                        let detail = match was {
                            Some(why) => format!("{why}; saving failed: {e}"),
                            None => format!("saving failed: {e}"),
                        };
                        results.push((lane.clone(), LaneExit::Blocked, detail));
                    }
                }
            }
        }
    }
    let push = if lanes.is_empty() {
        "no unfinished lanes to save".to_owned()
    } else if saved.is_empty() {
        problems.join("; ")
    } else {
        format!("saved {}", saved.join(", "))
    };
    let ok = wrapped && problems.iter().all(|p| p.starts_with("lanes not saved"));
    let summary = format!(
        "{} {}. Saved: {}.",
        if ok {
            "Paused."
        } else {
            "Paused with problems."
        },
        if state.reasons.is_empty() {
            "Nothing was blocked".to_owned()
        } else {
            state.reasons.join("; ")
        },
        if problems.is_empty() || !saved.is_empty() {
            push.clone()
        } else {
            problems.join("; ")
        }
    );
    commit(root, emit, ExitPhase::Pausing, |e| {
        for (lane, to, detail) in results {
            set_lane(e, &lane, to, Some(detail));
        }
        e.push = Some(push.clone());
        e.deploy = Some("skipped: a paused exit never deploys".into());
        e.phase = if ok {
            ExitPhase::Done
        } else {
            ExitPhase::Failed
        };
        if e.error.is_none() && !ok {
            e.error = Some(problems.join("; "));
        }
        e.finished_at = Some(now_ms());
        e.waiting_for.clear();
        e.summary = Some(summary.clone());
    })?;
    notice(root, &format!("Queued exit: {summary}"), emit)?;
    Ok(())
}

/// A notice line in the main chat, emitted like the chat's own entries.
fn notice(root: &Path, text: &str, emit: Emit<'_>) -> Result<(), String> {
    let entries = chat::notice(root, text)?;
    chat::emit_entries(root, &entries, emit);
    Ok(())
}

/// Run the deploy command in the main checkout (its own process group,
/// output in `exit-deploy.log` next to `exit.json`), with a timeout.
async fn run_deploy(root: &Path, cmd: &str) -> (String, bool) {
    let root = root.to_owned();
    let cmd = cmd.to_owned();
    let timeout = deploy_timeout();
    tokio::task::spawn_blocking(move || deploy_blocking(&root, &cmd, timeout))
        .await
        .unwrap_or_else(|e| (format!("`{cmd}` didn't run: {e}", cmd = "deploy"), false))
}

fn deploy_blocking(root: &Path, cmd: &str, timeout: Duration) -> (String, bool) {
    use pons_platform::process::Tree;
    use std::process::Stdio;
    let log = chat::chat_dir(root).join("exit-deploy.log");
    let out = match pons_platform::private::create(&log) {
        Ok(f) => f,
        Err(e) => return (format!("`{cmd}` didn't run: {e}"), false),
    };
    let err = match out.try_clone() {
        Ok(f) => f,
        Err(e) => return (format!("`{cmd}` didn't run: {e}"), false),
    };
    let started = pons_core::shell::configured()
        .and_then(|shell| shell.command(cmd))
        .and_then(|mut command| {
            command
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(err);
            Tree::spawn(&mut command).map_err(|e| e.to_string())
        });
    let mut tree = match started {
        Ok(tree) => tree,
        Err(e) => return (format!("`{cmd}` didn't run: {e}"), false),
    };
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match tree.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() >= deadline => {
                // `kill` says whether it worked.
                let _ = tree.terminate();
                std::thread::sleep(Duration::from_secs(2));
                let left = match tree.kill() {
                    Ok(()) => String::new(),
                    Err(e) => format!(" and couldn't be stopped, so it may still be running: {e}"),
                };
                return (
                    format!(
                        "`{cmd}` timed out after {} s{left} (output: {})",
                        timeout.as_secs(),
                        log.display()
                    ),
                    false,
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return (format!("`{cmd}`: {e}"), false),
        }
    };
    if status.success() {
        (format!("ran `{cmd}`"), true)
    } else {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(3).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        (
            format!(
                "`{cmd}` failed ({status}){}",
                if tail.is_empty() {
                    String::new()
                } else {
                    format!(": {}", tail.join(" / "))
                }
            ),
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(name: &str, state: LaneExit, detail: Option<&str>) -> ExitLane {
        ExitLane {
            lane: name.into(),
            intent: format!("do {name}"),
            issue: None,
            files: 1,
            state,
            detail: detail.map(str::to_owned),
        }
    }

    #[test]
    fn finishes_only_when_nothing_is_blocked() {
        let clean = [
            lane("a", LaneExit::Ready, None),
            lane("b", LaneExit::Kept, Some("no changes")),
        ];
        assert_eq!(decide(&clean), (ExitOutcome::Finish, vec![]));
        let blocked = [
            lane("a", LaneExit::Ready, None),
            lane("b", LaneExit::Blocked, Some("its agent failed (exit 1)")),
        ];
        assert_eq!(
            decide(&blocked),
            (
                ExitOutcome::Pause,
                vec!["b: its agent failed (exit 1)".to_owned()]
            )
        );
        assert_eq!(decide(&[]).0, ExitOutcome::Finish);
    }

    #[test]
    fn pause_saves_unfinished_lanes_with_changes() {
        let mut empty = lane("c", LaneExit::Blocked, Some("its agent failed"));
        empty.files = 0;
        let lanes = [
            lane("a", LaneExit::Ready, None),
            lane("b", LaneExit::Blocked, Some("conflicts")),
            lane("d", LaneExit::Landed, None),
            lane("e", LaneExit::Kept, None),
            empty,
        ];
        let names: Vec<&str> = unfinished(&lanes).map(|l| l.lane.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn prompt_sections_have_their_placeholders() {
        let (finish, pause) = PROMPT.split_once("<!-- pause -->").unwrap();
        for p in ["{landed}", "{left}", "{push_plan}", "{deploy_plan}"] {
            assert!(finish.contains(p), "finish lacks {p}");
        }
        for p in ["{reasons}", "{lanes}", "{save_plan}"] {
            assert!(pause.contains(p), "pause lacks {p}");
        }
        // The rules the issue sets.
        assert!(pause.contains("Nothing lands and nothing deploys"));
        assert!(pause.contains("never call a failing or unrun check passing"));
        assert!(finish.contains("don't push or deploy yourself"));
        for tool in [
            "pons_lane_new",
            "pons_review",
            "pons_land",
            "pons_lane_rm",
            "pons_issue_comment",
            "pons_issue_close",
            "pons_note",
        ] {
            assert!(PROMPT.contains(&format!("`{tool}")), "prompt lacks {tool}");
        }
    }

    #[test]
    fn queue_cancel_and_dismiss() {
        let home = crate::chat::tests::temp_home();
        let root = home.join("repo-exit");
        std::fs::create_dir_all(&root).unwrap();
        let e = queue(&root, Some("human:aron".into())).unwrap();
        assert_eq!(e.phase, ExitPhase::Queued);
        #[cfg(unix)]
        crate::chat::tests::assert_private(&file(&root));
        assert!(active(&root));
        assert!(queue(&root, None).is_err(), "one at a time");
        assert!(
            queue(&home.join("repo-exit-other"), Some("agent:claude".into())).is_err(),
            "agents can't queue an exit"
        );
        let cancelled = cancel(&root).unwrap().unwrap();
        assert_eq!(cancelled.phase, ExitPhase::Cancelled);
        assert!(!active(&root));
        assert_eq!(cancel(&root).unwrap(), None, "dismissed");
        assert!(status(&root).is_none());
        assert!(cancel(&root).is_err());

        // Finishing can't be cancelled.
        queue(&root, None).unwrap();
        update(&root, |slot| {
            slot.as_mut().unwrap().phase = ExitPhase::Finishing;
            slot.as_mut().unwrap().stage = Some(ExitStage::WrapUp);
            Ok(())
        })
        .unwrap();
        assert!(wrapping_up(&root));
        assert!(suppresses_events(&root));
        assert!(cancel(&root).is_err());
    }
}
