//! The Pons API: one request type shared by every surface.
//!
//! - The CLI builds a [`Request`] and calls [`dispatch`].
//! - [`dispatch`] sends it to `ponsd` over its Unix socket when the daemon is
//!   running, and otherwise runs it in-process with [`execute`].
//! - `ponsd` receives the same requests and runs them with [`execute`] on the
//!   single thread that owns each repo.
//! - The MCP server turns tool calls into the same requests.
//!
//! Wire format: newline-delimited JSON. Each line from the client is an
//! [`Envelope`]; each line back is a [`Reply`] with the same `id`.

mod accounts;
mod agent_chat;
pub mod agent_guard;
mod agent_options;
mod agent_queue;
mod agent_setup;
mod agents;
mod ask;
pub mod chat;
pub mod cli_tools;
pub mod cloud;
pub mod connectors;
mod cost;
pub mod devices;
pub mod devices_ssh;
pub mod disk_guard;
pub mod door;
pub mod exit;
mod fix;
mod github_app;
mod issues;
pub mod lane_clean;
pub mod lane_cost;
pub use lane_clean::{CleanupKept, LaneCleanReport, LaneCleanResult, LaneCleanupSettings};
pub use storage::{LaneSizes, LaneStorage, Size, StorageReport};
pub mod machines;
pub mod mcp_connections;
pub mod mcp_oauth;
mod new_repo;
mod notify;
pub mod paired_devices;
mod preview;
mod publish;
mod queue;
pub mod remote_access;
pub mod sandbox;
mod secrets;
pub mod service;
mod sets;
mod stopping;
pub mod storage;
mod tasks;
mod titles;
pub mod trunk;
pub mod via;

use std::path::{Path, PathBuf};

pub use accounts::{
    AccountAdd, AccountList, account_add, account_default, account_gh_logins, account_import_gh,
    account_list, account_login_poll, account_login_start, account_remove, account_set_client_id,
    account_show, account_use,
};
pub use new_repo::{clone_dir_name, repo_clone, repo_create};

pub use agent_chat::{
    AGENT_CHAT_MAX_WAIT_MS, AgentChatArchived, AgentChatLog, AgentChatStatus, AgentSendOptions,
    AgentSent, agent_chat_dir, agent_chat_drain, agent_chat_log, agent_chat_status, agent_send,
};
pub use agent_options::{
    AgentChoice, AgentOptions, AgentRequest, AgentSettings, LIMIT_BACKOFF_SECS, Load, Preset,
    Subscription, SubscriptionStatus, agent_config_save, agent_config_set, agent_config_unset,
    agent_options, agent_settings, current_load, detect as detect_subscriptions, hit_limit,
    orchestrator_default, resolve_agent,
};
pub use agent_queue::{
    AgentQueue, AgentStartResult, QueuePause, QueuedAgent, agent_queue, agent_queue_items,
    agent_start_queued, agent_unqueue, existing_lane_scope, queued_item, resolve_queued,
};
pub use agent_setup::{AgentCli, AgentSetup, agent_setup, extend_process_path};
pub use agents::{
    AgentLog, AgentRun, AgentStartOptions, Step, agent_list, agent_log, agent_start,
    agent_start_scoped, agent_start_with, agent_stop, check_codex_lane_binding, render_log,
};
pub use ask::{AskChange, AskContext, AskFile, AskMatch, AskOptions, AskOutcome, ask};
pub use chat::approvals::{Approval, ApprovalAnswer, ApprovalRequest, ApprovalStatus};
pub use chat::live::BackgroundTask;
/// Locally computed progress for pending work (L159).
pub use chat::progress;
pub use chat::{
    AttachmentInput, ChatAttachment, ChatBriefing, ChatEnded, ChatEntry, ChatEntryKind, ChatLog,
    ChatOpened, ChatSendOptions, ChatSent, ChatSession, ChatSessionView, ChatStatus, ChatUnsent,
    render_entry,
};
pub use cost::{CostGroup, CostReport, LandingRuns, ReviewRuns, WhyRuns};
pub use fix::{
    CONFLICT_TASK, ConflictsReport, FixOptions, FixStart, TestedFix, conflicts, fix_conflicts,
    fix_lane, test_fix,
};
pub use github_app::{
    GithubAppInstallations, GithubAppRepo, github_app_create_poll, github_app_create_start,
    github_app_installations, github_app_post_checks, github_app_remove, github_app_status,
    github_app_trust, github_app_untrust, github_app_webhook,
};
pub use issues::{IssueCreated, IssueSyncOutcome, github_repo, issue_sync, sync_landed_issue};
pub use notify::{
    AgentNotifyWatcher, NotifyTest, NotifyWatcher, notify_list, notify_set, notify_test, show_os,
    snapshot as notify_snapshot,
};
pub use pons_core::github_app::SetupOptions as GithubAppSetupOptions;
pub use preview::{
    Preview, PreviewLog, PreviewOptions, PreviewPlan, PreviewStatus, preview_list, preview_logs,
    preview_plan, preview_start, preview_status, preview_stop,
};
pub use queue::{QueueLaneResult, QueueRun, queue_run};
pub use secrets::{
    ImportOutcome, ImportSkip, ScopeArgs, SecretInfo, SecretRunOptions, SecretRunOutcome, StaleRun,
    secret_grant, secret_import_env, secret_list, secret_remove, secret_revoke, secret_rotate,
    secret_run, secret_set,
};
pub use sets::{
    SetCreated, SetLandOptions, SetLandOutcome, SetLane, SetMemberLanding, SetMemberStatus,
    SetNewOptions, SetStatusView, set_attach, set_detach, set_land, set_list, set_new, set_remove,
    set_status,
};

pub use tasks::{
    Attempt, MAX_LAYER, STEP_ROLES, StepRun, SubTaskSpec, TASK_STEP_ROLES, Task, TaskCaller,
    TaskKind, TaskLandOptions, TaskLanded, TaskMark, TaskNewOptions, TaskRemoveOptions,
    TaskRemoved, TaskRetried, TaskRetryOptions, TaskSplit, TaskSplitOptions, TaskStatus,
    TaskStepOptions, TaskStepped, TaskView, check_agent_start, task_get, task_land, task_new,
    task_retry, task_rm, task_split, task_status, task_step, task_tree,
};

pub use trunk::{
    DeviceSend, RevertOptions, RevertOutcome, TrunkStatus, propose_revert, revert, trunk_alerts,
    trunk_check, trunk_status,
};

pub use publish::{
    DEFAULT_BATCH, PublishAction, PublishOptions, PublishOutcome, pr_text, publish, publish_status,
    unit_text,
};

