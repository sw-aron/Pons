export interface Progress {
  id: string;
  kind: "chat_turn" | "lane_agent" | "agent_queue" | "project_reply";
  what: string;
  started_at: number;
  elapsed: number;
  last_activity_at: number;
  last_activity: string;
  state: "active" | "quiet" | "stalled";
  observed_at: number;
  show_after_secs: number;
  stalled_after_secs: number;
}

// API types. Copied from apps/desktop/src/api.ts, which mirrors pons-api's
// JSON. Keep the two in sync until the desktop app imports this package.

export interface Actor {
  kind: "human" | "agent";
  name: string;
  model: string | null;
}
export interface Provenance {
  actor: Actor;
  thread: string | null;
}
export interface Lane {
  name: string;
  path: string;
  change_id: string;
  intent: string;
  provenance: Provenance;
  status: "open" | "landed" | "abandoned";
  created_at: number;
}
export interface FileChange {
  path: string;
  kind: "added" | "modified" | "deleted" | "conflict";
}
export interface LaneView extends Lane {
  commit_id: string;
  files: FileChange[];
  has_conflict: boolean;
  on_trunk_tip: boolean;
}
export type CheckStatus = "pass" | "fail" | "error";
export interface CheckResult {
  lane: string;
  change_id: string;
  commit_id: string;
  name: string;
  kind: string;
  status: CheckStatus;
  summary: string;
  output: string;
  tester: string;
  duration_ms: number;
  created_at: number;
}
export interface Review extends LaneView {
  base_commit_id: string;
  /** The change's git tree; with `base_commit_id`, the version reviewed. */
  tree_id?: string;
  trunk_commit_id: string;
  stats: { path: string; added: number | null; deleted: number | null }[];
  diff: string;
  diff_truncated: boolean;
  checks: CheckResult[];
  configured_checks: string[];
  require_checks: boolean;
  ready: boolean;
  blockers: string[];
  /** Files under protected paths this change touches. */
  protected_files?: string[];
  /** The person's approval of this version, when protected files need one. */
  approval?: Approval | null;
  note?: HandoffNote | null;
  /** Other open lanes that change the same lines (#197). */
  overlaps?: LaneOverlap[];
}
/** Two open lanes that change the same lines (#197): whichever lands second conflicts. */
export interface LaneOverlap {
  /** The two lanes, in name order. */
  lanes: string[];
  /** Where; `lines` are 1-based inclusive ranges in trunk's version (empty when it isn't about lines). */
  files: { path: string; lines: { start: number; end: number }[] }[];
}
export interface TestOutcome {
  lane: string;
  commit_id: string;
  config_source: string;
  results: CheckResult[];
  passed: boolean;
}
export interface LandOutcome {
  lane: string;
  change_id: string;
  commit_id: string;
  trunk: string;
  next_change_id: string;
  pushed_to?: string | null;
  push_error?: string | null;
  /** PR mode: landed locally, waiting for `pons publish`. */
  publish_pending?: boolean;
  /** Add-only files (`[merge] union`) where both sides' lines were kept instead of conflicting (#197). */
  union_merged?: string[];
}
export interface RemoteStatus {
  authority: "git" | "local";
  remote: string | null;
  trunk: string;
  trunk_commit_id: string;
  remote_commit_id: string | null;
  ahead: number;
  behind: number;
  /** How landings reach the remote under git authority. */
  land_via?: "push" | "pr";
}
export interface TestedLanding {
  test: TestOutcome;
  land: LandOutcome | null;
}
export interface SyncOutcome {
  target: string;
  moved: boolean;
  has_conflict: boolean;
  trunk_commit_id: string;
  /** Add-only files (`[merge] union`) where both sides' lines were kept instead of conflicting (#197). */
  union_merged?: string[];
}
export interface Landing {
  change_id: string;
  lane: string;
  commit_id: string;
  intent: string;
  provenance: Provenance;
  landed_at: number;
}
export interface RepoEntry {
  path: string;
  name: string;
  added_at: number;
}
export interface AgentRun {
  progress?: Progress[];
  repo: string;
  lane: string;
  lane_path: string;
  agent: string;
  model: string | null;
  task: string;
  pid: number;
  log: string;
  started_at: number;
  running: boolean;
  exit_code: number | null;
}
export interface AgentLog extends AgentRun {
  /** Older hosts may only return combined output. */
  activity?: string;
  activity_truncated?: boolean;
  stderr?: string;
  answer?: string | null;
  output: string;
  truncated: boolean;
}

