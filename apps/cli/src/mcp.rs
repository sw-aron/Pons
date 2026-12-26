//! `pons mcp`: Pons as an MCP server on stdin/stdout.
//!
//! Register it with an agent once, from the repo (or any directory: every
//! tool takes an optional `repo` path):
//!
//! ```sh
//! claude mcp add pons -- pons mcp
//! codex mcp add pons -- pons mcp
//! ```
//!
//! Tool calls become `pons_api::Request`s and go through `dispatch`, so they
//! use `ponsd` when it's running (one writer per repo) and work without it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use pons_api::chat::approvals::{self, RunVars};
use pons_api::machines::elsewhere;
use pons_api::mcp_connections as connections;
use pons_api::{Request, dispatch};
use pons_core::Actor;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock};
use rmcp::service::RequestContext;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DirectEdit {
    /// Lane created in this session. Omit only for the General workspace.
    lane: Option<String>,
    /// Relative UTF-8 file path.
    path: String,
    /// Replace this unique exact text. Omit to create a new file.
    old: Option<String>,
    /// New text. May be empty to remove a matching section.
    text: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
pub struct QuestionCard {
    question: String,
    options: Option<Vec<String>>,
    multiple: Option<bool>,
}
#[derive(Debug, Deserialize, JsonSchema)]
pub struct BackgroundCommand {
    command: String,
    lane: Option<String>,
}
#[derive(Debug, Deserialize, JsonSchema)]
pub struct BackgroundControl {
    id: u64,
    stop: Option<bool>,
}

#[derive(Clone)]
pub struct PonsMcp {
    default_repo: PathBuf,
    enforcement: Option<Result<pons_api::chat::tool_policy::Enforcement, String>>,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GithubAppPostChecksArgs {
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    #[serde(default)]
    pub repo: Option<String>,
    /// Commit (sha or ref) to post for; default the remote's trunk.
    #[serde(default)]
    pub commit: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GeneralWatchArgs {
    /// The repos to watch: registered names or paths (pons_repos), or projects on other computers by their references
    /// from pons_general_status.
    pub repos: Vec<String>,
    /// The owner's instructions: what to decide or do while watching (e.g. "land what's reviewed and green; ask me before starting new agents").
    pub instructions: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GeneralUnwatchArgs {
    /// Stop this watch (its id from pons_general_watches).
    pub id: Option<u64>,
    /// Stop watching these repos (names or paths), in every watch.
    pub repos: Option<Vec<String>>,
    /// Stop every watch.
    pub all: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GeneralSendArgs {
    /// The repo whose main chat gets the message: a registered name or path, or a project on another computer by its
    /// reference from pons_general_status.
    pub repo: String,
    /// What to ask or tell that repo's main chat.
    pub message: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoArg {
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneArg {
    /// Lane name.
    pub lane: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneRmArg {
    /// Lane name.
    pub lane: String,
    /// Only remove it if it's finished (landed, nothing unlanded, no agent, follow-up or preview), checked at the
    /// moment of removal. Refused otherwise.
    pub if_finished: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OptionalLaneArg {
    /// Lane name. Omit to act on the main checkout.
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneNewArgs {
    /// Short lane name: letters, digits, '-', '_' or '.'.
    pub name: String,
    /// What this change is for, in one line. Becomes the commit message. May be omitted with
    /// `issue`: the issue's title is the intent.
    pub intent: Option<String>,
    /// The issue this lane works on ("42", "#42" or "L3", from pons_issue_list). Landing the lane
    /// comments on the issue (and closes it in push mode).
    pub issue: Option<String>,
    /// Who is working: agent:<name>@<model>, e.g. agent:claude@claude-opus-5-5.
    /// Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Link or id of the conversation driving this work. Defaults to $PONS_THREAD.
    pub thread: Option<String>,
    /// Path globs the lane may change, e.g. ["src/auth/**", "docs/*.md"]. Omit for no limit.
    pub scope: Option<Vec<String>>,
    /// Make the scope a lock: no other lane's exclusive scope may overlap it.
    pub exclusive: Option<bool>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneScopeArgs {
    /// Lane name.
    pub lane: String,
    /// Replace the scope with these path globs.
    pub set: Option<Vec<String>>,
    /// true removes the scope (and releases its lock).
    pub clear: Option<bool>,
    /// true makes the scope a lock between lanes, false makes it shared. Omit to keep.
    pub exclusive: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApproveArgs {
    /// Lane name.
    pub lane: String,
    /// Must be true. Set only when a person clicked "approve" (e.g. in the Pons app); agents must never set it.
    pub confirm_human: bool,
    /// The approving person as human:<name>. Ignored when the server's $PONS_ACTOR is set.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CliInstallArgs {
    /// Replace an existing link to a pons that isn't from Pons.app (only after the person confirmed).
    pub replace: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DaemonInstallArgs {
    /// The ponsd binary the service runs (default: the one next to pons, else on PATH).
    pub ponsd: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatSendArgs {
    /// Owner-only provider choice: claude or codex; settles the old session.
    /// General and project chats support images, files and live steering.
    pub subscription: Option<String>,
    /// The message for the repo's main chat.
    pub message: String,
    /// Provider model for this and later turns (e.g. "sonnet" or "gpt-6-sol").
    pub model: Option<String>,
    /// Effort for this and later turns: low, medium, high, xhigh or max ("" goes back to the default).
    pub effort: Option<String>,
    /// Files to attach (paths; at most 10 MB each). Images go to Claude as images, other files by path.
    #[serde(default)]
    pub attachments: Vec<String>,
    /// Who is sending: kind:name. Defaults to $PONS_ACTOR, else the local user.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentSendArgs {
    /// The agent's lane (or its run id).
    pub lane: String,
    /// The message: steer the agent or answer its question.
    pub message: String,
    /// Files to attach (paths; at most 10 MB each); the agent gets their paths.
    #[serde(default)]
    pub attachments: Vec<String>,
    /// Claude model for this and later follow-ups.
    pub model: Option<String>,
    /// Effort for this and later follow-ups: low, medium, high, xhigh or max.
    pub effort: Option<String>,
    /// Who is sending: kind:name. Defaults to $PONS_ACTOR, else the local user.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentChatLogArgs {
    /// The agent's lane (or its run id).
    pub lane: String,
    /// Only entries after this seq (from a previous pons_agent_chat_log or pons_agent_send).
    pub since: Option<u64>,
    /// How many of the last entries to return without `since` (default 200).
    pub limit: Option<usize>,
    /// Wait up to this many milliseconds (max 30000) for a new entry after `since`.
    pub wait_ms: Option<u64>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatLogArgs {
    /// Only entries after this seq (from a previous pons_chat_log or pons_chat_status).
    pub since: Option<u64>,
    /// How many of the last entries to return without `since` (default 200).
    pub limit: Option<usize>,
    /// Wait up to this many milliseconds (max 30000) for a new entry after `since`.
    pub wait_ms: Option<u64>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in. The general chat may
    /// also pass a project on another computer by its reference from pons_general_status.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadArgs {
    /// create, list, open, waiting, snapshot, preflight, checkpoint, observe, hold, release_reviewed, release_hold, send, stop, stop_worker, archive, restore, rename or connect.
    op: String,
    /// Stable retry key for create or send. Use a fresh key per intentional chat.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    /// ID returned by create or list.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    /// stop_worker only. Exact worker_id from this thread's snapshot. Never a lane name.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_id: Option<String>,
    /// Preflight only. Slash-separated module directory beneath the checkout. Omit for the checkout root.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    state_root: Option<String>,
    /// Preflight only. Full Git revision to compare with the observed HEAD.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_revision: Option<String>,
    /// Preflight only. Compare 1–16 redacted reports for one module and destination. Optional read_path checks are advisory. Recheck on the device before use.
    #[arg(long = "candidate")]
    #[serde(skip_serializing_if = "Option::is_none")]
    candidates: Option<Vec<pons_api::chat::threads::Candidate>>,
    /// Existing registered repository name or path for create or connect.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// Opening message to queue on creation.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    /// Return entries after this sequence number when opening.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<u64>,
    /// Previous status cursor for snapshot. For release_reviewed, use the exact release_cursor from the reviewed checkpoint. Never retry with release_hold on failure.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
    /// Exact replacement title for rename.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}
impl ThreadArgs {
    pub fn request(self) -> serde_json::Result<Request> {
        let operation = serde_json::from_value(serde_json::to_value(self)?)?;
        Ok(Request::ChatThreads { operation })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatOpenArgs {
    /// How many of the session's last entries to return (default 200).
    pub limit: Option<usize>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatEventsArgs {
    /// The master switch: true lets Pons events wake the chat, false turns them all off.
    pub on: Option<bool>,
    /// Kinds to switch on: agent_finished, checks_failed, lane_ready, approval_needed, landed, queue_failed, task_status, or all.
    pub enable: Option<Vec<String>>,
    /// Kinds to switch off (same names, or all).
    pub disable: Option<Vec<String>>,
    /// Failure alerts' switch: a command failing inside a watched chat's running turn (the general chat's watched
    /// projects, this chat's agents) sends an event right away.
    pub failures: Option<bool>,
    /// At most one failure alert to this chat per this many seconds, whichever chat it watches failed (default 300);
    /// risky commands always alert.
    pub failure_every_secs: Option<u64>,
    /// Risky command patterns to add: words in order, a trailing * for a prefix (e.g. "deploy*", "terraform apply").
    pub risky_add: Option<Vec<String>>,
    /// Risky command patterns to take out.
    pub risky_remove: Option<Vec<String>>,
    /// Path inside the repo or one of its lanes, or "@general" for the general chat. Defaults to the directory the
    /// server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatTaskStopArgs {
    /// The task's id (pons_chat_status background_tasks), or the tool_use id of the call that started it.
    pub id: String,
    /// Who is stopping it: kind:name, a person. Defaults to $PONS_ACTOR, else the local user.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatStopArgs {
    /// true also drops queued messages (otherwise they run next).
    pub clear_queue: Option<bool>,
    /// true also stops the chat's background tasks (e.g. a dev server it
    /// started; see background_tasks in pons_chat_status).
    pub background: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionsArgs {
    /// true: the latest answered, dismissed and withdrawn ones too.
    pub all: Option<bool>,
    /// Path inside the repo, or "@general". Defaults to the chat this runs in, else the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionOptionArg {
    /// A few words, shown on a button (at most 80 characters).
    pub label: String,
    /// What choosing it means, if the label doesn't say.
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionArg {
    /// One short question that makes sense on its own, away from the message that asks it.
    pub question: String,
    /// What the owner needs to know to decide, in a sentence or two (plain text).
    pub context: Option<String>,
    /// Two to four options.
    pub options: Vec<DecisionOptionArg>,
    /// The label of the option you recommend.
    pub recommended: Option<String>,
    /// Why you recommend it, in a few words.
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionAddArgs {
    /// The decisions to record.
    pub decisions: Vec<DecisionArg>,
    /// Path inside the repo, or "@general". Inside a Pons chat it's always that chat.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionWithdrawArgs {
    /// The decisions' ids.
    pub ids: Vec<u64>,
    /// Why they no longer apply.
    pub reason: Option<String>,
    /// Path inside the repo, or "@general". Inside a Pons chat it's always that chat.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionMarkArgs {
    /// The decision's id.
    pub id: u64,
    /// What the person answered: the option's label, or their own words.
    pub answer: String,
    /// The person's message that answers it (its seq in pons_chat_log). Defaults to their latest one.
    /// In the general chat, for a project's decision: the message in the general chat.
    pub message: Option<u64>,
    /// Path inside the repo, or "@general". Inside a Pons chat it's always that chat, except that the
    /// general chat names a project here to mark that project's decision, answered in the general chat.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionAnswerArgs {
    /// The decision's id.
    pub id: u64,
    /// The chosen option's label (or its number, from 1).
    pub option: Option<String>,
    /// Or an explicit custom answer in the person's own words.
    pub text: Option<String>,
    /// Ask about this card without submitting a choice. Omit text and option.
    pub clarify: Option<String>,
    /// Stable ID for retries of this clarification. Required with clarify.
    pub request_id: Option<String>,
    /// Revision of the decision on the card. Required with clarify.
    pub expected_rev: Option<u64>,
    /// Who answers: human:<name>. Required unless $PONS_ACTOR names a person; never assumed.
    pub actor: Option<String>,
    /// Path inside the repo, or "@general".
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecisionDismissArgs {
    /// The decision's id.
    pub id: u64,
    /// Who dismisses it: human:<name>. Required unless $PONS_ACTOR names a person; never assumed.
    pub actor: Option<String>,
    /// Path inside the repo, or "@general".
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatUnsendArgs {
    /// The queued message's id (from pons_chat_send, or the queue in pons_chat_status).
    pub id: u64,
    /// Who is unsending: kind:name. Defaults to $PONS_ACTOR, else the local user. An agent can only unsend its own messages.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatAttachmentArgs {
    /// The message's id: the seq of its user entry in pons_chat_log.
    pub message: u64,
    /// Which attachment of the message, counting from 0. Defaults to 0.
    #[serde(default)]
    pub index: usize,
    /// true: the stored file (any type). Default: an image as a small thumbnail.
    #[serde(default)]
    pub full: bool,
    /// The thumbnail's longest edge in pixels (default 320, at most 1600).
    pub max: Option<u32>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatApprovalsArgs {
    /// true also lists recently answered, expired and cancelled approvals.
    pub all: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatRunArgs {
    /// The shell command, run with the person's login shell (`$SHELL -lc`).
    pub command: String,
    /// Run it in this lane's agent chat, in the lane's directory (default: the main chat, in the repo root).
    pub lane: Option<String>,
    /// Wait up to this long (at most 120000) for it to finish and return its output; default 0 (return at once).
    pub wait_ms: Option<u64>,
    /// The person running it as human:<name>. Defaults to the local user.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatRunIdArgs {
    /// The command's id (from pons_chat_run, or its `shell` entry in the transcript).
    pub id: u64,
    /// The lane whose agent chat ran it (default: the main chat).
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatRunOutputArgs {
    pub id: u64,
    pub lane: Option<String>,
    /// Read from this byte offset (next_offset of an earlier read); default: the last 1 MB.
    pub offset: Option<u64>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatModeArgs {
    /// "ask", "auto", "full" or "default" (follow the agent settings). Omit to read the current mode.
    pub mode: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatAnswerArgs {
    /// The approval's id (from pons_chat_approvals or the transcript).
    pub id: u64,
    /// "allow" or "deny".
    pub answer: String,
    /// With allow: also allow this tool from now on (for the chat's session, or the agent's lane).
    pub always: Option<bool>,
    /// A note for the run (e.g. why it was denied).
    pub message: Option<String>,
    /// The person answering as human:<name>. Defaults to the local user.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatReplyArgs {
    /// The question's id (an approval with category "question", from pons_chat_approvals).
    pub id: u64,
    /// The answers: question (its full text, header or 1-based number) -> answer (an option's label,
    /// several labels joined with ", " for a multiSelect question, or the person's own text).
    /// Every question needs one. Omit with dismiss.
    pub answers: Option<std::collections::BTreeMap<String, String>>,
    /// true declines the question without answering (the run hears the person didn't answer).
    pub dismiss: Option<bool>,
    /// A note for the run (with dismiss).
    pub message: Option<String>,
    /// The person answering as human:<name>. Defaults to the local user.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PermissionPromptArgs {
    /// The tool Claude Code wants to use.
    pub tool_name: String,
    /// The tool's input.
    #[serde(default)]
    pub input: serde_json::Value,
    /// Claude Code's id for the tool use.
    pub tool_use_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChatSessionArgs {
    /// The session number (from pons_chat_sessions).
    pub id: u64,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ServeRemoteArgs {
    /// Address to listen on, e.g. 127.0.0.1:7878 (default when turning on). Keep it on localhost.
    pub listen: Option<String>,
    /// true serves on this machine's Tailscale address instead (waits for Tailscale to come up;
    /// only tailnet peers and loopback may connect; device tokens still required).
    pub tailscale: Option<bool>,
    /// Port for tailscale mode (default 7878). Only with tailscale.
    pub port: Option<u16>,
    /// true turns remote access off.
    pub off: Option<bool>,
    /// Require Cloudflare Access: team domain, e.g. myteam.cloudflareaccess.com. Needs cf_aud.
    pub cf_team_domain: Option<String>,
    /// The Access application's audience (AUD) tag. Needs cf_team_domain.
    pub cf_aud: Option<String>,
    /// true stops requiring Cloudflare Access.
    pub no_cf_access: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceListArgs {
    /// Poll every device now instead of using the last poll.
    #[serde(default)]
    pub probe: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceCodeArgs {
    /// This host's URL as devices reach it (default: its tailnet URL).
    pub url: Option<String>,
    /// Pairing a machine is the owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceJoinArgs {
    /// Environment variable of the Pons MCP server holding the join code (never the code itself).
    pub code_env: String,
    /// A name for this machine (default: its hostname).
    pub name: Option<String>,
    /// This machine's ponsd URL as the host reaches it (default: its tailnet URL).
    pub url: Option<String>,
    /// Joining a host is the owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceAddSshArgs {
    /// An alias from ~/.ssh/config or user@host[:port]. Key auth through the owner's ssh agent only.
    pub target: String,
    /// A name for it (default: its hostname).
    pub name: Option<String>,
    /// Adding a machine is the owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceNameArgs {
    pub name: String,
    /// The owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceRenameArgs {
    pub name: String,
    pub new_name: String,
    /// The owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceLabelArgs {
    pub name: String,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
    /// The owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceRouteArgs {
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
    /// New preferred targets for checks (device names, label:<label> or local). Omit to only read.
    pub checks: Option<Vec<String>>,
    /// Remove the rule (checks run on this machine).
    #[serde(default)]
    pub clear: bool,
    /// Changing routing is the owner's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenCreateArgs {
    /// Device name, e.g. "phone". Approvals over remote are recorded as human:<name>.
    pub name: String,
    /// "read" (default), "write" or "admin".
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenImportArgs {
    /// Device name for the token, e.g. "owner".
    pub name: String,
    /// "read" (default), "write" or "admin".
    pub scope: Option<String>,
    /// Environment variable of the Pons MCP server holding the token (pons_ + 64 hex). Values are
    /// never accepted as tool arguments.
    pub from_env: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloudConnectArgs {
    /// The host's base URL: http://pons-cloud.<tailnet>.ts.net:7878 on Tailscale, or
    /// https://pons.example.com behind Cloudflare.
    pub url: String,
    /// A name for the host (default "cloud").
    pub host: Option<String>,
    /// Environment variable of the Pons MCP server holding the device token. The token itself is
    /// never accepted as a tool argument; if it isn't in the environment, ask the person to run
    /// `pons cloud connect <url>` or use the app's Settings.
    pub token_env: String,
    /// Cloudflare Access service token client id, when the host is behind Access.
    pub cf_client_id: Option<String>,
    /// Environment variable holding the Access service token's client secret.
    pub cf_secret_env: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloudHostArg {
    /// Which connected host (default: the only one, or "cloud").
    pub host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloudHostCloneArgs {
    /// The git URL for the host to clone (https, ssh or git@).
    pub url: String,
    /// Its name on the host (default: from the URL).
    pub name: Option<String>,
    pub host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloudCloneArgs {
    /// The repo's name on the host (see pons_cloud_repos).
    pub repo: String,
    /// Destination folder (default: a folder named after the repo beside the server's directory).
    pub dest: Option<String>,
    pub host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UserSetArgs {
    /// A token name, "email:<address>" (a Cloudflare Access identity) or "*" (everyone without an entry).
    pub principal: String,
    /// "viewer", "contributor", "maintainer" or "owner".
    pub role: String,
    /// Only in this repo (any path inside it). Omit for everywhere.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UserRemoveArgs {
    /// The principal whose entry to remove.
    pub principal: String,
    /// Remove the entry for this repo only. Omit for the global entry.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CanArgs {
    /// A token name, "email:<address>", "local" or "*".
    pub principal: String,
    /// read, write, agent-start, land, publish, approve, settings, secrets, tokens or shell.
    pub action: String,
    /// Check in this repo (per-repo overrides apply).
    pub repo: Option<String>,
    /// Cap by this token scope: "read", "write" or "admin" (default: the named token's own scope).
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentOptionsArgs {
    /// Path inside a repo: include its override (.pons/agents.toml). Defaults to the
    /// directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentConfigSetArgs {
    /// Dotted key: soft_cap, soft_cap_mode, orchestrator.{subscription,model,effort},
    /// subscriptions.<claude|codex>.{enabled,roles,models,default_model,default_effort,max_concurrent},
    /// presets.<name>.{subscription,model,effort,description},
    /// progress.{show_after_secs,refresh_secs,stalled_after_secs,notify}. approval_mode, progress and sandbox
    /// are the owner's: refused from a chat or an agent.
    pub key: String,
    /// The value. Lists (roles, models) are comma-separated; empty clears a model or effort.
    pub value: String,
    /// Change only this repo's override (<repo>/.pons/agents.toml), not ~/.pons/agents.toml.
    pub here: Option<bool>,
    /// Path inside the repo (with `here`). Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentConfigUnsetArgs {
    /// Dotted key to remove (back to the default); presets.<name> removes a preset.
    pub key: String,
    /// Change only this repo's override, not ~/.pons/agents.toml.
    pub here: Option<bool>,
    /// Path inside the repo (with `here`). Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiskGuardArgs {
    /// true works out what finished lanes' build output would free now, even where free space is fine
    /// (otherwise only on volumes below the warning line).
    #[serde(default)]
    pub reclaimable: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiskGuardSetArgs {
    /// true switches the guard on, false off. Omit to keep.
    pub enabled: Option<bool>,
    /// Warn below this percentage of the volume free (0 leaves it out). Omit to keep.
    pub warn_percent: Option<f64>,
    /// Warn below this many GB free (0 leaves it out). Omit to keep.
    pub warn_gb: Option<f64>,
    /// Clean finished lanes below this percentage free (0 leaves it out). Omit to keep.
    pub act_percent: Option<f64>,
    /// Clean finished lanes below this many GB free (0 leaves it out). Omit to keep.
    pub act_gb: Option<f64>,
    /// true goes back to the default thresholds (15% or 30 GB, 8% or 15 GB) and on.
    #[serde(default)]
    pub reset: bool,
    /// Let agents start for this many minutes even below the action line.
    pub allow_starts_minutes: Option<u64>,
    /// true ends that override.
    #[serde(default)]
    pub end_override: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NotifySetArgs {
    /// agent_finished, checks_failed, lane_ready, approval_needed, landed, queue_failed, task_status,
    /// chat_reply, chat_approval, trunk_red, lanes_overlap or disk_space.
    pub kind: String,
    /// true switches it on, false off.
    pub enabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NotifyTestArgs {
    /// The kind to sample (default agent_finished).
    pub kind: Option<String>,
    /// true builds the notification without showing it.
    pub dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrunkStatusArgs {
    /// true looks at GitHub now (and raises the alert if trunk just went red); default false
    /// shows the last recorded state.
    pub check: Option<bool>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrunkAlertsArgs {
    /// How many, newest first (default 20).
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrunkProposeArgs {
    /// A suspect's sha, change id, lane or #PR (default: the likely culprit).
    pub target: Option<String>,
    /// Why this one (shown to the owner).
    pub reason: Option<String>,
    /// Who proposes: agent:<name>@<model>. Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrunkRevertArgs {
    /// A suspect's sha, change id, lane or #PR, or any trunk commit's sha (default: the culprit).
    pub target: Option<String>,
    /// Sync, test and land only if the checks pass (default true).
    pub test: Option<bool>,
    /// Publish after landing (default true).
    pub publish: Option<bool>,
    /// Reverting trunk is the owner's decision: set only on a human's click in an app.
    pub confirm_human: bool,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PushRemoveArgs {
    /// Phone id from pons_remote_push_list.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenRevokeArgs {
    /// Token id from pons_remote_token_list (or its name, when unique).
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenRenameArgs {
    /// Token id from pons_remote_token_list (or its name, when unique).
    pub id: String,
    /// The new device name: 1-64 letters, digits, '-', '_' or '.'.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenScopeArgs {
    /// Token id from pons_remote_token_list (or its name, when unique).
    pub id: String,
    /// read, write or admin.
    pub scope: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DescribeArgs {
    /// Lane name.
    pub lane: String,
    /// The new intent for the lane's current change.
    pub intent: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LandArgs {
    /// Lane name.
    pub lane: String,
    /// Sync onto trunk and run the checks in pons.toml first; land only if they all pass.
    pub test: Option<bool>,
    /// Secret-scan findings that are false positives, as "file:line" (or a whole file).
    /// The main chat and agents can't waive them: the owner is asked.
    pub allow_secrets: Option<Vec<String>>,
    /// Land although the lane has edits under frozen paths (`frozen_edits` in pons_status: paths that differ
    /// only by case, on a file system that ignores case), without them. The owner's call: refused within a
    /// chat or agent run.
    pub drop_frozen_edits: Option<bool>,
    /// Start a fixer agent in the lane when landing stops (it never lands): if the lane conflicts with trunk,
    /// one that resolves the conflicts with both sides' intents and diffs; with test=true, also one that fixes
    /// failing checks.
    pub fix: Option<bool>,
    /// Fixer agent, "claude" or "codex" (default: [fix] in pons.toml, else claude).
    pub agent: Option<String>,
    /// Fixer model (default: [fix] in pons.toml).
    pub model: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OverlapsArgs {
    /// Only pairs that include this lane. Omit for every pair of open lanes.
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConflictsArgs {
    /// Lane name.
    pub lane: String,
    /// Start a fixer agent in the lane that resolves the conflicts (it never lands).
    pub fix: Option<bool>,
    /// Fixer agent, "claude" or "codex" (default: [fix] in pons.toml, else claude).
    pub agent: Option<String>,
    /// Fixer model (default: [fix] in pons.toml).
    pub model: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TestArgs {
    /// Lane name.
    pub lane: String,
    /// If a check fails, start a fixer agent in the lane with the failures (it never lands).
    pub fix: Option<bool>,
    /// Fixer agent, "claude" or "codex" (default: [fix] in pons.toml, else claude).
    pub agent: Option<String>,
    /// Fixer model (default: [fix] in pons.toml).
    pub model: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CostArgs {
    /// Only this lane.
    pub lane: Option<String>,
    /// Only runs started in the last this many days.
    pub since_days: Option<u32>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AskArgs {
    /// The question about the code, e.g. "why does the token refresh retry three times?".
    pub question: String,
    /// Ask about this lane's current change instead of trunk.
    pub lane: Option<String>,
    /// "claude" (default) or "codex", for the answering agent.
    pub agent: Option<String>,
    pub model: Option<String>,
    /// Return only the gathered context (files, changes, landings) without running an agent.
    /// Agents that can reason over the context themselves usually want this.
    pub context_only: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WhyArgs {
    /// File path relative to the repo root (also the lane root), e.g. src/main.rs.
    pub path: String,
    /// One line to explain (1-based). Omit for the whole file.
    pub line: Option<usize>,
    /// Look at this lane's current change, including unlanded edits. Omit for trunk.
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InitArgs {
    /// Directory to start managing with Pons (runs `git init` if needed).
    /// Defaults to the directory the server started in.
    pub path: Option<String>,
    /// Where lane working copies go (default: ~/.pons/lanes/<repo id>).
    pub lanes_dir: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloneArgs {
    /// The git repository's URL (https or ssh) or a local path.
    pub url: String,
    /// Where to clone to. Relative paths are from the directory the server
    /// started in; default: a folder named after the repo, beside that directory.
    pub dest: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateArgs {
    /// The folder to make (must not exist yet, or be empty). Relative paths are
    /// from the directory the server started in.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoAddArgs {
    /// Any path inside the Pons repo (or one of its lanes).
    pub path: String,
    /// Display name (default: the directory name).
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretSetArgs {
    /// Secret name, as an environment variable name (e.g. STRIPE_KEY).
    pub name: String,
    /// Read the value from this environment variable of the Pons MCP server. Preferred: the value
    /// never appears in the conversation.
    pub from_env: Option<String>,
    /// The value itself. Refused unless allow_inline=true, because tool arguments are kept in
    /// transcripts. Prefer from_env, or ask the person to run `pons secret set NAME` themselves.
    pub value: Option<String>,
    /// Accept `value` even though the transcript will contain it.
    #[serde(default)]
    pub allow_inline: bool,
    /// Make it available everywhere (default for a new secret: only the repo).
    #[serde(default)]
    pub global: bool,
    pub description: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountAddArgs {
    /// Account id (default: the GitHub login, lowercased).
    pub id: Option<String>,
    /// Commit author and committer name.
    pub name: Option<String>,
    /// Commit author and committer email.
    pub email: Option<String>,
    /// GitHub login.
    pub login: Option<String>,
    /// GitHub host (default github.com).
    pub host: Option<String>,
    /// Private key path for SSH remotes.
    pub ssh_key: Option<String>,
    pub label: Option<String>,
    /// Read the token from this environment variable of the Pons MCP server. Tokens are never
    /// accepted as tool arguments (transcripts keep them); ask the person to run
    /// `pons account add --token-stdin`, `pons account import-gh` or `pons account login`.
    pub token_from_env: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountImportGhArgs {
    /// The gh login to import (default: gh's active login).
    pub user: Option<String>,
    pub id: Option<String>,
    pub host: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountHostArg {
    /// GitHub host (default github.com).
    pub host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountLoginStartArgs {
    pub id: Option<String>,
    pub host: Option<String>,
    pub label: Option<String>,
    /// A GitHub OAuth app's client id (default: the configured one).
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountLoginPollArgs {
    /// From pons_account_login_start.
    pub login_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountIdArg {
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountDefaultArgs {
    /// Make this account the default. Omit both fields to show the default.
    pub id: Option<String>,
    /// Remove the default (unassigned repos use the global git setup).
    #[serde(default)]
    pub clear: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AccountUseArgs {
    /// Account id, or `system` for the global git and gh setup.
    pub account: Option<String>,
    /// Go back to the default account.
    #[serde(default)]
    pub clear: bool,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretRotateArgs {
    pub name: String,
    /// Read the new value from this environment variable of the Pons MCP server.
    pub from_env: Option<String>,
    /// The new value. Refused unless allow_inline=true (transcripts keep tool arguments).
    pub value: Option<String>,
    #[serde(default)]
    pub allow_inline: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretNameArg {
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretGrantArgs {
    pub name: String,
    /// agent:claude, agent:codex, agent:<name>@<model>, lane:<name> or all-agents.
    pub selector: String,
    /// Grants are a person's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretRevokeArgs {
    pub name: String,
    /// The grant to remove, as listed by pons_secret_list.
    pub selector: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpConnectionAddArgs {
    /// Its name: lowercase letters, digits and '-'. Chats and agents see its tools as <name>__<tool> on Pons's own server.
    pub name: String,
    /// The server's https:// address.
    pub url: String,
    /// secret:<NAME> (a bearer token kept as the Pons secret NAME) or oauth (the owner signs in in the browser: pons_mcp_connection_sign_in).
    pub auth: String,
    /// Only "http" (Streamable HTTP) for now.
    pub transport: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorsArgs {
    /// Check every server's status now with the CLIs' own `mcp list` (a few seconds). Default:
    /// the status last checked.
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorAddArgs {
    /// The server's name: letters, digits, '_' and '-'.
    pub name: String,
    /// The server's https:// address (Streamable HTTP).
    pub url: String,
    /// "claude" and/or "codex" (default: every installed one).
    pub clients: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorRemoveArgs {
    pub name: String,
    /// "claude" or "codex" (default: every CLI that has it in user or local scope).
    pub client: Option<String>,
    /// "user" or "local", when a CLI has the name in more than one (pons_connectors lists each).
    pub scope: Option<String>,
    /// For a Claude Code server of one project (local scope): that project's path.
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorSigninArgs {
    /// The server's name, as pons_connectors lists it.
    pub name: String,
    /// Why you need it, in one line: the owner reads it on the card.
    pub reason: String,
    /// "claude" and/or "codex" (default: every CLI that has the server).
    pub clients: Option<Vec<String>>,
    /// Ask in this lane's agent chat (default: the chat or lane this run is in).
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
    /// Who asks; a run is always itself.
    pub actor: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpConnectionNameArg {
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpConnectionSignInArgs {
    pub name: String,
    /// Open the sign-in page in this machine's browser (default true).
    pub open: Option<bool>,
    /// Signing in is a person's: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpConnectionStatusArgs {
    pub name: String,
    /// Path inside the repo to say whether it may use the connection. Defaults to the directory the server started in.
    pub repo: Option<String>,
    /// Also ask its server (through ponsd) whether it answers and how many tools it offers. The owner's: refused for chats and agents.
    #[serde(default)]
    pub check: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpConnectionAccessArgs {
    pub name: String,
    /// Path inside the repo whose chats and agents it's about. Defaults to the directory the server started in.
    pub repo: Option<String>,
    /// Every repo instead of one.
    #[serde(default)]
    pub all: bool,
    /// Access is a person's decision: set only on a human's click in an app.
    #[serde(default)]
    pub confirm_human: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretImportEnvArgs {
    /// Path to the .env file (relative to the server's directory).
    pub path: String,
    /// Replace the file's values with pons-secret:<NAME> references. Without it the file is untouched.
    #[serde(default)]
    pub replace: bool,
    /// Make the secrets available everywhere (default: the repo holding the file).
    #[serde(default)]
    pub global: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretAskArgs {
    /// The environment variable name the command will use, e.g. STRIPE_TEST_KEY.
    pub name: String,
    /// Why you need it, in one line: the owner reads it on the card.
    pub reason: String,
    /// Who may use it: "chat" (this chat, the default in a main chat), "lane" (this lane's
    /// agents, the default for a lane agent) or "project". The owner chooses in the end.
    pub scope: Option<String>,
    /// Ask in this lane's agent chat (default: the chat or lane this run is in).
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
    /// Who asks; a run is always itself.
    pub actor: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretRequestsArgs {
    /// A lane's agent chat (default: the chat this run is in, else the main chat).
    pub lane: Option<String>,
    /// Every chat of the repo.
    #[serde(default)]
    pub all: bool,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretFillArgs {
    /// The request's id (its card's #).
    pub id: u64,
    /// Read the value from this environment variable of the Pons MCP server. Preferred: the value
    /// never appears in the conversation.
    pub from_env: Option<String>,
    /// The value itself. Refused unless allow_inline=true, because tool arguments are kept in
    /// transcripts. The app's card is the way to fill one in.
    pub value: Option<String>,
    /// Accept `value` even though the transcript will contain it.
    #[serde(default)]
    pub allow_inline: bool,
    /// Who may use it: "chat", "lane" or "project" (default: what was asked for).
    pub scope: Option<String>,
    /// How long it lasts: "once", "1h", "24h" (default) or "until-deleted".
    pub expires: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretRequestIdArgs {
    /// The request's id (its card's #).
    pub id: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SecretRunArgs {
    /// The command and its arguments, e.g. ["npm", "run", "deploy"]. A secret is $NAME in its
    /// environment: to use it in an argument, run a shell, e.g. ["sh", "-c", "curl -H \"Authorization: Bearer $API_TOKEN\" …"].
    pub command: Vec<String>,
    /// Secrets the owner saved from this chat's request cards (pons_secret_ask), by name. Each
    /// must have been saved for this chat, lane or project; a one-use secret is spent.
    pub secrets: Option<Vec<String>>,
    /// Match lane:<name> grants for this lane.
    pub lane: Option<String>,
    /// Stop the command after this many seconds (default 600).
    pub timeout_secs: Option<u64>,
    /// Directory to run in. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentStartArgs {
    /// Local owner only. Bind a new, exclusively scoped worker to this
    /// independent conversation on the exact registered checkout.
    pub thread_id: Option<String>,
    /// Name for the new lane the agent works in.
    pub lane: String,
    /// What the agent should do. The lane's intent is the task, or for a long or multi-line
    /// one its first sentence. May be omitted with `issue`.
    pub task: Option<String>,
    /// Work on this issue ("42", "#42" or "L3"): the agent's prompt gets its title and body,
    /// and the lane is linked to it.
    pub issue: Option<String>,
    /// The subscription: "claude" or "codex". Omit to let Pons balance across the
    /// allowed ones (see pons_agent_options).
    pub agent: Option<String>,
    /// Same as `agent`; give one or the other.
    pub subscription: Option<String>,
    /// Model, from the subscription's models in pons_agent_options. Omit for its default.
    pub model: Option<String>,
    /// low, medium, high, xhigh or max. Pick per job: low for lookups and simple edits,
    /// high or max for hard bugs and architecture. Omit for the subscription's default.
    pub effort: Option<String>,
    /// A named preset from the agent settings; fills in what you don't give.
    pub preset: Option<String>,
    /// orchestrator, coordinator or worker (default worker); or, for the lane's agent
    /// queue, the step's role recorded on the run: "coder", "tester", "reviewer" or any
    /// other word (runs as a worker).
    pub role: Option<String>,
    /// Path globs the agent's lane may change. Omit for no limit.
    pub scope: Option<Vec<String>>,
    /// Make the scope a lock between lanes.
    pub exclusive: Option<bool>,
    /// If an agent is running in the lane, queue this one to start when it (and its
    /// follow-ups) finish; the lane may already exist. Returns {queued, run, item, position}.
    pub queue: Option<bool>,
    /// The tier to run at (a name, recorded on the run).
    pub tier: Option<String>,
    /// If this step fails, start the next queued agent anyway (default: a failure pauses the queue).
    pub continue_on_failure: Option<bool>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentQueueArgs {
    /// Lane name.
    pub lane: String,
    /// Restart a queue paused by a failed step.
    pub resume: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentUnqueueArgs {
    /// Lane name.
    pub lane: String,
    /// The queued agent's id ("q2" or "2", from pons_agent_queue).
    pub id: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PreviewStartArgs {
    /// The lane whose dev server to run.
    pub lane: String,
    /// Shell command to run instead of the configured one ([preview] run in the lane's pons.toml,
    /// else package.json's dev script). The port is in $PORT.
    pub command: Option<String>,
    /// Seconds to wait for the server to answer (default 60).
    pub timeout_secs: Option<u64>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PreviewListArgs {
    /// List previews in every repo, not just this one.
    pub all: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PreviewLogsArgs {
    /// Lane name.
    pub lane: String,
    /// How much of the end of the output to return, in KB (default 64).
    pub kb: Option<usize>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentListArgs {
    /// Limit to this repo (any path inside it). Omit for all repos.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PushArgs {
    /// Save this lane's work to `pons/wip/<lane>` on the remote instead of pushing trunk.
    pub lane: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeployArgs {
    /// The deploy shell command to set, e.g. "./scripts/deploy.sh". Omit to just show.
    pub set: Option<String>,
    /// true removes the deploy command.
    #[serde(default)]
    pub clear: bool,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneCleanArgs {
    /// The lane to clean. Omit with finished=true for every finished lane.
    pub lane: Option<String>,
    /// Every lane that landed and has nothing unlanded left.
    #[serde(default)]
    pub finished: bool,
    /// Only report what would be deleted and how much.
    #[serde(default)]
    pub dry_run: bool,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StorageArgs {
    /// Measure again now and wait for it (can take minutes on big build folders). Omit for the last measurement.
    #[serde(default)]
    pub refresh: bool,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneCostArgs {
    /// The lane to measure. Omit for every lane.
    pub lane: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneCleanupArgs {
    /// true to clean finished lanes automatically, false to only clean by hand. Omit to keep.
    pub enabled: Option<bool>,
    /// Build output rules as <folder>/<entry> (e.g. target/debug, target/*-*/release, node_modules/*[package.json]): the folder name matches at any depth and only the entry inside it is deleted, never the folder. Omit to keep; [] deletes nothing.
    pub paths: Option<Vec<String>>,
    /// true goes back to the default list.
    #[serde(default)]
    pub reset: bool,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BuildCacheArgs {
    /// true to share Cargo build output between lanes, false to stop and delete what the cache holds. Omit to just show. The owner's setting.
    pub enabled: Option<bool>,
    /// The most each part (the seed, sccache's folder) may hold, in GB. Omit to keep. The owner's setting.
    pub max_gb: Option<u64>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneCloneArgs {
    /// true to make new lanes copy-on-write clones of the main checkout, false for full checkouts. Omit to just show.
    pub enabled: Option<bool>,
    /// Top-level folders to leave out of clones (e.g. ["target"]). Omit to keep; [] clears.
    pub skip: Option<Vec<String>>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UnlandArgs {
    /// The lane the change was landed from.
    pub lane: String,
    /// The landed change id (default: the lane's most recent landing).
    pub change_id: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AddRemoteArgs {
    /// The remote's URL, e.g. git@github.com:me/repo.git.
    pub url: String,
    /// The remote's name (default: origin).
    pub name: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AuthorityArgs {
    /// "git" (the remote is the source of truth) or "local" (Pons is). Omit to just show the status.
    pub set: Option<String>,
    /// Which git remote to sync with (default: origin).
    pub remote: Option<String>,
    /// How landings reach the remote under git authority: "push" (push trunk on every land) or
    /// "pr" (land locally; pons_publish sends landings through pull requests). Omit to keep.
    pub land_via: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PublishArgs {
    /// Only report what's waiting to be published, without contacting GitHub.
    pub status: Option<bool>,
    /// Keep polling CI until everything is published or something fails (default false:
    /// go as far as possible without waiting and return).
    pub wait: Option<bool>,
    /// With wait: give up after this many seconds (default 1800).
    pub timeout_secs: Option<u64>,
    /// The most landings one pull request carries (default 10); 1 publishes each landing in its own
    /// pull request.
    pub batch: Option<usize>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoRemoveArgs {
    /// The repo's path, as listed by pons_repos.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LibraryListArgs {
    /// Only this kind: "mcp", "skill", "agent", "rule" or "profile".
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LibraryAddArgs {
    /// "mcp", "skill", "agent" or "rule".
    pub kind: String,
    /// Name in the library.
    pub name: String,
    /// File or directory to import from (relative to the server's directory): a .mcp.json,
    /// ~/.claude.json or Codex config.toml for mcp; a skill directory; an agent .md file; a
    /// markdown file for rule; or a repo holding any of these.
    pub from: String,
    /// What to take from the source when it differs from name: the MCP server, skill or agent
    /// name, or a rule's section heading (default: the whole file).
    pub entry: Option<String>,
    /// Replace an existing library asset.
    pub force: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LibraryRefArgs {
    /// kind:name, e.g. "mcp:github", "skill:deploy", "profile:rust".
    pub reference: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProfileNewArgs {
    pub name: String,
    /// Assets it includes, as kind:name (profiles may include profiles).
    pub include: Vec<String>,
    pub description: Option<String>,
    /// Replace an existing profile.
    pub force: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProfileEditArgs {
    pub name: String,
    /// References to add.
    pub add: Option<Vec<String>>,
    /// References to remove.
    pub remove: Option<Vec<String>>,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AssetsInheritArgs {
    /// References to inherit, e.g. ["profile:rust", "mcp:github"].
    pub add: Option<Vec<String>>,
    /// References to stop inheriting.
    pub remove: Option<Vec<String>>,
    /// Inherited assets to leave out (also ones that come from a profile).
    pub disable: Option<Vec<String>>,
    /// Undo disable.
    pub enable: Option<Vec<String>>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AssetsApplyArgs {
    /// "claude", "codex" or "all" (default: the repo's tools, else the last apply's, else all).
    pub tool: Option<String>,
    /// Only report what would change, with diffs.
    pub dry_run: Option<bool>,
    /// Replace the user's own same-named MCP servers, skills and agents.
    pub force: Option<bool>,
    /// References to inherit first (saved in .pons/assets.toml unless dry_run).
    pub inherit: Option<Vec<String>>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UndoArgs {
    /// Lane name.
    pub lane: String,
    /// Commit id (or prefix) of the checkpoint to restore, from pons_checkpoints. Omit to go back one state.
    pub to: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteArgs {
    /// Lane name.
    pub lane: String,
    /// The new note: what's done, what's next, gotchas. Omit to read the current note.
    pub text: Option<String>,
    /// true to remove the note.
    pub clear: Option<bool>,
    /// Who is writing: agent:<name>@<model>. Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetNewArgs {
    /// Set name, also the lane name in every repo: letters, digits, '-', '_' or '.'.
    pub name: String,
    /// What the change is for, across all repos, in one line.
    pub intent: String,
    /// Registered repo names (from pons_repos) or paths; at least two.
    pub repos: Vec<String>,
    /// Who is working: agent:<name>@<model>. Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Link or id of the conversation driving this work. Defaults to $PONS_THREAD.
    pub thread: Option<String>,
    /// Path globs every lane may change. Omit for no limit.
    pub scope: Option<Vec<String>>,
    /// Make the scope a lock in each repo.
    pub exclusive: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetAttachArgs {
    /// Set id or name.
    pub set: String,
    /// Registered repo name or path.
    pub repo: String,
    /// The lane to attach (default: the set's name).
    pub lane: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetDetachArgs {
    /// Set id or name.
    pub set: String,
    /// Registered repo name or path of the member to take out.
    pub repo: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetArg {
    /// Set id or name, from pons_set_list.
    pub set: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetLandArgs {
    /// Set id or name.
    pub set: String,
    /// PR mode: open the pull requests now and cross-link them (default true).
    pub publish: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskNewArgs {
    /// What the task is for.
    pub goal: String,
    /// The root's own lane (attached if it exists, else created), for work the caller does itself.
    pub lane: Option<String>,
    /// Task-level steps once the sub-tasks are done, in order: "tester", "reviewer". Omit for a small task.
    pub steps: Option<Vec<String>>,
    /// Attempts per problem in this tree (default 2).
    pub max_attempts: Option<u32>,
    /// Soft cap on concurrent agents while this tree runs (warns, never refuses).
    pub max_agents: Option<u32>,
    /// Path globs the tree's lanes may change.
    pub scope: Option<Vec<String>>,
    /// Who is creating it: kind:name[@model]. Defaults to $PONS_ACTOR.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SubTaskArg {
    /// The sub-task's goal.
    pub goal: String,
    /// A coordinator (splits its sub-task across its own workers) instead of a worker. Only under a root task.
    pub coordinator: Option<bool>,
    /// Lane name (default: the sub-task's id).
    pub lane: Option<String>,
    /// Path globs its lane may change (default: the parent's scope).
    pub scope: Option<Vec<String>>,
    /// A coordinator's task-level steps: "tester", "reviewer".
    pub steps: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskSplitArgs {
    /// The task to split, e.g. "t1".
    pub task: String,
    /// The sub-tasks: one agent and lane each.
    pub tasks: Vec<SubTaskArg>,
    /// "claude" or "codex"; omitted: the agent settings pick one per sub-task (with model and effort for its role).
    pub agent: Option<String>,
    pub model: Option<String>,
    /// low, medium, high, xhigh or max; omitted: the agent settings' default. Pick per job (low for simple, high for hard).
    pub effort: Option<String>,
    /// A tier label, recorded on the sub-tasks and their runs (agent settings presets pick models).
    pub tier: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskArg {
    /// Task id, e.g. "t3".
    pub task: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskStepArgs {
    /// Task id, e.g. "t1".
    pub task: String,
    /// The step to start: "tester" or "reviewer" (default: the next one).
    pub role: Option<String>,
    /// Instead of starting a step, mark the task "done" or "failed" (e.g. work you did yourself, or a step's verdict).
    pub mark: Option<String>,
    /// Why (with mark), or extra instructions for the step agent.
    pub note: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// low, medium, high, xhigh or max for the step agent.
    pub effort: Option<String>,
    pub tier: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskRetryArgs {
    /// Task id of the failed worker, e.g. "t3".
    pub task: String,
    /// What failed, for the fresh agent (default: the recorded failure, its last answer and handoff note).
    pub reason: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// low, medium, high, xhigh or max for the new attempt (a retry may deserve more).
    pub effort: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskLandArgs {
    /// Task id, e.g. "t1".
    pub task: String,
    /// PR mode: open the pull request now (default true).
    pub publish: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskRemoveArgs {
    /// Task id, e.g. "t1".
    pub task: String,
    /// Also stop the subtree's running agents.
    pub stop: Option<bool>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueueAddArgs {
    /// Lanes to queue, in landing order.
    pub lanes: Vec<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IssueNewArgs {
    pub title: String,
    /// Markdown body: what and why.
    pub body: Option<String>,
    /// Labels, e.g. ["P1: high", "area: engine"].
    pub labels: Option<Vec<String>>,
    pub milestone: Option<String>,
    /// GitHub login to assign.
    pub assignee: Option<String>,
    /// Who opens it: agent:<name>@<model>. Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IssueListArgs {
    /// "open" (default), "closed" or "all".
    pub state: Option<String>,
    /// Only issues with this label.
    pub label: Option<String>,
    /// Only issues in this milestone.
    pub milestone: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IssueArg {
    /// "42" or "#42" (GitHub number) or "L3" (local issue not on GitHub yet).
    pub issue: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IssueEditArgs {
    /// "42", "#42" or "L3".
    pub issue: String,
    pub title: Option<String>,
    pub body: Option<String>,
    pub add_labels: Option<Vec<String>>,
    pub remove_labels: Option<Vec<String>>,
    /// Set the milestone ("" removes it).
    pub milestone: Option<String>,
    /// Set the assignee ("" removes it).
    pub assignee: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IssueCommentArgs {
    /// "42", "#42" or "L3".
    pub issue: String,
    /// The comment (markdown).
    pub body: String,
    /// Who is commenting: agent:<name>@<model>. Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IssueCloseArgs {
    /// "42", "#42" or "L3".
    pub issue: String,
    /// Optional closing comment, e.g. why or what fixed it.
    pub comment: Option<String>,
    /// Who is closing: agent:<name>@<model>. Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LogArgs {
    /// How many landings to return (default 20).
    pub limit: Option<usize>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

fn independent_chat() -> bool {
    std::env::var_os("PONS_CHAT")
        .is_some_and(|root| pons_api::chat::threads::workspace(Path::new(&root)))
}

// Enforce the narrow independent-chat schema even for clients that
// bypass tools/list. A cursor is only an equality hint, never a selector.
fn project_revision(
    args: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<&str>, String> {
    if args.get("op").and_then(|v| v.as_str()) != Some("project_check")
        || args
            .keys()
            .any(|k| !matches!(k.as_str(), "op" | "expected_revision"))
    {
        return Err("project check cannot select a target or action".into());
    }
    args.get("expected_revision")
        .map(|v| {
            v.as_str()
                .filter(|s| {
                    matches!(s.len(), 40 | 64)
                        && s.bytes().all(|b| b.is_ascii_hexdigit())
                        && !s.bytes().all(|b| b == b'0')
                })
                .ok_or("expected a full Git revision".into())
        })
        .transpose()
}

#[test]
fn project_checks_have_no_target_or_command_override() {
    use serde_json::json;
    let parse = |v: serde_json::Value| {
        project_revision(v.as_object().unwrap()).map(|v| v.map(str::to_owned))
    };
    assert_eq!(parse(json!({"op":"project_check"})), Ok(None));
    for key in [
        "repo",
        "thread_id",
        "task",
        "command",
        "scope",
        "cursor",
        "expected_revision",
    ] {
        assert!(parse(json!({"op":"project_check",(key):"other"})).is_err());
    }
}

fn snapshot_cursor(
    args: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<Option<&str>, String> {
    let args = args.ok_or("expected a snapshot request")?;
    if args.get("op").and_then(|v| v.as_str()) != Some("snapshot")
        || args.keys().any(|k| !matches!(k.as_str(), "op" | "cursor"))
    {
        return Err("only the current conversation snapshot is available".into());
    }
    let Some(cursor) = args.get("cursor") else {
        return Ok(None);
    };
    let cursor = cursor
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or("invalid snapshot cursor")?;
    Ok(Some(cursor))
}

#[test]
fn snapshot_cursor_rejects_scope_overrides_and_malformed_values() {
    use serde_json::json;
    let valid = "a".repeat(64);
    assert_eq!(
        snapshot_cursor(json!({"op":"snapshot"}).as_object()),
        Ok(None)
    );
    assert_eq!(
        snapshot_cursor(json!({"op":"snapshot","cursor":valid}).as_object()),
        Ok(Some(valid.as_str()))
    );
    for bad in [
        json!({"op":"snapshot","cursor":valid,"thread_id":"other"}),
        json!({"op":"snapshot","repo":"other"}),
        json!({"op":"open","cursor":valid}),
        json!({"op":"snapshot","cursor":null}),
        json!({"op":"snapshot","cursor":"a".repeat(65)}),
        json!({"op":"snapshot","cursor":"x".repeat(64)}),
    ] {
        assert!(snapshot_cursor(bad.as_object()).is_err());
    }
}

#[tool_router]
impl PonsMcp {
    pub fn new(default_repo: PathBuf) -> Self {
        Self {
            default_repo,
            enforcement: None,
            tool_router: Self::tool_router(),
        }
    }

    fn repo(&self, repo: Option<String>) -> PathBuf {
        repo.map(PathBuf::from)
            .unwrap_or_else(|| self.default_repo.clone())
    }

    fn reply<T: serde::Serialize>(result: Result<T, String>) -> Result<CallToolResult, McpError> {
        match result {
            Ok(value) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&value).unwrap_or_else(|e| e.to_string()),
            )])),
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    async fn run(
        &self,
        repo: Option<String>,
        request: Request,
    ) -> Result<CallToolResult, McpError> {
        match dispatch(&self.repo(repo), request).await {
            Ok(value) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            )])),
            // Errors a model can act on (conflicts, bad names) are tool errors, not protocol errors.
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    fn orchestrator(&self) -> Result<&pons_api::chat::tool_policy::Enforcement, McpError> {
        self.enforcement
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .ok_or_else(|| {
                McpError::invalid_params("Available only to Pons GPT orchestrators", None)
            })
    }

    #[tool(
        description = "GPT orchestrator: directly create or edit a text file in a lane you created this session, or in General's own workspace. No worker required. For edits, old must match once."
    )]
    async fn pons_edit(
        &self,
        Parameters(a): Parameters<DirectEdit>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            self.orchestrator()?
                .edit(a.lane.as_deref(), &a.path, a.old.as_deref(), &a.text)
                .await,
        )
    }

    #[tool(
        description = "GPT orchestrator: ask the person a blocking question on a Pons card. Supply choices or leave options empty for free text. Do not request secrets."
    )]
    async fn pons_question(
        &self,
        Parameters(a): Parameters<QuestionCard>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            self.orchestrator()?
                .question(
                    a.question,
                    a.options.unwrap_or_default(),
                    a.multiple.unwrap_or(false),
                )
                .await,
        )
    }

    #[tool(
        description = "GPT orchestrator: start a read-only, offline background shell command on macOS. Returns its id immediately. Output streams in chat. Use pons_background_output to inspect or stop it."
    )]
    async fn pons_background(
        &self,
        Parameters(a): Parameters<BackgroundCommand>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            self.orchestrator()?
                .background(a.lane.as_deref(), &a.command)
                .await,
        )
    }

    #[tool(
        description = "GPT orchestrator: read output and status of your own background command by id, or stop it with stop=true."
    )]
    async fn pons_background_output(
        &self,
        Parameters(a): Parameters<BackgroundControl>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            self.orchestrator()?
                .background_output(a.id, a.stop.unwrap_or(false)),
        )
    }

    #[tool(
        description = "List lanes with their changed files, conflicts and whether they're behind trunk."
    )]
    async fn pons_lanes(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Lanes).await
    }

    #[tool(
        description = "Create a lane: an isolated working directory starting from trunk, for one change. \
Returns the lane's path; do all edits there. A non-empty frozen_paths lists trunk paths that differ only by case, on a \
file system that ignores case: they and everything under them can't be changed in this lane (edit them on a case-sensitive one)."
    )]
    async fn pons_lane_new(
        &self,
        Parameters(args): Parameters<LaneNewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let actor = args
            .actor
            .or_else(|| std::env::var("PONS_ACTOR").ok())
            .unwrap_or_else(|| "agent:unknown".to_owned());
        if let Err(e) = actor.parse::<Actor>() {
            return Err(McpError::invalid_params(e.0, None));
        }
        let thread = args.thread.or_else(pons_core::thread_from_env);
        self.run(
            args.repo,
            Request::LaneNew {
                name: args.name,
                intent: args.intent.unwrap_or_default(),
                actor,
                thread,
                scope: args.scope.unwrap_or_default(),
                exclusive: args.exclusive.unwrap_or(false),
                issue: args.issue,
            },
        )
        .await
    }

    #[tool(
        description = "Show or change the paths a lane may change (its scope). set replaces the globs, clear removes the scope, \
exclusive=true makes it a lock no other lane's exclusive scope may overlap. Files outside the scope are read-only in the lane \
and changes to them can't land."
    )]
    async fn pons_lane_scope(
        &self,
        Parameters(args): Parameters<LaneScopeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::LaneScope {
                lane: args.lane,
                set: args.set,
                clear: args.clear.unwrap_or(false),
                exclusive: args.exclusive,
            },
        )
        .await
    }

    #[tool(
        description = "Record a PERSON's approval of a lane's current change, needed to land changes to protected paths. \
Only for apps acting on a human's click (confirm_human=true). Agents must not call this; it is refused when the \
server's actor ($PONS_ACTOR) or the given actor is an agent."
    )]
    async fn pons_approve(
        &self,
        Parameters(args): Parameters<ApproveArgs>,
    ) -> Result<CallToolResult, McpError> {
        if !args.confirm_human {
            return Self::reply::<()>(Err(
                "pons_approve records a person's approval; it needs confirm_human=true, set only on a human's click"
                    .into(),
            ));
        }
        // The server's own identity wins over the argument, so an agent
        // harness (which sets PONS_ACTOR) can't approve as someone else.
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .or(args.actor)
            .unwrap_or_else(|| Actor::human(pons_platform::user_name()).to_string());
        if let Err(e) = actor.parse::<Actor>() {
            return Err(McpError::invalid_params(e.0, None));
        }
        self.run(
            args.repo,
            Request::Approve {
                lane: args.lane,
                actor,
                version: None,
            },
        )
        .await
    }

    #[tool(
        description = "Show one lane: intent, actor, changed files, conflicts, and whether it's behind trunk. \
frozen_paths lists paths that differ only by case on a file system that ignores case (never recorded in this lane); \
frozen_edits lists edits on disk under them that won't be recorded, and landing refuses while there are any."
    )]
    async fn pons_status(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Status { lane: args.lane })
            .await
    }

    #[tool(
        description = "Record what's on disk in a lane (or the main checkout) right now. \
Usually unnecessary: ponsd snapshots automatically, and status and land snapshot first."
    )]
    async fn pons_snapshot(
        &self,
        Parameters(args): Parameters<OptionalLaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Snapshot { lane: args.lane })
            .await
    }

    #[tool(
        description = "Move a lane (or the main checkout) onto the latest trunk, keeping its unlanded work. \
Conflicts are written into the files to resolve."
    )]
    async fn pons_sync(
        &self,
        Parameters(args): Parameters<OptionalLaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Sync { lane: args.lane }).await
    }

    #[tool(
        description = "Land a lane: rebase its change onto trunk, record provenance, and move trunk. \
If it conflicts, trunk is untouched and the conflicts are written into the lane to fix before landing again. \
With test=true, sync and run the checks first and land only if they all pass (the result has land=null otherwise); \
add fix=true to start a fixer agent in the lane when a check fails (the result's `fix` is that agent run). \
If the repo requires checks, landing without passing checks is refused."
    )]
    async fn pons_land(
        &self,
        Parameters(args): Parameters<LandArgs>,
    ) -> Result<CallToolResult, McpError> {
        let allow_secrets = args.allow_secrets.unwrap_or_default();
        let drop_frozen_edits = args.drop_frozen_edits == Some(true);
        // Called by a chat turn or agent, Pons's own approvals (protected
        // paths, secrets) ask a person in the chat and land on "allow".
        let run = match approvals::RunContext::current(&self.default_repo) {
            Ok(run) => run,
            // Standalone agent clients can land ordinary work. Without a
            // chat or lane context, approval-gated errors remain errors.
            Err(_) if allow_secrets.is_empty() && RunVars::from_env().is_none() => None,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        let lane = args.lane.clone();
        if args.test == Some(true) {
            let repo = self.repo(args.repo);
            let options = pons_api::FixOptions {
                agent: args.agent,
                model: args.model,
            };
            let fix = (args.fix == Some(true)).then_some(&options);
            let result = pons_api::chat::approvals::land_with_approvals(
                run.as_ref(),
                &repo,
                &lane,
                allow_secrets,
                drop_frozen_edits,
                |waivers| {
                    let repo = repo.clone();
                    let lane = lane.clone();
                    async move { pons_api::land_tested_with(&repo, &lane, &waivers, fix).await }
                },
            )
            .await;
            if let Ok(Some(landed)) = result.as_ref().map(|r| r.land.as_ref()) {
                let _ = pons_api::sync_landed_issue(&repo, landed).await;
            }
            return Self::reply(result);
        }
        let repo = self.repo(args.repo);
        let options = pons_api::FixOptions {
            agent: args.agent,
            model: args.model,
        };
        let fix = (args.fix == Some(true)).then_some(&options);
        let result = pons_api::chat::approvals::land_with_approvals(
            run.as_ref(),
            &repo,
            &lane,
            allow_secrets,
            drop_frozen_edits,
            |waivers| {
                let repo = repo.clone();
                let lane = lane.clone();
                async move { pons_api::land_fixing(&repo, &lane, &waivers, fix).await }
            },
        )
        .await;
        // A linked issue gets its landing comment (and close) on GitHub now
        // if possible; otherwise the next pons_issue_sync sends it.
        if let Ok(landed) = result
            .as_ref()
            .map(|v| serde_json::from_value::<pons_engine::LandOutcome>(v.clone()))
            && let Ok(landed) = landed
        {
            let _ = pons_api::sync_landed_issue(&repo, &landed).await;
        }
        Self::reply(result)
    }

    #[tool(
        description = "List earlier states (checkpoints) of a lane's current change, newest first: every snapshot is one. \
Each has its commit id, time, files changed against trunk, and what changed since the one before. Use with pons_undo."
    )]
    async fn pons_checkpoints(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Checkpoints { lane: args.lane })
            .await
    }

    #[tool(
        description = "Restore a lane's files to a checkpoint (default: the previous state). The restore is a new snapshot, \
so nothing is lost: call pons_undo again to undo the undo. Use it to back out of a wrong turn."
    )]
    async fn pons_undo(
        &self,
        Parameters(args): Parameters<UndoArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Undo {
                lane: args.lane,
                to: args.to,
            },
        )
        .await
    }

    #[tool(
        description = "Scan the lines a lane's change adds for likely secrets (AWS/GitHub/Anthropic/OpenAI/Slack keys, private keys, \
password = \"...\"). Landing runs the same scan and refuses on findings. Omit lane to scan every lane. Findings show file:line, \
kind and a redacted prefix, never the secret."
    )]
    async fn pons_scan(
        &self,
        Parameters(args): Parameters<OptionalLaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Scan { lane: args.lane }).await
    }

    #[tool(
        description = "Read, set or clear a lane's handoff note: what's done, what's next, gotchas, for whoever picks the lane up next. \
Leave one before you finish working in a lane. pons_review and pons_status show it."
    )]
    async fn pons_note(
        &self,
        Parameters(args): Parameters<NoteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let actor = match &args.text {
            Some(_) => {
                let actor = args
                    .actor
                    .or_else(|| std::env::var("PONS_ACTOR").ok())
                    .unwrap_or_else(|| "agent:unknown".to_owned());
                if let Err(e) = actor.parse::<Actor>() {
                    return Err(McpError::invalid_params(e.0, None));
                }
                Some(actor)
            }
            None => None,
        };
        self.run(
            args.repo,
            Request::Note {
                lane: args.lane,
                text: args.text,
                clear: args.clear.unwrap_or(false),
                actor,
            },
        )
        .await
    }

    #[tool(
        description = "Add lanes to the landing queue (in order). pons_queue_run then lands them one at a time. Re-adding a failed lane retries it."
    )]
    async fn pons_queue_add(
        &self,
        Parameters(args): Parameters<QueueAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::QueueAdd { lanes: args.lanes })
            .await
    }

    #[tool(description = "Show the landing queue in order, with failed lanes and why they failed.")]
    async fn pons_queue_list(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::QueueList).await
    }

    #[tool(description = "Take a lane out of the landing queue.")]
    async fn pons_queue_remove(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::QueueRemove { lane: args.lane })
            .await
    }

    #[tool(
        description = "Land the queued lanes one at a time: sync onto trunk, run the checks if the repo has any, land if green. \
A lane that fails stays queued as failed with the reason, and the run continues. Can take minutes. Returns a result per lane."
    )]
    async fn pons_queue_run(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::queue_run(&repo).await)
    }

    #[tool(
        description = "Start a change set: one change across several repos, reviewed and landed together. \
Creates a lane named after the set in each repo (all or none) with a shared set id and intent; returns each lane's path."
    )]
    async fn pons_set_new(
        &self,
        Parameters(args): Parameters<SetNewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let actor = agent_actor(args.actor)?;
        let options = pons_api::SetNewOptions {
            name: args.name,
            intent: args.intent,
            repos: args.repos,
            actor,
            thread: args.thread.or_else(pons_core::thread_from_env),
            scope: args.scope.unwrap_or_default(),
            exclusive: args.exclusive.unwrap_or(false),
        };
        Self::reply(pons_api::set_new(&self.default_repo, &options).await)
    }

    #[tool(description = "Add an existing lane in another repo to a change set.")]
    async fn pons_set_attach(
        &self,
        Parameters(args): Parameters<SetAttachArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::set_attach(
                &self.default_repo,
                &args.set,
                &args.repo,
                args.lane.as_deref(),
            )
            .await,
        )
    }

    #[tool(description = "Take a repo's lane out of a change set. The lane itself is kept.")]
    async fn pons_set_detach(
        &self,
        Parameters(args): Parameters<SetDetachArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::set_detach(
            &self.default_repo,
            &args.set,
            &args.repo,
        ))
    }

    #[tool(
        description = "List change sets (multi-repo changes), newest first, with their repos, lanes and status."
    )]
    async fn pons_set_list(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::set_list())
    }

    #[tool(
        description = "Combined review of a change set across its repos: per repo, changed files, checks, protected-path \
approval, scope, secret findings, conflicts with trunk and blockers, plus whether the whole set is ready to land."
    )]
    async fn pons_set_status(
        &self,
        Parameters(args): Parameters<SetArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::set_status(&args.set).await)
    }

    #[tool(
        description = "Land every lane of a change set, or none: syncs and runs each repo's checks first and lands only if all \
are ready; if a landing fails midway, the repos already landed are rolled back. PR-mode repos get cross-linked pull requests. \
Can take minutes. Returns a result per repo."
    )]
    async fn pons_set_land(
        &self,
        Parameters(args): Parameters<SetLandArgs>,
    ) -> Result<CallToolResult, McpError> {
        let options = pons_api::SetLandOptions {
            publish: args.publish.unwrap_or(true),
        };
        Self::reply(pons_api::set_land(&args.set, &options).await)
    }

    #[tool(
        description = "Create a root task (layer 1) that you own: a goal you split into workers with pons_task_split, \
or do yourself in its own lane (then mark it done with pons_task_step mark=done). Tasks are at most 3 agent layers deep: \
root → workers, or root → coordinators → workers. Give steps [\"tester\",\"reviewer\"] for a big task. Only for big work: a small \
change is one lane you land yourself."
    )]
    async fn pons_task_new(
        &self,
        Parameters(args): Parameters<TaskNewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let caller = task_caller(args.actor)?;
        let options = pons_api::TaskNewOptions {
            goal: args.goal,
            lane: args.lane,
            steps: args.steps.unwrap_or_default(),
            max_attempts: args.max_attempts,
            max_agents: args.max_agents,
            scope: args.scope.unwrap_or_default(),
            caller,
        };
        Self::reply(pons_api::task_new(&repo, &options).await)
    }

    #[tool(
        description = "Split a task into sub-tasks and start an agent on each in its own lane: workers, or (only under a \
root task) coordinators that split their sub-task across their own workers. Workers can't split; coordinators may only \
split their own task into workers. Returns the task with its sub-tasks and the agents started."
    )]
    async fn pons_task_split(
        &self,
        Parameters(args): Parameters<TaskSplitArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let options = pons_api::TaskSplitOptions {
            tasks: args
                .tasks
                .into_iter()
                .map(|t| pons_api::SubTaskSpec {
                    goal: t.goal,
                    coordinator: t.coordinator.unwrap_or(false),
                    lane: t.lane,
                    scope: t.scope.unwrap_or_default(),
                    exclusive: false,
                    steps: t.steps.unwrap_or_default(),
                })
                .collect(),
            agent: args.agent,
            model: args.model,
            effort: args.effort,
            tier: args.tier,
            caller: task_caller(None)?,
        };
        Self::reply(pons_api::task_split(&repo, &args.task, &options).await)
    }

    #[tool(
        description = "One task with its sub-tasks: status (planning, running, ready, done, failed, landed), the step running \
or next (coder, tester, reviewer, subtasks), attempts, whether it can be retried or landed, and why it failed."
    )]
    async fn pons_task_status(
        &self,
        Parameters(args): Parameters<TaskArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::task_status(&repo, &args.task).await)
    }

    #[tool(
        description = "Every task in the repo as a tree (root tasks newest first), with statuses that update themselves."
    )]
    async fn pons_tasks(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::task_tree(&repo).await)
    }

    #[tool(
        description = "Start a task's next task-level step (tester, then reviewer) once every sub-task is done: the sub-task \
lanes are combined into one lane and a step agent works there. Or mark the task done or failed (mark=\"done\"|\"failed\")."
    )]
    async fn pons_task_step(
        &self,
        Parameters(args): Parameters<TaskStepArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let mark = match args.mark.as_deref() {
            None => None,
            Some("done") => Some(pons_api::TaskStatus::Done),
            Some("failed") => Some(pons_api::TaskStatus::Failed),
            Some(other) => {
                return Err(McpError::invalid_params(
                    format!("mark must be \"done\" or \"failed\", not {other:?}"),
                    None,
                ));
            }
        };
        let options = pons_api::TaskStepOptions {
            role: args.role,
            mark,
            reason: args.note,
            agent: args.agent,
            model: args.model,
            effort: args.effort,
            tier: args.tier,
            caller: task_caller(None)?,
        };
        Self::reply(pons_api::task_step(&repo, &args.task, &options).await)
    }

    #[tool(
        description = "Retry a failed worker: attempt B is a fresh lane like the failed one with a fresh agent told what \
failed. Refused past the task's max attempts (the agent settings' max_attempts, default 2): then stop and report. The failed lane is kept."
    )]
    async fn pons_task_retry(
        &self,
        Parameters(args): Parameters<TaskRetryArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let options = pons_api::TaskRetryOptions {
            reason: args.reason,
            agent: args.agent,
            model: args.model,
            effort: args.effort,
            caller: task_caller(None)?,
        };
        Self::reply(pons_api::task_retry(&repo, &args.task, &options).await)
    }

    #[tool(
        description = "Land a done task as one unit through a change set: its combined lane, or all its sub-task lanes \
together (synced and checked first; all or nothing). Can take minutes."
    )]
    async fn pons_task_land(
        &self,
        Parameters(args): Parameters<TaskLandArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let options = pons_api::TaskLandOptions {
            publish: args.publish.unwrap_or(true),
            caller: task_caller(None)?,
        };
        Self::reply(pons_api::task_land(&repo, &args.task, &options).await)
    }

    #[tool(
        description = "Forget a task and its sub-tasks (stop=true also stops their agents). Lanes and landings are kept."
    )]
    async fn pons_task_remove(
        &self,
        Parameters(args): Parameters<TaskRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let options = pons_api::TaskRemoveOptions {
            stop: args.stop.unwrap_or(false),
            caller: task_caller(None)?,
        };
        Self::reply(pons_api::task_rm(&repo, &args.task, &options).await)
    }

    #[tool(description = "Forget a change set. Its lanes and landings are kept.")]
    async fn pons_set_remove(
        &self,
        Parameters(args): Parameters<SetArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::set_remove(&args.set))
    }

    #[tool(
        description = "Explain who wrote lines of a file and why: for each run of lines, the change, its intent, \
the actor (human or agent and model), the conversation thread, and checks that passed when it landed. \
Use before changing code you didn't write. Also returns agent-run cost per change (runs)."
    )]
    async fn pons_why(
        &self,
        Parameters(args): Parameters<WhyArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Why {
                path: args.path,
                line: args.line,
                lane: args.lane,
            },
        )
        .await
    }

    #[tool(
        description = "Review a lane's change intent-first: intent, actor, thread, per-file line counts, the diff, \
check results for exactly this version, and whether it's ready to land (with blockers if not)."
    )]
    async fn pons_review(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Review { lane: args.lane })
            .await
    }

    #[tool(
        description = "Open lanes that change the same lines, so whichever lands second will conflict: each pair with \
the files and line ranges (in trunk's version). Add-only files ([merge] union in pons.toml) don't count. Check it before \
landing parallel work; pons_review shows a lane's overlaps too."
    )]
    async fn pons_overlaps(
        &self,
        Parameters(args): Parameters<OverlapsArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Overlaps { lane: args.lane })
            .await
    }

    #[tool(
        description = "What a conflicted lane collides with: each conflicted region (base, trunk, this lane), both sides' \
diffs, and the trunk changes with their intents. Use it to resolve the <<<<<<< ======= >>>>>>> markers. With fix=true, \
start a fixer agent in the lane with all of that (it only resolves; land as usual after review)."
    )]
    async fn pons_conflicts(
        &self,
        Parameters(args): Parameters<ConflictsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let options = pons_api::FixOptions {
            agent: args.agent,
            model: args.model,
        };
        let fix = (args.fix == Some(true)).then_some(&options);
        Self::reply(pons_api::conflicts(&self.repo(args.repo), &args.lane, fix).await)
    }

    #[tool(
        description = "Run the checks configured in trunk's pons.toml (commands and testing agents) against a lane's \
current change, each in a throwaway checkout. Can take minutes. Returns each check's status, summary and output tail; \
passed=true when all pass. Results are stored so a later land can see them. With fix=true, a failure starts a fixer \
agent (Claude Code or Codex) in the same lane with the failing output; it never lands, so review and land after it finishes."
    )]
    async fn pons_test(
        &self,
        Parameters(args): Parameters<TestArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        if args.fix == Some(true) {
            let options = pons_api::FixOptions {
                agent: args.agent,
                model: args.model,
            };
            return Self::reply(pons_api::test_fix(&repo, &args.lane, &options).await);
        }
        Self::reply(pons_api::test(&repo, &args.lane).await)
    }

    #[tool(
        description = "What the coding agents Pons started used: tokens, time and cost_usd, per lane and per agent and model, \
plus every run. cost_usd is Claude Code's ESTIMATE at API prices (total_cost_usd), not a charge: with a subscription login it \
isn't billed (Codex reports only tokens). Filter by lane and by days."
    )]
    async fn pons_cost(
        &self,
        Parameters(args): Parameters<CostArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Cost {
                lane: args.lane,
                since_days: args.since_days,
            },
        )
        .await
    }

    #[tool(
        description = "Ask a question about the code, answered from Pons's history. Gathers candidate files (keyword matches with \
excerpts), the changes behind the matching lines (change id, intent, actor and model, thread, checks) and recent landings, then has \
a read-only headless agent answer, citing change ids. With context_only=true, returns just the gathered context so you can reason \
over it yourself (fast, no model call)."
    )]
    async fn pons_ask(
        &self,
        Parameters(args): Parameters<AskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let options = pons_api::AskOptions {
            lane: args.lane,
            agent: args.agent,
            model: args.model,
            context_only: args.context_only == Some(true),
        };
        Self::reply(pons_api::ask(&repo, &args.question, &options).await)
    }

    #[tool(
        description = "Start managing a directory with Pons (runs git init if needed). Returns the root, trunk and lanes directory."
    )]
    async fn pons_init(
        &self,
        Parameters(args): Parameters<InitArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = match args.path {
            Some(p) => self.default_repo.join(p),
            None => self.default_repo.clone(),
        };
        self.run(
            Some(path.to_string_lossy().into_owned()),
            Request::Init {
                lanes_dir: args.lanes_dir,
            },
        )
        .await
    }

    #[tool(
        description = "Clone a git repository (git clone, never prompts for a password), start Pons in it and add it to the repo list. Returns the root, trunk and lanes directory."
    )]
    async fn pons_clone(
        &self,
        Parameters(args): Parameters<CloneArgs>,
    ) -> Result<CallToolResult, McpError> {
        let dest = match args.dest {
            Some(d) => self.default_repo.join(d),
            None => match pons_api::clone_dir_name(&args.url) {
                Some(name) => self
                    .default_repo
                    .parent()
                    .unwrap_or(&self.default_repo)
                    .join(name),
                None => {
                    return Self::reply::<serde_json::Value>(Err(format!(
                        "can't tell a folder name from {}; pass dest",
                        args.url
                    )));
                }
            },
        };
        Self::reply(pons_api::repo_clone(&args.url, &dest).await)
    }

    #[tool(
        description = "Make a new folder, git init it, start Pons there and add it to the repo list. Returns the root, trunk and lanes directory."
    )]
    async fn pons_create(
        &self,
        Parameters(args): Parameters<CreateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = self.default_repo.join(&args.path);
        Self::reply(pons_api::repo_create(&path).await)
    }

    #[tool(
        description = "List every tracked file in a lane's current change (including unlanded edits), or trunk if lane is omitted."
    )]
    async fn pons_files(
        &self,
        Parameters(args): Parameters<OptionalLaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Files { lane: args.lane })
            .await
    }

    #[tool(
        description = "List the repos this machine's Pons knows about, with their paths and git remote (`remote`/`remote_url`; absent means local only). Pass a path as the repo argument of other tools to work across projects."
    )]
    async fn pons_repos(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::repos())
    }

    #[tool(
        description = "Register an existing Pons repo so it shows up in pons_repos, the Pons app and the asset inventory."
    )]
    async fn pons_repo_add(
        &self,
        Parameters(args): Parameters<RepoAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = self.default_repo.join(&args.path);
        Self::reply(pons_api::repo_add(&path, args.name.as_deref()))
    }

    #[tool(description = "Forget a registered repo. Its files are untouched.")]
    async fn pons_repo_remove(
        &self,
        Parameters(args): Parameters<RepoRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = self.default_repo.join(&args.path);
        Self::reply(pons_api::repo_remove(&path))
    }

    #[tool(
        description = "Inventory of shared agent assets across the user's config and every registered repo: MCP servers, \
skills, agent definitions, instruction files (AGENTS.md, CLAUDE.md) and .env variable names. Never includes secret values."
    )]
    async fn pons_assets(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::assets())
    }

    /// A secret value from `from_env`, or `value` only with `allow_inline`.
    fn secret_value(
        name: &str,
        from_env: Option<String>,
        value: Option<String>,
        allow_inline: bool,
    ) -> Result<String, String> {
        match (from_env, value) {
            (Some(var), _) => std::env::var(&var).map_err(|_| {
                format!("environment variable {var} is not set in the Pons MCP server")
            }),
            (None, Some(_)) if !allow_inline => Err(format!(
                "refusing a secret value passed as a tool argument: transcripts keep tool arguments, so {name} would leak. \
Use from_env (a variable in the Pons MCP server's environment), or ask the person to run `pons secret set {name}` \
(value on stdin). Pass allow_inline=true only if a leak into this transcript is acceptable."
            )),
            (None, Some(v)) => Ok(v),
            (None, None) => Err("give from_env (preferred) or value with allow_inline=true".into()),
        }
    }

    #[tool(
        description = "Store a secret in the OS keychain for the Pons secrets broker. Pass from_env (an environment variable \
of the Pons MCP server); a plain value is refused unless allow_inline=true, because transcripts keep tool arguments. \
Setting an existing secret rotates it. No tool ever returns a value; processes get it through pons_secret_run or agents Pons starts."
    )]
    async fn pons_secret_set(
        &self,
        Parameters(args): Parameters<SecretSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        let value =
            match Self::secret_value(&args.name, args.from_env, args.value, args.allow_inline) {
                Ok(v) => v,
                Err(e) => return Self::reply::<()>(Err(e)),
            };
        let cwd = self.repo(args.repo);
        Self::reply(pons_api::secret_set(
            &cwd,
            &args.name,
            &value,
            &pons_api::ScopeArgs {
                repo: None,
                global: args.global,
            },
            args.description.as_deref(),
        ))
    }

    #[tool(
        description = "The Pons GitHub App: whether it's set up, its id, slug and owner, which secrets are in the keychain \
(booleans only, never values), the install URL, whether events arrive by webhook or polling, who may re-run checks, and \
recent activity (last check runs posted, last webhook, last poll). Creating or removing the app is for the owner, not agents."
    )]
    async fn pons_github_app_status(&self) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::github_app_status())
    }

    #[tool(
        description = "The Pons GitHub App's installations (account, all or selected repos, the repos each reaches) and \
which repos registered on this machine are covered (their pushes, issue sync and PRs use short-lived installation tokens; \
others use the personal git account). Never returns tokens."
    )]
    async fn pons_github_app_installations(&self) -> Result<CallToolResult, McpError> {
        Self::reply(
            tokio::task::spawn_blocking(pons_api::github_app_installations)
                .await
                .unwrap_or_else(|e| Err(e.to_string())),
        )
    }

    #[tool(
        description = "Post the check results Pons recorded for a commit (default: the remote's trunk) to GitHub as check \
runs named `pons test (<device>)`, when the Pons GitHub App covers the repo. Pons already does this after every push; use \
it to repost. The commit must be on GitHub."
    )]
    async fn pons_github_app_post_checks(
        &self,
        Parameters(args): Parameters<GithubAppPostChecksArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::github_app_post_checks(&self.repo(args.repo), args.commit).await)
    }

    #[tool(
        description = "List git accounts (id, commit name and email, GitHub login and host, SSH key path, whether a token \
is stored) and the default. Never returns tokens. device_flow says whether pons_account_login_start can work."
    )]
    async fn pons_account_list(&self) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::account_list())
    }

    #[tool(
        description = "Which git account a repo pushes, fetches, publishes and commits as: source is repo (assigned), \
default, or system (the global git/gh setup). Never returns the token."
    )]
    async fn pons_account_show(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::account_show(&self.repo(args.repo)).await)
    }

    #[tool(
        description = "Add or update a git account. With token_from_env (a variable of the Pons MCP server), login, name \
and email come from GitHub unless all are given; tokens are never accepted as arguments. Without a token give id, name and email."
    )]
    async fn pons_account_add(
        &self,
        Parameters(args): Parameters<AccountAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        let token = match args.token_from_env.as_deref() {
            Some(var) => match std::env::var(var) {
                Ok(v) => Some(v),
                Err(_) => {
                    return Self::reply::<()>(Err(format!(
                        "environment variable {var} is not set in the Pons MCP server"
                    )));
                }
            },
            None => None,
        };
        Self::reply(
            pons_api::account_add(
                pons_api::AccountAdd {
                    id: args.id,
                    label: args.label,
                    name: args.name,
                    email: args.email,
                    login: args.login,
                    host: args.host,
                    ssh_key: args.ssh_key,
                },
                token,
            )
            .await,
        )
    }

    #[tool(
        description = "Copy a login the GitHub CLI already has (gh auth token --user <user>) into a Pons git account. \
The token goes from gh to the keychain without appearing in the reply."
    )]
    async fn pons_account_import_gh(
        &self,
        Parameters(args): Parameters<AccountImportGhArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::account_import_gh(
                args.user,
                pons_api::AccountAdd {
                    id: args.id,
                    label: args.label,
                    host: args.host,
                    ..Default::default()
                },
            )
            .await,
        )
    }

    #[tool(
        description = "The GitHub logins the GitHub CLI (gh) has, to pick one for pons_account_import_gh."
    )]
    async fn pons_account_gh_logins(
        &self,
        Parameters(args): Parameters<AccountHostArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::account_gh_logins(args.host).await)
    }

    #[tool(
        description = "Start signing in to GitHub by device flow: show the person user_code and verification_uri, then \
call pons_account_login_poll with login_id every interval seconds until status is done (or expired/denied)."
    )]
    async fn pons_account_login_start(
        &self,
        Parameters(args): Parameters<AccountLoginStartArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::account_login_start(
                args.client_id,
                pons_api::AccountAdd {
                    id: args.id,
                    label: args.label,
                    host: args.host,
                    ..Default::default()
                },
            )
            .await,
        )
    }

    #[tool(
        description = "Check a device-flow sign-in once: pending, done (with the stored account, never its token), \
expired or denied."
    )]
    async fn pons_account_login_poll(
        &self,
        Parameters(args): Parameters<AccountLoginPollArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::account_login_poll(args.login_id).await)
    }

    #[tool(description = "Remove a git account and its token from the keychain.")]
    async fn pons_account_remove(
        &self,
        Parameters(args): Parameters<AccountIdArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::account_remove(&args.id)
                .map(|removed| serde_json::json!({ "removed": removed })),
        )
    }

    #[tool(
        description = "Show, set or clear the default git account (used by repos with none assigned)."
    )]
    async fn pons_account_default(
        &self,
        Parameters(args): Parameters<AccountDefaultArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = if args.clear || args.id.is_some() {
            pons_api::account_default(args.id.as_deref())
        } else {
            pons_api::account_list().map(|l| l.default)
        };
        Self::reply(result.map(|default| serde_json::json!({ "default": default })))
    }

    #[tool(
        description = "Assign a git account to a repo (account=system: the global git/gh setup; clear=true: back to the \
default). Its name and email author new commits; its credentials are used for push, fetch, pull requests and issue sync."
    )]
    async fn pons_account_use(
        &self,
        Parameters(args): Parameters<AccountUseArgs>,
    ) -> Result<CallToolResult, McpError> {
        if args.account.is_none() && !args.clear {
            return Self::reply::<()>(Err("give an account (or system), or clear=true".into()));
        }
        let account = if args.clear { None } else { args.account };
        Self::reply(pons_api::account_use(&self.repo(args.repo), account).await)
    }

    #[tool(
        description = "List the secrets broker's secrets: name, description, scope, grants, version, rotation time, \
whether it's in scope for the repo, and agent runs holding an outdated (pre-rotation) value. Never returns values."
    )]
    async fn pons_secret_list(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::secret_list(&self.repo(args.repo)))
    }

    #[tool(
        description = "Delete a secret from the keychain and the broker (scrubbing its value from agent logs first)."
    )]
    async fn pons_secret_remove(
        &self,
        Parameters(args): Parameters<SecretNameArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::secret_remove(&args.name)
                .map(|removed| serde_json::json!({ "removed": removed })),
        )
    }

    #[tool(
        description = "Grant a secret to agent:<name>[@model], lane:<name> or all-agents, so agents Pons starts get it as an \
environment variable. A person's decision: needs confirm_human=true (set only on a human's click) and is refused when the \
server's $PONS_ACTOR is an agent."
    )]
    async fn pons_secret_grant(
        &self,
        Parameters(args): Parameters<SecretGrantArgs>,
    ) -> Result<CallToolResult, McpError> {
        if !args.confirm_human {
            return Self::reply::<()>(Err(
                "pons_secret_grant widens an agent's access; it needs confirm_human=true, set only on a human's click".into(),
            ));
        }
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty());
        Self::reply(pons_api::secret_grant(
            &args.name,
            &args.selector,
            actor.as_deref(),
        ))
    }

    #[tool(
        description = "List MCP connections (remote HTTP MCP servers for chats and agents): name, URL, transport, auth \
(secret:<NAME> or oauth), which repos may use it, whether the repo may, and status (ready, missing_secret, signed_out, \
expired) with status_text. Never returns tokens."
    )]
    async fn pons_mcp_connection_list(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::mcp_connections::connection_list(
            &self.repo(args.repo),
        ))
    }

    #[tool(
        description = "Add an MCP connection: a remote MCP server (https URL) that signs in with a bearer token kept as a \
Pons secret (auth=secret:<NAME>) or OAuth (auth=oauth; the owner then signs in with pons_mcp_connection_sign_in). No repo may \
use it until the owner grants one."
    )]
    async fn pons_mcp_connection_add(
        &self,
        Parameters(args): Parameters<McpConnectionAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::mcp_connections::connection_add(
            &args.name,
            &args.url,
            args.transport.as_deref(),
            &args.auth,
        ))
    }

    #[tool(
        description = "Remove an MCP connection. Its tools stop working at once. An OAuth connection's tokens are revoked \
(where its server offers that) and deleted: tokens says revoked, deleted (note says why not revoked) or none."
    )]
    async fn pons_mcp_connection_remove(
        &self,
        Parameters(args): Parameters<McpConnectionNameArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::mcp_connections::connection_remove(&args.name).await)
    }

    #[tool(
        description = "Start signing in to an OAuth MCP connection: ponsd discovers its authorization server, registers \
Pons and returns the url to open in the browser (opened on this machine unless open=false); poll pons_mcp_connection_status \
until sign_in is connected or failed. Tokens stay in ponsd and the keychain. The owner's: needs confirm_human=true (set only \
on a human's click) and is refused for chats and agents, which may only ask the owner to sign in."
    )]
    async fn pons_mcp_connection_sign_in(
        &self,
        Parameters(args): Parameters<McpConnectionSignInArgs>,
    ) -> Result<CallToolResult, McpError> {
        if !args.confirm_human {
            return Self::reply::<()>(Err(
                "signing in to an MCP connection is the owner's, in their browser; it needs confirm_human=true, set only on a human's click".into(),
            ));
        }
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty());
        let started =
            pons_api::mcp_connections::connection_sign_in(&args.name, actor.as_deref()).await;
        if let Ok(started) = &started
            && args.open.unwrap_or(true)
            && let Some(url) = &started.url
        {
            crate::open_in_browser(url);
        }
        Self::reply(started)
    }

    #[tool(
        description = "An MCP connection's status: status (ready = connected, expired = sign in again, signed_out = never \
signed in, missing_secret) with status_text, and sign_in: the latest sign-in ponsd started (pending with its url, connected \
or failed with error). With check=true, also check: whether its server answers (ok with its tools' count, unreachable, \
refused, not_ready or error); checking is the owner's, refused for chats and agents. Never returns tokens."
    )]
    async fn pons_mcp_connection_status(
        &self,
        Parameters(args): Parameters<McpConnectionStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        use pons_api::mcp_connections as conns;
        let status = conns::connection_status(&self.repo(args.repo), &args.name).await;
        // Checking is the owner's (`pons mcp` already refuses it in runs).
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty());
        let status = match status {
            Ok(mut status) if args.check => conns::connection_check(&args.name, actor.as_deref())
                .await
                .map(|check| {
                    status.check = Some(check);
                    status
                }),
            other => other,
        };
        Self::reply(status)
    }

    #[tool(
        description = "Let a repo's (or with all=true every repo's) chats and agents use an MCP connection. The owner's \
decision: needs confirm_human=true (set only on a human's click) and is refused for chats and agents."
    )]
    async fn pons_mcp_connection_grant(
        &self,
        Parameters(args): Parameters<McpConnectionAccessArgs>,
    ) -> Result<CallToolResult, McpError> {
        if !args.confirm_human {
            return Self::reply::<()>(Err(
                "pons_mcp_connection_grant widens what chats and agents reach; it needs confirm_human=true, set only on a human's click".into(),
            ));
        }
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty());
        let cwd = self.repo(args.repo);
        Self::reply(pons_api::mcp_connections::connection_grant(
            &cwd,
            &args.name,
            None,
            args.all,
            actor.as_deref(),
        ))
    }

    #[tool(
        description = "Take a repo's (or with all=true every repo's) access to an MCP connection away; its tools \
stop working there at once. The owner's decision: refused for chats and agents."
    )]
    async fn pons_mcp_connection_revoke(
        &self,
        Parameters(args): Parameters<McpConnectionAccessArgs>,
    ) -> Result<CallToolResult, McpError> {
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty());
        let cwd = self.repo(args.repo);
        Self::reply(pons_api::mcp_connections::connection_revoke(
            &cwd,
            &args.name,
            None,
            args.all,
            actor.as_deref(),
        ))
    }

    #[tool(description = "Remove a secret's grant. Runs started from now on don't get it.")]
    async fn pons_secret_revoke(
        &self,
        Parameters(args): Parameters<SecretRevokeArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::secret_revoke(&args.name, &args.selector))
    }

    #[tool(
        description = "Replace a secret's value (from_env preferred; value only with allow_inline=true). Agent runs started \
before keep the old value and show as stale in pons_secret_list."
    )]
    async fn pons_secret_rotate(
        &self,
        Parameters(args): Parameters<SecretRotateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let value =
            match Self::secret_value(&args.name, args.from_env, args.value, args.allow_inline) {
                Ok(v) => v,
                Err(e) => return Self::reply::<()>(Err(e)),
            };
        Self::reply(pons_api::secret_rotate(&args.name, &value))
    }

    #[tool(
        description = "Move a .env file's values into the keychain (names are returned, never values). With replace=true the \
file's values become pons-secret:<NAME> references; otherwise the file is untouched."
    )]
    async fn pons_secret_import_env(
        &self,
        Parameters(args): Parameters<SecretImportEnvArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::secret_import_env(
            &self.default_repo,
            std::path::Path::new(&args.path),
            &pons_api::ScopeArgs {
                repo: None,
                global: args.global,
            },
            args.replace,
        ))
    }

    #[tool(
        description = "Run a command with the secrets granted to this server's actor ($PONS_ACTOR; agent:unknown if unset) \
as environment variables, and return its exit code and output with every injected value replaced by [secret:NAME]. \
secrets: [NAME] adds secrets the owner saved from this chat's request cards (pons_secret_ask). \
This is the way to use a secret; no tool returns a value."
    )]
    async fn pons_secret_run(
        &self,
        Parameters(args): Parameters<SecretRunArgs>,
    ) -> Result<CallToolResult, McpError> {
        let cwd = self.repo(args.repo);
        let actor = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| "agent:unknown".to_owned());
        let options = pons_api::SecretRunOptions {
            lane: args.lane,
            actor: Some(actor),
            capture: true,
            timeout: args.timeout_secs.map(std::time::Duration::from_secs),
            pasted: args.secrets.unwrap_or_default(),
        };
        let command = args.command;
        let result =
            tokio::task::spawn_blocking(move || pons_api::secret_run(&cwd, &command, &options))
                .await
                .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Self::reply(result)
    }

    #[tool(
        description = "Read-only: the MCP servers the owner's Claude Code and Codex use (their own configs: \
~/.claude.json, a repo's .mcp.json, ~/.codex/config.toml): name, client (claude or codex), scope (user, local, project, or \
other for claude.ai connectors), transport, url (no credentials or query), and status (connected, needs_sign_in, error, \
disabled, unknown = not checked). refresh=true checks them now with the CLIs' `mcp list`. Also sign_ins ponsd is running. \
Never returns tokens, headers or env values. To get a server signed in, ask the owner with pons_connector_signin."
    )]
    async fn pons_connectors(
        &self,
        Parameters(args): Parameters<ConnectorsArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::connectors::list(args.refresh.unwrap_or(false)).await)
    }

    #[tool(
        description = "Add an HTTP MCP server by URL to the owner's Claude Code and/or Codex user config (`claude mcp add \
--transport http -s user`, `codex mcp add --url`). It changes the owner's settings: a chat or agent asks the owner first. \
Codex may open the browser and sign in immediately during Add (30-second limit). If sign-in is still needed, ask the \
owner with pons_connector_signin afterwards."
    )]
    async fn pons_connector_add(
        &self,
        Parameters(args): Parameters<ConnectorAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::connectors::add(&args.name, &args.url, args.clients.unwrap_or_default())
                .await,
        )
    }

    #[tool(
        description = "Remove an MCP server from the owner's Claude Code and/or Codex config (user or local scope). It \
changes the owner's settings: a chat or agent asks the owner first."
    )]
    async fn pons_connector_remove(
        &self,
        Parameters(args): Parameters<ConnectorRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            pons_api::connectors::remove(&args.name, args.client, args.scope, args.project).await,
        )
    }

    #[tool(
        description = "Ask the owner to sign in to an MCP server Claude Code or Codex has (one pons_connectors lists as \
needs_sign_in): a card shows in your chat, in the app, with a Sign in button. Nothing opens until the owner clicks it; the \
CLI then signs in in their browser and keeps the tokens itself, and you never see a URL, code or token. Don't ask the owner \
to run `claude` or /mcp themselves, or to paste anything in the chat. You get a message when the sign-in finishes or they \
dismiss the card (nothing waits)."
    )]
    async fn pons_connector_signin(
        &self,
        Parameters(args): Parameters<ConnectorSigninArgs>,
    ) -> Result<CallToolResult, McpError> {
        let cwd = self.repo(args.repo);
        let (root, lane) = match pons_api::chat::secrets::ask_target(&cwd, args.lane) {
            Ok(target) => target,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        let by = pons_api::chat::approvals::run_actor().or(args.actor);
        let asked = dispatch(
            &root,
            Request::ChatConnectorAsk {
                name: args.name,
                clients: args.clients.unwrap_or_default(),
                reason: args.reason,
                lane,
                by,
            },
        )
        .await;
        Self::reply(asked)
    }

    #[tool(
        description = "Ask the owner for a secret you need (an API key, a token, a password): a card shows in your chat, \
in the app and on the phone, with a masked field only the owner can fill in. The value goes into the keychain, never into \
the chat, its history or your context. Don't ask the owner to paste or type a secret in the chat; ask with this. You get a \
message when they save it or decline (nothing waits). Then use it only by name in one command: pons_secret_run with \
secrets: [NAME]. The command gets the real value; its output comes back with the value replaced by [secret:NAME]."
    )]
    async fn pons_secret_ask(
        &self,
        Parameters(args): Parameters<SecretAskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let cwd = self.repo(args.repo);
        let (root, lane) = match pons_api::chat::secrets::ask_target(&cwd, args.lane) {
            Ok(target) => target,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        let by = pons_api::chat::approvals::run_actor().or(args.actor);
        let asked = dispatch(
            &root,
            Request::ChatSecretAsk {
                name: args.name,
                reason: args.reason,
                scope: args.scope,
                lane,
                by,
            },
        )
        .await;
        Self::reply(asked)
    }

    #[tool(
        description = "Read-only: a chat's secret requests and the secrets saved from them (pons_secret_ask): id, name, \
reason, status (open, saved, declined, expired, gone), who may use it, when it expires and how often it was used. Never values."
    )]
    async fn pons_secret_requests(
        &self,
        Parameters(args): Parameters<SecretRequestsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let cwd = self.repo(args.repo);
        let (root, lane) = match pons_api::chat::secrets::ask_target(&cwd, args.lane) {
            Ok(target) => target,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        Self::reply(
            dispatch(
                &root,
                Request::ChatSecrets {
                    lane,
                    all: args.all,
                },
            )
            .await,
        )
    }

    #[tool(
        description = "The owner's: save the secret a request (pons_secret_ask) asks for, into this computer's keychain. \
Pass from_env (an environment variable of the Pons MCP server); a plain value is refused unless allow_inline=true, because \
transcripts keep tool arguments. Refused for chats and agents: the app's card is the way to fill one in."
    )]
    async fn pons_secret_fill(
        &self,
        Parameters(args): Parameters<SecretFillArgs>,
    ) -> Result<CallToolResult, McpError> {
        let name = format!("request #{}", args.id);
        let value = match Self::secret_value(&name, args.from_env, args.value, args.allow_inline) {
            Ok(v) => v,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        let Some(request) = pons_api::chat::secrets::find(args.id) else {
            return Self::reply::<()>(Err(format!(
                "no secret request #{} on this computer",
                args.id
            )));
        };
        Self::reply(
            dispatch(
                std::path::Path::new(&request.repo),
                Request::ChatSecretFill {
                    id: args.id,
                    value: pons_core::broker::SecretValue::new(value),
                    scope: args.scope,
                    lasts: args.expires,
                    by: None,
                },
            )
            .await,
        )
    }

    #[tool(
        description = "The owner's: turn a secret request down (the agent is told). Refused for chats and agents."
    )]
    async fn pons_secret_decline(
        &self,
        Parameters(args): Parameters<SecretRequestIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some(request) = pons_api::chat::secrets::find(args.id) else {
            return Self::reply::<()>(Err(format!(
                "no secret request #{} on this computer",
                args.id
            )));
        };
        Self::reply(
            dispatch(
                std::path::Path::new(&request.repo),
                Request::ChatSecretDecline {
                    id: args.id,
                    by: None,
                },
            )
            .await,
        )
    }

    #[tool(
        description = "The owner's: delete the secret saved from a request: no command gets it any more and it leaves the \
keychain. Refused for chats and agents."
    )]
    async fn pons_secret_delete(
        &self,
        Parameters(args): Parameters<SecretRequestIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some(request) = pons_api::chat::secrets::find(args.id) else {
            return Self::reply::<()>(Err(format!(
                "no secret request #{} on this computer",
                args.id
            )));
        };
        Self::reply(
            dispatch(
                std::path::Path::new(&request.repo),
                Request::ChatSecretDelete {
                    id: args.id,
                    by: None,
                },
            )
            .await,
        )
    }

    #[tool(
        description = "Change what a repo inherits from the shared-assets library (.pons/assets.toml): add or remove \
references (kind:name, e.g. profile:rust, mcp:github), or disable/enable an inherited asset. Run pons_assets_apply after."
    )]
    async fn pons_assets_inherit(
        &self,
        Parameters(args): Parameters<AssetsInheritArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::assets_inherit(
            &repo,
            &args.add.unwrap_or_default(),
            &args.remove.unwrap_or_default(),
            &args.disable.unwrap_or_default(),
            &args.enable.unwrap_or_default(),
        ))
    }

    #[tool(
        description = "Materialize a repo's inherited library assets: .mcp.json (Claude Code), .codex/config.toml (Codex), \
.claude/skills, .agents/skills, .claude/agents, and rules between markers in AGENTS.md. Idempotent; never writes secret \
values (MCP servers get ${NAME} / env_vars). dry_run returns the diff without writing."
    )]
    async fn pons_assets_apply(
        &self,
        Parameters(args): Parameters<AssetsApplyArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::assets_apply(
            &repo,
            &pons_api::AssetsApplyOptions {
                tool: args.tool,
                dry_run: args.dry_run.unwrap_or(false),
                force: args.force.unwrap_or(false),
                inherit: args.inherit.unwrap_or_default(),
            },
        ))
    }

    #[tool(
        description = "Check every registered repo that inherits library assets: which ones have materialized files that differ \
from their inheritance (hand edits, or the library changed), and what pons_assets_apply would change."
    )]
    async fn pons_assets_drift(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::assets_drift())
    }

    #[tool(
        description = "List the shared-assets library (~/.pons/library): MCP servers, skills, agents, rules and profiles, \
with the kind:name references repos inherit."
    )]
    async fn pons_library_list(
        &self,
        Parameters(args): Parameters<LibraryListArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::library_list(args.kind.as_deref()))
    }

    #[tool(
        description = "Import an asset into the library from a file or an existing repo: an MCP server from .mcp.json / \
~/.claude.json / Codex config.toml (secrets become pons-secret:NAME references), a skill directory, an agent file, or a \
rule (a markdown file or one section of AGENTS.md)."
    )]
    async fn pons_library_add(
        &self,
        Parameters(args): Parameters<LibraryAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        let from = self.default_repo.join(&args.from);
        Self::reply(pons_api::library_add(
            &args.kind,
            &args.name,
            &from,
            args.entry.as_deref(),
            args.force.unwrap_or(false),
        ))
    }

    #[tool(
        description = "Show a library asset (kind:name) with its content, files, secret references or profile expansion."
    )]
    async fn pons_library_show(
        &self,
        Parameters(args): Parameters<LibraryRefArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::library_show(&args.reference))
    }

    #[tool(
        description = "Remove an asset (kind:name) from the library. Reports profiles that still include it."
    )]
    async fn pons_library_remove(
        &self,
        Parameters(args): Parameters<LibraryRefArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::library_remove(&args.reference))
    }

    #[tool(
        description = "Make a library profile: a named set of assets (kind:name references, profiles included) a repo can inherit."
    )]
    async fn pons_library_profile_new(
        &self,
        Parameters(args): Parameters<ProfileNewArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::library_profile_new(
            &args.name,
            &args.include,
            args.description.as_deref(),
            args.force.unwrap_or(false),
        ))
    }

    #[tool(
        description = "Change a library profile: add or remove references, or set its description."
    )]
    async fn pons_library_profile_edit(
        &self,
        Parameters(args): Parameters<ProfileEditArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::library_profile_edit(
            &args.name,
            &args.add.unwrap_or_default(),
            &args.remove.unwrap_or_default(),
            args.description.as_deref(),
        ))
    }

    #[tool(description = "List library profiles with what each expands to.")]
    async fn pons_library_profile_list(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::library_profile_list())
    }

    #[tool(
        description = "Start a coding agent (Claude Code or Codex, non-interactive) in a new lane on a task, in the background. \
Use it to delegate work in parallel; check on it with pons_agents / pons_agent_log, then pons_review and pons_land. \
Choose subscription, model and effort per job from pons_agent_options (cheap and fast for simple work, strongest for hard problems); \
omitted ones come from the agent settings, and without a subscription Pons balances across the allowed ones. \
With queue=true it queues behind the lane's running agent (one agent per lane; e.g. coder, then tester, then reviewer \
with role=...), starting when the lane is idle; a failed step pauses the queue unless continue_on_failure."
    )]
    async fn pons_agent_start(
        &self,
        Parameters(args): Parameters<AgentStartArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        // Workers can't start agents; coordinators start workers through tasks.
        if let Err(e) =
            pons_api::check_agent_start(&repo, std::env::var("PONS_LANE").ok().as_deref())
        {
            return Self::reply::<()>(Err(e));
        }
        let queue = args.queue.unwrap_or(false);
        let options = pons_api::AgentStartOptions {
            lane: args.lane,
            task: args.task.unwrap_or_default(),
            agent: args.agent.unwrap_or_default(),
            model: args.model,
            scope: args.scope.unwrap_or_default(),
            exclusive: args.exclusive.unwrap_or(false),
            issue: args.issue,
            subscription: args.subscription,
            effort: args.effort,
            preset: args.preset,
            role: args.role,
            tier: args.tier,
            queue,
            continue_on_failure: args.continue_on_failure.unwrap_or(false),
            // The owner's, in the app or their own terminal: not a tool's.
            without_sandbox: false,
        };
        if let Some(id) = args.thread_id {
            if self.enforcement.is_some() || approvals::in_run() {
                return Self::reply::<()>(Err(
                    "conversation dispatch requires the local owner".into()
                ));
            }
            return Self::reply(pons_api::chat::threads::start_worker(&repo, &id, &options).await);
        }
        if queue {
            return Self::reply(pons_api::agent_start_queued(&repo, &options).await);
        }
        Self::reply(pons_api::agent_start_with(&repo, &options).await)
    }

    #[tool(
        description = "The agents queued in a lane (next first), why the queue is paused if it is, and the lane's current run. \
resume=true restarts a queue paused by a failed step."
    )]
    async fn pons_agent_queue(
        &self,
        Parameters(args): Parameters<AgentQueueArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::agent_queue(&repo, &args.lane, args.resume.unwrap_or(false)).await)
    }

    #[tool(description = "Remove a queued agent from a lane's queue (id from pons_agent_queue).")]
    async fn pons_agent_unqueue(
        &self,
        Parameters(args): Parameters<AgentUnqueueArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::agent_unqueue(&repo, &args.lane, &args.id))
    }

    #[tool(
        description = "List coding agents started by Pons, with their lane, task and whether they're still running."
    )]
    async fn pons_agents(
        &self,
        Parameters(args): Parameters<AgentListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = args.repo.map(|r| self.default_repo.join(r));
        Self::reply(pons_api::agent_list(repo.as_deref()))
    }

    #[tool(description = "Show the end of a Pons-started agent's output (up to 64 KB).")]
    async fn pons_agent_log(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::agent_log(&repo, &args.lane, 64 * 1024))
    }

    #[tool(description = "Stop a running Pons-started agent. Its lane and edits stay.")]
    async fn pons_agent_stop(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::agent_stop(&repo, &args.lane))
    }

    #[tool(
        description = "Send a Pons-started lane agent (Claude Code) a follow-up message: steer it or answer its question. \
It resumes the agent's session in the same lane, at once if it's idle, else queued until its current turn ends (queued messages \
run together as one turn). Refused once the lane has landed or been removed (the agent chat is then archived), and from lane \
agents themselves. Returns the message id; follow the answer with pons_agent_chat_log since=id-1."
    )]
    async fn pons_agent_send(
        &self,
        Parameters(args): Parameters<AgentSendArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let from = match args.actor.or_else(|| std::env::var("PONS_ACTOR").ok()) {
            Some(actor) => match actor.parse::<Actor>() {
                Ok(a) => Some(a.to_string()),
                Err(e) => return Err(McpError::invalid_params(e.0, None)),
            },
            None => None,
        };
        Self::reply(
            pons_api::agent_send(
                &repo,
                &args.lane,
                &pons_api::AgentSendOptions {
                    text: args.message,
                    from,
                    // A lane agent's tools run with $PONS_LANE set.
                    from_lane: std::env::var("PONS_LANE").ok(),
                    model: args.model,
                    effort: args.effort,
                    attachments: attachment_inputs(&repo, &args.attachments),
                },
            )
            .await,
        )
    }

    #[tool(
        description = "A Pons-started lane agent's chat transcript (its first run and every follow-up turn): entries \
(user, turn_start, assistant, tool_call, tool_result, turn_end with estimated API-equivalent cost, notice) and status (running, \
queued, session_id, archived, can_send). Use since (a seq) with wait_ms to wait for new entries."
    )]
    async fn pons_agent_chat_log(
        &self,
        Parameters(args): Parameters<AgentChatLogArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let wait = args
            .wait_ms
            .map(|ms| std::time::Duration::from_millis(ms.min(pons_api::AGENT_CHAT_MAX_WAIT_MS)));
        Self::reply(pons_api::agent_chat_log(&repo, &args.lane, args.since, args.limit, wait).await)
    }

    #[tool(
        description = "Approvals waiting for a person: permission requests from the main chat's turns and lane agents \
(e.g. a Bash command, a web fetch, landing), and Pons's own (a landing that changes protected paths or adds what look \
like secrets). Each has an id, the tool, its input, a summary and who asked. all=true includes recently answered ones."
    )]
    async fn pons_chat_approvals(
        &self,
        Parameters(args): Parameters<ChatApprovalsArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::ChatApprovals {
                all: args.all.unwrap_or(false),
            },
        )
        .await
    }

    #[tool(
        description = "Answer an approval as a PERSON: allow or deny (always=true with allow also allows the tool from now on, \
for the chat's session or the agent's lane). The waiting run continues at once. Only for apps acting on a human's click; \
refused for the main chat and agents."
    )]
    async fn pons_chat_answer(
        &self,
        Parameters(args): Parameters<ChatAnswerArgs>,
    ) -> Result<CallToolResult, McpError> {
        let allow = match args.answer.trim().to_lowercase().as_str() {
            "allow" | "yes" | "approve" => true,
            "deny" | "no" | "reject" => false,
            other => {
                return Err(McpError::invalid_params(
                    format!("answer must be allow or deny, not {other:?}"),
                    None,
                ));
            }
        };
        // The server's own identity wins (an agent harness sets it).
        let by = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .or(args.actor);
        self.run(
            args.repo,
            Request::ChatAnswer {
                answer: pons_api::ApprovalAnswer {
                    id: args.id,
                    allow,
                    always: args.always.unwrap_or(false),
                    message: args.message,
                    by,
                    answers: None,
                    asked_at: None,
                },
            },
        )
        .await
    }

    #[tool(
        description = "Answer a QUESTION the main chat or a lane agent asked (Claude Code's AskUserQuestion) as a PERSON: \
answers maps each question to the chosen option label (labels joined with \", \" for multiSelect) or the person's own \
text; dismiss=true declines it unanswered. The waiting run continues at once. Only for apps acting on a human's input; \
refused for the main chat and agents."
    )]
    async fn pons_chat_reply(
        &self,
        Parameters(args): Parameters<ChatReplyArgs>,
    ) -> Result<CallToolResult, McpError> {
        let dismiss = args.dismiss.unwrap_or(false);
        if !dismiss && args.answers.as_ref().is_none_or(|a| a.is_empty()) {
            return Err(McpError::invalid_params(
                "give answers (question -> answer) or dismiss=true",
                None,
            ));
        }
        let by = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .or(args.actor);
        self.run(
            args.repo,
            Request::ChatAnswer {
                answer: pons_api::ApprovalAnswer {
                    id: args.id,
                    allow: !dismiss,
                    always: false,
                    message: args.message,
                    by,
                    answers: if dismiss { None } else { args.answers },
                    asked_at: None,
                },
            },
        )
        .await
    }

    #[tool(
        description = "The main chat's approval mode, which also applies to the repo's lane agents (#144): ask (anything \
the rules don't allow asks a person), auto (Claude Code's auto mode: safe actions run, risky ones become approval cards), \
full (nothing asks), or default (follow approval_mode in the agent settings). Landing protected paths and secrets always \
ask. Without mode, returns the chat status (approval_mode, approval_mode_chosen). Changing it is the OWNER's: only for \
apps acting on a human's click; refused for the main chat and agents."
    )]
    async fn pons_chat_mode(
        &self,
        Parameters(args): Parameters<ChatModeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some(mode) = args.mode.filter(|m| !m.trim().is_empty()) else {
            return self.run(args.repo, Request::ChatStatus).await;
        };
        let mode = mode.trim().to_lowercase();
        if !["ask", "auto", "full", "default"].contains(&mode.as_str()) {
            return Err(McpError::invalid_params(
                format!("mode must be ask, auto, full or default, not {mode:?}"),
                None,
            ));
        }
        // The server's own identity wins (an agent harness sets it).
        let by = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty());
        self.run(args.repo, Request::ChatMode { mode, by }).await
    }

    #[tool(
        description = "Claude Code's permission prompt for Pons chat turns and lane agents (--permission-prompt-tool); \
not for calling directly. Applies the Pons policy and, when it says ask, waits for a person's answer in the chat."
    )]
    async fn pons_permission_prompt(
        &self,
        Parameters(args): Parameters<PermissionPromptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some(ctx) = pons_api::chat::approvals::RunContext::from_env(&self.default_repo) else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "pons_permission_prompt is only for Pons chat turns and agent runs",
            )]));
        };
        let reply = pons_api::chat::approvals::permission_prompt(
            &ctx,
            &self.default_repo,
            &args.tool_name,
            &args.input,
            args.tool_use_id,
        )
        .await;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            reply.to_string(),
        )]))
    }

    #[tool(
        description = "Run a shell command as a PERSON in a chat (like typing !<command> in the app's composer, or a code \
block's Run here): in the repo root for the main chat, or the lane's directory with lane=. It runs as the local user with \
their login shell's PATH and keeps running until it exits or is stopped (pons_chat_run_stop). Its output streams into \
that chat's transcript and goes with the agent's next turn. Returns the command (id); wait_ms waits for it to finish and \
returns its output. Only for apps acting for a human; refused for the main chat and agents."
    )]
    async fn pons_chat_run(
        &self,
        Parameters(args): Parameters<ChatRunArgs>,
    ) -> Result<CallToolResult, McpError> {
        // The server's own identity wins (an agent harness sets it).
        let by = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .or(args.actor);
        let repo = self.repo(args.repo);
        let started = match dispatch(
            &repo,
            Request::ChatRun {
                command: args.command,
                lane: args.lane.clone(),
                by,
            },
        )
        .await
        .and_then(|v| {
            serde_json::from_value::<pons_api::chat::shell::ShellCommand>(v)
                .map_err(|e| e.to_string())
        }) {
            Ok(cmd) => cmd,
            Err(e) => return Ok(CallToolResult::error(vec![ContentBlock::text(e)])),
        };
        let wait = std::time::Duration::from_millis(args.wait_ms.unwrap_or(0).min(120_000));
        if wait.is_zero() {
            return Self::reply(Ok(started));
        }
        let deadline = std::time::Instant::now() + wait;
        loop {
            let output = dispatch(
                &repo,
                Request::ChatRunOutput {
                    id: started.id,
                    lane: args.lane.clone(),
                    offset: None,
                },
            )
            .await
            .and_then(|v| {
                serde_json::from_value::<pons_api::chat::shell::ShellOutput>(v)
                    .map_err(|e| e.to_string())
            });
            match output {
                Ok(o) if o.command.running && std::time::Instant::now() < deadline => {}
                other => return Self::reply(other),
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    #[tool(
        description = "Stop a person's ! command (pons_chat_run): TERM its process group, then KILL it after a few seconds. \
Only for apps acting for a human; refused for the main chat and agents."
    )]
    async fn pons_chat_run_stop(
        &self,
        Parameters(args): Parameters<ChatRunIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::ChatRunStop {
                id: args.id,
                lane: args.lane,
            },
        )
        .await
    }

    #[tool(
        description = "A ! command's output (terminal colours stripped) and state (running, exit_code, stopped): the last \
1 MB, or from offset (next_offset of an earlier read) to follow it."
    )]
    async fn pons_chat_run_output(
        &self,
        Parameters(args): Parameters<ChatRunOutputArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::ChatRunOutput {
                id: args.id,
                lane: args.lane,
                offset: args.offset,
            },
        )
        .await
    }

    /// The repo's main chat runs this server with $PONS_CHAT set; it must not
    /// message, stop or reset itself (that would loop).
    fn refuse_in_chat(tool: &str) -> Option<CallToolResult> {
        matches!(RunVars::from_env(), Some(RunVars::Chat(_))).then(|| {
            CallToolResult::error(vec![ContentBlock::text(format!(
                "{tool} isn't available to the main chat itself"
            ))])
        })
    }

    #[tool(
        description = "Send the repo's main chat (a Claude Code orchestrator that works only through Pons) a message. \
It runs as the next turn, queued behind a running one. Returns the message id; follow the answer with pons_chat_log since=id-1. \
repo=\"@general\" talks to the general chat instead (not tied to a repo; it works in ~/.pons/general and reaches any registered \
repo through Pons); every pons_chat_* tool takes it."
    )]
    async fn pons_chat_send(
        &self,
        Parameters(args): Parameters<ChatSendArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_in_chat("pons_chat_send") {
            return Ok(refused);
        }
        let from = Some(
            crate::chat_message_actor(args.actor)
                .map_err(|e| McpError::invalid_params(e.to_string(), None))?,
        );
        let base = self.repo(args.repo.clone());
        let attachments = attachment_inputs(&base, &args.attachments);
        self.run(
            args.repo,
            Request::ChatSend {
                subscription: args.subscription,
                text: args.message,
                from,
                model: args.model,
                effort: args.effort,
                attachments,
                general_relay: false,
            },
        )
        .await
    }

    #[tool(
        description = "The main chat's transcript: user messages, assistant text, tool calls and results, turn starts and ends \
(with cost). Entries after `since` (a seq), else the last `limit`; wait_ms waits for new ones."
    )]
    async fn pons_chat_log(
        &self,
        Parameters(args): Parameters<ChatLogArgs>,
    ) -> Result<CallToolResult, McpError> {
        let request = Request::ChatLog {
            since: args.since,
            limit: args.limit,
            wait_ms: args.wait_ms,
            decisions_rev: None,
        };
        if let Some(elsewhere) = self.read_elsewhere(&args.repo, &request).await {
            return elsewhere;
        }
        self.run(args.repo, request).await
    }

    #[tool(
        description = "Local owner conversation catalog. Create, list, open, snapshot, preflight, checkpoint, observe, hold, release_reviewed, release_hold, send, stop, stop_worker, archive, restore, rename or connect. Messages run on the local daemon. Archiving preserves work."
    )]
    async fn pons_chat_threads(
        &self,
        Parameters(args): Parameters<ThreadArgs>,
    ) -> Result<CallToolResult, McpError> {
        if self.enforcement.is_some() || std::env::var_os("PONS_DOOR").is_some() {
            return Self::reply::<()>(Err("owner only".into()));
        }
        self.run(
            None,
            args.request()
                .map_err(|e| McpError::invalid_params(e.to_string(), None))?,
        )
        .await
    }

    #[tool(
        description = "Open the main chat: creates its current session if there isn't one (created=true) and returns the \
session's last `limit` entries (default 200) and status. Doesn't start the agent or cost anything: the selected provider runs when the \
first message is sent with pons_chat_send (status.agent_started says whether it has run this session). repo=\"@general\" \
opens the general chat (status.general is true)."
    )]
    async fn pons_chat_open(
        &self,
        Parameters(args): Parameters<ChatOpenArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ChatOpen { limit: args.limit })
            .await
    }

    #[tool(
        description = "Whether the main chat is running a turn, what's queued, its session (number, Claude Code session, lanes it \
created, whether it's ending), context use (context_tokens of context_limit) and cost_usd, the estimated API-equivalent cost so \
far (not a charge on a subscription), background_tasks: the live process's running background tasks (e.g. a dev server it \
started; they stop when the process idles out or closes), and foreground_tasks: what the running turn runs in the foreground \
(each with its tool_use_id). The general chat may pass a project on another computer by its reference from \
pons_general_status."
    )]
    async fn pons_chat_status(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(elsewhere) = self.read_elsewhere(&args.repo, &Request::ChatStatus).await {
            return elsewhere;
        }
        self.run(args.repo, Request::ChatStatus).await
    }

    #[tool(
        description = "Stop the main chat's running turn (kills its process). Queued messages run next unless clear_queue. background: true also stops the chat's background tasks (pons_chat_status background_tasks)."
    )]
    async fn pons_chat_stop(
        &self,
        Parameters(args): Parameters<ChatStopArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_in_chat("pons_chat_stop") {
            return Ok(refused);
        }
        self.run(
            args.repo,
            Request::ChatStop {
                clear_queue: args.clear_queue.unwrap_or(false),
                background: args.background.unwrap_or(false),
            },
        )
        .await
    }

    #[tool(
        description = "Stop ONE of the chat's background commands by its task id from pons_chat_status background_tasks \
(or the tool_use id of its call), without stopping the turn: Claude Code is asked to stop it, and the task shows stopping \
until it ends. The transcript notes who stopped it and the chat is told not to rerun it. Only for apps acting for a human; \
refused for the main chat and agents."
    )]
    async fn pons_chat_task_stop(
        &self,
        Parameters(args): Parameters<ChatTaskStopArgs>,
    ) -> Result<CallToolResult, McpError> {
        // The server's own identity wins (an agent harness sets it).
        let by = std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .or(args.actor);
        self.run(args.repo, Request::ChatTaskStop { id: args.id, by })
            .await
    }

    #[tool(
        description = "Take back a message sent to the main chat that's still queued (no turn has taken it in): it leaves \
the queue, so the chat never sees it, and a message_unsent transcript entry hides it. Returns the message (text, \
attachments) so it can be edited and sent again. A message sent mid-turn waits for the turn's next step (next_step \
in the queue) and can be taken back until then. Refused once the running turn has it (stop the turn instead)."
    )]
    async fn pons_chat_unsend(
        &self,
        Parameters(args): Parameters<ChatUnsendArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_in_chat("pons_chat_unsend") {
            return Ok(refused);
        }
        let by = match args.actor.or_else(|| std::env::var("PONS_ACTOR").ok()) {
            Some(actor) => match actor.parse::<Actor>() {
                Ok(a) => Some(a.to_string()),
                Err(e) => return Err(McpError::invalid_params(e.0, None)),
            },
            None => None,
        };
        self.run(args.repo, Request::ChatUnsend { id: args.id, by })
            .await
    }

    #[tool(
        description = "Read back a file sent with a main-chat message, by the message's id and the attachment's \
place in it (from 0); never by path. Images come as a small thumbnail (JPEG, at most `max` px, default 320) unless \
full=true, which returns the stored file of any type. Returns name, mime, stored_mime, size (stored bytes), full, \
width/height; images also come as an image block (and `data` is left out of the text), other files carry base64 `data`. Read-only."
    )]
    async fn pons_chat_attachment(
        &self,
        Parameters(args): Parameters<ChatAttachmentArgs>,
    ) -> Result<CallToolResult, McpError> {
        let request = Request::ChatAttachment {
            message: args.message,
            index: args.index,
            full: args.full,
            max: args.max,
        };
        let mut value = match dispatch(&self.repo(args.repo), request).await {
            Ok(value) => value,
            Err(message) => return Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        };
        let mime = value["mime"].as_str().unwrap_or_default().to_owned();
        let image = mime.starts_with("image/") && mime != "image/svg+xml";
        let data = if image {
            value.as_object_mut().and_then(|o| o.remove("data"))
        } else {
            None
        };
        let mut content = vec![ContentBlock::text(
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
        )];
        if let Some(serde_json::Value::String(data)) = data {
            content.push(ContentBlock::image(data, mime));
        }
        Ok(CallToolResult::success(content))
    }

    #[tool(
        description = "Start a new Claude Code session for the main chat; the old transcript is archived. Refused while a turn runs."
    )]
    async fn pons_chat_reset(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_in_chat("pons_chat_reset") {
            return Ok(refused);
        }
        self.run(args.repo, Request::ChatReset).await
    }

    #[tool(
        description = "Which Pons events wake the repo's main chat (each starts a turn, batched): agent finished, checks \
failed, lane ready, approval needed, landed, queue failed. With no arguments, the settings; `on` is the master switch, \
`enable`/`disable` switch kinds. Events the chat caused itself never wake it. Also the failure alerts this chat gets as a \
watcher (a command failing mid-turn in a watched project's chat, for repo \"@general\", or in one of this repo's agents): \
`failures` is their switch, `failure_every_secs` the rate limit (one budget for all the chats it watches), `risky_add`/`risky_remove` the patterns \
whose failures always alert."
    )]
    async fn pons_chat_events(
        &self,
        Parameters(args): Parameters<ChatEventsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let enable = args.enable.unwrap_or_default();
        let disable = args.disable.unwrap_or_default();
        let risky_add = args.risky_add.unwrap_or_default();
        let risky_remove = args.risky_remove.unwrap_or_default();
        let change = args.on.is_some()
            || !enable.is_empty()
            || !disable.is_empty()
            || args.failures.is_some()
            || args.failure_every_secs.is_some()
            || !risky_add.is_empty()
            || !risky_remove.is_empty();
        if change && let Some(refused) = Self::refuse_in_chat("changing pons_chat_events") {
            return Ok(refused);
        }
        self.run(
            args.repo,
            Request::ChatEvents {
                on: args.on,
                enable,
                disable,
                failures: args.failures,
                failure_every_secs: args.failure_every_secs,
                risky_add,
                risky_remove,
            },
        )
        .await
    }

    #[tool(
        description = "End the main chat's session: a final turn settles the lanes this session created (lands what's ready, \
removes empty ones, leaves a pons_note handoff on unfinished ones) and writes a session summary. Then the transcript is archived \
(read-only) and the next message starts a fresh session whose first turn gets a briefing from Pons state instead of the old \
transcript. Returns the settle turn's message id (follow it with pons_chat_log since=id-1). Use pons_chat_reset to skip settling."
    )]
    async fn pons_chat_end(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_in_chat("pons_chat_end") {
            return Ok(refused);
        }
        self.run(args.repo, Request::ChatEnd).await
    }

    #[tool(
        description = "End your own session after the requested handoff. Write handoff notes and review open decisions, call this tool, then make your final message the session summary (Done, Landed, Still open, Decisions, Next action) with nothing after it. Pons archives only when this turn finishes successfully, using that final answer as the summary; no second settle turn. Requires a triggering message from a person or General. Event-only turns and lane agents are refused. No arguments: the chat and requester come from Pons state."
    )]
    async fn pons_chat_handoff_end(&self) -> Result<CallToolResult, McpError> {
        self.run(None, Request::ChatHandoffEnd).await
    }

    #[tool(
        description = "The main chat's sessions, oldest first: archived ones (how they ended, turns, estimated API-equivalent \
cost, lanes created, summary) and the current one."
    )]
    async fn pons_chat_sessions(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ChatSessions).await
    }

    #[tool(
        description = "One main-chat session (archived or current) with its full transcript and summary."
    )]
    async fn pons_chat_show(
        &self,
        Parameters(args): Parameters<ChatSessionArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ChatShow { id: args.id }).await
    }

    #[tool(
        description = "Delete an archived main-chat session (transcript, logs and summary). The current session can't be deleted."
    )]
    async fn pons_chat_delete(
        &self,
        Parameters(args): Parameters<ChatSessionArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_in_chat("pons_chat_delete") {
            return Ok(refused);
        }
        self.run(args.repo, Request::ChatDelete { id: args.id })
            .await
    }

    #[tool(
        description = "The briefing a fresh main-chat session starts with, built from Pons state: the last session's summary, \
open lanes with owners and handoff notes, running agents, the landing queue, open issues and recent landings."
    )]
    async fn pons_chat_briefing(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ChatBriefing).await
    }

    /// The chat whose decisions a call changes: inside a chat always its own
    /// (whatever `repo` says), and none for a lane agent.
    fn decision_chat(tool: &str, repo: Option<String>) -> Result<Option<String>, CallToolResult> {
        use pons_api::chat::approvals::RunContext;
        match RunContext::from_env(Path::new(".")) {
            Some(RunContext::Chat { root }) => Ok(Some(root.to_string_lossy().into_owned())),
            Some(RunContext::Agent { .. }) => Err(CallToolResult::error(vec![ContentBlock::text(
                format!("{tool} is the chat's; say what needs deciding in your answer"),
            )])),
            None => Ok(repo),
        }
    }

    /// Which client closes a decision (L138): this MCP server.
    fn via() -> Option<pons_api::via::Via> {
        Some(pons_api::via::Via::said(pons_api::via::ClientKind::Mcp))
    }

    /// Who this server acts as, if its environment says.
    fn env_actor() -> Option<String> {
        std::env::var("PONS_ACTOR")
            .ok()
            .filter(|a| !a.trim().is_empty())
    }

    #[tool(
        description = "The chat's open decisions for the owner (L116), oldest first: id, question, context, options, which one \
is recommended and why. all=true adds the latest closed ones with their state (answered with `answer`, dismissed or withdrawn)."
    )]
    async fn pons_decisions(
        &self,
        Parameters(args): Parameters<DecisionsArgs>,
    ) -> Result<CallToolResult, McpError> {
        use pons_api::chat::approvals::RunContext;
        let own = match RunContext::from_env(Path::new(".")) {
            Some(RunContext::Chat { root }) => Some(root.to_string_lossy().into_owned()),
            _ => None,
        };
        self.run(
            args.repo.or(own),
            Request::ChatDecisions {
                all: args.all.unwrap_or(false),
            },
        )
        .await
    }

    #[tool(
        description = "Record decisions you're asking the owner for (L116), so they don't get lost in the chat: each shows by \
the composer and on the Decisions page until it's answered, with your options as buttons. Doesn't wait: carry on without repeating the question in prose. The owner's click arrives as their message (\"Decision <id>: ... My answer: ...\"); if they answer in the chat \
instead, use pons_decision_mark."
    )]
    async fn pons_decision_add(
        &self,
        Parameters(args): Parameters<DecisionAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        use pons_api::chat::decisions::{DecisionOption, NewDecision};
        let repo = match Self::decision_chat("pons_decision_add", args.repo) {
            Ok(repo) => repo,
            Err(refused) => return Ok(refused),
        };
        let decisions = args
            .decisions
            .into_iter()
            .map(|d| NewDecision {
                question: d.question,
                context: d.context,
                options: d
                    .options
                    .into_iter()
                    .map(|o| DecisionOption {
                        label: o.label,
                        description: o.description,
                    })
                    .collect(),
                recommended: d.recommended,
                reason: d.reason,
            })
            .collect();
        self.run(
            repo,
            Request::ChatDecisionAdd {
                decisions,
                by: Self::env_actor(),
            },
        )
        .await
    }

    #[tool(
        description = "Take back open decisions that no longer apply (L116), e.g. the work changed or you found the answer."
    )]
    async fn pons_decision_withdraw(
        &self,
        Parameters(args): Parameters<DecisionWithdrawArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = match Self::decision_chat("pons_decision_withdraw", args.repo) {
            Ok(repo) => repo,
            Err(refused) => return Ok(refused),
        };
        self.run(
            repo,
            Request::ChatDecisionWithdraw {
                ids: args.ids,
                reason: args.reason,
                by: Self::env_actor(),
                via: Self::via(),
            },
        )
        .await
    }

    #[tool(
        description = "Record that the owner answered a decision in the chat (L116), e.g. \"A for the first\". Only what they \
actually said: it needs a message from a person sent after the decision was recorded. Sends nothing. In the general chat, \
repo=<project> marks that project's decision (from pons_general_status) that the owner answered in the general chat: it \
closes there and the project's chat is told the answer."
    )]
    async fn pons_decision_mark(
        &self,
        Parameters(args): Parameters<DecisionMarkArgs>,
    ) -> Result<CallToolResult, McpError> {
        let in_general = match Self::project_from_general(args.repo.as_deref()) {
            Ok(project) => project,
            Err(refused) => return Ok(refused),
        };
        let from_general = in_general.is_some();
        let repo = match in_general {
            Some(project) => Some(project),
            None => match Self::decision_chat("pons_decision_mark", args.repo) {
                Ok(repo) => repo,
                Err(refused) => return Ok(refused),
            },
        };
        self.run(
            repo,
            Request::ChatDecisionMark {
                id: args.id,
                answer: args.answer,
                message: args.message,
                by: Self::env_actor(),
                via: Self::via(),
                in_general: from_general,
            },
        )
        .await
    }

    /// The project whose decision the general chat marks (decision-sync):
    /// Some when this server is the general chat's and `repo` names a
    /// project on this computer. A project on another computer is refused:
    /// what the owner said in General is on this one.
    fn project_from_general(repo: Option<&str>) -> Result<Option<String>, CallToolResult> {
        use pons_api::chat::approvals::RunContext;
        use pons_api::chat::general;
        let Some(Some(RunContext::Chat { root })) =
            repo.map(|_| RunContext::from_env(Path::new(".")))
        else {
            return Ok(None);
        };
        let repo = repo.unwrap_or_default().trim();
        if !general::is_general(&root)
            || repo.is_empty()
            || general::resolve(Path::new(repo)).is_some()
        {
            return Ok(None);
        }
        if elsewhere::is_reference(repo) {
            return Err(CallToolResult::error(vec![ContentBlock::text(
                "pons_decision_mark marks a project's decision from the general chat only for projects on this computer; \
for one on another computer, tell its chat with pons_general_send",
            )]));
        }
        Ok(Some(repo.to_owned()))
    }

    #[tool(
        description = "Owner only. Ask about an open decision with clarify, request_id and expected_rev. This records the question and explanation without submitting an answer or running work. To close the decision, explicitly send option or text instead. Refused for chats and agents."
    )]
    async fn pons_decision_answer(
        &self,
        Parameters(args): Parameters<DecisionAnswerArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::ChatDecisionAnswer {
                answer: pons_api::chat::decisions::DecisionAnswer {
                    id: args.id,
                    option: args.option,
                    text: args.text,
                    clarify: args.clarify,
                    request_id: args.request_id,
                    expected_rev: args.expected_rev,
                    // The server's own identity wins (an agent harness sets it).
                    // Nothing else is assumed (L138).
                    by: Self::env_actor().or(args.actor),
                    via: Self::via(),
                },
            },
        )
        .await
    }

    #[tool(
        description = "Dismiss a decision as a PERSON (L116): it closes unanswered and nothing is sent. Only for apps acting on \
a human's click; refused for chats and agents."
    )]
    async fn pons_decision_dismiss(
        &self,
        Parameters(args): Parameters<DecisionDismissArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::ChatDecisionDismiss {
                id: args.id,
                by: Self::env_actor().or(args.actor),
                via: Self::via(),
            },
        )
        .await
    }

    /// The general chat's tools that direct other chats: refused to repo
    /// chats and lane agents (only the general chat and people use them).
    fn refuse_outside_general(tool: &str) -> Option<CallToolResult> {
        let refused = match RunVars::from_env() {
            Some(RunVars::Chat(root)) => !pons_api::chat::general::is_general(&root),
            Some(RunVars::Lane(_)) => true,
            None => false,
        };
        refused.then(|| {
            CallToolResult::error(vec![ContentBlock::text(format!(
                "{tool} is the general chat's; repo chats and agents don't direct other chats"
            ))])
        })
    }

    fn general_repo() -> Option<String> {
        Some(pons_api::chat::general::GENERAL_ID.to_owned())
    }

    /// A tool naming a project on another machine (L117): only the general
    /// chat's own server passes that on (to ponsd, which sends it); lane
    /// agents, repo chats and agents outside Pons are refused.
    fn refuse_elsewhere<'a>(repos: impl IntoIterator<Item = &'a str>) -> Option<CallToolResult> {
        let named = repos.into_iter().any(elsewhere::is_reference);
        (named && !elsewhere::general_run())
            .then(|| CallToolResult::error(vec![ContentBlock::text(elsewhere::NOT_FOR_RUNS)]))
    }

    /// A chat read (`chat_log`, `chat_status`) of a project on another machine,
    /// for the general chat. None: `repo` is this machine's.
    async fn read_elsewhere(
        &self,
        repo: &Option<String>,
        request: &Request,
    ) -> Option<Result<CallToolResult, McpError>> {
        let repo = repo.as_deref().filter(|r| elsewhere::is_reference(r))?;
        if let Some(refused) = Self::refuse_elsewhere([repo]) {
            return Some(Ok(refused));
        }
        let request = match serde_json::to_value(request) {
            Ok(request) => request,
            Err(e) => return Some(Err(McpError::internal_error(e.to_string(), None))),
        };
        let remote = Request::GeneralRemote {
            repo: repo.to_owned(),
            request,
        };
        Some(self.run(Self::general_repo(), remote).await)
    }

    #[tool(
        description = "The general chat's view across projects (L112): every registered repo with its main chat's state (running, queue, pending approvals and questions for the owner, queued exit, session lanes), its running agents, its open secret requests from any of its chats, lane agents' included (open_secret_requests: names and reasons, never values; the owner fills them in from the app), whether a watch includes it and any message from the general chat it hasn't answered; plus the watches. For the general chat on the computer it lives on, also `machines`: the owner's other computers (L117), each with its projects in the same shape, where `path` is the reference (@machine:<id>:<path there>) to pass as `repo` to pons_general_send, pons_general_watch, pons_chat_log and pons_chat_status; a computer that can't be asked has `error` (offline, kept out) and its last known projects."
    )]
    async fn pons_general_status(&self) -> Result<CallToolResult, McpError> {
        let general = self.repo(Self::general_repo());
        let mut status = match dispatch(&general, Request::GeneralStatus).await {
            Ok(status) => status,
            Err(message) => return Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        };
        // The owner's other machines (L117): the general chat's own server asks
        // ponsd, which asks them.
        if elsewhere::general_run() && elsewhere::any_other() {
            match dispatch(&general, Request::GeneralMachines).await {
                Ok(machines) => status["machines"] = machines,
                Err(why) => status["machines_error"] = why.into(),
            }
        }
        Self::reply(Ok(status))
    }

    #[tool(
        description = "The general chat's watches (L112): the repos it watches, with the owner's instructions. Only watched repos' events reach the general chat."
    )]
    async fn pons_general_watches(&self) -> Result<CallToolResult, McpError> {
        self.run(Self::general_repo(), Request::GeneralWatches)
            .await
    }

    #[tool(
        description = "Start watching repos for the general chat (L112), only when the owner asks (\"watch A and B and decide based on Y\"). While on, those repos' notable events (agent finished, checks failed, protected paths need approval, landed, the landing queue failed, their chat or agents ask the owner something, a queued exit ended) come to the general chat as events, and it may message their chats (pons_general_send) to act within the instructions. Approvals stay the owner's. Watches end with pons_general_unwatch or when the general chat's session ends. A project on another of the owner's computers is named by its reference from pons_general_status (only the general chat, on the computer it lives on)."
    )]
    async fn pons_general_watch(
        &self,
        Parameters(args): Parameters<GeneralWatchArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_outside_general("pons_general_watch") {
            return Ok(refused);
        }
        if let Some(refused) = Self::refuse_elsewhere(args.repos.iter().map(String::as_str)) {
            return Ok(refused);
        }
        self.run(
            Self::general_repo(),
            Request::GeneralWatch {
                repos: args.repos,
                instructions: args.instructions,
                by: std::env::var("PONS_ACTOR").ok(),
            },
        )
        .await
    }

    #[tool(
        description = "Stop the general chat's watches (L112): one (id), some repos (in every watch), or all. Returns the watches left."
    )]
    async fn pons_general_unwatch(
        &self,
        Parameters(args): Parameters<GeneralUnwatchArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_outside_general("pons_general_unwatch") {
            return Ok(refused);
        }
        self.run(
            Self::general_repo(),
            Request::GeneralUnwatch {
                id: args.id,
                repos: args.repos.unwrap_or_default(),
                all: args.all.unwrap_or(false),
            },
        )
        .await
    }

    #[tool(
        description = "Message a repo's main chat from the general chat (L112): the same path as the owner's message, from agent:general-chat. The general chat steers repo chats only this way; it isn't their agents' parent. Its answer comes back to the general chat as an event (or read it with pons_chat_log repo=<repo>). A watched repo's chat is messaged without asking; any other only when the owner asked for it in this conversation (the owner is asked to allow it). A project on another of the owner's computers is named by its reference from pons_general_status (@machine:<id>:<path there>); that computer must be online."
    )]
    async fn pons_general_send(
        &self,
        Parameters(args): Parameters<GeneralSendArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(refused) = Self::refuse_outside_general("pons_general_send") {
            return Ok(refused);
        }
        if let Some(refused) = Self::refuse_elsewhere([args.repo.as_str()]) {
            return Ok(refused);
        }
        self.run(
            Self::general_repo(),
            Request::GeneralSend {
                repo: args.repo,
                text: args.message,
                from: Some(
                    crate::chat_message_actor(Some("agent:general-chat".into()))
                        .map_err(|e| McpError::invalid_params(e.to_string(), None))?,
                ),
            },
        )
        .await
    }

    #[tool(
        description = "Start a lane's dev server (a preview) in the background on a free port, stable per lane, and wait until \
it answers. Returns the url to try the change before landing. Runs [preview] run from the lane's pons.toml, else package.json's \
dev script, or `command` (the port is in $PORT). Fails with the server's output if it exits or isn't ready in time."
    )]
    async fn pons_preview_start(
        &self,
        Parameters(args): Parameters<PreviewStartArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let options = pons_api::PreviewOptions {
            lane: args.lane,
            command: args.command,
            timeout_secs: args.timeout_secs,
        };
        Self::reply(pons_api::preview_start(&repo, &options).await)
    }

    #[tool(
        description = "List lane previews (dev servers Pons started) with their url, command and whether they're still running."
    )]
    async fn pons_previews(
        &self,
        Parameters(args): Parameters<PreviewListArgs>,
    ) -> Result<CallToolResult, McpError> {
        if args.all.unwrap_or(false) {
            return Self::reply(pons_api::preview_list(None));
        }
        let repo = self.repo(args.repo);
        Self::reply(pons_api::preview_list(Some(&repo)))
    }

    #[tool(
        description = "A lane's preview (if any) and the command a preview there would run (plan), or why none can (plan_error)."
    )]
    async fn pons_preview_status(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::preview_status(&repo, &args.lane).await)
    }

    #[tool(
        description = "Stop a lane's preview (its whole process group). The lane and its edits stay."
    )]
    async fn pons_preview_stop(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::preview_stop(&repo, &args.lane))
    }

    #[tool(
        description = "Show the end of a lane preview's output (dev server logs), secrets redacted."
    )]
    async fn pons_preview_logs(
        &self,
        Parameters(args): Parameters<PreviewLogsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        let max = args.kb.unwrap_or(64) * 1024;
        Self::reply(pons_api::preview_logs(&repo, &args.lane, max))
    }

    #[tool(
        description = "Bring plain `git commit`s made in the repo's main checkout onto trunk (Pons does this automatically; this reports what happened and anything it couldn't adopt)."
    )]
    async fn pons_adopt(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Adopt).await
    }

    #[tool(description = "Fetch the git remote (e.g. GitHub) and bring trunk up to date with it.")]
    async fn pons_fetch(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Fetch).await
    }

    #[tool(
        description = "Push trunk to the git remote. Never forces; if the remote has new commits, fetch first. \
With `lane`, save that lane's work to `pons/wip/<lane>` on the remote instead (never trunk; if the branch moved on, a \
checkpoint commit with the lane's files goes on top, never a force push)."
    )]
    async fn pons_push(
        &self,
        Parameters(args): Parameters<PushArgs>,
    ) -> Result<CallToolResult, McpError> {
        let request = match args.lane {
            Some(lane) => Request::PushLane { lane },
            None => Request::Push,
        };
        self.run(args.repo, request).await
    }

    #[tool(
        description = "Show or set the repo's deploy command: a shell command a finished queued exit (pons_exit_queue) \
runs in the main checkout after pushing trunk. Unset, exits skip deploying. A person's setting: refused inside the main \
chat and agent runs."
    )]
    async fn pons_deploy(
        &self,
        Parameters(args): Parameters<DeployArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Deploy {
                set: args.set,
                clear: args.clear,
            },
        )
        .await
    }

    #[tool(
        description = "Queue an exit for the repo: when running agents (and the main chat) are done, it wraps up on \
its own. All clean: Pons tests and lands each finished agent lane (landing closes its issue), the main chat updates docs, \
cleans up and closes or comments on issues, then Pons pushes trunk and runs the deploy command if one is set \
(pons_deploy). Anything failing, conflicting, blocked or failed: it pauses instead (handoff notes on each lane, unfinished \
lanes saved to pons/wip/<lane>; nothing lands or deploys). Needs ponsd. A person's action: refused inside runs."
    )]
    async fn pons_exit_queue(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ExitQueue { from: None }).await
    }

    #[tool(
        description = "Cancel the repo's queued exit while it's still waiting for agents, or dismiss one that ended. \
Refused once it's finishing or pausing, and inside runs."
    )]
    async fn pons_exit_cancel(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ExitCancel).await
    }

    #[tool(
        description = "The repo's queued exit, if any: phase (queued, waiting, finishing, pausing, done, failed, \
cancelled), outcome (finish or pause), what it waits for, why it pauses, each lane's fate, the push and deploy results \
and the chat's report."
    )]
    async fn pons_exit_status(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::ExitStatus).await
    }

    #[tool(
        description = "Take a landing back off trunk and put its change back in its lane (default: the lane's most recent \
landing). Refused once the landing is on the remote or trunk has moved past it; Pons never force-pushes."
    )]
    async fn pons_unland(
        &self,
        Parameters(args): Parameters<UnlandArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Unland {
                lane: args.lane,
                change_id: args.change_id.unwrap_or_default(),
            },
        )
        .await
    }

    #[tool(
        description = "Add a git remote (`git remote add`, name defaults to origin) so pons_fetch and pons_push have somewhere \
to go. Doesn't fetch or change authority; returns the remote status."
    )]
    async fn pons_add_remote(
        &self,
        Parameters(args): Parameters<AddRemoteArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::AddRemote {
                name: args.name,
                url: args.url,
            },
        )
        .await
    }

    #[tool(
        description = "Show or change who owns trunk: \"git\" (the remote is the source of truth; landing fetches first and pushes after) \
or \"local\" (Pons is; the remote is a mirror updated by pons_push). land_via \"pr\" makes landing local-only and publishes \
through pull requests (pons_publish), for protected branches. Also shows ahead/behind counts against the remote."
    )]
    async fn pons_authority(
        &self,
        Parameters(args): Parameters<AuthorityArgs>,
    ) -> Result<CallToolResult, McpError> {
        let set = match args.set.as_deref() {
            None => None,
            Some("git") => Some(pons_core::config::Authority::Git),
            Some("local") => Some(pons_core::config::Authority::Local),
            Some(other) => {
                return Err(McpError::invalid_params(
                    format!("authority must be \"git\" or \"local\", not {other:?}"),
                    None,
                ));
            }
        };
        let land_via = match args.land_via.as_deref() {
            None => None,
            Some(v) => Some(
                v.parse::<pons_core::config::LandVia>()
                    .map_err(|e| McpError::invalid_params(e.0, None))?,
            ),
        };
        self.run(
            args.repo,
            Request::Authority {
                set,
                remote: args.remote,
                land_via,
            },
        )
        .await
    }

    #[tool(
        description = "PR mode (land_via \"pr\"): publish local landings to GitHub through pull requests, oldest first, a batch at a time. \
Pushes the queued landings (up to batch, default 10; batch=1 is one pull request per landing) to one branch, opens a pull request, \
and squash-merges it once every check, including the checks the trunk's branch rules require, has passed; the squash commit \
then replaces those landings on trunk with the same change ids and provenance. Without wait, goes as far as it can without \
waiting on CI and reports \"waiting\"; call again later. status=true only lists unpublished landings and their PR state."
    )]
    async fn pons_publish(
        &self,
        Parameters(args): Parameters<PublishArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        if args.status.unwrap_or(false) {
            return Self::reply(pons_api::publish_status(&repo).await);
        }
        let mut options = pons_api::PublishOptions {
            wait: args.wait.unwrap_or(false),
            ..Default::default()
        };
        if let Some(t) = args.timeout_secs {
            options.timeout_secs = t;
        }
        if let Some(b) = args.batch {
            options.batch = b.max(1);
        }
        Self::reply(pons_api::publish(&repo, &options).await)
    }

    #[tool(
        description = "Show or change copy-on-write lanes. When enabled (the default), new lanes are instant clones of the main checkout \
on APFS/btrfs/XFS, including ignored build output so builds start warm; other filesystems get a normal checkout. \
`skip` lists top-level folders to leave out of clones."
    )]
    async fn pons_lane_clone(
        &self,
        Parameters(args): Parameters<LaneCloneArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::LaneClone {
                set: args.enabled,
                skip: args.skip,
            },
        )
        .await
    }

    #[tool(
        description = "The command line tools bundled in Pons.app: which `pons` is on the login shell's PATH (path, \
version, whether it links into this app), where Install would link it, whether that needs a shell profile line, and \
another pons shadowing it."
    )]
    async fn pons_cli_status(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(Ok::<_, String>(pons_api::cli_tools::status_from_here()))
    }

    #[tool(
        description = "Put the `pons` inside Pons.app on the owner's PATH: link it into a writable directory already on \
the login shell's PATH (/usr/local/bin, /opt/homebrew/bin), else ~/.local/bin plus one marked line in the shell's login \
profile (~/.zprofile, ~/.bash_profile, fish conf.d), never twice. Then `pons` works in a new terminal. The server must \
run from Pons.app's pons. An owner action: refused for the main chat and agents."
    )]
    async fn pons_cli_install(
        &self,
        Parameters(args): Parameters<CliInstallArgs>,
    ) -> Result<CallToolResult, McpError> {
        let replace = args.replace.unwrap_or(false);
        Self::reply(
            tokio::task::spawn_blocking(move || pons_api::cli_tools::install_from_here(replace))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        )
    }

    #[tool(
        description = "Remove the `pons` links into Pons.app from the PATH directories and the PATH line Pons added to \
the shell profile (the person's own lines stay). An owner action: refused for the main chat and agents."
    )]
    async fn pons_cli_uninstall(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::cli_tools::uninstall_here())
    }

    #[tool(
        description = "Show whether ponsd (the background daemon) is running and which repos it serves."
    )]
    async fn pons_daemon_status(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(Ok(crate::service::status().await))
    }

    #[tool(
        description = "Install and start ponsd as a background service (launchd on macOS, systemd on Linux). \
`ponsd` picks the binary (default: next to pons, else on PATH)."
    )]
    async fn pons_daemon_install(
        &self,
        Parameters(args): Parameters<DaemonInstallArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::service::install(
            args.ponsd.as_deref().map(std::path::Path::new),
        ))
    }

    #[tool(
        description = "Restart ponsd's background service with the binary it points at (e.g. after an app update replaced it)."
    )]
    async fn pons_daemon_restart(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::service::restart())
    }

    #[tool(
        description = "Turn ponsd's authenticated HTTP listener for remote clients on (default 127.0.0.1:7878, or tailscale=true \
for this machine's Tailscale address, tailnet peers only) or off, and set or clear Cloudflare Access. \
Saved in ~/.pons/remote.toml; restarts the background service if installed."
    )]
    async fn pons_daemon_serve_remote(
        &self,
        Parameters(args): Parameters<ServeRemoteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let cf_access = match (args.cf_team_domain, args.cf_aud) {
            (Some(team_domain), Some(aud)) => {
                Some(pons_core::remote::CfAccess::new(team_domain, aud))
            }
            (None, None) => None,
            _ => {
                return Err(McpError::invalid_params(
                    "cf_team_domain and cf_aud go together",
                    None,
                ));
            }
        };
        Self::reply(crate::remote::serve_remote(
            crate::remote::ServeRemoteOptions {
                listen: args.listen,
                tailscale: args.tailscale.unwrap_or(false),
                port: args.port,
                off: args.off.unwrap_or(false),
                cf_access,
                no_cf_access: args.no_cf_access.unwrap_or(false),
            },
        ))
    }

    /// Owner-only device actions: a person's click (confirm_human) and a
    /// server whose $PONS_ACTOR isn't an agent.
    fn owner_only(tool: &str, confirm_human: bool) -> Result<(), String> {
        if !confirm_human {
            return Err(format!(
                "{tool} is the owner's decision; it needs confirm_human=true, set only on a human's click"
            ));
        }
        let actor = std::env::var("PONS_ACTOR").unwrap_or_default();
        if actor.trim().starts_with("agent:") {
            return Err(format!(
                "{tool} is refused for agents ($PONS_ACTOR is {actor}); ask the owner to do it in the app or with `pons device`"
            ));
        }
        Ok(())
    }

    #[tool(
        description = "The owner's paired devices (other machines on the tailnet): online or not, labels (os, arch, cpus, \
memory, tools, owner labels), the latest check run, routing rules per repo. Read only; never returns tokens."
    )]
    async fn pons_devices(
        &self,
        Parameters(args): Parameters<DeviceListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let probe = args.probe;
        Self::reply(
            tokio::task::spawn_blocking(move || pons_api::devices::device_list(probe))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        )
    }

    #[tool(
        description = "The owner's machines: this one and the other computers on their Tailscale account running Pons, \
with state (connected, connecting, offline, refused, excluded), version, projects and which one General lives on \
(general_home). Read only: nothing can be sent to \
another machine from here."
    )]
    async fn pons_machines(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(
            tokio::task::spawn_blocking(pons_api::machines::list)
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        )
    }

    #[tool(
        description = "Make a one-time join code for pairing a new machine (works once, ten minutes). Owner only: needs \
confirm_human=true and is refused when $PONS_ACTOR is an agent. Agents must not pair devices."
    )]
    async fn pons_device_code(
        &self,
        Parameters(args): Parameters<DeviceCodeArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = Self::owner_only("pons_device_code", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        Self::reply(pons_api::devices::device_code(args.url).await)
    }

    #[tool(
        description = "Join a host as a device, with a join code from an environment variable of the MCP server \
(code_env). Owner only: needs confirm_human=true and is refused when $PONS_ACTOR is an agent."
    )]
    async fn pons_device_join(
        &self,
        Parameters(args): Parameters<DeviceJoinArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = Self::owner_only("pons_device_join", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        let code = match std::env::var(&args.code_env) {
            Ok(c) => c,
            Err(_) => {
                return Self::reply::<()>(Err(format!(
                    "environment variable {} is not set in the Pons MCP server",
                    args.code_env
                )));
            }
        };
        Self::reply(pons_api::devices::device_join(&code, args.name, args.url).await)
    }

    #[tool(
        description = "Add a machine reached with the system ssh (alias from ~/.ssh/config or user@host[:port]; key \
auth via the owner's ssh agent with BatchMode, no passwords stored). Detects sh or PowerShell, os, arch, cpus, memory \
and tools. Owner only: needs confirm_human=true and is refused when $PONS_ACTOR is an agent."
    )]
    async fn pons_device_add_ssh(
        &self,
        Parameters(args): Parameters<DeviceAddSshArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = Self::owner_only("pons_device_add_ssh", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        Self::reply(
            tokio::task::spawn_blocking(move || {
                pons_api::devices::device_add_ssh(&args.target, args.name)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r),
        )
    }

    #[tool(
        description = "Forget a paired device (it is also told to revoke the host's token). Owner only: needs \
confirm_human=true and is refused when $PONS_ACTOR is an agent."
    )]
    async fn pons_device_remove(
        &self,
        Parameters(args): Parameters<DeviceNameArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = Self::owner_only("pons_device_remove", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        let name = args.name;
        Self::reply(
            tokio::task::spawn_blocking(move || pons_api::devices::device_remove(&name))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        )
    }

    #[tool(
        description = "Rename a paired device; routing rules follow it. Owner only: needs confirm_human=true and is \
refused when $PONS_ACTOR is an agent."
    )]
    async fn pons_device_rename(
        &self,
        Parameters(args): Parameters<DeviceRenameArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = Self::owner_only("pons_device_rename", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        Self::reply(pons_api::devices::device_rename(&args.name, &args.new_name))
    }

    #[tool(
        description = "Add or remove the owner's labels on a device (e.g. fast, builds); routing rules can pick devices \
by label. Owner only: needs confirm_human=true and is refused when $PONS_ACTOR is an agent."
    )]
    async fn pons_device_label(
        &self,
        Parameters(args): Parameters<DeviceLabelArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = Self::owner_only("pons_device_label", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        Self::reply(pons_api::devices::device_label(
            &args.name,
            &args.add,
            &args.remove,
        ))
    }

    #[tool(
        description = "Where a repo's checks run: ordered targets (device names, label:<label>, local); the first online \
match runs pons_test and land checks, else this machine. Without checks/clear it only reads. Changing it is owner only: \
needs confirm_human=true and is refused when $PONS_ACTOR is an agent. Agents can't pick a device any other way."
    )]
    async fn pons_device_route(
        &self,
        Parameters(args): Parameters<DeviceRouteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let changing = args.checks.is_some() || args.clear;
        if changing && let Err(e) = Self::owner_only("pons_device_route", args.confirm_human) {
            return Self::reply::<()>(Err(e));
        }
        Self::reply(pons_api::devices::device_route(
            &self.repo(args.repo),
            "checks",
            args.checks,
            args.clear,
        ))
    }

    #[tool(
        description = "Create a device token for remote access to ponsd (the phone app, another machine). \
The secret is returned once; only its hash is stored. Scopes: read, write, admin. Only for a person setting up a device."
    )]
    async fn pons_remote_token_create(
        &self,
        Parameters(args): Parameters<TokenCreateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let scope = match args.scope.as_deref().unwrap_or("read").parse() {
            Ok(scope) => scope,
            Err(e) => return Err(McpError::invalid_params(format!("{e}"), None)),
        };
        Self::reply(crate::remote::token_create(&args.name, scope))
    }

    #[tool(
        description = "List remote-access device tokens, i.e. paired devices: id, name, kind (phone, machine, other), \
scope, created_at, last_seen_at and last_seen_addr (to within a minute), pushes (phones registered for push \
notifications). Never the secrets."
    )]
    async fn pons_remote_token_list(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::token_list())
    }

    #[tool(
        description = "Revoke a remote-access device token by id (or unique name). Takes effect immediately; its \
phones' push registrations are forgotten too."
    )]
    async fn pons_remote_token_revoke(
        &self,
        Parameters(args): Parameters<TokenRevokeArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::token_revoke(&args.id))
    }

    #[tool(
        description = "Rename a paired device (its remote-access token) by id. Its permissions entries and push \
registrations follow the new name. Owner only: refused for the main chat and agents."
    )]
    async fn pons_remote_token_rename(
        &self,
        Parameters(args): Parameters<TokenRenameArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::token_rename(&args.id, &args.name))
    }

    #[tool(
        description = "Change a paired device's access (its token's scope: read, write or admin) by id. Takes effect \
on its next request. Owner only: refused for the main chat and agents."
    )]
    async fn pons_remote_token_scope(
        &self,
        Parameters(args): Parameters<TokenScopeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let scope = match args.scope.parse() {
            Ok(scope) => scope,
            Err(e) => return Err(McpError::invalid_params(format!("{e}"), None)),
        };
        Self::reply(crate::remote::token_scope(&args.id, scope))
    }

    #[tool(
        description = "Store a remote-access token made elsewhere (e.g. a cloud host's deploy secret) from an environment \
variable of the Pons MCP server, replacing any token with the same name. Only its hash is kept."
    )]
    async fn pons_remote_token_import(
        &self,
        Parameters(args): Parameters<TokenImportArgs>,
    ) -> Result<CallToolResult, McpError> {
        let scope = match args.scope.as_deref().unwrap_or("read").parse() {
            Ok(scope) => scope,
            Err(e) => return Err(McpError::invalid_params(format!("{e}"), None)),
        };
        let token = match std::env::var(&args.from_env) {
            Ok(t) => t,
            Err(_) => {
                return Self::reply::<()>(Err(format!(
                    "environment variable {} is not set in the Pons MCP server",
                    args.from_env
                )));
            }
        };
        Self::reply(
            pons_core::remote::import_token(&args.name, scope, &token).map_err(|e| e.to_string()),
        )
    }

    #[tool(
        description = "Connect this machine to a Pons cloud host. The device token comes from an environment variable \
of the Pons MCP server (token_env), never a tool argument; the connection is tested first, then the URL is saved and \
the token kept in the OS keychain. No tool ever returns the token. If the token isn't in the environment, ask the \
person to connect in the app's Settings or with `pons cloud connect <url>`."
    )]
    async fn pons_cloud_connect(
        &self,
        Parameters(args): Parameters<CloudConnectArgs>,
    ) -> Result<CallToolResult, McpError> {
        let env = |var: &str| {
            std::env::var(var).map_err(|_| {
                format!("environment variable {var} is not set in the Pons MCP server")
            })
        };
        let token = match env(&args.token_env) {
            Ok(t) => t,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        let cf_secret = match args.cf_secret_env.as_deref().map(env).transpose() {
            Ok(s) => s,
            Err(e) => return Self::reply::<()>(Err(e)),
        };
        Self::reply(pons_api::cloud::cloud_connect(
            pons_api::cloud::ConnectOptions {
                name: args.host,
                url: args.url,
                token,
                cf_client_id: args.cf_client_id,
                cf_secret,
            },
        ))
    }

    #[tool(
        description = "Connected Pons cloud hosts, tested now: URL, reachable, ponsd version, and who the device token \
is (name, scope, role). Never returns secrets."
    )]
    async fn pons_cloud_status(
        &self,
        Parameters(args): Parameters<CloudHostArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::cloud::cloud_status(args.host.as_deref()))
    }

    #[tool(
        description = "Disconnect from a Pons cloud host: forget it and delete its secrets from the keychain. Only when the person asks."
    )]
    async fn pons_cloud_disconnect(
        &self,
        Parameters(args): Parameters<CloudHostArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::cloud::cloud_disconnect(args.host.as_deref()))
    }

    #[tool(description = "List the repos on a Pons cloud host (name, path there, its git remote).")]
    async fn pons_cloud_repos(
        &self,
        Parameters(args): Parameters<CloudHostArg>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::cloud::cloud_repos(args.host.as_deref()))
    }

    #[tool(
        description = "Have a Pons cloud host clone a git URL with its own credentials, start Pons there and serve it \
(needs the owner role on the host)."
    )]
    async fn pons_cloud_host_clone(
        &self,
        Parameters(args): Parameters<CloudHostCloneArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::cloud::cloud_host_clone(
            args.host.as_deref(),
            &args.url,
            args.name.as_deref(),
        ))
    }

    #[tool(
        description = "Clone a repo from a Pons cloud host to this machine and start Pons there. Its remote is `cloud` and \
the host owns trunk: landing here pushes there (owner role on the host), pons_fetch brings in what landed there."
    )]
    async fn pons_cloud_clone(
        &self,
        Parameters(args): Parameters<CloudCloneArgs>,
    ) -> Result<CallToolResult, McpError> {
        let dest = match args.dest {
            Some(d) => self.default_repo.join(d),
            None => self
                .default_repo
                .parent()
                .unwrap_or(&self.default_repo)
                .join(&args.repo),
        };
        Self::reply(pons_api::cloud::cloud_clone(args.host.as_deref(), &args.repo, &dest).await)
    }

    #[tool(
        description = "List the phones that get Pons push notifications: id, platform and the device token that registered each \
(push tokens masked). Phones turn pushes on themselves from the app."
    )]
    async fn pons_remote_push_list(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::push_list())
    }

    #[tool(
        description = "Stop push notifications to a phone by id (from pons_remote_push_list). Revoke its device token to cut it off entirely."
    )]
    async fn pons_remote_push_remove(
        &self,
        Parameters(args): Parameters<PushRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::push_remove(&args.id))
    }

    #[tool(
        description = "List per-user permissions for remote callers of ponsd (~/.pons/permissions.toml): roles by principal \
(token name, email:<address>, *), globally and per repo. The local user is always owner."
    )]
    async fn pons_remote_user_list(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::user_list())
    }

    #[tool(
        description = "Give a remote principal a role, globally or in one repo: viewer (reads), contributor (lanes, notes, issues, \
scoped Claude agents), maintainer (land, checks, queue, push/publish, any agent), owner (approve, settings, secrets, tokens, shell). \
The device token's scope still caps it. Only for a person managing access."
    )]
    async fn pons_remote_user_set(
        &self,
        Parameters(args): Parameters<UserSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        let role = match args.role.parse() {
            Ok(role) => role,
            Err(e) => return Err(McpError::invalid_params(format!("{e}"), None)),
        };
        Self::reply(crate::remote::user_set(
            &args.principal,
            role,
            args.repo.as_deref().map(Path::new),
        ))
    }

    #[tool(
        description = "Remove a remote principal's permissions entry, globally or for one repo."
    )]
    async fn pons_remote_user_remove(
        &self,
        Parameters(args): Parameters<UserRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::user_remove(
            &args.principal,
            args.repo.as_deref().map(Path::new),
        ))
    }

    #[tool(
        description = "Check whether a remote principal may do an action (read, write, agent-start, land, publish, approve, \
settings, secrets, tokens, shell), optionally in a repo and capped by a token scope; explains the role and where it came from."
    )]
    async fn pons_remote_can(
        &self,
        Parameters(args): Parameters<CanArgs>,
    ) -> Result<CallToolResult, McpError> {
        let action = match args.action.parse() {
            Ok(action) => action,
            Err(e) => return Err(McpError::invalid_params(format!("{e}"), None)),
        };
        let scope = match args.scope.as_deref().map(str::parse).transpose() {
            Ok(scope) => scope,
            Err(e) => return Err(McpError::invalid_params(format!("{e}"), None)),
        };
        Self::reply(crate::remote::can(
            &args.principal,
            action,
            args.repo.as_deref().map(Path::new),
            scope,
        ))
    }

    #[tool(
        description = "Show whether ponsd serves remote clients over HTTP and where (with the Tailscale MagicDNS and IP URLs \
in Tailscale mode, or that it's waiting for Tailscale), the remote config and the device tokens."
    )]
    async fn pons_remote_status(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::remote::status().await)
    }

    #[tool(
        description = "List notification kinds (agent_finished, checks_failed, lane_ready, approval_needed, landed, queue_failed, task_status, chat_reply, chat_approval, trunk_red, lanes_overlap, disk_space) and whether each is on. \
The Pons app and ponsd's /v1/events follow these settings."
    )]
    async fn pons_notify_list(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::notify_list())
    }

    #[tool(
        description = "Switch a notification kind on or off. A person's preference: only change it when asked."
    )]
    async fn pons_notify_set(
        &self,
        Parameters(args): Parameters<NotifySetArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::notify_set(&args.kind, args.enabled))
    }

    #[tool(
        description = "The disk guard on this machine: free space on each volume holding lanes or main checkouts, the \
thresholds (warn below 15% or 30 GB free, whichever is smaller; clean finished lanes' build output below 8% or 15 GB), the \
level (ok, warn, act), what finished lanes' build output would free, the last cleanup, and whether new agent starts are \
refused (starts_refused, with a message saying what to do). Changes nothing."
    )]
    async fn pons_disk_guard(
        &self,
        Parameters(args): Parameters<DiskGuardArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::disk_guard::show(args.reclaimable).await)
    }

    #[tool(
        description = "Clean finished lanes' build output now on every volume below the disk guard's warning line, \
oldest landing first, until free space is back above it. Exactly pons_lane_clean's cleanup (landed lanes only; never \
unlanded work, a running or queued agent, follow-ups or a preview; repos with automatic cleanup off are left alone). \
Does nothing where free space is fine."
    )]
    async fn pons_disk_guard_clean(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::disk_guard::clean_now().await)
    }

    #[tool(
        description = "Change the disk guard's thresholds, switch it on or off, or let agents start for a while even \
though free space is below the action line (allow_starts_minutes; end_override ends it). A person's setting: refused \
inside the main chat and agent runs. Use pons_disk_guard to look."
    )]
    async fn pons_disk_guard_set(
        &self,
        Parameters(args): Parameters<DiskGuardSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) =
            pons_api::chat::approvals::refuse_owner_only_in_runs("the disk guard's settings")
        {
            return Self::reply::<()>(Err(e));
        }
        Self::reply(
            pons_api::disk_guard::set(pons_api::disk_guard::GuardChange {
                enabled: args.enabled,
                warn_percent: args.warn_percent,
                warn_gb: args.warn_gb,
                act_percent: args.act_percent,
                act_gb: args.act_gb,
                reset: args.reset,
                allow_starts_minutes: args.allow_starts_minutes,
                end_override: args.end_override,
            })
            .await,
        )
    }

    #[tool(
        description = "Show a sample notification of a kind on this machine (osascript on macOS), or only build it with dry_run."
    )]
    async fn pons_notify_test(
        &self,
        Parameters(args): Parameters<NotifyTestArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(pons_api::notify_test(
            args.kind.as_deref(),
            args.dry_run.unwrap_or(false),
        ))
    }

    #[tool(
        description = "Red trunk (#166): trunk's CI state after pons_publish merged (ponsd watches it), the open red alert \
(failed checks, suspects merged since the last green commit, the likely culprit) and revert proposals. check=true looks \
at GitHub now and, if trunk just went red, alerts every connected device (this Mac's app, paired Macs, paired phones)."
    )]
    async fn pons_trunk_status(
        &self,
        Parameters(args): Parameters<TrunkStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::trunk_status(&repo, args.check.unwrap_or(false)).await)
    }

    #[tool(
        description = "Red-trunk alerts raised on this machine or received from paired machines, newest first."
    )]
    async fn pons_trunk_alerts(
        &self,
        Parameters(args): Parameters<TrunkAlertsArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply::<_>(Ok(pons_api::trunk_alerts(args.limit.unwrap_or(20))))
    }

    #[tool(
        description = "Propose (not perform) reverting a red trunk's culprit or another suspect. Records the proposal \
with your reason for the owner, who reverts with pons_trunk_revert (or `pons trunk revert`). Agents use this; they \
must never revert trunk themselves."
    )]
    async fn pons_trunk_propose_revert(
        &self,
        Parameters(args): Parameters<TrunkProposeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::propose_revert(
            &repo,
            args.target.as_deref(),
            args.reason.as_deref(),
            args.actor.as_deref(),
        ))
    }

    #[tool(
        description = "OWNER ONLY: revert a red trunk's culprit (or target) as a new landing: a revert-<sha> lane with \
the commit's changes undone, tested, landed and published. Needs confirm_human=true (set only on a human's click) and is \
refused when the server's $PONS_ACTOR is an agent, and unless the repo lands through pull requests (land_via=pr). \
Agents use pons_trunk_propose_revert instead."
    )]
    async fn pons_trunk_revert(
        &self,
        Parameters(args): Parameters<TrunkRevertArgs>,
    ) -> Result<CallToolResult, McpError> {
        if !args.confirm_human {
            return Self::reply::<()>(Err(
                "pons_trunk_revert is the owner's decision; it needs confirm_human=true, set only on a human's click. \
Agents: propose it with pons_trunk_propose_revert"
                    .into(),
            ));
        }
        let repo = self.repo(args.repo);
        let options = pons_api::RevertOptions {
            test: args.test.unwrap_or(true),
            publish: args.publish.unwrap_or(true),
        };
        // `None`: $PONS_ACTOR (an agent harness's identity, refused), else
        // the local user.
        Self::reply(pons_api::revert(&repo, args.target.as_deref(), None, &options).await)
    }

    #[tool(
        description = "Read-only: the agent settings in effect (subscriptions claude/codex with enabled, roles, models, \
default model and effort, max_concurrent; the orchestrator default; presets; soft cap) plus each subscription's state \
(installed, signed in, plan, running agents, recently rate-limited). Use it to choose subscription, model and effort for pons_agent_start."
    )]
    async fn pons_agent_options(
        &self,
        Parameters(args): Parameters<AgentOptionsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::agent_options(Some(&repo)))
    }

    #[tool(
        description = "Change one agent setting (a person's preference: only when asked), e.g. subscriptions.codex.enabled=false, \
subscriptions.claude.models=opus,sonnet,haiku, orchestrator.model=opus, presets.quick.model=haiku, soft_cap=8, progress.refresh_secs=30 (global, owner-only). \
Validated before it's written; returns the settings in effect."
    )]
    async fn pons_agent_config_set(
        &self,
        Parameters(args): Parameters<AgentConfigSetArgs>,
    ) -> Result<CallToolResult, McpError> {
        if pons_core::agent_settings::is_owner_only_key(&args.key)
            && let Err(e) = pons_api::chat::approvals::refuse_owner_only_in_runs(
                pons_core::agent_settings::owner_only_key_name(&args.key),
            )
        {
            return Ok(CallToolResult::error(vec![ContentBlock::text(e)]));
        }
        let repo = args.here.unwrap_or(false).then(|| self.repo(args.repo));
        Self::reply(pons_api::agent_config_set(
            repo.as_deref(),
            &args.key,
            &args.value,
        ))
    }

    #[tool(
        description = "Remove one agent setting, back to the default (a person's preference: only when asked); \
presets.<name> removes a preset."
    )]
    async fn pons_agent_config_unset(
        &self,
        Parameters(args): Parameters<AgentConfigUnsetArgs>,
    ) -> Result<CallToolResult, McpError> {
        if pons_core::agent_settings::is_owner_only_key(&args.key)
            && let Err(e) = pons_api::chat::approvals::refuse_owner_only_in_runs(
                pons_core::agent_settings::owner_only_key_name(&args.key),
            )
        {
            return Ok(CallToolResult::error(vec![ContentBlock::text(e)]));
        }
        let repo = args.here.unwrap_or(false).then(|| self.repo(args.repo));
        Self::reply(pons_api::agent_config_unset(repo.as_deref(), &args.key))
    }

    #[tool(description = "Stop ponsd and remove its background service.")]
    async fn pons_daemon_uninstall(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Self::reply(crate::service::uninstall())
    }

    #[tool(
        description = "Set the intent of a lane's current change, e.g. before starting the next change after landing."
    )]
    async fn pons_lane_describe(
        &self,
        Parameters(args): Parameters<DescribeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::LaneDescribe {
                lane: args.lane,
                intent: args.intent,
            },
        )
        .await
    }

    #[tool(
        description = "Delete build output from a lane (lane), or from every finished lane (finished=true): only \
what the repo's rules (pons_lane_cleanup) name inside build folders, such as target/debug, target/release, \
target/<triple>/debug and installed node_modules packages, where git ignores it and tracks nothing. Never a whole folder: \
other files in target/, source, tracked files and the private folder (.pons-private/) stay. Lanes with unlanded work, conflicts, \
or an agent running or queued are skipped, with the reason. dry_run=true only reports what would go and its size. Pons \
also does this on its own when a lane lands."
    )]
    async fn pons_lane_clean(
        &self,
        Parameters(args): Parameters<LaneCleanArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::LaneClean {
                lane: args.lane,
                finished: args.finished,
                dry_run: args.dry_run,
            },
        )
        .await
    }

    #[tool(
        description = "What each lane takes on disk: source, build output (what pons_lane_clean would delete) and \
private notes (.pons-private/), with its status (open, landed, busy), last activity and what cleaning would free; plus \
the repo's cleanup trash and its archive of removed lanes' private notes. Sizes are allocated blocks, so lanes cloned \
copy-on-write count shared blocks in full: `bytes` is an upper bound and `own` (APFS only) what only those files hold. \
Answers from the last measurement; refresh=true measures again and waits. Changes nothing."
    )]
    async fn pons_storage(
        &self,
        Parameters(args): Parameters<StorageArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Storage {
                refresh: args.refresh,
                wait: args.refresh,
            },
        )
        .await
    }

    #[tool(
        description = "What a lane (lane) or every lane (omit lane) costs on disk: files, folders, links, bytes of \
data, allocated blocks, build output separately (what pons_lane_cleanup's rules name, with its paths), jj's stat cache \
(tree_state_bytes) and the lane's git index (git_index_bytes), plus totals. Copy-on-write clones share blocks: \
blocks_shared says whether private_bytes (blocks no other file shares; APFS) was measured, there are no clones \
(none: allocated is real, e.g. ext4), or it can't be told (unknown: allocated is an upper bound, e.g. btrfs). File \
system records per file aren't counted; the file and folder counts stand for them. Hard-linked files' blocks count \
once (private only if every name is inside). A size missing for some file or lane is absent from the sum, not zero; \
incomplete marks totals that miss a lane, unreadable entries or unknown build output. Reads only."
    )]
    async fn pons_lane_cost(
        &self,
        Parameters(args): Parameters<LaneCostArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::LaneCost { lane: args.lane })
            .await
    }

    #[tool(
        description = "Show or change build output cleanup: whether finished lanes (landed, nothing unlanded, no agent \
running or queued) lose their build output automatically, and which folders count. Also says where removed lanes' private \
folders are archived. A person's setting: refused inside the main chat and agent runs."
    )]
    async fn pons_lane_cleanup(
        &self,
        Parameters(args): Parameters<LaneCleanupArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::LaneCleanup {
                auto: args.enabled,
                paths: args.paths,
                reset: args.reset,
            },
        )
        .await
    }

    #[tool(
        description = "Show the build cache and how much it holds: whether it's on for the repo, its cap, the seed (Cargo \
profile folders such as target/debug kept from the last finished lane, which new lanes and checks start from, the repo's own \
crates rebuilt) and sccache (used by agent runs, checks and previews when installed). Nothing is shared while agents run in a \
sandbox. enabled and max_gb change it: the owner's, refused inside the main chat and agent runs."
    )]
    async fn pons_build_cache(
        &self,
        Parameters(args): Parameters<BuildCacheArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::BuildCache {
                enabled: args.enabled,
                max_gb: args.max_gb,
            },
        )
        .await
    }

    #[tool(
        description = "Remove a lane and delete its working directory. Unlanded work in it is dropped. Its private \
folder (.pons-private/) is archived under ~/.pons/private/<repo id>/. With if_finished, only a finished lane \
(landed, nothing unlanded, no agent, follow-up or preview), checked at the moment of removal; refused otherwise."
    )]
    async fn pons_lane_rm(
        &self,
        Parameters(args): Parameters<LaneRmArg>,
    ) -> Result<CallToolResult, McpError> {
        // if_finished is its own request, so an older ponsd refuses it
        // rather than ignoring the guard and removing anyway.
        let request = if args.if_finished.unwrap_or(false) {
            Request::LaneRemoveFinished { lane: args.lane }
        } else {
            Request::LaneRemove { lane: args.lane }
        };
        self.run(args.repo, request).await
    }

    #[tool(
        description = "Open an issue in the repo's Pons issues (the why before the work). It's local (key L<n>) until \
pons_issue_sync creates it on GitHub (key #<number>)."
    )]
    async fn pons_issue_new(
        &self,
        Parameters(args): Parameters<IssueNewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let author = agent_actor(args.actor)?;
        self.run(
            args.repo,
            Request::IssueNew {
                title: args.title,
                body: args.body.unwrap_or_default(),
                labels: args.labels.unwrap_or_default(),
                milestone: args.milestone,
                assignee: args.assignee,
                author,
            },
        )
        .await
    }

    #[tool(
        description = "List issues (open by default) with labels, milestone and comments, to pick work up. \
Run pons_issue_sync first for GitHub's latest. Start work on one with pons_lane_new issue=<key> (or pons_agent_start issue=<key>)."
    )]
    async fn pons_issue_list(
        &self,
        Parameters(args): Parameters<IssueListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let state = match args.state.as_deref() {
            None | Some("open") => Some(pons_core::issues::IssueState::Open),
            Some("closed") => Some(pons_core::issues::IssueState::Closed),
            Some("all") => None,
            Some(other) => {
                return Err(McpError::invalid_params(
                    format!("state must be \"open\", \"closed\" or \"all\", not {other:?}"),
                    None,
                ));
            }
        };
        self.run(
            args.repo,
            Request::IssueList {
                state,
                label: args.label,
                milestone: args.milestone,
            },
        )
        .await
    }

    #[tool(
        description = "Show one issue: title, body, state, labels, milestone, assignee and comments."
    )]
    async fn pons_issue_show(
        &self,
        Parameters(args): Parameters<IssueArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::IssueShow { issue: args.issue })
            .await
    }

    #[tool(
        description = "Change an issue's title, body, labels, milestone or assignee (locally; pons_issue_sync sends it to GitHub)."
    )]
    async fn pons_issue_edit(
        &self,
        Parameters(args): Parameters<IssueEditArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::IssueEdit {
                issue: args.issue,
                edit: pons_engine::IssueEdit {
                    title: args.title,
                    body: args.body,
                    add_labels: args.add_labels.unwrap_or_default(),
                    remove_labels: args.remove_labels.unwrap_or_default(),
                    milestone: args.milestone,
                    assignee: args.assignee,
                    state: None,
                },
            },
        )
        .await
    }

    #[tool(
        description = "Comment on an issue, e.g. progress or a question (locally; pons_issue_sync sends it to GitHub)."
    )]
    async fn pons_issue_comment(
        &self,
        Parameters(args): Parameters<IssueCommentArgs>,
    ) -> Result<CallToolResult, McpError> {
        let author = agent_actor(args.actor)?;
        self.run(
            args.repo,
            Request::IssueComment {
                issue: args.issue,
                body: args.body,
                author,
            },
        )
        .await
    }

    #[tool(
        description = "Close an issue, with an optional closing comment. Landing a lane linked to the issue already closes it in push mode."
    )]
    async fn pons_issue_close(
        &self,
        Parameters(args): Parameters<IssueCloseArgs>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        if let Some(body) = args.comment {
            let author = agent_actor(args.actor)?;
            if let Err(e) = dispatch(
                &repo,
                Request::IssueComment {
                    issue: args.issue.clone(),
                    body,
                    author,
                },
            )
            .await
            {
                return Self::reply::<()>(Err(e));
            }
        }
        Self::reply(
            dispatch(
                &repo,
                issue_state(args.issue, pons_core::issues::IssueState::Closed),
            )
            .await,
        )
    }

    #[tool(description = "Reopen a closed issue.")]
    async fn pons_issue_reopen(
        &self,
        Parameters(args): Parameters<IssueArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            issue_state(args.issue, pons_core::issues::IssueState::Open),
        )
        .await
    }

    #[tool(
        description = "Sync issues both ways with GitHub Issues (through the gh CLI): pull all issues with labels, milestone and comments; \
create local-only issues on GitHub; push local edits, comments and closes. A field changed on both sides goes to the later writer; \
nothing is deleted."
    )]
    async fn pons_issue_sync(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        let repo = self.repo(args.repo);
        Self::reply(pons_api::issue_sync(&repo).await)
    }

    #[tool(
        description = "Recent landings on trunk with who made them (actor, model), why (intent), the conversation thread, \
and what the agent runs on each cost (runs: tokens, USD, time)."
    )]
    async fn pons_log(
        &self,
        Parameters(args): Parameters<LogArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Log {
                limit: args.limit.unwrap_or(20),
            },
        )
        .await
    }
}

