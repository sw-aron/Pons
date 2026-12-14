//! The main chat (M8): one Claude Code conversation per repo that works as
//! the person's orchestrator, only through Pons.
//!
//! - **Live turns** ([`live`], #68): the chat runs one `claude -p
//!   --input-format stream-json --output-format stream-json` process with
//!   the repo's `pons mcp` attached and the orchestrator prompt
//!   ([`chat_prompt.md`](chat_prompt.md)) appended. Messages are written to
//!   its stdin as they arrive (one sent mid-turn is seen at the turn's next
//!   step); it exits after an idle timeout and the next message resumes the
//!   session with `--resume`. The first process starts a session with
//!   `--session-id <uuid>`. With `PONS_CHAT_LIVE=0`, or a `claude` that
//!   can't stream input, each turn is its own `claude -p` process instead
//!   (the per-turn mode below).
//! - **Approvals** ([`approvals`], #68): turns run with
//!   `--permission-prompt-tool mcp__pons__pons_permission_prompt`; what the
//!   default policy doesn't allow waits for a person's answer, shown in the
//!   transcript as `approval_request` / `approval_answer` entries.
//! - **Storage** lives in `~/.pons/chat/<repo key>/` (like agent runs):
//!   `chat.json` (session, queue, the running turn, totals), `transcript.jsonl`
//!   (append-only [`ChatEntry`] lines with a monotonic `seq`), `turns/<n>.log`
//!   (each turn's raw stream-json) and `turns.jsonl` (finished turns' cost
//!   records, stored in the repo's metadata by [`sync_runs`]).
//! - **One turn at a time.** Messages are queued; when a turn ends, everything
//!   queued runs as the next turn (merged into one prompt). A runner
//!   ([`drain`]) holds `runner.lock` while it works through the queue; `ponsd`
//!   runs it when it's up (and streams entries on `/v1/events`), otherwise a
//!   detached `pons chat worker` process does. Claude writes to a file, not a
//!   pipe, so a turn survives its runner dying; the next runner picks it up.
//! - **Stop** interrupts a live turn (a stream-json `interrupt`, killing the
//!   process if that doesn't end it) or kills a per-turn process's group;
//!   queued messages then run (unless the queue is cleared too).
//! - **Sessions** (#69): the chat is a series of numbered sessions. `end`
//!   queues a settle turn (land what's ready, remove empty lanes, leave a
//!   handoff note on the rest, answer with a session summary); when it
//!   finishes, the transcript, raw logs, summary and `session.json` move to
//!   `sessions/<n>/` (read-only) and the next message starts session n+1.
//!   `reset` archives the same way without the settle turn. A fresh
//!   session's first turn is prefixed with a briefing built from Pons state
//!   ([`Request::ChatBriefing`](crate::Request::ChatBriefing)) instead of
//!   the old transcript.
//! - **Context meter:** the latest assistant message's input + cache tokens
//!   are the session's context size; past [`CONTEXT_NOTICE_PERCENT`] of the
//!   model's window a notice offers to end the session.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_core::runs::{AgentRunRecord, RunUsage};
use pons_platform::process::{self, Background, Run, pid_alive};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::{self, parse_usage};
pub use attachments::{AttachmentInput, ChatAttachment};
pub use pons_core::agent_settings::ApprovalMode;

pub mod approvals;
pub mod attachments;
pub mod bash_hook;
pub mod connector_requests;
pub mod decisions;
pub mod events;
pub mod failures;
pub mod general;
pub mod live;
pub mod secrets;
pub mod shell;
pub mod tasks;
pub mod waiting;

/// The orchestrator system prompt, appended to Claude Code's own.
const PROMPT: &str = include_str!("chat_prompt.md");

/// The agent name the chat's turns are recorded under (`pons cost`).
pub const CHAT_AGENT: &str = "main-chat";
/// The "lane" the chat's turns are recorded under. Not a valid lane name, so
/// it never mixes with a real lane's runs.
pub const CHAT_LANE: &str = "(main chat)";
/// Past this share of the context window, the chat offers to end the session.
pub const CONTEXT_NOTICE_PERCENT: u64 = 70;
/// The context window assumed when Claude Code doesn't report one.
pub const DEFAULT_CONTEXT_LIMIT: u64 = 200_000;
/// [`QueuedMessage::source`] of the settle turn `end` queues.
pub(crate) const END_SOURCE: &str = "end";

/// Tool results are kept up to this many bytes in the transcript.
const RESULT_MAX: usize = 2000;
/// Tool inputs bigger than this (serialized) are replaced by a preview.
const INPUT_MAX: usize = 4000;
pub(crate) const POLL: Duration = Duration::from_millis(150);

/// A message waiting for its turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QueuedMessage {
    /// The `seq` of its transcript entry.
    pub id: u64,
    pub text: String,
    /// `human:<name>`, `agent:...`, or `pons` for events.
    pub from: String,
    /// `user`, or `event` (Pons events waking the chat, #65).
    #[serde(default = "user_source")]
    pub source: String,
    /// Unix milliseconds.
    pub at: i64,
    /// Written to the live process (the batch's uuid) and not yet taken in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<String>,
    /// Files sent with it (#104).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ChatAttachment>,
    /// What the agent should hear first: `!` commands the person ran since
    /// its last turn, with their output (#147).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Sent while a live turn runs (L103): Pons holds it, so it can still be
    /// unsent or edited, until the running turn's current step ends (the
    /// stream shows an assistant message, a tool call or a tool result),
    /// then hands it to the process, which reads it at its next step. The
    /// apps show it as "sends at the next step". Cleared when the step ends
    /// or the turn does.
    #[serde(default, skip_serializing_if = "is_false")]
    pub next_step: bool,
}

fn user_source() -> String {
    "user".to_owned()
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The turn in progress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunningTurn {
    pub turn: u64,
    /// The `sh` wrapper's pid, which is also the process group (0 if the
    /// process couldn't be started).
    pub pid: u32,
    /// Unix milliseconds.
    pub started_at: i64,
    /// The queued messages this turn answers.
    pub messages: Vec<u64>,
    pub session_id: String,
    pub resumed: bool,
    #[serde(default)]
    pub model: Option<String>,
    /// `--effort` for the turn (the chat's own; `None`: the orchestrator
    /// default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub stop_requested: bool,
    /// Why the process couldn't be started.
    #[serde(default)]
    pub spawn_error: Option<String>,
    /// First line of the prompt, for the cost record.
    #[serde(default)]
    pub task: String,
    /// The live process running it (`None`: a per-turn process).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<u64>,
    /// The live process's log line it started at.
    #[serde(default)]
    pub first_line: u64,
    /// When a stop was asked for, unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_at: Option<i64>,
    /// Whether its process runs in the sandbox (Settings › Agents).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sandboxed: bool,
}

/// `chat.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatState {
    pub repo: String,
    /// The Claude Code session the chat resumes.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Whether a turn got far enough to create the session (Claude Code
    /// reported it); until then the next turn starts it again.
    #[serde(default)]
    pub session_started: bool,
    /// `--model` for turns; `None` is Claude Code's default.
    #[serde(default)]
    pub model: Option<String>,
    /// `--effort` for turns (#104); `None` is the orchestrator default from
    /// the agent settings.
    #[serde(default)]
    pub effort: Option<String>,
    /// The last `seq` given out (survives resets).
    #[serde(default)]
    pub last_seq: u64,
    /// Entries from the last update, saved here before they're appended to
    /// the transcript, so a process killed between the two writes neither
    /// loses them nor (with the log cursor saved alongside) records them
    /// twice: the next update appends whichever the transcript is missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unflushed: Vec<ChatEntry>,
    /// Turns started so far (survives resets; turn numbers are unique).
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub queue: Vec<QueuedMessage>,
    #[serde(default)]
    pub running: Option<RunningTurn>,
    /// How many lines of `turns.jsonl` are stored in the repo's metadata.
    #[serde(default)]
    pub recorded_turns: usize,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub total_tokens: u64,
    /// Unix seconds.
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub resets: u32,
    /// The current session's number (1 for the first; 0 in old state files
    /// means 1).
    #[serde(default)]
    pub session: u64,
    /// When the current session began, unix milliseconds (0: with the chat).
    #[serde(default)]
    pub session_started_at: i64,
    /// Lanes the current session created (its own `pons_lane_new` and
    /// `pons_agent_start` calls that succeeded): the lanes it owns.
    #[serde(default)]
    pub session_lanes: Vec<String>,
    #[serde(default)]
    pub session_turns: u64,
    /// Estimated API-equivalent cost of the current session's turns.
    #[serde(default)]
    pub session_cost_usd: f64,
    /// The queued settle turn's message id while the session is ending.
    #[serde(default)]
    pub ending: Option<u64>,
    /// The session's current context size in tokens (input + cache tokens
    /// of the latest assistant message).
    #[serde(default)]
    pub context_tokens: u64,
    /// The model's context window, as Claude Code last reported it.
    #[serde(default)]
    pub context_limit: Option<u64>,
    /// Whether the "context is getting full" notice went out this session.
    #[serde(default)]
    pub context_noticed: bool,
    /// The live process, while there is one.
    #[serde(default)]
    pub live: Option<live::LiveProcess>,
    /// Live processes started so far (numbers their files).
    #[serde(default)]
    pub procs: u64,
    /// Why live turns don't work with this `claude` (then turns are per
    /// process).
    #[serde(default)]
    pub live_unsupported: Option<String>,
    /// Pending approvals and the latest answered ones.
    #[serde(default)]
    pub approvals: Vec<approvals::Approval>,
    /// The last approval id given out.
    #[serde(default)]
    pub last_approval: u64,
    /// Tools a person allowed for the chat for good ("always allow"); kept
    /// for the session.
    #[serde(default)]
    pub always_allow: Vec<String>,
    /// Tools a person allowed for good for each lane's agents.
    #[serde(default)]
    pub lane_always: std::collections::BTreeMap<String, Vec<String>>,
    /// The approval mode the owner chose for this chat and its lane agents
    /// (#144); `None` follows the default in the agent settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalMode>,
    /// `!` command context (see [`QueuedMessage::context`]) an unsent
    /// message carried when nothing else was queued to take it (#183); the
    /// next message sent gets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_context: Option<String>,
    /// The general chat's watches (L112): projects whose events it gets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<general::Watch>,
    /// The last watch id given out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_watch: u64,
    /// The general chat's messages to repo chats still waiting for an
    /// answer: repo root -> message id there.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub awaiting: std::collections::BTreeMap<String, u64>,
    /// Decisions for the owner (L116): the open ones and the latest closed.
    /// They outlive sessions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<decisions::Decision>,
    /// The last decision id given out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_decision: u64,
    /// Goes up whenever `decisions` change, however they change (see
    /// [`update`]): the order of what clients read (decision-sync).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub decisions_rev: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl ChatState {
    fn session_number(&self) -> u64 {
        self.session.max(1)
    }
}

/// One line of the transcript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatEntry {
    /// Increases by one per entry, across resets: a cursor for `log --since`.
    pub seq: u64,
    /// Unix milliseconds.
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// Which line of the turn's raw log this came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(flatten)]
    pub entry: ChatEntryKind,
}

/// What a transcript entry is. Serialized with a `kind` tag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEntryKind {
    /// A message from a person (or another agent).
    User {
        text: String,
        from: String,
        /// Files sent with it (#104), stored in the chat's directory.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<ChatAttachment>,
        /// Which client sent it, where Pons records that (L138): a
        /// decision's answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<crate::via::Via>,
    },
    /// A Pons event that wakes the chat (#65).
    Event { text: String, source: String },
    TurnStart {
        /// The `seq`s of the messages this turn answers.
        messages: Vec<u64>,
        session_id: String,
        resumed: bool,
        #[serde(default)]
        model: Option<String>,
    },
    /// Text from the assistant.
    Assistant { text: String },
    ToolCall {
        id: String,
        /// As Claude Code names it, e.g. `mcp__pons__pons_lane_new`.
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        #[serde(default)]
        name: Option<String>,
        is_error: bool,
        /// Up to 2000 bytes of the result.
        text: String,
        truncated: bool,
    },
    /// A line that wasn't a stream-json event (Claude Code's stderr).
    Stderr { text: String },
    /// A command the chat ran in the background (#247: `run_in_background`,
    /// the Bash hook, or moved there after its timeout) ended, from Claude
    /// Code's `task_notification`. It may come after the turn that started
    /// it, before the turn Claude Code starts by itself to look at it.
    TaskEnd {
        /// Claude Code's task id.
        task_id: String,
        /// The `tool_use` that started it, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// The shell command (its description when the call wasn't seen).
        command: String,
        /// `completed`, `failed`, `killed` or `stopped`.
        status: String,
        /// The exit code, when Claude Code says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Claude Code's summary (`Background command "…" failed with exit
        /// code 1`).
        text: String,
    },
    TurnEnd {
        exit_code: Option<i32>,
        stopped: bool,
        #[serde(default)]
        error: Option<String>,
        duration_ms: u64,
        usage: RunUsage,
        #[serde(default)]
        model: Option<String>,
        /// The assistant's final answer.
        #[serde(default)]
        result: Option<String>,
    },
    /// Something Pons did to the chat (a reset, dropped messages).
    Notice { text: String },
    /// Queued messages the running (live) turn took in mid-way.
    TurnInput { messages: Vec<u64> },
    /// A person took back a queued message (#183) before any turn took it
    /// in: the chat never sees it, and clients hide its `user` entry.
    MessageUnsent {
        /// The unsent message's id (its `user` entry's `seq`).
        id: u64,
        /// Who unsent it, `human:<name>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// A run asks a person for permission (see [`approvals`]).
    ApprovalRequest {
        /// The approval's id (`pons chat answer <id>`).
        id: u64,
        /// `tool`, `protected_paths`, `secrets` or `question`.
        category: String,
        tool: String,
        input: Value,
        summary: String,
        /// `chat` or `agent`.
        requester: String,
        #[serde(default)]
        lane: Option<String>,
    },
    /// How an approval was settled.
    ApprovalAnswer {
        id: u64,
        status: approvals::ApprovalStatus,
        #[serde(default)]
        always: bool,
        /// The person who answered (none when it expired or was cancelled).
        #[serde(default)]
        by: Option<String>,
        #[serde(default)]
        message: Option<String>,
        /// A question's answers (question text -> answer), #157.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<std::collections::BTreeMap<String, String>>,
    },
    /// A person ran a shell command in the chat (`!`, #147); `id` is this
    /// entry's `seq`.
    Shell {
        id: u64,
        command: String,
        /// Where it runs (the repo root, or the lane).
        cwd: String,
        /// The person, `human:<name>`.
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
    },
    /// More of a command's output (terminal escapes stripped). `capped`:
    /// the transcript gets no more of it (see `chat_run_output`).
    ShellOutput {
        id: u64,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        capped: bool,
    },
    /// An agent asks the owner for a secret (L120, see [`secrets`]); `id`
    /// is the request's. The apps show it as a card with a masked field;
    /// its state is in the chat's status (`secret_requests`). Never a value.
    SecretRequest {
        id: u64,
        name: String,
        reason: String,
        scope: secrets::SecretScope,
        asked_by: String,
    },
    /// An agent asks the owner to sign in to an MCP server (L143, see
    /// [`connector_requests`]); `id` is the request's. The apps show it as
    /// a card with a Sign in button; its state is in the chat's status
    /// (`connector_requests`). Never a URL, code or token.
    ConnectorSignIn {
        id: u64,
        name: String,
        clients: Vec<pons_core::connectors::Client>,
        /// Which server each client means (scope and project).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        servers: Vec<crate::connectors::ServerRef>,
        reason: String,
        asked_by: String,
    },
    /// A command ended.
    ShellEnd {
        id: u64,
        exit_code: Option<i32>,
        stopped: bool,
        duration_ms: u64,
        /// All its output, in bytes.
        bytes: u64,
        /// The end of its output, when the transcript didn't get all of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tail: Option<String>,
        /// Why it ended other than by exiting.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// `pons chat status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatStatus {
    pub repo: String,
    pub running: bool,
    /// The running turn's number.
    pub turn: Option<u64>,
    /// When the running turn started, unix milliseconds.
    pub turn_started_at: Option<i64>,
    pub queued: usize,
    pub queue: Vec<QueuedMessage>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    /// The chat's effort for next turns (`None`: the orchestrator default).
    #[serde(default)]
    pub effort: Option<String>,
    pub turns: u64,
    /// Estimated API-equivalent cost of every turn so far: Claude Code's
    /// `total_cost_usd`, priced at API rates. Not a charge when Claude Code
    /// is logged in with a subscription.
    pub cost_usd: f64,
    pub total_tokens: u64,
    /// The newest entry's `seq` (0 for an empty chat).
    pub last_seq: u64,
    /// The current session's number.
    #[serde(default)]
    pub session: u64,
    /// Lanes the current session created (the lanes `end` settles).
    #[serde(default)]
    pub session_lanes: Vec<String>,
    /// Whether `end` is settling the session (its settle turn is queued or
    /// running).
    #[serde(default)]
    pub ending: bool,
    /// The session's current context size in tokens.
    #[serde(default)]
    pub context_tokens: u64,
    /// The model's context window in tokens.
    #[serde(default)]
    pub context_limit: u64,
    /// Whether a live Claude Code process is up (it takes messages mid-turn).
    #[serde(default)]
    pub live: bool,
    /// The live process's running background tasks (#163), e.g. a dev
    /// server. They stop when it idles out or closes (a notice says so);
    /// `stop` with `background` stops them on purpose.
    #[serde(default)]
    pub background_tasks: Vec<live::BackgroundTask>,
    /// Tasks running in the foreground of the current turn (L136 part 2b): a
    /// Bash call in its first 30 s (after that it moves to the background), a
    /// subagent. Each has its call's `tool_use_id`, to match the transcript's
    /// open `tool_call`. `chat_task_stop` stops one of these or a background
    /// task.
    #[serde(default)]
    pub foreground_tasks: Vec<live::BackgroundTask>,
    /// Approvals waiting for a person's answer.
    #[serde(default)]
    pub approvals: Vec<approvals::Approval>,
    /// This machine's time (unix milliseconds), with `approvals` (they expire
    /// by it, and whoever shows them may have another, L117) and running
    /// tasks (the apps tick their elapsed time by it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_now: Option<i64>,
    /// Whether the agent has run in the current session (#128): false for a
    /// session that was only opened (`chat_open`), until its first message
    /// starts Claude Code.
    #[serde(default)]
    pub agent_started: bool,
    /// The repo's queued exit (#129), active or the last one until it's
    /// dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<crate::exit::ExitState>,
    /// `!` commands still running (#147).
    #[serde(default)]
    pub shells: Vec<shell::ShellCommand>,
    /// The approval mode turns and the repo's lane agents run in (#144):
    /// the chat's own choice, else the default from the agent settings.
    #[serde(default)]
    pub approval_mode: ApprovalMode,
    /// The chat's own choice (`None`: it follows the default).
    #[serde(default)]
    pub approval_mode_chosen: Option<ApprovalMode>,
    /// Whether this is the general chat (L112), not a repo's: `repo` is
    /// then its workspace (`~/.pons/general`).
    #[serde(default)]
    pub general: bool,
    /// The general chat's watches (L112): the projects whose events it
    /// gets, with the owner's instructions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<general::Watch>,
    /// Decisions waiting for the owner (L116), oldest first. Nothing waits
    /// for them: they're questions the chat left to answer when convenient.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<decisions::Decision>,
    /// The decisions' revision (decision-sync): goes up with every change
    /// to them. A client keeps the highest it has shown and ignores reads,
    /// events and answers with a lower one; `ChatLog`'s wait returns as
    /// soon as it differs from the one sent. Only compare within one chat.
    #[serde(default)]
    pub decisions_rev: u64,
    /// Secrets the chat asked for (L120): open, saved, and the latest
    /// closed ones. Names and reasons, never values.
    #[serde(default)]
    pub secret_requests: Vec<secrets::SecretRequest>,
    /// Connector sign-ins the chat asked for (L143): open, and the latest
    /// closed ones. Server names and reasons only.
    #[serde(default)]
    pub connector_requests: Vec<connector_requests::ConnectorRequest>,
    /// Whether the chat's process (the live one, or the running turn's)
    /// runs in the sandbox (Settings › Agents).
    #[serde(default)]
    pub sandboxed: bool,
}

/// A chat session, archived or current (`pons chat sessions`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatSession {
    /// The session's number.
    pub id: u64,
    /// The Claude Code session it resumed.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Unix milliseconds.
    pub started_at: i64,
    /// Unix milliseconds; None for the current session.
    #[serde(default)]
    pub ended_at: Option<i64>,
    /// `end` (settled and summarized) or `reset`; None for the current one.
    #[serde(default)]
    pub ended_by: Option<String>,
    pub turns: u64,
    /// Estimated API-equivalent cost of its turns (not a charge on a
    /// subscription).
    pub cost_usd: f64,
    /// Lanes it created.
    #[serde(default)]
    pub lanes: Vec<String>,
    /// The summary its settle turn wrote (`end` only).
    #[serde(default)]
    pub summary: Option<String>,
    pub current: bool,
}