/** Agents the phone can start. */
export type AgentName = "claude" | "codex";

/** A change set: lanes across repos reviewed and landed together (`pons set`). */
export interface SetMember {
  repo: string;
  repo_name: string;
  lane: string;
  change_id?: string;
  commit_id?: string;
  pr_url?: string;
}
export interface ChangeSet {
  id: string;
  name: string;
  intent: string;
  status: "open" | "landed";
  created_at: number;
  landed_at?: number;
  members: SetMember[];
}
export interface SetMemberStatus {
  repo: string;
  repo_name: string;
  lane: string;
  /** How its landing reaches the remote. */
  mode: "local" | "push" | "pr" | null;
  path: string | null;
  files: string[];
  on_trunk_tip: boolean;
  has_conflict: boolean;
  configured_checks: string[];
  checks: string[];
  protected_files: string[];
  approved: boolean;
  out_of_scope: string[];
  secrets: string[];
  ready: boolean;
  blockers: string[];
  commit_id?: string;
  pr_url?: string;
}
export interface SetStatusView extends ChangeSet {
  ready: boolean;
  member_status: SetMemberStatus[];
}
export interface SetMemberLanding {
  repo: string;
  repo_name: string;
  lane: string;
  mode: "local" | "push" | "pr" | null;
  ready: boolean;
  blockers?: string[];
  test?: TestOutcome;
  land?: LandOutcome;
  rolled_back?: boolean;
  rollback_error?: string;
  pr_url?: string;
  publish_error?: string;
}
export interface SetLandOutcome {
  id: string;
  name: string;
  landed: boolean;
  failed?: string;
  /** Some landings couldn't be rolled back and are still on trunk. */
  partial?: boolean;
  members: SetMemberLanding[];
}

// ---------- handoff notes, approvals, queue, cost ----------
export interface HandoffNote {
  lane: string;
  text: string;
  /** `kind:name[@model]` */
  actor: string;
  change_id: string;
  updated_at: number;
}
/** A recorded approval of a lane's protected paths (`pons approve`). */
export interface Approval {
  lane: string;
  change_id: string;
  commit_id: string;
  tree_id: string;
  parent_id: string;
  actor: Actor;
  files: string[];
  created_at: number;
}
export interface QueueEntry {
  lane: string;
  position: number;
  status: "queued" | "failed";
  reason: string | null;
  added_at: number;
  updated_at: number;
}
export interface RunTotals {
  runs: number;
  fix_runs: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  total_tokens: number;
  cost_usd: number | null;
  runs_without_cost: number;
  duration_ms: number;
  agents: string[];
}
export interface RunUsage {
  input_tokens: number | null;
  output_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  cost_usd: number | null;
  num_turns: number | null;
}
export interface AgentRunRecord extends RunUsage {
  id: string;
  lane: string;
  change_id: string;
  agent: string;
  model: string | null;
  kind: string;
  task: string;
  started_at: number;
  ended_at: number | null;
  duration_ms: number | null;
  exit_code: number | null;
}
export interface CostGroup extends RunTotals {
  key: string;
}
export interface CostReport {
  lane: string | null;
  since_days: number | null;
  total: RunTotals;
  by_lane: CostGroup[];
  by_agent: CostGroup[];
  runs: AgentRunRecord[];
}

// ---------- issues ----------
export type IssueState = "open" | "closed";
export interface IssueComment {
  id: number;
  url: string | null;
  author: string;
  body: string;
  created_at: number;
}
export interface Issue {
  id: number;
  number: number | null;
  url: string | null;
  key: string;
  title: string;
  body: string;
  state: IssueState;
  labels: string[];
  milestone: string | null;
  assignee: string | null;
  author: string;
  created_at: number;
  updated_at: number;
  pending_sync: boolean;
  comments: IssueComment[];
}
export interface IssueEdit {
  title?: string | null;
  body?: string | null;
  add_labels?: string[];
  remove_labels?: string[];
  milestone?: string | null;
  assignee?: string | null;
  state?: IssueState | null;
}

