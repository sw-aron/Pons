//! Approvals in the chat (#68): permission requests from the main chat's
//! turns and from lane agents, answered by a person.
//!
//! - **Claude Code asks Pons.** Chat turns and Claude lane agents run with
//!   `--permission-prompt-tool mcp__pons__pons_permission_prompt`. Claude Code
//!   first applies the run's settings (allow and deny rules); anything they
//!   don't decide goes to that tool, which applies [`decide`] (the default
//!   policy plus "always allow" answers) and, when the answer is "ask",
//!   records a pending [`Approval`] here and waits for a person's answer.
//! - **Pons's own approvals** (a landing that changes protected paths or
//!   adds what look like secrets) surface the same way: `pons_land` called
//!   by the chat or an agent asks, and on "allow" records the person's
//!   approval or waiver and lands.
//! - **Storage** is the repo's chat state (`chat.json`, under the chat's
//!   lock): pending approvals plus the latest answered ones, and the "always
//!   allow" tools of the chat and of each agent lane. Each request and
//!   answer is also a transcript entry (`approval_request`,
//!   `approval_answer`), so the chat UI shows them as cards.
//! - **Nobody approves their own request**: answering needs a human actor,
//!   and the chat's and agents' MCP servers refuse `pons_chat_answer`.
//! - A pending approval expires (and the tool call is denied) after
//!   [`timeout`], or as soon as the process waiting for it is gone.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Chat, ChatEntryKind, ChatState, SELF_TOOLS, chat_dir, now_ms, read_state, update};

/// The MCP tool Claude Code asks for permission (`--permission-prompt-tool`).
pub const PROMPT_TOOL: &str = "mcp__pons__pons_permission_prompt";
/// How long a request waits for an answer before it's denied.
pub const DEFAULT_TIMEOUT_SECS: u64 = 30 * 60;
/// Answered approvals kept in the chat state (the transcript has them all).
const KEEP_ANSWERED: usize = 50;

/// How long a request waits: `$PONS_APPROVAL_TIMEOUT_SECS`, else
/// [`DEFAULT_TIMEOUT_SECS`].
pub fn timeout() -> std::time::Duration {
    let secs = std::env::var("PONS_APPROVAL_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|s| *s > 0.0)
        .unwrap_or(DEFAULT_TIMEOUT_SECS as f64);
    std::time::Duration::from_secs_f64(secs)
}

/// Where an approval stands.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Allowed,
    Denied,
    /// Nobody answered in time, or the waiting run went away.
    Expired,
    /// The run was stopped while it waited.
    Cancelled,
}

/// A permission request waiting for (or given) a person's answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Approval {
    pub id: u64,
    /// `tool` (Claude Code wants to use a tool), `protected_paths` (landing
    /// a change to protected paths) or `secrets` (landing what look like
    /// secrets).
    pub category: String,
    /// The tool as Claude Code names it (`Bash`, `mcp__pons__pons_land`), or
    /// the Pons action for Pons approvals (`pons_land`).
    pub tool: String,
    /// The tool's input (or the Pons approval's details).
    pub input: Value,
    /// One line for people.
    pub summary: String,
    /// `chat` (the main chat) or `agent` (a lane agent).
    pub requester: String,
    /// The agent's lane (for `agent`), or the lane a Pons approval is about.
    #[serde(default)]
    pub lane: Option<String>,
    /// Who asked, `agent:<name>[@model]`.
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// The chat turn it came from.
    #[serde(default)]
    pub turn: Option<u64>,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds; denied after this.
    pub expires_at: i64,
    pub status: ApprovalStatus,
    /// "Always allow this tool" (for the chat, or for the agent's lane).
    #[serde(default)]
    pub always: bool,
    #[serde(default)]
    pub answered_by: Option<String>,
    #[serde(default)]
    pub answered_at: Option<i64>,
    /// Why it was denied, expired or cancelled; or the person's note.
    #[serde(default)]
    pub message: Option<String>,
    /// The process waiting for the answer (`pons mcp`); 0 if none.
    #[serde(default)]
    pub waiter_pid: u32,
}

/// What a run asks for (`Request::ChatApprovalRequest`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApprovalRequest {
    pub category: String,
    pub tool: String,
    #[serde(default)]
    pub input: Value,
    pub summary: String,
    pub requester: String,
    #[serde(default)]
    pub lane: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    #[serde(default)]
    pub waiter_pid: u32,
    /// Seconds to wait; default [`timeout`].
    #[serde(default)]
    pub timeout_secs: Option<f64>,
}

/// A person's answer (`Request::ChatAnswer`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApprovalAnswer {
    pub id: u64,
    pub allow: bool,
    /// Also allow this tool from now on (for the chat, or the agent's lane).
    #[serde(default)]
    pub always: bool,
    #[serde(default)]
    pub message: Option<String>,
    /// Who answers, `human:<name>`; defaults to the local user. Agents can't.
    #[serde(default)]
    pub by: Option<String>,
}