/// `pons chat show <id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSessionView {
    pub session: ChatSession,
    pub entries: Vec<ChatEntry>,
}

/// `pons chat end`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatEnded {
    /// The settle turn's message id, when one was queued (follow it like a
    /// sent message). None when there was nothing to settle and the session
    /// was archived at once.
    pub id: Option<u64>,
    /// The archived session, when it was archived at once.
    pub archived: Option<ChatSession>,
    pub status: ChatStatus,
}

/// `pons chat briefing`: what a fresh session is told about the repo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatBriefing {
    pub text: String,
}

/// `pons chat send`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSent {
    /// The message's `seq`; the turn that answers it lists it in `messages`.
    pub id: u64,
    /// Whether it waits behind a running turn.
    pub queued: bool,
    pub status: ChatStatus,
}

/// `pons chat unsend` (#183).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatUnsent {
    /// The unsent message's id.
    pub id: u64,
    /// The message as it was queued (its text and attachments, e.g. to put
    /// back in a composer for editing; the attachment files are kept).
    pub message: QueuedMessage,
    pub status: ChatStatus,
}

/// `pons chat log`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatLog {
    pub entries: Vec<ChatEntry>,
    pub status: ChatStatus,
}

/// `pons chat open` (#128): the chat's current session, ready for a message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatOpened {
    /// Whether this call created the chat's storage and first session.
    pub created: bool,
    pub entries: Vec<ChatEntry>,
    pub status: ChatStatus,
}

/// What to send.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatSendOptions {
    pub text: String,
    /// Who sends it, `kind:name`; defaults to the local user.
    pub from: Option<String>,
    /// Use this model for this and later turns.
    pub model: Option<String>,
    /// Use this effort (`low` … `max`) for this and later turns; empty
    /// clears it.
    #[serde(default)]
    pub effort: Option<String>,
    /// Files to send with the message.
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
    /// Set for Pons events (#65): the event's source, e.g. `checks_failed`.
    pub event: Option<String>,
    /// A message from the general chat that the machine it lives on relayed
    /// and checked there (L117): [`send`] doesn't check it again. Only
    /// ponsd's `/v1/rpc` sets it, for that machine; never read from a request.
    #[serde(skip)]
    pub general_relay: bool,
    /// Which client sent it, for its transcript entry (L138). Only Pons
    /// sets it (a decision's answer); never read from a request.
    #[serde(skip)]
    pub via: Option<crate::via::Via>,
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn root_string(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// Where a repo's chat lives.
pub fn chat_dir(root: &Path) -> PathBuf {
    pons_core::registry::pons_home()
        .join("chat")
        .join(agents::key(&root_string(root), "main"))
}

fn turn_file(dir: &Path, turn: u64, ext: &str) -> PathBuf {
    dir.join("turns").join(format!("{turn}.{ext}"))
}

fn read_state(dir: &Path, root: &Path) -> ChatState {
    std::fs::read_to_string(dir.join("chat.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| ChatState {
            repo: root_string(root),
            created_at: now_ms() / 1000,
            ..Default::default()
        })
}

fn write_state(dir: &Path, state: &ChatState) -> Result<(), String> {
    let tmp = dir.join("chat.json.tmp");
    pons_platform::private::write(&tmp, serde_json::to_string_pretty(state).unwrap())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join("chat.json")).map_err(|e| format!("saving chat state: {e}"))
}

/// The chat state while its lock is held; entries pushed are appended to the
/// transcript when the update finishes.
pub(crate) struct Chat {
    dir: PathBuf,
    state: ChatState,
    new: Vec<ChatEntry>,
    /// Entries already appended to the transcript during this update (by
    /// [`Chat::flush`]); still returned to the caller.
    written: Vec<ChatEntry>,
    /// The decisions' revision if this update changes them (see
    /// [`decisions::revise`]).
    next_decisions_rev: u64,
}

impl shell::Entries for Chat {
    fn next_seq(&self) -> u64 {
        self.state.last_seq + 1
    }

    fn push_entry(&mut self, entry: ChatEntryKind) -> u64 {
        self.push(None, None, entry)
    }
}

impl Chat {
    fn push(&mut self, turn: Option<u64>, line: Option<u64>, entry: ChatEntryKind) -> u64 {
        self.state.last_seq += 1;
        self.new.push(ChatEntry {
            seq: self.state.last_seq,
            ts: now_ms(),
            turn,
            line,
            entry,
        });
        self.state.last_seq
    }

    /// Append the entries pushed so far to the transcript now (before it's
    /// archived, so they stay with their session).
    fn flush(&mut self) -> Result<(), String> {
        append_entries(&self.dir, &self.new)?;
        self.written.append(&mut self.new);
        Ok(())
    }
}

pub(crate) fn append_entries(dir: &Path, entries: &[ChatEntry]) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut text = String::new();
    for entry in entries {
        text.push_str(&serde_json::to_string(entry).unwrap());
        text.push('\n');
    }
    let mut file = pons_platform::private::append(&dir.join("transcript.jsonl"))
        .map_err(|e| format!("opening transcript: {e}"))?;
    file.write_all(text.as_bytes())
        .map_err(|e| format!("writing transcript: {e}"))
}

/// Append the last update's entries the transcript doesn't have yet (the
/// process died after saving the state but before appending them).
fn recover_unflushed(dir: &Path, state: &mut ChatState) -> Result<(), String> {
    if state.unflushed.is_empty() {
        return Ok(());
    }
    let have = transcript_last_seq(dir);
    let missing: Vec<ChatEntry> = std::mem::take(&mut state.unflushed)
        .into_iter()
        .filter(|e| e.seq > have)
        .collect();
    append_entries(dir, &missing)
}

/// The `seq` of the transcript's last entry (0 when it's empty or missing).
fn transcript_last_seq(dir: &Path) -> u64 {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(dir.join("transcript.jsonl")) else {
        return 0;
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(256 * 1024);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return 0;
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<ChatEntry>(l).ok())
        .map(|e| e.seq)
        .unwrap_or(0)
}

/// Read-modify-write the chat under its lock. Nothing is saved if `f` fails.
/// Returns `f`'s result and the entries it appended.
fn update<T>(
    root: &Path,
    f: impl FnOnce(&mut Chat) -> Result<T, String>,
) -> Result<(T, Vec<ChatEntry>), String> {
    let dir = chat_dir(root);
    std::fs::create_dir_all(dir.join("turns"))
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|e| format!("opening chat lock: {e}"))?;
    lock.lock().map_err(|e| format!("locking chat: {e}"))?;
    let mut state = read_state(&dir, root);
    recover_unflushed(&dir, &mut state)?;
    let decisions_then = state.decisions.clone();
    let next_decisions_rev = decisions::next_rev(&state);
    let mut chat = Chat {
        state,
        dir: dir.clone(),
        new: Vec::new(),
        written: Vec::new(),
        next_decisions_rev,
    };
    let out = f(&mut chat)?;
    decisions::revise(&mut chat.state, &decisions_then, next_decisions_rev);
    // State first (an atomic rename, carrying the entries), then the
    // transcript: a crash in between is repaired by the next update.
    chat.state.unflushed = chat.new.clone();
    write_state(&dir, &chat.state)?;
    append_entries(&dir, &chat.new)?;
    drop(lock);
    let mut entries = chat.written;
    entries.append(&mut chat.new);
    Ok((out, entries))
}

fn status_of(state: &ChatState) -> ChatStatus {
    let approvals = approvals::pending(state);
    // Running tasks, marked when the owner asked to stop them.
    let tasks = |pick: fn(&live::LiveProcess) -> &Vec<live::BackgroundTask>| {
        let Some(p) = state.live.as_ref().filter(|p| p.closing.is_none()) else {
            return Vec::new();
        };
        pick(p)
            .iter()
            .map(|t| live::BackgroundTask {
                stopping: p.stopping.iter().any(|s| s.id == t.id),
                ..t.clone()
            })
            .collect::<Vec<_>>()
    };
    let background_tasks = tasks(|p| &p.tasks);
    let foreground_tasks = tasks(|p| &p.foreground);
    let tick =
        !approvals.is_empty() || !background_tasks.is_empty() || !foreground_tasks.is_empty();
    ChatStatus {
        repo: state.repo.clone(),
        running: state.running.is_some(),
        turn: state.running.as_ref().map(|r| r.turn),
        turn_started_at: state.running.as_ref().map(|r| r.started_at),
        queued: state.queue.len(),
        queue: state.queue.clone(),
        session_id: state.session_id.clone(),
        model: state.model.clone(),
        effort: state.effort.clone(),
        turns: state.turns,
        cost_usd: state.cost_usd,
        total_tokens: state.total_tokens,
        last_seq: state.last_seq,
        session: state.session_number(),
        session_lanes: state.session_lanes.clone(),
        ending: state.ending.is_some(),
        context_tokens: state.context_tokens,
        context_limit: context_limit(state),
        live: state.live.is_some(),
        background_tasks,
        foreground_tasks,
        host_now: tick.then(now_ms),
        approvals,
        agent_started: state.session_started || state.running.is_some(),
        exit: crate::exit::status(Path::new(&state.repo)),
        shells: shell::running(&chat_dir(Path::new(&state.repo))),
        approval_mode: effective_approval_mode(state),
        approval_mode_chosen: state.approval_mode,
        general: general::is_general(Path::new(&state.repo)),
        watches: state.watches.clone(),
        decisions: decisions::open(state),
        decisions_rev: state.decisions_rev,
        secret_requests: secrets::for_chat(Path::new(&state.repo), None),
        connector_requests: connector_requests::for_chat(Path::new(&state.repo), None),
        sandboxed: match &state.live {
            Some(p) => p.sandboxed,
            None => state.running.as_ref().is_some_and(|t| t.sandboxed),
        },
    }
}

/// The default approval mode from the global agent settings (#144); Auto
/// when they can't be read.
pub fn default_approval_mode() -> ApprovalMode {
    pons_core::agent_settings::load(None)
        .map(|s| s.approval_mode)
        .unwrap_or_default()
}

fn effective_approval_mode(state: &ChatState) -> ApprovalMode {
    state.approval_mode.unwrap_or_else(default_approval_mode)
}

/// The approval mode the repo's chat turns and lane agents run in now.
pub fn approval_mode(root: &Path) -> ApprovalMode {
    effective_approval_mode(&read_state(&chat_dir(root), root))
}

/// Choose the chat's approval mode (`None`: follow the default). Only a
/// person may: refused for agent actors, so neither the chat nor its agents
/// can loosen their own approvals (#144). Applies from the next message (a
/// live process restarts with it once idle) and to lane agents started
/// from then on.
pub fn set_approval_mode(
    root: &Path,
    mode: Option<ApprovalMode>,
    by: Option<&str>,
) -> Result<ChatStatus, String> {
    let by = by
        .map(str::to_owned)
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string());
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only a person can change the approval mode, not {by} (the chat and agents can't loosen their own approvals)"
        ));
    }
    let (status, _) = update(root, |chat| {
        let before = effective_approval_mode(&chat.state);
        chat.state.approval_mode = mode;
        let after = effective_approval_mode(&chat.state);
        if before != after || mode.is_none() {
            let how = match mode {
                Some(m) => approval_mode_label(m).to_owned(),
                None => format!("the default ({})", approval_mode_label(after)),
            };
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "approval mode: {how}, set by {} (applies from the next message)",
                        actor.name
                    ),
                },
            );
        }
        Ok(status_of(&chat.state))
    })?;
    Ok(status)
}

/// How people see a mode.
pub fn approval_mode_label(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Ask => "Ask",
        ApprovalMode::Auto => "Auto",
        ApprovalMode::Full => "Full access",
    }
}

/// The context window for the chat's model: what Claude Code reported, else
/// 1M for `[1m]` models, else [`DEFAULT_CONTEXT_LIMIT`].
fn context_limit(state: &ChatState) -> u64 {
    state.context_limit.unwrap_or_else(|| {
        if state.model.as_deref().is_some_and(|m| m.contains("[1m]")) {
            1_000_000
        } else {
            DEFAULT_CONTEXT_LIMIT
        }
    })
}

/// The chat's state now.
pub fn status(root: &Path) -> ChatStatus {
    status_of(&read_state(&chat_dir(root), root))
}

/// Open the main chat (#128): make sure its storage and current session
/// exist, so a client can show the session with a composer ready to type,
/// and return the session's last `limit` entries (default 200). Idempotent.
///
/// Opening never starts the agent: Claude Code only runs when a message is
/// queued ([`send`]), so opening a chat costs nothing. The rule lives here
/// so every client (desktop, phone, CLI, MCP) gets it.
pub fn open(root: &Path, limit: Option<usize>) -> Result<ChatOpened, String> {
    let created = !chat_dir(root).join("chat.json").exists();
    update(root, |chat| {
        if chat.state.session_started_at == 0 {
            chat.state.session_started_at = now_ms();
        }
        Ok(())
    })?;
    let log = log(root, None, limit, None, None);
    Ok(ChatOpened {
        created,
        entries: log.entries,
        status: log.status,
    })
}

/// Queue a message (or a Pons event). A runner must then be started (see
/// [`needs_runner`]); `dispatch` does that.
///
/// Every message to a chat comes through here, whoever sends it and by
/// whichever path (CLI, MCP, ponsd's socket, `/v1/rpc`, `general_send`), so
/// the general chat's are checked here ([`general::check_message`]): to a
/// project no watch includes, only with the owner's yes to that message.
pub fn send(root: &Path, options: &ChatSendOptions) -> Result<ChatSent, String> {
    let text = options.text.trim();
    if text.is_empty() && options.attachments.is_empty() {
        return Err("the message is empty".into());
    }
    if options.event.is_some() && !options.attachments.is_empty() {
        return Err("Pons events can't have attachments".into());
    }
    let effort = check_effort(options.effort.as_deref())?;
    let loaded = attachments::load(&options.attachments)?;
    let from = options
        .from
        .clone()
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string());
    // Before anything is queued.
    let grant = general::check_message(root, &from, options)?;
    let ((id, queued), _) = update(root, |chat| {
        let sent = send_in(chat, options, &from, loaded)?;
        if let Some(effort) = &effort {
            chat.state.effort = Some(effort.clone()).filter(|e| !e.is_empty());
        }
        Ok(sent)
    })
    .inspect_err(|_| general::give_back(grant))?;
    Ok(ChatSent {
        id,
        queued,
        status: status(root),
    })
}

/// Queue a (checked) message while the chat's lock is held: its transcript
/// entry's `seq`, and whether it waits behind a running turn.
fn send_in(
    chat: &mut Chat,
    options: &ChatSendOptions,
    from: &str,
    loaded: Vec<attachments::Loaded>,
) -> Result<(u64, bool), String> {
    let text = options.text.trim();
    // The attachments go under the seq the message gets.
    let files = attachments::store(&chat.dir, chat.state.last_seq + 1, loaded)?;
    let (entry, source) = match &options.event {
        Some(source) => (
            ChatEntryKind::Event {
                text: text.to_owned(),
                source: source.clone(),
            },
            if source == crate::exit::EXIT_SOURCE {
                crate::exit::EXIT_SOURCE
            } else {
                "event"
            },
        ),
        None => (
            ChatEntryKind::User {
                text: text.to_owned(),
                from: from.to_owned(),
                attachments: files.clone(),
                via: options.via.clone(),
            },
            "user",
        ),
    };
    let id = chat.push(None, None, entry);
    // Queued only behind a running turn; otherwise it starts one (#144).
    let queued = chat.state.running.is_some();
    // A person's message sent while a live turn runs waits for the
    // turn's step to end (L103), so it can be unsent until then.
    let next_step = source == "user"
        && chat
            .state
            .running
            .as_ref()
            .is_some_and(|r| r.live.is_some());
    let context = join_context(chat.state.held_context.take(), shell::context_in(&chat.dir));
    chat.state.queue.push(QueuedMessage {
        id,
        text: text.to_owned(),
        from: from.to_owned(),
        source: source.to_owned(),
        at: now_ms(),
        sent: None,
        attachments: files,
        context,
        next_step,
    });
    if let Some(model) = &options.model {
        chat.state.model = Some(model.clone()).filter(|m| !m.is_empty());
    }
    Ok((id, queued))
}

