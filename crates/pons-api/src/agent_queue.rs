//! The per-lane agent queue (#80): agents waiting to run in a lane, one at a
//! time, e.g. coder → tester → reviewer.
//!
//! - **Still one agent per lane.** A lane is one folder, so queued agents
//!   wait; `pons agent start <lane> --queue` adds one (creating the lane if
//!   it doesn't exist, starting at once if the lane is idle).
//! - **When the next one starts.** The lane is idle: its latest run has
//!   finished and no follow-up messages (#67) wait in its agent chat.
//!   Follow-ups for the running step therefore finish before the next
//!   queued agent starts; they belong to that step and keep its role.
//! - **Who starts it.** Whoever looks: the detached `pons agent worker
//!   <lane>` (started when an agent is queued behind a running one), and
//!   every read of the lane's agent chat or queue. No daemon needed.
//! - **Failure pauses.** When the step that just finished failed (non-zero
//!   exit, stopped, or Claude reporting an error) the queue pauses instead
//!   of starting the next agent, unless that step was started with
//!   `continue_on_failure`. The `agent_finished` notification ("Agent failed
//!   in …", with "queue paused") wakes the main chat so it can decide: fix
//!   it with a follow-up, `pons agent queue <lane> --resume`, or unqueue.
//! - **Each step joins the lane's agent chat** as a new session, with the
//!   step's role in its prompt. Role and tier are recorded on the run.
//! - **Agent settings (#90) resolve when it's queued**: the subscription,
//!   model and effort are filled in (and balanced, when none is named) by
//!   `resolve_agent` then, and kept on the queued agent, so the real agent
//!   is known while it waits (remote permission checks, the queue view).
//! - **Lifetime follows the lane**: once it lands or is removed, queued
//!   agents are dropped (with a notice in its chat).
//!
//! Storage: `~/.pons/agents/queues/<lane key>.json`, under `<key>.lock`.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::{self, AgentRun, AgentStartOptions, SpawnSpec, Step};
use crate::{Request, decode, dispatch};

/// An agent waiting in a lane's queue.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueuedAgent {
    /// `q<n>`, unique in the lane.
    pub id: String,
    /// Short description (the task, or the issue's title).
    pub task: String,
    /// What the agent is told (the task, or the issue and task).
    #[serde(default)]
    pub prompt: String,
    /// "claude" or "codex": the subscription the agent settings resolved
    /// when it was queued (#90), so it's known before it starts.
    pub agent: String,
    #[serde(default)]
    pub model: Option<String>,
    /// Effort level (resolved with the subscription); None: the CLI's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// How the subscription was picked, when Pons picked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<String>,
    /// The step's role (`coder`, `tester`, ..., or an agent settings role).
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub continue_on_failure: bool,
    #[serde(default)]
    pub issue: Option<String>,
    /// Who queued it, `kind:name`.
    #[serde(default)]
    pub from: String,
    /// Unix milliseconds.
    pub queued_at: i64,
}

/// Why a lane's queue stopped starting agents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuePause {
    /// The run that failed (or the queued agent that couldn't start).
    pub run_id: Option<String>,
    pub reason: String,
    /// Unix milliseconds.
    pub at: i64,
}

/// The public item remains unchanged. Old queues have no binding and
/// never gain a chat owner merely because a lane name matches.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredStep {
    #[serde(flatten)]
    item: QueuedAgent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<QueueBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QueueBinding {
    change: String,
    owner: Option<String>,
    fingerprint: String,
    /// Reserved before spawning. Never dispatch a marked step a second time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<String>,
}