impl Approval {
    /// Whether a pending approval can't be answered any more: past its
    /// deadline, or its waiter is gone.
    fn stale(&self, now: i64) -> Option<&'static str> {
        if self.status != ApprovalStatus::Pending {
            return None;
        }
        if now >= self.expires_at {
            return Some("nobody answered in time");
        }
        if self.waiter_pid > 0 && !crate::agents::pid_alive(self.waiter_pid) {
            return Some("the run that asked is gone");
        }
        None
    }
}

/// Record a request and its transcript entry. Returns it pending.
pub fn request(root: &Path, req: &ApprovalRequest) -> Result<Approval, String> {
    if req.tool.trim().is_empty() {
        return Err("an approval needs a tool".into());
    }
    if !matches!(req.requester.as_str(), "chat" | "agent") {
        return Err(format!(
            "requester must be chat or agent, not {:?}",
            req.requester
        ));
    }
    let wait = req
        .timeout_secs
        .filter(|s| *s > 0.0)
        .map(std::time::Duration::from_secs_f64)
        .unwrap_or_else(timeout);
    let (approval, _) = update(root, |chat| {
        chat.state.last_approval += 1;
        let now = now_ms();
        let turn = (req.requester == "chat")
            .then(|| chat.state.running.as_ref().map(|r| r.turn))
            .flatten();
        let approval = Approval {
            id: chat.state.last_approval,
            category: if req.category.is_empty() {
                "tool".into()
            } else {
                req.category.clone()
            },
            tool: req.tool.clone(),
            input: req.input.clone(),
            summary: req.summary.clone(),
            requester: req.requester.clone(),
            lane: req.lane.clone(),
            actor: req.actor.clone(),
            tool_use_id: req.tool_use_id.clone(),
            turn,
            created_at: now,
            expires_at: now + wait.as_millis() as i64,
            status: ApprovalStatus::Pending,
            always: false,
            answered_by: None,
            answered_at: None,
            message: None,
            waiter_pid: req.waiter_pid,
        };
        chat.push(
            turn,
            None,
            ChatEntryKind::ApprovalRequest {
                id: approval.id,
                category: approval.category.clone(),
                tool: approval.tool.clone(),
                input: approval.input.clone(),
                summary: approval.summary.clone(),
                requester: approval.requester.clone(),
                lane: approval.lane.clone(),
            },
        );
        chat.state.approvals.push(approval.clone());
        Ok(approval)
    })?;
    Ok(approval)
}

/// One approval as stored (a stale pending one reads as expired).
pub fn get(root: &Path, id: u64) -> Option<Approval> {
    let state = read_state(&chat_dir(root), root);
    let mut approval = state.approvals.into_iter().find(|a| a.id == id)?;
    if let Some(why) = approval.stale(now_ms()) {
        approval.status = ApprovalStatus::Expired;
        approval.message = Some(why.into());
    }
    Some(approval)
}

/// Pending approvals, oldest first; with `all`, the recently answered ones
/// too. Stale ones are marked expired first.
pub fn list(root: &Path, all: bool) -> Vec<Approval> {
    let dir = chat_dir(root);
    if !dir.join("chat.json").exists() {
        return Vec::new();
    }
    let now = now_ms();
    let state = read_state(&dir, root);
    let approvals = if state.approvals.iter().any(|a| a.stale(now).is_some()) {
        update(root, |chat| {
            expire_stale(chat);
            Ok(chat.state.approvals.clone())
        })
        .map(|(a, _)| a)
        .unwrap_or(state.approvals)
    } else {
        state.approvals
    };
    approvals
        .into_iter()
        .filter(|a| all || a.status == ApprovalStatus::Pending)
        .collect()
}

/// The pending approvals in a state (for status).
pub(crate) fn pending(state: &ChatState) -> Vec<Approval> {
    let now = now_ms();
    state
        .approvals
        .iter()
        .filter(|a| a.status == ApprovalStatus::Pending && a.stale(now).is_none())
        .cloned()
        .collect()
}

