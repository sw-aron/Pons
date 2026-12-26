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
//! - **Questions** (#157): Claude Code's `AskUserQuestion` goes through the
//!   permission prompt too. Pons records it as a pending approval of
//!   category `question` (never decided by the policy, "always allow" or an
//!   approval mode), the chat shows its questions and options, and the
//!   owner's [`ApprovalAnswer::answers`] go back to Claude Code as
//!   `updatedInput.answers`. Unanswered (dismissed, expired, cancelled), the
//!   tool call is denied with a message saying the owner didn't answer.

use std::collections::BTreeMap;

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Chat, ChatEntryKind, ChatState, chat_dir, now_ms, read_state, update};

/// The MCP tool Claude Code asks for permission (`--permission-prompt-tool`).
pub const PROMPT_TOOL: &str = "mcp__pons__pons_permission_prompt";
/// Claude Code's tool for asking the user multiple-choice questions.
pub const QUESTION_TOOL: &str = "AskUserQuestion";
/// The approval category of an `AskUserQuestion` call.
pub const QUESTION: &str = "question";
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

/// Give the card time to expire and its refusal time to reach the model.
pub fn mcp_tool_timeout() -> std::time::Duration {
    timeout() + std::time::Duration::from_secs(120)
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
    /// a change to protected paths), `secrets` (landing what look like
    /// secrets) or `question` (`AskUserQuestion`: the input's questions
    /// wait for the owner's answers).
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
    /// A question's answers: question text -> the chosen label (labels
    /// joined with ", " for multi-select) or the owner's own text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, String>>,
    /// Unix milliseconds: when an allowed approval that holds for one action
    /// was used up (the general chat's message to an unwatched project,
    /// L112). Not set for others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_at: Option<i64>,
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
    /// For a `question` with allow: the answers, keyed by the question's
    /// text (or its header, or its 1-based number). Every question needs
    /// one. Deny dismisses the question unanswered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, String>>,
    /// The `created_at` of the approval the person was shown (L119): the
    /// answer is refused if `id` is another one by now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<i64>,
}

impl Approval {
    /// A local id can be reused after a reset. Only the answer fields may
    /// change between opening the card and dispatching its operation.
    pub(super) fn same_request(&self, other: &Self) -> bool {
        self.id == other.id
            && self.created_at == other.created_at
            && self.expires_at == other.expires_at
            && self.waiter_pid == other.waiter_pid
            && self.requester == other.requester
            && self.actor == other.actor
            && self.lane == other.lane
            && self.turn == other.turn
            && self.tool_use_id == other.tool_use_id
            && self.category == other.category
            && self.tool == other.tool
            && self.input == other.input
            && self.summary == other.summary
    }

    /// Whether a pending approval can't be answered any more: past its
    /// deadline, or its waiter is gone.
    fn stale(&self, now: i64) -> Option<&'static str> {
        if self.status != ApprovalStatus::Pending {
            return None;
        }
        if now >= self.expires_at {
            return Some("nobody answered in time");
        }
        if self.waiter_pid > 0 && !pons_platform::process::pid_alive(self.waiter_pid) {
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
            answers: None,
            used_at: None,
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
            None,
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
    answers: Option<BTreeMap<String, String>>,
) -> Option<Approval> {
    let approval = chat.state.approvals.iter_mut().find(|a| a.id == id)?;
    if approval.status != ApprovalStatus::Pending {
        return None;
    }
    // A question is never "always" answered (#157).
    let always = always && approval.category != QUESTION && approval.tool != QUESTION_TOOL;
    approval.status = status;
    approval.answered_by = by.clone();
    approval.answered_at = Some(now_ms());
    approval.message = message.clone();
    approval.always = always;
    approval.answers = answers.clone();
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
            answers,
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
    answer_exact(root, answer, None)
}

pub(super) fn answer_exact(
    root: &Path,
    answer: &ApprovalAnswer,
    expected: Option<&Approval>,
) -> Result<Approval, String> {
    let by = answer
        .by
        .clone()
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string());
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only a person can answer an approval, not {by} (no run approves its own requests)"
        ));
    }
    let (approval, _) = update(root, |chat| {
        expire_stale(chat);
        let Some(current) = chat.state.approvals.iter().find(|a| a.id == answer.id) else {
            // Only the latest answered ones are kept.
            return Err(if (1..=chat.state.last_approval).contains(&answer.id) {
                format!("approval {} was already answered or expired", answer.id)
            } else {
                format!("no approval {}", answer.id)
            });
        };
        if answer.asked_at.is_some_and(|at| at != current.created_at)
            || expected.is_some_and(|shown| !current.same_request(shown))
        {
            return Err(format!(
                "approval {} was already answered or expired (this is another one)",
                answer.id
            ));
        }
        if let Some(why) = settled(current) {
            return Err(why);
        }
        let status = if answer.allow {
            ApprovalStatus::Allowed
        } else {
            ApprovalStatus::Denied
        };
        let message = answer.message.clone().filter(|m| !m.trim().is_empty());
        let answers = if current.category == QUESTION {
            if answer.allow {
                Some(question_answers(&current.input, answer.answers.as_ref())?)
            } else {
                None
            }
        } else if answer.answers.as_ref().is_some_and(|a| !a.is_empty()) {
            return Err(format!(
                "approval {} isn't a question; answer it with allow or deny",
                answer.id
            ));
        } else {
            None
        };
        close(
            chat,
            answer.id,
            status,
            Some(actor.to_string()),
            message,
            answer.always && answer.allow,
            answers,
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
            None,
        ))
    })
    .ok()
    .and_then(|(a, _)| a)
}

/// Close only the card belonging to this enforced call. Match the session,
/// creation time and waiter under the same lock as Allow; a stale cancellation
/// cannot close a later session's card. This RPC can never grant permission.
pub fn cancel_waiter(
    root: &Path,
    session: &str,
    id: u64,
    created_at: i64,
    waiter_pid: u32,
) -> Result<Option<Approval>, String> {
    update(root, |chat| {
        super::tool_policy::require_session(&chat.state, session)?;
        if !chat.state.approvals.iter().any(|a| {
            a.id == id
                && a.created_at == created_at
                && a.waiter_pid == waiter_pid
                && a.requester == "chat"
        }) {
            return Err("the approval does not belong to this waiter".into());
        }
        Ok(close(
            chat,
            id,
            ApprovalStatus::Cancelled,
            None,
            Some("Codex stopped waiting".into()),
            false,
            None,
        ))
    })
    .map(|(approval, _)| approval)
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
            None,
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

/// Why an approval can't be answered any more, for a late or second click.
fn settled(a: &Approval) -> Option<String> {
    let how = match (a.status, a.category == QUESTION) {
        (ApprovalStatus::Pending, _) => return None,
        (ApprovalStatus::Allowed, false) => "already answered: allowed",
        (ApprovalStatus::Denied, false) => "already answered: denied",
        (ApprovalStatus::Allowed, true) => "already answered",
        (ApprovalStatus::Denied, true) => "already dismissed",
        (ApprovalStatus::Expired, _) => "expired",
        (ApprovalStatus::Cancelled, _) => "cancelled: it isn't waiting any more",
    };
    Some(format!("approval {} is {how}", a.id))
}

/// "Always allow" tools for the chat (`lane: None`) or a lane's agent.
/// Never `AskUserQuestion`, even if an older Pons stored it (#157).
pub fn always_allowed(root: &Path, lane: Option<&str>) -> Vec<String> {
    let state = read_state(&chat_dir(root), root);
    let mut tools = match lane {
        None => state.always_allow,
        Some(lane) => state.lane_always.get(lane).cloned().unwrap_or_default(),
    };
    tools.retain(|t| t != QUESTION_TOOL);
    tools
}

// ---------- questions (AskUserQuestion, #157) ----------

/// One question of an `AskUserQuestion` input.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: Option<String>,
    pub question: String,
    pub header: String,
    pub labels: Vec<String>,
    pub multi_select: bool,
}