fn join_context(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (a, b) => a.or(b),
    }
}

/// Take back a queued message (#183): it leaves the queue, so no turn ever
/// sees it, and a `message_unsent` entry tells clients to hide it. Only a
/// person's message (`source` `user`) that no turn has taken yet can be
/// unsent: not one the running turn took in, nor one already written to the
/// live process (it takes it in at its next step; that can't be taken back
/// without stopping the turn). Runs under the chat's lock, like the runner's
/// own taking of the queue, so the two can't both have it.
pub fn unsend(root: &Path, id: u64, by: Option<&str>) -> Result<ChatUnsent, String> {
    let by = by
        .map(str::to_owned)
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string());
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    let (message, _) = update(root, |chat| {
        let Some(i) = chat.state.queue.iter().position(|m| m.id == id) else {
            if chat
                .state
                .running
                .as_ref()
                .is_some_and(|r| r.messages.contains(&id))
            {
                return Err(format!(
                    "message {id} was already taken by the running turn; it can't be unsent (stop the turn, then send a corrected message)"
                ));
            }
            return Err(format!(
                "message {id} isn't queued: it was answered or unsent already, or there's no such message"
            ));
        };
        let m = &chat.state.queue[i];
        if m.source != "user" {
            return Err(format!(
                "message {id} is from Pons ({}), not a person's message; only those can be unsent",
                m.source
            ));
        }
        // A person may take back anyone's message; an agent only its own.
        if actor.kind != pons_core::ActorKind::Human && m.from != by {
            return Err(format!(
                "message {id} is from {}; {by} can only unsend its own messages",
                m.from
            ));
        }
        if m.sent.is_some() {
            return Err(format!(
                "message {id} was already taken by the running turn (it was handed to the chat, which reads it at its next step); it can't be unsent (stop the turn, then send a corrected message)"
            ));
        }
        let message = chat.state.queue.remove(i);
        // A click's answer taken back: its decision is open again (L116).
        decisions::reopen(&mut chat.state, &[id]);
        // `!` command output it carried goes with the next message instead.
        if let Some(context) = message.context.clone() {
            // Settle turns use their own prompt, so they cannot carry it.
            match chat
                .state
                .queue
                .iter_mut()
                .find(|m| m.sent.is_none() && m.source != END_SOURCE)
            {
                Some(next) => next.context = join_context(Some(context), next.context.take()),
                None => {
                    chat.state.held_context =
                        join_context(Some(context), chat.state.held_context.take())
                }
            }
        }
        chat.push(
            None,
            None,
            ChatEntryKind::MessageUnsent {
                id,
                by: Some(by.clone()),
            },
        );
        Ok(message)
    })?;
    Ok(ChatUnsent {
        id,
        message,
        status: status(root),
    })
}

/// Read back attachment `index` (0-based) of message `message` (its id, the
/// `seq` of its `user` entry) for another device (#199): a thumbnail of an
/// image, or with `full` the stored file. The message is looked up in the
/// current transcript, then in archived sessions (attachments stay in the
/// chat's `attachments/<id>/` across sessions); unsent messages keep their
/// files, so Edit can put them back. Read-only.
pub fn attachment(
    root: &Path,
    message: u64,
    index: usize,
    full: bool,
    max: Option<u32>,
) -> Result<attachments::AttachmentData, String> {
    let dir = chat_dir(root);
    let find = |d: &Path| {
        read_entries(d).into_iter().find_map(|e| match e.entry {
            ChatEntryKind::User { attachments, .. } if e.seq == message => Some(attachments),
            _ => None,
        })
    };
    let recorded = find(&dir).or_else(|| {
        let mut archives: Vec<PathBuf> = std::fs::read_dir(sessions_dir(&dir))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        archives.sort();
        archives.reverse();
        archives.iter().find_map(|a| find(a))
    });
    let Some(recorded) = recorded else {
        return Err(format!(
            "no message {message} with attachments in this chat"
        ));
    };
    if recorded.is_empty() {
        return Err(format!("message {message} has no attachments"));
    }
    attachments::read_back(&dir, message, index, &recorded, full, max)
}

/// An effort level, checked (`Some("")` clears the chat's own).
pub(crate) fn check_effort(effort: Option<&str>) -> Result<Option<String>, String> {
    match effort.map(str::trim) {
        None => Ok(None),
        Some("") => Ok(Some(String::new())),
        Some(e) => {
            let e = e.to_ascii_lowercase();
            if pons_core::agent_settings::EFFORTS.contains(&e.as_str()) {
                Ok(Some(e))
            } else {
                Err(format!(
                    "unknown effort {e:?}; use one of {}",
                    pons_core::agent_settings::EFFORTS.join(", ")
                ))
            }
        }
    }
}

/// Stop the running turn. If its processes can't be stopped that's an error,
/// and nothing changes: it's still running, with its approvals and the queue.
///
/// Stopping is to interrupt a live turn (its process is killed if
/// the turn hasn't ended within [`live::STOP_GRACE`]), or kill a per-turn
/// process's group. Its pending approvals are cancelled. Queued messages run
/// next unless `clear_queue` drops them. `background` also stops the live
/// process's background tasks (#163) by closing it (the next message resumes
/// the session).
pub fn stop(root: &Path, clear_queue: bool, background: bool) -> Result<ChatStatus, String> {
    stop_with(root, clear_queue, background, process::terminate)
}

/// [`stop`] with `end` ending a per-turn process.
fn stop_with(
    root: &Path,
    clear_queue: bool,
    background: bool,
    end: impl FnOnce(u32) -> std::io::Result<()>,
) -> Result<ChatStatus, String> {
    // Nothing is saved when this fails, cancelled approvals included.
    update(root, |chat| {
        let dir = chat.dir.clone();
        approvals::cancel_in(chat, None, "the turn was stopped");
        // Messages already written to the live process can't be taken back:
        // dropping them means closing the process.
        let drop_sent = clear_queue && chat.state.live.as_ref().is_some_and(|p| !p.sent.is_empty());
        let stop_tasks = background
            && chat
                .state
                .live
                .as_ref()
                .is_some_and(|p| !p.tasks.is_empty() && p.closing.is_none());
        if stop_tasks && let Some(p) = &mut chat.state.live {
            let what: Vec<String> = p.tasks.iter().map(|t| t.description.clone()).collect();
            live::close(&dir, p, live::STOP_TASKS)?;
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!("stopped the chat's background tasks: {}", what.join("; ")),
                },
            );
        }
        if let Some(turn) = &mut chat.state.running
            && !turn.stop_requested
            && turn.live.is_some()
        {
            turn.stop_requested = true;
            turn.stop_at = Some(now_ms());
            if let Some(p) = &mut chat.state.live
                && (drop_sent || stop_tasks || live::interrupt(&dir, p).is_err())
            {
                live::close(&dir, p, "stopped")?;
            }
        } else if drop_sent && let Some(p) = &mut chat.state.live {
            live::close(&dir, p, "its queued messages were dropped")?;
        }
        if let Some(p) = &mut chat.state.live
            && drop_sent
        {
            p.sent.clear();
        }
        if let Some(turn) = &mut chat.state.running
            && !turn.stop_requested
        {
            turn.stop_requested = true;
            let exit = turn_file(&dir, turn.turn, "exit");
            crate::stopping::stop("the chat's turn", turn.pid, &exit, end)?;
        }
        if clear_queue && !chat.state.queue.is_empty() {
            let n = chat.state.queue.len();
            let dropped: Vec<u64> = chat.state.queue.iter().map(|m| m.id).collect();
            chat.state.queue.clear();
            decisions::reopen(&mut chat.state, &dropped);
            // Keep taken-back messages out of decision marking's evidence,
            // including after the transcript is archived to a new session.
            for id in dropped {
                chat.push(None, None, ChatEntryKind::MessageUnsent { id, by: None });
            }
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "dropped {n} queued message{}",
                        if n == 1 { "" } else { "s" }
                    ),
                },
            );
        }
        Ok(())
    })?;
    Ok(status(root))
}

/// Start a new session without settling it: the old transcript and raw logs
/// are archived to `sessions/<n>/` (see [`sessions`]); queued messages go to
/// the new session, a pending `end` is dropped. Refused while a turn runs.
pub fn reset(root: &Path) -> Result<ChatStatus, String> {
    update(root, |chat| {
        if chat.state.running.is_some() {
            return Err("a turn is running; stop it first (`pons chat stop`)".into());
        }
        if let Some(id) = chat.state.ending.take() {
            chat.state.queue.retain(|m| m.id != id);
        }
        let archived = archive_session(chat, "reset", None)?;
        chat.state.resets += 1;
        chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: format!(
                    "started session {} (session {} is archived: `pons chat show {}`)",
                    chat.state.session_number(),
                    archived.id,
                    archived.id
                ),
            },
        );
        Ok(())
    })?;
    Ok(status(root))
}

/// Add a notice line to the transcript (e.g. how a queued exit ended).
/// Returns the entries written, for emitting.
pub(crate) fn notice(root: &Path, text: &str) -> Result<Vec<ChatEntry>, String> {
    let ((), entries) = update(root, |chat| {
        chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: text.to_owned(),
            },
        );
        Ok(())
    })?;
    Ok(entries)
}

/// How the turn answering a message went.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MessageTurn {
    /// Queued, or its turn is still running.
    Pending,
    Ended {
        /// Not stopped and no error.
        ok: bool,
        error: Option<String>,
        /// The assistant's final answer.
        result: Option<String>,
    },
}

/// Follow a sent message (by its id) to the end of the turn that took it
/// in (its `turn_start`, or a live turn's `turn_input`).
pub(crate) fn message_turn(root: &Path, id: u64) -> MessageTurn {
    let dir = chat_dir(root);
    let state = read_state(&dir, root);
    let pending = state.queue.iter().any(|m| m.id == id)
        || state
            .running
            .as_ref()
            .is_some_and(|r| r.messages.contains(&id));
    message_turn_in(id, pending, state.running.is_some(), &read_entries(&dir))
}

/// [`message_turn`] from what's known of a chat: whether the message is
/// still queued or in the running turn (`pending`), whether a turn runs,
/// and the transcript (at least everything after the message). Also for a
/// chat on another machine (L117), read through its `chat_log`.
pub(crate) fn message_turn_in(
    id: u64,
    pending: bool,
    running: bool,
    entries: &[ChatEntry],
) -> MessageTurn {
    if pending {
        return MessageTurn::Pending;
    }
    let turn = entries.iter().find_map(|e| match &e.entry {
        ChatEntryKind::TurnStart { messages, .. } | ChatEntryKind::TurnInput { messages }
            if messages.contains(&id) =>
        {
            e.turn
        }
        _ => None,
    });
    let Some(turn) = turn else {
        if running {
            return MessageTurn::Pending;
        }
        return MessageTurn::Ended {
            ok: false,
            error: Some("the chat dropped the message before answering it".into()),
            result: None,
        };
    };
    entries
        .iter()
        .rev()
        .find_map(|e| match &e.entry {
            ChatEntryKind::TurnEnd {
                stopped,
                error,
                result,
                ..
            } if e.turn == Some(turn) => Some(MessageTurn::Ended {
                ok: !stopped && error.is_none(),
                error: if *stopped {
                    Some("it was stopped".into())
                } else {
                    error.clone()
                },
                result: result.clone(),
            }),
            _ => None,
        })
        .unwrap_or(MessageTurn::Pending)
}

/// The settle turn's prompt.
pub(crate) fn settle_prompt(root: &Path, lanes: &[String]) -> String {
    if general::is_general(root) {
        return "[Pons] The person is ending the general chat session. Summarize the work in your \
workspace and across projects, decisions, and next steps. Name the repo for every lane or project \
you mention, and pass an explicit repo to any Pons tool. Leave handoff notes on unfinished lanes \
you created directly; do not settle other orchestrators' lanes. Don't start new work or agents. \
Watches and pending replies end with this session; mention any watching the person may want to \
restart. Running repo chats and agents continue. Review your open decisions (`pons_decisions`): \
withdraw any that no longer apply with `pons_decision_withdraw` and a reason; the rest carry over \
to the next session, so list them under Decisions. Answer with the session summary only, under \
40 lines; Pons stores it for the next session."
            .to_owned();
    }
    let owned = if lanes.is_empty() {
        "none recorded (check `pons_lanes` for lanes you created this session)".to_owned()
    } else {
        lanes.join(", ")
    };
    format!(
        "[Pons] The person is ending this chat session. Its transcript will be archived and the next session starts \
fresh, with only a briefing from Pons state and the summary you write now.\n\n\
Settle the lanes this session owns: {owned}.\n\
- Ready (reviewed, checks pass or none configured): land it (`pons_land` with test=true, or queue it).\n\
- No changes: remove it (`pons_lane_rm`).\n\
- Unfinished: leave it and write a `pons_note` handoff on it (what's done, what's next, gotchas).\n\
Don't start new work or agents; running agents keep going, so mention them.\n\n\
Review the open decisions (`pons_decisions`): withdraw any that no longer apply with `pons_decision_withdraw` \
and a reason. The rest carry over to the next session, which owns them; list them under Decisions.\n\n\
Then answer with the session summary only, in markdown, under these headings: Done, Landed, Still open \
(lane: state, next step), Decisions, Next action. Keep it under 40 lines; Pons stores it and gives it to the next session."
    )
}

/// End the session: queue a settle turn (after anything already queued);
/// when it finishes, the session is archived with its summary and the next
/// message starts a fresh one. A chat with nothing to settle (no session
/// started, nothing queued) is archived at once.
pub fn end(root: &Path) -> Result<ChatEnded, String> {
    let ((id, archived), _) = update(root, |chat| {
        if chat.state.ending.is_some() {
            return Err("the session is already ending".into());
        }
        let idle = chat.state.running.is_none() && chat.state.queue.is_empty();
        if idle && !chat.state.session_started {
            let archived = archive_session(chat, "end", None)?;
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "session {} ended with nothing to settle; started session {}",
                        archived.id,
                        chat.state.session_number()
                    ),
                },
            );
            return Ok((None, Some(archived)));
        }
        let id = chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: format!(
                    "ending session {}: settling its lanes and writing a summary",
                    chat.state.session_number()
                ),
            },
        );
        chat.state.queue.push(QueuedMessage {
            id,
            text: "End the session".into(),
            from: "pons".into(),
            source: END_SOURCE.into(),
            at: now_ms(),
            sent: None,
            attachments: Vec::new(),
            context: None,
            next_step: false,
        });
        chat.state.ending = Some(id);
        Ok((Some(id), None))
    })?;
    Ok(ChatEnded {
        id,
        archived,
        status: status(root),
    })
}

fn sessions_dir(dir: &Path) -> PathBuf {
    dir.join("sessions")
}

fn read_session(dir: &Path) -> Option<ChatSession> {
    std::fs::read_to_string(dir.join("session.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn current_session(state: &ChatState) -> ChatSession {
    ChatSession {
        id: state.session_number(),
        session_id: state.session_id.clone(),
        started_at: if state.session_started_at > 0 {
            state.session_started_at
        } else {
            state.created_at * 1000
        },
        ended_at: None,
        ended_by: None,
        turns: state.session_turns,
        cost_usd: state.session_cost_usd,
        lanes: state.session_lanes.clone(),
        summary: None,
        current: true,
    }
}

/// Make a file read-only (archived transcripts aren't edited).
fn read_only(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_readonly(true);
        let _ = std::fs::set_permissions(path, perms);
    }
}

/// Move the current session's transcript and raw logs to `sessions/<n>/`
/// with its `session.json` (and `summary.md`), then start session n+1.
/// Entries pushed so far in this update are written first, so they stay
/// with the archived session.
fn archive_session(
    chat: &mut Chat,
    ended_by: &str,
    summary: Option<String>,
) -> Result<ChatSession, String> {
    // First: if it can't be stopped, the session goes on.
    let discarded = live::discard(&chat.dir, &mut chat.state)?;
    chat.flush()?;
    let mut session = current_session(&chat.state);
    session.current = false;
    session.ended_at = Some(now_ms());
    session.ended_by = Some(ended_by.to_owned());
    session.summary = summary.filter(|s| !s.trim().is_empty());
    let archive = sessions_dir(&chat.dir).join(session.id.to_string());
    if archive.exists() {
        // A leftover from a crash mid-archive: keep it under another name.
        let _ = std::fs::rename(&archive, archive.with_extension(now_ms().to_string()));
    }
    std::fs::create_dir_all(&archive).map_err(|e| format!("creating archive: {e}"))?;
    for name in ["transcript.jsonl", "turns"] {
        let from = chat.dir.join(name);
        if from.exists() {
            std::fs::rename(&from, archive.join(name))
                .map_err(|e| format!("archiving {name}: {e}"))?;
        }
    }
    std::fs::create_dir_all(chat.dir.join("turns")).map_err(|e| e.to_string())?;
    if let Some(summary) = &session.summary {
        pons_platform::private::write(&archive.join("summary.md"), summary)
            .map_err(|e| format!("writing summary: {e}"))?;
        read_only(&archive.join("summary.md"));
    }
    pons_platform::private::write(
        &archive.join("session.json"),
        serde_json::to_string_pretty(&session).unwrap(),
    )
    .map_err(|e| format!("writing session.json: {e}"))?;
    for name in ["transcript.jsonl", "session.json"] {
        read_only(&archive.join(name));
    }
    if let Some(text) = discarded {
        chat.push(None, None, ChatEntryKind::Notice { text });
    }
    approvals::cancel_in(chat, None, "the session ended");
    let state = &mut chat.state;
    state.always_allow.clear();
    state.session = session.id + 1;
    state.session_started_at = now_ms();
    state.session_id = None;
    state.session_started = false;
    state.session_lanes.clear();
    state.session_turns = 0;
    state.session_cost_usd = 0.0;
    state.ending = None;
    state.context_tokens = 0;
    state.context_limit = None;
    state.context_noticed = false;
    // Replies belong to this session even when it has no watches (L112).
    state.awaiting.clear();
    if general::is_general(Path::new(&state.repo)) {
        // Reset carries people's queued messages forward, but the old
        // session's watch instructions must not start new event turns.
        state.queue.retain(|message| message.source != "event");
    }
    // The general chat's watches last a session (L112).
    if !state.watches.is_empty() {
        state.watches.clear();
        chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: "watches ended with the session".into(),
            },
        );
    }
    Ok(session)
}