/// Mark stale pending approvals expired (with their answer entries).
pub(crate) fn expire_stale(chat: &mut Chat) {
    let now = now_ms();
    let stale: Vec<(u64, &'static str)> = chat
        .state
        .approvals
        .iter()
        .filter_map(|a| a.stale(now).map(|why| (a.id, why)))
        .collect();
    for (id, why) in stale {
        close(
            chat,
            id,
            ApprovalStatus::Expired,
            None,
            Some(why.into()),
            false,
        );
    }
}

/// Settle approval `id` (if pending) and add its answer entry.
fn close(
    chat: &mut Chat,
    id: u64,
    status: ApprovalStatus,
    by: Option<String>,
    message: Option<String>,
    always: bool,
) -> Option<Approval> {
    let approval = chat.state.approvals.iter_mut().find(|a| a.id == id)?;
    if approval.status != ApprovalStatus::Pending {
        return None;
    }
    approval.status = status;
    approval.answered_by = by.clone();
    approval.answered_at = Some(now_ms());
    approval.message = message.clone();
    approval.always = always;
    let approval = approval.clone();
    if always && status == ApprovalStatus::Allowed {
        let list = match (&approval.requester[..], &approval.lane) {
            ("agent", Some(lane)) => chat.state.lane_always.entry(lane.clone()).or_default(),
            _ => &mut chat.state.always_allow,
        };
        if !list.contains(&approval.tool) {
            list.push(approval.tool.clone());
        }
    }
    chat.push(
        approval.turn,
        None,
        ChatEntryKind::ApprovalAnswer {
            id,
            status,
            always,
            by,
            message,
        },
    );
    // Keep pending ones and the latest answered.
    let answered = chat
        .state
        .approvals
        .iter()
        .filter(|a| a.status != ApprovalStatus::Pending)
        .count();
    if answered > KEEP_ANSWERED {
        let mut drop = answered - KEEP_ANSWERED;
        chat.state.approvals.retain(|a| {
            if drop > 0 && a.status != ApprovalStatus::Pending {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }
    Some(approval)
}

/// Answer a pending approval as a person. Refused for agent actors (no run
/// approves its own request), and for approvals already settled.
pub fn answer(root: &Path, answer: &ApprovalAnswer) -> Result<Approval, String> {
    let by = answer.by.clone().unwrap_or_else(|| {
        pons_core::Actor::human(std::env::var("USER").unwrap_or_else(|_| "me".into())).to_string()
    });
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only a person can answer an approval, not {by} (no run approves its own requests)"
        ));
    }
    let (approval, _) = update(root, |chat| {
        expire_stale(chat);
        let Some(current) = chat.state.approvals.iter().find(|a| a.id == answer.id) else {
            return Err(format!("no approval {}", answer.id));
        };
        if current.status != ApprovalStatus::Pending {
            return Err(format!(
                "approval {} is already {}",
                answer.id,
                status_word(current.status)
            ));
        }
        let status = if answer.allow {
            ApprovalStatus::Allowed
        } else {
            ApprovalStatus::Denied
        };
        let message = answer.message.clone().filter(|m| !m.trim().is_empty());
        close(
            chat,
            answer.id,
            status,
            Some(actor.to_string()),
            message,
            answer.always && answer.allow,
        )
        .ok_or_else(|| format!("approval {} is no longer pending", answer.id))
    })?;
    Ok(approval)
}

/// Expire a pending approval (its waiter gave up).
pub fn expire(root: &Path, id: u64, why: &str) -> Option<Approval> {
    update(root, |chat| {
        Ok(close(
            chat,
            id,
            ApprovalStatus::Expired,
            None,
            Some(why.into()),
            false,
        ))
    })
    .ok()
    .and_then(|(a, _)| a)
}

/// Cancel the pending approvals of the chat (`lane: None`) or of a lane's
/// agent, inside an update.
pub(crate) fn cancel_in(chat: &mut Chat, lane: Option<&str>, why: &str) {
    let ids: Vec<u64> = chat
        .state
        .approvals
        .iter()
        .filter(|a| a.status == ApprovalStatus::Pending)
        .filter(|a| match lane {
            None => a.requester == "chat",
            Some(lane) => a.requester == "agent" && a.lane.as_deref() == Some(lane),
        })
        .map(|a| a.id)
        .collect();
    for id in ids {
        close(
            chat,
            id,
            ApprovalStatus::Cancelled,
            None,
            Some(why.into()),
            false,
        );
    }
}

/// Cancel a lane agent's pending approvals (it was stopped).
pub fn cancel_lane(root: &Path, lane: &str, why: &str) {
    let dir = chat_dir(root);
    if !dir.join("chat.json").exists() {
        return;
    }
    let state = read_state(&dir, root);
    let any = state.approvals.iter().any(|a| {
        a.status == ApprovalStatus::Pending
            && a.requester == "agent"
            && a.lane.as_deref() == Some(lane)
    });
    if any {
        let _ = update(root, |chat| {
            cancel_in(chat, Some(lane), why);
            Ok(())
        });
    }
}

fn status_word(status: ApprovalStatus) -> &'static str {
    match status {
        ApprovalStatus::Pending => "pending",
        ApprovalStatus::Allowed => "allowed",
        ApprovalStatus::Denied => "denied",
        ApprovalStatus::Expired => "expired",
        ApprovalStatus::Cancelled => "cancelled",
    }
}

/// "Always allow" tools for the chat (`lane: None`) or a lane's agent.
pub fn always_allowed(root: &Path, lane: Option<&str>) -> Vec<String> {
    let state = read_state(&chat_dir(root), root);
    match lane {
        None => state.always_allow,
        Some(lane) => state.lane_always.get(lane).cloned().unwrap_or_default(),
    }
}

// ---------- policy ----------

/// Pons MCP tools that only read.
pub const PONS_READ_TOOLS: &[&str] = &[
    "pons_status",
    "pons_exit_status",
    "pons_lanes",
    "pons_log",
    "pons_why",
    "pons_ask",
    "pons_review",
    "pons_files",
    "pons_checkpoints",
    "pons_agents",
    "pons_agent_log",
    "pons_cost",
    "pons_scan",
    "pons_repos",
    "pons_issue_list",
    "pons_issue_show",
    "pons_queue_list",
    "pons_set_list",
    "pons_set_status",
    "pons_previews",
    "pons_preview_status",
    "pons_preview_logs",
    "pons_library_list",
    "pons_library_show",
    "pons_library_profile_list",
    "pons_assets",
    "pons_assets_drift",
    "pons_notify_list",
    "pons_agent_options",
    "pons_secret_list",
    "pons_daemon_status",
    "pons_remote_status",
    "pons_remote_can",
    "pons_chat_log",
    "pons_chat_open",
    "pons_chat_status",
    "pons_chat_sessions",
    "pons_chat_show",
    "pons_chat_briefing",
    "pons_chat_approvals",
    "pons_chat_run_output",
    "pons_tasks",
    "pons_task_status",
];