impl PonsMcp {
    /// The tools of the MCP connections this server's run may use (L127),
    /// from ponsd: `<connection>__<tool>`. None outside a Pons run, or
    /// when they can't be listed (said on stderr, never a token).
    async fn connection_tools(&self) -> Vec<rmcp::model::Tool> {
        let listed = match connections::run_tools(&self.default_repo).await {
            Ok(listed) => listed,
            Err(why) => {
                eprintln!("pons mcp: MCP connections' tools aren't listed: {why}");
                return Vec::new();
            }
        };
        for e in &listed.errors {
            eprintln!("pons mcp: MCP connection {}: {}", e.connection, e.error);
        }
        listed
            .tools
            .into_iter()
            .filter_map(|tool| serde_json::from_value(tool).ok())
            .collect()
    }

    /// Call an MCP connection's tool through ponsd, which holds its token,
    /// and pass the server's answer on as it is.
    async fn call_connection_tool(
        &self,
        tool: &str,
        arguments: serde_json::Value,
    ) -> CallToolResult {
        match connections::run_call(&self.default_repo, tool, arguments).await {
            Ok(result) => serde_json::from_value(result.clone()).unwrap_or_else(|_| {
                CallToolResult::success(vec![ContentBlock::text(result.to_string())])
            }),
            Err(why) => CallToolResult::error(vec![ContentBlock::text(why)]),
        }
    }
}