/// Every session, oldest first: the archived ones and the current one.
pub fn sessions(root: &Path) -> Vec<ChatSession> {
    let dir = chat_dir(root);
    let mut out: Vec<ChatSession> = std::fs::read_dir(sessions_dir(&dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| read_session(&e.path()))
        .collect();
    out.sort_by_key(|s| s.id);
    out.push(current_session(&read_state(&dir, root)));
    out
}

/// One session with its transcript.
pub fn show(root: &Path, id: u64) -> Result<ChatSessionView, String> {
    let dir = chat_dir(root);
    let state = read_state(&dir, root);
    if id == state.session_number() {
        return Ok(ChatSessionView {
            session: current_session(&state),
            entries: read_entries(&dir),
        });
    }
    let archive = sessions_dir(&dir).join(id.to_string());
    let session = read_session(&archive).ok_or_else(|| format!("no chat session {id}"))?;
    Ok(ChatSessionView {
        session,
        entries: read_entries(&archive),
    })
}

/// Delete an archived session (its transcript, logs and summary). The
/// current session can't be deleted; end or reset it first.
pub fn delete(root: &Path, id: u64) -> Result<ChatSession, String> {
    let (session, _) = update(root, |chat| {
        if id == chat.state.session_number() {
            return Err(format!(
                "session {id} is the current one; end it first (`pons chat end`)"
            ));
        }
        let archive = sessions_dir(&chat.dir).join(id.to_string());
        let session = read_session(&archive).ok_or_else(|| format!("no chat session {id}"))?;
        std::fs::remove_dir_all(&archive).map_err(|e| format!("deleting session {id}: {e}"))?;
        Ok(session)
    })?;
    Ok(session)
}

/// The newest archived session with a summary.
pub fn latest_summary(root: &Path) -> Option<ChatSession> {
    sessions(root)
        .into_iter()
        .rev()
        .find(|s| !s.current && s.summary.is_some())
}

pub(crate) fn read_entries(dir: &Path) -> Vec<ChatEntry> {
    let Ok(text) = std::fs::read_to_string(dir.join("transcript.jsonl")) else {
        return Vec::new();
    };
    // A line still being written has no newline yet; skip it.
    let complete = match text.rfind('\n') {
        Some(i) => &text[..=i],
        None => "",
    };
    complete
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Entries after `since` that were archived with ended sessions (newest
/// sessions first, stopping at one that has none), oldest first. A cursor
/// taken before a session ended still sees the end of that session (its
/// settle turn's `turn_end`), not just the new transcript.
fn archived_since(dir: &Path, since: u64) -> Vec<ChatEntry> {
    let mut ids: Vec<u64> = std::fs::read_dir(sessions_dir(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    let mut out = Vec::new();
    for id in ids {
        let mut entries = read_entries(&sessions_dir(dir).join(id.to_string()));
        entries.retain(|e| e.seq > since);
        if entries.is_empty() {
            break;
        }
        entries.append(&mut out);
        out = entries;
    }
    out
}

/// Transcript entries after `since` (a `seq`), or the last `limit` entries
/// of the current session. With `since`, entries of sessions that ended
/// after it come first. With `wait`, waits up to that long for an entry
/// after `since` to arrive, or for the decisions' revision to differ from
/// `decisions_rev` (the one the client shows; without it, from the one
/// when the wait began).
pub fn log(
    root: &Path,
    since: Option<u64>,
    limit: Option<usize>,
    wait: Option<Duration>,
    decisions_rev: Option<u64>,
) -> ChatLog {
    let dir = chat_dir(root);
    let deadline = wait.map(|w| std::time::Instant::now() + w);
    let target = shell::Target::Main(root.to_owned());
    // A change to the decisions adds no entry (a dismissal, a withdrawal)
    // but the chat's card must show it at once, like the Decisions page and
    // the phone (decision-sync). The client says which revision it shows,
    // so a change between two of its polls returns the next one at once.
    let mut decisions_then = decisions_rev;
    loop {
        shell::try_catch_up(&target);
        let mut entries = read_entries(&dir);
        if let Some(since) = since {
            entries.retain(|e| e.seq > since);
            if entries.first().is_none_or(|e| e.seq > since + 1) {
                let mut archived = archived_since(&dir, since);
                archived.append(&mut entries);
                entries = archived;
            }
        }
        let limit = limit.unwrap_or(if since.is_some() { usize::MAX } else { 200 });
        if entries.len() > limit {
            entries.drain(..entries.len() - limit);
        }
        let waiting = deadline.is_some_and(|d| std::time::Instant::now() < d);
        let decisions_now = waiting.then(|| read_state(&dir, root).decisions_rev);
        let decided = match (decisions_then, decisions_now) {
            (Some(then), Some(now)) => then != now,
            _ => false,
        };
        if !entries.is_empty() || !waiting || decided {
            return ChatLog {
                entries,
                status: status(root),
            };
        }
        if decisions_then.is_none() {
            decisions_then = decisions_now;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn runner_lock(dir: &Path) -> Result<File, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("runner.lock"))
        .map_err(|e| format!("opening runner lock: {e}"))
}

/// Whether the chat has work (queued messages, or a turn whose runner went
/// away) and no runner is working on it.
pub fn needs_runner(root: &Path) -> bool {
    let dir = chat_dir(root);
    if !dir.join("chat.json").exists() {
        return false;
    }
    let state = read_state(&dir, root);
    if state.queue.is_empty() && state.running.is_none() && state.live.is_none() {
        return false;
    }
    let Ok(lock) = runner_lock(&dir) else {
        return false;
    };
    lock.try_lock().is_ok()
}

/// Work through the queue, one turn at a time, until it's empty. Returns at
/// once if another runner holds the chat. `emit` gets each transcript entry
/// (`{"type":"chat","event":"entry",...}`) and status changes
/// (`{"type":"chat","event":"status",...}`) as they happen. Blocking.
pub fn drain(root: &Path, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = chat_dir(root);
    loop {
        let lock = runner_lock(&dir)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("locking runner: {e}")),
        }
        // A per-turn process left behind by a runner that went away.
        if let Some(turn) = read_state(&dir, root).running
            && turn.live.is_none()
        {
            follow(root, turn, emit)?;
        }
        let state = read_state(&dir, root);
        if live::enabled(&state) || state.live.is_some() {
            live::run(root, emit)?;
        }
        if !live::enabled(&read_state(&dir, root)) {
            loop {
                let briefing = next_turn_briefing(root);
                let Some(turn) = start_turn(root, briefing, emit)? else {
                    break;
                };
                follow(root, turn, emit)?;
            }
        }
        drop(lock);
        // Something queued while the lock was being released goes round again
        // (the sender's own attempt to start a runner saw the lock held).
        let state = read_state(&dir, root);
        if state.queue.is_empty() && state.running.is_none() && state.live.is_none() {
            return Ok(());
        }
    }
}

pub(crate) fn emit_entries(root: &Path, entries: &[ChatEntry], emit: &dyn Fn(Value)) {
    for entry in entries {
        emit(json!({
            "type": "chat",
            "event": "entry",
            "repo": root_string(root),
            "entry": entry,
        }));
    }
}

pub(crate) fn emit_status(root: &Path, emit: &dyn Fn(Value)) {
    emit(json!({
        "type": "chat",
        "event": "status",
        "repo": root_string(root),
        "status": status(root),
    }));
}

/// The prompt for a turn answering `messages` (attachments referenced by
/// path).
pub(crate) fn turn_prompt(messages: &[QueuedMessage]) -> String {
    turn_prompt_with(messages, false)
}

/// The prompt for a turn answering `messages`; with `inline_images`, image
/// attachments are left out of the text (they go as content blocks).
pub(crate) fn turn_prompt_with(messages: &[QueuedMessage], inline_images: bool) -> String {
    let render = |m: &QueuedMessage| {
        let text = match m.source.as_str() {
            "event" => format!("[Pons event] {}", m.text),
            crate::exit::EXIT_SOURCE => format!("[Pons exit] {}", m.text),
            _ => attachments::with_note(&m.text, &m.attachments, inline_images),
        };
        match &m.context {
            Some(context) => format!("{context}\n\n{text}"),
            None => text,
        }
    };
    if messages.len() == 1 {
        return render(&messages[0]);
    }
    let mut text = format!(
        "{} messages arrived while you were busy; answer them together:",
        messages.len()
    );
    for (i, m) in messages.iter().enumerate() {
        text.push_str(&format!("\n\n{}. {}", i + 1, render(m)));
    }
    text
}

pub(crate) fn new_session_id() -> String {
    let mut b = [0u8; 16];
    if pons_platform::random(&mut b).is_err() {
        use std::hash::{Hash, Hasher};
        for (i, chunk) in b.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (now_ms(), std::process::id(), i).hash(&mut h);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The briefing for the next turn, if it starts a fresh session (and isn't
/// a settle turn). Built outside the chat's lock: it asks the repo (through
/// `ponsd` when it's running) for lanes, agents, the queue and issues.
pub(crate) fn next_turn_briefing(root: &Path) -> Option<String> {
    let state = read_state(&chat_dir(root), root);
    let fresh = state.running.is_none() && !state.session_started;
    let first = state.queue.first()?;
    if !fresh || first.source == END_SOURCE {
        return None;
    }
    if general::is_general(root) {
        return Some(general::briefing(root).text);
    }
    if !root.join(".pons").is_dir() {
        return None;
    }
    let repo = root.to_owned();
    let fetched = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(crate::dispatch(&repo, crate::Request::ChatBriefing))
    })
    .join()
    .unwrap_or_else(|_| Err("the briefing thread panicked".into()));
    Some(
        match fetched
            .and_then(|v| serde_json::from_value::<ChatBriefing>(v).map_err(|e| e.to_string()))
        {
            Ok(b) => b.text,
            Err(e) => format!(
                "# Briefing\n\nPons couldn't build the briefing ({e}). Start with `pons_status`, `pons_lanes` and `pons_agents`."
            ),
        },
    )
}

/// The messages the next turn answers: everything queued, except that a
/// settle turn (`end`) runs on its own, after the messages queued before it.
fn take_turn_messages(queue: &mut Vec<QueuedMessage>) -> Vec<QueuedMessage> {
    match queue.iter().position(|m| m.source == END_SOURCE) {
        Some(0) => vec![queue.remove(0)],
        Some(i) => queue.drain(..i).collect(),
        None => std::mem::take(queue),
    }
}

/// Take what's queued (see [`take_turn_messages`]) and start a turn for it.
/// `briefing` prefixes the prompt of a fresh session's first turn. `None`
/// when the queue is empty.
fn start_turn(
    root: &Path,
    briefing: Option<String>,
    emit: &dyn Fn(Value),
) -> Result<Option<RunningTurn>, String> {
    let (turn, entries) = update(root, |chat| {
        if chat.state.running.is_some() || chat.state.queue.is_empty() {
            return Ok(None);
        }
        let messages = take_turn_messages(&mut chat.state.queue);
        chat.state.turns += 1;
        let n = chat.state.turns;
        let resumed = chat.state.session_started && chat.state.session_id.is_some();
        let session_id = match (&chat.state.session_id, resumed) {
            (Some(id), true) => id.clone(),
            _ => new_session_id(),
        };
        chat.state.session_id = Some(session_id.clone());
        let settling = messages.iter().any(|m| m.source == END_SOURCE);
        let mut prompt = if settling {
            settle_prompt(root, &chat.state.session_lanes)
        } else {
            turn_prompt(&messages)
        };
        let briefed = briefing.is_some() && !resumed && !settling;
        if let (Some(briefing), true) = (&briefing, briefed) {
            let _ = pons_platform::private::write(&turn_file(&chat.dir, n, "briefing"), briefing);
            prompt = format!(
                "{briefing}\n\n---\n\nThe person's message (this is the first turn of a fresh session):\n\n{prompt}"
            );
        }
        let model = chat.state.model.clone();
        let mut turn = RunningTurn {
            turn: n,
            pid: 0,
            started_at: now_ms(),
            messages: messages.iter().map(|m| m.id).collect(),
            session_id: session_id.clone(),
            resumed,
            model: model.clone(),
            effort: chat.state.effort.clone(),
            stop_requested: false,
            spawn_error: None,
            task: agents::clip(&prompt, 120),
            live: None,
            first_line: 0,
            stop_at: None,
            sandboxed: false,
        };
        let mode = effective_approval_mode(&chat.state);
        match spawn_turn(root, &chat.dir, &turn, &prompt, mode) {
            Ok((pid, sandboxed)) => {
                turn.pid = pid;
                turn.sandboxed = sandboxed;
            }
            Err(e) => {
                let _ = std::fs::write(turn_file(&chat.dir, n, "exit"), "127\n");
                turn.spawn_error = Some(e);
            }
        }
        if briefed {
            chat.push(
                Some(n),
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "session {} starts with a briefing from Pons state (not the old transcript)",
                        chat.state.session_number()
                    ),
                },
            );
        }
        chat.push(
            Some(n),
            None,
            ChatEntryKind::TurnStart {
                messages: turn.messages.clone(),
                session_id,
                resumed,
                model,
            },
        );
        chat.state.running = Some(turn.clone());
        Ok(Some(turn))
    })?;
    emit_entries(root, &entries, emit);
    if turn.is_some() {
        emit_status(root, emit);
    }
    Ok(turn)
}

/// Find the `pons` binary for the chat's MCP server and the local runner:
/// `$PONS_BIN`, this process if it is `pons`, `pons` next to it (`ponsd`,
/// the app), else `pons` on PATH.
pub fn pons_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("PONS_BIN") {
        return PathBuf::from(bin);
    }
    if let Ok(exe) = std::env::current_exe() {
        if exe.file_stem().is_some_and(|s| s == "pons") {
            return exe;
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(pons_platform::exe_name("pons"));
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("pons")
}

/// The repo's lanes directory (created, so Claude Code can be given it).
/// The general chat (L112) has none: its workspace stands in.
pub(crate) fn lanes_dir(root: &Path) -> PathBuf {
    if general::is_general(root) {
        return root.to_owned();
    }
    let config = pons_core::config::RepoConfig::load(&root.join(".pons").join("config.toml")).ok();
    let dir = match config.as_ref().and_then(|c| c.lanes_dir.clone()) {
        Some(dir) => root.join(dir),
        None => {
            let home = pons_platform::home_dir().unwrap_or_else(|| PathBuf::from("."));
            let id = config.map(|c| c.repo_id).unwrap_or_default();
            home.join(".pons").join("lanes").join(id)
        }
    };
    let _ = std::fs::create_dir_all(&dir);
    pons_platform::paths::canonicalize(&dir).unwrap_or(dir)
}

pub(crate) fn chat_actor(root: &Path, model: Option<&str>) -> String {
    let name = if general::is_general(root) {
        general::GENERAL_AGENT
    } else {
        CHAT_AGENT
    };
    match model {
        Some(m) => format!("agent:{name}@{m}"),
        None => format!("agent:{name}"),
    }
}

pub(crate) fn chat_thread(root: &Path) -> String {
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    format!("pons:chat/{name}")
}

/// A Claude Code permission rule path for an absolute directory (`//abs`).
fn rule_path(dir: &Path) -> Result<String, String> {
    Ok(format!("{}/**", pons_platform::paths::claude_rule(dir)?))
}

/// Claude Code settings for a turn, mirroring the default approval policy
/// ([`approvals::decide`]): Pons read and lane tools, reading anywhere and
/// editing inside the lanes directory are allowed; edits to the main
/// checkout and the chat's self-tools are denied outright (so allow rules in
/// the user's own settings can't re-enable them); everything else (Bash,
/// web, other Pons tools) goes to the permission prompt tool, which asks a
/// person. In Auto mode Claude Code's classifier decides those first and
/// asks only about risky ones; in Full access nothing asks, but the deny
/// rules still hold (#144).
///
/// An error where Claude Code isn't known to obey the rules for paths
/// (Windows): the turn must not run without them.
pub(crate) fn claude_settings(
    root: &Path,
    lanes: &Path,
    mode: ApprovalMode,
) -> Result<Value, String> {
    let mut allow: Vec<String> = ["Read", "Glob", "Grep", "LS", "TodoWrite"]
        .map(str::to_owned)
        .to_vec();
    for tool in approvals::PONS_READ_TOOLS {
        allow.push(format!("mcp__pons__{tool}"));
    }
    for tool in approvals::PONS_LANE_TOOLS {
        // Without a lane these act on the main checkout: ask.
        if !matches!(*tool, "pons_sync" | "pons_snapshot") {
            allow.push(format!("mcp__pons__{tool}"));
        }
    }
    for tool in approvals::DECISION_TOOLS {
        allow.push(format!("mcp__pons__{tool}"));
    }
    // The general chat (L112) edits in its workspace and any registered
    // repo's lanes, never a registered main checkout.
    let in_general = general::is_general(root);
    let edit_dirs = if in_general {
        general::edit_dirs(root)
    } else {
        vec![lanes.to_owned()]
    };
    for dir in &edit_dirs {
        let path = rule_path(dir)?;
        for tool in approvals::EDIT_TOOLS {
            allow.push(format!("{tool}({path})"));
        }
    }
    let mut deny: Vec<String> = approvals::CHAT_SELF_TOOLS
        .iter()
        .chain(approvals::OWNER_ONLY)
        .chain(approvals::PROMPT_TOOLS)
        .map(|t| format!("mcp__pons__{t}"))
        .collect();
    // The general chat's tools (L112): only it uses them. Its messages to
    // repo chats always reach the prompt tool, which allows watched repos
    // and asks the owner about the rest, whatever the mode.
    let mut ask = vec![approvals::QUESTION_TOOL.to_owned()];
    for tool in approvals::GENERAL_TOOLS {
        let rule = format!("mcp__pons__{tool}");
        if !in_general {
            deny.push(rule);
        } else if approvals::ASK_IN_EVERY_MODE.contains(tool) {
            ask.push(rule);
        } else {
            allow.push(rule);
        }
    }
    let checkouts = if in_general {
        general::main_checkouts()
    } else if !lanes.starts_with(root) {
        vec![root.to_owned()]
    } else {
        Vec::new()
    };
    for checkout in &checkouts {
        let path = rule_path(checkout)?;
        for tool in approvals::EDIT_TOOLS {
            deny.push(format!("{tool}({path})"));
        }
    }
    // Pons's own state (the approval mode, chats' approvals, permissions)
    // is never the chat's to edit, in any mode.
    deny.extend(approvals::pons_state_denies()?);
    Ok(json!({
        "permissions": {
            "defaultMode": mode.claude_permission_mode(),
            "allow": allow,
            "deny": deny,
            // AskUserQuestion always reaches the prompt tool, so the owner
            // answers it in the chat whatever the mode (#157).
            "ask": ask,
            "additionalDirectories": edit_dirs,
        },
        // Long Bash commands go to the background, so the chat keeps taking
        // messages while they run (#247).
        "hooks": bash_hook::settings(),
    }))
}

/// Who the chat's runs are: its actor, thread and repo.
fn chat_identity(root: &Path, model: Option<&str>) -> [(&'static str, String); 3] {
    [
        ("PONS_ACTOR", chat_actor(root, model)),
        ("PONS_THREAD", chat_thread(root)),
        ("PONS_CHAT", root_string(root)),
    ]
}

/// The MCP config that runs this machine's `pons mcp` for the repo.
pub(crate) fn mcp_config(root: &Path, model: Option<&str>) -> Value {
    approvals::pons_mcp_config(&chat_identity(root, model))
}

/// The sandbox for the chat's process, if agents run in one here: its
/// lanes (the general chat's: its workspace and every repo's lanes) are
/// what it can change. An error means it mustn't start.
pub(crate) fn chat_sandbox(
    root: &Path,
    model: Option<&str>,
) -> Result<Option<crate::sandbox::Sandboxed>, String> {
    crate::sandbox::for_agent(
        crate::sandbox::Work::Chat(root),
        &chat_identity(root, model),
    )
}

/// The `claude` arguments for a turn (the prompt goes on stdin). In
/// `sandboxed`, its Pons tools use that run's own connection.
pub(crate) fn claude_args(
    root: &Path,
    turn: &RunningTurn,
    mode: ApprovalMode,
    sandboxed: Option<&crate::sandbox::Sandboxed>,
) -> Result<Vec<String>, String> {
    let lanes = lanes_dir(root);
    let mut prompt = if general::is_general(root) {
        general::prompt(root)
    } else {
        PROMPT
            .replace("{{repo}}", &root_string(root))
            .replace("{{lanes_dir}}", &lanes.to_string_lossy())
            .replace(
                "{{repo_name}}",
                &root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
    };
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        mode.claude_permission_mode(),
        "--permission-prompt-tool",
        approvals::PROMPT_TOOL,
    ]
    .map(str::to_owned)
    .to_vec();
    if turn.live.is_some() {
        args.extend(["--input-format", "stream-json", "--replay-user-messages"].map(str::to_owned));
    }
    args.push("--settings".into());
    args.push(claude_settings(root, &lanes, mode)?.to_string());
    if sandboxed.is_some() {
        prompt.push_str("\n\n");
        prompt.push_str(crate::sandbox::CHAT_NOTE);
    }
    args.push("--append-system-prompt".into());
    args.push(prompt);
    // The chat's own model and effort win (#104); otherwise the orchestrator
    // defaults from the agent settings (#90).
    let (default_model, default_effort) = crate::agent_options::orchestrator_default(root);
    if let Some(model) = turn.model.clone().or(default_model) {
        args.push("--model".into());
        args.push(model);
    }
    if let Some(effort) = turn.effort.clone().or(default_effort) {
        args.push("--effort".into());
        args.push(effort);
    }
    args.push(if turn.resumed {
        "--resume".into()
    } else {
        "--session-id".into()
    });
    args.push(turn.session_id.clone());
    // Variadic, so it goes last: nothing after it can be taken for a config.
    args.push("--strict-mcp-config".into());
    args.push("--mcp-config".into());
    args.push(match sandboxed {
        Some(sandboxed) => sandboxed.mcp_config().to_string(),
        None => mcp_config(root, turn.model.as_deref()).to_string(),
    });
    Ok(args)
}

/// `$PONS_CLAUDE`, else `claude`.
pub(crate) fn claude_program() -> std::ffi::OsString {
    std::env::var_os("PONS_CLAUDE").unwrap_or_else(|| "claude".into())
}

/// Start `claude` (or `$PONS_CLAUDE`) for a turn in the background, writing
/// to the turn's log.
/// Returns the wrapper's pid (its own process group), and whether it's in
/// the sandbox.
fn spawn_turn(
    root: &Path,
    dir: &Path,
    turn: &RunningTurn,
    prompt: &str,
    mode: ApprovalMode,
) -> Result<(u32, bool), String> {
    let n = turn.turn;
    let log = turn_file(dir, n, "log");
    let exit = turn_file(dir, n, "exit");
    let prompt_file = turn_file(dir, n, "prompt");
    let _ = std::fs::remove_file(&exit);
    let sandboxed = chat_sandbox(root, turn.model.as_deref())?;
    // First: where Claude's rules don't work, it's refused.
    let mut run: Vec<std::ffi::OsString> = vec![claude_program()];
    run.extend(
        claude_args(root, turn, mode, sandboxed.as_ref())?
            .into_iter()
            .map(Into::into),
    );
    let run = match &sandboxed {
        Some(sandboxed) => sandboxed.argv(&run)?,
        None => run,
    };
    pons_platform::private::write(&prompt_file, prompt)
        .map_err(|e| format!("writing prompt: {e}"))?;
    let out =
        pons_platform::private::create(&log).map_err(|e| format!("creating turn log: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut command = Background {
        run: Run::Program(&run[0], &run[1..]),
        exit: &exit,
        exit_var: "PONS_AGENT_EXIT",
        stdin: Some(("PONS_CHAT_PROMPT", &prompt_file)),
    }
    .command(&pons_bin())?;
    command
        .current_dir(root)
        .env("PONS_ACTOR", chat_actor(root, turn.model.as_deref()))
        .env("PONS_THREAD", chat_thread(root))
        .env("PONS_CHAT", root)
        // Started from inside a Claude Code session (the CLI run by an
        // agent), claude would otherwise think it's nested.
        .env_remove("CLAUDECODE")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    pons_platform::run_env::clear(&mut command);
    approvals::claude_env(&mut command);
    bash_hook::env(&mut command);
    agents::guard_api_billing(&mut command);
    crate::agent_guard::check_command(&command, &claude_program())?;
    let child = process::spawn_detached(&mut command)
        .map_err(|e| format!("could not start claude: {e}"))?;
    Ok((child.id(), sandboxed.is_some()))
}

/// Follow a turn's raw log into the transcript until the process exits, then
/// record how it ended. Resumes where an earlier runner left off.
fn follow(root: &Path, turn: RunningTurn, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = chat_dir(root);
    let n = turn.turn;
    let log_path = turn_file(&dir, n, "log");
    let exit_path = turn_file(&dir, n, "exit");
    // Lines an earlier runner already put in the transcript.
    let done: Option<u64> = read_entries(&dir)
        .iter()
        .filter(|e| e.turn == Some(n))
        .filter_map(|e| e.line)
        .max();
    let mut parser = StreamParser::default();
    let mut offset = 0u64;
    let mut line_no = 0u64;
    let mut pending: Vec<u8> = Vec::new();
    loop {
        // Look before reading, so the last read sees everything written
        // before the exit.
        let finished = exit_path.exists() || turn.pid == 0 || !pid_alive(turn.pid);
        let mut chunk = Vec::new();
        if let Ok(mut file) = File::open(&log_path)
            && file.seek(SeekFrom::Start(offset)).is_ok()
        {
            let _ = file.read_to_end(&mut chunk);
        }
        offset += chunk.len() as u64;
        pending.extend_from_slice(&chunk);
        let mut lines: Vec<String> = Vec::new();
        while let Some(i) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            lines.push(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned());
        }
        if finished && !pending.is_empty() {
            lines.push(String::from_utf8_lossy(&std::mem::take(&mut pending)).into_owned());
        }
        let mut batch: Vec<(u64, ChatEntryKind)> = Vec::new();
        for line in lines {
            let kinds = parser.line(&line);
            if done.is_none_or(|d| line_no > d) {
                batch.extend(kinds.into_iter().map(|k| (line_no, k)));
            }
            line_no += 1;
        }
        if !batch.is_empty() {
            let (_, entries) = update(root, |chat| {
                for (line, kind) in batch {
                    chat.push(Some(n), Some(line), kind);
                }
                Ok(())
            })?;
            emit_entries(root, &entries, emit);
        }
        if finished {
            break;
        }
        std::thread::sleep(POLL);
    }
    finish(root, &turn, &parser, emit)
}

/// Record a finished per-turn process's turn.
fn finish(
    root: &Path,
    turn: &RunningTurn,
    parser: &StreamParser,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let dir = chat_dir(root);
    let n = turn.turn;
    let raw = std::fs::read(turn_file(&dir, n, "log")).unwrap_or_default();
    let raw = String::from_utf8_lossy(&raw);
    let exit_code: Option<i32> = std::fs::read_to_string(turn_file(&dir, n, "exit"))
        .ok()
        .and_then(|c| c.trim().parse().ok());
    let (_, entries) = update(root, |chat| {
        finish_in(chat, turn, parser, &raw, exit_code, None, None)
    })?;
    emit_entries(root, &entries, emit);
    emit_status(root, emit);
    Ok(())
}

/// Record a finished turn (under the chat's lock): its end entry, cost
/// record and the session. `raw` is the turn's stream-json; `error` says
/// why it failed when the output doesn't; `cost_base` is a live process's
/// cumulative cost before this turn (its `total_cost_usd` counts every turn
/// the process ran).
pub(crate) fn finish_in(
    chat: &mut Chat,
    turn: &RunningTurn,
    parser: &StreamParser,
    raw: &str,
    exit_code: Option<i32>,
    error: Option<String>,
    cost_base: Option<f64>,
) -> Result<(), String> {
    let n = turn.turn;
    let mut parsed = parse_usage(raw);
    if let (Some(base), Some(cost)) = (cost_base, parsed.usage.cost_usd) {
        parsed.usage.cost_usd = Some((cost - base).max(0.0));
    }
    let ended = now_ms();
    let duration_ms = (ended - turn.started_at).max(0) as u64;
    let model = parser
        .model
        .clone()
        .or(parsed.model.clone())
        .or(turn.model.clone());
    let error_hint = error;
    {
        let stopped = chat
            .state
            .running
            .as_ref()
            .is_some_and(|r| r.turn == n && r.stop_requested);
        let error = if stopped {
            None
        } else if let Some(e) = &turn.spawn_error {
            Some(e.clone())
        } else if parsed.is_error && parsed.answer.is_some() {
            parsed.answer.clone()
        } else if let Some(e) = &error_hint {
            Some(e.clone())
        } else if parsed.is_error {
            Some(
                parsed
                    .answer
                    .clone()
                    .unwrap_or_else(|| "Claude Code reported an error".into()),
            )
        } else if exit_code != Some(0) {
            let stderr: Vec<&str> = raw
                .lines()
                .filter(|l| serde_json::from_str::<Value>(l.trim()).is_err())
                .filter(|l| !l.trim().is_empty())
                .collect();
            let tail = stderr[stderr.len().saturating_sub(5)..].join("\n");
            Some(match (exit_code, tail.is_empty()) {
                (Some(c), true) => format!("claude exited with code {c}"),
                (None, true) => "the turn's process went away".to_owned(),
                (_, false) => tail,
            })
        } else {
            None
        };
        if parser.session_id.is_some() {
            chat.state.session_started = true;
            if let Some(id) = &parser.session_id {
                chat.state.session_id = Some(id.clone());
            }
        }
        chat.state.cost_usd += parsed.usage.cost_usd.unwrap_or(0.0);
        chat.state.total_tokens += parsed.usage.total_tokens().unwrap_or(0);
        chat.state.session_cost_usd += parsed.usage.cost_usd.unwrap_or(0.0);
        chat.state.session_turns += 1;
        for lane in &parser.created_lanes {
            if !chat.state.session_lanes.contains(lane) {
                chat.state.session_lanes.push(lane.clone());
            }
        }
        if let Some(tokens) = parser.context_tokens {
            chat.state.context_tokens = tokens;
        }
        if let Some(window) = parser.context_window {
            chat.state.context_limit = Some(window);
        }
        chat.state.running = None;
        // Messages waiting for the turn's next step go as the next turn.
        for m in &mut chat.state.queue {
            m.next_step = false;
        }
        let record = AgentRunRecord {
            id: format!(
                "chat-{}-{n}",
                chat.dir
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            lane: CHAT_LANE.to_owned(),
            change_id: String::new(),
            agent: CHAT_AGENT.to_owned(),
            model: model.clone(),
            kind: "chat".to_owned(),
            task: turn.task.clone(),
            started_at: turn.started_at / 1000,
            ended_at: Some(ended / 1000),
            duration_ms: Some(duration_ms),
            exit_code,
            usage: parsed.usage.clone(),
        };
        let mut file = pons_platform::private::append(&chat.dir.join("turns.jsonl"))
            .map_err(|e| format!("opening turns.jsonl: {e}"))?;
        writeln!(file, "{}", serde_json::to_string(&record).unwrap())
            .map_err(|e| format!("writing turns.jsonl: {e}"))?;
        let failed = error.is_some();
        approvals::cancel_in(chat, None, "the turn ended");
        chat.push(
            Some(n),
            None,
            ChatEntryKind::TurnEnd {
                exit_code,
                stopped,
                error,
                duration_ms,
                usage: parsed.usage.clone(),
                model: model.clone(),
                result: parsed.answer.clone(),
            },
        );
        let settled = chat
            .state
            .ending
            .is_some_and(|id| turn.messages.contains(&id));
        if settled && (stopped || failed) {
            chat.state.ending = None;
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "the session wasn't ended ({}); it continues. Try `pons chat end` again, or `pons chat reset` to start fresh without settling",
                        if stopped { "the settle turn was stopped" } else { "the settle turn failed" }
                    ),
                },
            );
        } else if settled {
            let archived = archive_session(chat, "end", parsed.answer.clone())?;
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "session {} ended and archived (`pons chat show {}`); the next message starts session {} with a briefing",
                        archived.id,
                        archived.id,
                        chat.state.session_number()
                    ),
                },
            );
        } else if !chat.state.context_noticed && chat.state.ending.is_none() {
            let limit = context_limit(&chat.state);
            let used = chat.state.context_tokens;
            if limit > 0 && used * 100 >= limit * CONTEXT_NOTICE_PERCENT {
                chat.state.context_noticed = true;
                chat.push(
                    None,
                    None,
                    ChatEntryKind::Notice {
                        text: format!(
                            "this session's context is {}% full ({} of {} tokens). End the session to settle its lanes, \
write a handoff summary and start fresh with a briefing: `pons chat end`",
                            used * 100 / limit,
                            pons_core::runs::human_count(used),
                            pons_core::runs::human_count(limit)
                        ),
                    },
                );
            }
        }
    }
    Ok(())
}