/// Pons MCP tools that only change lanes (their files, notes, scope,
/// checks, previews and agents), never trunk or settings.
pub const PONS_LANE_TOOLS: &[&str] = &[
    "pons_lane_new",
    "pons_lane_describe",
    "pons_lane_scope",
    "pons_note",
    "pons_snapshot",
    "pons_sync",
    "pons_undo",
    "pons_test",
    "pons_agent_start",
    "pons_agent_stop",
    "pons_agent_queue",
    "pons_agent_unqueue",
    "pons_preview_start",
    "pons_preview_stop",
    // Task tools start agents in their own lanes, like pons_agent_start;
    // the task tree's rules (workers can't, coordinators only their own
    // workers) are enforced by Pons itself (#79, #82).
    "pons_task_split",
    "pons_task_retry",
    "pons_task_step",
];

/// Pons MCP tools the main chat (not agents) may use without asking: its
/// small-task loop (land), its agents (message them) and big tasks (create
/// a root task, land it as one unit, #82).
pub const CHAT_ONLY_TOOLS: &[&str] = &[
    "pons_land",
    "pons_agent_send",
    "pons_agent_chat_log",
    "pons_task_new",
    "pons_task_land",
];

/// Pons MCP tools no chat or agent run may use: answering approvals,
/// queueing or cancelling an exit, setting the deploy command it runs,
/// `!` commands and the approval mode (#144) are a person's, and the prompt
/// tool is Claude Code's.
pub const PONS_NEVER: &[&str] = &[
    "pons_approve",
    "pons_chat_answer",
    "pons_chat_mode",
    "pons_permission_prompt",
    "pons_exit_queue",
    "pons_exit_cancel",
    "pons_deploy",
    // `!` commands are the person's own (#147).
    "pons_chat_run",
    "pons_chat_run_stop",
];

/// Pons MCP tools the main chat may use without asking during a queued
/// exit's wrap-up turn (#129): the person queued the exit to run
/// unattended, and closing or commenting on the issues the work addressed
/// is part of it. Issue writes stay local until `pons issue sync`.
pub const EXIT_WRAP_UP_TOOLS: &[&str] = &["pons_issue_comment", "pons_issue_close", "pons_lane_rm"];

/// Claude Code deny rules for Pons's own state under `~/.pons` that no run
/// may edit with its file tools, whatever the approval mode (#144): the
/// agent settings (the default approval mode), remote permissions and the
/// chats (approvals, the chosen mode). Lanes may live under `~/.pons` too,
/// so this names files rather than the whole directory.
pub fn pons_state_denies() -> Vec<String> {
    let home = pons_core::registry::pons_home();
    let home = std::fs::canonicalize(&home).unwrap_or(home);
    let targets = [
        format!("/{}", home.join("agents.toml").display()),
        format!("/{}", home.join("permissions.toml").display()),
        format!("/{}/**", home.join("chat").display()),
    ];
    EDIT_TOOLS
        .iter()
        .flat_map(|tool| targets.iter().map(move |t| format!("{tool}({t})")))
        .collect()
}

/// Claude Code tools that only read.
const READ_TOOLS: &[&str] = &["Read", "Glob", "Grep", "LS", "TodoWrite", "NotebookRead"];
/// Claude Code tools that write files.
pub const EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Who is asking, for [`decide`].
#[derive(Debug, Clone)]
pub enum Requester {
    /// The main chat; it may edit inside the lanes directory.
    Chat { lanes_dir: PathBuf },
    /// A lane agent; it may edit inside its lane (and scope).
    Agent {
        lane_path: PathBuf,
        scope: Vec<String>,
    },
}

/// What the policy says about a tool use.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Allow,
    Deny(String),
    Ask,
}