// ---------- chats (main chat M8, lane agent chats #67, approvals #68) ----------
// Shapes from pons_api::chat (copied from apps/desktop/src/api.ts). Unknown
// entry kinds may appear; show them as notices.
/** How much the main chat and lane agents may do unasked (#144). */
export type ApprovalMode = "ask" | "auto" | "full";
export interface ChatQueued {
  id: number;
  text: string;
  from: string;
  source?: string;
  at: number;
  /** Written to the live process and not yet taken in (its batch id). */
  sent?: string | null;
  /** Sent mid-turn (L103): held, still editable and unsendable, until the
   * running turn's current step ends; then it's read at the turn's next step. */
  next_step?: boolean;
  attachments?: ChatAttachment[];
}
export type ApprovalStatus = "pending" | "allowed" | "denied" | "expired" | "cancelled";
/** A permission request from the chat or a lane agent, waiting for a person. */
export interface ChatApproval {
  id: number;
  /** "tool", "protected_paths", "secrets" or "question" (AskUserQuestion, #157). */
  category: string;
  tool: string;
  input: unknown;
  summary: string;
  /** "chat" or "agent". */
  requester: string;
  lane?: string | null;
  actor?: string | null;
  turn?: number | null;
  created_at: number;
  expires_at: number;
  status: ApprovalStatus;
  always?: boolean;
  answered_by?: string | null;
  answered_at?: number | null;
  message?: string | null;
  /** A question's answers: question text -> answer (#157). */
  answers?: Record<string, string> | null;
}
/** A background task the chat's live process started (#163), e.g. a dev
 * server. It stops when the process idles out (15 minutes) or closes. */
export interface ChatBackgroundTask {
  id: string;
  description: string;
  /** Claude Code's task type: `local_bash`, `local_agent`, ... */
  task_type: string;
  /** The shell command, when Pons saw the call that started it. */
  command?: string;
  /** Unix milliseconds. */
  started_at: number;
  /** The tool call that started it (L136 part 2b): matches the transcript's `tool_call`. */
  tool_use_id?: string;
  /** The owner asked to stop it and it hasn't ended yet. */
  stopping?: boolean;
}
/** What `chatTaskStop` stopped (L136 part 2b). */
export interface ChatTaskStopped {
  task: ChatBackgroundTask;
  /** A stop was already asked for; nothing new was done. */
  already: boolean;
}
/** The general chat's reserved id (L112): a main chat not tied to a repo
 * (its workspace is ~/.pons/general on the host). Pass it wherever the chat
 * calls take a repo. */
export const GENERAL_CHAT = "@general";

/** A general-chat watch (L112): repos and the owner's instructions. */
export interface GeneralWatch {
  id: number;
  repos: { name: string; path: string }[];
  instructions: string;
  by: string;
  /** Unix milliseconds. */
  created_at: number;
}

/** A question a chat left for the owner (L116); nothing waits for it. All
 * but `answer` is the agent's text: show it as plain text. */
export interface Decision {
  id: number;
  question: string;
  context?: string;
  options: { label: string; description?: string }[];
  /** The label of the option the chat recommends, and why. */
  recommended?: string;
  reason?: string;
  state: "open" | "answered" | "dismissed" | "withdrawn";
  /** What the person answered: an option's label or their own words. */
  answer?: string;
  /** Unix milliseconds. */
  created_at: number;
  closed_at?: number;
  /** The chat's `decisions_rev` when this one last changed: an answer's or
   * dismissal's reply says which reads already include it (decision-sync). */
  rev?: number;
  /** Who answered, dismissed or withdrew it, and from which client (L138). */
  closed_by?: string;
  /** Answered in the general chat (decision-sync): the person's message there. */
  answered_in?: { chat: string; message: number; from: string };
  closed_via?: {
    client: "desktop" | "phone" | "cli" | "mcp" | "remote" | "peer" | "local";
    /** ponsd worked `client` out itself (a remote token), not the client's word. */
    checked?: boolean;
    said?: string;
    device?: string;
    token?: string;
    pid?: number;
    program?: string;
  };
}