fn fingerprint(
    repo: &str,
    lane: &str,
    change: &str,
    owner: &Option<String>,
    item: &QueuedAgent,
) -> String {
    use sha2::{Digest, Sha256};
    let bytes =
        serde_json::to_vec(&(repo, lane, change, owner, item)).expect("serializable queue item");
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl StoredStep {
    fn new(repo: &str, lane: &str, change: &str, owner: Option<String>, item: QueuedAgent) -> Self {
        let fingerprint = fingerprint(repo, lane, change, &owner, &item);
        Self {
            item,
            binding: Some(QueueBinding {
                change: change.into(),
                owner,
                fingerprint,
                launch: None,
            }),
        }
    }

    fn launch(&self) -> Option<&str> {
        self.binding.as_ref()?.launch.as_deref()
    }

    fn recover(&self, repo: &str, lane: &str, change: &str) -> Option<AgentRun> {
        let id = self.launch()?;
        if id.is_empty() || self.validate(repo, lane, change).is_err() {
            return None;
        }
        agents::observed_run(repo, lane, |run| {
            run.id == id
                && run.repo == repo
                && run.lane == lane
                && run.change_id.as_deref() == Some(change)
                && run.queue_id.as_deref() == Some(&self.item.id)
        })
    }

    fn validate(&self, repo: &str, lane: &str, change: &str) -> Result<(), String> {
        let Some(binding) = &self.binding else {
            return Ok(());
        };
        if change.is_empty()
            || binding.change != change
            || binding.fingerprint != fingerprint(repo, lane, change, &binding.owner, &self.item)
        {
            return Err("The queued step or its lane changed. Review and requeue the step.".into());
        }
        if let Some(owner) = &binding.owner
            && !crate::chat::threads::queue_owner_active(Path::new(repo), owner)
        {
            return Err(
                "The originating conversation is unavailable or on hold. Check it before resuming."
                    .into(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct QueueFile {
    repo: String,
    lane: String,
    #[serde(default)]
    items: Vec<StoredStep>,
    #[serde(default)]
    paused: Option<QueuePause>,
    /// The latest run already judged (pass/fail); it isn't judged again.
    #[serde(default)]
    judged: Option<String>,
    #[serde(default)]
    next_id: u64,
}

/// `pons agent queue <lane>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentQueue {
    pub repo: String,
    pub lane: String,
    /// Waiting agents, next first.
    pub items: Vec<QueuedAgent>,
    pub paused: Option<QueuePause>,
    /// The lane's current run, if any (running or the last one).
    pub current: Option<AgentRun>,
}

/// `pons agent start --queue`: started now, or queued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStartResult {
    pub queued: bool,
    /// The run it started, when the lane was idle (or new).
    pub run: Option<AgentRun>,
    /// The queued agent, when it waits.
    pub item: Option<QueuedAgent>,
    /// 1 = next.
    pub position: Option<usize>,
    pub paused: Option<QueuePause>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn queues_dir() -> PathBuf {
    pons_core::registry::pons_home()
        .join("agents")
        .join("queues")
}

fn path_for(repo: &str, lane: &str) -> PathBuf {
    queues_dir().join(format!("{}.json", agents::key(repo, lane)))
}

fn load_queue(repo: &str, lane: &str) -> Result<QueueFile, String> {
    let bytes = match std::fs::read(path_for(repo, lane)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(QueueFile {
                repo: repo.into(),
                lane: lane.into(),
                ..Default::default()
            });
        }
        Err(e) => return Err(format!("reading worker queue: {e}")),
    };
    let file: QueueFile = serde_json::from_slice(&bytes)
        .map_err(|_| "Cannot read the worker queue. Preserving it for recovery.")?;
    if file.repo != repo || file.lane != lane {
        return Err("Worker queue belongs to another lane".into());
    }
    Ok(file)
}

fn read_file(repo: &str, lane: &str) -> QueueFile {
    load_queue(repo, lane).unwrap_or_else(|reason| QueueFile {
        repo: repo.into(),
        lane: lane.into(),
        paused: Some(QueuePause {
            reason,
            run_id: None,
            at: 0,
        }),
        ..Default::default()
    })
}

/// The lane's queue as stored (no advancing).
pub(crate) fn read(repo: &str, lane: &str) -> AgentQueue {
    let f = read_file(repo, lane);
    AgentQueue {
        repo: f.repo,
        lane: f.lane,
        items: f.items.into_iter().map(|step| step.item).collect(),
        paused: f.paused,
        current: None,
    }
}

/// Whether agents wait and the queue isn't paused.
pub(crate) fn pending(repo: &str, lane: &str) -> bool {
    let f = read_file(repo, lane);
    !f.items.is_empty() && f.paused.is_none()
}

/// Read-modify-write under the lane queue lock. A launch also checkpoints
/// its reservation before spawning, which survives a failed final write.
fn update<T>(
    repo: &str,
    lane: &str,
    f: impl FnOnce(&mut QueueFile) -> Result<T, String>,
) -> Result<T, String> {
    let dir = queues_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // A queued agent keeps the lane's build output: a cleanup either sees
    // it queued or has finished moving things out.
    let _hold = crate::lane_clean::hold(Path::new(repo), lane)?;
    let key = agents::key(repo, lane);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{key}.lock")))
        .map_err(|e| format!("opening agent queue lock: {e}"))?;
    lock.lock()
        .map_err(|e| format!("locking agent queue: {e}"))?;
    let mut file = load_queue(repo, lane)?;
    let out = f(&mut file)?;
    save_queue(&file)?;
    drop(lock);
    Ok(out)
}

/// Called only with the queue lock held.
fn save_queue(file: &QueueFile) -> Result<(), String> {
    let path = path_for(&file.repo, &file.lane);
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    pons_platform::private::write(&tmp, serde_json::to_string_pretty(&file).unwrap())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("saving the agent queue: {e}"))?;
    Ok(())
}

fn root_string(repo: &Path) -> Result<(PathBuf, String), String> {
    let root = pons_engine::find_root(repo).map_err(|e| e.to_string())?;
    let s = root.to_string_lossy().into_owned();
    Ok((root, s))
}

/// The lane, if it exists (open or not).
async fn lane_view(root: &Path, lane: &str) -> Result<Option<pons_engine::LaneView>, String> {
    let lanes: Vec<pons_engine::LaneView> = decode(dispatch(root, Request::Lanes).await?)?;
    Ok(lanes.into_iter().find(|l| l.lane.name == lane))
}

/// The scope of an existing lane (None: no such lane). Remote callers check
/// queueing into a lane against its real scope, not the one they pass.
pub async fn existing_lane_scope(root: &Path, lane: &str) -> Option<Vec<String>> {
    lane_view(root, lane)
        .await
        .ok()
        .flatten()
        .map(|view| agents::lane_scope(&view))
}

/// Who queues an agent: `$PONS_ACTOR`, else the local user.
fn sender() -> String {
    std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string())
}

fn step_label(role: Option<&str>) -> String {
    role.map(|r| format!("{r} step"))
        .unwrap_or_else(|| "agent".to_owned())
}

/// The prompt for a queued step: its role, then its task.
fn step_prompt(item: &QueuedAgent) -> String {
    match &item.role {
        Some(role) => format!(
            "You are the {role} step in this lane's agent queue. Agents before you may have worked in this lane; \
             read their handoff note (`pons status`) before you start.\n\n{}",
            item.prompt
        ),
        None => item.prompt.clone(),
    }
}

/// `pons agent start --queue`: create the lane and start the agent if the
/// lane doesn't exist; start it in the lane if the lane is idle with
/// nothing queued; else queue it behind the others.
pub async fn agent_start_queued(
    repo: &Path,
    options: &AgentStartOptions,
) -> Result<AgentStartResult, String> {
    if options.without_sandbox {
        return Err(
            "only an agent that starts now can run without the sandbox: queued agents run in it"
                .into(),
        );
    }
    let (root, root_s) = root_string(repo)?;
    let lane = options.lane.as_str();
    let Some(view) = lane_view(&root, lane).await? else {
        let run = agents::agent_start_with(&root, options).await?;
        return Ok(AgentStartResult {
            queued: false,
            run: Some(run),
            item: None,
            position: None,
            paused: None,
        });
    };
    if view.lane.status != pons_core::LaneStatus::Open {
        return Err(format!(
            "lane {lane:?} is no longer open (it landed); start agents in a new lane"
        ));
    }
    let task = options.task.trim();
    let issue: Option<pons_core::issues::Issue> = match &options.issue {
        Some(i) => Some(decode(
            dispatch(&root, Request::IssueShow { issue: i.clone() }).await?,
        )?),
        None => None,
    };
    if task.is_empty() && issue.is_none() {
        return Err("give the agent a task (or an issue to work on)".into());
    }
    // Agent settings (#90): resolve subscription, model and effort now (a
    // queue step role runs as a worker), so the queued agent says which
    // agent will run.
    let choice = resolve_queued(&root, lane, &options.request()?)?;
    agents::check_agent(&choice.subscription)?;
    let step = options.step();
    let item = QueuedAgent {
        id: String::new(),
        task: match &issue {
            Some(i) if task.is_empty() => i.title.clone(),
            _ => task.to_owned(),
        },
        prompt: match &issue {
            Some(i) => agents::issue_prompt(i, task),
            None => task.to_owned(),
        },
        agent: choice.subscription.clone(),
        model: choice.model.clone(),
        effort: choice.effort.clone(),
        picked: (choice.reason != "requested").then(|| choice.reason.clone()),
        role: step.role,
        tier: step.tier,
        continue_on_failure: step.continue_on_failure,
        issue: issue.as_ref().map(|i| i.key.clone()),
        from: sender(),
        queued_at: now_ms(),
    };
    let current = agents::current_run(&root_s, lane);
    let idle = !current.as_ref().is_some_and(|r| r.running)
        && !crate::agent_chat::has_queued_messages(&root_s, lane);
    // It would start now: refused below the disk guard's action line, like
    // any new agent, and its warnings go on the run. (Queued behind a
    // running one, it waits.)
    let disk = if idle {
        crate::disk_guard::before_agent_start(&root).await?
    } else {
        Vec::new()
    };
    if idle && choice.delay_ms > 0 {
        // The "slow" soft cap, as for a direct start.
        tokio::time::sleep(std::time::Duration::from_millis(choice.delay_ms)).await;
    }
    let owner = crate::chat::tool_policy::queue_owner(&root)?;
    let queued = update(&root_s, lane, |f| {
        if idle && f.items.is_empty() && f.paused.is_none() {
            // Asked for in an idle lane: it starts now, whatever the last
            // run did.
            f.judged = current.as_ref().map(|r| r.id.clone());
        }
        let mut item = item.clone();
        f.next_id += 1;
        item.id = format!("q{}", f.next_id);
        f.items.push(StoredStep::new(
            &root_s,
            lane,
            &view.lane.change_id,
            owner,
            item.clone(),
        ));
        Ok((item, f.items.len(), f.paused.clone()))
    })?;
    let (item, position, paused) = queued;
    // Idle lane, nothing ahead: it starts now.
    let started = advance(&root, lane).await;
    match started {
        Some(run) if run.queue_id.as_deref() == Some(item.id.as_str()) => Ok(AgentStartResult {
            queued: false,
            run: Some(agents::with_warnings(run, disk)?),
            item: None,
            position: None,
            paused: None,
        }),
        _ => {
            let now = read_file(&root_s, lane);
            let position = now
                .items
                .iter()
                .position(|i| i.item.id == item.id)
                .map(|p| p + 1)
                .or(Some(position));
            agents_chat_notice(
                &root_s,
                lane,
                format!(
                    "{} {} queued: {}",
                    step_label(item.role.as_deref()),
                    item.id,
                    agents::clip(&item.task, 80)
                ),
            );
            crate::agent_chat::kick(&root, lane);
            Ok(AgentStartResult {
                queued: true,
                run: None,
                item: Some(item),
                position,
                paused: now.paused.or(paused),
            })
        }
    }
}

/// Resolve an agent queued in `lane` against the agent settings (#90). The
/// lane's running agent is left out of the load: the queued one starts after
/// it ends, so balancing shouldn't steer away from its subscription. Remote
/// callers use it to check the agent that will really run.
pub fn resolve_queued(
    repo: &Path,
    lane: &str,
    request: &crate::agent_options::AgentRequest,
) -> Result<crate::agent_options::AgentChoice, String> {
    let (root, root_s) = root_string(repo)?;
    let current = agents::current_run(&root_s, lane).filter(|r| r.running);
    crate::agent_options::resolve_agent_with(Some(&root), request, |load| {
        if let Some(run) = current
            && let Some(n) = load.running.get_mut(&run.agent)
        {
            *n = n.saturating_sub(1);
        }
    })
}

fn agents_chat_notice(repo: &str, lane: &str, text: String) {
    crate::agent_chat::notice(repo, lane, text);
}

/// `pons agent queue <lane>`: the waiting agents (moving the queue along
/// first). `resume` clears a pause.
pub async fn agent_queue(repo: &Path, lane: &str, resume: bool) -> Result<AgentQueue, String> {
    let (root, root_s) = root_string(repo)?;
    if resume {
        let was = update(&root_s, lane, |f| {
            let was = f.paused.take();
            // The failed run stays judged: resuming moves past it.
            Ok(was)
        })?;
        if was.is_some() {
            agents_chat_notice(&root_s, lane, "agent queue resumed".to_owned());
        }
    }
    advance(&root, lane).await;
    if pending(&root_s, lane) {
        crate::agent_chat::kick(&root, lane);
    }
    let mut q = read(&root_s, lane);
    q.current = agents::current_run(&root_s, lane);
    Ok(q)
}

/// `pons agent unqueue <lane> <id>`: remove a waiting agent (`q2` or `2`).
pub fn agent_unqueue(repo: &Path, lane: &str, id: &str) -> Result<AgentQueue, String> {
    let (_, root_s) = root_string(repo)?;
    let id = id.trim();
    let id = if id.starts_with('q') {
        id.to_owned()
    } else {
        format!("q{id}")
    };
    let removed = update(&root_s, lane, |f| {
        let before = f.items.len();
        let removed = f
            .items
            .iter()
            .find(|i| i.item.id == id)
            .map(|step| step.item.clone());
        f.items.retain(|i| i.item.id != id);
        if f.items.len() == before {
            return Err(format!(
                "no agent {id} is queued in lane {lane:?} (see `pons agent queue {lane}`)"
            ));
        }
        Ok(removed)
    })?;
    if let Some(item) = removed {
        agents_chat_notice(
            &root_s,
            lane,
            format!(
                "{} {} removed from the queue",
                step_label(item.role.as_deref()),
                item.id
            ),
        );
    }
    let mut q = read(&root_s, lane);
    q.current = agents::current_run(&root_s, lane);
    Ok(q)
}

/// The queued agent a remote caller would remove (for its permission check).
pub fn queued_item(repo: &Path, lane: &str, id: &str) -> Option<QueuedAgent> {
    let (_, root_s) = root_string(repo).ok()?;
    let id = id.trim();
    let id = if id.starts_with('q') {
        id.to_owned()
    } else {
        format!("q{id}")
    };
    read_file(&root_s, lane)
        .items
        .into_iter()
        .map(|step| step.item)
        .find(|i| i.id == id)
}

/// The agents waiting in a lane, next first (no advancing).
pub fn agent_queue_items(repo: &Path, lane: &str) -> Vec<QueuedAgent> {
    match root_string(repo) {
        Ok((_, root_s)) => read(&root_s, lane).items,
        Err(_) => Vec::new(),
    }
}

/// What to do with the lane now.
enum Next {
    Wait,
    Start,
}

/// Judge the lane's latest run and decide whether the next agent may start.
/// Pauses the queue (once per failed run) when the step failed.
fn decide(root_s: &str, lane: &str) -> Next {
    let f = read_file(root_s, lane);
    if f.items.is_empty() || f.paused.is_some() {
        return Next::Wait;
    }
    let current = agents::current_run(root_s, lane);
    if current.as_ref().is_some_and(|r| r.running) {
        return Next::Wait;
    }
    // Follow-ups for the current step go first.
    if crate::agent_chat::has_queued_messages(root_s, lane) {
        return Next::Wait;
    }
    let Some(run) = current else {
        return Next::Start;
    };
    if f.judged.as_deref() == Some(run.id.as_str()) {
        return Next::Start;
    }
    let failed = agents::run_failed(&run);
    let pause = failed && !run.continue_on_failure;
    let reason = format!(
        "the {} in lane {lane} failed ({}); {} queued agent{} wait. Resume with `pons agent queue {lane} --resume`, or remove them with `pons agent unqueue`",
        step_label(run.role.as_deref()),
        match run.exit_code {
            Some(0) => "it reported an error".to_owned(),
            Some(143) => "stopped".to_owned(),
            Some(code) => format!("exit {code}"),
            None => "its process went away".to_owned(),
        },
        f.items.len(),
        if f.items.len() == 1 { "" } else { "s" },
    );
    let paused = update(root_s, lane, |f| {
        if f.judged.as_deref() == Some(run.id.as_str()) {
            return Ok(f.paused.is_some());
        }
        f.judged = Some(run.id.clone());
        if pause {
            f.paused = Some(QueuePause {
                run_id: Some(run.id.clone()),
                reason: reason.clone(),
                at: now_ms(),
            });
            return Ok(true);
        }
        Ok(false)
    })
    .unwrap_or(true);
    if paused {
        if pause {
            agents_chat_notice(root_s, lane, format!("agent queue paused: {reason}"));
        }
        return Next::Wait;
    }
    Next::Start
}

fn uncertain_launch() -> QueuePause {
    QueuePause {
        run_id: None,
        reason: concat!(
            "A queued launch could not be verified. Check the worker before ",
            "removing this step. Resume will only check again."
        )
        .into(),
        at: now_ms(),
    }
}

/// Start the lane's next queued agent if the lane is idle (see the module
/// docs). Returns the run it started. Best effort: problems pause the queue
/// or drop it (lane gone) with a notice in the lane's agent chat.
pub(crate) async fn advance(root: &Path, lane: &str) -> Option<AgentRun> {
    let root_s = root.to_string_lossy().into_owned();
    let queue = read_file(&root_s, lane);
    let recovering = queue.items.first()?.launch().is_some();
    if queue.paused.is_some() || (!recovering && matches!(decide(&root_s, lane), Next::Wait)) {
        return None;
    }
    // The lane must still be open.
    let view = match lane_view(root, lane).await.ok()? {
        Some(view) if view.lane.status == pons_core::LaneStatus::Open => view,
        other => {
            let reason = if other.is_some() { "landed" } else { "removed" };
            let dropped = update(&root_s, lane, |f| Ok(std::mem::take(&mut f.items))).ok()?;
            if !dropped.is_empty() {
                agents_chat_notice(
                    &root_s,
                    lane,
                    format!(
                        "lane {lane} {reason}: {} queued agent{} dropped",
                        dropped.len(),
                        if dropped.len() == 1 { "" } else { "s" }
                    ),
                );
            }
            return None;
        }
    };
    let needs = crate::fix::trunk_project(root).await.secrets.needs;
    // Under the lock: check again (another process may have started one),
    // take the next agent and start it.
    let started = update(&root_s, lane, |f| {
        if f.items.is_empty() || f.paused.is_some() {
            return Ok(None);
        }
        // Another reader may have reconciled this item or persisted a
        // reservation since the unlocked read. Never follow it into a spawn.
        if f.items[0].launch().is_some() {
            if let Some(run) = f.items[0].recover(&root_s, lane, &view.lane.change_id) {
                return Ok(Some((run, f.items.remove(0))));
            }
            f.paused = Some(uncertain_launch());
            return Ok(None);
        }
        if recovering {
            return Ok(None);
        }
        let current = agents::current_run(&root_s, lane);
        if current.as_ref().is_some_and(|r| r.running)
            || current
                .as_ref()
                .is_some_and(|r| f.judged.as_deref() != Some(r.id.as_str()))
            || crate::agent_chat::has_queued_messages(&root_s, lane)
        {
            return Ok(None);
        }
        // The view predates settings resolution. Check the recorded change
        // again under the queue lock before any prompt is passed to a worker.
        let current_lane = pons_engine::PonsRepo::open(root)
            .and_then(|repo| repo.lane_records())
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|entry| entry.name == lane);
        if !current_lane.is_some_and(|entry| {
            entry.status == pons_core::LaneStatus::Open
                && entry.change_id == view.lane.change_id
                && entry.path == view.lane.path
        }) {
            f.paused = Some(QueuePause {
                run_id: None,
                reason: "The lane changed before dispatch. Check the queue.".into(),
                at: now_ms(),
            });
            return Ok(None);
        }
        if let Err(reason) = f.items[0].validate(&root_s, lane, &view.lane.change_id) {
            f.paused = Some(QueuePause {
                run_id: None,
                reason,
                at: now_ms(),
            });
            return Ok(None);
        }
        let item = &f.items[0].item;
        let spec = SpawnSpec {
            prompt: agents::lane_prompt(
                &step_prompt(item),
                &view.lane.path,
                &agents::lane_scope(&view),
            ),
            task: item.task.clone(),
            agent: item.agent.clone(),
            model: item.model.clone(),
            kind: "task".to_owned(),
            effort: item.effort.clone(),
            step: Step {
                role: item.role.clone(),
                tier: item.tier.clone(),
                continue_on_failure: item.continue_on_failure,
                queue_id: Some(item.id.clone()),
            },
            without_sandbox: false,
        };
        let launch = agents::spawn_reserved(&view, &needs, spec, None, || {
            let id = crate::chat::new_session_id();
            let step = &mut f.items[0];
            // Upgrade old items in place without assigning an owner.
            if step.binding.is_none() {
                *step =
                    StoredStep::new(&root_s, lane, &view.lane.change_id, None, step.item.clone());
            }
            step.validate(&root_s, lane, &view.lane.change_id)?;
            step.binding.as_mut().expect("bound step").launch = Some(id.clone());
            if let Err(error) = save_queue(f) {
                // Nothing reached the process launcher. Preserve the normal
                // retry path for pre-launch failures.
                if let Some(binding) = &mut f.items[0].binding {
                    binding.launch = None;
                }
                return Err(error);
            }
            Ok(Some(id))
        });
        match launch {
            Ok(run) => {
                let step = f.items.remove(0);
                let run = if step.item.picked.is_some() {
                    let run = AgentRun {
                        picked: step.item.picked.clone(),
                        ..run
                    };
                    agents::save_launch_metadata(&run)?;
                    run
                } else {
                    run
                };
                Ok(Some((run, step)))
            }
            Err(e) => {
                f.paused = Some(if f.items[0].launch().is_some() {
                    uncertain_launch()
                } else {
                    QueuePause {
                        run_id: None,
                        reason: format!("couldn't start queued agent {}: {e}", f.items[0].item.id),
                        at: now_ms(),
                    }
                });
                Ok(None)
            }
        }
    })
    .ok()
    .flatten();
    match started {
        Some((run, step)) => {
            let item = step.item;
            if let Some(owner) = step.binding.and_then(|binding| binding.owner)
                && run.queue_id.as_deref() == Some(&item.id)
                && run.lane == lane
                && run.change_id.as_deref() == Some(&view.lane.change_id)
            {
                crate::chat::threads::queued_worker_started(root, &owner, &run);
            }
            crate::agent_chat::started_from(&run, &item.prompt, &item.from);
            Some(run)
        }
        None => {
            if let Some(p) = read_file(&root_s, lane)
                .paused
                .filter(|p| p.run_id.is_none())
            {
                agents_chat_notice(&root_s, lane, format!("agent queue paused: {}", p.reason));
            }
            None
        }
    }
}

/// How many agents wait in the lane's queue (for notifications).
pub(crate) fn queued_count(repo: &str, lane: &str) -> usize {
    read_file(repo, lane).items.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn queued_prompts_are_private() {
        let root = crate::chat::tests::temp_home().join("repo-private-queue");
        let repo = root.to_str().unwrap();
        update(repo, "lane", |queue| {
            queue.items.push(StoredStep {
                binding: None,
                item: QueuedAgent {
                    prompt: "private task instructions".into(),
                    ..Default::default()
                },
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(
            read_file(repo, "lane").items[0].item.prompt,
            "private task instructions"
        );
        crate::chat::tests::assert_private(&path_for(repo, "lane"));
    }

    #[test]
    fn queue_binding_survives_restart_and_rejects_reused_names() {
        let root = crate::chat::tests::temp_home().join(crate::chat::new_session_id());
        let repo = root.to_str().unwrap();
        let item = QueuedAgent {
            id: "q1".into(),
            prompt: "private".into(),
            ..Default::default()
        };
        let legacy: StoredStep =
            serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();
        assert!(legacy.binding.is_none());
        update(repo, "one", |f| {
            f.items
                .push(StoredStep::new(repo, "one", "change", None, item.clone()));
            f.items.push(StoredStep::new(
                repo,
                "one",
                "change",
                Some("missing-chat".into()),
                QueuedAgent {
                    id: "q2".into(),
                    ..item.clone()
                },
            ));
            Ok(())
        })
        .unwrap();
        let view = serde_json::to_string(&read(repo, "one")).unwrap();
        assert!(!view.contains("binding") && !view.contains("missing-chat"));
        let mut persisted = load_queue(repo, "one").unwrap();
        assert!(persisted.items[1].validate(repo, "one", "change").is_err());
        let step = &mut persisted.items[0];
        step.validate(repo, "one", "change").unwrap();
        assert!(step.validate(repo, "two", "change").is_err());
        assert!(step.validate(repo, "one", "replacement").is_err());
        assert!(step.validate("another", "one", "change").is_err());
        step.item.prompt.push('!');
        assert!(step.validate(repo, "one", "change").is_err());
        let path = path_for(repo, "one");
        std::fs::write(&path, b"partial").unwrap();
        assert!(update(repo, "one", |_| Ok(())).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"partial");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn step_prompt_names_the_role() {
        let item = QueuedAgent {
            prompt: "run the tests".into(),
            role: Some("tester".into()),
            ..Default::default()
        };
        let p = step_prompt(&item);
        assert!(p.starts_with("You are the tester step"), "{p}");
        assert!(p.ends_with("run the tests"));
        let plain = QueuedAgent {
            prompt: "x".into(),
            ..Default::default()
        };
        assert_eq!(step_prompt(&plain), "x");
    }
}