/// The default policy (#68): Pons read tools, lane-scoped Pons tools,
/// reading files and edits inside the run's lanes (the agent's lane and
/// scope) are allowed; edits to the main checkout and approving are denied;
/// tools in `always` are allowed; everything else asks a person.
pub fn decide(
    root: &Path,
    requester: &Requester,
    tool: &str,
    input: &Value,
    always: &[String],
) -> Decision {
    if let Some(pons) = tool.strip_prefix("mcp__pons__") {
        let chat = matches!(requester, Requester::Chat { .. });
        if PONS_NEVER.contains(&pons) || (chat && SELF_TOOLS.contains(&pons)) {
            return Decision::Deny(format!(
                "{pons} isn't available to {}; a person does that",
                if chat { "the main chat" } else { "agents" }
            ));
        }
        // Without a lane, sync and snapshot act on the main checkout.
        let lane_given = input.get("lane").is_some_and(|l| l.is_string());
        let lane_tool = PONS_LANE_TOOLS.contains(&pons)
            && (lane_given || !matches!(pons, "pons_sync" | "pons_snapshot"));
        if PONS_READ_TOOLS.contains(&pons) || lane_tool {
            return Decision::Allow;
        }
        // The main chat's small-task loop is lane -> edit -> land, so landing
        // and messaging its agents don't ask (checks, protected paths and
        // secret scanning still gate a landing). Agents still ask to land.
        if chat && CHAT_ONLY_TOOLS.contains(&pons) {
            return Decision::Allow;
        }
        if chat && EXIT_WRAP_UP_TOOLS.contains(&pons) && crate::exit::wrapping_up(root) {
            return Decision::Allow;
        }
    } else if READ_TOOLS.contains(&tool) {
        return Decision::Allow;
    } else if EDIT_TOOLS.contains(&tool) {
        let cwd = match requester {
            Requester::Chat { .. } => root,
            Requester::Agent { lane_path, .. } => lane_path.as_path(),
        };
        let Some(path) = input
            .get("file_path")
            .or_else(|| input.get("notebook_path"))
            .and_then(Value::as_str)
            .map(|p| resolve(cwd, p))
        else {
            return Decision::Ask;
        };
        let root = resolve(root, ".");
        match requester {
            Requester::Chat { lanes_dir } => {
                let lanes = resolve(lanes_dir, ".");
                if path.starts_with(&lanes) {
                    return Decision::Allow;
                }
                if path.starts_with(&root) {
                    return main_checkout_denied();
                }
            }
            Requester::Agent { lane_path, scope } => {
                let lane = resolve(lane_path, ".");
                if let Ok(rel) = path.strip_prefix(&lane) {
                    let rel = rel.to_string_lossy();
                    if scope.is_empty()
                        || scope
                            .iter()
                            .any(|g| pons_core::scope::glob_matches(g, &rel))
                    {
                        return Decision::Allow;
                    }
                    // Outside the scope: a person may still allow it.
                } else if path.starts_with(&root) {
                    return main_checkout_denied();
                }
            }
        }
    }
    if always.iter().any(|t| t == tool) {
        return Decision::Allow;
    }
    Decision::Ask
}

fn main_checkout_denied() -> Decision {
    Decision::Deny(
        "edits to the main checkout aren't allowed; work in a lane (pons_lane_new) and land it"
            .into(),
    )
}

/// `path` against `cwd`, with `.` and `..` resolved and symlinks in its
/// existing part followed (so `/tmp` and `/private/tmp` compare equal).
fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let joined = cwd.join(path);
    let mut clean = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other),
        }
    }
    // Canonicalize the longest existing ancestor, keep the rest.
    let mut rest = Vec::new();
    let mut base = clean.clone();
    loop {
        if let Ok(real) = std::fs::canonicalize(&base) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (base.file_name().map(|n| n.to_owned()), base.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                base = parent.to_owned();
            }
            _ => return clean,
        }
    }
}

/// A one-line description of a tool use, for the approval card.
pub fn summarize(tool: &str, input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    let name = tool.strip_prefix("mcp__pons__").unwrap_or(tool);
    let detail = match tool {
        "Bash" => s("command").map(|c| format!("run `{}`", crate::agents::clip(c, 200))),
        "WebFetch" => s("url").map(|u| format!("fetch {u}")),
        "WebSearch" => s("query").map(|q| format!("search the web for {q:?}")),
        t if EDIT_TOOLS.contains(&t) => s("file_path")
            .or_else(|| s("notebook_path"))
            .map(|p| format!("edit {p}")),
        _ => None,
    };
    detail.unwrap_or_else(|| match s("lane") {
        Some(lane) => format!("{name} {lane}"),
        None => crate::agents::tool_line(name, input)
            .trim_start_matches("→ ")
            .to_owned(),
    })
}

// ---------- running Claude Code with approvals (shared by chat and agents) ----------

/// The `claude` arguments that send permission prompts to Pons.
pub fn prompt_tool_args() -> Vec<String> {
    vec!["--permission-prompt-tool".into(), PROMPT_TOOL.into()]
}

/// Environment for a `claude` process that may wait on approvals: its MCP
/// tool calls must outlive [`timeout`] (`MCP_TOOL_TIMEOUT`, unless set).
pub fn claude_env(command: &mut std::process::Command) {
    if std::env::var_os("MCP_TOOL_TIMEOUT").is_none() {
        let ms = timeout().as_millis() + 120_000;
        command.env("MCP_TOOL_TIMEOUT", ms.to_string());
    }
}