/** An agent's request for a secret (L120) and, once saved, the secret's record. Never a value.
 * `name` and `reason` are the agent's words: show them as plain text. */
export interface SecretRequest {
  /** Counts up across the host's chats. */
  id: number;
  /** The environment variable the command uses. */
  name: string;
  reason: string;
  /** The chat's repo (or General's workspace). */
  repo: string;
  /** The lane whose agent asked; absent: the main chat or General. */
  lane?: string | null;
  /** Who may use it: suggested while open, chosen once saved. */
  scope: "chat" | "lane" | "project";
  status: "open" | "saved" | "declined" | "expired" | "gone";
  asked_by: string;
  /** Unix milliseconds. */
  created_at: number;
  /** Open: when the request expires. Saved: when the secret does (absent: until deleted). */
  expires_at?: number | null;
  closed_at?: number | null;
  closed_by?: string | null;
  lasts?: "once" | "hour" | "day" | "until_deleted" | null;
  uses?: number;
  last_used_at?: number | null;
  /** Gone: used, expired, deleted, replaced, lane closed, missing. */
  gone_reason?: string | null;
  gone_at?: number | null;
  /** Why deleting it from the keychain failed (tried again). Never the value. */
  error?: string | null;
}

/** `chatSecretFill` / `chatSecretDecline` / `chatSecretDelete`: the record as it is now. */
export interface SecretAnswered {
  request: SecretRequest;
  /** The message that told the agent, if one was queued. */
  told?: number | null;
}

/** What the owner fills into a card (L120). The value goes once, to the host's keychain: never keep it. */
export interface SecretFillInput {
  id: number;
  value: string;
  scope?: "chat" | "lane" | "project";
  lasts?: "once" | "hour" | "day" | "until_deleted";
}

export interface ChatStatus {
  /** Settled earlier history, without outstanding owner controls. */
  history_only?: boolean;
  /** Replaceable in-progress prose, never part of history. */
  prose_preview?: { turn: number; text: string };
  progress?: Progress[];
  backend?: "claude" | "codex";
  cost_unknown_turns?: number;
  session_cost_unknown_turns?: number;
  /** The repo root, or the general chat's workspace on the host. */
  repo: string;
  /** Secrets the chat (or the lane's agent) asked for (L120): open, saved and the latest closed. */
  secret_requests?: SecretRequest[];
  /** The general chat (L112), not a repo's. */
  general?: boolean;
  /** The general chat's watches (L112): projects whose events it gets. */
  watches?: GeneralWatch[];
  /** Decisions waiting for the owner (L116), oldest first. */
  decisions?: Decision[];
  /** Goes up with every change to the chat's decisions (decision-sync): show
   * decisions only from a status at least as new as the one shown. Absent from
   * hosts older than it. */
  decisions_rev?: number;
  running: boolean;
  turn: number | null;
  turn_started_at: number | null;
  queued: number;
  queue: ChatQueued[];
  session_id: string | null;
  model: string | null;
  effort?: string | null;
  turns: number;
  cost_usd: number;
  total_tokens: number;
  last_seq: number;
  context_tokens?: number | null;
  context_limit?: number | null;
  live?: boolean;
  /** The live process's running background tasks (#163). */
  background_tasks?: ChatBackgroundTask[];
  /** What the running turn runs in the foreground (L136 part 2b), each with its call's `tool_use_id`. */
  foreground_tasks?: ChatBackgroundTask[];
  /** The host's time when it answered (with approvals and running tasks). */
  host_now?: number;
  approvals?: ChatApproval[];
  /** Session number (#69). */
  session?: number;
  session_turns?: number;
  session_cost_usd?: number;
  /** Whether the agent has run in this session; false for one only opened (#128). */
  agent_started?: boolean;
  /** The approval mode turns and lane agents run in (#144). */
  approval_mode?: ApprovalMode;
  /** The chat's own choice (null: it follows the default in the agent settings). */
  approval_mode_chosen?: ApprovalMode | null;
  /** The project's queued exit (#129), active or the last one until dismissed. */
  exit?: ExitState | null;
  /** `!` commands still running in this chat (#147). */
  shells?: ShellCommand[];
}