/// Store finished turns' cost in the repo's metadata, as agent `main-chat`
/// (so `pons cost` counts them). Best effort.
pub(crate) fn sync_runs(repo: &pons_engine::PonsRepo) {
    let root = repo.root();
    if !chat_dir(root).join("turns.jsonl").exists() {
        return;
    }
    let _ = update(root, |chat| {
        let text = std::fs::read_to_string(chat.dir.join("turns.jsonl")).unwrap_or_default();
        let records: Vec<&str> = text.lines().collect();
        while chat.state.recorded_turns < records.len() {
            let line = records[chat.state.recorded_turns];
            if let Ok(record) = serde_json::from_str::<AgentRunRecord>(line)
                && repo.record_run(&record).is_err()
            {
                break;
            }
            chat.state.recorded_turns += 1;
        }
        Ok(())
    });
}

/// Turns Claude Code's stream-json into transcript entries, line by line.
#[derive(Debug, Default)]
pub(crate) struct StreamParser {
    /// tool_use id -> tool name, to name results.
    tools: HashMap<String, String>,
    /// From the `system`/`init` event: the session actually used.
    pub session_id: Option<String>,
    pub model: Option<String>,
    /// tool_use id -> lane, for `pons_lane_new` / `pons_agent_start` calls
    /// waiting for their result.
    lane_calls: HashMap<String, String>,
    /// Lanes created by this turn's successful `pons_lane_new` and
    /// `pons_agent_start` calls.
    pub created_lanes: Vec<String>,
    /// Input + cache tokens of the latest assistant message: the context size.
    pub context_tokens: Option<u64>,
    /// The model's context window, from the result's `modelUsage`.
    pub context_window: Option<u64>,
    /// tool_use id -> shell command, for Bash calls.
    commands: HashMap<String, String>,
    /// Background tasks by Claude Code's task id (#247): those that went to
    /// the background get a `TaskEnd` entry when they end.
    tasks: HashMap<String, StreamTask>,
}

/// A task Claude Code reported (`task_started`), or a command whose result
/// said it went to the background.
#[derive(Debug, Default, Clone)]
struct StreamTask {
    tool_use_id: Option<String>,
    /// The shell command, else Claude Code's description.
    command: String,
    backgrounded: bool,
    ended: bool,
}

/// The task id in a Bash result saying the command went to the background:
/// `Command running in background with ID: X.` or `... was moved to the
/// background (ID: X).`
fn backgrounded_task(text: &str) -> Option<String> {
    let head = text.get(..text.len().min(400)).unwrap_or(text);
    let rest = head
        .split_once("background with ID: ")
        .or_else(|| head.split_once("background (ID: "))?
        .1;
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then_some(id)
}