/// An MCP config (`--mcp-config`) that runs this machine's `pons mcp` as
/// server `pons` with `env` (identity and context like `PONS_LANE`), plus
/// `PONS_HOME`, `PONS_SOCKET` and `PONS_DAEMON` from this process.
pub fn pons_mcp_config(env: &[(&str, String)]) -> Value {
    let mut vars = serde_json::Map::new();
    for (key, value) in env {
        vars.insert((*key).into(), value.clone().into());
    }
    for key in ["PONS_HOME", "PONS_SOCKET", "PONS_DAEMON"] {
        if let Ok(value) = std::env::var(key) {
            vars.insert(key.into(), value.into());
        }
    }
    json!({
        "mcpServers": {
            "pons": {
                "type": "stdio",
                "command": super::pons_bin(),
                "args": ["mcp"],
                "env": vars,
            }
        }
    })
}

/// Whether Claude lane agents ask through Pons (`PONS_AGENT_APPROVALS=0`
/// turns it off: anything their settings don't allow is refused, as before).
pub fn agent_approvals_enabled() -> bool {
    !std::env::var("PONS_AGENT_APPROVALS")
        .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
}

/// Refuse an owner-only change (the approval mode, #144) made from inside
/// a run: the main chat's and lane agents' processes, and every command
/// they start, carry `$PONS_CHAT` or `$PONS_LANE`, or an agent
/// `$PONS_ACTOR`. Pons requests also check the actor; this stops a run
/// before it claims to be someone else.
pub fn refuse_owner_only_in_runs(what: &str) -> Result<(), String> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let agent_actor = var("PONS_ACTOR").is_some_and(|a| a.trim().starts_with("agent:"));
    if var("PONS_CHAT").is_some() || var("PONS_LANE").is_some() || agent_actor {
        return Err(format!(
            "{what} is the owner's: the main chat and agents can't change it (change it in the app or with `pons chat mode` in your own terminal)"
        ));
    }
    Ok(())
}

// ---------- asking from a run (`pons mcp` inside a chat turn or agent) ----------

/// The run a `pons mcp` server serves, from its environment: the main chat
/// (`$PONS_CHAT`) or a lane agent (`$PONS_LANE`, `$PONS_AGENT_REPO`).
#[derive(Debug, Clone, PartialEq)]
pub enum RunContext {
    Chat { root: PathBuf },
    Agent { root: PathBuf, lane: String },
}

impl RunContext {
    pub fn from_env(cwd: &Path) -> Option<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        // The repo root as requests resolve it (canonical), so the chat
        // state found here is the one requests write.
        let root_of = |p: &Path| pons_engine::find_root(p).unwrap_or_else(|_| p.to_owned());
        if let Some(root) = var("PONS_CHAT") {
            return Some(Self::Chat {
                root: root_of(Path::new(&root)),
            });
        }
        let lane = var("PONS_LANE")?;
        let root = match var("PONS_AGENT_REPO") {
            Some(root) => root_of(Path::new(&root)),
            None => pons_engine::find_root(cwd).ok()?,
        };
        Some(Self::Agent { root, lane })
    }

    pub fn root(&self) -> &Path {
        match self {
            Self::Chat { root } | Self::Agent { root, .. } => root,
        }
    }

    fn lane(&self) -> Option<&str> {
        match self {
            Self::Chat { .. } => None,
            Self::Agent { lane, .. } => Some(lane),
        }
    }

    fn requester_name(&self) -> &'static str {
        match self {
            Self::Chat { .. } => "chat",
            Self::Agent { .. } => "agent",
        }
    }

    /// Who is asking, for [`decide`].
    async fn requester(&self) -> Result<Requester, String> {
        match self {
            Self::Chat { root } => Ok(Requester::Chat {
                lanes_dir: super::lanes_dir(root),
            }),
            Self::Agent { root, lane } => {
                let view: pons_engine::LaneView = crate::decode(
                    crate::dispatch(root, crate::Request::Status { lane: lane.clone() }).await?,
                )?;
                Ok(Requester::Agent {
                    lane_path: PathBuf::from(&view.lane.path),
                    scope: crate::agents::lane_scope(&view),
                })
            }
        }
    }
}

/// Record a request (through `ponsd` when it's up, so the app hears of it)
/// and wait for the answer. A request nobody answers in time expires.
pub async fn ask(ctx: &RunContext, mut req: ApprovalRequest) -> Result<Approval, String> {
    req.requester = ctx.requester_name().into();
    if req.lane.is_none() {
        req.lane = ctx.lane().map(str::to_owned);
    }
    if req.actor.is_none() {
        req.actor = std::env::var("PONS_ACTOR").ok();
    }
    req.waiter_pid = std::process::id();
    let root = ctx.root();
    let approval: Approval = crate::decode(
        crate::dispatch(root, crate::Request::ChatApprovalRequest { request: req }).await?,
    )?;
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let current = get(root, approval.id);
        match current {
            Some(a) if a.status == ApprovalStatus::Pending => {
                if now_ms() >= a.expires_at {
                    return Ok(expire(root, a.id, "nobody answered in time").unwrap_or(a));
                }
            }
            Some(a) => return Ok(a),
            None => return Err(format!("approval {} disappeared", approval.id)),
        }
    }
}