#[tool_handler(router = self.tool_router, instructions = "Pons is source control for agents. Work in a lane, not the main checkout: \
create one with pons_lane_new (give a clear intent), edit files in the lane directory it returns, \
check progress with pons_status, review it with pons_review, run checks with pons_test, then pons_land \
(test=true to sync, test and land in one step) to put the change on trunk. Before you finish, leave a handoff note \
with pons_note (what's done, what's next, gotchas). pons_undo backs a lane out of a wrong turn. Before changing code you didn't write, \
ask pons_why who wrote it and why (or pons_ask with a question). Edits are captured \
automatically; there is no add or commit step. If landing reports a conflict, fix the files marked \
with <<<<<<< ======= >>>>>>> in the lane and land again. Pass your identity as actor \
(agent:<name>@<model>) and your conversation link as thread so changes record who made them. \
Issues (synced with GitHub by pons_issue_sync) say what to work on: pick one from pons_issue_list and start with \
pons_lane_new issue=<key> (its title becomes the intent); landing comments on and closes it.")]
impl ServerHandler for PonsMcp {
    /// Pons's tools, and the tools of the MCP connections the run's repo may
    /// use (L127). Not to be cached: a grant or revoke changes them.
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, McpError> {
        let hints = context
            .protocol_version()
            .is_some_and(|version| version >= rmcp::model::ProtocolVersion::V_2026_07_28);
        let mut tools = self.tool_router.list_all();
        // Only a bound GPT chat can use these tools. Keep the ordinary
        // MCP catalog unchanged for humans, Claude and worker agents.
        if !matches!(&self.enforcement, Some(Ok(_))) {
            tools.retain(|t| {
                !matches!(
                    t.name.as_ref(),
                    "pons_edit" | "pons_question" | "pons_background" | "pons_background_output"
                )
            });
        }
        if independent_chat() {
            tools.clear();
            if matches!(&self.enforcement, Some(Ok(_))) {
                tools.push(serde_json::from_value(serde_json::json!({
                    "name":"pons_chat_threads",
                    "description":"Snapshot this conversation, use project_check for the linked local HEAD and worker permissions without launching a worker, or request one owner-approved coding worker in the linked project. Delegate takes a task and an exclusive scope of relative file paths. No history transfer.",
                    "inputSchema":{"type":"object","properties":{"op":{"type":"string","enum":["snapshot","project_check","delegate"]},"expected_revision":{"type":"string","pattern":"^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$"},"task":{"type":"string","maxLength":1200},"scope":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string"}},"cursor":{"type":"string","pattern":"^[0-9a-f]{64}$"}},"required":["op"],"additionalProperties":false}
                })).map_err(|_| McpError::internal_error("invalid snapshot schema",None))?);
            }
        } else {
            tools.extend(self.connection_tools().await);
        }
        Ok(rmcp::model::ListToolsResult {
            result_type: Some(rmcp::model::ResultType::COMPLETE),
            tools,
            meta: None,
            next_cursor: None,
            ttl_ms: hints.then_some(0),
            cache_scope: hints.then_some(rmcp::model::CacheScope::Private),
        })
    }

    /// Every tool call: in a run, what it does is the run's (it can't sign
    /// as a person), the owner's tools are refused and some others ask the
    /// owner first. Behind a run's door, the run's policy and approval mode
    /// are applied here too, whoever is on the other end. A server launched
    /// with `--enforce` applies the chat policy through ponsd without a door.
    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let cancellation = context.ct.clone();
        let operation = async {
            if independent_chat() {
                let result = match &self.enforcement {
                    Some(Ok(policy))
                        if request.name.as_ref() == "pons_chat_threads"
                            && !context.ct.is_cancelled() =>
                    {
                        if request
                            .arguments
                            .as_ref()
                            .and_then(|m| m.get("op"))
                            .and_then(|op| op.as_str())
                            == Some("delegate")
                        {
                            policy
                                .delegate(serde_json::Value::Object(
                                    request.arguments.clone().unwrap_or_default(),
                                ))
                                .await
                        } else if let Some(args) = request.arguments.as_ref().filter(|args| {
                            args.get("op").and_then(|v| v.as_str()) == Some("project_check")
                        }) {
                            match project_revision(args) {
                                Ok(expected) => policy.project_check(expected).await,
                                Err(e) => Err(e),
                            }
                        } else {
                            match snapshot_cursor(request.arguments.as_ref()) {
                                Ok(cursor) => policy.live_snapshot(cursor).await,
                                Err(e) => Err(e),
                            }
                        }
                    }
                    _ => Err("project tools are unavailable in standalone conversations".into()),
                };
                return Ok(Self::reply(result)?.into());
            }
            // An MCP connection's tool (L127): its arguments are the server's.
            let connection_tool = connections::split_tool(&request.name).is_some();
            if approvals::in_run()
                && !connection_tool
                && let Some(args) = request.arguments.as_mut()
            {
                approvals::own_actor(args);
            }
            let tool = request.name.as_ref();
            let input = serde_json::Value::Object(request.arguments.clone().unwrap_or_default());
            if approvals::in_run()
                && let Some(why) = approvals::owner_only_refusal(tool, &input)
            {
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
            }
            let hold = match approvals::DispatchHold::check(&self.default_repo, tool, &input) {
                Ok(hold) => hold,
                Err(why) => return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into()),
            };
            let door = pons_api::door::served();
            let checked = if door {
                approvals::door_check(&self.default_repo, tool, &input, &hold).await
            } else if let Some(enforcement) = &self.enforcement {
                match enforcement {
                    // An unknown name never reaches the owner as a card.
                    Ok(_) if !connection_tool && !self.tool_router.has_route(tool) => {
                        Err(format!("{tool} isn't a Pons tool"))
                    }
                    Ok(policy) => policy.enforce(tool, &input, context.ct.cancelled()).await,
                    Err(why) => Err(why.clone()),
                }
            } else {
                Ok(())
            };
            if let Err(why) = checked {
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
            }
            if self.enforcement.is_some() && context.ct.is_cancelled() {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "Codex stopped waiting",
                )])
                .into());
            }
            if connection_tool {
                if let Err(why) = hold.recheck() {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
                }
                return Ok(self.call_connection_tool(tool, input).await.into());
            }
            // Enforcement already includes owner questions. The door and legacy
            // paths retain their existing separate owner check.
            if (door || self.enforcement.is_none())
                && let Err(why) = approvals::ask_owner_first(&self.default_repo, tool, &input).await
            {
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
            }
            if let Err(why) = hold.recheck() {
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
            }
            let call = ToolCallContext::new(self, request, context);
            self.tool_router.call(call).await
        };
        if let Some(Ok(policy)) = &self.enforcement {
            policy
                .with_cancellation(cancellation.cancelled(), operation)
                .await
        } else {
            operation.await
        }
    }
}