/// The questions in an `AskUserQuestion` input.
pub fn questions(input: &Value) -> Vec<Question> {
    input
        .get("questions")
        .and_then(Value::as_array)
        .map(|qs| {
            qs.iter()
                .filter_map(|q| {
                    let question = q.get("question")?.as_str()?.to_owned();
                    Some(Question {
                        id: q.get("id").and_then(Value::as_str).map(str::to_owned),
                        header: q
                            .get("header")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        labels: q
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|os| {
                                os.iter()
                                    .filter_map(|o| o.get("label")?.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        multi_select: q
                            .get("multiSelect")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        question,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The owner's answers keyed by each question's text, as Claude Code reads
/// them. Keys may name a question by its text, its header (any case) or its
/// 1-based number; every question needs a non-empty answer.
pub fn question_answers(
    input: &Value,
    given: Option<&BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>, String> {
    let qs = questions(input);
    if qs.is_empty() {
        return Err("this question has no questions to answer".into());
    }
    let mut out = BTreeMap::new();
    for (key, value) in given.into_iter().flatten() {
        let key = key.trim();
        let value = value.trim();
        let found = qs
            .iter()
            .enumerate()
            .find(|(_, q)| q.id.as_deref() == Some(key))
            .or_else(|| qs.iter().enumerate().find(|(_, q)| q.question == key))
            .or_else(|| {
                qs.iter()
                    .enumerate()
                    .find(|(_, q)| !q.header.is_empty() && q.header.eq_ignore_ascii_case(key))
            })
            .or_else(|| {
                key.parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| qs.get(i).map(|q| (i, q)))
            });
        let Some((_, q)) = found else {
            return Err(format!("no question {key:?} in this request"));
        };
        if value.is_empty() {
            return Err(format!("the answer to {:?} is empty", q.question));
        }
        out.insert(
            q.id.as_ref().unwrap_or(&q.question).clone(),
            value.to_owned(),
        );
    }
    if let Some(missing) = qs
        .iter()
        .find(|q| !out.contains_key(q.id.as_ref().unwrap_or(&q.question)))
    {
        return Err(format!(
            "answer every question; {:?} has no answer",
            missing.question
        ));
    }
    Ok(out)
}

/// One line for a question's card and notification.
fn question_summary(input: &Value) -> String {
    let qs = questions(input);
    match qs.as_slice() {
        [] => "ask you a question".into(),
        [q] => format!("ask: {}", crate::agents::clip(&q.question, 200)),
        [q, rest @ ..] => format!(
            "ask: {} (and {} more)",
            crate::agents::clip(&q.question, 160),
            rest.len()
        ),
    }
}

/// What the run hears when the owner didn't answer a question.
fn unanswered_message(a: &Approval) -> String {
    let why = match a.status {
        ApprovalStatus::Denied => "they dismissed it".to_owned(),
        ApprovalStatus::Cancelled => format!(
            "it was cancelled: {}",
            a.message.as_deref().unwrap_or("the run stopped")
        ),
        _ => a.message.clone().unwrap_or_else(|| "no answer".into()),
    };
    let note = match (a.status, &a.message) {
        (ApprovalStatus::Denied, Some(m)) => format!(" Their note: {m}"),
        _ => String::new(),
    };
    format!(
        "The owner didn't answer this question ({why}).{note} They chose nothing: don't assume an answer or pick defaults for them; ask in your reply instead."
    )
}

/// `AskUserQuestion` from a run: record it as a question, wait for the
/// owner, and reply with their answers (or a denial saying they didn't).
async fn ask_question(ctx: &RunContext, input: &Value, tool_use_id: Option<String>) -> Value {
    if questions(input).is_empty() {
        return prompt_reply(false, input, "AskUserQuestion needs at least one question");
    }
    let req = ApprovalRequest {
        category: QUESTION.into(),
        tool: QUESTION_TOOL.into(),
        input: input.clone(),
        summary: question_summary(input),
        tool_use_id,
        ..Default::default()
    };
    match ask(ctx, req).await {
        Ok(a) => match (&a.status, &a.answers) {
            (ApprovalStatus::Allowed, Some(answers)) => question_reply(input, answers),
            _ => prompt_reply(false, input, &unanswered_message(&a)),
        },
        Err(e) => prompt_reply(
            false,
            input,
            &format!(
                "Pons couldn't ask the owner: {e}. They haven't answered; don't assume an answer."
            ),
        ),
    }
}

/// Allow with the input plus `answers`, how Claude Code's permission prompt
/// fills in `AskUserQuestion` (question text -> answer).
pub fn question_reply(input: &Value, answers: &BTreeMap<String, String>) -> Value {
    super::ChatBackend::Claude
        .answer_request(super::backend::RequestAnswer::Question { input, answers })
}

// ---------- policy ----------

/// Pons MCP tools that only read.
pub const PONS_READ_TOOLS: &[&str] = &[
    "pons_status",
    // Looking at the build cache; changing it is refused in runs (see
    // `owner_only_refusal`).
    "pons_build_cache",
    "pons_exit_status",
    "pons_lanes",
    "pons_log",
    "pons_why",
    "pons_ask",
    "pons_review",
    "pons_overlaps",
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
    "pons_disk_guard",
    "pons_storage",
    "pons_lane_cost",
    "pons_secret_list",
    "pons_daemon_status",
    "pons_remote_status",
    "pons_remote_can",
    "pons_machines",
    "pons_chat_log",
    "pons_chat_open",
    "pons_chat_status",
    "pons_chat_sessions",
    "pons_chat_show",
    "pons_chat_briefing",
    "pons_chat_approvals",
    "pons_chat_run_output",
    "pons_decisions",
    // Secret requests (L120): names, reasons and status, never values.
    "pons_secret_requests",
    // MCP connections (L127): names, URLs and access, never tokens.
    "pons_mcp_connection_list",
    "pons_mcp_connection_status",
    // Connectors (L143): the CLIs' MCP servers and their status, never
    // tokens. A refresh runs their `mcp list`, in ponsd.
    "pons_connectors",
    "pons_tasks",
    "pons_task_status",
    // Red trunk (#166). A check may raise an alert, which only tells people.
    "pons_trunk_status",
    "pons_trunk_alerts",
    // The general chat's read tools (L112).
    "pons_general_status",
    "pons_general_watches",
];

/// The general chat's own tools (L112) that change something: only it (or
/// a person) may use them. Watching is on the owner's request, and visible
/// and stoppable in the app; messaging a repo chat that no watch includes
/// asks the owner (see [`decide`]).
pub const GENERAL_TOOLS: &[&str] = &[
    "pons_general_watch",
    "pons_general_unwatch",
    "pons_general_send",
];

/// Tools whose "ask" holds in every approval mode, Full access too: the
/// general chat's message to a project no watch includes is the owner's to
/// allow, once (L117). Claude Code sends them to the permission prompt
/// whatever the mode, and a run's door keeps asking about them.
pub const ASK_IN_EVERY_MODE: &[&str] = &["pons_general_send"];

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
    "pons_conflicts",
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
    // Proposing a revert of a red trunk's culprit (#166) only records it
    // for the owner; reverting is theirs (pons_trunk_revert, below).
    "pons_trunk_propose_revert",
    // Asking for a secret (L120) only puts a card in the run's own chat;
    // filling it in is the owner's (pons_secret_fill, below).
    "pons_secret_ask",
    // Asking the owner to sign in to an MCP server (L143) only puts a card
    // in the run's own chat; the owner's click starts the sign-in.
    "pons_connector_signin",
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

/// Pons MCP tools a chat records its decisions for the owner with (L116).
/// They only change its own list: nothing is sent or answered. Agents have
/// no such list.
pub const DECISION_TOOLS: &[&str] = &[
    "pons_decision_add",
    "pons_decision_withdraw",
    "pons_decision_mark",
];

/// Self-only session workflow. Pons checks the running turn's triggering
/// messages before scheduling an end; lane agents cannot use these.
pub const CHAT_SESSION_TOOLS: &[&str] = &["pons_chat_handoff_end"];

/// Pons MCP tools that are the owner's: no chat or agent run may use them.
/// The policy ([`decide`]), the deny rules of chats and agents, and `pons
/// mcp` itself all refuse what's in this list.
pub const OWNER_ONLY: &[&str] = &[
    "pons_chat_threads",
    // Approvals, questions and the approval mode (#144).
    "pons_approve",
    "pons_chat_answer",
    "pons_chat_reply",
    "pons_chat_mode",
    // Queued exits, and the deploy command they run.
    "pons_exit_queue",
    "pons_exit_cancel",
    "pons_deploy",
    // Which build output finished lanes lose, like the deploy command.
    "pons_lane_cleanup",
    // When the disk guard warns, cleans and refuses starts, and its override.
    "pons_disk_guard_set",
    // `!` commands are the person's own (#147).
    "pons_chat_run",
    "pons_chat_run_stop",
    // So is stopping one of the chat's commands (L136 part 2b).
    "pons_chat_task_stop",
    // Reverting trunk is the owner's decision (#166).
    "pons_trunk_revert",
    // Only a person answers or dismisses a decision (L116).
    "pons_decision_answer",
    "pons_decision_dismiss",
    // Who reaches this machine: remote access, its tokens and roles, devices.
    "pons_daemon_serve_remote",
    "pons_remote_token_create",
    "pons_remote_token_import",
    "pons_remote_token_rename",
    "pons_remote_token_revoke",
    "pons_remote_token_scope",
    "pons_remote_user_set",
    "pons_remote_user_remove",
    "pons_remote_push_remove",
    "pons_device_code",
    "pons_device_join",
    "pons_device_add_ssh",
    "pons_device_remove",
    "pons_device_rename",
    "pons_device_label",
    "pons_device_route",
    // Which agents get a secret.
    "pons_secret_grant",
    // Secret requests (L120): agents ask, only the owner fills one in,
    // declines it or deletes what was saved.
    "pons_secret_fill",
    "pons_secret_decline",
    "pons_secret_delete",
    // Which repos' chats and agents may use an MCP connection (L127).
    "pons_mcp_connection_grant",
    "pons_mcp_connection_revoke",
    // Signing in to one, in the owner's browser (L127 step 2).
    "pons_mcp_connection_sign_in",
    // The owner's PATH and shell profile.
    "pons_cli_install",
    "pons_cli_uninstall",
];

/// Pons MCP tools a run may use once the owner says yes, whatever the
/// approval mode: secrets, accounts, where a repo syncs and the background
/// service. `pons mcp` asks before running them ([`asks_owner`]).
pub const ASK_OWNER: &[&str] = &[
    "pons_secret_set",
    "pons_secret_rotate",
    "pons_secret_remove",
    "pons_secret_revoke",
    "pons_secret_import_env",
    // An MCP connection may point a secret at a server (L127).
    "pons_mcp_connection_add",
    "pons_mcp_connection_remove",
    // The owner's Claude Code and Codex MCP servers (L143).
    "pons_connector_add",
    "pons_connector_remove",
    "pons_account_add",
    "pons_account_import_gh",
    "pons_account_login_start",
    "pons_account_remove",
    "pons_account_default",
    "pons_account_use",
    "pons_cloud_connect",
    "pons_cloud_disconnect",
    "pons_authority",
    "pons_add_remote",
    "pons_lane_clone",
    "pons_daemon_install",
    "pons_daemon_uninstall",
];

/// The main chat's own controls, which it must not call on itself
/// (messaging, stopping or resetting itself would loop). Agents ask.
pub const CHAT_SELF_TOOLS: &[&str] = &[
    "pons_chat_send",
    "pons_chat_unsend",
    "pons_chat_stop",
    "pons_chat_reset",
    "pons_chat_end",
    "pons_chat_delete",
];

/// The tool Claude Code itself calls for permission; a run never does.
pub const PROMPT_TOOLS: &[&str] = &["pons_permission_prompt"];

/// Every other Pons MCP tool: a run's use of it goes by the approval mode
/// (a person is asked in Ask). A new tool belongs in one of these lists.
pub const MODE_TOOLS: &[&str] = &[
    "pons_background",
    "pons_background_output",
    "pons_edit",
    "pons_question",
    "pons_account_gh_logins",
    "pons_account_list",
    "pons_account_login_poll",
    "pons_account_show",
    "pons_adopt",
    "pons_agent_config_set",
    "pons_agent_config_unset",
    "pons_assets_apply",
    "pons_assets_inherit",
    "pons_chat_attachment",
    "pons_chat_events",
    "pons_cli_status",
    "pons_clone",
    "pons_cloud_clone",
    "pons_cloud_host_clone",
    "pons_cloud_repos",
    "pons_cloud_status",
    "pons_create",
    "pons_daemon_restart",
    "pons_devices",
    "pons_disk_guard_clean",
    "pons_fetch",
    "pons_github_app_installations",
    "pons_github_app_post_checks",
    "pons_github_app_status",
    "pons_init",
    "pons_issue_comment",
    "pons_issue_close",
    "pons_issue_edit",
    "pons_issue_new",
    "pons_issue_reopen",
    "pons_issue_sync",
    "pons_lane_clean",
    "pons_lane_rm",
    "pons_library_add",
    "pons_library_profile_edit",
    "pons_library_profile_new",
    "pons_library_remove",
    "pons_notify_set",
    "pons_notify_test",
    "pons_publish",
    "pons_push",
    "pons_queue_add",
    "pons_queue_remove",
    "pons_queue_run",
    "pons_remote_push_list",
    "pons_remote_token_list",
    "pons_remote_user_list",
    "pons_repo_add",
    "pons_repo_remove",
    "pons_secret_run",
    "pons_set_attach",
    "pons_set_detach",
    "pons_set_land",
    "pons_set_new",
    "pons_set_remove",
    "pons_task_remove",
    "pons_unland",
];

/// What a run is told when it calls an [`OWNER_ONLY`] tool; `None` for
/// other tools.
pub fn owner_only_refusal(tool: &str, input: &Value) -> Option<String> {
    // Without a mode, this only shows it.
    let mode = input.get("mode").and_then(Value::as_str).unwrap_or("");
    let shows = (tool == "pons_chat_mode" && mode.trim().is_empty())
        || (tool == "pons_device_route"
            && input.get("checks").is_none_or(Value::is_null)
            && input.get("clear").and_then(Value::as_bool) != Some(true));
    let changes_build_cache = tool == "pons_build_cache"
        && ["enabled", "max_gb"]
            .iter()
            .any(|k| input.get(*k).is_some_and(|v| !v.is_null()));
    if changes_build_cache {
        return Some(format!(
            "{tool} can't change the build cache from the main chat or agents; the owner sets it (looking at it is fine)"
        ));
    }
    // Checking a connection's server sends its token and may refresh an
    // OAuth sign-in, whichever repos may use it: the owner's (L127).
    if tool == "pons_mcp_connection_status"
        && input.get("check").and_then(Value::as_bool) == Some(true)
    {
        return Some(format!(
            "{tool} can't check an MCP connection's server from the main chat or agents; the owner checks it (Settings, or `pons mcp-connection status NAME --check` in their terminal). Its status without check=true is fine"
        ));
    }
    if shows || !OWNER_ONLY.contains(&tool) {
        return None;
    }
    let why = match tool {
        "pons_approve" => "only a human can approve",
        "pons_chat_answer" | "pons_chat_reply" => "a person answers approvals",
        "pons_chat_mode" => "the owner chooses the approval mode",
        "pons_chat_run" | "pons_chat_run_stop" => "! commands are a person's",
        "pons_chat_task_stop" => {
            "the owner stops the chat's commands from the app; stop your own background tasks with TaskStop"
        }
        "pons_decision_answer" => "a person answers decisions",
        "pons_decision_dismiss" => "a person dismisses decisions",
        "pons_secret_fill" | "pons_secret_decline" | "pons_secret_delete" => {
            "only the owner answers a secret request, on its card in the app; ask for a secret with pons_secret_ask"
        }
        "pons_lane_cleanup" => "the owner chooses what build output is deleted",
        "pons_disk_guard_set" => {
            "the owner sets the disk guard's thresholds and decides whether agents start when space is low"
        }
        "pons_mcp_connection_grant" | "pons_mcp_connection_revoke" => {
            "the owner decides which repos may use an MCP connection; ask them to grant it (Settings, or `pons mcp-connection grant` in their terminal)"
        }
        "pons_mcp_connection_sign_in" => {
            "the owner signs in to an MCP connection, in their browser; ask them to (Settings, or `pons mcp-connection sign-in NAME` in their terminal)"
        }
        "pons_cli_install" | "pons_cli_uninstall" => {
            "it changes the owner's PATH and shell profile. Ask the person to use Settings › Command line tools in the Pons app, or `pons cli install` in a terminal"
        }
        t if t.starts_with("pons_remote_") || t.starts_with("pons_device_") => {
            "only the owner manages paired devices and remote access"
        }
        _ => "a person does that",
    };
    Some(format!(
        "{tool} isn't available to the main chat or agents; {why}"
    ))
}

/// Whether `pons mcp` asks the owner before a run uses `tool` with `input`:
/// the [`ASK_OWNER`] tools (not when they only show something), and a
/// preview with a command of the run's own.
pub fn asks_owner(tool: &str, input: &Value) -> bool {
    let given = |k: &str| match input.get(k) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    };
    match tool {
        "pons_preview_start" => given("command"),
        "pons_authority" => ["set", "remote", "land_via"].into_iter().any(given),
        "pons_account_default" => given("id") || given("clear"),
        "pons_lane_clone" => ["enabled", "skip"]
            .into_iter()
            .any(|key| input.get(key).is_some_and(|v| !v.is_null())),
        _ => ASK_OWNER.contains(&tool),
    }
}

/// Ask the owner before the run uses `tool`, if [`asks_owner`] says so. An
/// error when they don't allow it.
pub async fn ask_owner_first(cwd: &Path, tool: &str, input: &Value) -> Result<(), String> {
    if !asks_owner(tool, input) {
        return Ok(());
    }
    let Some(ctx) = RunContext::current(cwd)? else {
        return Ok(());
    };
    let name = format!("mcp__pons__{tool}");
    if always_allowed(ctx.root(), ctx.lane()).contains(&name) {
        return Ok(());
    }
    // A secret's value isn't for the approval card.
    let mut input = input.clone();
    if let Some(value) = input.get_mut("value") {
        *value = "(hidden)".into();
    }
    let summary = match (tool, input.get("command").and_then(Value::as_str)) {
        ("pons_preview_start", Some(command)) => format!(
            "run `{}` as lane {}'s preview",
            crate::agents::clip(command, 200),
            input.get("lane").and_then(Value::as_str).unwrap_or("?")
        ),
        _ => summarize(&name, &input),
    };
    let approval = ask(
        &ctx,
        ApprovalRequest {
            category: "tool".into(),
            tool: name,
            input,
            summary,
            ..Default::default()
        },
    )
    .await
    .map_err(|e| format!("Pons couldn't ask the owner: {e}"))?;
    match approval.status {
        ApprovalStatus::Allowed => Ok(()),
        _ => Err(refused_message(&approval)),
    }
}

/// What a run is told about an approval it didn't get.
pub(super) fn refused_message(a: &Approval) -> String {
    match (a.status, &a.message) {
        (ApprovalStatus::Denied, Some(m)) => format!("A person denied this: {m}"),
        (ApprovalStatus::Denied, None) => {
            "A person denied this. Don't retry it; ask them or take another way.".into()
        }
        (_, m) => format!(
            "Nobody approved this ({}).",
            m.as_deref().unwrap_or("no answer")
        ),
    }
}

/// Pons MCP tools the main chat may use without asking during a queued
/// exit's wrap-up turn (#129): the person queued the exit to run
/// unattended, and closing or commenting on the issues the work addressed
/// is part of it. Issue writes stay local until `pons issue sync`.
pub const EXIT_WRAP_UP_TOOLS: &[&str] = &["pons_issue_comment", "pons_issue_close", "pons_lane_rm"];

/// Claude Code deny rules for Pons's own state under `~/.pons` that no run
/// may edit with its file tools, whatever the approval mode (#144): the
/// agent settings (the default approval mode), remote permissions, the
/// chats (approvals, the chosen mode), and the MCP connections (L127):
/// which repos may use each. Lanes may live under `~/.pons` too, so this names files rather
/// than the whole directory.
///
/// An error where such rules aren't known to work ([`claude_rule`]): the run
/// must not start without them.
///
/// [`claude_rule`]: pons_platform::paths::claude_rule
pub fn pons_state_denies() -> Result<Vec<String>, String> {
    let home = pons_core::registry::pons_home();
    let home = pons_platform::paths::canonicalize(&home).unwrap_or(home);
    let rule = pons_platform::paths::claude_rule;
    let targets = [
        rule(&home.join("agents.toml"))?,
        rule(&home.join("permissions.toml"))?,
        format!("{}/**", rule(&home.join("chat"))?),
        rule(&home.join("mcp-connections.toml"))?,
    ];
    Ok(EDIT_TOOLS
        .iter()
        .flat_map(|tool| targets.iter().map(move |t| format!("{tool}({t})")))
        .collect())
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
        /// Its lane's name.
        lane: String,
        lane_path: PathBuf,
        scope: Vec<String>,
    },
}

/// What the policy says about a tool use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    // Questions are the owner's to answer, never allowed by policy (#157).
    if tool == QUESTION_TOOL {
        return Decision::Ask;
    }
    if let Some(pons) = tool.strip_prefix("mcp__pons__") {
        return super::tool_policy::prompt_decision(root, requester, pons, input, always);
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
            // The general chat (L112): its workspace and every registered
            // repo's lanes; never a registered main checkout.
            Requester::Chat { .. } if super::general::is_general(&root) => {
                if let Some(decision) = super::general::edit_decision(&root, &path) {
                    return decision;
                }
            }
            Requester::Chat { lanes_dir } => {
                let lanes = resolve(lanes_dir, ".");
                if path.starts_with(&lanes) {
                    return Decision::Allow;
                }
                if path.starts_with(&root) {
                    return main_checkout_denied();
                }
            }
            Requester::Agent {
                lane_path, scope, ..
            } => {
                let lane = resolve(lane_path, ".");
                if let Ok(rel) = path.strip_prefix(&lane) {
                    let rel = pons_platform::paths::to_slash(rel);
                    let private = pons_core::config::LANE_PRIVATE_DIR;
                    let in_private = rel == private
                        || rel
                            .strip_prefix(private)
                            .is_some_and(|rest| rest.starts_with('/'));
                    if scope.is_empty()
                        || in_private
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

/// Lane tools that change one lane: a lane agent uses them on its own lane
/// without asking, and asks for any other (a note there steers that lane's
/// next agent, say). Making lanes and starting agents in new ones isn't
/// this, and the task tools have rules of their own.
pub const OWN_LANE_TOOLS: &[&str] = &[
    "pons_lane_describe",
    "pons_lane_scope",
    "pons_note",
    "pons_snapshot",
    "pons_sync",
    "pons_undo",
    "pons_agent_stop",
    "pons_agent_queue",
    "pons_agent_unqueue",
    "pons_preview_start",
    "pons_preview_stop",
];

/// Whether a lane agent's use of a lane tool changes a lane other than its
/// own. Reading another lane's note or scope doesn't.
pub(super) fn another_lane(requester: &Requester, tool: &str, input: &Value) -> bool {
    let Requester::Agent { lane: own, .. } = requester else {
        return false;
    };
    let given = |key: &str| {
        input
            .get(key)
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
    };
    let changes = match tool {
        "pons_note" => given("text") || given("clear"),
        "pons_lane_scope" => given("set") || given("clear") || given("exclusive"),
        _ => true,
    };
    let lane = input.get("lane").and_then(Value::as_str).map(str::trim);
    OWN_LANE_TOOLS.contains(&tool) && changes && lane.is_some_and(|lane| lane != own.trim())
}

pub(crate) fn main_checkout_denied() -> Decision {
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
        if let Ok(real) = pons_platform::paths::canonicalize(&base) {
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
        "Bash" | "mcp__pons__pons_background" => {
            s("command").map(|c| format!("run `{}`", crate::agents::clip(c, 200)))
        }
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
/// tool calls must outlive [`timeout`], including inherited shorter limits.
pub fn claude_env(command: &mut std::process::Command) {
    let ms = mcp_tool_timeout().as_millis().to_string();
    command.env("MCP_TOOL_TIMEOUT", &ms);
    command.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", &ms);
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
                // Claude's per-server limit also floors its idle timeout,
                // even if settings override the process environment.
                "timeout": mcp_tool_timeout().as_millis() as u64,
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
    if in_run() {
        return Err(format!(
            "{what} is the owner's: the main chat and agents can't change it (change it in the app, or with `pons` in your own terminal)"
        ));
    }
    Ok(())
}

/// Who this run is, as an agent: its `$PONS_ACTOR` when that's an agent's,
/// else named for what it is (`agent:general-chat`, `agent:main-chat`,
/// `agent:lane-agent`). `None` outside runs.
pub fn run_actor() -> Option<String> {
    if !in_run() {
        return None;
    }
    let own = std::env::var("PONS_ACTOR")
        .ok()
        .and_then(|a| a.trim().parse::<pons_core::Actor>().ok())
        .filter(|a| a.kind == pons_core::ActorKind::Agent);
    if let Some(actor) = own {
        // The general chat's run is the general chat, whatever else its
        // environment calls it: its messages get its checks (L112).
        if actor.name != super::general::GENERAL_AGENT && crate::machines::elsewhere::general_run()
        {
            return Some(format!("agent:{}", super::general::GENERAL_AGENT));
        }
        return Some(actor.to_string());
    }
    let name = match RunVars::from_env() {
        Some(RunVars::Chat(root)) if super::general::is_general(&root) => "general-chat",
        Some(RunVars::Chat(_)) => "main-chat",
        Some(RunVars::Lane(_)) | None => "lane-agent",
    };
    Some(format!("agent:{name}"))
}

/// A run's tool arguments, signed by the run: an `actor` that isn't an
/// agent's (a person's, say) is replaced by [`run_actor`]. What a run
/// records is never a person's word.
pub fn own_actor(args: &mut serde_json::Map<String, Value>) {
    sign(args, run_actor());
}

/// [`own_actor`] for the run that's `run` (`None`: not a run).
fn sign(args: &mut serde_json::Map<String, Value>, run: Option<String>) {
    let Some(given) = args.get("actor").and_then(Value::as_str) else {
        return;
    };
    let agent = given
        .trim()
        .parse::<pons_core::Actor>()
        .is_ok_and(|a| a.kind == pons_core::ActorKind::Agent);
    if !agent && let Some(own) = run {
        args.insert("actor".into(), own.into());
    }
}

/// Whether this process runs inside a chat, a lane agent or another agent
/// harness.
pub fn in_run() -> bool {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let agent_actor = var("PONS_ACTOR").is_some_and(|a| a.trim().starts_with("agent:"));
    var("PONS_CHAT").is_some() || var("PONS_LANE").is_some() || agent_actor
}

// ---------- asking from a run (`pons mcp` inside a chat turn or agent) ----------

/// The run a `pons mcp` server serves, from its environment: the main chat
/// (`$PONS_CHAT`) or a lane agent (`$PONS_LANE`, `$PONS_AGENT_REPO`). See
/// [`RunVars`] for one that has both.
#[derive(Debug, Clone, PartialEq)]
pub enum RunContext {
    Chat { root: PathBuf },
    Agent { root: PathBuf, lane: String },
}

/// The run in this process's environment, by its variables alone: a lane
/// (`$PONS_LANE`) or a chat (`$PONS_CHAT`). A lane wins, since a chat's
/// agents may have been started with its variables.
#[derive(Debug, Clone, PartialEq)]
pub enum RunVars {
    Chat(PathBuf),
    Lane(String),
}

impl RunVars {
    pub fn from_env() -> Option<Self> {
        Self::from(|k| std::env::var(k).ok())
    }

    fn from(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |k: &str| var(k).filter(|v| !v.trim().is_empty());
        var("PONS_LANE")
            .map(Self::Lane)
            .or_else(|| var("PONS_CHAT").map(|root| Self::Chat(root.into())))
    }
}

/// Additional veto on protected chat operations. Never replaces a policy
/// decision. Keep the original chat identity throughout the approval wait.
#[derive(Clone, PartialEq)]
pub struct DispatchHold(Option<(PathBuf, Option<String>)>);

impl DispatchHold {
    fn protected(tool: &str, input: &Value) -> bool {
        crate::mcp_connections::split_tool(tool).is_some()
            || matches!(
                tool,
                "pons_land"
                    | "pons_unland"
                    | "pons_set_land"
                    | "pons_task_land"
                    | "pons_queue_add"
                    | "pons_queue_run"
                    | "pons_exit_queue"
                    | "pons_push"
                    | "pons_publish"
                    | "pons_trunk_revert"
            )
            || (tool == "pons_deploy" && (input["set"].is_string() || input["clear"] == true))
    }

    fn capture(root: &Path) -> Result<Self, String> {
        let generation = super::checkpoint::dispatch_generation(root)?;
        Ok(Self(Some((root.to_owned(), generation))))
    }

    pub fn check(cwd: &Path, tool: &str, input: &Value) -> Result<Self, String> {
        if !Self::protected(tool, input) {
            return Ok(Self(None));
        }
        // Use the launcher's project even when the worker names another
        // target. The caller's arguments cannot select the governing hold.
        match RunContext::current(cwd)? {
            Some(ctx) if ctx.conversation_worker() => {
                Err("conversation workers cannot perform protected project operations".into())
            }
            Some(ctx) => Self::capture(ctx.root()),
            None => Ok(Self(None)),
        }
    }

    pub fn recheck(&self) -> Result<(), String> {
        if let Some((root, original)) = &self.0
            && super::checkpoint::dispatch_generation(root)? != *original
        {
            return Err("The owner changed the hold while this request was pending. Review the operation again.".into());
        }
        Ok(())
    }
}

impl RunContext {
    fn conversation_worker(&self) -> bool {
        let Self::Agent { root, lane } = self else {
            return false;
        };
        std::env::var_os("PONS_CONVERSATION_WORKER").is_some()
            || crate::agents::observed_run(
                &super::root_string(root),
                lane,
                super::threads::independent,
            )
            .is_some()
    }

    pub fn from_env(cwd: &Path) -> Option<Self> {
        // The repo root as requests resolve it (canonical), so the chat
        // state found here is the one requests write.
        let root_of = |p: &Path| pons_engine::find_root(p).unwrap_or_else(|_| p.to_owned());
        match RunVars::from_env()? {
            RunVars::Chat(root) => Some(Self::Chat {
                root: root_of(&root),
            }),
            RunVars::Lane(lane) => {
                let repo = std::env::var("PONS_AGENT_REPO")
                    .ok()
                    .filter(|v| !v.trim().is_empty());
                let root = match repo {
                    Some(root) => root_of(Path::new(&root)),
                    None => pons_engine::find_root(cwd).ok()?,
                };
                Some(Self::Agent { root, lane })
            }
        }
    }

    /// [`RunContext::from_env`], with an error for a run whose repo can't be
    /// found (so nobody can be asked), and `None` outside runs.
    pub fn current(cwd: &Path) -> Result<Option<Self>, String> {
        match Self::from_env(cwd) {
            None if in_run() => Err(
                "this needs the owner's approval, and Pons can't tell which repo this run is for"
                    .into(),
            ),
            ctx => Ok(ctx),
        }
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
                    lane: lane.clone(),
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
    if let Some((policy, cancelled)) = super::tool_policy::current_waiter() {
        return policy.ask_from_tool(root, req, cancelled).await;
    }
    let approval: Approval = crate::decode(
        crate::dispatch(root, crate::Request::ChatApprovalRequest { request: req }).await?,
    )?;
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        // get() already reports stale requests as expired. Do not race a
        // reset by writing an expiry back to a possibly recycled id.
        let current = get(root, approval.id)
            .filter(|card| approval.same_request(card))
            .ok_or_else(|| format!("approval {} disappeared or changed", approval.id))?;
        if current.status != ApprovalStatus::Pending {
            return Ok(current);
        }
    }
}

/// `pons_permission_prompt`: decide with the policy, ask a person when it
/// says so, and reply the way Claude Code expects.
pub async fn permission_prompt(
    ctx: &RunContext,
    cwd: &Path,
    tool: &str,
    input: &Value,
    tool_use_id: Option<String>,
) -> Value {
    // Questions are always the owner's: no policy, "always allow" or
    // approval mode answers them (#157).
    if tool == QUESTION_TOOL {
        return ask_question(ctx, input, tool_use_id).await;
    }
    let hold = if tool
        .strip_prefix("mcp__pons__")
        .is_some_and(|name| DispatchHold::protected(name, input))
    {
        match DispatchHold::capture(ctx.root()) {
            Ok(guard) => guard,
            Err(why) => return prompt_reply(false, input, &why),
        }
    } else {
        DispatchHold(None)
    };
    match run_decision(ctx, cwd, tool, input).await {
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
                    let allowed = a.status == ApprovalStatus::Allowed;
                    let message = match a.status {
                        ApprovalStatus::Allowed => String::new(),
                        _ => refused_message(&a),
                    };
                    if allowed && let Err(why) = hold.recheck() {
                        return prompt_reply(false, input, &why);
                    }
                    // Behind a door, the tool use itself is checked again:
                    // this answer is for that one use.
                    if allowed && crate::door::served() && tool.starts_with("mcp__pons__") {
                        grant(DoorGrant::new(ctx, cwd, tool, input, &hold));
                    }
                    prompt_reply(allowed, input, &message)
                }
                Err(e) => prompt_reply(false, input, &format!("Pons couldn't ask: {e}")),
            }
        }
    }
}

// ---------- behind a run's door ----------

/// Pons MCP tools a run in the sandbox can't use, whatever its approval
/// mode: they make, register or forget repos at paths it chooses, and Pons
/// would then work there outside its sandbox. The owner uses them.
pub const DOOR_REFUSED: &[&str] = &[
    "pons_init",
    "pons_create",
    "pons_clone",
    "pons_cloud_clone",
    "pons_cloud_host_clone",
    "pons_repo_add",
    "pons_repo_remove",
];

/// Pons MCP tools that change what a run in the sandbox can't change
/// itself: a repo's main checkout (its inherited assets), the asset library
/// and the agent settings. Such a run asks the owner first, in every
/// approval mode.
pub const DOOR_ASK: &[&str] = &[
    "pons_assets_apply",
    "pons_assets_inherit",
    "pons_library_add",
    "pons_library_remove",
    "pons_library_profile_new",
    "pons_library_profile_edit",
    "pons_agent_config_set",
    "pons_agent_config_unset",
];

/// What the policy says about a run's tool use: [`decide`], and behind a
/// run's door ([`crate::door::served`]) the door's own rules too
/// ([`door_decision`]). `cwd` is where the run's Pons tools resolve paths.
pub async fn run_decision(ctx: &RunContext, cwd: &Path, tool: &str, input: &Value) -> Decision {
    let requester = match ctx.requester().await {
        Ok(r) => r,
        Err(e) => return Decision::Deny(format!("Pons couldn't check this: {e}")),
    };
    let always = always_allowed(ctx.root(), ctx.lane());
    let decision = decide(ctx.root(), &requester, tool, input, &always);
    match tool.strip_prefix("mcp__pons__") {
        Some(pons) if crate::door::served() => {
            // The sandbox door treats Ask and Auto alike. Never promote
            // a conversation worker's Ask decision via the project's Full.
            let mode = if ctx.conversation_worker() {
                super::ApprovalMode::Ask
            } else {
                super::approval_mode(ctx.root())
            };
            door_decision(ctx, cwd, pons, input, &always, mode, decision)
        }
        _ => decision,
    }
}

/// The door's rules for a run in the sandbox, over the policy's
/// `decision`: in Full access, what the policy would ask runs; tools that
/// would act outside the sandbox where the run says ([`DOOR_REFUSED`]), and
/// repos that aren't the run's or registered, are refused; another
/// registered repo, but to read it, and [`DOOR_ASK`] tools ask the owner in
/// every mode, unless they always allowed it. What the policy asks about
/// in every mode ([`ASK_IN_EVERY_MODE`]) asks in Full access too.
fn door_decision(
    ctx: &RunContext,
    cwd: &Path,
    pons: &str,
    input: &Value,
    always: &[String],
    mode: pons_core::agent_settings::ApprovalMode,
    decision: Decision,
) -> Decision {
    // An MCP connection's tool (L127) acts on its server, not on a repo or
    // a path the run names: the approval mode decides.
    if crate::mcp_connections::split_tool(pons).is_some() {
        let full = mode == pons_core::agent_settings::ApprovalMode::Full;
        return match decision {
            Decision::Ask if full => Decision::Allow,
            d => d,
        };
    }
    if DOOR_REFUSED.contains(&pons) {
        return Decision::Deny(format!(
            "{pons} isn't available to a run in the sandbox: Pons would make or change a repo outside it, \
             where the run says. Ask the owner to do it in the Pons app or their terminal"
        ));
    }
    if matches!(decision, Decision::Deny(_)) {
        return decision;
    }
    // Refused by the tool anyway in a run: no card for the owner.
    if matches!(pons, "pons_agent_config_set" | "pons_agent_config_unset")
        && let Some(key) = input.get("key").and_then(Value::as_str)
        && pons_core::agent_settings::is_owner_only_key(key)
    {
        return Decision::Deny(format!(
            "{} is the owner's: the main chat and agents can't change it (change it in the app, or with `pons` in your own terminal)",
            pons_core::agent_settings::owner_only_key_name(key)
        ));
    }
    let other_repo = match door_repo(ctx, cwd, pons, input) {
        Ok(other) => other,
        Err(why) => return Decision::Deny(why),
    };
    let full = mode == pons_core::agent_settings::ApprovalMode::Full;
    let decision = match decision {
        Decision::Ask if full && !ASK_IN_EVERY_MODE.contains(&pons) => Decision::Allow,
        d => d,
    };
    let shows = pons == "pons_assets_apply" && input.get("dry_run") == Some(&Value::Bool(true));
    let asks =
        (other_repo && !PONS_READ_TOOLS.contains(&pons)) || (DOOR_ASK.contains(&pons) && !shows);
    if asks && !always.contains(&format!("mcp__pons__{pons}")) {
        return Decision::Ask;
    }
    decision
}

/// Whether a tool use names a repo other than the run's own that it may
/// use: a registered one (for the general chat, every registered repo is
/// its own). An error for any other: Pons would work there outside the
/// sandbox, in a folder the run may have prepared. Repo arguments are
/// resolved as the tools resolve them.
fn door_repo(ctx: &RunContext, cwd: &Path, pons: &str, input: &Value) -> Result<bool, String> {
    let canonical =
        |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    // The general chat's own tools name registered repos only.
    if GENERAL_TOOLS.contains(&pons) {
        return Ok(false);
    }
    // Change sets take a registered repo's name, or a path.
    let by_name = matches!(pons, "pons_set_new" | "pons_set_attach" | "pons_set_detach");
    let mut references: Vec<&str> = Vec::new();
    references.extend(input.get("repo").and_then(Value::as_str));
    if by_name {
        let repos = input.get("repos").and_then(Value::as_array);
        references.extend(repos.into_iter().flatten().filter_map(Value::as_str));
    }
    if references.is_empty() {
        return Ok(false);
    }
    let registered = pons_core::registry::list().map_err(|e| e.to_string())?;
    let own = canonical(ctx.root());
    let general = matches!(ctx, RunContext::Chat { root } if super::general::is_general(root));
    let mut other = false;
    for reference in references {
        let named: Vec<_> = registered.iter().filter(|r| r.name == reference).collect();
        let root = match named.as_slice() {
            [one] if by_name => canonical(Path::new(&one.path)),
            _ => match pons_engine::find_root(&cwd.join(reference)) {
                Ok(root) => canonical(&root),
                Err(_) => {
                    return Err(format!(
                        "{reference:?} isn't a repo registered with Pons, so a run in the sandbox can't use it"
                    ));
                }
            },
        };
        if root == own {
            continue;
        }
        if !registered
            .iter()
            .any(|r| canonical(Path::new(&r.path)) == root)
        {
            return Err(format!(
                "{} isn't a repo registered with Pons, so a run in the sandbox can't use it (the owner adds repos)",
                root.display()
            ));
        }
        other |= !general;
    }
    Ok(other)
}

/// Check a tool use that came through a run's door, before it runs: the
/// run's policy and approval mode, as its agent's permission prompt applies
/// them, and the door's own rules ([`door_decision`]). When they say ask,
/// the owner is asked (unless the agent's permission prompt just asked
/// about this very use). An error is what the run is told.
pub async fn door_check(
    cwd: &Path,
    tool: &str,
    input: &Value,
    hold: &DispatchHold,
) -> Result<(), String> {
    // Claude Code's permission prompt applies the policy itself.
    if PROMPT_TOOLS.contains(&tool) {
        return Ok(());
    }
    let ctx = RunContext::current(cwd)?
        .ok_or("this run's connection to Pons doesn't say whose run it is")?;
    let name = format!("mcp__pons__{tool}");
    match run_decision(&ctx, cwd, &name, input).await {
        Decision::Allow => Ok(()),
        Decision::Deny(why) => Err(why),
        Decision::Ask => {
            if take_grant(&DoorGrant::new(&ctx, cwd, &name, input, hold)) {
                return Ok(());
            }
            // A secret's value isn't for the approval card.
            let mut shown = input.clone();
            if let Some(value) = shown.get_mut("value") {
                *value = "(hidden)".into();
            }
            let approval = ask(
                &ctx,
                ApprovalRequest {
                    category: "tool".into(),
                    summary: summarize(&name, &shown),
                    tool: name,
                    input: shown,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| format!("Pons couldn't ask the owner: {e}"))?;
            match approval.status {
                ApprovalStatus::Allowed => Ok(()),
                _ => Err(refused_message(&approval)),
            }
        }
    }
}

/// Tool uses a person just allowed through the permission prompt, which the
/// door's check of that use then finds (each once, for a while).
#[derive(PartialEq)]
struct DoorGrant {
    hold: DispatchHold,
    run: RunContext,
    actor: Option<String>,
    cwd: PathBuf,
    tool: String,
    // Bind the original arguments, including any value hidden on a card,
    // without keeping that value alive in the cache.
    input_digest: [u8; 32],
}

impl DoorGrant {
    fn new(ctx: &RunContext, cwd: &Path, tool: &str, input: &Value, hold: &DispatchHold) -> Self {
        use sha2::{Digest, Sha256};
        Self {
            hold: hold.clone(),
            run: ctx.clone(),
            actor: run_actor(),
            cwd: cwd.to_owned(),
            tool: tool.to_owned(),
            input_digest: Sha256::digest(input.to_string().as_bytes()).into(),
        }
    }
}

static GRANTS: std::sync::Mutex<Vec<(DoorGrant, std::time::Instant)>> =
    std::sync::Mutex::new(Vec::new());
/// How long such an answer waits for its tool use.
const GRANT_FOR: std::time::Duration = std::time::Duration::from_secs(600);

fn grant(key: DoorGrant) {
    let mut grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
    grants.retain(|(_, at)| at.elapsed() < GRANT_FOR);
    if grants.len() >= 64 {
        grants.remove(0);
    }
    grants.push((key, std::time::Instant::now()));
}

fn take_grant(key: &DoorGrant) -> bool {
    let mut grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
    grants.retain(|(_, at)| at.elapsed() < GRANT_FOR);
    match grants.iter().position(|(stored, _)| stored == key) {
        Some(at) => {
            grants.remove(at);
            true
        }
        None => false,
    }
}

/// Captured once for a run, including while it waits for nested approvals.
/// Never serialized into an RPC or accepted as authority.
#[derive(Debug, Clone, PartialEq)]
pub struct LandingGuard {
    receipt: Option<super::landing::Receipt>,
    root: PathBuf,
    generation: Option<String>,
    deadline: Option<i64>,
}

impl LandingGuard {
    fn capture(root: &Path) -> Result<Self, String> {
        Ok(Self {
            root: root.to_owned(),
            receipt: None,
            generation: super::checkpoint::dispatch_generation(root)?,
            deadline: None,
        })
    }

    fn check(&self) -> Result<(), String> {
        if super::checkpoint::dispatch_generation(&self.root)? != self.generation {
            return Err(
                "The owner changed the hold during landing. Review the operation again.".into(),
            );
        }
        if self.deadline.is_some_and(|at| now_ms() >= at) {
            return Err("Landing approval expired. Review the operation again.".into());
        }
        Ok(())
    }

    /// Claim the exact answered card under the chat lock. A crash or a
    /// downstream error never makes an already claimed card reusable.
    fn claim(&mut self, shown: &Approval, next: super::landing::Receipt) -> Result<(), String> {
        self.deadline = Some(self.deadline.unwrap_or(i64::MAX).min(shown.expires_at));
        update(&self.root, |chat| {
            self.check()?;
            let current = chat
                .state
                .approvals
                .iter_mut()
                .find(|a| a.id == shown.id)
                .ok_or("landing approval disappeared")?;
            if current != shown
                || current.status != ApprovalStatus::Allowed
                || current.used_at.is_some()
                || current.waiter_pid != std::process::id()
                || current.tool != "pons_land"
                || !matches!(current.category.as_str(), "protected_paths" | "secrets")
            {
                return Err("landing approval changed or already used".into());
            }
            current.used_at = Some(now_ms());
            next.record(&mut chat.state, self.receipt.as_ref())
        })?;
        self.receipt = Some(next);
        self.check()
    }
}

/// Secret findings a person waives for a landing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Waivers {
    /// Run-local hold and approval validity checks. Absent for direct owner actions.
    pub guard: Option<LandingGuard>,
    /// `path:line` or `path`.
    pub allow_secrets: Vec<String>,
    /// The version they were shown in; the landing is refused if the lane
    /// has another by then. `None`: whatever is there (a person's own
    /// `--allow-secret`).
    pub version: Option<pons_engine::LaneVersion>,
    /// Land without the lane's edits under frozen paths (paths that differ
    /// only by case, on a file system that ignores case). Only a person's
    /// own `--drop-frozen-edits`: never a run's.
    pub drop_frozen_edits: bool,
}

impl Waivers {
    pub(crate) fn confirm(
        &self,
        repo: &Path,
        result: &pons_engine::LandOutcome,
    ) -> Result<(), String> {
        if let Some(guard) = &self.guard
            && let Some(receipt) = &guard.receipt
        {
            receipt.confirm(&guard.root, repo, result)?;
        }
        Ok(())
    }
    pub(crate) fn tracked(&self) -> bool {
        self.guard.as_ref().is_some_and(|g| g.receipt.is_some())
    }

    pub(crate) fn recheck(&self, repo: &Path, lane: &str) -> Result<(), String> {
        if let Some(guard) = &self.guard {
            if let Some(receipt) = &guard.receipt {
                receipt.check_target(repo, lane)?;
            }
            guard.check()?;
        }
        Ok(())
    }
}

impl From<Vec<String>> for Waivers {
    fn from(allow_secrets: Vec<String>) -> Self {
        Self {
            allow_secrets,
            ..Self::default()
        }
    }
}

/// Land `lane` of `repo` through `land(waivers)`; when a run (`ctx`) hits
/// one of Pons's own approvals (protected paths, secrets), ask a person and,
/// on "allow", record their approval (as them) or waive the findings, then
/// land again. Their answer is for exactly the version they were shown.
/// A run can't waive findings itself: what it asked to waive is ignored and
/// the findings are asked about. Without a run the error is returned as it
/// is. Landing without the edits under frozen paths (`drop_frozen_edits`)
/// is the owner's call, so a run is refused it.
pub async fn land_with_approvals<T, F, Fut>(
    ctx: Option<&RunContext>,
    repo: &Path,
    lane: &str,
    allow_secrets: Vec<String>,
    drop_frozen_edits: bool,
    mut land: F,
) -> Result<T, String>
where
    F: FnMut(Waivers) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let Some(ctx) = ctx else {
        return land(Waivers {
            guard: None,
            allow_secrets,
            version: None,
            drop_frozen_edits,
        })
        .await;
    };
    if drop_frozen_edits {
        return Err(format!(
            "landing {lane} without its edits under frozen paths is the owner's call: ask them \
             to run `pons land {lane} --drop-frozen-edits`"
        ));
    }
    let mut guard = LandingGuard::capture(ctx.root())?;
    let mut waivers = Waivers::default();
    let mut approved_change = None;
    let mut gates = std::collections::BTreeSet::new();
    for _ in 0..3 {
        guard.check()?;
        waivers.guard = Some(guard.clone());
        let error = match land(waivers.clone()).await {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        let protected = error.contains("changes protected paths");
        if !protected && !error.contains("look like secrets") {
            return Err(error);
        }
        // What the person is shown, and the version it's of, come from one
        // look at the lane.
        let review: pons_engine::Review = crate::decode(
            crate::dispatch(
                repo,
                crate::Request::Review {
                    lane: lane.to_owned(),
                },
            )
            .await?,
        )?;
        let Some(version) = review.version() else {
            return Err(format!(
                "{error}\n(ponsd is older than this pons; run `pons daemon restart`, then land again)"
            ));
        };
        let change = &review.view.lane.change_id;
        if approved_change.as_ref().is_some_and(|id| id != change)
            || waivers
                .version
                .as_ref()
                .is_some_and(|prior| prior != &version)
        {
            return Err("lane changed after it was shown to the owner".into());
        }
        if !gates.insert(protected) {
            return Err("landing still requires the same approval. Review the lane again.".into());
        }
        guard.check()?;
        let found: Vec<String> = review.secrets.iter().map(|f| f.location()).collect();
        let (category, summary, detail) = if protected {
            let files = &review.rules.protected_files;
            if files.is_empty() {
                return Err(error);
            }
            (
                "protected_paths",
                format!("land {lane}, which changes protected paths"),
                format!(
                    "lane {lane:?} changes protected paths: {}",
                    files.join(", ")
                ),
            )
        } else {
            if found.is_empty() {
                return Err(error);
            }
            (
                "secrets",
                format!(
                    "land {lane} although it adds what look like secrets ({})",
                    found.join(", ")
                ),
                format!(
                    "lane {lane:?} adds what look like secrets: {}",
                    review
                        .secrets
                        .iter()
                        .map(|f| format!("{} ({}, {})", f.location(), f.kind, f.redacted))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            )
        };
        let allow_secrets = if protected { Vec::new() } else { found };
        let approval = ask(
            ctx,
            ApprovalRequest {
                category: category.into(),
                tool: "pons_land".into(),
                input: json!({
                    "lane": lane,
                    "error": detail,
                    "allow_secrets": allow_secrets,
                    "change_id": change,
                    "trunk_commit_id": review.trunk_commit_id,
                    "version": version,
                }),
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
        guard.check()?;
        let current: pons_engine::Review = crate::decode(
            crate::dispatch(
                repo,
                crate::Request::Review {
                    lane: lane.to_owned(),
                },
            )
            .await?,
        )?;
        if &current.view.lane.change_id != change
            || current.version().as_ref() != Some(&version)
            || current.trunk_commit_id != review.trunk_commit_id
            || current.rules.protected_files != review.rules.protected_files
        {
            return Err("lane or trunk changed after it was shown to the owner".into());
        }
        let by = approval
            .answered_by
            .clone()
            .ok_or("the approval has no approver")?;
        let receipt =
            super::landing::Receipt::prepare(ctx.root(), repo, &approval, guard.receipt.as_ref())?;
        guard.claim(&approval, receipt)?;
        if protected {
            let recorded: pons_core::scope::Approval = crate::decode(
                crate::dispatch(
                    repo,
                    crate::Request::Approve {
                        lane: lane.to_owned(),
                        actor: by.clone(),
                        version: Some(version.clone()),
                    },
                )
                .await?,
            )?;
            if recorded.actor.to_string() != by
                || recorded.lane != lane
                || recorded.change_id != *change
                || recorded.tree_id != version.tree_id
                || recorded.parent_id != version.parent_id
            {
                return Err(
                    "could not verify the recorded approval. Review the lane again.".into(),
                );
            }
        } else {
            waivers.allow_secrets = allow_secrets;
        }
        approved_change = Some(change.clone());
        waivers.version = Some(version);
    }
    Err("landing kept needing approvals; try again".into())
}

/// What Claude Code expects back from the permission prompt tool.
pub fn prompt_reply(allow: bool, input: &Value, message: &str) -> Value {
    super::ChatBackend::Claude.answer_request(super::backend::RequestAnswer::Permission {
        allow,
        input,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landing_claim_is_exact_expiring_and_single_use() {
        let _lock = crate::chat::tests::general_lock();
        let root = crate::chat::tests::temp_home().join("claim");
        std::fs::create_dir_all(&root).unwrap();
        crate::chat::open(&root, None).unwrap();
        let pending = request(
            &root,
            &ApprovalRequest {
                tool: "pons_land".into(),
                category: "protected_paths".into(),
                requester: "chat".into(),
                waiter_pid: std::process::id(),
                input: json!({"lane":"fixture","change_id":"fixture-change"}),
                ..Default::default()
            },
        )
        .unwrap();
        let allowed = answer(
            &root,
            &ApprovalAnswer {
                id: pending.id,
                allow: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut guard = LandingGuard::capture(&root).unwrap();
        std::fs::create_dir_all(root.join(".pons")).unwrap();
        std::fs::write(root.join(".pons/config.toml"), "").unwrap();
        let next = crate::chat::landing::Receipt::prepare(&root, &root, &allowed, None).unwrap();
        let mut wrong = allowed.clone();
        wrong.input = json!({"lane":"another"});
        assert!(guard.claim(&wrong, next.clone()).is_err());
        let mut expired = guard.clone();
        expired.deadline = Some(now_ms() - 1);
        assert!(expired.claim(&allowed, next.clone()).is_err());
        assert!(get(&root, allowed.id).unwrap().used_at.is_none());
        guard.claim(&allowed, next.clone()).unwrap();
        assert!(get(&root, allowed.id).unwrap().used_at.is_some());
        let evidence = crate::chat::checkpoint::read(&root, None).unwrap();
        let receipt = &evidence["current"]["landing_receipts"][0];
        assert_eq!(receipt["outcome"]["status"], "unverified");
        assert_eq!(receipt["approval_ids"], json!([allowed.id]));
        assert!(
            evidence["blockers"]
                .as_array()
                .unwrap()
                .contains(&json!("unverified_landing"))
        );
        assert!(!evidence.to_string().contains("fixture"));
        assert!(next.check_target(&root, "fixture").is_ok());
        assert!(next.check_target(&root, "different").is_err());
        assert!(
            LandingGuard::capture(&root)
                .unwrap()
                .claim(&allowed, next.clone())
                .is_err()
        );
    }

    fn chat() -> Requester {
        Requester::Chat {
            lanes_dir: PathBuf::from("/nowhere/lanes"),
        }
    }

    #[test]
    fn claude_mcp_deadlines_cover_the_whole_card_lifetime() {
        let expected = mcp_tool_timeout().as_millis().to_string();
        assert!(mcp_tool_timeout() >= timeout() + std::time::Duration::from_secs(120));
        let mut command = std::process::Command::new("unused-fake-claude");
        command.env("MCP_TOOL_TIMEOUT", "1");
        command.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "1");
        claude_env(&mut command);
        for key in ["MCP_TOOL_TIMEOUT", "CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT"] {
            assert_eq!(
                command
                    .get_envs()
                    .find(|(k, _)| *k == key)
                    .unwrap()
                    .1
                    .unwrap(),
                expected.as_str()
            );
        }
        let config = pons_mcp_config(&[]);
        assert_eq!(
            config["mcpServers"]["pons"]["timeout"],
            mcp_tool_timeout().as_millis() as u64
        );
    }

    #[test]
    fn cancelled_waiter_is_bound_to_its_session_and_card() {
        let root = super::super::tests::temp_home().join("cancel-bound-waiter");
        update(&root, |chat| {
            chat.state.session_id = Some("session".into());
            Ok(())
        })
        .unwrap();
        let a = request(
            &root,
            &ApprovalRequest {
                tool: "mcp__pons__pons_lane_rm".into(),
                requester: "chat".into(),
                waiter_pid: std::process::id(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(cancel_waiter(&root, "old-session", a.id, a.created_at, a.waiter_pid).is_err());
        assert!(cancel_waiter(&root, "session", a.id, a.created_at + 1, a.waiter_pid).is_err());
        assert!(cancel_waiter(&root, "session", a.id, a.created_at, a.waiter_pid + 1).is_err());
        assert_eq!(get(&root, a.id).unwrap().status, ApprovalStatus::Pending);
        let closed = cancel_waiter(&root, "session", a.id, a.created_at, a.waiter_pid)
            .unwrap()
            .unwrap();
        assert_eq!(closed.status, ApprovalStatus::Cancelled);
        assert_eq!(closed.message.as_deref(), Some("Codex stopped waiting"));
        assert!(
            answer(
                &root,
                &ApprovalAnswer {
                    id: a.id,
                    allow: true,
                    by: Some("human:owner".into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            cancel_waiter(&root, "session", a.id, a.created_at, a.waiter_pid)
                .unwrap()
                .is_none()
        );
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
            lane: "api".into(),
            lane_path: PathBuf::from("/nowhere/lanes/api"),
            scope: vec!["src/**".into()],
        };
        let d = |tool: &str, input: Value| decide(root, &agent, tool, &input, &[]);
        assert_eq!(
            d("Edit", json!({"file_path": "/nowhere/lanes/api/src/a.rs"})),
            Decision::Allow
        );
        assert_eq!(d("Edit", json!({"file_path": "src/b.rs"})), Decision::Allow);
        // The private folder is writable whatever the scope; lookalikes aren't.
        assert_eq!(
            d("Write", json!({"file_path": ".pons-private/report.md"})),
            Decision::Allow
        );
        assert_eq!(
            d("Write", json!({"file_path": ".pons-private-x/a.md"})),
            Decision::Ask
        );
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

    fn ask_input() -> Value {
        json!({
            "questions": [
                {
                    "question": "Which database?",
                    "header": "DB",
                    "multiSelect": false,
                    "options": [
                        {"label": "Postgres", "description": "relational"},
                        {"label": "SQLite", "description": "embedded"}
                    ]
                },
                {
                    "question": "Which features?",
                    "header": "Features",
                    "multiSelect": true,
                    "options": [
                        {"label": "Auth", "description": ""},
                        {"label": "Logs", "description": ""}
                    ]
                }
            ]
        })
    }

    #[test]
    fn questions_are_never_allowed_by_policy() {
        let root = Path::new("/nowhere/repo");
        let always = vec![QUESTION_TOOL.to_owned()];
        assert_eq!(
            decide(root, &chat(), QUESTION_TOOL, &ask_input(), &always),
            Decision::Ask
        );
    }

    #[test]
    fn question_answers_are_keyed_by_question_text() {
        let input = ask_input();
        let qs = questions(&input);
        assert_eq!(qs.len(), 2);
        assert!(qs[1].multi_select);
        assert_eq!(qs[0].labels, vec!["Postgres", "SQLite"]);
        let given: BTreeMap<String, String> = [
            ("1".to_owned(), "Postgres".to_owned()),
            ("features".to_owned(), "Auth, Logs".to_owned()),
        ]
        .into();
        let answers = question_answers(&input, Some(&given)).unwrap();
        assert_eq!(answers["Which database?"], "Postgres");
        assert_eq!(answers["Which features?"], "Auth, Logs");
        // By full text too, and free text is fine.
        let given: BTreeMap<String, String> = [
            ("Which database?".to_owned(), "MySQL, honestly".to_owned()),
            ("2".to_owned(), "Auth".to_owned()),
        ]
        .into();
        assert!(question_answers(&input, Some(&given)).is_ok());
        // Every question needs an answer; unknown questions are refused.
        let one: BTreeMap<String, String> = [("1".to_owned(), "SQLite".to_owned())].into();
        assert!(
            question_answers(&input, Some(&one))
                .unwrap_err()
                .contains("Which features?")
        );
        let bad: BTreeMap<String, String> = [("9".to_owned(), "x".to_owned())].into();
        assert!(question_answers(&input, Some(&bad)).is_err());
        let empty: BTreeMap<String, String> = [
            ("1".to_owned(), " ".to_owned()),
            ("2".to_owned(), "Auth".to_owned()),
        ]
        .into();
        assert!(question_answers(&input, Some(&empty)).is_err());
        assert!(question_answers(&json!({}), None).is_err());
    }

    #[test]
    fn question_reply_adds_answers_to_the_input() {
        let input = ask_input();
        let answers: BTreeMap<String, String> =
            [("Which database?".to_owned(), "Postgres".to_owned())].into();
        let reply = question_reply(&input, &answers);
        assert_eq!(reply["behavior"], "allow");
        assert_eq!(reply["updatedInput"]["questions"], input["questions"]);
        assert_eq!(
            reply["updatedInput"]["answers"],
            json!({"Which database?": "Postgres"})
        );
        assert_eq!(
            question_summary(&input),
            "ask: Which database? (and 1 more)"
        );
    }

    /// A lane's variables win over a chat's: a lane agent started by a chat
    /// is a lane agent.
    #[test]
    fn a_lane_wins_over_a_chat() {
        let vars = |set: &'static [(&str, &str)]| {
            RunVars::from(|k| {
                set.iter()
                    .find(|(name, _)| *name == k)
                    .map(|(_, v)| (*v).to_owned())
            })
        };
        assert_eq!(vars(&[]), None);
        assert_eq!(
            vars(&[("PONS_CHAT", "/r")]),
            Some(RunVars::Chat("/r".into()))
        );
        for set in [
            &[("PONS_LANE", "fix")][..],
            &[("PONS_LANE", "fix"), ("PONS_CHAT", "/r")][..],
        ] {
            assert_eq!(vars(set), Some(RunVars::Lane("fix".into())));
        }
        assert_eq!(
            vars(&[("PONS_LANE", ""), ("PONS_CHAT", "/r")]),
            Some(RunVars::Chat("/r".into()))
        );
    }

    #[test]
    fn owner_tools_are_denied_and_owner_questions_asked_by_pons_itself() {
        let root = Path::new("/nowhere/repo");
        let agent = Requester::Agent {
            lane: "a".into(),
            lane_path: "/nowhere/lanes/a".into(),
            scope: Vec::new(),
        };
        for requester in [&chat(), &agent] {
            for tool in OWNER_ONLY.iter().chain(PROMPT_TOOLS) {
                let name = format!("mcp__pons__{tool}");
                // Even one a person once allowed for good.
                let d = decide(
                    root,
                    requester,
                    &name,
                    &json!({}),
                    std::slice::from_ref(&name),
                );
                assert!(matches!(d, Decision::Deny(_)), "{tool}: {d:?}");
            }
        }
        assert!(asks_owner("pons_secret_set", &json!({"name": "A"})));
        assert!(asks_owner("pons_authority", &json!({"set": "local"})));
        assert!(!asks_owner("pons_authority", &json!({"set": null})));
        assert!(asks_owner("pons_account_default", &json!({"clear": true})));
        assert!(!asks_owner(
            "pons_account_default",
            &json!({"clear": false})
        ));
        assert!(asks_owner("pons_preview_start", &json!({"command": "x"})));
        assert!(!asks_owner("pons_preview_start", &json!({"lane": "a"})));
        assert!(!asks_owner("pons_land", &json!({"lane": "a"})));
        assert!(!asks_owner("pons_lane_clone", &json!({})));
        assert!(asks_owner("pons_lane_clone", &json!({"enabled": false})));
        assert!(asks_owner("pons_lane_clone", &json!({"skip": []})));
        // Build output cleanup is the owner's setting, even to look at in a run.
        assert!(owner_only_refusal("pons_lane_cleanup", &json!({})).is_some());
        // The build cache: anyone may look, only the owner changes it.
        assert!(owner_only_refusal("pons_build_cache", &json!({})).is_none());
        assert!(owner_only_refusal("pons_build_cache", &json!({"max_gb": null})).is_none());
        assert!(owner_only_refusal("pons_build_cache", &json!({"enabled": true})).is_some());
        assert!(owner_only_refusal("pons_build_cache", &json!({"max_gb": 5})).is_some());
    }

    /// A lane agent's lane tools change its own lane without asking; for
    /// another lane, a person is asked (reading is fine). The main chat
    /// directs every lane.
    #[test]
    fn agents_change_their_own_lane_and_ask_for_others() {
        let root = Path::new("/nowhere/repo");
        let agent = Requester::Agent {
            lane: "mine".into(),
            lane_path: "/nowhere/lanes/mine".into(),
            scope: Vec::new(),
        };
        let d = |who: &Requester, tool: &str, input: Value| {
            decide(root, who, &format!("mcp__pons__{tool}"), &input, &[])
        };
        let note = |lane: &str| json!({"lane": lane, "text": "do x next"});
        assert_eq!(d(&agent, "pons_note", note("mine")), Decision::Allow);
        assert_eq!(d(&agent, "pons_note", note("other")), Decision::Ask);
        assert_eq!(
            d(&agent, "pons_note", json!({"lane": "other"})),
            Decision::Allow
        );
        assert_eq!(
            d(&agent, "pons_agent_stop", json!({"lane": "other"})),
            Decision::Ask
        );
        assert_eq!(
            d(&agent, "pons_lane_scope", json!({"lane": "other"})),
            Decision::Allow
        );
        assert_eq!(
            d(
                &agent,
                "pons_lane_scope",
                json!({"lane": "other", "set": ["a/**"]})
            ),
            Decision::Ask
        );
        // Making lanes, and agents in them, is still the agent's.
        for tool in ["pons_lane_new", "pons_agent_start", "pons_test"] {
            assert_eq!(
                d(&agent, tool, json!({"lane": "new"})),
                Decision::Allow,
                "{tool}"
            );
        }
        assert_eq!(d(&chat(), "pons_note", note("other")), Decision::Allow);
    }

    /// In a run, what a tool records is the run's: a person's name in its
    /// arguments is replaced; an agent's stays.
    #[test]
    fn a_run_cant_sign_as_a_person() {
        let args = |actor: Value| {
            json!({"lane": "a", "actor": actor})
                .as_object()
                .unwrap()
                .clone()
        };
        let run = || Some("agent:claude@opus".to_owned());
        for given in [json!("human:owner"), json!("owner"), json!(" human:me ")] {
            let mut a = args(given.clone());
            sign(&mut a, run());
            assert_eq!(a["actor"], "agent:claude@opus", "{given}");
        }
        let mut a = args(json!("agent:reviewer@gpt"));
        sign(&mut a, run());
        assert_eq!(a["actor"], "agent:reviewer@gpt");
        // Outside runs, and without an actor, nothing changes.
        let mut a = args(json!("human:owner"));
        sign(&mut a, None);
        assert_eq!(a["actor"], "human:owner");
        let mut none = json!({"lane": "a"}).as_object().unwrap().clone();
        sign(&mut none, run());
        assert!(!none.contains_key("actor"));
    }

    /// Behind a run's door: in Full access what the policy asks runs; what
    /// would make or register repos where the run says, and repos that
    /// aren't the run's or registered, are refused in every mode; another
    /// registered repo, but to read it, and the owner's own things ask in
    /// every mode.
    #[test]
    fn behind_a_door_the_run_gets_no_more_than_its_prompt_would_allow() {
        // Registering repos also changes General's derived permission paths.
        let _general = crate::chat::tests::general_lock();
        use pons_core::agent_settings::ApprovalMode::{Ask, Auto, Full};
        let home = crate::chat::tests::temp_home();
        let repo = |name: &str, register: bool| {
            let root = home.join(name);
            std::fs::create_dir_all(root.join(".pons")).unwrap();
            std::fs::write(root.join(".pons/config.toml"), "").unwrap();
            let root = pons_platform::paths::canonicalize(&root).unwrap();
            if register {
                crate::chat::tests::register(&root, &format!("{name}-name"));
            }
            root
        };
        let own = repo("door-own", true);
        let other = repo("door-other", true);
        let made = repo("door-made", false);
        // A folder in the run's own lane named like a registered repo, and
        // made a Pons repo of its own.
        let lane = home.join("door-own-lanes/mine");
        std::fs::create_dir_all(lane.join(".jj")).unwrap();
        std::fs::write(lane.join(".jj/pons-root"), own.to_str().unwrap()).unwrap();
        std::fs::create_dir_all(lane.join("door-other-name/.pons")).unwrap();
        std::fs::write(lane.join("door-other-name/.pons/config.toml"), "").unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let agent = RunContext::Agent {
            root: own.clone(),
            lane: "mine".into(),
        };
        let general_dir = super::super::general::ensure().unwrap();
        let general = RunContext::Chat { root: general_dir };
        let d = |ctx: &RunContext, mode, tool: &str, input: Value, always: &[String], decision| {
            door_decision(ctx, &lane, tool, &input, always, mode, decision)
        };
        let deny = || Decision::Deny("policy".into());

        for mode in [Ask, Auto, Full] {
            for tool in DOOR_REFUSED {
                let got = d(
                    &agent,
                    mode,
                    tool,
                    json!({"path": s(&made)}),
                    &[],
                    Decision::Allow,
                );
                assert!(matches!(got, Decision::Deny(_)), "{tool} {mode}: {got:?}");
            }
            assert_eq!(d(&agent, mode, "pons_land", json!({}), &[], deny()), deny());
            // Repos Pons doesn't have, as the tools resolve them.
            for repo in [s(&made), "door-other-name".into(), "/nowhere".into()] {
                let got = d(
                    &agent,
                    mode,
                    "pons_status",
                    json!({"repo": repo}),
                    &[],
                    Decision::Allow,
                );
                assert!(matches!(got, Decision::Deny(_)), "{repo} {mode}: {got:?}");
            }
            // Its own repo, however it's named.
            for repo in [s(&own), s(&lane), ".".into()] {
                let got = d(
                    &agent,
                    mode,
                    "pons_note",
                    json!({"repo": repo}),
                    &[],
                    Decision::Allow,
                );
                assert_eq!(got, Decision::Allow, "{repo} {mode}");
            }
            // Another registered repo: reading it is fine; anything else asks.
            let repo = json!({"repo": s(&other)});
            assert_eq!(
                d(
                    &agent,
                    mode,
                    "pons_status",
                    repo.clone(),
                    &[],
                    Decision::Allow
                ),
                Decision::Allow
            );
            assert_eq!(
                d(
                    &agent,
                    mode,
                    "pons_lane_new",
                    repo.clone(),
                    &[],
                    Decision::Allow
                ),
                Decision::Ask
            );
            let always = ["mcp__pons__pons_lane_new".to_owned()];
            assert_eq!(
                d(
                    &agent,
                    mode,
                    "pons_lane_new",
                    repo.clone(),
                    &always,
                    Decision::Allow
                ),
                Decision::Allow
            );
            // For the general chat, every registered repo is its own.
            assert_eq!(
                d(&general, mode, "pons_lane_new", repo, &[], Decision::Allow),
                Decision::Allow
            );
            // Its message to a project no watch includes asks the owner in
            // every mode, Full access too (L117: the owner's yes, once); a
            // watched one goes.
            let message = json!({"repo": "door-other-name", "message": "hi"});
            assert_eq!(
                d(
                    &general,
                    mode,
                    "pons_general_send",
                    message.clone(),
                    &[],
                    Decision::Ask
                ),
                Decision::Ask,
                "{mode}"
            );
            assert_eq!(
                d(
                    &general,
                    mode,
                    "pons_general_send",
                    message,
                    &[],
                    Decision::Allow
                ),
                Decision::Allow,
                "{mode}"
            );
            // A change set names repos by their registered names.
            let set = json!({"name": "s", "repo": "door-other-name"});
            assert_eq!(
                d(&agent, mode, "pons_set_attach", set, &[], Decision::Allow),
                Decision::Ask
            );
            let set = json!({"name": "s", "repos": ["door-own-name", s(&made)]});
            let got = d(&agent, mode, "pons_set_new", set, &[], Decision::Allow);
            assert!(matches!(got, Decision::Deny(_)), "{got:?}");
            // The owner's things ask, but to look.
            for tool in DOOR_ASK {
                assert_eq!(
                    d(&agent, mode, tool, json!({}), &[], Decision::Allow),
                    Decision::Ask,
                    "{tool}"
                );
            }
            let dry = json!({"dry_run": true});
            assert_eq!(
                d(&agent, mode, "pons_assets_apply", dry, &[], Decision::Allow),
                Decision::Allow
            );
            // What only a person may change isn't asked about: it's refused.
            for key in ["sandbox", " sandbox ", "approval_mode"] {
                for tool in ["pons_agent_config_set", "pons_agent_config_unset"] {
                    let input = json!({"key": key, "value": "off"});
                    let got = d(&agent, mode, tool, input, &[], Decision::Allow);
                    assert!(matches!(got, Decision::Deny(_)), "{tool} {key}: {got:?}");
                }
            }
        }
        // The approval mode: what the policy asks runs in Full access only.
        for (mode, then) in [
            (Ask, Decision::Ask),
            (Auto, Decision::Ask),
            (Full, Decision::Allow),
        ] {
            assert_eq!(
                d(
                    &agent,
                    mode,
                    "pons_land",
                    json!({"lane": "mine"}),
                    &[],
                    Decision::Ask
                ),
                then
            );
        }
    }

    /// What a person allowed in the permission prompt is for that one tool
    /// use, once.
    #[test]
    fn a_prompts_answer_is_for_one_use() {
        let input = json!({"lane": "grant-test", "n": 1});
        let root = Path::new("/repo");
        let run = RunContext::Agent {
            root: root.into(),
            lane: "one".into(),
        };
        let original = DispatchHold(Some((root.into(), None)));
        let key = || DoorGrant::new(&run, root, "mcp__pons__pons_land", &input, &original);
        grant(key());
        assert!(!take_grant(&DoorGrant::new(
            &run,
            root,
            "mcp__pons__pons_land",
            &json!({"lane": "grant-test", "n": 2}),
            &original
        )));
        assert!(!take_grant(&DoorGrant {
            hold: DispatchHold(Some((root.into(), Some("later".into())))),
            ..key()
        }));
        assert!(!take_grant(&DoorGrant {
            tool: "mcp__pons__pons_publish".into(),
            ..key()
        }));
        assert!(!take_grant(&DoorGrant {
            cwd: "/elsewhere".into(),
            ..key()
        }));
        let mut other_actor = key();
        other_actor.actor = Some(format!("{}-other", other_actor.actor.unwrap_or_default()));
        assert!(!take_grant(&other_actor));
        for other in [
            RunContext::Chat { root: root.into() },
            RunContext::Agent {
                root: "/other".into(),
                lane: "one".into(),
            },
            RunContext::Agent {
                root: root.into(),
                lane: "two".into(),
            },
        ] {
            assert!(!take_grant(&DoorGrant {
                run: other,
                ..key()
            }));
        }
        assert!(take_grant(&key()));
        assert!(!take_grant(&key()));
    }

    #[test]
    fn an_answer_must_belong_to_the_original_operation() {
        let root = super::super::tests::temp_home().join("approval-identity");
        let pending = request(
            &root,
            &ApprovalRequest {
                tool: "mcp__pons__pons_publish".into(),
                input: json!({"repo":"/repo","lane":"one"}),
                requester: "agent".into(),
                actor: Some("agent:worker".into()),
                lane: Some("one".into()),
                waiter_pid: std::process::id(),
                ..Default::default()
            },
        )
        .unwrap();
        let allowed = answer(
            &root,
            &ApprovalAnswer {
                id: pending.id,
                allow: true,
                by: Some("human:owner".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(pending.same_request(&allowed));
        for changed in [
            Approval {
                actor: Some("agent:other".into()),
                ..allowed.clone()
            },
            Approval {
                lane: Some("two".into()),
                ..allowed.clone()
            },
            Approval {
                input: json!({"repo":"/other","lane":"one"}),
                ..allowed.clone()
            },
            Approval {
                tool: "mcp__pons__pons_land".into(),
                ..allowed.clone()
            },
            Approval {
                created_at: pending.created_at + 1,
                ..allowed.clone()
            },
            Approval {
                waiter_pid: pending.waiter_pid + 1,
                ..allowed
            },
        ] {
            assert!(!pending.same_request(&changed));
        }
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