/// `pons_permission_prompt`: decide with the policy, ask a person when it
/// says so, and reply the way Claude Code expects.
pub async fn permission_prompt(
    ctx: &RunContext,
    tool: &str,
    input: &Value,
    tool_use_id: Option<String>,
) -> Value {
    let requester = match ctx.requester().await {
        Ok(r) => r,
        Err(e) => return prompt_reply(false, input, &format!("Pons couldn't check this: {e}")),
    };
    let always = always_allowed(ctx.root(), ctx.lane());
    match decide(ctx.root(), &requester, tool, input, &always) {
        Decision::Allow => prompt_reply(true, input, ""),
        Decision::Deny(why) => prompt_reply(false, input, &why),
        Decision::Ask => {
            let req = ApprovalRequest {
                category: "tool".into(),
                tool: tool.to_owned(),
                input: input.clone(),
                summary: summarize(tool, input),
                tool_use_id,
                ..Default::default()
            };
            match ask(ctx, req).await {
                Ok(a) => {
                    let message = match a.status {
                        ApprovalStatus::Allowed => String::new(),
                        ApprovalStatus::Denied => match &a.message {
                            Some(m) => format!("A person denied this: {m}"),
                            None => "A person denied this. Don't retry it; ask them or take another way.".into(),
                        },
                        _ => format!(
                            "Nobody approved this ({}).",
                            a.message.as_deref().unwrap_or("no answer")
                        ),
                    };
                    prompt_reply(a.status == ApprovalStatus::Allowed, input, &message)
                }
                Err(e) => prompt_reply(false, input, &format!("Pons couldn't ask: {e}")),
            }
        }
    }
}

/// `path:line` of each finding in a "looks like secrets" landing error.
fn secret_locations(error: &str) -> Vec<String> {
    let Some(start) = error.find("look like secrets: ") else {
        return Vec::new();
    };
    let rest = &error[start + "look like secrets: ".len()..];
    let rest = rest.split(". Remove").next().unwrap_or(rest);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in rest.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        if depth == 0 && c != ')' {
            current.push(c);
        }
    }
    out.push(current);
    out.into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Land through `land(allow_secrets)`; when a run (`ctx`) hits one of
/// Pons's own approvals (protected paths, secrets), ask a person and, on
/// "allow", record their approval (as them) or waive the findings, then
/// land again. Without a run the error is returned as it is.
pub async fn land_with_approvals<T, F, Fut>(
    ctx: Option<&RunContext>,
    lane: &str,
    mut allow_secrets: Vec<String>,
    mut land: F,
) -> Result<T, String>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    for _ in 0..4 {
        let error = match land(allow_secrets.clone()).await {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        let Some(ctx) = ctx else {
            return Err(error);
        };
        let (category, summary, found) = if error.contains("changes protected paths") {
            (
                "protected_paths",
                format!("land {lane}, which changes protected paths"),
                Vec::new(),
            )
        } else if error.contains("look like secrets") {
            let found = secret_locations(&error);
            if found.is_empty() {
                return Err(error);
            }
            (
                "secrets",
                format!(
                    "land {lane} although it adds what look like secrets ({})",
                    found.join(", ")
                ),
                found,
            )
        } else {
            return Err(error);
        };
        let approval = ask(
            ctx,
            ApprovalRequest {
                category: category.into(),
                tool: "pons_land".into(),
                input: json!({ "lane": lane, "error": error, "allow_secrets": found }),
                summary,
                lane: Some(lane.to_owned()),
                ..Default::default()
            },
        )
        .await?;
        if approval.status != ApprovalStatus::Allowed {
            return Err(format!(
                "{error}\n(Pons asked a person: {})",
                match approval.status {
                    ApprovalStatus::Denied => "they denied it".to_owned(),
                    _ => format!(
                        "nobody approved it, {}",
                        approval.message.as_deref().unwrap_or("no answer")
                    ),
                }
            ));
        }
        if category == "protected_paths" {
            let by = approval
                .answered_by
                .clone()
                .ok_or("the approval has no approver")?;
            crate::dispatch(
                ctx.root(),
                crate::Request::Approve {
                    lane: lane.to_owned(),
                    actor: by,
                },
            )
            .await?;
        } else {
            allow_secrets.extend(found);
        }
    }
    Err("landing kept needing approvals; try again".into())
}