/// `... failed with exit code N` / `(exit code N)` in a task summary.
fn summary_exit_code(summary: &str) -> Option<i32> {
    let rest = summary.rsplit_once("exit code ")?.1;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

impl StreamParser {
    /// The shell command (else description) of background task `id`.
    pub(crate) fn task_command(&self, id: &str) -> Option<String> {
        self.tasks
            .get(id)
            .map(|t| t.command.clone())
            .filter(|c| !c.is_empty())
    }

    /// The `tool_use` id that started task `id`, when known.
    pub(crate) fn task_tool_use(&self, id: &str) -> Option<String> {
        self.tasks.get(id).and_then(|t| t.tool_use_id.clone())
    }

    /// Whether task `id` went to the background.
    pub(crate) fn task_backgrounded(&self, id: &str) -> bool {
        self.tasks.get(id).is_some_and(|t| t.backgrounded)
    }

    /// Track a `system` task event; a backgrounded task ending comes back
    /// as a `TaskEnd` entry (once).
    fn task_event(&mut self, event: &Value) -> Option<ChatEntryKind> {
        let str_at = |k: &str| {
            event
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let id = str_at("task_id");
        if id.is_empty() {
            return None;
        }
        let tool_use_id = Some(str_at("tool_use_id")).filter(|t| !t.is_empty());
        let command_of = |tool: &Option<String>, commands: &HashMap<String, String>| {
            tool.as_ref().and_then(|t| commands.get(t)).cloned()
        };
        match event.get("subtype").and_then(Value::as_str).unwrap_or("") {
            "task_started" => {
                let command = command_of(&tool_use_id, &self.commands)
                    .unwrap_or_else(|| str_at("description"));
                let task = self.tasks.entry(id).or_default();
                task.tool_use_id = task.tool_use_id.take().or(tool_use_id);
                if task.command.is_empty() {
                    task.command = command;
                }
                task.backgrounded |= event["is_backgrounded"] == true;
                None
            }
            "task_updated" => {
                if event["patch"]["is_backgrounded"] == true {
                    self.tasks.entry(id).or_default().backgrounded = true;
                }
                None
            }
            "task_notification" => {
                let status = str_at("status");
                if matches!(status.as_str(), "" | "running" | "pending") {
                    return None;
                }
                let task = self.tasks.get_mut(&id)?;
                if !task.backgrounded || task.ended {
                    return None;
                }
                task.ended = true;
                let tool_use_id = task.tool_use_id.clone().or(tool_use_id);
                let command = match &task.command {
                    c if !c.is_empty() => c.clone(),
                    _ => command_of(&tool_use_id, &self.commands).unwrap_or_default(),
                };
                let summary = str_at("summary");
                let text = if summary.trim().is_empty() {
                    format!("Background command {status}")
                } else {
                    summary.clone()
                };
                let (text, _) = truncate(&text, RESULT_MAX);
                Some(ChatEntryKind::TaskEnd {
                    task_id: id,
                    tool_use_id,
                    command,
                    exit_code: summary_exit_code(&summary),
                    status,
                    text,
                })
            }
            _ => None,
        }
    }
}

fn truncate(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let cut = (0..=max)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    (text[..cut].to_owned(), true)
}

impl StreamParser {
    pub fn line(&mut self, line: &str) -> Vec<ChatEntryKind> {
        let trimmed = line.trim();
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            if trimmed.is_empty() {
                return Vec::new();
            }
            return vec![ChatEntryKind::Stderr {
                text: line.trim_end().to_owned(),
            }];
        };
        let str_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        // Subagent traffic (not allowed by default, but be safe) stays out.
        if event
            .get("parent_tool_use_id")
            .is_some_and(|p| !p.is_null())
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        match event.get("type").and_then(Value::as_str) {
            Some("system") if event.get("subtype").and_then(Value::as_str) == Some("init") => {
                if let Some(id) = str_at(&event, "session_id") {
                    self.session_id = Some(id);
                }
                if let Some(m) = str_at(&event, "model") {
                    self.model = Some(m);
                }
            }
            Some("system") => out.extend(self.task_event(&event)),
            Some("assistant") => {
                let usage = &event["message"]["usage"];
                if usage.is_object() {
                    let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let tokens = n("input_tokens")
                        + n("cache_read_input_tokens")
                        + n("cache_creation_input_tokens");
                    if tokens > 0 {
                        self.context_tokens = Some(tokens);
                    }
                }
                for item in event["message"]["content"].as_array().into_iter().flatten() {
                    match item.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = str_at(item, "text")
                                && !t.trim().is_empty()
                            {
                                out.push(ChatEntryKind::Assistant { text: t });
                            }
                        }
                        Some("tool_use") => {
                            let id = str_at(item, "id").unwrap_or_default();
                            let name = str_at(item, "name").unwrap_or_else(|| "tool".into());
                            self.tools.insert(id.clone(), name.clone());
                            if name == "Bash"
                                && let Some(command) =
                                    item["input"].get("command").and_then(Value::as_str)
                            {
                                self.commands.insert(id.clone(), command.to_owned());
                            }
                            let lane_key = match name.strip_prefix("mcp__pons__") {
                                Some("pons_lane_new") => Some("name"),
                                Some("pons_agent_start") => Some("lane"),
                                _ => None,
                            };
                            if let Some(lane) = lane_key
                                .and_then(|k| item["input"].get(k))
                                .and_then(Value::as_str)
                            {
                                self.lane_calls.insert(id.clone(), lane.to_owned());
                            }
                            let mut input = item.get("input").cloned().unwrap_or(Value::Null);
                            let serialized = input.to_string();
                            if serialized.len() > INPUT_MAX {
                                input = json!({
                                    "_truncated": truncate(&serialized, INPUT_MAX).0,
                                });
                            }
                            out.push(ChatEntryKind::ToolCall { id, name, input });
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for item in event["message"]["content"].as_array().into_iter().flatten() {
                    if item.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let id = str_at(item, "tool_use_id").unwrap_or_default();
                    let is_error = item.get("is_error").and_then(Value::as_bool) == Some(true);
                    if let Some(lane) = self.lane_calls.remove(&id)
                        && !is_error
                        && !self.created_lanes.contains(&lane)
                    {
                        self.created_lanes.push(lane);
                    }
                    let text = match &item["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(parts) => parts
                            .iter()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    if !is_error && let Some(task) = backgrounded_task(&text) {
                        let command = self.commands.get(&id).cloned().unwrap_or_default();
                        let entry = self.tasks.entry(task).or_default();
                        entry.backgrounded = true;
                        entry.tool_use_id.get_or_insert_with(|| id.clone());
                        if entry.command.is_empty() || !command.is_empty() {
                            entry.command = command;
                        }
                    }
                    let (text, truncated) = truncate(&text, RESULT_MAX);
                    out.push(ChatEntryKind::ToolResult {
                        name: self.tools.get(&id).cloned(),
                        id,
                        is_error,
                        text,
                        truncated,
                    });
                }
            }
            Some("result") => {
                let window = event["modelUsage"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .filter_map(|u| u.get("contextWindow").and_then(Value::as_u64))
                    .max();
                if window.is_some() {
                    self.context_window = window;
                }
            }
            _ => {}
        }
        out
    }
}

/// One entry as readable text (empty for entries not worth a line).
pub fn render_entry(entry: &ChatEntry) -> String {
    match &entry.entry {
        ChatEntryKind::User {
            text,
            from,
            attachments,
            via,
        } => {
            let mut line = match via {
                Some(via) => format!("[{from} via {}] {text}", via.describe()),
                None => format!("[{from}] {text}"),
            };
            for a in attachments {
                line.push_str(&format!("\n  📎 {} ({})", a.name, a.path));
            }
            line
        }
        ChatEntryKind::Event { text, source } => format!("[event: {source}] {text}"),
        ChatEntryKind::TurnStart { resumed, .. } => format!(
            "— turn {} started{}",
            entry.turn.unwrap_or(0),
            if *resumed { "" } else { " (new session)" }
        ),
        ChatEntryKind::Assistant { text } => text.trim_end().to_owned(),
        ChatEntryKind::ToolCall { name, input, .. } => {
            agents::tool_line(name.strip_prefix("mcp__pons__").unwrap_or(name), input)
        }
        ChatEntryKind::ToolResult { is_error, text, .. } => {
            if *is_error {
                format!("  ✗ {}", agents::clip(text, 160))
            } else {
                String::new()
            }
        }
        ChatEntryKind::Stderr { text } => format!("  stderr: {text}"),
        ChatEntryKind::TaskEnd { text, .. } => format!("  {text}"),
        ChatEntryKind::TurnEnd {
            exit_code,
            stopped,
            error,
            duration_ms,
            usage,
            ..
        } => {
            let mut parts = Vec::new();
            if let Some(c) = usage.cost_usd {
                parts.push(format!("est. ${c:.2}"));
            }
            parts.push(pons_core::runs::human_duration(*duration_ms));
            let how = if *stopped {
                "stopped".to_owned()
            } else if let Some(e) = error {
                format!("failed ({})", agents::clip(e, 200))
            } else if *exit_code == Some(0) {
                "finished".to_owned()
            } else {
                format!("exit {exit_code:?}")
            };
            format!(
                "— turn {} {how}: {}",
                entry.turn.unwrap_or(0),
                parts.join(", ")
            )
        }
        ChatEntryKind::SecretRequest {
            id, name, reason, ..
        } => format!("— secret request #{id}: {name} ({reason}); the owner answers on its card"),
        ChatEntryKind::ConnectorSignIn {
            id, name, reason, ..
        } => format!(
            "— connector sign-in request #{id}: {name} ({reason}); the owner signs in from its card"
        ),
        ChatEntryKind::Notice { text } => format!("— {text}"),
        ChatEntryKind::MessageUnsent { id, by } => match by {
            Some(by) => format!("— message {id} unsent by {by}"),
            None => format!("— message {id} unsent"),
        },
        ChatEntryKind::TurnInput { messages } => format!(
            "  (took in message{} {} mid-turn)",
            if messages.len() == 1 { "" } else { "s" },
            messages
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ChatEntryKind::ApprovalRequest {
            id,
            category,
            input,
            summary,
            requester,
            lane,
            ..
        } => {
            let who = match (requester.as_str(), lane) {
                ("agent", Some(lane)) => format!("agent in {lane}"),
                _ => "the chat".to_owned(),
            };
            if category == approvals::QUESTION {
                let mut line =
                    format!("? question {id}: {who} asks (pons chat reply {id} --pick N=<answer>)");
                for (n, q) in approvals::questions(input).iter().enumerate() {
                    line.push_str(&format!(
                        "\n  {}. {}{} [{}]",
                        n + 1,
                        q.question,
                        if q.multi_select { " (pick any)" } else { "" },
                        q.labels.join(" | ")
                    ));
                }
                line
            } else {
                format!(
                    "? approval {id}: {who} wants to {summary} (pons chat answer {id} allow|deny)"
                )
            }
        }
        ChatEntryKind::ApprovalAnswer {
            id,
            status,
            always,
            by,
            message,
            answers,
        } => {
            let how = match status {
                approvals::ApprovalStatus::Allowed if *always => "allowed (always)",
                approvals::ApprovalStatus::Allowed => "allowed",
                approvals::ApprovalStatus::Denied => "denied",
                approvals::ApprovalStatus::Expired => "expired",
                approvals::ApprovalStatus::Cancelled => "cancelled",
                approvals::ApprovalStatus::Pending => "pending",
            };
            let mut line = format!("  approval {id} {how}");
            if let Some(by) = by {
                line.push_str(&format!(" by {by}"));
            }
            if let Some(m) = message {
                line.push_str(&format!(": {}", agents::clip(m, 160)));
            }
            for (q, a) in answers.iter().flatten() {
                line.push_str(&format!(
                    "\n    {} -> {}",
                    agents::clip(q, 120),
                    agents::clip(a, 160)
                ));
            }
            line
        }
        ChatEntryKind::Shell {
            id, command, by, ..
        } => {
            format!("$ {command}   (command {id}, run by {by})")
        }
        ChatEntryKind::ShellOutput { text, capped, .. } => {
            let mut out = text.trim_end_matches('\n').to_owned();
            if *capped {
                out.push_str("\n  … more output: pons chat run-output <id>");
            }
            out
        }
        ChatEntryKind::ShellEnd {
            id,
            exit_code,
            stopped,
            duration_ms,
            tail,
            note,
            ..
        } => {
            let how = match (stopped, exit_code) {
                (true, _) => "stopped".to_owned(),
                (false, Some(code)) => format!("exit {code}"),
                (false, None) => "ended".to_owned(),
            };
            let mut line = String::new();
            if let Some(tail) = tail {
                line.push_str(&format!("  …\n{}\n", tail.trim_end()));
            }
            line.push_str(&format!(
                "— command {id} {how} after {}{}",
                pons_core::runs::human_duration(*duration_ms),
                note.as_deref()
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default()
            ));
            line
        }
    }
}

fn ago_secs(secs: i64) -> String {
    let d = (now_ms() / 1000 - secs).max(0);
    match d {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", d / 60),
        3600..86400 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

/// Indent a multi-line text under a list item, keeping at most `max` lines.
fn quoted(text: &str, max: usize) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    let mut out: Vec<String> = lines.iter().take(max).map(|l| format!("  > {l}")).collect();
    if lines.len() > max {
        out.push(format!("  > (+{} more lines)", lines.len() - max));
    }
    out.join("\n")
}

/// The briefing a fresh session starts with: the last session's summary and
/// the repo's live state (open lanes with owners and handoff notes, running
/// agents, the landing queue, open issues, recent landings).
pub(crate) async fn briefing(repo: &pons_engine::PonsRepo) -> Result<ChatBriefing, String> {
    let root = repo.root();
    let mut out = String::from(
        "# Briefing: Pons state at the start of this session\n\n\
This is a fresh session: you don't have the earlier transcript. This briefing is a snapshot; \
reconcile it with live state (`pons_lanes`, `pons_agents`) before acting on it.\n",
    );
    if let Some(last) = latest_summary(root) {
        out.push_str(&format!(
            "\n## Last session's summary (session {}, ended {})\n\n{}\n",
            last.id,
            ago_secs(last.ended_at.unwrap_or(0) / 1000),
            last.summary.as_deref().unwrap_or("").trim()
        ));
    }
    out.push_str(&decisions::briefing(root));

    let lanes: Vec<pons_engine::LaneView> = repo
        .lanes()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|l| l.lane.status == pons_core::LaneStatus::Open)
        .collect();
    out.push_str("\n## Open lanes\n\n");
    if lanes.is_empty() {
        out.push_str("None.\n");
    }
    for l in &lanes {
        let mut flags = vec![format!("by {}", l.lane.provenance.actor)];
        flags.push(match l.files.len() {
            0 => "no changes".to_owned(),
            1 => "1 file changed".to_owned(),
            n => format!("{n} files changed"),
        });
        if l.has_conflict {
            flags.push("CONFLICT".into());
        }
        if !l.on_trunk_tip {
            flags.push("behind trunk".into());
        }
        if let Some(issue) = &l.issue {
            flags.push(format!("issue {}", issue.key));
        }
        out.push_str(&format!(
            "- {}: {} ({})\n",
            l.lane.name,
            agents::clip(l.lane.intent.lines().next().unwrap_or(""), 120),
            flags.join(", ")
        ));
    }
    let mut notes: Vec<&pons_core::HandoffNote> =
        lanes.iter().filter_map(|l| l.note.as_ref()).collect();
    notes.sort_by_key(|n| std::cmp::Reverse(n.updated_at));
    if !notes.is_empty() {
        out.push_str("\n## Latest handoff notes\n\n");
        for n in notes.iter().take(8) {
            out.push_str(&format!(
                "- {} ({}, {}):\n{}\n",
                n.lane,
                n.actor,
                ago_secs(n.updated_at),
                quoted(&n.text, 12)
            ));
        }
    }

    let running: Vec<crate::AgentRun> = agents::agent_list(Some(root))
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.running)
        .collect();
    out.push_str("\n## Running agents\n\n");
    if running.is_empty() {
        out.push_str("None.\n");
    }
    for r in &running {
        out.push_str(&format!(
            "- {} in lane {} (started {}): {}\n",
            match &r.model {
                Some(m) => format!("{}@{m}", r.agent),
                None => r.agent.clone(),
            },
            r.lane,
            ago_secs(r.started_at),
            agents::clip(r.task.lines().next().unwrap_or(""), 120)
        ));
    }

    let queue = repo.queue_list().map_err(|e| e.to_string())?;
    if !queue.is_empty() {
        out.push_str("\n## Landing queue\n\n");
        for q in &queue {
            out.push_str(&format!(
                "- {} ({}{})\n",
                q.lane,
                q.status.as_str(),
                q.reason
                    .as_deref()
                    .map(|r| format!(": {}", agents::clip(r, 120)))
                    .unwrap_or_default()
            ));
        }
    }

    let issues = repo
        .issue_list(&pons_core::issues::IssueFilter {
            state: Some(pons_core::issues::IssueState::Open),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    if !issues.is_empty() {
        const MAX: usize = 15;
        out.push_str(&format!(
            "\n## Open issues ({}{})\n\n",
            issues.len(),
            if issues.len() > MAX {
                format!(", first {MAX}")
            } else {
                String::new()
            }
        ));
        for i in issues.iter().take(MAX) {
            let labels = if i.labels.is_empty() {
                String::new()
            } else {
                format!(" [{}]", i.labels.join(", "))
            };
            out.push_str(&format!("- {} {}{labels}\n", i.key, i.title));
        }
    }

    let landings = repo.log(5).await.map_err(|e| e.to_string())?;
    if !landings.is_empty() {
        out.push_str("\n## Recent landings\n\n");
        for l in &landings {
            let l = &l.landing;
            out.push_str(&format!(
                "- {} {}: {} ({}, {})\n",
                &l.commit_id[..l.commit_id.len().min(10)],
                l.lane,
                agents::clip(l.intent.lines().next().unwrap_or(""), 120),
                l.provenance.actor,
                ago_secs(l.landed_at)
            ));
        }
    }
    Ok(ChatBriefing { text: out })
}

/// Start a detached `pons chat worker` for the repo if the chat needs a
/// runner (used when `ponsd` isn't running).
pub fn ensure_local_runner(root: &Path) -> Result<(), String> {
    if !needs_runner(root) {
        return Ok(());
    }
    let dir = chat_dir(root);
    let log = pons_platform::private::append(&dir.join("worker.log"))
        .map_err(|e| format!("opening worker log: {e}"))?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let bin = pons_bin();
    let mut command = Command::new(&bin);
    command
        .args(["chat", "worker"])
        .current_dir(root)
        .env("PONS_DAEMON", "off")
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    pons_platform::run_env::clear(&mut command);
    process::spawn_detached(&mut command)
        .map_err(|e| format!("could not start {} chat worker: {e}", bin.display()))?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(unix)]
    pub(crate) fn assert_private(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{} is readable by others", path.display());
    }
    /// The orchestrator prompt carries the sizing recipe and guardrails
    /// (#82), naming tools that exist.
    #[test]
    fn prompt_has_the_sizing_rules_and_guardrails() {
        for rule in [
            "state a one-line sizing plan",
            "**Small**",
            "No tester, reviewer or retries",
            "**Medium**",
            "`role=\"reviewer\"`",
            "**Big**",
            "problems A\u{2013}Z",
            "never \"lead\"",
            "at most 3 agent layers",
            "Workers can't start agents; coordinators start only workers",
            "Cheap and fast",
            "The strongest model with high effort",
            "Soft cap",
            "It's never a reason to refuse",
            "`max_attempts`",
            "The person's word wins",
            "\"just do it yourself\"",
            // Commands for the person go in shell blocks (#147).
            "fenced code block\nmarked `sh`",
            "Run here",
            "Open in\nTerminal",
            "Never tell them to use Claude Code's\nTerminal panel",
            // Decisions are recorded, not only asked in the reply (L116).
            "Still ask in your reply",
            "`AskUserQuestion` only when you can't go on",
        ] {
            assert!(PROMPT.contains(rule), "prompt lacks {rule:?}");
        }
        for tool in [
            "pons_agent_options",
            "pons_agent_start",
            "pons_task_new",
            "pons_task_split",
            "pons_task_step",
            "pons_task_retry",
            "pons_task_land",
            "pons_land",
            "pons_decision_add",
            "pons_decision_mark",
            "pons_decision_withdraw",
        ] {
            assert!(PROMPT.contains(&format!("`{tool}")), "prompt lacks {tool}");
        }
        assert!(!PROMPT.to_lowercase().contains("lead agent"));
    }

    #[test]
    fn a_crash_between_state_and_transcript_neither_loses_nor_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let entry = |seq: u64| ChatEntry {
            seq,
            ts: 0,
            turn: None,
            line: None,
            entry: ChatEntryKind::Notice {
                text: format!("n{seq}"),
            },
        };
        // The transcript got entry 1; the process died before appending 2.
        append_entries(dir.path(), &[entry(1)]).unwrap();
        let mut state = ChatState {
            last_seq: 2,
            unflushed: vec![entry(1), entry(2)],
            ..Default::default()
        };
        recover_unflushed(dir.path(), &mut state).unwrap();
        assert!(state.unflushed.is_empty());
        assert_eq!(transcript_last_seq(dir.path()), 2);
        let text = std::fs::read_to_string(dir.path().join("transcript.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        // Already complete: nothing more is appended.
        let mut state = ChatState {
            unflushed: vec![entry(2)],
            ..Default::default()
        };
        recover_unflushed(dir.path(), &mut state).unwrap();
        let text = std::fs::read_to_string(dir.path().join("transcript.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    use super::*;

    /// Realistic Claude Code stream-json (trimmed): init, text + tool_use,
    /// tool_result, a stderr line, and the result with usage and cost.
    const STREAM: &str = r#"{"type":"system","subtype":"init","cwd":"/r","session_id":"11111111-2222-4333-8444-555555555555","tools":["Read","mcp__pons__pons_lane_new"],"mcp_servers":[{"name":"pons","status":"connected"}],"model":"claude-haiku-5-5","permissionMode":"dontAsk","apiKeySource":"none"}
{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"I'll make a lane for this."},{"type":"tool_use","id":"toolu_1","name":"mcp__pons__pons_lane_new","input":{"name":"hello","intent":"Add hello.txt"}}],"stop_reason":null,"usage":{"input_tokens":3,"output_tokens":40}},"parent_tool_use_id":null,"session_id":"11111111-2222-4333-8444-555555555555"}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_1","type":"tool_result","content":[{"type":"text","text":"{\"lane\":{\"name\":\"hello\",\"path\":\"/l/hello\"}}"}]}]},"parent_tool_use_id":null,"session_id":"11111111-2222-4333-8444-555555555555"}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"Write","input":{"file_path":"/r/hello.txt","content":"hi"}}]},"parent_tool_use_id":null}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Permission to use Write has been denied.","is_error":true,"tool_use_id":"toolu_2"}]},"parent_tool_use_id":null}
warning: something on stderr
{"type":"assistant","message":{"content":[{"type":"text","text":"Inner"}]},"parent_tool_use_id":"toolu_9"}
{"type":"assistant","message":{"content":[{"type":"text","text":"Done: landed hello."}]},"parent_tool_use_id":null}
{"type":"result","subtype":"success","is_error":false,"duration_ms":9000,"num_turns":4,"result":"Done: landed hello.","session_id":"11111111-2222-4333-8444-555555555555","total_cost_usd":0.0123,"usage":{"input_tokens":12,"output_tokens":300,"cache_read_input_tokens":5000,"cache_creation_input_tokens":800}}
"#;

    #[test]
    fn parses_stream_json_into_entries() {
        let mut p = StreamParser::default();
        let kinds: Vec<ChatEntryKind> = STREAM.lines().flat_map(|l| p.line(l)).collect();
        assert_eq!(
            p.session_id.as_deref(),
            Some("11111111-2222-4333-8444-555555555555")
        );
        assert_eq!(p.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(
            kinds,
            vec![
                ChatEntryKind::Assistant {
                    text: "I'll make a lane for this.".into()
                },
                ChatEntryKind::ToolCall {
                    id: "toolu_1".into(),
                    name: "mcp__pons__pons_lane_new".into(),
                    input: json!({"name":"hello","intent":"Add hello.txt"}),
                },
                ChatEntryKind::ToolResult {
                    id: "toolu_1".into(),
                    name: Some("mcp__pons__pons_lane_new".into()),
                    is_error: false,
                    text: r#"{"lane":{"name":"hello","path":"/l/hello"}}"#.into(),
                    truncated: false,
                },
                ChatEntryKind::ToolCall {
                    id: "toolu_2".into(),
                    name: "Write".into(),
                    input: json!({"file_path":"/r/hello.txt","content":"hi"}),
                },
                ChatEntryKind::ToolResult {
                    id: "toolu_2".into(),
                    name: Some("Write".into()),
                    is_error: true,
                    text: "Permission to use Write has been denied.".into(),
                    truncated: false,
                },
                ChatEntryKind::Stderr {
                    text: "warning: something on stderr".into()
                },
                ChatEntryKind::Assistant {
                    text: "Done: landed hello.".into()
                },
            ]
        );
        let usage = parse_usage(STREAM);
        assert_eq!(usage.usage.cost_usd, Some(0.0123));
        assert_eq!(usage.answer.as_deref(), Some("Done: landed hello."));
    }

    #[test]
    fn truncates_big_results_and_inputs() {
        let mut p = StreamParser::default();
        let big = "x".repeat(10_000);
        let line = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":big}]}});
        let kinds = p.line(&line.to_string());
        let ChatEntryKind::ToolResult {
            text, truncated, ..
        } = &kinds[0]
        else {
            panic!("{kinds:?}")
        };
        assert!(*truncated);
        assert_eq!(text.len(), RESULT_MAX);
        let line = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Write","input":{"content":big}}]}});
        let kinds = p.line(&line.to_string());
        let ChatEntryKind::ToolCall { input, .. } = &kinds[0] else {
            panic!()
        };
        assert!(input["_truncated"].as_str().unwrap().len() <= INPUT_MAX);
    }

    #[test]
    fn entries_round_trip_with_a_kind_tag() {
        let entry = ChatEntry {
            seq: 3,
            ts: 1,
            turn: Some(2),
            line: None,
            entry: ChatEntryKind::User {
                text: "hi".into(),
                from: "human:me".into(),
                attachments: Vec::new(),
                via: None,
            },
        };
        let text = serde_json::to_string(&entry).unwrap();
        assert_eq!(
            text,
            r#"{"seq":3,"ts":1,"turn":2,"kind":"user","text":"hi","from":"human:me"}"#
        );
        assert_eq!(serde_json::from_str::<ChatEntry>(&text).unwrap(), entry);
    }

    #[test]
    fn merges_queued_messages_into_one_prompt() {
        let m = |id, text: &str, source: &str| QueuedMessage {
            id,
            text: text.into(),
            from: "human:me".into(),
            source: source.into(),
            at: 0,
            sent: None,
            attachments: Vec::new(),
            context: None,
            next_step: false,
        };
        assert_eq!(turn_prompt(&[m(1, "one", "user")]), "one");
        let merged = turn_prompt(&[m(1, "one", "user"), m(2, "checks failed", "event")]);
        assert!(merged.starts_with("2 messages arrived"));
        assert!(merged.contains("1. one"));
        assert!(merged.contains("2. [Pons event] checks failed"));
    }

    /// Claude's rules for paths aren't known to work on Windows, so a turn
    /// doesn't start there.
    #[test]
    fn turns_need_working_path_rules() {
        let settings = claude_settings(
            Path::new("/r/app"),
            Path::new("/home/.pons/lanes/x"),
            ApprovalMode::Full,
        );
        assert_eq!(settings.is_err(), cfg!(windows));
    }

    #[cfg(unix)]
    #[test]
    fn settings_allow_lane_edits_and_deny_the_rest() {
        let s = claude_settings(
            Path::new("/r/app"),
            Path::new("/home/.pons/lanes/x"),
            ApprovalMode::Ask,
        )
        .unwrap();
        let allow = s["permissions"]["allow"].as_array().unwrap();
        let deny = s["permissions"]["deny"].as_array().unwrap();
        assert!(allow.contains(&json!("mcp__pons__pons_lanes")));
        assert!(allow.contains(&json!("mcp__pons__pons_lane_new")));
        assert!(
            !allow.contains(&json!("mcp__pons__pons_land")),
            "landing asks"
        );
        assert!(
            !allow.contains(&json!("mcp__pons__pons_sync")),
            "sync without a lane is the main checkout"
        );
        assert!(allow.contains(&json!("Edit(//home/.pons/lanes/x/**)")));
        assert!(!deny.contains(&json!("Bash")), "Bash asks a person instead");
        assert!(deny.contains(&json!("Edit(//r/app/**)")));
        assert!(deny.contains(&json!("mcp__pons__pons_chat_send")));
        assert!(deny.contains(&json!("mcp__pons__pons_chat_answer")));
        assert_eq!(s["permissions"]["defaultMode"], "default");
        // Long Bash commands go to the background (#247).
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        // Lanes inside the repo: don't deny edits to the repo (it would
        // cover the lanes too).
        let s = claude_settings(
            Path::new("/r/app"),
            Path::new("/r/app/.lanes"),
            ApprovalMode::Ask,
        )
        .unwrap();
        let deny = s["permissions"]["deny"].as_array().unwrap();
        assert!(!deny.contains(&json!("Edit(//r/app/**)")));
    }

    /// The approval mode picks Claude Code's permission mode; the deny rules
    /// (self-tools, the main checkout, Pons's state) hold in every mode.
    #[cfg(unix)]
    #[test]
    fn approval_modes_map_to_permission_modes() {
        let turn = RunningTurn {
            turn: 1,
            pid: 0,
            started_at: 0,
            messages: Vec::new(),
            session_id: "s".into(),
            resumed: false,
            model: None,
            effort: None,
            stop_requested: false,
            spawn_error: None,
            task: String::new(),
            live: None,
            first_line: 0,
            stop_at: None,
            sandboxed: false,
        };
        let root = Path::new("/r/app");
        for (mode, flag) in [
            (ApprovalMode::Ask, "default"),
            (ApprovalMode::Auto, "auto"),
            (ApprovalMode::Full, "bypassPermissions"),
        ] {
            let s = claude_settings(root, Path::new("/home/.pons/lanes/x"), mode).unwrap();
            assert_eq!(s["permissions"]["defaultMode"], flag);
            let deny = s["permissions"]["deny"].as_array().unwrap();
            assert!(deny.contains(&json!("Edit(//r/app/**)")), "{mode}");
            assert!(
                deny.contains(&json!("mcp__pons__pons_chat_answer")),
                "{mode}"
            );
            assert!(deny.contains(&json!("mcp__pons__pons_chat_mode")), "{mode}");
            assert!(
                deny.iter().any(|d| d
                    .as_str()
                    .is_some_and(|d| d.starts_with("Edit(") && d.ends_with("/agents.toml)"))),
                "{mode}: {deny:?}"
            );
            let args = claude_args(root, &turn, mode, None).unwrap();
            let i = args.iter().position(|a| a == "--permission-mode").unwrap();
            assert_eq!(args[i + 1], flag);
            assert!(args.contains(&approvals::PROMPT_TOOL.to_owned()), "{mode}");
        }
    }

    /// Point `PONS_HOME` at a temp dir for the tests that store chats (only
    /// these tests in this crate read it).
    /// The general chat is one per home, and the tests share a home: hold
    /// this while a test uses it.
    pub(crate) fn general_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn temp_home() -> &'static Path {
        static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        HOME.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            // SAFETY: set once, before any test reads it.
            unsafe { std::env::set_var("PONS_HOME", dir.path()) };
            // Secrets saved from cards (L120) go to a fake keychain in it,
            // never the real one.
            // SAFETY: as above.
            unsafe {
                std::env::set_var(
                    "PONS_SECRET_BACKEND",
                    format!("file:{}", dir.path().join("keychain").display()),
                )
            };
            dir
        })
        .path()
    }

    /// Register a repo in [`temp_home`], one test at a time: the registry
    /// is read, changed and written whole, so two at once can lose one.
    pub(crate) fn register(root: &Path, name: &str) {
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _held = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        pons_core::registry::add(root, Some(name)).unwrap();
    }

    /// #183: a queued message can be taken back; one a turn has (taken in,
    /// or handed to the live process) can't.
    #[test]
    fn unsend_takes_back_only_what_no_turn_has() {
        let root = temp_home().join("repo-unsend");
        std::fs::create_dir_all(&root).unwrap();
        let msg = |text: &str, from: &str| ChatSendOptions {
            text: text.into(),
            from: Some(from.into()),
            ..Default::default()
        };
        let first = send(&root, &msg("first", "human:me")).unwrap();
        // A turn takes the first message.
        update(&root, |chat| {
            let messages: Vec<u64> = chat.state.queue.drain(..).map(|m| m.id).collect();
            chat.state.turns = 1;
            chat.state.running = Some(RunningTurn {
                turn: 1,
                pid: 0,
                started_at: now_ms(),
                messages,
                session_id: "s".into(),
                resumed: false,
                model: None,
                effort: None,
                stop_requested: false,
                spawn_error: None,
                task: "first".into(),
                live: None,
                first_line: 0,
                stop_at: None,
                sandboxed: false,
            });
            Ok(())
        })
        .unwrap();
        let second = send(&root, &msg("second", "human:me")).unwrap();
        let third = send(&root, &msg("third", "human:me")).unwrap();
        assert!(second.queued && third.queued);
        // The second carries `!` command output; the third was handed to the
        // live process already.
        update(&root, |chat| {
            for m in &mut chat.state.queue {
                if m.id == second.id {
                    m.context = Some("$ ls".into());
                }
                if m.id == third.id {
                    m.sent = Some("u".into());
                }
            }
            Ok(())
        })
        .unwrap();

        let err = unsend(&root, first.id, None).unwrap_err();
        assert!(err.contains("already taken by the running turn"), "{err}");
        let err = unsend(&root, third.id, None).unwrap_err();
        assert!(err.contains("already taken by the running turn"), "{err}");

        let unsent = unsend(&root, second.id, Some("human:me")).unwrap();
        assert_eq!(unsent.id, second.id);
        assert_eq!(unsent.message.text, "second");
        let ids: Vec<u64> = unsent.status.queue.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![third.id], "only the unsent message left");
        let entries = log(&root, None, None, None, None).entries;
        assert!(entries.iter().any(|e| e.entry
            == ChatEntryKind::MessageUnsent {
                id: second.id,
                by: Some("human:me".into()),
            }));
        let err = unsend(&root, second.id, None).unwrap_err();
        assert!(err.contains("isn't queued"), "{err}");
        let err = unsend(&root, 9999, None).unwrap_err();
        assert!(err.contains("isn't queued"), "{err}");

        // Its `!` context waits for the next message (the third was sent).
        let fourth = send(&root, &msg("fourth", "agent:a@x")).unwrap();
        let state = read_state(&chat_dir(&root), &root);
        let queued = state.queue.iter().find(|m| m.id == fourth.id).unwrap();
        assert!(
            queued
                .context
                .as_deref()
                .is_some_and(|c| c.starts_with("$ ls")),
            "{:?}",
            queued.context
        );
        assert!(state.held_context.is_none());

        // An agent can only unsend its own messages; Pons events can't be.
        let err = unsend(&root, fourth.id, Some("agent:b@x")).unwrap_err();
        assert!(err.contains("only unsend its own"), "{err}");
        unsend(&root, fourth.id, Some("agent:a@x")).unwrap();
        let event = send(
            &root,
            &ChatSendOptions {
                text: "checks failed".into(),
                event: Some("checks_failed".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let err = unsend(&root, event.id, None).unwrap_err();
        assert!(err.contains("not a person's message"), "{err}");
    }

    #[test]
    fn unsend_moves_context_past_a_settle_turn() {
        let root = temp_home().join("unsend-settle-context");
        let msg = |text: &str| ChatSendOptions {
            text: text.into(),
            ..Default::default()
        };
        let first = send(&root, &msg("take back")).unwrap();
        update(&root, |chat| {
            chat.state.queue[0].context = Some("shell output to preserve".into());
            Ok(())
        })
        .unwrap();
        end(&root).unwrap();
        let next = send(&root, &msg("keep")).unwrap();
        let unsent = unsend(&root, first.id, None).unwrap();
        let queue = unsent.status.queue;
        assert_eq!(queue[0].source, END_SOURCE);
        assert!(queue[0].context.is_none());
        assert_eq!(queue[1].id, next.id);
        assert_eq!(
            queue[1].context.as_deref(),
            Some("shell output to preserve")
        );
    }

    #[cfg(unix)]
    #[test]
    fn messages_queue_behind_a_running_turn_and_stop_kills_it() {
        let root = temp_home().join("repo-queue");
        std::fs::create_dir_all(&root).unwrap();
        let first = send(
            &root,
            &ChatSendOptions {
                text: "first".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!first.queued);
        assert_eq!(first.status.queued, 1);
        assert!(needs_runner(&root));
        assert!(send(&root, &ChatSendOptions::default()).is_err());

        // Pretend a turn took the first message and is running `sleep`.
        let mut sleeper = Command::new("sleep");
        sleeper.arg("30");
        {
            use std::os::unix::process::CommandExt as _;
            sleeper.process_group(0);
        }
        let mut child = sleeper.spawn().unwrap();
        update(&root, |chat| {
            let messages: Vec<u64> = chat.state.queue.drain(..).map(|m| m.id).collect();
            chat.state.turns = 1;
            chat.state.running = Some(RunningTurn {
                turn: 1,
                pid: child.id(),
                started_at: now_ms(),
                messages,
                session_id: "s".into(),
                resumed: false,
                model: None,
                effort: None,
                stop_requested: false,
                spawn_error: None,
                task: "first".into(),
                live: None,
                first_line: 0,
                stop_at: None,
                sandboxed: false,
            });
            Ok(())
        })
        .unwrap();
        let second = send(
            &root,
            &ChatSendOptions {
                text: "second".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(second.queued);
        assert_eq!(second.id, first.id + 1);
        assert!(reset(&root).is_err(), "reset is refused while a turn runs");

        // A stop that fails changes nothing: the turn runs on, with its
        // approvals.
        let asked = approvals::request(
            &root,
            &approvals::ApprovalRequest {
                requester: "chat".into(),
                tool: "Bash".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let err = stop_with(&root, true, false, crate::stopping::tests::denied).unwrap_err();
        assert!(err.contains("could not stop the chat's turn"), "{err}");
        assert!(!turn_file(&chat_dir(&root), 1, "exit").exists());
        let state = read_state(&chat_dir(&root), &root);
        assert!(!state.running.as_ref().unwrap().stop_requested);
        assert_eq!(state.queue.len(), 1);
        let approval = |id| approvals::get(&root, id).unwrap().status;
        assert_eq!(approval(asked.id), approvals::ApprovalStatus::Pending);

        let status = stop(&root, false, false).unwrap();
        assert_eq!(status.queued, 1, "stop keeps queued messages");
        assert_eq!(approval(asked.id), approvals::ApprovalStatus::Cancelled);
        assert_eq!(child.wait().unwrap().code(), None, "killed by a signal");
        assert_eq!(
            std::fs::read_to_string(turn_file(&chat_dir(&root), 1, "exit")).unwrap(),
            "143\n"
        );
        // The runner records the stopped turn, then runs the queued message
        // (here with no `claude` on PATH, so that turn fails to start).
        let emitted = std::sync::Mutex::new(Vec::new());
        // SAFETY: only this test in the crate reads PONS_CLAUDE.
        unsafe { std::env::set_var("PONS_CLAUDE", "/nonexistent/claude") };
        drain(&root, &|v| emitted.lock().unwrap().push(v)).unwrap();
        let entries = log(&root, None, None, None, None).entries;
        let ends: Vec<&ChatEntryKind> = entries
            .iter()
            .map(|e| &e.entry)
            .filter(|k| matches!(k, ChatEntryKind::TurnEnd { .. }))
            .collect();
        assert!(matches!(
            ends[0],
            ChatEntryKind::TurnEnd { stopped: true, .. }
        ));
        assert!(matches!(
            ends[1],
            ChatEntryKind::TurnEnd { stopped: false, exit_code: Some(c), .. } if *c != 0
        ));
        let status = super::status(&root);
        assert!(!status.running);
        assert_eq!(status.queued, 0);
        assert_eq!(status.turns, 2);
        assert!(!emitted.lock().unwrap().is_empty());

        // Clearing the queue drops messages and says so.
        send(
            &root,
            &ChatSendOptions {
                text: "third".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stop(&root, true, false).unwrap().queued, 0);
        let last = log(&root, None, Some(1), None, None).entries;
        assert!(
            matches!(&last[0].entry, ChatEntryKind::Notice { text } if text.contains("dropped 1"))
        );
        let reset = reset(&root).unwrap();
        assert!(reset.session_id.is_none());
        assert_eq!(
            log(&root, None, None, None, None).entries.len(),
            1,
            "fresh transcript"
        );
    }

    #[test]
    fn attachments_are_named_by_their_tokens_in_the_prompt() {
        let root = temp_home().join("repo-tokens");
        std::fs::create_dir_all(&root).unwrap();
        let sent = send(
            &root,
            &ChatSendOptions {
                text: "compare [Image #1] with [File #2: spec.pdf]".into(),
                attachments: vec![
                    AttachmentInput {
                        name: Some("shot.png".into()),
                        data: Some(attachments::base64_encode(b"PNG")),
                        ..Default::default()
                    },
                    AttachmentInput {
                        name: Some("spec.pdf".into()),
                        data: Some(attachments::base64_encode(b"%PDF")),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        )
        .unwrap();
        let queue = read_state(&chat_dir(&root), &root).queue;
        let message = queue.iter().find(|m| m.id == sent.id).unwrap();
        let [png, pdf] = &message.attachments[..] else {
            panic!("two attachments")
        };
        let prompt = turn_prompt(&queue);
        assert!(prompt.starts_with("compare [Image #1] with [File #2: spec.pdf]\n\n"));
        assert!(prompt.contains(&format!("\n- [Image #1] {} (image/png, 3 bytes)", png.path)));
        assert!(prompt.contains(&format!(
            "\n- [File #2: spec.pdf] {} (application/pdf, 4 bytes)",
            pdf.path
        )));
        let live = turn_prompt_with(&queue, true);
        assert!(live.contains("(image/png, 3 bytes); also attached above as image 1"));
        assert!(!live.contains("pdf, 4 bytes); also"));

        // The transcript's preview reads stored images, nothing else.
        assert_eq!(
            attachments::preview(&png.path).unwrap(),
            format!(
                "data:image/png;base64,{}",
                attachments::base64_encode(b"PNG")
            )
        );
        assert!(attachments::preview(&pdf.path).is_err());
        let outside = temp_home().join("repo-tokens").join("secret.png");
        std::fs::write(&outside, b"PNG").unwrap();
        assert!(attachments::preview(&outside.to_string_lossy()).is_err());
        let sneaky = format!("{}/../../../repo-tokens/secret.png", png.path);
        assert!(attachments::preview(&sneaky).is_err());
        reset(&root).unwrap();
    }

    #[test]
    fn attachments_read_back_by_message_and_index() {
        let root = temp_home().join("repo-read-back");
        std::fs::create_dir_all(&root).unwrap();
        // A real 800x400 PNG and a PDF.
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(800, 400)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let sent = send(
            &root,
            &ChatSendOptions {
                text: "look at [Image #1]".into(),
                attachments: vec![
                    AttachmentInput {
                        name: Some("photo.png".into()),
                        data: Some(attachments::base64_encode(&png)),
                        ..Default::default()
                    },
                    AttachmentInput {
                        name: Some("spec.pdf".into()),
                        data: Some(attachments::base64_encode(b"%PDF")),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        )
        .unwrap();
        let id = sent.id;

        let thumb = attachment(&root, id, 0, false, None).unwrap();
        assert_eq!((thumb.message, thumb.index), (id, 0));
        assert_eq!(thumb.name, "photo.png");
        assert_eq!(thumb.mime, "image/jpeg");
        assert_eq!(thumb.stored_mime, "image/png");
        assert_eq!(thumb.size, png.len() as u64);
        assert!(!thumb.full);
        assert_eq!((thumb.width, thumb.height), (Some(320), Some(160)));
        let jpeg = attachments::base64_decode(&thumb.data).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "a JPEG");

        let bigger = attachment(&root, id, 0, false, Some(400)).unwrap();
        assert_eq!(bigger.width, Some(400));
        // Small enough already: the stored bytes come back as they are.
        let same = attachment(&root, id, 0, false, Some(1000)).unwrap();
        assert!(same.full);
        assert_eq!(same.mime, "image/png");
        assert_eq!(attachments::base64_decode(&same.data).unwrap(), png);

        let full = attachment(&root, id, 0, true, None).unwrap();
        assert!(full.full);
        assert_eq!((full.width, full.height), (Some(800), Some(400)));
        assert_eq!(attachments::base64_decode(&full.data).unwrap(), png);

        // Other files: only in full.
        let pdf = attachment(&root, id, 1, true, None).unwrap();
        assert_eq!(pdf.mime, "application/pdf");
        assert_eq!(attachments::base64_decode(&pdf.data).unwrap(), b"%PDF");
        let err = attachment(&root, id, 1, false, None).unwrap_err();
        assert!(err.contains("isn't an image"), "{err}");
        let err = attachment(&root, id, 2, false, None).unwrap_err();
        assert!(err.contains("no attachment 2"), "{err}");
        assert!(attachment(&root, id + 100, 0, false, None).is_err());

        // A transcript naming a file outside the message's folder is refused.
        let dir = chat_dir(&root);
        let secret = dir.join("attachments").join("secret.png");
        std::fs::write(&secret, &png).unwrap();
        let recorded = vec![ChatAttachment {
            name: "../secret.png".into(),
            mime: "image/png".into(),
            path: secret.to_string_lossy().into_owned(),
            size: png.len() as u64,
        }];
        assert!(attachments::read_back(&dir, id, 0, &recorded, true, None).is_err());
        #[cfg(unix)]
        {
            let link = attachments::dir_for(&dir, id).join("link.png");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            let recorded = vec![ChatAttachment {
                name: "link.png".into(),
                ..recorded[0].clone()
            }];
            let err = attachments::read_back(&dir, id, 0, &recorded, true, None).unwrap_err();
            assert!(err.contains("isn't a chat attachment"), "{err}");
        }

        // Unsent (for Edit) and archived sessions still read back.
        unsend(&root, id, None).unwrap();
        assert!(attachment(&root, id, 0, false, None).is_ok());
        reset(&root).unwrap();
        assert!(attachment(&root, id, 0, true, None).is_ok());
    }

    #[test]
    fn session_ids_are_uuids() {
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, new_session_id());
    }

    #[test]
    fn parser_tracks_created_lanes_and_context() {
        let mut p = StreamParser::default();
        for line in STREAM.lines() {
            p.line(line);
        }
        assert_eq!(p.created_lanes, vec!["hello".to_owned()]);
        // The latest assistant message with usage: 3 input tokens.
        assert_eq!(p.context_tokens, Some(3));
        assert_eq!(p.context_window, None);

        let mut p = StreamParser::default();
        let lines = [
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"a","name":"mcp__pons__pons_agent_start","input":{"lane":"api","task":"x"}},
                {"type":"tool_use","id":"b","name":"mcp__pons__pons_lane_new","input":{"name":"taken"}}
            ],"usage":{"input_tokens":10,"cache_read_input_tokens":120000,"cache_creation_input_tokens":2000,"output_tokens":50}}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"a","content":"ok"},
                {"type":"tool_result","tool_use_id":"b","content":"lane exists","is_error":true}
            ]}}),
            json!({"type":"result","subtype":"success","modelUsage":{"claude-opus-5-5":{"contextWindow":200000}}}),
        ];
        for line in lines {
            p.line(&line.to_string());
        }
        assert_eq!(
            p.created_lanes,
            vec!["api".to_owned()],
            "failed calls don't count"
        );
        assert_eq!(p.context_tokens, Some(122_010));
        assert_eq!(p.context_window, Some(200_000));
    }

    #[test]
    fn end_turns_run_alone_after_earlier_messages() {
        let m = |id, source: &str| QueuedMessage {
            id,
            text: "t".into(),
            from: "human:me".into(),
            source: source.into(),
            at: 0,
            sent: None,
            attachments: Vec::new(),
            context: None,
            next_step: false,
        };
        let mut queue = vec![m(1, "user"), m(2, "event"), m(3, END_SOURCE), m(4, "user")];
        let ids = |v: &[QueuedMessage]| v.iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(&take_turn_messages(&mut queue)), vec![1, 2]);
        assert_eq!(ids(&take_turn_messages(&mut queue)), vec![3]);
        assert_eq!(ids(&take_turn_messages(&mut queue)), vec![4]);
        assert!(queue.is_empty());
        let prompt = settle_prompt(Path::new("/repo"), &["a".into(), "b".into()]);
        assert!(prompt.contains("owns: a, b."), "{prompt}");
        assert!(prompt.contains("pons_note"));
        // Every chat kind with decisions reviews them before it hands off
        // (L156): the repo chat and General.
        assert!(prompt.contains("pons_decision_withdraw"), "{prompt}");
        let general = settle_prompt(&general::dir(), &[]);
        assert!(general.contains("pons_decision_withdraw"), "{general}");
    }

    /// Run a fake finished turn for the queued messages: write `stream` as
    /// its raw log with exit 0 and record it the way the runner does.
    fn fake_turn(root: &Path, stream: &str) {
        let (turn, _) = update(root, |chat| {
            let messages = take_turn_messages(&mut chat.state.queue);
            chat.state.turns += 1;
            let turn = RunningTurn {
                turn: chat.state.turns,
                pid: 0,
                started_at: now_ms(),
                messages: messages.iter().map(|m| m.id).collect(),
                session_id: "s".into(),
                resumed: false,
                model: None,
                effort: None,
                stop_requested: false,
                spawn_error: None,
                task: "t".into(),
                live: None,
                first_line: 0,
                stop_at: None,
                sandboxed: false,
            };
            std::fs::write(turn_file(&chat.dir, turn.turn, "log"), stream).unwrap();
            std::fs::write(turn_file(&chat.dir, turn.turn, "exit"), "0\n").unwrap();
            chat.state.running = Some(turn.clone());
            Ok(turn)
        })
        .unwrap();
        follow(root, turn, &|_| {}).unwrap();
    }

    #[test]
    fn end_settles_then_archives_the_session_with_its_summary() {
        let root = temp_home().join("repo-end");
        std::fs::create_dir_all(&root).unwrap();
        let msg = |text: &str| ChatSendOptions {
            text: text.into(),
            from: Some("human:me".into()),
            ..Default::default()
        };

        // Nothing to settle: archived at once.
        let ended = end(&root).unwrap();
        assert!(ended.id.is_none());
        assert_eq!(ended.archived.as_ref().unwrap().id, 1);
        assert_eq!(ended.status.session, 2);

        // A turn creates a lane; then `end` queues a settle turn.
        send(&root, &msg("add hello")).unwrap();
        fake_turn(&root, STREAM);
        let status = status(&root);
        assert_eq!(status.session_lanes, vec!["hello".to_owned()]);
        assert_eq!(status.context_tokens, 3);
        let ended = end(&root).unwrap();
        let id = ended.id.expect("a settle turn is queued");
        assert!(ended.status.ending);
        assert!(end(&root).is_err(), "already ending");
        send(&root, &msg("next thing")).unwrap();

        let summary = json!({"type":"result","subtype":"success","is_error":false,
            "result":"## Done\nLanded hello.","session_id":"11111111-2222-4333-8444-555555555555","total_cost_usd":0.01});
        fake_turn(&root, &format!("{summary}\n"));
        let status = super::status(&root);
        assert_eq!(status.session, 3);
        assert!(!status.ending);
        assert!(status.session_lanes.is_empty());
        assert_eq!(status.context_tokens, 0);
        assert_eq!(status.queued, 1, "the later message waits for session 3");

        let all = sessions(&root);
        assert_eq!(all.iter().map(|s| s.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        let s2 = &all[1];
        assert_eq!(s2.ended_by.as_deref(), Some("end"));
        assert_eq!(s2.summary.as_deref(), Some("## Done\nLanded hello."));
        assert_eq!(s2.lanes, vec!["hello".to_owned()]);
        assert_eq!(s2.turns, 2);
        assert!(all[2].current);
        assert_eq!(latest_summary(&root).unwrap().id, 2);

        let shown = show(&root, 2).unwrap();
        assert!(shown.entries.iter().any(|e| matches!(
            &e.entry,
            ChatEntryKind::TurnEnd { result: Some(r), .. } if r.contains("Landed hello")
        )));
        assert!(shown.entries.iter().any(|e| e.seq == id));
        let archived = chat_dir(&root).join("sessions/2/transcript.jsonl");
        #[cfg(unix)]
        for path in [
            archived.clone(),
            chat_dir(&root).join("sessions/2/session.json"),
            chat_dir(&root).join("sessions/2/summary.md"),
            chat_dir(&root).join("turns.jsonl"),
        ] {
            assert_private(&path);
        }
        assert!(
            std::fs::metadata(&archived)
                .unwrap()
                .permissions()
                .readonly()
        );
        // The new transcript starts with the "archived" notice.
        let current = show(&root, 3).unwrap();
        assert!(matches!(
            &current.entries[0].entry,
            ChatEntryKind::Notice { text } if text.contains("session 2 ended")
        ));

        assert!(delete(&root, 3).is_err(), "the current session stays");
        assert_eq!(delete(&root, 2).unwrap().id, 2);
        assert!(show(&root, 2).is_err());
        assert!(delete(&root, 2).is_err());

        // reset archives too, without a summary, and drops a pending end.
        end(&root).unwrap();
        reset(&root).unwrap();
        let status = super::status(&root);
        assert_eq!(status.session, 4);
        assert!(!status.ending);
        assert_eq!(status.queued, 1, "the user's message survives the reset");
        let s3 = show(&root, 3).unwrap().session;
        assert_eq!(s3.ended_by.as_deref(), Some("reset"));
        assert!(s3.summary.is_none());
    }

    #[test]
    fn a_full_context_offers_to_end_the_session_once() {
        let root = temp_home().join("repo-context");
        std::fs::create_dir_all(&root).unwrap();
        let big = [
            json!({"type":"system","subtype":"init","session_id":"s1"}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],
                "usage":{"input_tokens":5,"cache_read_input_tokens":150000}}}),
            json!({"type":"result","subtype":"success","result":"ok","modelUsage":{"m":{"contextWindow":200000}}}),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let notices = |root: &Path| {
            log(root, None, None, None, None)
                .entries
                .into_iter()
                .filter(|e| matches!(&e.entry, ChatEntryKind::Notice { text } if text.contains("context is")))
                .count()
        };
        for _ in 0..2 {
            send(
                &root,
                &ChatSendOptions {
                    text: "hi".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            fake_turn(&root, &big);
        }
        let status = status(&root);
        assert_eq!(status.context_tokens, 150_005);
        assert_eq!(status.context_limit, 200_000);
        assert_eq!(notices(&root), 1, "offered once per session");
    }
}