/// The actor for issue writes: the argument, else $PONS_ACTOR, else agent:unknown.
/// Who is calling a task tool: the actor and, for a lane agent, its lane
/// (`$PONS_LANE` in its tools' environment), which the task rules check.
fn task_caller(actor: Option<String>) -> Result<pons_api::TaskCaller, McpError> {
    let actor = match actor.or_else(|| std::env::var("PONS_ACTOR").ok()) {
        Some(a) if !a.trim().is_empty() => Some(
            a.parse::<Actor>()
                .map_err(|e| McpError::invalid_params(e.0, None))?
                .to_string(),
        ),
        _ => None,
    };
    Ok(pons_api::TaskCaller {
        actor,
        from_lane: std::env::var("PONS_LANE").ok(),
    })
}

fn agent_actor(actor: Option<String>) -> Result<String, McpError> {
    let actor = actor
        .or_else(|| std::env::var("PONS_ACTOR").ok())
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| "agent:unknown".to_owned());
    actor
        .parse::<Actor>()
        .map(|a| a.to_string())
        .map_err(|e| McpError::invalid_params(e.0, None))
}

fn issue_state(issue: String, state: pons_core::issues::IssueState) -> Request {
    Request::IssueEdit {
        issue,
        edit: pons_engine::IssueEdit {
            state: Some(state),
            ..Default::default()
        },
    }
}

/// Names of all MCP tools, for the CLI/MCP parity test.
#[cfg(test)]
pub fn tool_names() -> Vec<String> {
    PonsMcp::new(PathBuf::from("."))
        .tool_router
        .list_all()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect()
}

pub async fn serve(cwd: PathBuf, enforce: Option<String>) -> Result<()> {
    if enforce.is_some() && std::env::var_os("PONS_DOOR").is_some() {
        anyhow::bail!("--enforce cannot be combined with PONS_DOOR");
    }
    let mut server = PonsMcp::new(cwd.clone());
    server.enforcement =
        enforce.map(|session| pons_api::chat::tool_policy::Enforcement::from_env(&cwd, session));
    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// Attachment paths as attachments: relative ones are taken from `base`
/// (the repo), so `ponsd` finds them.
fn attachment_inputs(base: &Path, paths: &[String]) -> Vec<pons_api::AttachmentInput> {
    paths
        .iter()
        .filter(|p| !p.trim().is_empty())
        .map(|p| pons_api::AttachmentInput {
            path: Some(base.join(p).to_string_lossy().into_owned()),
            ..Default::default()
        })
        .collect()
}