/** A queued exit (#129): when running agents are done, the project finishes
 * (lands, docs, push, deploy) or pauses (handoff notes, lanes saved to
 * `pons/wip/<lane>`). Driven by ponsd. */
export type ExitPhase = "queued" | "waiting" | "finishing" | "pausing" | "done" | "failed" | "cancelled";
export interface ExitLane {
  lane: string;
  intent: string;
  issue?: string | null;
  files: number;
  state: "ready" | "blocked" | "landed" | "saved" | "kept";
  detail?: string | null;
}
export interface ExitState {
  repo: string;
  phase: ExitPhase;
  outcome?: "finish" | "pause" | null;
  stage?: "land" | "wrap_up" | "publish" | null;
  queued_by: string;
  /** Unix milliseconds. */
  queued_at: number;
  updated_at: number;
  started_at?: number | null;
  finished_at?: number | null;
  waiting_for?: string[];
  reasons?: string[];
  lanes?: ExitLane[];
  message?: number | null;
  report?: string | null;
  push?: string | null;
  deploy?: string | null;
  summary?: string | null;
  error?: string | null;
}
/** A shell command a person ran in a chat (`!`, Run here; #147). It runs on the host. */
export interface ShellCommand {
  /** The seq of its `shell` entry. */
  id: number;
  command: string;
  cwd: string;
  repo: string;
  lane?: string | null;
  by: string;
  pid: number;
  started_at: number;
  running: boolean;
  exit_code?: number | null;
  stopped?: boolean;
  ended_at?: number | null;
  bytes?: number;
  note?: string | null;
}
/** `chat_run_output`: a command and its output (the tail, or from an offset). */
export interface ShellOutput {
  command: ShellCommand;
  output: string;
  offset: number;
  next_offset: number;
  truncated: boolean;
}
/** A file sent with a chat message, as the host stored it (#104). */
export interface ChatAttachment {
  name: string;
  mime: string;
  /** Where the host stored it (a path on that machine). */
  path: string;
  size: number;
}
/**
 * A stored chat attachment read back from the host (#199, `chatAttachment`):
 * an image's thumbnail, or the stored file (`full`).
 */
export interface ChatAttachmentData {
  /** The message's id (its `user` entry's `seq`). */
  message: number;
  /** The attachment's place in the message, from 0. */
  index: number;
  name: string;
  /** The type of `data`: `image/jpeg` (or `image/png`) for a resized thumbnail. */
  mime: string;
  /** The stored file's type, as the message was sent. */
  stored_mime: string;
  /** The stored file's size in bytes. */
  size: number;
  /** `data` is the stored file itself, not a resized thumbnail. */
  full: boolean;
  width?: number;
  height?: number;
  /** The bytes, base64. */
  data: string;
}
/**
 * A file to send with a chat message. From a phone it carries its bytes
 * (base64 `data`); the host refuses paths from other devices (#156).
 */