use pons_core::{Actor, CheckResult, Provenance};
use pons_engine::{CheckPlan, PonsRepo, TestOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Bump when a change would break existing clients.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    /// Health check; the reply has the daemon's version and protocol.
    Ping,
    /// The version handshake: like `Ping`, plus the path of the running
    /// daemon binary (`binary`). Daemons older than 0.2.2 don't know it and
    /// reply with id 0; [`Client::daemon_version`] then falls back to `Ping`.
    Version,
    /// All lanes with their live state.
    Lanes,
    /// One lane's live state.
    Status { lane: String },
    /// Create a lane from trunk.
    LaneNew {
        name: String,
        intent: String,
        /// `kind:name[@model]`, e.g. `agent:claude@claude-opus-5-5`.
        actor: String,
        thread: Option<String>,
        /// Path globs the lane may change; empty means anything.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scope: Vec<String>,
        /// Make the scope a lock no other lane's exclusive scope may overlap.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exclusive: bool,
        /// The issue the lane works on (`#42`, `42` or `L3`). With an empty
        /// intent, the issue's title becomes the intent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
    },
    /// Show or change a lane's scope: `set` replaces its globs, `clear`
    /// removes it, `exclusive` switches between a lock and a shared scope.
    LaneScope {
        lane: String,
        #[serde(default)]
        set: Option<Vec<String>>,
        #[serde(default)]
        clear: bool,
        #[serde(default)]
        exclusive: Option<bool>,
    },
    /// Record a human's approval of a lane's current change, needed to land
    /// changes to protected paths. Refused for agent actors.
    Approve {
        lane: String,
        /// `kind:name`; must be a human.
        actor: String,
        /// The version the person was shown: refused if the lane has
        /// another by now. Omit to approve whatever is there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<pons_engine::LaneVersion>,
    },
    /// Set the intent of a lane's current change.
    LaneDescribe { lane: String, intent: String },
    /// Remove a lane and delete its working copy. Its private folder
    /// (`.pons-private/`) is archived under `~/.pons/private/<repo id>/`.
    LaneRemove { lane: String },
    /// Remove a lane like [`Request::LaneRemove`], but only if it's
    /// finished, checked at the moment of removal under the lane's lock
    /// (the one build output cleanup takes): landed, nothing unlanded or
    /// conflicted, no agent running or queued, no follow-up waiting, no
    /// preview running. Refused otherwise, whatever the caller saw before.
    ///
    /// Its own request, not a field on `lane_remove`: a daemon from before
    /// it would ignore an unknown field and remove anyway, but it rejects
    /// an unknown request ([`REMOVE_FINISHED_NEEDS_UPDATE`]). Callers never
    /// fall back to `lane_remove`.
    LaneRemoveFinished { lane: String },
    /// Delete build output (the repo's `lane_clean` list: git-ignored
    /// folders with no tracked files) from one lane, or from every finished
    /// lane. Source, tracked files and the private folder stay. Lanes with
    /// unlanded work, conflicts, or an agent running or queued are skipped.
    LaneClean {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        /// Every lane that landed and has nothing unlanded left.
        #[serde(default)]
        finished: bool,
        /// Only say what would go and how much; changes nothing at all.
        #[serde(default)]
        dry_run: bool,
    },
    /// What a lane (or every lane) costs on disk: files, folders, bytes,
    /// blocks where the file system reports them (APFS: blocks no other
    /// file shares), build output separately, jj's stat cache and the git
    /// index. Reads only.
    LaneCost {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
    },
    /// Show or change build output cleanup: whether finished lanes are
    /// cleaned automatically, and which folders count (`reset`: the default
    /// list). Changing it is the owner's.
    LaneCleanup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paths: Option<Vec<String>>,
        #[serde(default)]
        reset: bool,
    },
    /// Show or change the build cache: Cargo build output shared between
    /// lanes through a seed from finished lanes and sccache (when
    /// installed), its cap, and what it holds. Changing it is the owner's.
    BuildCache {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        /// The most each part (the seed, sccache's folder) may hold, in GB.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_gb: Option<u64>,
    },
    /// What each lane takes on disk (source, build output, private
    /// notes), its status and what cleanup would free, and the repo's
    /// trash and private-notes archive. Answers at once from the last
    /// measurement and starts a new one in the background when that's
    /// stale or `refresh` asks; `wait` answers once it's done. Deletes
    /// nothing.
    Storage {
        #[serde(default)]
        refresh: bool,
        #[serde(default)]
        wait: bool,
    },
    /// Record what's on disk; `lane: None` means the main checkout.
    Snapshot { lane: Option<String> },
    /// Move a lane (or the main checkout) onto the trunk tip.
    Sync { lane: Option<String> },
    /// Put a lane's change on trunk.
    Land {
        lane: String,
        /// Secret-scan findings to waive, as `path:line` (or `path`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allow_secrets: Vec<String>,
        /// The version the findings were waived in: refused if the lane has
        /// another by now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waived_version: Option<pons_engine::LaneVersion>,
        /// The change set this landing belongs to (a `Pons-Set` trailer).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<String>,
        /// Land although the lane has edits under frozen paths (paths that
        /// differ only by case, on a file system that ignores case), without
        /// them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        drop_frozen_edits: bool,
    },
    /// Take a lane's latest landing off trunk again and put its change back
    /// in the lane (used by `pons set land` when a later repo fails). Only
    /// while trunk hasn't moved past it and it isn't on the remote.
    Unland { lane: String, change_id: String },
    /// Recent landings with provenance.
    Log { limit: usize },
    /// Start managing the directory in the envelope's `repo` with Pons.
    /// Always runs in-process (there's no repo for the daemon to own yet).
    Init { lanes_dir: Option<String> },
    /// Which change wrote each line of a file, and who and why.
    /// `lane: None` means trunk.
    Why {
        path: String,
        line: Option<usize>,
        lane: Option<String>,
    },
    /// A lane's change, intent first, and whether it's ready to land.
    Review { lane: String },
    /// Open lanes that change the same lines, so landing one makes the other
    /// conflict (#197). `lane` limits it to pairs that include that lane.
    Overlaps {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
    },
    /// What resolving a conflicted lane needs: each conflicted region (base,
    /// trunk, lane), both sides' diffs, and the trunk changes behind it.
    ConflictContext { lane: String },
    /// Every tracked file in a lane's current change, or trunk (`lane: None`).
    Files { lane: Option<String> },
    /// Step 1 of testing: snapshot the lane and make a throwaway checkout.
    /// Clients normally use [`test`] instead.
    CheckPrepare { lane: String },
    /// Step 3 of testing: store results and delete the checkout.
    CheckRecord {
        plan: CheckPlan,
        results: Vec<CheckResult>,
        /// The device the command checks ran on (#134), for the `check`
        /// event; absent when they ran on the caller's machine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
    },
    /// Delete a prepared checkout without recording anything.
    CheckDiscard { plan: CheckPlan },
    /// Bring plain git commits made in the main checkout onto trunk
    /// (normally automatic).
    Adopt,
    /// Fetch the git remote and bring trunk up to date with it.
    Fetch,
    /// Push trunk to the git remote (never forces).
    Push,
    /// Save a lane's work on the git remote as `pons/wip/<lane>` (never
    /// trunk, never forced; see `pons_engine::LanePush`).
    PushLane { lane: String },
    /// Show or change the repo's deploy command (#129), which a finished
    /// queued exit runs: `set` replaces it, `clear` removes it.
    Deploy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
    },
    /// Show or change who owns trunk (`git` remote or `local` Pons) and
    /// which remote to use.
    Authority {
        set: Option<pons_core::config::Authority>,
        remote: Option<String>,
        /// How landings reach the remote: push trunk, or pull requests.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        land_via: Option<pons_core::config::LandVia>,
    },
    /// Show or change the repo's git account (`~/.pons/accounts.toml`):
    /// `set` assigns one (`system`: the global git setup), `clear` goes
    /// back to the default account. Never includes a token.
    Account {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
    },
    /// Add a git remote (`git remote add`), so fetch and push have
    /// somewhere to go. `name` defaults to `origin`.
    AddRemote {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        url: String,
    },
    /// PR mode: landings on local trunk the remote doesn't have yet, oldest
    /// first, with their pull request state. `fetch` fetches first (which
    /// also adopts squash-merged pull requests). Clients normally use
    /// [`publish`] or [`publish_status`].
    PublishStatus {
        #[serde(default)]
        fetch: bool,
    },
    /// PR mode: push the oldest unpublished landing to its `pons/...` branch;
    /// with `through`, the batch from it through that landing (#165).
    PublishBranch {
        change_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<String>,
    },
    /// PR mode: remember (or forget, with `pr: None`) a landing's pull request.
    PublishRecord {
        change_id: String,
        pr: Option<pons_engine::PrRecord>,
    },
    /// Post the check results recorded for a commit (default: the remote's
    /// trunk) to GitHub as check runs, when the Pons GitHub App covers the
    /// repo (#135). Pons also does this after every push.
    CheckRunsPost {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// Show or change copy-on-write lanes: whether new lanes are clones of
    /// the main checkout, and which top-level folders to leave out.
    LaneClone {
        set: Option<bool>,
        skip: Option<Vec<String>>,
    },
    /// Earlier states of a lane's current change, newest first.
    Checkpoints { lane: String },
    /// Restore a lane's files to a checkpoint (default: the previous state)
    /// as a new snapshot.
    Undo { lane: String, to: Option<String> },
    /// Scan the lines a lane's change adds for likely secrets; `lane: None`
    /// scans every lane.
    Scan { lane: Option<String> },
    /// Show a lane's handoff note, set it (`text`), or remove it (`clear`).
    Note {
        lane: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        clear: bool,
        /// Who is writing the note, `kind:name[@model]`.
        #[serde(default)]
        actor: Option<String>,
    },
    /// Add lanes to the end of the landing queue (a failed lane is retried).
    QueueAdd { lanes: Vec<String> },
    /// The landing queue, in order.
    QueueList,
    /// Take a lane out of the landing queue.
    QueueRemove { lane: String },
    /// Mark a queued lane as failed (used by [`queue_run`]).
    QueueFail { lane: String, reason: String },
    /// What agent runs cost: per lane, per agent and model, in total.
    Cost {
        lane: Option<String>,
        /// Only runs started in the last this many days.
        since_days: Option<u32>,
    },
    /// Open a local issue (on GitHub after `pons issue sync`).
    IssueNew {
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        labels: Vec<String>,
        #[serde(default)]
        milestone: Option<String>,
        #[serde(default)]
        assignee: Option<String>,
        /// Who opens it, `kind:name[@model]`.
        author: String,
    },
    /// Issues, open first, filtered by state, label and milestone.
    IssueList {
        #[serde(default)]
        state: Option<pons_core::issues::IssueState>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        milestone: Option<String>,
    },
    /// One issue with its comments: `#42`, `42` or `L3`.
    IssueShow { issue: String },
    /// Change an issue locally (title, body, labels, milestone, assignee,
    /// state); `pons issue sync` sends it to GitHub.
    IssueEdit {
        issue: String,
        edit: pons_engine::IssueEdit,
    },
    /// Comment on an issue locally.
    IssueComment {
        issue: String,
        body: String,
        /// `kind:name[@model]`.
        author: String,
    },
    /// Step 1 of issue sync: local issues and the remote. Clients use
    /// [`issue_sync`].
    IssueSyncStart,
    /// Where the last issue sync with this GitHub repo stopped pulling.
    IssueSyncCursor { github_repo: String },
    /// Last step of issue sync: store the merged issues and the cursor.
    IssueSyncApply {
        github_repo: String,
        #[serde(default)]
        cursor: Option<String>,
        issues: Vec<pons_core::issues::SyncedIssue>,
    },
    /// Local owner socket only. A repo grant cannot enumerate personal threads.
    ChatThreads { operation: chat::threads::Operation },
    /// Send the repo's main chat a message. It runs as the next turn, queued
    /// behind a running one (see `chat`). Never handled by the repo's owner
    /// thread: `ponsd` runs chat turns itself, else a `pons chat worker`.
    ChatSend {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subscription: Option<String>,
        text: String,
        /// Who sends it, `kind:name`; defaults to the local user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// Use this model for this and later turns.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Use this effort (`low` … `max`) for this and later turns; empty
        /// clears it (#104).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// Files sent with the message (#104): paths, or base64 data.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<chat::AttachmentInput>,
        /// The general chat's message, relayed by the machine it lives on,
        /// which checked it there (L117). Only ponsd's `/v1/rpc` sets it,
        /// for that machine's request; never sent or read.
        #[serde(skip)]
        general_relay: bool,
    },
    /// The main chat's transcript: entries after `since` (a `seq`), else the
    /// last `limit` (default 200). `wait_ms` (at most 30000) waits for an
    /// entry after `since` to arrive, for live views, or for the decisions
    /// to change: from `decisions_rev` (the `ChatStatus.decisions_rev` the
    /// client shows) if given, so a change between two polls returns at once.
    ChatLog {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decisions_rev: Option<u64>,
    },
    /// Open the main chat (#128): create its storage and current session if
    /// they don't exist yet and return the session's last `limit` entries
    /// (default 200) with its status. Never starts the agent; the first
    /// `ChatSend` does, so opening costs nothing.
    ChatOpen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Whether the main chat is running a turn, what's queued, its session
    /// and what it cost so far.
    ChatStatus,
    /// Stop the main chat's running turn; `clear_queue` also drops queued
    /// messages (otherwise they run next); `background` also stops the
    /// chat's background tasks (e.g. a dev server it started).
    ChatStop {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear_queue: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        background: bool,
    },
    /// Stop one of the chat's background commands (L136 part 2b, #247), by
    /// Claude Code's task id or the `tool_use` id of the call that started
    /// it: Claude Code is asked to stop it (`stop_task`, decision 22). The
    /// turn keeps going. Only a person may (`by`, default the local user);
    /// refused for agent actors.
    ChatTaskStop {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Take back a queued main-chat message (#183) before any turn takes it
    /// in: it leaves the queue and a `message_unsent` entry hides it. Refused
    /// for a message the running turn already has. `by` is who unsends it
    /// (default: the local user).
    ChatUnsend {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Read back a main-chat message's stored attachment (#199), by the
    /// message's id and the attachment's 0-based `index` (never by path):
    /// an image as a thumbnail at most `max` pixels on the long edge
    /// (default 320), or with `full` the stored file. Read-only; only files
    /// in the chat's `attachments/<id>/` folder are read.
    ChatAttachment {
        message: u64,
        #[serde(default)]
        index: usize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        full: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u32>,
    },
    /// Start a new session for the main chat without settling it; the old
    /// transcript is archived as a session (see `ChatSessions`).
    ChatReset,
    /// Which Pons events wake the main chat (see `chat::events`): with no
    /// fields, the settings; `on` sets the master switch, `enable` and
    /// `disable` switch notification kinds (`all` for every kind). The
    /// `failure*` and `risky_*` fields change the failure alerts this chat
    /// gets as a watcher (#244, see `chat::failures`).
    ChatEvents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        enable: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        disable: Vec<String>,
        /// The failure alerts' switch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failures: Option<bool>,
        /// At most one failure alert per source chat per this many seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_every_secs: Option<u64>,
        /// Risky command patterns to add (their failures always alert).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        risky_add: Vec<String>,
        /// Risky command patterns to take out.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        risky_remove: Vec<String>,
    },
    /// End the main chat's session: a settle turn lands what's ready, removes
    /// empty lanes, leaves handoff notes and writes a session summary; then
    /// the session is archived and the next message starts a fresh one with
    /// a briefing.
    ChatEnd,
    /// Archive the calling chat after its current handoff turn.
    ChatHandoffEnd,
    /// The main chat's sessions, archived and current.
    ChatSessions,
    /// One chat session with its transcript.
    ChatShow { id: u64 },
    /// Delete an archived chat session.
    ChatDelete { id: u64 },
    /// The briefing a fresh chat session starts with, built from Pons state.
    /// Handled by the repo's owner thread (it reads lanes, the queue and
    /// issues), unlike the other chat requests.
    ChatBriefing,
    /// Approvals waiting for a person (see `chat::approvals`): pending ones,
    /// with `all` also the recently answered.
    ChatApprovals {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
    },
    /// Answer an approval as a person (allow or deny, optionally "always
    /// allow this tool"). Refused for agent actors.
    ChatAnswer {
        #[serde(flatten)]
        answer: chat::approvals::ApprovalAnswer,
    },
    /// Record an approval request from a chat turn or lane agent (sent by
    /// `pons mcp`'s permission prompt tool, which then waits for the
    /// answer). Host only: refused over remote.
    ChatApprovalRequest {
        #[serde(flatten)]
        request: chat::approvals::ApprovalRequest,
    },
    /// Host-only cancellation from an enforced MCP call's original waiter.
    ChatApprovalCancel {
        session_id: String,
        id: u64,
        created_at: i64,
        waiter_pid: u32,
    },
    /// Host-only policy check for an MCP server bound to a chat session.
    ChatToolPolicy {
        session_id: String,
        tool: String,
        input: Value,
    },
    /// Queue an exit (#129): once running agents are done, the main chat
    /// finishes (lands, updates docs, pushes, deploys) or pauses (handoff
    /// notes, unfinished lanes saved to branches). Driven by `ponsd`.
    ExitQueue {
        /// Who queues it, `kind:name`; defaults to the local user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// Cancel a queued exit that hasn't started, or dismiss a finished one.
    ExitCancel,
    /// The repo's queued exit, if any (also in `ChatStatus.exit`).
    ExitStatus,
    /// Run a shell command as a person in the chat's directory (`!`, #147):
    /// the repo root for the main chat, the lane for `lane`'s agent chat. Its
    /// output streams into that chat's transcript and goes with the agent's
    /// next turn. Refused for agent actors.
    ChatRun {
        command: String,
        /// The lane whose agent chat runs it (none: the main chat).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        /// The person running it, `human:<name>`; defaults to the local user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Stop a `!` command (TERM, then KILL after a few seconds).
    ChatRunStop {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
    },
    /// A `!` command and its output: the tail (up to 1 MB), or from
    /// `offset` (a byte offset from an earlier read) on.
    ChatRunOutput {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
    },
    /// Choose the main chat's approval mode (#144): `ask`, `auto`, `full`,
    /// or `default` to follow the agent settings. It also applies to the
    /// repo's lane agents. Only a person (the owner, remotely) may; refused
    /// for agent actors. Returns the chat's status.
    ChatMode {
        mode: String,
        /// Who changes it, `human:<name>`; defaults to the local user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// The chat's decisions for the owner (L116, see `chat::decisions`): the
    /// open ones (also in `ChatStatus.decisions`), with `all` also the
    /// latest closed ones.
    ChatDecisions {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
    },
    /// Record decisions the chat asks the owner for.
    ChatDecisionAdd {
        decisions: Vec<chat::decisions::NewDecision>,
        /// Who records them, `kind:name`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Take back decisions that no longer apply.
    ChatDecisionWithdraw {
        ids: Vec<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// Which client sends it (L138; see [`via`]). ponsd fills in what it
        /// can tell itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<via::Via>,
    },
    /// Record that a person answered a decision in the chat, in `message`
    /// (default: their latest). Sends nothing.
    ChatDecisionMark {
        id: u64,
        answer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<via::Via>,
        /// The person answered this project's decision in the general chat
        /// (decision-sync): `message` is theirs there, and the project's chat
        /// is told the answer (see `chat::decisions::mark_in_general`).
        /// Refused over remote access.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        in_general: bool,
    },
    /// An explicit answer closes the decision and sends a message. A clarification
    /// adds two notices and leaves the card open. Needs `by` (a person) and a
    /// person's client in `via`; refused for agent actors and inside runs.
    ChatDecisionAnswer {
        #[serde(flatten)]
        answer: chat::decisions::DecisionAnswer,
    },
    /// Close a decision unanswered, as a person. Needs what
    /// `ChatDecisionAnswer` needs.
    ChatDecisionDismiss {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<via::Via>,
    },
    /// Ask the owner for a secret (L120, see `chat::secrets`): a card in the
    /// chat (the main chat, General, or `lane`'s agent chat). Only runs on
    /// this computer ask: refused over remote.
    ChatSecretAsk {
        name: String,
        reason: String,
        /// `chat`, `lane` or `project` (a suggestion; the owner chooses).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        /// Who asks, `kind:name`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// A chat's secret requests and the secrets saved from them (names,
    /// reasons and status; never values); `all`: every chat of the repo.
    ChatSecrets {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
    },
    /// Save the secret request `id` asks for, as a person (the owner;
    /// remotely the `secrets` role): `value` goes to this computer's keychain
    /// and nowhere else. Refused for agent actors.
    ChatSecretFill {
        id: u64,
        value: pons_core::broker::SecretValue,
        /// `chat`, `lane` or `project`; default: what was asked for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        /// `once`, `hour`, `day` (default) or `until_deleted`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lasts: Option<String>,
        /// The person, `human:<name>`; defaults to the local user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Turn a secret request down, as a person. Refused for agent actors.
    ChatSecretDecline {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Delete the secret saved from request `id`, as a person: no command
    /// gets it any more and it leaves the keychain. Refused for agent actors.
    ChatSecretDelete {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// The general chat (L112, repo `@general`): every registered repo's
    /// main chat (running, queue, pending approvals, exit), running agents,
    /// and the watches.
    GeneralStatus,
    /// What waits for the owner in every registered repo (L119, repo
    /// `@general`): its chat's and lane agents' pending approvals and
    /// questions, and the general chat's own, for the app's cards. Read only: answers are `ChatAnswer`s
    /// to the repo itself. Host only: refused over remote.
    GeneralWaiting,
    /// The general chat's watches.
    GeneralWatches,
    /// Start watching repos (names or paths) with the owner's instructions:
    /// their notable events reach the general chat, and it may message
    /// their chats.
    GeneralWatch {
        repos: Vec<String>,
        instructions: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Stop a watch (`id`), some repos, or `all`.
    GeneralUnwatch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repos: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
    },
    /// Message a repo's main chat from the general chat (`from` defaults to
    /// `agent:general-chat`); its answer comes back as an event.
    GeneralSend {
        repo: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// The owner's other machines with their projects and those projects'
    /// chats (L117), for the general chat on the machine it lives on: each
    /// project's `path` is the reference its tools take. Only ponsd answers
    /// it, on its socket: refused over remote and without ponsd.
    GeneralMachines,
    /// A read of a project's chat on another machine (L117), for the general
    /// chat: `repo` is the project's reference, `request` a `chat_log` or
    /// `chat_status` request. Like [`Request::GeneralMachines`], ponsd's
    /// socket only.
    GeneralRemote { repo: String, request: Value },
    /// The tools of the MCP connections the repo's chats and agents may use
    /// (L127), named `<connection>__<tool>`, for a run's `pons` server to
    /// list ([`mcp_connections::ConnectionTools`]). Only ponsd answers it,
    /// on its socket: it alone holds the connections' tokens.
    McpConnectionTools,
    /// Call an MCP connection's tool (`<connection>__<tool>`) for one of the
    /// repo's chats or agents (L127): ponsd checks the grant and calls the
    /// server with the token itself, and the server's `tools/call` result
    /// comes back. ponsd's socket only, like [`Request::McpConnectionTools`].
    McpConnectionCall {
        tool: String,
        #[serde(default)]
        arguments: Value,
    },
    /// Start signing in to an OAuth MCP connection (L127 step 2): ponsd
    /// discovers its authorization server, registers, listens on a
    /// loopback port and answers with the URL to open
    /// ([`mcp_oauth::SignInProgress`]). The owner's; ponsd's socket only,
    /// like [`Request::McpConnectionTools`].
    McpConnectionSignIn { name: String },
    /// Where a sign-in ponsd started stands ([`mcp_oauth::SignInProgress`]).
    McpConnectionSignInStatus { name: String },
    /// Revoke and delete a removed OAuth connection's tokens
    /// ([`mcp_oauth::forget`]), those of its `generation` only; refused
    /// while a connection of that generation exists.
    McpConnectionForget {
        name: String,
        #[serde(default)]
        generation: String,
    },
    /// Whether a connection's server answers with its token, and how many
    /// tools it offers ([`mcp_connections::ConnectionCheck`]; the app's
    /// page, `pons mcp-connection status --check`). ponsd's socket only,
    /// like [`Request::McpConnectionTools`].
    McpConnectionCheck { name: String },
    /// The MCP servers the owner's Claude Code and Codex have (L143, see
    /// [`connectors`]), with their status; `refresh` checks them now with
    /// the CLIs' `mcp list`. Names, scopes and addresses only.
    Connectors {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        refresh: bool,
    },
    /// Add an HTTP MCP server by URL to the CLIs' user config (`clients`:
    /// `claude`, `codex`; default every installed one). The owner's
    /// settings: a run's `pons_connector_add` asks the owner first.
    ConnectorAdd {
        name: String,
        url: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        clients: Vec<String>,
    },
    /// Remove a server from a CLI's config (default: every CLI that has it
    /// in user or local scope). `scope` and `project` say which server when
    /// a CLI has more than one by that name; an ambiguous name is refused.
    ConnectorRemove {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Start the CLI's own sign-in for a server, in ponsd: the CLI opens
    /// the browser and stores the tokens itself. Only a person starts it
    /// (`request`: the chat card it answers). ponsd's socket only. The
    /// server is `client`'s `name` in `scope` (and `project`, for local and
    /// project scope); a name that matches more than one is refused.
    ConnectorSignIn {
        name: String,
        client: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<u64>,
        /// The person, `human:<name>`. Required: Pons doesn't assume a
        /// caller that leaves it out is the owner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Stop a sign-in ponsd is running. A person's, like signing in.
    ConnectorSignInCancel {
        name: String,
        client: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// The person, `human:<name>`. Required.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Sign out of a server: the CLI deletes its sign-in. A person's, like
    /// signing in.
    ConnectorSignOut {
        name: String,
        client: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// The person, `human:<name>`. Required.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Ask the owner to sign in to an MCP server (L143): a card in the chat
    /// (the main chat, General, or `lane`'s agent chat). Starts nothing.
    /// Only runs on this computer ask: refused over remote.
    ChatConnectorAsk {
        name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        clients: Vec<String>,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Dismiss a connector sign-in request, as a person.
    ChatConnectorDecline {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
}

/// The longest a [`Request::ChatLog`] waits.
pub const CHAT_MAX_WAIT_MS: u64 = 30_000;

impl Request {
    /// Whether this asks about the daemon itself (no repo needed).
    pub fn is_daemon_info(&self) -> bool {
        matches!(self, Request::Ping | Request::Version)
    }

    /// Whether this is a main-chat request (handled outside the repo's owner
    /// thread; see [`execute_chat`]).
    pub fn is_chat(&self) -> bool {
        matches!(
            self,
            Request::ChatSend { .. }
                | Request::ChatLog { .. }
                | Request::ChatOpen { .. }
                | Request::ChatStatus
                | Request::ChatStop { .. }
                | Request::ChatTaskStop { .. }
                | Request::ChatUnsend { .. }
                | Request::ChatAttachment { .. }
                | Request::ChatReset
                | Request::ChatEvents { .. }
                | Request::ChatEnd
                | Request::ChatHandoffEnd
                | Request::ChatSessions
                | Request::ChatShow { .. }
                | Request::ChatDelete { .. }
                | Request::ChatApprovals { .. }
                | Request::ChatAnswer { .. }
                | Request::ChatApprovalRequest { .. }
                | Request::ChatApprovalCancel { .. }
                | Request::ChatToolPolicy { .. }
                | Request::ExitQueue { .. }
                | Request::ExitCancel
                | Request::ExitStatus
                | Request::ChatRun { .. }
                | Request::ChatRunStop { .. }
                | Request::ChatRunOutput { .. }
                | Request::ChatMode { .. }
                | Request::ChatDecisions { .. }
                | Request::ChatDecisionAdd { .. }
                | Request::ChatDecisionWithdraw { .. }
                | Request::ChatDecisionMark { .. }
                | Request::ChatDecisionAnswer { .. }
                | Request::ChatDecisionDismiss { .. }
                | Request::ChatSecretAsk { .. }
                | Request::ChatSecrets { .. }
                | Request::ChatSecretFill { .. }
                | Request::ChatSecretDecline { .. }
                | Request::ChatSecretDelete { .. }
                | Request::ChatConnectorAsk { .. }
                | Request::ChatConnectorDecline { .. }
                | Request::GeneralStatus
                | Request::GeneralWaiting
                | Request::GeneralWatches
                | Request::GeneralWatch { .. }
                | Request::GeneralUnwatch { .. }
                | Request::GeneralSend { .. }
                | Request::GeneralMachines
                | Request::GeneralRemote { .. }
        )
    }

    /// Whether this is about the owner's Claude Code and Codex MCP servers
    /// (L143): no repo, and never over remote access.
    pub fn is_connector(&self) -> bool {
        matches!(
            self,
            Request::Connectors { .. }
                | Request::ConnectorAdd { .. }
                | Request::ConnectorRemove { .. }
                | Request::ConnectorSignIn { .. }
                | Request::ConnectorSignInCancel { .. }
                | Request::ConnectorSignOut { .. }
        )
    }

    /// Whether this goes to an MCP connection's server (L127), which only
    /// ponsd does, for its socket.
    pub fn is_mcp_connection(&self) -> bool {
        matches!(
            self,
            Request::McpConnectionTools
                | Request::McpConnectionCall { .. }
                | Request::McpConnectionSignIn { .. }
                | Request::McpConnectionSignInStatus { .. }
                | Request::McpConnectionForget { .. }
                | Request::McpConnectionCheck { .. }
        )
    }

    /// Whether this is the general chat reaching a project on another machine
    /// (L117), which only ponsd on General's machine does, for its socket.
    pub fn is_elsewhere(&self) -> bool {
        use machines::elsewhere::is_reference;
        match self {
            Request::GeneralMachines | Request::GeneralRemote { .. } => true,
            Request::GeneralSend { repo, .. } => is_reference(repo),
            Request::GeneralWatch { repos, .. } => repos.iter().any(|r| is_reference(r)),
            _ => false,
        }
    }
}

/// The general chat's workspace (L112) when `repo` names it
/// ([`chat::general::GENERAL_ID`] or a path in the workspace) and the
/// request is a chat request (or its briefing); `None` for a repo. Anything
/// else sent to the general chat is refused: it isn't a repo.
pub fn general_chat_root(repo: &Path, request: &Request) -> Result<Option<PathBuf>, String> {
    if request.is_daemon_info() {
        return Ok(None);
    }
    // Resolution also runs before remote authorization. It must not create
    // a workspace or activate a legacy grant, even for a rejected write.
    let Some(root) = chat::general::lookup(repo) else {
        return Ok(None);
    };
    if request.is_chat() || matches!(request, Request::ChatBriefing) {
        Ok(Some(root))
    } else {
        Err(format!(
            "the general chat isn't a repo: pass a registered repo's path for {}",
            request_name(request)
        ))
    }
}

fn request_name(request: &Request) -> String {
    serde_json::to_value(request)
        .ok()
        .and_then(|v| v.get("method").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "this request".into())
}

/// What the general chat (L112) refuses or answers itself: it has no queued
/// exit and no lanes of its own, and its briefing isn't a repo's.
fn general_chat_request(root: &Path, request: &Request) -> Option<Result<Value, String>> {
    if !chat::general::is_general(root) {
        return None;
    }
    let lane = match request {
        Request::ChatRun { lane, .. }
        | Request::ChatRunStop { lane, .. }
        | Request::ChatRunOutput { lane, .. }
        | Request::ChatSecretAsk { lane, .. }
        | Request::ChatConnectorAsk { lane, .. }
        | Request::ChatSecrets { lane, .. } => lane.as_deref(),
        _ => None,
    };
    match request {
        Request::ExitQueue { .. } | Request::ExitCancel => Some(Err(
            "the general chat has no queued exit: queue one in a repo's chat".into(),
        )),
        _ if lane.is_some_and(|l| !l.trim().is_empty()) => Some(Err(
            "the general chat has no lanes: run it in the repo's lane chat instead".into(),
        )),
        Request::ChatBriefing => {
            Some(serde_json::to_value(chat::general::briefing(root)).map_err(|e| e.to_string()))
        }
        _ => None,
    }
}

/// Run a main-chat request for the repo at `root` (blocking). `ensure_runner`
/// is called when the chat may need a runner: `ponsd` passes one that drains
/// the chat in its own process; in-process callers start a detached
/// `pons chat worker`.
pub fn execute_chat(
    root: &Path,
    request: Request,
    ensure_runner: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Value, String> {
    fn json<T: Serialize>(value: &T) -> Result<Value, String> {
        serde_json::to_value(value).map_err(|e| e.to_string())
    }
    let workspace;
    let root = if request.is_write() && chat::general::is_general(root) {
        workspace = chat::general::ensure()?;
        workspace.as_path()
    } else {
        root
    };
    let resume_on_read = || {
        if !chat::general::is_general(root) || chat::chat_dir(root).join("chat.json").is_file() {
            let _ = ensure_runner(root);
        }
    };
    if let Some(answer) = general_chat_request(root, &request) {
        return answer;
    }
    match request {
        Request::ChatSend {
            subscription,
            text,
            from,
            model,
            effort,
            attachments,
            general_relay,
        } => {
            let sent = chat::send(
                root,
                &ChatSendOptions {
                    subscription,
                    text,
                    from,
                    model,
                    effort,
                    attachments,
                    event: None,
                    general_relay,
                    via: None,
                },
            )?;
            ensure_runner(root)?;
            json(&sent)
        }
        Request::ChatLog {
            since,
            limit,
            wait_ms,
            decisions_rev,
        } => {
            resume_on_read();
            let wait = wait_ms.map(|ms| std::time::Duration::from_millis(ms.min(CHAT_MAX_WAIT_MS)));
            json(&chat::log(root, since, limit, wait, decisions_rev))
        }
        Request::ChatOpen { limit } if chat::general::is_general(root) => {
            // Older clients use open as their initial history read.
            resume_on_read();
            let log = chat::log(root, None, limit, None, None);
            json(&ChatOpened {
                created: false,
                entries: log.entries,
                status: log.status,
            })
        }
        Request::ChatOpen { limit } => {
            let opened = chat::open(root, limit)?;
            // Picks up work a runner left (never starts a turn by itself).
            let _ = ensure_runner(root);
            json(&opened)
        }
        Request::ChatStatus => {
            resume_on_read();
            json(&chat::status(root))
        }
        Request::ChatStop {
            clear_queue,
            background,
        } => {
            let status = chat::stop(root, clear_queue, background)?;
            // The runner records the stopped turn (or a new one does, if the
            // old runner went away).
            let _ = ensure_runner(root);
            json(&status)
        }
        Request::ChatTaskStop { id, by } => {
            let stopped = chat::tasks::stop(root, &id, by.as_deref())?;
            // The runner sees the task end (or gives the stop up).
            let _ = ensure_runner(root);
            json(&stopped)
        }
        Request::ChatUnsend { id, by } => json(&chat::unsend(root, id, by.as_deref())?),
        Request::ChatAttachment {
            message,
            index,
            full,
            max,
        } => json(&chat::attachment(root, message, index, full, max)?),
        Request::ChatReset => json(&chat::reset(root)?),
        Request::ChatEvents {
            on,
            enable,
            disable,
            failures,
            failure_every_secs,
            risky_add,
            risky_remove,
        } => {
            let failures = chat::failures::FailureChange {
                on: failures,
                every_secs: failure_every_secs,
                risky_add,
                risky_remove,
            };
            if on.is_none() && enable.is_empty() && disable.is_empty() && failures.is_empty() {
                json(&chat::events::settings(root))
            } else {
                json(&chat::events::set(root, on, &enable, &disable, &failures)?)
            }
        }
        Request::ChatHandoffEnd => json(&chat::handoff_end(root)?),
        Request::ChatEnd => {
            let ended = chat::end(root)?;
            ensure_runner(root)?;
            json(&ended)
        }
        Request::ChatSessions => json(&chat::sessions(root)),
        Request::ChatShow { id } => json(&chat::show(root, id)?),
        Request::ChatDelete { id } => json(&chat::delete(root, id)?),
        Request::ChatApprovals { all } => json(&chat::approvals::list(root, all)),
        Request::ChatAnswer { answer } => json(&chat::approvals::answer(root, &answer)?),
        Request::ChatToolPolicy {
            session_id,
            tool,
            input,
        } => json(&chat::tool_policy::check(root, &session_id, &tool, &input)?),
        Request::ChatApprovalCancel {
            session_id,
            id,
            created_at,
            waiter_pid,
        } => json(&chat::approvals::cancel_waiter(
            root,
            &session_id,
            id,
            created_at,
            waiter_pid,
        )?),
        Request::ChatApprovalRequest { request } => {
            json(&chat::approvals::request(root, &request)?)
        }
        Request::ExitQueue { from } => json(&exit::queue(root, from)?),
        Request::ExitCancel => json(&exit::cancel(root)?),
        Request::ExitStatus => json(&exit::status(root)),
        Request::ChatRun { command, lane, by } => json(&chat::shell::run(
            &chat::shell::Target::new(root, lane.as_deref()),
            &command,
            by.as_deref(),
        )?),
        Request::ChatRunStop { id, lane } => json(&chat::shell::stop(
            &chat::shell::Target::new(root, lane.as_deref()),
            id,
        )?),
        Request::ChatRunOutput { id, lane, offset } => json(&chat::shell::output(
            &chat::shell::Target::new(root, lane.as_deref()),
            id,
            offset,
        )?),
        Request::ChatMode { mode, by } => {
            let mode = match mode.trim() {
                "default" | "" => None,
                m => Some(m.parse::<chat::ApprovalMode>()?),
            };
            json(&chat::set_approval_mode(root, mode, by.as_deref())?)
        }
        Request::ChatDecisions { all } => json(&chat::decisions::list(root, all)),
        Request::ChatDecisionAdd { decisions, by } => {
            json(&chat::decisions::add(root, &decisions, by.as_deref())?)
        }
        Request::ChatDecisionWithdraw {
            ids,
            reason,
            by,
            via,
        } => json(&chat::decisions::withdraw(
            root,
            &ids,
            reason.as_deref(),
            by.as_deref(),
            via,
        )?),
        Request::ChatDecisionMark {
            id,
            answer,
            message,
            by,
            via,
            in_general: false,
        } => json(&chat::decisions::mark(
            root,
            id,
            &answer,
            message,
            by.as_deref(),
            via,
        )?),
        Request::ChatDecisionMark {
            id,
            answer,
            message,
            by,
            via,
            in_general: true,
        } => {
            let marked =
                chat::decisions::mark_in_general(root, id, &answer, message, by.as_deref(), via)?;
            // The project's chat was told: a turn answers it.
            ensure_runner(root)?;
            json(&marked)
        }
        Request::ChatDecisionAnswer { answer } => {
            let sent = chat::decisions::answer(root, &answer)?;
            if answer.clarify.is_none() {
                ensure_runner(root)?;
            }
            json(&sent)
        }
        Request::ChatDecisionDismiss { id, by, via } => json(&chat::decisions::dismiss(
            root,
            id,
            by.as_deref(),
            via.as_ref(),
        )?),
        Request::ChatSecretAsk {
            name,
            reason,
            scope,
            lane,
            by,
        } => {
            let scope = scope
                .as_deref()
                .map(chat::secrets::SecretScope::parse)
                .transpose()?;
            json(&chat::secrets::ask(
                &chat::shell::Target::new(root, lane.as_deref()),
                &name,
                &reason,
                scope,
                by.as_deref(),
            )?)
        }
        Request::ChatSecrets { lane, all } => {
            if all {
                json(&chat::secrets::for_repo(root))
            } else {
                let lane = lane.as_deref().map(str::trim).filter(|l| !l.is_empty());
                json(&chat::secrets::for_chat(root, lane))
            }
        }
        Request::ChatSecretFill {
            id,
            value,
            scope,
            lasts,
            by,
        } => {
            let scope = scope
                .as_deref()
                .map(chat::secrets::SecretScope::parse)
                .transpose()?;
            let lasts = lasts
                .as_deref()
                .map(chat::secrets::Lasts::parse)
                .transpose()?;
            let answered = chat::secrets::fill(root, id, &value, scope, lasts, by.as_deref())?;
            drop(value);
            if answered.told.is_some() && answered.request.lane.is_none() {
                ensure_runner(root)?;
            }
            json(&answered)
        }
        Request::ChatSecretDecline { id, by } => {
            let answered = chat::secrets::decline(root, id, by.as_deref())?;
            if answered.told.is_some() && answered.request.lane.is_none() {
                ensure_runner(root)?;
            }
            json(&answered)
        }
        Request::ChatSecretDelete { id, by } => {
            json(&chat::secrets::delete(root, id, by.as_deref())?)
        }
        Request::ChatConnectorAsk {
            name,
            clients,
            reason,
            lane,
            by,
        } => json(&chat::connector_requests::ask(
            &chat::shell::Target::new(root, lane.as_deref()),
            &name,
            &clients,
            &reason,
            by.as_deref(),
        )?),
        Request::ChatConnectorDecline { id, by } => {
            let declined = chat::connector_requests::decline(root, id, by.as_deref())?;
            if declined.lane.is_none() {
                ensure_runner(root)?;
            }
            json(&declined)
        }
        Request::GeneralStatus => json(&chat::general::overview(root)?),
        Request::GeneralWaiting => {
            if !chat::general::is_general(root) {
                return Err("ask the general chat (repo \"@general\") what waits".into());
            }
            json(&chat::waiting::all()?)
        }
        Request::GeneralWatches => json(&chat::general::list(root)?),
        Request::GeneralWatch {
            repos,
            instructions,
            by,
        } => json(&chat::general::watch(
            root,
            &repos,
            &instructions,
            by.as_deref(),
        )?),
        Request::GeneralUnwatch { id, repos, all } => {
            json(&chat::general::unwatch(root, id, &repos, all)?)
        }
        Request::GeneralSend { repo, text, from } => {
            let sent = chat::general::send(root, &repo, &text, from.as_deref())?;
            ensure_runner(Path::new(&sent.repo.path))?;
            json(&sent)
        }
        // ponsd's socket takes these first; anywhere else they don't go out.
        Request::GeneralMachines | Request::GeneralRemote { .. } => {
            Err(machines::elsewhere::NEEDS_PONSD.into())
        }
        other => Err(format!("not a chat request: {other:?}")),
    }
}

/// Result of [`Request::Deploy`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeploySettings {
    /// The deploy command; `None`: queued exits skip deploying.
    pub command: Option<String>,
}

/// Result of [`Request::LaneClone`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaneCloneSettings {
    /// The repo setting.
    pub enabled: bool,
    /// Top-level folders left out of clones.
    pub skip: Vec<String>,
    /// `PONS_COW=off` is set in the process that answered, overriding `enabled`.
    pub env_off: bool,
}

impl Request {
    /// Whether the request changes the repo (used for logging and, later, permissions).
    pub fn is_write(&self) -> bool {
        if let Request::ChatEvents {
            on,
            enable,
            disable,
            failures,
            failure_every_secs,
            risky_add,
            risky_remove,
        } = self
        {
            return on.is_some()
                || !enable.is_empty()
                || !disable.is_empty()
                || failures.is_some()
                || failure_every_secs.is_some()
                || !risky_add.is_empty()
                || !risky_remove.is_empty();
        }
        !matches!(
            self,
            Request::Ping
                | Request::Version
                | Request::Lanes
                | Request::Status { .. }
                | Request::Log { .. }
                | Request::Why { .. }
                | Request::Review { .. }
                | Request::Overlaps { .. }
                | Request::ConflictContext { .. }
                | Request::Files { .. }
                | Request::PublishStatus { fetch: false }
                | Request::LaneScope {
                    set: None,
                    clear: false,
                    exclusive: None,
                    ..
                }
                | Request::Checkpoints { .. }
                | Request::Scan { .. }
                | Request::QueueList
                | Request::Note {
                    text: None,
                    clear: false,
                    ..
                }
                | Request::Cost { .. }
                | Request::IssueList { .. }
                | Request::IssueShow { .. }
                | Request::IssueSyncStart
                | Request::IssueSyncCursor { .. }
                | Request::Authority {
                    set: None,
                    remote: None,
                    land_via: None,
                }
                | Request::Account {
                    set: None,
                    clear: false,
                }
                | Request::LaneClone {
                    set: None,
                    skip: None,
                }
                | Request::LaneClean { dry_run: true, .. }
                | Request::Storage { .. }
                | Request::LaneCost { .. }
                | Request::LaneCleanup {
                    auto: None,
                    paths: None,
                    reset: false,
                }
                | Request::BuildCache {
                    enabled: None,
                    max_gb: None,
                }
                | Request::ChatLog { .. }
                | Request::ChatOpen { .. }
                | Request::ChatStatus
                | Request::ChatSessions
                | Request::ChatShow { .. }
                | Request::ChatAttachment { .. }
                | Request::ChatBriefing
                | Request::ChatApprovals { .. }
                | Request::ChatToolPolicy { .. }
                | Request::ExitStatus
                | Request::Deploy {
                    set: None,
                    clear: false,
                }
                | Request::ChatRunOutput { .. }
                | Request::ChatDecisions { .. }
                | Request::ChatSecrets { .. }
                | Request::Connectors { .. }
                | Request::GeneralStatus
                | Request::GeneralWaiting
                | Request::GeneralWatches
                | Request::GeneralMachines
                | Request::GeneralRemote { .. }
        )
    }
}

impl Request {
    /// Where a request records which client sent it (L138), if it does: the
    /// ones that close a decision.
    pub fn via_mut(&mut self) -> Option<&mut Option<via::Via>> {
        match self {
            Request::ChatDecisionAnswer {
                answer: chat::decisions::DecisionAnswer { via, .. },
            }
            | Request::ChatDecisionDismiss { via, .. }
            | Request::ChatDecisionMark { via, .. }
            | Request::ChatDecisionWithdraw { via, .. } => Some(via),
            _ => None,
        }
    }

    /// Name the client sending this (`desktop`, `cli`, `mcp`), for requests
    /// that record it. Only a claim: ponsd adds what it can tell itself.
    pub fn sent_by(mut self, client: via::ClientKind) -> Self {
        if let Some(via) = self.via_mut() {
            *via = Some(via::Via::said(client));
        }
        self
    }

    /// The request came over this computer's socket (or runs in-process)
    /// from process `pid`: see [`via::Via::local`].
    pub fn arrived_locally(&mut self, pid: Option<u32>) {
        if let Some(via) = self.via_mut() {
            *via = Some(via::Via::local(via.as_ref(), pid));
        }
    }

    /// Refuse answering or dismissing from a process whose environment
    /// identifies a run (`PONS_CHAT`, `PONS_LANE` or an agent `PONS_ACTOR`),
    /// before anything is sent, whatever actor the request names. This is
    /// a client guard for an intact run environment, not authentication of
    /// a person against a same-user process that controls its environment.
    fn refuse_in_runs(&self) -> Result<(), String> {
        if matches!(self, Request::ChatThreads { .. }) && chat::approvals::in_run() {
            return Err("the conversation catalog is only available to the owner".into());
        }
        if matches!(
            self,
            Request::ChatDecisionAnswer { .. } | Request::ChatDecisionDismiss { .. }
        ) && chat::approvals::in_run()
        {
            return Err(
                "only a person can answer or dismiss a decision, not the chat or an agent (this runs inside one: PONS_CHAT, PONS_LANE or an agent PONS_ACTOR is set)"
                    .into(),
            );
        }
        // Connectors (L143): signing in opens the owner's browser and signing
        // out deletes their sign-in; a run asks with pons_connector_signin.
        if matches!(
            self,
            Request::ConnectorSignIn { .. }
                | Request::ConnectorSignInCancel { .. }
                | Request::ConnectorSignOut { .. }
                | Request::ChatConnectorDecline { .. }
        ) && chat::approvals::in_run()
        {
            return Err(
                "only a person signs in to, cancels, signs out of or dismisses a connector sign-in, not the chat or an agent (this runs inside one: PONS_CHAT, PONS_LANE or an agent PONS_ACTOR is set); ask the owner with pons_connector_signin"
                    .into(),
            );
        }
        Ok(())
    }

    /// What kind of action this is, for remote permissions (see
    /// `pons_core::permissions`): reads; lane work (contributor); landing,
    /// checks, the queue and talking to the git remote (maintainer);
    /// approvals and settings (owner).
    pub fn action(&self) -> pons_core::permissions::Action {
        use pons_core::permissions::Action;
        match self {
            r if !r.is_write() => Action::Read,
            Request::ChatThreads { .. } => Action::Settings,
            Request::Approve { .. } => Action::Approve,
            Request::ChatSend { subscription, model, effort, .. }
                if subscription.is_some() || model.is_some() || effort.is_some() => Action::Settings,
            Request::Init { .. }
            | Request::Authority { .. }
            | Request::AddRemote { .. }
            | Request::Account { .. }
            | Request::LaneClone { .. }
            | Request::LaneCleanup { .. }
            | Request::BuildCache { .. }
            // The deploy command runs on the host: a setting, like authority.
            | Request::Deploy { .. }
            // How much the chat and agents may do unasked: the owner's.
            | Request::ChatMode { .. } => Action::Settings,
            Request::Land { .. }
            | Request::Unland { .. }
            | Request::CheckPrepare { .. }
            | Request::CheckRecord { .. }
            | Request::CheckDiscard { .. }
            | Request::QueueAdd { .. }
            | Request::QueueRemove { .. }
            | Request::QueueFail { .. } => Action::Land,
            Request::Adopt
            | Request::Fetch
            | Request::Push
            | Request::PushLane { .. }
            | Request::PublishStatus { .. }
            | Request::PublishBranch { .. }
            | Request::PublishRecord { .. }
            | Request::CheckRunsPost { .. }
            | Request::IssueSyncApply { .. } => Action::Publish,
            // The chat starts agents and lands; ponsd also requires
            // maintainer to send (see `agent_start_allowed`).
            Request::ChatSend { .. }
            | Request::ChatStop { .. }
            | Request::ChatUnsend { .. }
            | Request::ChatReset
            | Request::ChatEvents { .. } => Action::AgentStart,
            // The general chat (L112): messaging a repo chat is talking to
            // it; a watch decides what wakes the general chat.
            Request::GeneralSend { .. }
            | Request::GeneralWatch { .. }
            | Request::GeneralUnwatch { .. } => Action::AgentStart,
            // Decisions (L116): answering sends the chat a message.
            Request::ChatDecisionAdd { .. }
            | Request::ChatDecisionWithdraw { .. }
            | Request::ChatDecisionMark { .. }
            | Request::ChatDecisionAnswer { .. }
            | Request::ChatDecisionDismiss { .. } => Action::AgentStart,
            Request::ChatEnd | Request::ChatHandoffEnd => Action::AgentStart,
            // Deleting a transcript is like removing history: maintainer.
            Request::ChatDelete { .. } => Action::Land,
            // Answering lets a run do what it asked (run commands, land):
            // maintainer; protected-path approvals also need `approve`
            // (checked by ponsd's remote handler).
            Request::ChatAnswer { .. } => Action::Land,
            // An exit lands, pushes and deploys on its own once agents are
            // done (and ponsd also requires what the chat needs): maintainer.
            // Cancelling stops that from happening: the same.
            Request::ExitQueue { .. } | Request::ExitCancel => Action::Land,
            // `!` commands run anything as the host's user (#147).
            // So is stopping one of the chat's commands: the owner's, like
            // `!` commands (L136 part 2b).
            Request::ChatRun { .. } | Request::ChatRunStop { .. } | Request::ChatTaskStop { .. } => {
                Action::Shell
            }
            // Secret requests (L120): filling one in, declining and deleting
            // are the owner's (`secrets`). Asking comes only from runs on the
            // host (ponsd refuses it over remote); it's a chat write.
            Request::ChatSecretFill { .. }
            | Request::ChatSecretDecline { .. }
            | Request::ChatSecretDelete { .. } => Action::Secrets,
            Request::ChatSecretAsk { .. } => Action::Write,
            // Connectors (L143): the owner's Claude Code and Codex settings
            // and sign-ins (ponsd refuses them over remote anyway).
            Request::ConnectorAdd { .. }
            | Request::ConnectorRemove { .. }
            | Request::ConnectorSignIn { .. }
            | Request::ConnectorSignInCancel { .. }
            | Request::ConnectorSignOut { .. }
            | Request::ChatConnectorDecline { .. } => Action::Settings,
            Request::ChatConnectorAsk { .. } => Action::Write,
            _ => Action::Write,
        }
    }

    /// The token scope a remote caller needs for this request (see
    /// `pons_core::remote`): the scope of [`Request::action`]'s role. Reads
    /// need `read`; approving protected paths and changing settings
    /// (authority, lane clones, init) need `admin`; everything else needs
    /// `write`.
    pub fn required_scope(&self) -> pons_core::remote::Scope {
        self.action().min_role().scope()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    /// Any path inside the repo or one of its lanes. Ignored for `Ping`.
    pub repo: PathBuf,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Run a request against an open repo. Errors are flattened to strings
/// because they cross process boundaries.
/// A landing or removal of a lane under way (L120): its close is recorded
/// as pending ([`chat::secrets::lane_closing`]) until [`settle_lane_close`]
/// settles it. While it's under way, nothing in this process settles it
/// from the facts early ([`reconcile_lane_closes`]).
struct LaneClose<'a> {
    root: &'a Path,
    lane: &'a str,
    at: i64,
    /// The lane's change when the close began.
    change: String,
}

/// The closes under way in this process: (repo, lane, when recorded).
static CLOSES_UNDER_WAY: std::sync::Mutex<Vec<(PathBuf, String, i64)>> =
    std::sync::Mutex::new(Vec::new());

fn under_way() -> std::sync::MutexGuard<'static, Vec<(PathBuf, String, i64)>> {
    CLOSES_UNDER_WAY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Drop for LaneClose<'_> {
    fn drop(&mut self) {
        under_way()
            .retain(|(root, lane, at)| !(root == self.root && lane == self.lane && *at == self.at));
    }
}

/// Start closing `lane` (landing or removing it): settle its earlier
/// closes the facts can decide, then record this one as pending. No lane,
/// or no record: an error, and nothing changes.
pub(crate) async fn begin_lane_close<'a>(
    repo: &'a PonsRepo,
    lane: &'a str,
) -> Result<LaneClose<'a>, String> {
    let change = repo
        .lane_records()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|l| l.name == lane)
        .map(|l| l.change_id)
        .ok_or_else(|| pons_engine::Error::NoSuchLane(lane.to_owned()).to_string())?;
    reconcile_lane_closes(repo, lane).await;
    let at = chat::secrets::lane_closing(repo.root(), lane, &change)?;
    under_way().push((repo.root().to_owned(), lane.to_owned(), at));
    Ok(LaneClose {
        root: repo.root(),
        lane,
        at,
        change,
    })
}

/// Settle `close` for a landing or removal that ended with `outcome`. Done:
/// the lane is closed (its agent chat archived, its secrets revoked). An
/// error, whichever: decided from the facts ([`settle_from_facts`]), and
/// still reported.
pub(crate) async fn settle_lane_close<T, E: std::fmt::Display>(
    repo: &PonsRepo,
    close: LaneClose<'_>,
    done: &str,
    outcome: Result<T, E>,
) -> Result<T, String> {
    match &outcome {
        Ok(_) => lane_closed(close.root, close.lane, done),
        Err(_) => settle_from_facts(repo, close.lane, close.at, Some(&close.change), done).await,
    }
    drop(close);
    outcome.map_err(|e| e.to_string())
}

/// Settle the pending close of `lane` recorded at `at` for its change
/// `change` from what the repos say ([`PonsRepo::lane_fate`]), never from
/// which error a landing or removal ended with: a landing writes git's refs
/// one by one before jj records it, so trunk may have moved whatever
/// failed. Cancelled (the lane's secrets usable again) only when the lane
/// is still there and its change is on trunk neither in jj nor in git;
/// closed when it's on trunk or the lane is gone; left pending (unusable,
/// not revoked) when that can't be told, for [`reconcile_lane_closes`]
/// to settle later from the same facts.
async fn settle_from_facts(repo: &PonsRepo, lane: &str, at: i64, change: Option<&str>, done: &str) {
    let fate = match change {
        Some(change) => repo
            .lane_fate(lane, change)
            .await
            .map_err(|e| e.to_string()),
        // Recorded without its change (by an earlier build): only a lane
        // that's gone can be told.
        None => match repo.lane_records() {
            Ok(lanes) if !lanes.iter().any(|l| l.name == lane) => Ok(pons_engine::LaneFate::Closed),
            Ok(_) => Err("its change wasn't recorded".to_owned()),
            Err(e) => Err(e.to_string()),
        },
    };
    match fate {
        Ok(pons_engine::LaneFate::Open) => {
            if let Err(e) = chat::secrets::lane_close_failed(repo.root(), lane, at) {
                eprintln!("pons: lane {lane}'s secrets stay unusable until it closes: {e}");
            }
        }
        Ok(pons_engine::LaneFate::Closed) => lane_closed(repo.root(), lane, done),
        Err(e) => eprintln!(
            "pons: can't tell whether lane {lane} closed ({e}); its secrets stay unusable \
             until that's known"
        ),
    }
}

/// The lane closed: its agent chat goes read-only with it (#67) and its
/// secrets are revoked.
fn lane_closed(root: &Path, lane: &str, done: &str) {
    if let Err(e) = agent_chat::archive(root, lane, done) {
        eprintln!("pons: {e}");
    }
}

/// Settle `lane`'s pending closes that no landing or removal under way in
/// this process still owns, from the facts ([`settle_from_facts`]).
async fn reconcile_lane_closes(repo: &PonsRepo, lane: &str) {
    let pending = match chat::secrets::pending_closes(repo.root(), lane) {
        Ok(pending) => pending,
        Err(e) => {
            eprintln!("pons: {e}");
            return;
        }
    };
    for close in pending {
        let owned = under_way()
            .iter()
            .any(|(root, l, at)| root == repo.root() && l == lane && *at == close.at);
        if owned {
            continue;
        }
        let done = match repo.lane_records() {
            Ok(lanes) if lanes.iter().any(|l| l.name == lane) => "landed",
            _ => "removed",
        };
        settle_from_facts(repo, lane, close.at, close.change.as_deref(), done).await;
    }
}

pub async fn execute(repo: &PonsRepo, request: Request) -> Result<Value, String> {
    fn json<T: Serialize>(value: T) -> Result<Value, String> {
        serde_json::to_value(value).map_err(|e| e.to_string())
    }
    let err = |e: pons_engine::Error| e.to_string();
    match request {
        Request::ChatThreads { .. } => {
            Err("conversation catalog requires the local owner socket".into())
        }
        Request::Ping => json(ping_info()),
        // ponsd's socket takes these first; anywhere else no token is read.
        Request::McpConnectionTools
        | Request::McpConnectionCall { .. }
        | Request::McpConnectionSignIn { .. }
        | Request::McpConnectionSignInStatus { .. }
        | Request::McpConnectionForget { .. }
        | Request::McpConnectionCheck { .. } => Err(mcp_connections::NEEDS_PONSD.into()),
        // ponsd's socket takes these first too (L143).
        request @ (Request::Connectors { .. }
        | Request::ConnectorAdd { .. }
        | Request::ConnectorRemove { .. }
        | Request::ConnectorSignIn { .. }
        | Request::ConnectorSignInCancel { .. }
        | Request::ConnectorSignOut { .. }) => connectors::serve(request, false),
        Request::Version => json(version_info()),
        request @ (Request::ChatSend { .. }
        | Request::ChatLog { .. }
        | Request::ChatOpen { .. }
        | Request::ChatStatus
        | Request::ChatStop { .. }
        | Request::ChatTaskStop { .. }
        | Request::ChatUnsend { .. }
        | Request::ChatAttachment { .. }
        | Request::ChatReset
        | Request::ChatEvents { .. }
        | Request::ChatEnd
        | Request::ChatHandoffEnd
        | Request::ChatSessions
        | Request::ChatShow { .. }
        | Request::ChatDelete { .. }
        | Request::ChatApprovals { .. }
        | Request::ChatAnswer { .. }
        | Request::ChatApprovalRequest { .. }
        | Request::ChatApprovalCancel { .. }
        | Request::ChatToolPolicy { .. }
        | Request::ExitQueue { .. }
        | Request::ExitCancel
        | Request::ExitStatus
        | Request::ChatRun { .. }
        | Request::ChatRunStop { .. }
        | Request::ChatRunOutput { .. }
        | Request::ChatMode { .. }
        | Request::ChatDecisions { .. }
        | Request::ChatDecisionAdd { .. }
        | Request::ChatDecisionWithdraw { .. }
        | Request::ChatDecisionMark { .. }
        | Request::ChatDecisionAnswer { .. }
        | Request::ChatDecisionDismiss { .. }
        | Request::ChatSecretAsk { .. }
        | Request::ChatSecrets { .. }
        | Request::ChatSecretFill { .. }
        | Request::ChatSecretDecline { .. }
        | Request::ChatSecretDelete { .. }
        | Request::ChatConnectorAsk { .. }
        | Request::ChatConnectorDecline { .. }
        | Request::GeneralStatus
        | Request::GeneralWaiting
        | Request::GeneralWatches
        | Request::GeneralWatch { .. }
        | Request::GeneralUnwatch { .. }
        | Request::GeneralSend { .. }
        | Request::GeneralMachines
        | Request::GeneralRemote { .. }) => {
            execute_chat(repo.root(), request, &chat::ensure_local_runner)
        }
        Request::ChatBriefing => json(chat::briefing(repo).await?),
        Request::Lanes => json(repo.lanes().await.map_err(err)?),
        Request::Status { lane } => json(repo.lane(&lane).await.map_err(err)?),
        Request::LaneNew {
            name,
            intent,
            actor,
            thread,
            scope,
            exclusive,
            issue,
        } => {
            let actor: Actor = actor.parse().map_err(|e: pons_core::ParseError| e.0)?;
            let issue = issue.map(|i| repo.issue(&i)).transpose().map_err(err)?;
            let intent = match &issue {
                Some(i) if intent.trim().is_empty() => i.title.clone(),
                _ => intent,
            };
            let scope = if scope.is_empty() {
                None
            } else {
                Some(
                    pons_core::scope::LaneScope::new(&scope, exclusive)
                        .map_err(|e: pons_core::ParseError| e.0)?,
                )
            };
            let mut t = pons_engine::timing::Phases::new("lane new request");
            // Low on space: the disk guard starts cleaning finished lanes in
            // the background (the lane is made either way).
            disk_guard::before_lane_new(repo.root());
            t.mark("disk guard");
            let view = repo
                .lane_new_scoped(&name, &intent, Provenance { actor, thread }, scope)
                .await
                .map_err(err)?;
            t.mark("lane");
            match issue {
                Some(issue) => {
                    repo.link_lane_issue(&name, &format!("L{}", issue.id))
                        .map_err(err)?;
                    json(repo.lane(&name).await.map_err(err)?)
                }
                None => json(view),
            }
        }
        Request::IssueNew {
            title,
            body,
            labels,
            milestone,
            assignee,
            author,
        } => json(
            repo.issue_new(&title, &body, labels, milestone, assignee, &author)
                .map_err(err)?,
        ),
        Request::IssueList {
            state,
            label,
            milestone,
        } => json(
            repo.issue_list(&pons_core::issues::IssueFilter {
                state,
                label,
                milestone,
            })
            .map_err(err)?,
        ),
        Request::IssueShow { issue } => json(repo.issue(&issue).map_err(err)?),
        Request::IssueEdit { issue, edit } => json(repo.issue_edit(&issue, &edit).map_err(err)?),
        Request::IssueComment {
            issue,
            body,
            author,
        } => json(repo.issue_comment(&issue, &body, &author).map_err(err)?),
        Request::IssueSyncStart => json(repo.issue_sync_start().map_err(err)?),
        Request::IssueSyncCursor { github_repo } => {
            json(repo.issue_sync_cursor(&github_repo).map_err(err)?)
        }
        Request::IssueSyncApply {
            github_repo,
            cursor,
            issues,
        } => {
            repo.issue_sync_apply(&github_repo, cursor.as_deref(), &issues)
                .map_err(err)?;
            json(serde_json::json!({ "stored": issues.len() }))
        }
        Request::LaneScope {
            lane,
            set,
            clear,
            exclusive,
        } => json(
            repo.lane_set_scope(&lane, set, clear, exclusive)
                .await
                .map_err(err)?,
        ),
        Request::Approve {
            lane,
            actor,
            version,
        } => {
            let actor: Actor = actor.parse().map_err(|e: pons_core::ParseError| e.0)?;
            json(
                repo.approve_version(&lane, actor, version.as_ref())
                    .await
                    .map_err(err)?,
            )
        }
        Request::LaneDescribe { lane, intent } => {
            json(repo.lane_describe(&lane, &intent).await.map_err(err)?)
        }
        Request::LaneRemoveFinished { lane } => {
            json(lane_clean::remove_finished(repo, &lane).await?)
        }
        Request::LaneRemove { lane } => {
            // No removal without a record of it for the lane's secrets
            // (L120): an error here changes nothing.
            let close = begin_lane_close(repo, &lane).await?;
            // A preview serving from the lane's directory goes with it.
            let removed = match preview::forget_lane(repo.root(), &lane) {
                Ok(()) => repo.lane_remove(&lane).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            settle_lane_close(repo, close, "removed", removed).await?;
            json(serde_json::json!({ "removed": lane }))
        }
        Request::Snapshot { lane } => json(repo.snapshot(lane.as_deref()).await.map_err(err)?),
        Request::Sync { lane } => json(repo.sync(lane.as_deref()).await.map_err(err)?),
        Request::Land {
            lane,
            allow_secrets,
            waived_version,
            set,
            drop_frozen_edits,
        } => {
            agents::sync_runs(repo);
            // No landing without a record of it for the lane's secrets
            // (L120): an error here changes nothing.
            let close = begin_lane_close(repo, &lane).await?;
            let landed = repo
                .land_with(
                    &lane,
                    &pons_engine::LandOptions {
                        allow_secrets,
                        waived_version,
                        set,
                        drop_frozen_edits,
                    },
                )
                .await;
            let landed = settle_lane_close(repo, close, "landed", landed).await?;
            // Queued for cleanup in the background (the checks too), if
            // automatic cleanup is on.
            lane_clean::after_land(repo, &lane);
            json(landed)
        }
        Request::Unland { lane, change_id } => {
            json(repo.unland(&lane, &change_id).await.map_err(err)?)
        }
        Request::Checkpoints { lane } => json(repo.checkpoints(&lane).await.map_err(err)?),
        Request::Undo { lane, to } => json(repo.undo(&lane, to.as_deref()).await.map_err(err)?),
        Request::Scan { lane } => {
            let lanes = match lane {
                Some(lane) => vec![lane],
                None => repo
                    .lane_records()
                    .map_err(err)?
                    .into_iter()
                    .map(|l| l.name)
                    .collect(),
            };
            let mut out = Vec::with_capacity(lanes.len());
            for lane in lanes {
                out.push(repo.scan_secrets(&lane).await.map_err(err)?);
            }
            json(out)
        }
        Request::Note {
            lane,
            text,
            clear,
            actor,
        } => {
            if clear {
                repo.clear_note(&lane).map_err(err)?;
                return json(Option::<pons_core::HandoffNote>::None);
            }
            match text {
                Some(text) => {
                    let actor = actor.unwrap_or_else(|| "agent:unknown".to_owned());
                    json(Some(repo.set_note(&lane, &text, &actor).map_err(err)?))
                }
                None => json(repo.note(&lane).map_err(err)?),
            }
        }
        Request::QueueAdd { lanes } => json(repo.queue_add(&lanes).map_err(err)?),
        Request::QueueList => json(repo.queue_list().map_err(err)?),
        Request::QueueRemove { lane } => json(repo.queue_remove(&lane).map_err(err)?),
        Request::QueueFail { lane, reason } => json(repo.queue_fail(&lane, &reason).map_err(err)?),
        Request::Log { limit } => {
            agents::sync_runs(repo);
            let landings = repo.log(limit).await.map_err(err)?;
            let mut out = Vec::with_capacity(landings.len());
            for landing in landings {
                let runs = repo.run_totals(&landing.landing.change_id).map_err(err)?;
                out.push(LandingRuns { landing, runs });
            }
            json(out)
        }
        Request::Init { .. } => Err(format!("{} is already a Pons repo", repo.root().display())),
        Request::Why { path, line, lane } => {
            agents::sync_runs(repo);
            let why = repo.why(&path, line, lane.as_deref()).await.map_err(err)?;
            let mut runs = std::collections::BTreeMap::new();
            for id in why.hunks.iter().filter_map(|h| h.change_id.as_ref()) {
                if !runs.contains_key(id)
                    && let Some(totals) = repo.run_totals(id).map_err(err)?
                {
                    runs.insert(id.clone(), totals);
                }
            }
            json(WhyRuns { why, runs })
        }
        Request::Review { lane } => {
            agents::sync_runs(repo);
            let review = repo.review(&lane).await.map_err(err)?;
            let runs = repo.run_totals(&review.view.lane.change_id).map_err(err)?;
            json(ReviewRuns { review, runs })
        }
        Request::Overlaps { lane } => json(repo.overlaps(lane.as_deref()).await.map_err(err)?),
        Request::ConflictContext { lane } => json(repo.conflict_context(&lane).await.map_err(err)?),
        Request::Cost { lane, since_days } => {
            agents::sync_runs(repo);
            json(cost::report(repo, lane, since_days).map_err(err)?)
        }
        Request::Files { lane } => json(repo.files(lane.as_deref()).await.map_err(err)?),
        Request::CheckPrepare { lane } => json(repo.check_plan(&lane).await.map_err(err)?),
        Request::CheckRecord { plan, results, .. } => {
            json(repo.record_checks(&plan, &results).map_err(err)?)
        }
        Request::Adopt => json(repo.adopt().await.map_err(err)?),
        Request::Fetch => json(repo.fetch().await.map_err(err)?),
        Request::Push => json(repo.push().await.map_err(err)?),
        Request::PushLane { lane } => json(repo.push_lane(&lane).await.map_err(err)?),
        Request::Deploy { set, clear } => {
            let config = if clear {
                repo.set_deploy(None).map_err(err)?
            } else if set.is_some() {
                repo.set_deploy(set).map_err(err)?
            } else {
                repo.config()
            };
            json(DeploySettings {
                command: config.deploy,
            })
        }
        Request::Authority {
            set,
            remote,
            land_via,
        } => json(
            repo.set_authority_with(set, remote, land_via)
                .await
                .map_err(err)?,
        ),
        Request::AddRemote { name, url } => json(repo.add_remote(name, &url).await.map_err(err)?),
        Request::Account { set, clear } => json(if clear {
            repo.set_account(None).map_err(err)?
        } else if set.is_some() {
            repo.set_account(set).map_err(err)?
        } else {
            repo.account().map_err(err)?
        }),
        Request::PublishStatus { fetch } => json(repo.publish_status(fetch).await.map_err(err)?),
        Request::PublishBranch { change_id, through } => json(
            repo.publish_batch_branch(&change_id, through.as_deref())
                .await
                .map_err(err)?,
        ),
        Request::PublishRecord { change_id, pr } => {
            repo.record_pr(&change_id, pr).map_err(err)?;
            json(serde_json::json!({ "recorded": change_id }))
        }
        Request::CheckRunsPost { commit } => {
            json(repo.post_check_runs(commit.as_deref()).map_err(err)?)
        }
        Request::LaneClean {
            lane,
            finished,
            dry_run,
        } => json(lane_clean::clean(repo, lane, finished, dry_run).await?),
        Request::Storage { refresh, wait } => {
            json(storage::show(repo.root(), refresh, wait).await?)
        }
        Request::LaneCost { lane } => json(lane_cost::cost(repo, lane)?),
        Request::LaneCleanup { auto, paths, reset } => {
            if auto.is_some() || paths.is_some() || reset {
                chat::approvals::refuse_owner_only_in_runs("which build output is cleaned")?;
                repo.set_lane_cleanup(auto, paths, reset).map_err(err)?;
            }
            json(lane_clean::settings(repo))
        }
        Request::BuildCache { enabled, max_gb } => {
            if enabled.is_some() || max_gb.is_some() {
                chat::approvals::refuse_owner_only_in_runs("the build cache")?;
                json(repo.set_build_cache(enabled, max_gb).map_err(err)?)
            } else {
                json(repo.build_cache_status())
            }
        }
        Request::LaneClone { set, skip } => {
            let config = repo.set_lane_clone(set, skip).map_err(err)?;
            json(LaneCloneSettings {
                enabled: config.lane_clone,
                skip: config.lane_clone_skip,
                env_off: !pons_engine::cow_enabled(),
            })
        }
        Request::CheckDiscard { plan } => {
            pons_engine::discard_plan(&plan);
            json(serde_json::json!({ "discarded": plan.workdir }))
        }
    }
}

/// Initialize a repo (in-process; see [`Request::Init`]).
async fn init(path: &Path, lanes_dir: Option<String>) -> Result<Value, String> {
    // Before git runs there.
    sandbox::check_new_repo(path)?;
    let mut repo = PonsRepo::init(path).await.map_err(|e| e.to_string())?;
    if let Some(dir) = lanes_dir {
        repo.set_lanes_dir(&path.join(dir))
            .map_err(|e| e.to_string())?;
    }
    // Best effort: a read-only home shouldn't make init fail.
    let _ = pons_core::registry::add(repo.root(), None);
    Ok(serde_json::json!({
        "root": repo.root(),
        "trunk": repo.config().trunk,
        "authority": repo.config().authority,
        "lanes_dir": repo.lanes_dir(),
    }))
}

/// A registered repo as listed: the registry entry plus facts read from the
/// repo at listing time (not stored in the registry).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoListing {
    #[serde(flatten)]
    pub entry: pons_core::registry::RepoEntry,
    /// The git remote trunk syncs with (`origin` unless configured). `None`
    /// means the repo is local only: nothing leaves this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// That remote's URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// The git account the repo pushes as (`pons account use`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// That account's GitHub login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_login: Option<String>,
}

impl RepoListing {
    pub fn of(entry: pons_core::registry::RepoEntry) -> Self {
        let (remote, remote_url) = pons_engine::git_remote(Path::new(&entry.path)).unzip();
        let account = pons_core::accounts::resolve_for_root(Path::new(&entry.path))
            .ok()
            .and_then(|r| r.account);
        Self {
            entry,
            remote,
            remote_url,
            account_login: account.as_ref().and_then(|a| a.login.clone()),
            account: account.map(|a| a.id),
        }
    }
}

/// Repos this machine's Pons knows about (`pons init` adds them), each with
/// its git remote, if any (read from git config, no network).
pub fn repos() -> Result<Vec<RepoListing>, String> {
    Ok(registered_repos()?
        .into_iter()
        .map(RepoListing::of)
        .collect())
}

/// The registry alone, for callers that only need paths.
pub fn registered_repos() -> Result<Vec<pons_core::registry::RepoEntry>, String> {
    pons_core::registry::list().map_err(|e| e.to_string())
}

/// Register an existing Pons repo, found from any path inside it or a lane.
pub fn repo_add(path: &Path, name: Option<&str>) -> Result<pons_core::registry::RepoEntry, String> {
    let root = pons_engine::find_root(path).map_err(|e| e.to_string())?;
    sandbox::check_new_repo(&root)?;
    pons_core::registry::add(&root, name).map_err(|e| e.to_string())
}

/// Forget a repo (its files are untouched). Accepts the registered path even
/// if the directory no longer exists.
pub fn repo_remove(path: &Path) -> Result<bool, String> {
    let root = pons_engine::find_root(path).unwrap_or_else(|_| path.to_owned());
    pons_core::registry::remove(&root).map_err(|e| e.to_string())
}

/// MCP servers, skills, agents, instructions and env keys across the user's
/// config and every registered repo (no secret values).
pub fn assets() -> Result<Vec<pons_core::assets::Asset>, String> {
    let roots: Vec<PathBuf> = registered_repos()?
        .into_iter()
        .map(|r| PathBuf::from(r.path))
        .collect();
    Ok(pons_core::assets::inventory(&roots))
}

// The shared-assets library (M6): see `pons_core::library`.

use pons_core::library::{self, LibKind, Tools};

/// Everything in the library, optionally of one kind.
pub fn library_list(kind: Option<&str>) -> Result<Vec<library::LibEntry>, String> {
    let kind = kind.map(LibKind::parse).transpose()?;
    Ok(library::list(kind))
}

/// Import an asset into the library from a file or a repo (see
/// [`library::add`]).
pub fn library_add(
    kind: &str,
    name: &str,
    from: &Path,
    entry: Option<&str>,
    force: bool,
) -> Result<library::AddOutcome, String> {
    library::add(LibKind::parse(kind)?, name, from, entry, force)
}

pub fn library_show(reference: &str) -> Result<library::LibShow, String> {
    library::show(reference)
}

pub fn library_remove(reference: &str) -> Result<library::RemoveOutcome, String> {
    library::remove(reference)
}

pub fn library_profile_new(
    name: &str,
    include: &[String],
    description: Option<&str>,
    force: bool,
) -> Result<library::ProfileView, String> {
    library::profile_new(name, include, description, force)
}

pub fn library_profile_edit(
    name: &str,
    add: &[String],
    remove: &[String],
    description: Option<&str>,
) -> Result<library::ProfileView, String> {
    library::profile_edit(name, add, remove, description)
}

pub fn library_profile_list() -> Result<Vec<library::ProfileView>, String> {
    Ok(library::profile_list())
}

/// Change what a repo inherits from the library (`.pons/assets.toml`).
pub fn assets_inherit(
    repo: &Path,
    add: &[String],
    remove: &[String],
    disable: &[String],
    enable: &[String],
) -> Result<library::RepoAssets, String> {
    let root = pons_engine::find_root(repo).map_err(|e| e.to_string())?;
    library::inherit_edit(&root, add, remove, disable, enable)
}

/// Options for [`assets_apply`].
#[derive(Debug, Default, Clone)]
pub struct AssetsApplyOptions {
    /// "claude", "codex" or "all"; None: the repo's `tools`, else what the
    /// last apply used, else all.
    pub tool: Option<String>,
    pub dry_run: bool,
    /// Replace the user's own same-named MCP servers, skills and agents.
    pub force: bool,
    /// References to inherit first (added to `.pons/assets.toml`).
    pub inherit: Vec<String>,
}

/// Materialize a repo's inherited assets into `.mcp.json`,
/// `.codex/config.toml`, `.claude/skills`, `.agents/skills`,
/// `.claude/agents` and AGENTS.md.
pub fn assets_apply(
    repo: &Path,
    opts: &AssetsApplyOptions,
) -> Result<library::ApplyOutcome, String> {
    let root = pons_engine::find_root(repo).map_err(|e| e.to_string())?;
    let tools = opts.tool.as_deref().map(Tools::parse).transpose()?;
    if opts.dry_run {
        // Preview with the extra references, without writing the config.
        return library::apply(&root, tools, true, opts.force, &opts.inherit);
    }
    if !opts.inherit.is_empty() {
        library::inherit_edit(&root, &opts.inherit, &[], &[], &[])?;
    }
    library::apply(&root, tools, false, opts.force, &[])
}

/// Registered repos whose materialized asset files differ from their
/// inheritance.
pub fn assets_drift() -> Result<Vec<library::DriftReport>, String> {
    let roots: Vec<PathBuf> = registered_repos()?
        .into_iter()
        .map(|r| PathBuf::from(r.path))
        .collect();
    Ok(library::drift(&roots))
}

/// Run every check in trunk's `pons.toml` against a lane's current change.
///
/// Preparing and recording go through [`dispatch`] (quick, and they need the
/// repo); the checks themselves run here, in the caller's process, with the
/// caller's environment (PATH, agent logins). That keeps long checks from
/// holding up the daemon.
///
/// When the owner routed this repo's checks to a device (#134) and it's
/// online, the command checks run there instead (testing agents still run
/// here); the results are recorded on the lane exactly like local ones.
pub async fn test(repo: &Path, lane: &str) -> Result<TestOutcome, String> {
    test_with_log(repo, lane, None).await
}

/// [`test`], passing a device run's log to `on_log` as it arrives.
pub async fn test_with_log(
    repo: &Path,
    lane: &str,
    on_log: Option<devices::LogSink>,
) -> Result<TestOutcome, String> {
    let plan: CheckPlan = decode(
        dispatch(
            repo,
            Request::CheckPrepare {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    // Checks run the lane's code: in the sandbox, when agents' runs are.
    let sandbox = match sandbox::for_program(sandbox::Work::Lane(&plan.workdir)) {
        Ok(sandbox) => sandbox,
        Err(e) => {
            let _ = dispatch(repo, Request::CheckDiscard { plan }).await;
            return Err(e);
        }
    };
    let mut run_plan = plan.clone();
    let ran = tokio::task::spawn_blocking(move || {
        // The build cache (opt-in, never in a sandbox): Cargo profile
        // folders from the seed, and sccache for the commands.
        if sandbox.is_none() {
            pons_engine::build_cache::prepare_checks(&mut run_plan);
        }
        run_routed(&run_plan, sandbox.as_ref(), on_log.as_ref())
    })
    .await;
    let routed = match ran {
        Ok(ran) => ran,
        Err(e) => {
            let _ = dispatch(repo, Request::CheckDiscard { plan }).await;
            return Err(format!("running checks failed: {e}"));
        }
    };
    let mut outcome: TestOutcome = decode(
        dispatch(
            repo,
            Request::CheckRecord {
                plan,
                results: routed.results,
                device: routed.device.clone(),
            },
        )
        .await?,
    )?;
    outcome.device = routed.device;
    outcome.routing = routed.routing;
    outcome.sandboxed = routed.sandboxed;
    Ok(outcome)
}

/// Where a plan's checks ran, and how.
struct Routed {
    /// In the plan's order.
    results: Vec<CheckResult>,
    /// The device used.
    device: Option<String>,
    /// How they were routed.
    routing: Option<String>,
    /// Whether all of them ran in a sandbox.
    sandboxed: bool,
}

/// Run a plan's checks where the repo's rule says: command checks on the
/// chosen device, everything else here, in `sandbox` if there's one.
fn run_routed(
    plan: &CheckPlan,
    sandbox: Option<&pons_platform::confine::Sandbox>,
    on_log: Option<&devices::LogSink>,
) -> Routed {
    let here = |plan: &CheckPlan, routing: Option<String>| Routed {
        results: pons_engine::run_checks_in(plan, sandbox),
        device: None,
        routing,
        sandboxed: sandbox.is_some(),
    };
    let decision = devices::route_checks(&plan.root);
    let Some(device) = decision.device else {
        return here(plan, decision.why);
    };
    if !plan.secrets_needed.is_empty() {
        return here(
            plan,
            Some(format!(
                "ran here, not on {}: these checks need secrets, and devices never receive secrets",
                device.name
            )),
        );
    }
    let (remote, local): (Vec<_>, Vec<_>) =
        plan.checks.iter().cloned().partition(|c| c.run.is_some());
    if remote.is_empty() {
        return here(
            plan,
            Some(format!(
                "ran here, not on {}: only command checks run on devices",
                device.name
            )),
        );
    }
    let why = decision.why.unwrap_or_default();
    match devices::run_on_device(&device, plan, &remote, on_log) {
        Ok((mut results, sandboxed_there)) => {
            if !local.is_empty() {
                let local_plan = CheckPlan {
                    checks: local,
                    ..plan.clone()
                };
                results.extend(pons_engine::run_checks_in(&local_plan, sandbox));
            }
            let order = |r: &CheckResult| {
                plan.checks
                    .iter()
                    .position(|c| c.name == r.name)
                    .unwrap_or(usize::MAX)
            };
            results.sort_by_key(order);
            let mut routing = format!("on {} ({why})", device.name);
            if sandbox.is_some() && !sandboxed_there {
                routing.push_str(&format!(
                    "; not in a sandbox there: {} doesn't run checks in one",
                    device.name
                ));
            }
            Routed {
                results,
                device: Some(device.name.clone()),
                routing: Some(routing),
                sandboxed: sandboxed_there
                    && (sandbox.is_some() || plan.checks.len() == remote.len()),
            }
        }
        Err(devices::RemoteFailure::NotStarted(e)) => here(
            plan,
            Some(format!(
                "ran here: {} couldn't start the run ({e})",
                device.name
            )),
        ),
        Err(devices::RemoteFailure::Lost(e)) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let results = plan
                .checks
                .iter()
                .map(|spec| CheckResult {
                    lane: plan.lane.clone(),
                    change_id: plan.change_id.clone(),
                    commit_id: plan.commit_id.clone(),
                    tree_id: plan.tree_id.clone(),
                    parent_id: plan.parent_id.clone(),
                    name: spec.name.clone(),
                    kind: spec.kind().to_owned(),
                    status: pons_core::CheckStatus::Error,
                    summary: e.clone(),
                    output: String::new(),
                    tester: format!("device:{}", device.name),
                    duration_ms: 0,
                    created_at: now,
                })
                .collect();
            Routed {
                results,
                device: Some(device.name.clone()),
                routing: Some(format!("on {} ({why})", device.name)),
                sandboxed: false,
            }
        }
    }
}

/// What `land --test` did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestedLanding {
    pub sync: pons_engine::SyncOutcome,
    pub test: TestOutcome,
    /// Present when the checks passed and the change landed.
    pub land: Option<pons_engine::LandOutcome>,
    /// With `--fix`: the fixer agent started after failing checks, or why not.
    #[serde(flatten, default)]
    pub fix: FixStart,
}

/// Sync a lane onto trunk, run its checks, and land it if they all pass.
/// Fails without landing if syncing leaves conflicts. When a check fails,
/// returns `Ok` with `land: None` so the caller can show the results.
pub async fn land_tested(repo: &Path, lane: &str) -> Result<TestedLanding, String> {
    land_tested_with(repo, lane, &Default::default(), None).await
}

/// [`land_tested`] with secret-scan waivers (`path:line` or `path`), and
/// with `fix` set, start a fixer agent in the lane when a check fails (see
/// [`fix_lane`]). Never lands the fixer's work itself.
pub async fn land_tested_with(
    repo: &Path,
    lane: &str,
    waivers: &chat::approvals::Waivers,
    fix: Option<&FixOptions>,
) -> Result<TestedLanding, String> {
    waivers.recheck(repo, lane)?;
    let sync: pons_engine::SyncOutcome = decode(
        dispatch(
            repo,
            Request::Sync {
                lane: Some(lane.to_owned()),
            },
        )
        .await?,
    )?;
    if sync.has_conflict {
        let mut message = format!(
            "lane {lane:?} conflicts with trunk after syncing; resolve the conflicts in the lane, then land again"
        );
        if let Some(options) = fix {
            waivers.recheck(repo, lane)?;
            message.push_str(&conflict_fix_note(fix_conflicts(repo, lane, options).await));
        }
        return Err(message);
    }
    waivers.recheck(repo, lane)?;
    let test = test(repo, lane).await?;
    waivers.recheck(repo, lane)?;
    let land = if test.passed {
        let result: pons_engine::LandOutcome = decode(
            dispatch(
                repo,
                Request::Land {
                    lane: lane.to_owned(),
                    allow_secrets: waivers.allow_secrets.clone(),
                    waived_version: waivers.version.clone(),
                    set: None,
                    drop_frozen_edits: waivers.drop_frozen_edits,
                },
            )
            .await?,
        )?;
        waivers.confirm(repo, &result)?;
        Some(result)
    } else {
        None
    };
    let fix = match fix {
        Some(options) if !test.passed => fix_lane(repo, &test, options).await?,
        _ => FixStart::default(),
    };
    Ok(TestedLanding {
        sync,
        test,
        land,
        fix,
    })
}

/// Land a lane (no checks run here); with `fix` set and the landing
/// stopped by a conflict, start a fixer agent that resolves it (see
/// [`fix_conflicts`]) and say so in the error. The reply is the
/// [`pons_engine::LandOutcome`].
pub async fn land_fixing(
    repo: &Path,
    lane: &str,
    waivers: &chat::approvals::Waivers,
    fix: Option<&FixOptions>,
) -> Result<Value, String> {
    waivers.recheck(repo, lane)?;
    let landed = dispatch(
        repo,
        Request::Land {
            lane: lane.to_owned(),
            allow_secrets: waivers.allow_secrets.clone(),
            waived_version: waivers.version.clone(),
            set: None,
            drop_frozen_edits: waivers.drop_frozen_edits,
        },
    )
    .await;
    if let Ok(value) = &landed
        && waivers.tracked()
    {
        let result: pons_engine::LandOutcome = serde_json::from_value(value.clone())
            .map_err(|_| "Landing returned an unknown result. Inspect it before retrying.")?;
        waivers.confirm(repo, &result)?;
    }
    let (Err(message), Some(options)) = (&landed, fix) else {
        return landed;
    };
    let conflicted = dispatch(
        repo,
        Request::Status {
            lane: lane.to_owned(),
        },
    )
    .await
    .ok()
    .and_then(|view| view["has_conflict"].as_bool())
    .unwrap_or(false);
    if !conflicted {
        return landed;
    }
    waivers.recheck(repo, lane)?;
    Err(format!(
        "{message}{}",
        conflict_fix_note(fix_conflicts(repo, lane, options).await)
    ))
}

/// What starting a conflict fixer did, as a sentence to append to the
/// conflict error.
fn conflict_fix_note(started: Result<FixStart, String>) -> String {
    match started {
        Ok(FixStart { fix: Some(run), .. }) => format!(
            ". Started {} (run {}) in the lane to resolve them; review its work, then land again",
            run.agent, run.id
        ),
        Ok(FixStart {
            fix_skipped: Some(why),
            ..
        }) => format!(". No conflict fixer started: {why}"),
        Ok(_) => String::new(),
        Err(e) => format!(". Couldn't start a conflict fixer: {e}"),
    }
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| format!("decoding reply: {e}"))
}

pub fn ping_info() -> Value {
    serde_json::json!({
        "name": "ponsd",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
    })
}

/// The reply to [`Request::Version`]: [`ping_info`] plus this process's
/// binary.
pub fn version_info() -> Value {
    let mut info = ping_info();
    info["binary"] = serde_json::json!(
        std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    );
    info
}

/// What the daemon says about itself ([`Client::daemon_version`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DaemonVersion {
    pub version: Option<String>,
    pub protocol: Option<u64>,
    /// The running daemon's executable; None from daemons older than the
    /// `version` request.
    pub binary: Option<PathBuf>,
    /// Whether it answered `version` (false: it only knows `ping`).
    pub handshake: bool,
    /// The rest of the reply (`repos`, `http` from a ping).
    #[serde(skip)]
    pub info: Value,
}

impl DaemonVersion {
    fn from_info(info: Value, handshake: bool) -> Self {
        Self {
            version: info["version"].as_str().map(str::to_owned),
            protocol: info["protocol"].as_u64(),
            binary: info["binary"].as_str().map(PathBuf::from),
            handshake,
            info,
        }
    }
}

/// What a caller says when the running ponsd doesn't know
/// `lane_remove_finished` (it's older). Nothing was removed.
pub const REMOVE_FINISHED_NEEDS_UPDATE: &str = "Update Pons on this computer: its background service is too old to remove a lane only if it's finished, so nothing was removed.";

/// The command that points the background service at the ponsd that
/// matches this `pons`.
pub const DAEMON_FIX_COMMAND: &str = "pons daemon install";

/// Whether a daemon reply means it couldn't read the request at all: id 0
/// (ponsd answers unparseable lines with id 0) or serde's "unknown variant"
/// (a method it doesn't have).
pub fn is_unreadable_request(reply_id: u64, error: Option<&str>) -> bool {
    reply_id == 0 || error.is_some_and(|e| e.contains("unknown variant"))
}

/// The error for a request the daemon couldn't read: most likely the daemon
/// is older than this client. `daemon` is its version if known.
pub fn old_daemon_error(daemon: Option<&DaemonVersion>, detail: Option<&str>) -> String {
    let client = env!("CARGO_PKG_VERSION");
    let daemon_version = daemon.and_then(|d| d.version.as_deref());
    let same = daemon_version.is_some_and(|v| v == client);
    let mut out = if same {
        format!("ponsd v{client} couldn't read this request (same version as this client).")
    } else {
        let running = match (daemon_version, daemon.and_then(|d| d.binary.as_ref())) {
            (Some(v), Some(b)) => format!("ponsd v{v} (from {})", b.display()),
            (Some(v), None) => format!("ponsd v{v}"),
            _ => "ponsd (an unknown, older version)".to_owned(),
        };
        format!(
            "{running} couldn't read this request: the background service is probably older than this client (v{client})."
        )
    };
    if !same {
        out.push_str(&format!(
            " Fix: run `{DAEMON_FIX_COMMAND}` with the current pons, or switch to the bundled service in the Pons app (Settings › Command line tools)."
        ));
    }
    if let Some(detail) = detail.filter(|d| !d.is_empty()) {
        let short: String = detail.chars().take(160).collect();
        let more = if short.len() < detail.len() {
            "…"
        } else {
            ""
        };
        out.push_str(&format!(" (ponsd said: {short}{more})"));
    }
    out
}

/// Where the daemon listens: `$PONS_SOCKET`, else `~/.pons/ponsd.sock` (a
/// named pipe on Windows).
pub fn socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PONS_SOCKET") {
        return PathBuf::from(path);
    }
    let home = pons_platform::home_dir().unwrap_or_else(|| PathBuf::from("."));
    pons_platform::local::default_address(&home.join(".pons"))
}

/// How `dispatch` chooses between the daemon and running in-process,
/// from `$PONS_DAEMON`: `auto` (default), `require` or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonMode {
    Auto,
    Require,
    Off,
}

impl DaemonMode {
    pub fn from_env() -> Self {
        match std::env::var("PONS_DAEMON").as_deref() {
            Ok("require") => DaemonMode::Require,
            Ok("off") => DaemonMode::Off,
            _ => DaemonMode::Auto,
        }
    }
}

/// A connection to `ponsd`.
pub struct Client {
    reader: BufReader<pons_platform::local::ReadHalf>,
    writer: pons_platform::local::WriteHalf,
    next_id: u64,
}

impl Client {
    pub async fn connect(socket: &Path) -> std::io::Result<Self> {
        let stream = pons_platform::local::connect(socket).await?;
        let (read, writer) = pons_platform::local::split(stream);
        Ok(Self {
            reader: BufReader::new(read),
            writer,
            next_id: 1,
        })
    }

    /// Send one request and read its reply line.
    async fn roundtrip(&mut self, repo: &Path, request: Request) -> Result<(u64, Reply), String> {
        let id = self.next_id;
        self.next_id += 1;
        let envelope = Envelope {
            id,
            repo: repo.to_owned(),
            request,
        };
        let mut line = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("sending to ponsd: {e}"))?;
        let mut buf = String::new();
        let n = self
            .reader
            .read_line(&mut buf)
            .await
            .map_err(|e| format!("reading from ponsd: {e}"))?;
        if n == 0 {
            return Err("ponsd closed the connection".into());
        }
        let reply: Reply =
            serde_json::from_str(&buf).map_err(|e| format!("bad reply from ponsd: {e}"))?;
        Ok((id, reply))
    }

    pub async fn call(&mut self, repo: &Path, request: Request) -> Result<Value, String> {
        let guarded_removal = matches!(request, Request::LaneRemoveFinished { .. });
        let (id, reply) = self.roundtrip(repo, request).await?;
        if is_unreadable_request(reply.id, reply.error.as_deref()) {
            // Ask what it is on the same connection, so the error can name
            // both versions. A daemon that can't even answer `ping` stays
            // "unknown".
            let daemon = self.daemon_version().await.ok();
            let old = old_daemon_error(daemon.as_ref(), reply.error.as_deref());
            if guarded_removal {
                // Never retried as a plain `lane_remove`: that one doesn't
                // check the lane is finished.
                return Err(format!("{REMOVE_FINISHED_NEEDS_UPDATE} {old}"));
            }
            return Err(old);
        }
        if reply.id != id {
            return Err(format!(
                "ponsd replied to request {} instead of {id}",
                reply.id
            ));
        }
        match (reply.result, reply.error) {
            (_, Some(error)) => Err(error),
            (Some(result), None) => Ok(result),
            (None, None) => Ok(Value::Null),
        }
    }

    /// The version handshake: `version`, falling back to `ping` for
    /// daemons that don't know it (they reply with id 0).
    pub async fn daemon_version(&mut self) -> Result<DaemonVersion, String> {
        let root = Path::new("/");
        let (id, reply) = self.roundtrip(root, Request::Version).await?;
        if reply.id == id
            && reply.error.is_none()
            && let Some(info) = reply.result
        {
            return Ok(DaemonVersion::from_info(info, true));
        }
        let (id, reply) = self.roundtrip(root, Request::Ping).await?;
        match (reply.id == id, reply.result, reply.error) {
            (true, Some(info), None) => Ok(DaemonVersion::from_info(info, false)),
            (_, _, Some(error)) => Err(error),
            _ => Err("ponsd didn't answer ping".into()),
        }
    }
}

/// Run a request through the daemon if it's running, otherwise in-process.
///
/// The in-process path runs on a dedicated thread with its own runtime, so
/// the returned future is `Send` (the engine's futures are not), which lets
/// async servers like the MCP handler call this freely.
pub async fn dispatch(repo: &Path, request: Request) -> Result<Value, String> {
    pons_core::peers::refuse_remote_repo(repo)?;
    request.refuse_in_runs()?;
    let own;
    let repo = if matches!(request, Request::ChatHandoffEnd) {
        own = chat::handoff_root(repo)?;
        own.as_path()
    } else {
        repo
    };
    let mode = DaemonMode::from_env();
    if mode != DaemonMode::Off && !matches!(request, Request::Init { .. }) {
        match Client::connect(&socket_path()).await {
            Ok(mut client) => return client.call(repo, request).await,
            Err(e) if mode == DaemonMode::Require => {
                return Err(format!(
                    "ponsd isn't reachable at {} ({e}); start it with `ponsd` or `pons daemon install`",
                    socket_path().display()
                ));
            }
            Err(_) => {}
        }
    }
    run_local(repo.to_owned(), request).await
}

/// Run a request in-process on a dedicated thread.
pub async fn run_local(repo: PathBuf, mut request: Request) -> Result<Value, String> {
    pons_core::peers::refuse_remote_repo(&repo)?;
    request.refuse_in_runs()?;
    let repo = if matches!(request, Request::ChatHandoffEnd) {
        chat::handoff_root(&repo)?
    } else {
        repo
    };
    // No ponsd between: the client is this process.
    request.arrived_locally(Some(std::process::id()));
    let handle = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(async move {
            match request {
                Request::ChatThreads { operation } => return chat::threads::serve(operation),
                Request::Ping => return Ok(ping_info()),
                Request::Version => return Ok(version_info()),
                Request::Init { lanes_dir } => return init(&repo, lanes_dir).await,
                // Only ponsd holds MCP connections' tokens (L127).
                ref r if r.is_mcp_connection() => {
                    return Err(mcp_connections::NEEDS_PONSD.into());
                }
                // No repo, and signing in needs ponsd (L143).
                ref r if r.is_connector() => return connectors::serve(request, false),
                _ => {}
            }
            if let Some(root) = general_chat_root(&repo, &request)? {
                return execute_chat(&root, request, &chat::ensure_local_runner);
            }
            let repo = PonsRepo::open(&repo).map_err(|e| e.to_string())?;
            let result = execute(&repo, request).await;
            // No daemon to finish build output cleanup after this process.
            lane_clean::wait_for_background();
            result
        })
    });
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join());
    });
    match rx.await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("pons engine thread panicked".into()),
        Err(_) => Err("pons engine thread vanished".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake ponsd: `known` methods get `answer(method)`,
    /// anything else the reply an old ponsd gives an unparseable line (id 0).
    async fn fake_daemon(
        socket: &Path,
        known: &'static [&'static str],
        answer: fn(&str) -> Value,
    ) -> tokio::task::JoinHandle<()> {
        let mut listener = pons_platform::local::Listener::bind(socket).await.unwrap();
        tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            let (read, mut write) = pons_platform::local::split(stream);
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let v: Value = serde_json::from_str(&line).unwrap();
                let method = v["method"].as_str().unwrap_or_default().to_owned();
                let reply = if known.contains(&method.as_str()) {
                    serde_json::json!({ "id": v["id"], "result": answer(&method) })
                } else {
                    serde_json::json!({
                        "id": 0,
                        "error": format!("bad request: unknown variant `{method}`, expected one of `ping`, `lanes`, `status`")
                    })
                };
                let mut out = reply.to_string();
                out.push('\n');
                write.write_all(out.as_bytes()).await.unwrap();
            }
        })
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn old_ping(_: &str) -> Value {
        serde_json::json!({ "name": "ponsd", "version": "0.2.1", "protocol": 1 })
    }

    /// Cleanup requests: a dry run is a read whatever else it says, any
    /// other clean is lane work, and changing the settings is the owner's.
    #[test]
    fn lane_cleanup_requests_are_classified_by_what_they_do() {
        use pons_core::permissions::Action;
        for lane in [None, Some("a".to_owned())] {
            for finished in [false, true] {
                for dry_run in [false, true] {
                    let r = Request::LaneClean {
                        lane: lane.clone(),
                        finished,
                        dry_run,
                    };
                    assert_eq!(r.is_write(), !dry_run, "{r:?}");
                    let want = if dry_run { Action::Read } else { Action::Write };
                    assert_eq!(r.action(), want, "{r:?}");
                }
            }
        }
        let show = Request::LaneCleanup {
            auto: None,
            paths: None,
            reset: false,
        };
        assert_eq!(show.action(), Action::Read);
        for change in [
            Request::LaneCleanup {
                auto: Some(false),
                paths: None,
                reset: false,
            },
            Request::LaneCleanup {
                auto: None,
                paths: Some(vec!["target/debug".into()]),
                reset: false,
            },
            Request::LaneCleanup {
                auto: None,
                paths: None,
                reset: true,
            },
        ] {
            assert_eq!(change.action(), Action::Settings, "{change:?}");
        }
        // Automatic cleanup isn't a request: an `auto` field is ignored.
        let r: Request = serde_json::from_str(
            r#"{"method":"lane_clean","params":{"finished":true,"auto":true}}"#,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&r).unwrap()["params"].get("auto"),
            None
        );
    }

    #[test]
    fn old_daemon_rejecting_a_request_gets_a_readable_error() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("ponsd.sock");
        block_on(async {
            let server = fake_daemon(&socket, &["ping"], old_ping).await;
            let mut client = Client::connect(&socket).await.unwrap();
            let err = client
                .call(Path::new("/r"), Request::ChatStatus)
                .await
                .unwrap_err();
            assert!(!err.contains("instead of"), "{err}");
            assert!(err.contains("ponsd v0.2.1"), "{err}");
            assert!(
                err.contains(&format!("this client (v{})", env!("CARGO_PKG_VERSION"))),
                "{err}"
            );
            assert!(err.contains("probably older"), "{err}");
            assert!(err.contains("`pons daemon install`"), "{err}");
            assert!(err.contains("unknown variant `chat_status`"), "{err}");
            // The connection still works afterwards.
            let ping = client.call(Path::new("/"), Request::Ping).await.unwrap();
            assert_eq!(ping["version"], "0.2.1");
            drop(client);
            server.await.unwrap();
        });
    }

    /// Removing a finished lane is its own request: an older ponsd (which
    /// would ignore a `finished` field on `lane_remove` and remove anyway)
    /// rejects it, the caller is told to update Pons, and nothing retries
    /// it as a plain `lane_remove`.
    #[test]
    fn old_daemon_refuses_removing_a_finished_lane_and_nothing_falls_back() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("ponsd.sock");
        block_on(async {
            fn removed(method: &str) -> Value {
                assert_ne!(method, "lane_remove", "fell back to the unguarded removal");
                old_ping(method)
            }
            // It knows `lane_remove` (and would remove), not the guarded one.
            let server = fake_daemon(&socket, &["ping", "lane_remove"], removed).await;
            let mut client = Client::connect(&socket).await.unwrap();
            let err = client
                .call(
                    Path::new("/r"),
                    Request::LaneRemoveFinished {
                        lane: "done".into(),
                    },
                )
                .await
                .unwrap_err();
            assert!(err.starts_with(REMOVE_FINISHED_NEEDS_UPDATE), "{err}");
            assert!(err.contains("nothing was removed"), "{err}");
            assert!(err.contains("ponsd v0.2.1"), "{err}");
            assert!(
                err.contains("unknown variant `lane_remove_finished`"),
                "{err}"
            );
            drop(client);
            server.await.unwrap();
        });
        // What goes over the wire: the method alone says it's guarded.
        let wire = serde_json::to_value(Request::LaneRemoveFinished {
            lane: "done".into(),
        })
        .unwrap();
        assert_eq!(
            wire,
            serde_json::json!({ "method": "lane_remove_finished", "params": { "lane": "done" } })
        );
        let plain = serde_json::to_value(Request::LaneRemove {
            lane: "done".into(),
        })
        .unwrap();
        assert_eq!(
            plain,
            serde_json::json!({ "method": "lane_remove", "params": { "lane": "done" } })
        );
    }

    /// Removing a lane, guarded or not, is lane work: the same permission.
    #[test]
    fn removing_a_finished_lane_needs_what_removing_a_lane_needs() {
        let guarded = Request::LaneRemoveFinished { lane: "a".into() };
        let plain = Request::LaneRemove { lane: "a".into() };
        assert!(guarded.is_write());
        assert_eq!(guarded.action(), plain.action());
        assert_eq!(guarded.action(), pons_core::permissions::Action::Write);
        assert_eq!(guarded.required_scope(), plain.required_scope());
    }

    #[test]
    fn version_handshake_falls_back_to_ping_on_an_old_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old.sock");
        let new = tmp.path().join("new.sock");
        block_on(async {
            let server = fake_daemon(&old, &["ping"], old_ping).await;
            let mut client = Client::connect(&old).await.unwrap();
            let v = client.daemon_version().await.unwrap();
            assert_eq!(v.version.as_deref(), Some("0.2.1"));
            assert_eq!(v.protocol, Some(1));
            assert!(!v.handshake);
            assert!(v.binary.is_none());
            drop(client);
            server.await.unwrap();

            let server = fake_daemon(&new, &["ping", "version"], |method| {
                let mut info = old_ping(method);
                info["version"] = serde_json::json!("0.2.2");
                if method == "version" {
                    info["binary"] =
                        serde_json::json!("/Applications/Pons.app/Contents/MacOS/ponsd");
                }
                info
            })
            .await;
            let mut client = Client::connect(&new).await.unwrap();
            let v = client.daemon_version().await.unwrap();
            assert!(v.handshake);
            assert_eq!(v.version.as_deref(), Some("0.2.2"));
            assert_eq!(
                v.binary.as_deref(),
                Some(Path::new("/Applications/Pons.app/Contents/MacOS/ponsd"))
            );
            drop(client);
            server.await.unwrap();
        });
    }

    #[test]
    fn old_daemon_error_wording() {
        // Nothing known about the daemon: still readable, still has the fix.
        let err = old_daemon_error(None, None);
        assert!(err.contains("unknown, older version"), "{err}");
        assert!(err.contains("pons daemon install"), "{err}");
        let same = DaemonVersion {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            protocol: Some(1),
            binary: None,
            handshake: true,
            info: Value::Null,
        };
        let err = old_daemon_error(Some(&same), Some("bad request: x"));
        assert!(err.contains("same version"), "{err}");
        assert!(!err.contains("probably older"), "{err}");
        let long = "y".repeat(500);
        assert!(old_daemon_error(None, Some(&long)).ends_with("…)"));
        assert!(is_unreadable_request(0, None));
        assert!(is_unreadable_request(3, Some("unknown variant `version`")));
        assert!(!is_unreadable_request(3, Some("no lane named x")));
    }

    #[test]
    fn chat_session_permissions() {
        use pons_core::permissions::{Action, Role};
        assert_eq!(Request::ChatSessions.action(), Action::Read);
        assert_eq!(Request::ChatShow { id: 1 }.action(), Action::Read);
        let photo = Request::ChatAttachment {
            message: 1,
            index: 0,
            full: true,
            max: None,
        };
        assert!(!photo.is_write());
        assert!(photo.is_chat());
        assert_eq!(photo.action(), Action::Read);
        assert_eq!(Request::ChatBriefing.action(), Action::Read);
        // Opening only makes an empty session; readers may open it (#128).
        assert_eq!(Request::ChatOpen { limit: None }.action(), Action::Read);
        assert!(Request::ChatOpen { limit: None }.is_chat());
        assert_eq!(
            Request::ChatDelete { id: 1 }.action().min_role(),
            Role::Maintainer
        );
        assert_eq!(Request::ChatEnd.action(), Action::AgentStart);
        assert_eq!(Request::ChatHandoffEnd.action(), Action::AgentStart);
        assert!(Request::ChatHandoffEnd.is_chat() && Request::ChatHandoffEnd.is_write());
        assert!(Request::ChatEnd.is_chat() && Request::ChatDelete { id: 1 }.is_chat());
        assert!(
            !Request::ChatBriefing.is_chat(),
            "the briefing needs the repo"
        );
    }

    #[test]
    fn remote_scopes() {
        use pons_core::remote::Scope;
        assert_eq!(Request::Lanes.required_scope(), Scope::Read);
        assert_eq!(
            Request::Authority {
                set: None,
                remote: None,
                land_via: None
            }
            .required_scope(),
            Scope::Read
        );
        let land = Request::Land {
            lane: "a".into(),
            allow_secrets: Vec::new(),
            drop_frozen_edits: false,
            set: None,
            waived_version: None,
        };
        assert_eq!(land.required_scope(), Scope::Write);
        let approve = Request::Approve {
            version: None,
            lane: "a".into(),
            actor: "human:x".into(),
        };
        assert_eq!(approve.required_scope(), Scope::Admin);
        assert_eq!(
            Request::Authority {
                set: None,
                remote: Some("origin".into()),
                land_via: None
            }
            .required_scope(),
            Scope::Admin
        );
        let add = Request::AddRemote {
            name: None,
            url: "git@example.com:a/b.git".into(),
        };
        assert_eq!(add.required_scope(), Scope::Admin);
        // Changing lane-clone settings is a setting now (owner, admin).
        assert_eq!(
            Request::LaneClone {
                set: Some(true),
                skip: None
            }
            .required_scope(),
            Scope::Admin
        );
    }

    #[test]
    fn remote_actions() {
        use pons_core::permissions::Action;
        assert_eq!(Request::Lanes.action(), Action::Read);
        assert_eq!(
            Request::LaneDescribe {
                lane: "a".into(),
                intent: "x".into()
            }
            .action(),
            Action::Write
        );
        assert_eq!(
            Request::Land {
                lane: "a".into(),
                allow_secrets: Vec::new(),
                drop_frozen_edits: false,
                set: None,
                waived_version: None
            }
            .action(),
            Action::Land
        );
        assert_eq!(Request::QueueAdd { lanes: vec![] }.action(), Action::Land);
        assert_eq!(
            Request::Unland {
                lane: "a".into(),
                change_id: "x".into()
            }
            .action(),
            Action::Land
        );
        assert_eq!(Request::Push.action(), Action::Publish);
        // Queued exits (#129).
        assert_eq!(Request::ExitStatus.action(), Action::Read);
        assert_eq!(Request::ExitQueue { from: None }.action(), Action::Land);
        assert_eq!(Request::ExitCancel.action(), Action::Land);
        assert_eq!(
            Request::Deploy {
                set: None,
                clear: false
            }
            .action(),
            Action::Read
        );
        assert_eq!(
            Request::Deploy {
                set: Some("make deploy".into()),
                clear: false
            }
            .action(),
            Action::Settings
        );
        assert_eq!(
            Request::PushLane { lane: "x".into() }.action(),
            Action::Publish
        );
        assert!(Request::ExitQueue { from: None }.is_chat());
        assert_eq!(
            Request::PublishStatus { fetch: true }.action(),
            Action::Publish
        );
        assert_eq!(
            Request::PublishStatus { fetch: false }.action(),
            Action::Read
        );
        assert_eq!(
            Request::Approve {
                version: None,
                lane: "a".into(),
                actor: "human:x".into()
            }
            .action(),
            Action::Approve
        );
        assert_eq!(Request::Init { lanes_dir: None }.action(), Action::Settings);
    }

    #[test]
    fn envelope_wire_format_is_stable() {
        let envelope = Envelope {
            id: 7,
            repo: "/r".into(),
            request: Request::LaneNew {
                name: "a".into(),
                intent: "do it".into(),
                actor: "agent:claude".into(),
                thread: None,
                scope: Vec::new(),
                exclusive: false,
                issue: None,
            },
        };
        let text = serde_json::to_string(&envelope).unwrap();
        assert_eq!(
            text,
            r#"{"id":7,"repo":"/r","method":"lane_new","params":{"name":"a","intent":"do it","actor":"agent:claude","thread":null}}"#
        );
        let back: Envelope = serde_json::from_str(&text).unwrap();
        assert_eq!(back.request, envelope.request);

        let ping: Envelope =
            serde_json::from_str(r#"{"id":1,"repo":"/","method":"ping"}"#).unwrap();
        assert_eq!(ping.request, Request::Ping);
    }
}