/// What Claude Code expects back from the permission prompt tool.
pub fn prompt_reply(allow: bool, input: &Value, message: &str) -> Value {
    if allow {
        json!({ "behavior": "allow", "updatedInput": input })
    } else {
        json!({ "behavior": "deny", "message": message })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat() -> Requester {
        Requester::Chat {
            lanes_dir: PathBuf::from("/nowhere/lanes"),
        }
    }

    #[test]
    fn policy_allows_reads_and_lane_work_and_asks_for_the_rest() {
        let root = Path::new("/nowhere/repo");
        let d = |tool: &str, input: Value| decide(root, &chat(), tool, &input, &[]);
        assert_eq!(
            d("Read", json!({"file_path": "/etc/hosts"})),
            Decision::Allow
        );
        assert_eq!(d("mcp__pons__pons_lanes", json!({})), Decision::Allow);
        assert_eq!(
            d("mcp__pons__pons_lane_new", json!({"name": "x"})),
            Decision::Allow
        );
        assert_eq!(
            d("mcp__pons__pons_sync", json!({"lane": "x"})),
            Decision::Allow
        );
        assert_eq!(d("mcp__pons__pons_sync", json!({})), Decision::Ask);
        assert_eq!(
            d("mcp__pons__pons_land", json!({"lane": "x"})),
            Decision::Allow
        );
        assert_eq!(d("mcp__pons__pons_publish", json!({})), Decision::Ask);
        assert_eq!(d("Bash", json!({"command": "ls"})), Decision::Ask);
        assert_eq!(d("WebFetch", json!({"url": "https://x"})), Decision::Ask);
        assert_eq!(
            d("Edit", json!({"file_path": "/nowhere/lanes/a/src/x.rs"})),
            Decision::Allow
        );
        assert!(matches!(
            d("Write", json!({"file_path": "/nowhere/repo/src/x.rs"})),
            Decision::Deny(_)
        ));
        assert!(matches!(
            d("Edit", json!({"file_path": "/nowhere/lanes/../repo/x"})),
            Decision::Deny(_)
        ));
        assert_eq!(
            d("Edit", json!({"file_path": "/elsewhere/x"})),
            Decision::Ask
        );
        for never in ["pons_approve", "pons_chat_answer", "pons_chat_send"] {
            assert!(matches!(
                d(&format!("mcp__pons__{never}"), json!({})),
                Decision::Deny(_)
            ));
        }
        // "Always allow" covers asks, never denies.
        let always = vec!["Bash".to_owned(), "Write".to_owned()];
        assert_eq!(
            decide(root, &chat(), "Bash", &json!({"command": "ls"}), &always),
            Decision::Allow
        );
        assert!(matches!(
            decide(
                root,
                &chat(),
                "Write",
                &json!({"file_path": "/nowhere/repo/x"}),
                &always
            ),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn agents_edit_their_lane_within_scope() {
        let root = Path::new("/nowhere/repo");
        let agent = Requester::Agent {
            lane_path: PathBuf::from("/nowhere/lanes/api"),
            scope: vec!["src/**".into()],
        };
        let d = |tool: &str, input: Value| decide(root, &agent, tool, &input, &[]);
        assert_eq!(
            d("Edit", json!({"file_path": "/nowhere/lanes/api/src/a.rs"})),
            Decision::Allow
        );
        assert_eq!(d("Edit", json!({"file_path": "src/b.rs"})), Decision::Allow);
        assert_eq!(
            d("mcp__pons__pons_land", json!({"lane": "api"})),
            Decision::Ask,
            "agents ask to land; only the main chat lands without asking"
        );
        // Coordinators split, retry and step without asking (Pons refuses
        // workers itself); landing a task or creating a root asks.
        for tool in ["pons_task_split", "pons_task_retry", "pons_task_step"] {
            assert_eq!(
                d(&format!("mcp__pons__{tool}"), json!({"task": "t3"})),
                Decision::Allow,
                "{tool}"
            );
        }
        for tool in ["pons_task_land", "pons_task_new"] {
            assert_eq!(
                d(&format!("mcp__pons__{tool}"), json!({"task": "t3"})),
                Decision::Ask,
                "{tool}"
            );
        }
        let chat = Requester::Chat {
            lanes_dir: PathBuf::from("/nowhere/lanes"),
        };
        for tool in ["pons_task_new", "pons_task_split", "pons_task_land"] {
            assert_eq!(
                decide(root, &chat, &format!("mcp__pons__{tool}"), &json!({}), &[]),
                Decision::Allow,
                "the main chat runs tasks without asking: {tool}"
            );
        }
        assert_eq!(
            d("Edit", json!({"file_path": "/nowhere/lanes/api/README.md"})),
            Decision::Ask,
            "outside the scope asks"
        );
        assert!(matches!(
            d("Edit", json!({"file_path": "/nowhere/repo/src/a.rs"})),
            Decision::Deny(_)
        ));
        assert_eq!(
            d("mcp__pons__pons_chat_send", json!({})),
            Decision::Ask,
            "agents may ask to message the chat"
        );
        assert!(matches!(
            d("mcp__pons__pons_chat_answer", json!({})),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn finds_secret_locations_in_landing_errors() {
        let e = "lane \"x\" adds what look like secrets: a.txt:3 (AWS access key, AKIA…20 chars), b/c.env:1 (token, ghp_…). Remove them (and rotate any real key), or waive";
        assert_eq!(secret_locations(e), vec!["a.txt:3", "b/c.env:1"]);
        assert!(secret_locations("other error").is_empty());
    }

    #[test]
    fn summaries_and_replies() {
        assert_eq!(
            summarize("Bash", &json!({"command": "ls -la"})),
            "run `ls -la`"
        );
        assert_eq!(
            summarize("Write", &json!({"file_path": "/a/b"})),
            "edit /a/b"
        );
        let reply = prompt_reply(true, &json!({"command": "ls"}), "");
        assert_eq!(reply["behavior"], "allow");
        assert_eq!(reply["updatedInput"]["command"], "ls");
        let reply = prompt_reply(false, &json!({}), "no");
        assert_eq!(reply, json!({"behavior": "deny", "message": "no"}));
    }
}