export interface AttachmentInput {
  name: string;
  mime?: string;
  data: string;
}
interface ChatEntryBase {
  seq: number;
  /** Unix milliseconds. */
  ts: number;
  turn?: number;
  line?: number;
}
export type ChatEntry = ChatEntryBase &
  (
    | { kind: "user"; text: string; from: string; attachments?: ChatAttachment[] }
    | { kind: "event"; text: string; source: string }
    | { kind: "turn_start"; messages: number[]; session_id: string; resumed: boolean; model?: string | null }
    | { kind: "assistant"; text: string }
    | { kind: "tool_call"; id: string; name: string; input: unknown }
    | { kind: "tool_result"; id: string; name?: string | null; is_error: boolean; text: string; truncated: boolean }
    | { kind: "stderr"; text: string }
    | {
        kind: "turn_end";
        exit_code: number | null;
        stopped: boolean;
        error?: string | null;
        duration_ms: number;
        usage: RunUsage;
        model?: string | null;
        result?: string | null;
      }
    | { kind: "notice"; text: string }
    | { kind: "turn_input"; messages: number[] }
    /** A queued message was taken back (#183): hide its `user` entry. */
    | { kind: "message_unsent"; id: number; by?: string | null }
    | {
        kind: "approval_request";
        id: number;
        category: string;
        tool: string;
        input: unknown;
        summary: string;
        requester: string;
        lane?: string | null;
      }
    | {
        kind: "approval_answer";
        id: number;
        status: ApprovalStatus;
        always?: boolean;
        by?: string | null;
        message?: string | null;
        /** A question's answers: question text -> answer (#157). */
        answers?: Record<string, string> | null;
      }
    | { kind: "shell"; id: number; command: string; cwd: string; by: string; lane?: string | null }
    | { kind: "shell_output"; id: number; text: string; capped?: boolean }
    | {
        kind: "shell_end";
        id: number;
        exit_code: number | null;
        stopped: boolean;
        duration_ms: number;
        bytes: number;
        tail?: string | null;
        note?: string | null;
      }
    /** An agent asks the owner for a secret (L120): a card; its state is in `status.secret_requests`. */
    | { kind: "secret_request"; id: number; name: string; reason: string; scope: "chat" | "lane" | "project"; asked_by: string }
  );
/** A durable conversation. Only legacy_route names a repo-based chat endpoint. */
export interface ChatThread {
  thread_id: string;
  /** Informational only. Never use the origin to authorize or route a message. */
  origin?: "discord";
  title: string;
  repo: string | null;
  created_ms: number;
  archived: boolean;
  legacy_route?: string | null;
  running?: boolean;
  blocked?: boolean;
  last_seq?: number;
}

export interface ThreadApproval extends ChatApproval {
  readonly thread_id: string;
  readonly receipt: string;
  readonly can_allow: boolean;
}

export interface ThreadWaiting {
  thread_id: string;
  host_now: number;
  approvals: ThreadApproval[];
  truncated: boolean;
}

export interface ThreadWorker {
  readonly thread_id: string;
  readonly worker_id: string;
  readonly lane: string;
  readonly running: boolean;
  readonly exit_code: number | null;
}

export interface ThreadCheckpoint {
  held: boolean;
  at: number;
  lines: string[];
}

export interface ChatThreads {
  /** Display-only checkpoint for this independent conversation. */
  checkpoint(id: string): Promise<ThreadCheckpoint>;
  workers(thread_id: string): Promise<ThreadWorker[]>;
  projectWorkers(repo: string): Promise<ThreadWorker[]>;
  stopWorker(worker: ThreadWorker): Promise<void>;
  waiting(id: string): Promise<ThreadWaiting>;
  /** Read tool details on demand and recheck the original receipt. */
  review(card: ThreadApproval): Promise<unknown>;
  answer(card: ThreadApproval, allow: boolean, answers?: Record<string, string>): Promise<void>;
  list(): Promise<ChatThread[]>;
  create(requestId: string, options?: { message?: string; repo?: string }): Promise<ChatThread>;
  open(id: string, since?: number): Promise<{ thread: ChatThread; log: ChatLog }>;
  send(id: string, requestId: string, message: string): Promise<{ message_id: number }>;
  stop(id: string): Promise<ChatStatus>;
  rename(id: string, title: string): Promise<ChatThread>;
  connect(id: string, repo: string): Promise<ChatThread>;
  archive(id: string): Promise<ChatThread>;
  restore(id: string): Promise<ChatThread>;
}

export interface ChatLog {
  entries: ChatEntry[];
  status: ChatStatus;
}
/** `chat_open` (#128): the current session, created if there was none. */
export interface ChatOpened extends ChatLog {
  created: boolean;
}
/** `chatUnsend` (#183): the message taken back, e.g. to edit and send again. */
export interface ChatUnsent {
  id: number;
  message: ChatQueued;
  status: ChatStatus;
}
export interface ChatSent {
  id: number;
  queued: boolean;
  status: ChatStatus;
}
/** A clarification carries no answer fields, even for hosts that predate it. */
export type DecisionChoice =
  | { option: string; expected_rev?: number }
  | { text: string; expected_rev?: number }
  | { clarify: string; request_id: string; expected_rev: number };

/** A closed decision and sent message, or an open card and first clarification notice. */
export interface DecisionSent extends ChatSent {
  decision: Decision;
}
/** An ended main-chat session (#69). */
export interface ChatSession {
  backend?: "claude" | "codex";
  cost_unknown_turns?: number;
  id: number;
  /** The backend's native session id. */
  session_id: string | null;
  started_at: number;
  ended_at: number | null;
  ended_by: string | null;
  turns: number;
  cost_usd: number;
  lanes: string[];
  summary?: string | null;
  /** The session still going. */
  current?: boolean;
}
export interface ChatSessionView {
  session: ChatSession;
  entries: ChatEntry[];
}
export interface ChatEnded {
  id: number | null;
  archived: ChatSession | null;
  status: ChatStatus;
}
export interface AgentChatStatus extends ChatStatus {
  lane: string;
  agent: string;
  run_id: string | null;
  archived: boolean;
  archived_reason: string | null;
  archived_at: number | null;
  can_send: boolean;
}
export interface AgentChatLog {
  entries: ChatEntry[];
  status: AgentChatStatus;
}
export interface AgentSent {
  id: number;
  queued: boolean;
  run: AgentRun | null;
  status: AgentChatStatus;
}

// ---------- remote: who am I, notifications, pushes ----------
export type NotifyKind =
  | "agent_finished"
  | "checks_failed"
  | "lane_ready"
  | "approval_needed"
  | "landed"
  | "queue_failed"
  | "task_status"
  | "chat_reply"
  | "chat_approval"
  | "trunk_red"
  | "lanes_overlap"
  | "disk_space";
export interface NotifyKindSetting {
  kind: NotifyKind;
  enabled: boolean;
  description: string;
}
// ---------- devices (#134) ----------
/** What a machine reported about itself; its automatic labels come from this. */
export interface DeviceInfo {
  hostname: string;
  os: string;
  arch: string;
  cpus: number;
  memory_bytes: number;
  tools: string[];
  version: string;
}
/** One check run on a machine. */
export interface DeviceRun {
  id: string;
  device: string;
  repo: string;
  lane: string;
  commit_id: string;
  state: "running" | "pass" | "fail" | "error";
  summary: string;
  started_at: number;
  finished_at?: number;
}
/** One of the owner's machines: paired over Tailscale (`ponsd`) or reached with `ssh`. */
export interface DeviceView {
  name: string;
  connection: "ponsd" | "ssh";
  url: string;
  ssh?: string;
  labels: string[];
  owner_labels: string[];
  info: DeviceInfo;
  added_at: number;
  online: boolean;
  last_seen?: number;
  error?: string;
  last_run?: DeviceRun;
}
/** The `devices` op: machines, routing rules by repo root, recent runs. Read only. */
export interface DeviceList {
  devices: DeviceView[];
  routes: Record<string, { checks?: string[] }>;
  joined: { host: string; url: string; token_id: string; joined_at: number }[];
  runs: DeviceRun[];
}

/** The host's Pons GitHub App (#135), as the `github_app_status` op shows
 * it. Read-only on the phone; never carries a secret. */
export interface GithubAppStatus {
  configured: boolean;
  app?: {
    id: number;
    slug: string;
    name: string;
    owner_login: string;
    owner_type: string;
    webhook_url?: string | null;
  } | null;
  secrets: { private_key: boolean; webhook_secret: boolean; client_secret: boolean };
  install_url?: string | null;
  trusted_sender: boolean;
  events: string;
  activity: {
    last_check_post?: { at: number; ok: boolean; detail: string } | null;
    last_webhook?: { at: number; ok: boolean; detail: string } | null;
    last_poll?: { at: number; ok: boolean; detail: string } | null;
  };
}
/** `GET /v1/whoami`. */
export interface WhoAmI {
  id: string;
  name: string;
  scope: "read" | "write" | "admin";
  principal: unknown;
  role: "viewer" | "contributor" | "maintainer" | "owner";
  effective: "viewer" | "contributor" | "maintainer" | "owner";
}
/** `{"type":"notification",...}` on `/v1/events`. */
export interface NotificationEvent {
  type: "notification";
  kind: NotifyKind;
  repo: string;
  repo_name: string;
  lane: string | null;
  title: string;
  body: string;
  ts: number;
}
/** Every `/v1/events` event; unknown types are passed through. */
export type PonsEvent =
  | NotificationEvent
  | { type: "request"; repo: string; method: string; ok: boolean; ts: number }
  | { type: "snapshot"; repo: string; lane: string | null; ts: number }
  | { type: "chat"; event: "entry"; repo: string; entry: ChatEntry; ts: number }
  | { type: "chat"; event: "status"; repo: string; status: ChatStatus; ts: number }
  | { type: "chat"; event: "approval_request" | "approval_answer"; repo: string; approval: ChatApproval; ts: number }
  | { type: "device"; device: string; online: boolean; ts: number }
  | { type: "check"; repo: string; run: CheckRun; ts: number }
  | { type: string; [key: string]: unknown };
/** Check results as recorded, with the machine they ran on (`null`: the host itself). */
export interface CheckRun {
  repo: string;
  lane: string;
  change_id: string;
  commit_id: string;
  tree_id: string;
  parent_id: string;
  device: string | null;
  passed: boolean;
  results: CheckResult[];
}
/** A paired device (#146): a device token on the host, never its secret. */
export interface PairedDevice {
  id: string;
  name: string;
  /** phone: the Pons phone app; machine: a host that runs checks there (Devices #134); other: anything else. */
  kind: "phone" | "machine" | "other";
  scope: "read" | "write" | "admin";
  /** Unix seconds. */
  created_at: number;
  purpose?: string;
  /** Unix seconds of the last request, to within a minute. */
  last_seen_at: number | null;
  last_seen_addr: string | null;
  /** Phones this token registered for pushes. */
  pushes: number;
  push_platforms: string[];
  /** This is the device asking. */
  this_device?: boolean;
}
/** `devices`: every device for the owner, else only the caller's own row. */
export interface PairedDeviceList {
  devices: PairedDevice[];
  /** Whether the caller may rename, change access of and remove other devices (owner, admin token). */
  can_manage: boolean;
}
export interface RemovedDevice {
  id: string;
  name: string;
  kind: PairedDevice["kind"];
  pushes_removed: number;
}
/** A phone registered for pushes (`push_register`); the Expo token is masked. */
export interface PushDevice {
  id: string;
  platform: string | null;
  token_id: string;
  token_name: string;
  created_at: number;
  expo_token: string;
}

/** `storage` (lane storage, stage 3): a set of files' room on disk. `bytes`
 * counts blocks shared with copy-on-write clones in full (an upper bound);
 * `own` is what only these files hold, where the file system says (APFS). */
export interface StorageSize {
  bytes: number;
  own?: number;
  entries: number;
  /** Bytes (in `bytes`, never in `own`) of hard-linked files with a name outside this set. */
  shared?: number;
}

/** What the phone reads of `pons storage` (the desktop shows the rest). */
export interface StorageSummary {
  /** Absent until the host has measured once. */
  measured_at?: number;
  measuring: boolean;
  lanes: { lane: string; status: "open" | "landed"; busy?: string }[];
  /** Every measured lane together. */
  total: StorageSize;
  /** What cleaning every finished lane's build output would free. */
  reclaimable: StorageSize;
  trash?: StorageSize;
  /** This project's removed lanes' private notes. */
  archive?: StorageSize;
}

/** Agent inventory used by the repo chat's model picker. */
export interface ChatAgentOptions {
  settings: {
    orchestrator: { subscription: string; model?: string | null; effort?: string | null };
    subscriptions: Record<string, { enabled: boolean; roles: string[]; models: string[]; default_model?: string | null }>;
  };
  status: { name: string; installed: boolean; detected_models: string[] }[];
  efforts: string[];
}
export interface ChatChoice { subscription?: string; model?: string; effort?: string }
