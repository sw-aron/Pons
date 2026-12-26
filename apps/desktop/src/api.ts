import { describeEvidence, type ThreadEvidence } from "../../../packages/pons-client/src/threadEvidence.ts";
import { answerThread } from "./threadAnswers";
import type { DecisionResponse } from "./decisionFollowUp";
import type { Conversation, ThreadAction } from "./threadRules";
import type { Progress } from "./progressRules";
// Typed access to the Pons backend. Every call goes through pons-api, the
// same layer the CLI and MCP server use. Outside Tauri (plain `npm run dev`
// in a browser) a small in-memory sample repo answers instead, so the UI can
// be worked on without the app shell.

import type { AgentSetup } from "./generalSetupRules";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { GENERAL, machineRepo, parseRepo, routeCommand } from "./machineRoute";
import { heardTime, replyTime, ticks } from "./hostClock";
import { machineWaiting } from "./waitingRules";
import { mock } from "./mock";
import { waiverArgs, type LaneVersion } from "./laneApprovals";
import { removeFinishedError } from "./storageRules";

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
export interface LaneScope {
  globs: string[];
  exclusive: boolean;
}
export interface HandoffNote {
  lane: string;
  text: string;
  /** `kind:name[@model]` */
  actor: string;
  change_id: string;
  updated_at: number;
}
export type IssueState = "open" | "closed";
export interface IssueRef {
  id: number;
  key: string;
  number: number | null;
  title: string;
  url: string | null;
  state: IssueState;
  labels: string[];
}
export interface LaneView extends Lane {
  commit_id: string;
  files: FileChange[];
  has_conflict: boolean;
  on_trunk_tip: boolean;
  scope?: LaneScope | null;
  note?: HandoffNote | null;
  issue?: IssueRef | null;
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
  out_of_scope?: string[];
  protected_files?: string[];
  approval?: Approval | null;
  secrets?: SecretFinding[];
  runs?: RunTotals | null;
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
export interface SecretFinding {
  path: string;
  line: number;
  kind: string;
  /** First few characters and the length; never the secret. */
  redacted: string;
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
  /** The lane name, or `agent@model`. */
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
export interface Checkpoint {
  commit_id: string;
  time: number;
  operation: string;
  files: FileChange[];
  summary: string;
  current: boolean;
}
export interface CheckpointList {
  lane: string;
  change_id: string;
  checkpoints: Checkpoint[];
}
export interface UndoOutcome {
  lane: string;
  change_id: string;
  restored: string;
  previous_commit_id: string;
  commit_id: string;
  files: FileChange[];
  has_conflict: boolean;
}
export interface QueueEntry {
  lane: string;
  position: number;
  status: "queued" | "failed";
  reason: string | null;
  added_at: number;
  updated_at: number;
}
export interface QueueLaneResult {
  lane: string;
  landed: boolean;
  commit_id: string | null;
  reason: string | null;
  test: TestOutcome | null;
}
export interface QueueRun {
  results: QueueLaneResult[];
  queue: QueueEntry[];
}
export type PublishState = "unpublished" | "checks_pending" | "checks_failed" | "blocked" | "merged";
export interface PrRecord {
  number: number;
  url: string;
  branch: string;
  head_commit: string;
  state: PublishState;
  detail?: string | null;
  merged_commit?: string | null;
  updated_at: number;
}
export interface UnpublishedLanding {
  change_id: string;
  lane: string;
  commit_id: string;
  intent: string;
  message: string;
  state: PublishState;
  pr: PrRecord | null;
  issue?: number | null;
}
export interface PublishStatus {
  land_via: LandVia;
  authority: "git" | "local";
  remote: string | null;
  trunk: string;
  root: string;
  landings: UnpublishedLanding[];
  fetch_error: string | null;
}
export interface PublishAction {
  change_id: string;
  action: "opened_pr" | "pushed_branch" | "checks_pending" | "checks_failed" | "blocked" | "merged";
  pr_url: string | null;
  detail: string | null;
}
export interface PublishOutcome {
  actions: PublishAction[];
  merged: number;
  done: boolean;
  waiting: boolean;
  timed_out: boolean;
  failed: string | null;
  status: PublishStatus;
}
export type LandVia = "push" | "pr";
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
export interface IssueSyncOutcome {
  github_repo: string;
  pulled_new: number;
  pulled_updated: number;
  created: { id: number; number: number; url: string }[];
  pushed_updated: number;
  pushed_comments: number;
  errors: string[];
  cursor: string | null;
}
export interface StaleRun {
  repo: string;
  lane: string;
  agent: string;
  pid: number;
  version: number;
}
/** A secret's metadata. The value never leaves the keychain. */
export interface SecretInfo {
  name: string;
  description?: string | null;
  global: boolean;
  repos?: string[];
  created_at: number;
  rotated_at?: number | null;
  version: number;
  grants?: string[];
  in_scope: boolean | null;
  stale_runs: StaleRun[];
}
/** An MCP connection (L127): a remote MCP server for the chats and agents of the repos the owner grants. Never a
 * token: `ponsd` alone reads those, from the keychain. */
export interface McpConnection {
  name: string;
  url: string;
  transport: string;
  /** `oauth`, or `secret:<NAME>` (a bearer token kept as that Pons secret). */
  auth: string;
  /** Every repo's chats and agents may use it. */
  global: boolean;
  /** Repo roots whose chats and agents may use it (when not global). */
  repos?: string[];
  created_at: number;
  /** An OAuth connection's sign-in, once there's been one. */
  oauth?: { issuer: string; signed_in_at: number; expires_at?: number | null; refreshable: boolean; expired: boolean } | null;
  /** Whether the repo the list was made for may use it (null without one). */
  in_scope: boolean | null;
  status: "ready" | "missing_secret" | "signed_out" | "expired";
  status_text: string;
}
/** Where a sign-in `ponsd` started stands. */
export interface McpSignIn {
  name: string;
  sign_in: "pending" | "connected" | "failed" | "none";
  /** While pending: the address to open in the browser. */
  url?: string;
  /** While pending: when it stops waiting (Unix seconds). */
  expires_at?: number;
  /** When failed: why (fixed text). */
  error?: string;
}
/** What asking a connection's server found, through `ponsd`. */
export interface McpCheck {
  check: "ok" | "unreachable" | "refused" | "not_ready" | "error";
  tools?: number;
  error?: string;
  checked_at: number;
}
/** What removing a connection did to its sign-in. */
export interface McpRemoved {
  removed: boolean;
  tokens?: "revoked" | "deleted" | "none";
  note?: string;
}
export interface TestOutcome {
  lane: string;
  commit_id: string;
  config_source: string;
  results: CheckResult[];
  passed: boolean;
  /** Whether every check ran in a sandbox (Settings › Agents). */
  sandboxed?: boolean;
}
export interface LandOutcome {
  lane: string;
  change_id: string;
  commit_id: string;
  trunk: string;
  next_change_id: string;
  pushed_to?: string | null;
  push_error?: string | null;
  publish_pending?: boolean;
  issue?: IssueRef | null;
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
  land_via?: LandVia;
}
export interface FetchOutcome extends RemoteStatus {
  fast_forwarded: boolean;
  rebased: number;
  diverged: boolean;
  conflict: string | null;
}
export interface TestedLanding {
  sync?: SyncOutcome;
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
  /** PR mode only: whether the remote has it, and its pull request. */
  published?: boolean | null;
  publish_state?: PublishState | null;
  pr_url?: string | null;
  pr_number?: number | null;
  publish_detail?: string | null;
  runs?: RunTotals | null;
}
export interface WhyHunk {
  start_line: number;
  end_line: number;
  commit_id: string;
  source: "landed" | "unlanded" | "git";
  change_id: string | null;
  lane: string | null;
  intent: string;
  actor: string | null;
  thread: string | null;
  checks: string[];
  author: string;
  author_time: number;
  lines: string[];
}
export interface WhyOutcome {
  path: string;
  revision: string;
  commit_id: string;
  hunks: WhyHunk[];
}
export interface FileList {
  revision: string;
  commit_id: string;
  files: string[];
}
/** What `pons init` (and clone, create) returns. */
export interface InitInfo {
  root: string;
  trunk: string;
  lanes_dir: string;
  cloned_from?: string;
}
/** The folder name `git clone` picks for a URL (`git@host:me/app.git` → `app`). Matches pons_api::clone_dir_name. */
export function cloneDirName(url: string): string | null {
  let t = url.trim().replace(/[/\\]+$/, "");
  if (t.endsWith(".git")) t = t.slice(0, -4);
  t = t.replace(/[/\\]+$/, "");
  const name = t.split(/[/\\:]/).pop()?.trim() ?? "";
  return name && name !== "." && name !== ".." ? name : null;
}
export function joinPath(dir: string, name: string): string {
  return `${dir.replace(/\/+$/, "")}/${name}`;
}

export interface RepoEntry {
  path: string;
  name: string;
  added_at: number;
  /** The git remote trunk syncs with; absent when the repo is local only. */
  remote?: string;
  remote_url?: string;
  /** The git account the repo pushes as (`pons account use`), if any. */
  account?: string;
  account_login?: string;
}
/** One of the owner's computers running Pons (L117). */
export interface Machine {
  /** Its Tailscale stable node ID. */
  id: string;
  name: string;
  /** This computer. */
  this: boolean;
  online: boolean;
  state: "connected" | "connecting" | "offline" | "refused" | "excluded";
  /** Why it isn't connected. */
  error: string | null;
  version: string | null;
  os: string | null;
  last_seen: number | null;
  /** Removed in Paired devices here: it and this computer can't use each other until it's allowed again. */
  removed?: boolean;
  /** The one General chat lives on it (L117). */
  general_home?: boolean;
  /** Its Pons knows about the one General chat. */
  one_general?: boolean;
  /** Its projects, with their paths there; the last known ones while it's offline. */
  repos: RepoEntry[];
}
/** A git account (#97). Never carries the token. */
export interface GitAccount {
  id: string;
  label?: string | null;
  name: string;
  email: string;
  login?: string | null;
  host: string;
  ssh_key?: string | null;
  has_token: boolean;
  created_at: number;
}
export interface GitAccountView extends GitAccount {
  default: boolean;
}
export interface GitAccountList {
  accounts: GitAccountView[];
  default: string | null;
  /** Whether a GitHub OAuth client id is configured for device sign-in. */
  device_flow: boolean;
}
export interface RepoAccount {
  assigned: string | null;
  account: GitAccount | null;
  source: "repo" | "default" | "system";
  /** Who the repo's commits are authored as right now, and where from
   * (#179). Missing from older daemons. */
  identity?: CommitIdentity;
}
export interface CommitIdentity {
  name: string;
  email: string;
  source: "account" | "repo-config" | "global-config" | "system-config" | "command" | "fallback";
  /** The account id, or the git config file the email came from. */
  origin?: string;
}
export interface LoginStart {
  login_id: string;
  user_code: string;
  verification_uri: string;
  expires_in: number;
  interval: number;
}
export interface LoginPoll {
  status: "pending" | "done" | "expired" | "denied";
  account?: GitAccount | null;
  interval: number;
}
/** The Pons GitHub App (#135). Never carries a secret or token. */
export interface GithubApp {
  id: number;
  slug: string;
  name: string;
  host: string;
  owner_login: string;
  owner_id: number;
  owner_type: "User" | "Organization" | string;
  html_url: string;
  client_id: string;
  webhook_url?: string | null;
  trusted?: { id: number; login: string }[];
  poll_secs?: number | null;
  created_at: number;
}
export interface GithubAppActivityEntry {
  at: number;
  ok: boolean;
  detail: string;
}
export interface GithubAppStatus {
  configured: boolean;
  app?: GithubApp | null;
  /** Which secrets are in the keychain (booleans only). */
  secrets: { private_key: boolean; webhook_secret: boolean; client_secret: boolean };
  install_url?: string | null;
  settings_url?: string | null;
  /** Whether anyone's events may re-run checks (false: an org app with an empty allowlist). */
  trusted_sender: boolean;
  events: "webhook" | "poll" | string;
  activity: {
    last_check_post?: GithubAppActivityEntry | null;
    last_webhook?: GithubAppActivityEntry | null;
    last_poll?: GithubAppActivityEntry | null;
  };
}
export interface GithubAppInstallation {
  id: number;
  account: string;
  account_type: string;
  repository_selection: "all" | "selected" | string;
  html_url: string;
  suspended: boolean;
  repos: string[];
}
export interface GithubAppInstallations {
  installations: GithubAppInstallation[];
  repos: { name: string; path: string; github_repo?: string | null; installation?: number | null }[];
}
export interface GithubAppSetupStart {
  setup_id: string;
  url: string;
  expires_in: number;
}
export interface GithubAppSetupPoll {
  status: "pending" | "done" | "failed" | "expired";
  app?: GithubApp | null;
  error?: string | null;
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
  id?: string;
  kind?: string;
  change_id?: string | null;
  ended_at?: number | null;
  duration_ms?: number | null;
  usage?: RunUsage | null;
  recorded?: boolean;
  scope?: string[];
  secrets?: { name: string; version: number }[];
  /** The Claude Code session it started or resumed (#67). */
  session_id?: string | null;
  /** Effort level it started with (#90). */
  effort?: string | null;
  /** Its role: orchestrator, coordinator or worker (#90), or its step's role
   * in the lane's agent queue (#80): coder, tester, reviewer, any word. */
  role?: string | null;
  /** How Pons picked the subscription, when it did. */
  picked?: string | null;
  warnings?: string[];
  tier?: string | null;
  continue_on_failure?: boolean;
  /** The queued agent it started from (`q<n>`). */
  queue_id?: string | null;
  /** Whether it runs in the sandbox (Settings › Agents). */
  sandboxed?: boolean;
  /** Started outside the sandbox while agents run in one: the owner chose it for this run. */
  without_sandbox?: boolean;
}

// Tasks (#79): a per-repo tree of goals; `pons task tree --json`. Every node
// is a task labelled by its goal. Statuses are derived on every read.
export type TaskKind = "root" | "coordinator" | "worker";
export type TaskStatus = "planning" | "running" | "ready" | "done" | "failed" | "landed";
export interface TaskAttempt {
  n: number;
  lane: string;
  run_id?: string | null;
  started_at: number;
  previous_failure?: string | null;
}
export interface TaskStepRun {
  role: string;
  lane: string;
  run_id: string;
  started_at: number;
}
export interface TaskView {
  id: string;
  goal: string;
  parent?: string | null;
  layer: number;
  kind: TaskKind;
  lane?: string | null;
  steps?: string[];
  step_runs?: TaskStepRun[];
  combined_lane?: string | null;
  attempts?: TaskAttempt[];
  max_attempts: number;
  status: TaskStatus;
  /** Running: coder, tester, reviewer or "subtasks"; ready: the next step. */
  step?: string | null;
  reason?: string | null;
  landed_at?: number | null;
  created_at: number;
  updated_at: number;
  attempt: number;
  can_retry: boolean;
  next_step?: string | null;
  can_land: boolean;
  tasks?: TaskView[];
}

// Agent settings (#90): ~/.pons/agents.toml; also `pons agent config` and
// the pons_agent_options / pons_agent_config_* MCP tools.
export type SubscriptionName = "claude" | "codex";
export type AgentRole = "orchestrator" | "coordinator" | "worker";
export interface AgentSubscription {
  enabled: boolean;
  roles: AgentRole[];
  models: string[];
  default_model?: string | null;
  default_effort?: string | null;
  max_concurrent: number;
}
export interface AgentPreset {
  subscription?: string | null;
  model?: string | null;
  effort?: string | null;
  description?: string | null;
}
/** How much the main chat and lane agents may do unasked (#144). */
export type ApprovalMode = "ask" | "auto" | "full";
export interface AgentSettings {
  /** Global, owner-only progress heartbeat settings. */
  progress?: { show_after_secs: number; refresh_secs: number; stalled_after_secs: number; notify: "stalled" | "changes" | "off" };
  soft_cap: number;
  soft_cap_mode: "warn" | "slow";
  orchestrator: { subscription: string; model?: string | null; effort?: string | null };
  /** The default approval mode for chats that haven't chosen one (#144). */
  approval_mode?: ApprovalMode;
  /** Agents run in a sandbox (macOS); the owner's, off by default. */
  sandbox?: boolean;
  subscriptions: Record<string, AgentSubscription>;
  presets: Record<string, AgentPreset>;
}
export interface SubscriptionStatus {
  name: string;
  installed: boolean;
  path: string | null;
  signed_in: boolean | null;
  auth: string | null;
  plan: string | null;
  detected_models: string[];
  running: number;
  limited: boolean;
  limited_at: number | null;
}
export interface AgentOptions {
  settings: AgentSettings;
  status: SubscriptionStatus[];
  running: number;
  global_file: string;
  repo_file: string | null;
  efforts: string[];
  roles: AgentRole[];
  effort_flags: string[];
  /** Whether agents can run in a sandbox on this machine (macOS). */
  sandbox_supported?: boolean;
}
// ---------- per-lane agent queue (#80) ----------
export interface QueuedAgent {
  id: string;
  task: string;
  prompt: string;
  agent: string;
  model: string | null;
  effort?: string | null;
  picked?: string | null;
  role: string | null;
  tier: string | null;
  continue_on_failure: boolean;
  issue: string | null;
  from: string;
  queued_at: number;
}
export interface QueuePause {
  run_id: string | null;
  reason: string;
  at: number;
}
export interface AgentQueue {
  repo: string;
  lane: string;
  items: QueuedAgent[];
  paused: QueuePause | null;
  current: AgentRun | null;
}
export interface AgentStartResult {
  queued: boolean;
  run: AgentRun | null;
  item: QueuedAgent | null;
  position: number | null;
  paused: QueuePause | null;
}
export interface AgentLog extends AgentRun {
  output: string;
  truncated: boolean;
  /** `output` without stderr lines (tool warnings). */
  activity?: string;
  activity_truncated?: boolean;
  /** Lines that weren't agent events: the tool's warnings on stderr. */
  stderr?: string;
  /** The agent's final answer. */
  answer?: string | null;
}
export type AssetKind = "mcp_server" | "skill" | "agent" | "instructions" | "env_keys";
export interface Asset {
  kind: AssetKind;
  name: string;
  scope: string;
  tool: string;
  source: string;
  detail: string;
  /** Compared with the Pons library: null for kinds the library doesn't hold. */
  library?: "same" | "differs" | "missing" | null;
}
export interface DaemonStatus {
  running: boolean;
  socket: string;
  info?: {
    version: string;
    repos?: string[];
    /** The remote listener's bound address (`ponsd --http`), when it serves one. */
    http?: string | null;
    /** The address phones should use, when the host knows one (e.g. a tailnet name). */
    public_url?: string | null;
    url?: string | null;
    /** Remote access status (#107), when the host has it. */
    remote?: { url?: string | null; magicdns_url?: string | null } | null;
  };
}

/** Which tours this install has seen (stored in the app config dir). */
export interface TourState {
  firstRunDone: boolean;
  lastSeenVersion: string | null;
  /** App version at which the "Install command line tools" offer was last shown on launch. */
  cliOfferedVersion?: string | null;
}
/** Who a `pons` on disk belongs to (pons_api::cli_tools::Owner). */
export type CliOwner = "this_app" | "other_app" | "foreign";
export type CliAdvice = "no_bundle" | "install" | "update" | "relink" | "foreign_older" | "foreign" | "up_to_date";
/** `pons remote status` (pons_api::remote_access::RemoteStatus). */
export type RemoteMode = "off" | "tailscale" | "cloudflare" | "listen";
export interface RemoteListener {
  mode: "listen" | "tailscale";
  /** waiting: for Tailscale; retrying: the bind failed; error: bad config. */
  state: "starting" | "listening" | "waiting" | "retrying" | "error";
  detail?: string;
  addrs: string[];
  url?: string;
  ip_url?: string;
  magicdns_url?: string;
  retry_in_secs?: number;
}
export interface RemoteAccessStatus {
  mode: RemoteMode;
  listen: string | null;
  tailscale: boolean;
  port: number | null;
  cf_access: { team_domain: string; aud: string } | null;
  serving: string | null;
  daemon_running: boolean;
  listener: RemoteListener | null;
  url: string | null;
  ip_url: string | null;
  magicdns_url: string | null;
  tokens: { id: string; name: string; scope: string; created_at: number }[];
}
/** Where Tailscale stands on this Mac (pons_core::tailscale::MachineState). */
export interface TailscaleState {
  state: "not_installed" | "stopped" | "signed_out" | "running";
  app: string | null;
  cli: string | null;
  backend_state: string | null;
  /** This device's name on the tailnet. */
  device: string | null;
  dns_name: string | null;
  /** An email for personal tailnets, a domain for company ones. */
  tailnet: string | null;
  magicdns_suffix: string | null;
  ipv4: string | null;
}
export interface RemoteAccessChange {
  mode: RemoteMode;
  restarted: boolean;
  message: string;
}

export interface CliToolsStatus {
  app_version: string;
  cli: {
    bundled: { dir: string; pons: string; ponsd: string; version: string | null; in_app_bundle: boolean; outside_applications?: boolean } | null;
    /** The first `pons` on PATH. */
    installed: { path: string; target: string; version: string | null; owner: CliOwner } | null;
    /** Where Install would put the link; `profile` is the shell profile it adds the directory to when it isn't on PATH. */
    link: { dir: string; path: string; on_path: boolean; existing: CliOwner | null; path_hint: string | null; profile?: string | null } | null;
    advice: CliAdvice;
    /** The shell profile holding the PATH line Install added, if any. */
    profile_line?: string | null;
    /** A different `pons` that comes first on PATH, ahead of the one linked to this app. */
    shadow?: { path: string; version: string | null; owner: CliOwner; ours: string; fix: string[] } | null;
  };
  daemon: {
    installed: boolean;
    service_file: string | null;
    /** The ponsd the service runs. */
    binary: string | null;
    binary_owner: CliOwner | null;
    running: boolean;
    version: string | null;
    /** Running an older version than the bundled ponsd. */
    outdated: boolean;
    needs_restart: boolean;
    /** The running daemon's own binary (0.2.2+ daemons say; older ones don't). */
    running_binary?: string | null;
    /** running_binary, else the service's binary. */
    effective_binary?: string | null;
    /** stale: our ponsd, older process (restarted automatically); different: another ponsd or version (banner). */
    match?: DaemonMatch;
    /** Why the last automatic restart of a stale ponsd failed. */
    auto_restart_error?: string | null;
  };
}
export type DaemonMatch = "unknown" | "matches" | "stale" | "different";
export interface CliLinkOutcome {
  path: string;
  target: string;
  on_path: boolean;
  shadowed_by: string | null;
  path_hint: string | null;
  /** The profile line that puts the link's directory on PATH (added: false when one was already there). */
  profile?: { profile: string; line: string; added: boolean } | null;
  /** `pons` works in a new terminal window, not in ones already open. */
  new_terminal?: boolean;
  message: string;
}
export interface CliUninstallOutcome {
  removed: string[];
  profiles: string[];
  message: string;
}
export interface McpAgentStatus {
  cli: boolean;
  registered: boolean;
}
export interface McpStatus {
  pons: boolean;
  claude: McpAgentStatus;
  codex: McpAgentStatus;
}
export interface McpRegisterOutcome {
  command: string;
  ok: boolean;
  code: number | null;
  output: string;
}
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

/** `pons disk-guard`: free space on the volumes holding lanes and main
 * checkouts (lane storage, stage 2). Sizes in bytes. */
export type DiskLevel = "ok" | "warn" | "act";
export interface DiskGuardVolume {
  volume: string;
  places: { path: string; kind: "lanes" | "repo_lanes" | "main_checkout"; repo?: string }[];
  total: number;
  free: number;
  warn_below: number | null;
  act_below: number | null;
  level: DiskLevel;
  /** What finished lanes' build output would free (null: not measured yet). */
  reclaimable: number | null;
  reclaimable_lanes: number;
  /** In projects with automatic cleanup off. */
  reclaimable_by_hand: number;
  reclaimable_at?: number;
}
export interface DiskGuardCleanup {
  at: number;
  volume: string;
  free_before: number;
  free_after: number;
  freed: number;
  lanes: { repo: string; lane: string; bytes: number }[];
  skipped?: { repo: string; lane: string; bytes: number; reason?: string }[];
  enough: boolean;
  message: string;
}
export interface DiskGuardReport {
  settings: {
    enabled: boolean;
    warn_percent: number;
    warn_gb: number;
    act_percent: number;
    act_gb: number;
    starts_allowed_until?: number;
  };
  level: DiskLevel;
  volumes: DiskGuardVolume[];
  starts_refused: boolean;
  starts_overridden: boolean;
  message?: string;
  last_cleanup?: DiskGuardCleanup;
  cleanups?: DiskGuardCleanup[];
  errors?: string[];
  checked_at: number;
}

/** What a machine reported about itself (#134); its automatic labels come from this. */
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
/** A machine Pons can run work on: paired over Tailscale (ponsd) or reached with ssh. */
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
export interface DeviceList {
  devices: DeviceView[];
  /** Routing rules by repo root: ordered targets (device name, label:<l>, local). */
  routes: Record<string, { checks?: string[] }>;
  joined: { host: string; url: string; token_id: string; joined_at: number }[];
  runs: DeviceRun[];
}
/** A one-time join code for a new machine and its QR code; works once, for ten minutes. */
export interface DeviceJoinCode {
  code: string;
  url: string;
  host: string;
  expires_at: number;
  command: string;
  qr_svg: string;
}

/** A device token for the phone app and its QR code (`pons://pair?...`), shown once. */
export interface PhonePairing {
  record: { id: string; name: string; scope: "read" | "write" | "admin"; created_at: number };
  pair_url: string;
  qr_svg: string;
}
export type TokenScope = "read" | "write" | "admin";

/** Settings › Paired devices (#146): a device token, never its secret. */
export interface PairedDevice {
  id: string;
  name: string;
  /** phone: the Pons phone app; machine: a host that runs checks here (Devices #134); other: anything else. */
  kind: "phone" | "machine" | "other";
  scope: TokenScope;
  /** Unix seconds. */
  created_at: number;
  purpose?: string;
  /** Unix seconds of the last request, to within a minute. */
  last_seen_at: number | null;
  last_seen_addr: string | null;
  /** Phones this token registered for pushes. */
  pushes: number;
  push_platforms: string[];
  this_device?: boolean;
}
export interface RemovedDevice {
  id: string;
  name: string;
  kind: PairedDevice["kind"];
  pushes_removed: number;
}

export interface NotifyKindSetting {
  kind: NotifyKind;
  enabled: boolean;
  description: string;
}
/** Where a clicked notification goes. */
export interface NotifyTarget {
  repo: string;
  /** The machine it came from; absent for this one. */
  machine?: string | null;
  lane: string | null;
  /** Set for a red trunk: open Activity, where the revert is. */
  tab?: "activity";
}

// ---------- red trunk (#166) ----------

export type TrunkHealth = "green" | "red" | "pending" | "no_checks";
export interface TrunkSuspect {
  sha: string;
  title: string;
  pr?: number | null;
  lane?: string | null;
  change_id?: string | null;
  health: TrunkHealth;
}
export interface TrunkAlert {
  id: string;
  repo: string;
  repo_name: string;
  remote: string;
  trunk: string;
  head: string;
  failed_checks: string[];
  /** Newest first. */
  suspects: TrunkSuspect[];
  culprit: string | null;
  certain: boolean;
  host: string;
  at: number;
  from?: string | null;
}
export interface RevertProposal {
  sha: string;
  label: string;
  by: string;
  reason?: string | null;
  at: number;
}
export interface TrunkStatus {
  repo: string;
  remote: string | null;
  trunk: string | null;
  watching: boolean;
  head: string | null;
  health: TrunkHealth | null;
  failed_checks: string[];
  last_green: string | null;
  alert: TrunkAlert | null;
  proposals: RevertProposal[];
  checked_at: number | null;
  error: string | null;
  new_alert: boolean;
}
export interface RevertOutcome {
  lane: string;
  reverted: TrunkSuspect;
  landed: boolean;
  publish?: PublishOutcome | null;
  next?: string | null;
}
export interface UpdateInfo {
  version: string;
  current_version: string;
  notes: string | null;
}
export interface UpdateStatus {
  enabled: boolean;
  /** Why updates are off, when they are. */
  reason: string | null;
  current_version: string;
  /** Downloaded and waiting for a restart. */
  ready: UpdateInfo | null;
  last_error: string | null;
}

// ---------- main chat (M8) ----------
// Shapes from pons_api::chat. Fields are added over time (sessions, context
// size), and new entry kinds may appear, so everything past the basics is
// optional and unknown kinds are shown as notices.
/** A file sent with a chat message (#104), stored in the chat's directory. */
export interface ChatAttachment {
  name: string;
  mime: string;
  path: string;
  size: number;
}
/** An attachment to send: a path on this machine, or base64 bytes. */
export interface AttachmentInput {
  name?: string;
  mime?: string;
  path?: string;
  data?: string;
}
/** `chat_attachment`: a sent file's bytes (base64), as another machine gives them. */
export interface ChatAttachmentData {
  name: string;
  mime: string;
  data: string;
}
/** What goes with a message besides its text. */
export interface SendExtras {
  subscription?: string;
  attachments?: AttachmentInput[];
  /** For this and later turns. */
  model?: string;
  /** For this and later turns; "" goes back to the default. */
  effort?: string;
}
/** `chat_unsend` (#183): the message taken back, e.g. to edit and send again. */
export interface ChatUnsent {
  id: number;
  message: ChatQueued;
  status: ChatStatus;
}
export interface ChatQueued {
  id: number;
  text: string;
  from: string;
  source?: string;
  at: number;
  /** Written to the live process and not yet taken in (its batch id). */
  sent?: string | null;
  /** Sent mid-turn (L103): held in Pons, still editable and unsendable,
   * until the running turn's current step ends; then it's handed over and
   * read at the turn's next step. */
  next_step?: boolean;
  attachments?: ChatAttachment[];
}
/** A permission request waiting for (or given) a person's answer. */
export interface ChatApproval {
  thread_request?: { thread_id: string; receipt: string; can_allow: boolean };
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
/** A project and what waits for the owner in it (L119). */
export interface ProjectWaiting {
  /** Where its answers go: an opaque reference to the project. */
  repo: string;
  name: string;
  approvals: ChatApproval[];
  /** Its chats' open secret requests (L120): the main chat's and its lane agents' (General: its own). Never a value. */
  secret_requests?: SecretRequest[];
  /** The time (unix milliseconds) on the computer it's on, by which they expire (hostClock.ts). */
  host_now?: number;
  /** Why they couldn't be read. */
  error?: string | null;
  /** The name of the computer it's on, when that isn't this one; the app's, not ponsd's. */
  machine?: string;
}
export type ApprovalStatus = "pending" | "allowed" | "denied" | "expired" | "cancelled";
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
/** The general chat's reserved id (L112): a main chat not tied to a repo,
 * working in ~/.pons/general. Sent wherever a repo path goes. */
export const GENERAL_CHAT = GENERAL;

/** A general-chat watch (L112): repos and the owner's instructions. */
export interface GeneralWatch {
  id: number;
  /** `path` is a reference for a project on another computer (L117), and `machine` its name. */
  repos: { name: string; path: string; machine?: string }[];
  instructions: string;
  by: string;
  /** Unix milliseconds. */
  created_at: number;
}

/** A watched project's name, with its computer's when it's another one (L117). */
export const watchedName = (r: { name: string; machine?: string }) => (r.machine ? `${r.name} on ${r.machine}` : r.name);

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
 * `name` and `reason` are the agent's words: show them as plain text. (Same as pons-client's.) */
export interface SecretRequest {
  id: number;
  name: string;
  reason: string;
  repo: string;
  lane?: string | null;
  scope: "chat" | "lane" | "project";
  status: "open" | "saved" | "declined" | "expired" | "gone";
  asked_by: string;
  created_at: number;
  expires_at?: number | null;
  closed_at?: number | null;
  closed_by?: string | null;
  lasts?: "once" | "hour" | "day" | "until_deleted" | null;
  uses?: number;
  last_used_at?: number | null;
  gone_reason?: string | null;
  gone_at?: number | null;
  /** Why deleting it from the keychain failed (tried again). Never the value. */
  error?: string | null;
}

export interface SecretAnswered {
  request: SecretRequest;
  told?: number | null;
}

/** What the owner fills into a card. The value goes once, to the chat's computer's keychain: never keep it. */
export interface SecretFillInput {
  id: number;
  value: string;
  scope?: "chat" | "lane" | "project";
  lasts?: "once" | "hour" | "day" | "until_deleted";
}

/** A CLI the owner's MCP servers belong to (L143). */
export type ConnectorClient = "claude" | "codex";

/** An MCP server Claude Code or Codex has (L143), with its status. Never a token, header, env value or argument. */
export interface Connector {
  name: string;
  client: ConnectorClient;
  /** `user`, `local` (one project), `project` (a repo's .mcp.json) or `other` (a claude.ai connector, a plugin's). */
  scope: string;
  project?: string | null;
  transport: string;
  /** Without credentials, query or fragment. */
  url?: string | null;
  command?: string | null;
  enabled: boolean;
  status: "connected" | "needs_sign_in" | "error" | "disabled" | "unknown";
  status_text: string;
  checked_at?: number | null;
  can_sign_in: boolean;
  can_remove: boolean;
}

/** A sign-in ponsd runs with the CLI's own `mcp login`. Fixed words only: nothing the CLI printed. */
export interface ConnectorSignIn {
  id: number;
  client: ConnectorClient;
  name: string;
  scope: string;
  project?: string | null;
  state: "running" | "signed_in" | "failed" | "cancelled" | "timed_out";
  started_at: number;
  finished_at?: number | null;
  error?: string | null;
  request?: number | null;
  by: string;
}

export interface ConnectorList {
  connectors: Connector[];
  clients: { client: ConnectorClient; label: string; installed: boolean }[];
  checked_at?: number | null;
  sign_ins: ConnectorSignIn[];
  errors?: string[];
}

export interface ConnectorChanged {
  name: string;
  results: { client: ConnectorClient; ok: boolean; error?: string | null }[];
  list: ConnectorList;
}

/** Which server a request or card means: a CLI's, in a scope (and project, for local and project scope). */
export interface ConnectorServerRef {
  client: ConnectorClient;
  scope: string;
  project?: string | null;
}

/** A server to act on: its CLI, and its scope and project when known (ponsd refuses a name that means more than one). */
export type ConnectorTarget = { client: ConnectorClient; scope?: string | null; project?: string | null };

/** An agent's request that the owner sign in to an MCP server (L143): a card in the chat. */
export interface ConnectorRequest {
  id: number;
  name: string;
  clients: ConnectorClient[];
  /** The server each client means (older requests have none). */
  servers?: ConnectorServerRef[];
  reason: string;
  repo: string;
  lane?: string | null;
  status: "open" | "signed_in" | "declined" | "expired";
  asked_by: string;
  created_at: number;
  expires_at: number;
  closed_at?: number | null;
  closed_by?: string | null;
  attempts?: { client: ConnectorClient; state: ConnectorSignIn["state"]; error?: string | null; at: number }[];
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
  /** The repo root, or the general chat's workspace. */
  repo: string;
  /** Secrets the chat (or the lane's agent) asked for (L120): open, saved and the latest closed. */
  secret_requests?: SecretRequest[];
  /** MCP servers the chat (or the lane's agent) asked the owner to sign in to (L143). */
  connector_requests?: ConnectorRequest[];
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
  /** Unix milliseconds. */
  turn_started_at: number | null;
  queued: number;
  queue: ChatQueued[];
  session_id: string | null;
  model: string | null;
  /** The chat's effort for next turns (null: the default). */
  effort?: string | null;
  turns: number;
  cost_usd: number;
  total_tokens: number;
  last_seq: number;
  context_tokens?: number | null;
  context_limit?: number | null;
  /** A live Claude Code process is up: it takes messages mid-turn. */
  live?: boolean;
  /** The live process's running background tasks (#163). */
  background_tasks?: ChatBackgroundTask[];
  /** What the running turn runs in the foreground (L136 part 2b), each with its call's `tool_use_id`. */
  foreground_tasks?: ChatBackgroundTask[];
  /** Approvals waiting for a person. */
  approvals?: ChatApproval[];
  /** As ProjectWaiting's. */
  host_now?: number;
  /** Whether the agent has run in this session; false for one only opened (#128). */
  agent_started?: boolean;
  /** The approval mode turns and the repo's lane agents run in (#144). */
  approval_mode?: ApprovalMode;
  /** The chat's own choice (null: it follows the default in Settings › Agents). */
  approval_mode_chosen?: ApprovalMode | null;
  /** The project's queued exit (#129), active or the last one until dismissed. */
  exit?: ExitState | null;
  /** `!` commands still running in this chat (#147). */
  shells?: ShellCommand[];
  /** Whether its process runs in the sandbox (Settings › Agents). */
  sandboxed?: boolean;
}

/** A queued exit (#129, `pons exit`): when running agents are done, the
 * project finishes (lands, docs, push, deploy) or pauses (handoff notes,
 * lanes saved to `pons/wip/<lane>`). Driven by ponsd. */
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
/** A shell command a person ran in a chat (`!`, Run here; #147). */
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
export interface DeploySettings {
  command: string | null;
}
/** One folder of build output in a lane (`lane_clean`). */
export interface LaneCleanItem {
  path: string;
  bytes: number;
}
/** Something a rule named that stays, and why (a repository or private
 * folder inside it, another file system, a failed move, a change since the
 * plan). */
export interface LaneCleanLeft {
  path: string;
  reason: string;
}
export interface LaneCleanResult {
  lane: string;
  path: string;
  /** cleaned, would_clean (dry run), nothing, skipped (see reason). */
  status: "cleaned" | "would_clean" | "nothing" | "skipped";
  reason?: string;
  items: LaneCleanItem[];
  bytes: number;
  /** Absent when nothing stayed. */
  left?: LaneCleanLeft[];
}
export interface LaneCleanReport {
  dry_run: boolean;
  lanes: LaneCleanResult[];
  bytes: number;
}
/** `storage` (lane storage, stage 3): a set of files' room on disk. `bytes`
 * counts blocks shared with clones in full (an upper bound, "up to");
 * `own` is what only these files hold, where the file system says (APFS). */
export interface StorageSize {
  bytes: number;
  own?: number;
  entries: number;
  /** Bytes (in `bytes`, never in `own`) of hard-linked files with a name outside this set: deleting it frees none of
   *  them while that name stays. Absent when none. */
  shared?: number;
}
export interface LaneSizes {
  measured_at: number;
  change_id: string;
  source: StorageSize;
  build: StorageSize;
  private: StorageSize;
  newest?: number;
  /** Why it couldn't be measured. */
  error?: string;
}
export interface LaneStorage {
  lane: string;
  path: string;
  intent: string;
  status: "open" | "landed";
  /** Why something is using it (agent running or queued, follow-ups, preview). */
  busy?: string;
  last_activity: number;
  /** Absent until measured. */
  sizes?: LaneSizes;
  /** What cleaning its build output frees (landed and not busy only). */
  would_free?: StorageSize;
  /** Why it can't be cleaned or removed from the storage view. */
  blocked?: string;
}
export interface StorageReport {
  repo: string;
  measured_at?: number;
  measuring: boolean;
  measuring_lane?: string;
  lanes: LaneStorage[];
  total: StorageSize;
  reclaimable: StorageSize;
  trash?: StorageSize;
  trash_path: string;
  archive?: StorageSize;
  archive_path: string;
  archive_all?: StorageSize;
  archive_all_path: string;
  auto_clean: boolean;
}

/** `lane_cleanup`: build output cleanup of finished lanes. */
export interface LaneCleanupSettings {
  auto: boolean;
  paths: string[];
  /** paths is the default list. */
  default: boolean;
  /** Where removed lanes' private folders are archived. */
  archive: string;
  /** What cleanup couldn't delete, and why (lane absent: leftover trash). */
  kept?: { lane?: string; path: string; reason: string }[];
}
interface ChatEntryBase {
  seq: number;
  /** Unix milliseconds. */
  ts: number;
  turn?: number;
  line?: number;
}
export type ChatEntry = ChatEntryBase & (
  | { kind: "user"; text: string; from: string; attachments?: ChatAttachment[] }
  | { kind: "event"; text: string; source: string }
  | { kind: "turn_start"; messages: number[]; session_id: string; resumed: boolean; model?: string | null }
  | { kind: "assistant"; text: string }
  | { kind: "tool_call"; id: string; name: string; input: unknown }
  | { kind: "tool_result"; id: string; name?: string | null; is_error: boolean; text: string; truncated: boolean }
  | { kind: "stderr"; text: string }
  | {
    kind: "turn_end"; exit_code: number | null; stopped: boolean; error?: string | null; duration_ms: number;
    usage: RunUsage; model?: string | null; result?: string | null;
  }
  | { kind: "notice"; text: string }
  | { kind: "turn_input"; messages: number[] }
  /** A queued message was taken back (#183): its `user` entry is hidden. */
  | { kind: "message_unsent"; id: number; by?: string | null }
  | {
    kind: "approval_request"; id: number; category: string; tool: string; input: unknown; summary: string;
    requester: string; lane?: string | null;
  }
  | {
    kind: "approval_answer"; id: number; status: ApprovalStatus; always?: boolean; by?: string | null; message?: string | null;
    /** A question's answers: question text -> answer (#157). */
    answers?: Record<string, string> | null;
    }
  | { kind: "shell"; id: number; command: string; cwd: string; by: string; lane?: string | null }
  | { kind: "shell_output"; id: number; text: string; capped?: boolean }
  | {
    kind: "shell_end"; id: number; exit_code: number | null; stopped: boolean; duration_ms: number; bytes: number;
    tail?: string | null; note?: string | null;
  }
  /** An agent asks the owner for a secret (L120): a card; its state is in `status.secret_requests`. */
  | { kind: "secret_request"; id: number; name: string; reason: string; scope: "chat" | "lane" | "project"; asked_by: string }
  /** An agent asks the owner to sign in to an MCP server (L143): a card; its state is in `status.connector_requests`. */
  | { kind: "connector_sign_in"; id: number; name: string; clients: ConnectorClient[]; servers?: ConnectorServerRef[]; reason: string; asked_by: string }
);
export interface ChatLog {
  entries: ChatEntry[];
  status: ChatStatus;
}
/** `chat_open` (#128): the current session, created if there was none. */
export interface ChatOpened extends ChatLog {
  created: boolean;
}
export interface ChatSent {
  id: number;
  queued: boolean;
  status: ChatStatus;
}

// ---------- lane agent chats (#67) ----------
// Shapes from pons_api::agent_chat. The status overlaps ChatStatus, so the
// shared ChatPanel shows either.
export interface AgentChatStatus extends ChatStatus {
  lane: string;
  agent: string;
  run_id: string | null;
  /** Read-only: the lane landed or was removed. */
  archived: boolean;
  archived_reason: string | null;
  archived_at: number | null;
  /** Follow-up messages are accepted (a Claude Code agent with a session, not archived). */
  can_send: boolean;
  /** The latest run's step (#80). */
  role?: string | null;
  tier?: string | null;
  agent_queue?: QueuedAgent[];
  agent_queue_paused?: QueuePause | null;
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

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** The terminal app Open in Terminal uses (Settings › General; a per-device preference). */
export type TerminalApp = "terminal" | "iterm" | "ghostty" | "warp";
export const TERMINAL_APPS: { id: TerminalApp; label: string }[] = [
  { id: "terminal", label: "Terminal" },
  { id: "iterm", label: "iTerm" },
  { id: "ghostty", label: "Ghostty" },
  { id: "warp", label: "Warp" },
];
const TERMINAL_KEY = "pons.terminalApp";
export function terminalApp(): TerminalApp {
  try {
    const v = localStorage.getItem(TERMINAL_KEY);
    if (TERMINAL_APPS.some((a) => a.id === v)) return v as TerminalApp;
  } catch { /* not remembered */ }
  return "terminal";
}
export function setTerminalApp(app: TerminalApp) {
  try { localStorage.setItem(TERMINAL_KEY, app); } catch { /* not remembered */ }
}

/** Run a backend command here, whatever its arguments. Only `call` and `callMachine` use this. */
async function backend<T>(command: string, args: Record<string, unknown>): Promise<T> {
  if (!inTauri) return mock(command, args) as Promise<T>;
  return invoke<T>(command, args);
}

/** Every command goes through here, so this is the one place that sends
 * those about another machine's project to that machine (machineRoute.ts). */
async function call<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  const routed = routeCommand(command, args);
  return routed ? callMachine<T>(routed.machine, routed.command, routed.args) : backend<T>(command, args);
}

// ---------- the owner's other machines (L117) ----------

let machineList: Machine[] | null = null;
let machinesAsked = 0;
let machinesShown = 0;
let machinesReady: Promise<void> | null = null;
const machineListeners = new Set<() => void>();
/** Sent when a machine that was away can be used again, so what failed meanwhile loads again. */
export const MACHINE_BACK = "pons:machine-back";

/** Whether a machine's projects can be used right now. */
export const machineUp = (m: Machine) => m.online && m.state === "connected";

async function loadMachines(): Promise<void> {
  const mine = ++machinesAsked;
  let next: Machine[];
  try {
    next = await backend<Machine[]>("machines", {});
  } catch {
    // Failure doesn't establish that this computer is alone. Keep the last
    // list (or null on startup), so General cannot silently start here while
    // its home is unknown. The next event or regular poll retries discovery.
    return;
  }
  if (mine < machinesShown) return;
  machinesShown = mine;
  if (JSON.stringify(next) === JSON.stringify(machineList)) return;
  const was = machineList;
  machineList = next;
  machineListeners.forEach((l) => l());
  const back = was && next.some((m) => machineUp(m) && !was.some((w) => w.id === m.id && machineUp(w)));
  if (back) window.dispatchEvent(new Event(MACHINE_BACK));
}

/** Loads the list once, then keeps it fresh. */
function startMachines(): Promise<void> {
  if (!machinesReady) {
    machinesReady = loadMachines();
    onEvent("pons://machines-changed", () => void loadMachines());
    setInterval(() => void loadMachines(), 30_000);
  }
  return machinesReady;
}

export const machineStore = {
  /** null until it's loaded. */
  get: () => machineList,
  subscribe: (l: () => void) => {
    void startMachines();
    machineListeners.add(l);
    return () => { machineListeners.delete(l); };
  },
};

/** Why a machine can't be used, or null when it can. */
function awayReason(id: string): string | null {
  const m = machineList?.find((x) => x.id === id);
  if (!m) return "That computer isn't connected.";
  if (machineUp(m)) return null;
  if (m.removed) return `You removed ${m.name}.`;
  return m.state === "connecting" ? `Still connecting to ${m.name}.` : `${m.name} is offline.`;
}

/** Run a command on another machine. Nothing is sent, or kept to send later, while it's away. */
async function callMachine<T>(id: string, command: "machine_pons" | "machine_op", args: Record<string, unknown>): Promise<T> {
  await startMachines();
  const away = awayReason(id);
  if (away) throw new Error(away);
  const sent = ticks();
  const answer = backend<T>(command, args).then((reply) => {
    const time = command === "machine_pons" ? replyTime(reply) : null;
    if (time !== null) heardTime(id, sent, time);
    return reply;
  });
  const wait = waitMs(args);
  return wait === null ? answer : whileUp(id, answer, wait + 15_000);
}

/** How long a request asks the machine to hold its answer (following a chat). */
function waitMs(args: Record<string, unknown>): number | null {
  const request = args.request as { params?: { wait_ms?: unknown } } | undefined;
  const ms = request?.params?.wait_ms ?? (args.args as { wait_ms?: unknown } | undefined)?.wait_ms;
  return typeof ms === "number" ? ms : null;
}

/** Stop waiting for an answer that isn't coming: the machine went away, or
 * the connection died without saying so. Only for reads: a write's answer
 * says whether it happened. */
function whileUp<T>(id: string, answer: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const done = () => { clearTimeout(timer); machineListeners.delete(check); };
    const fail = (why: string) => { done(); reject(new Error(why)); };
    const check = () => { const why = awayReason(id); if (why) fail(why); };
    const timer = setTimeout(() => fail("It didn't answer."), ms);
    machineListeners.add(check);
    answer.then((v) => { done(); resolve(v); }, (e) => { done(); reject(e); });
  });
}

/** Another machine's /v1/events. */
export interface MachineEvent {
  machine: string;
  event: { type?: string; repo?: string } & Record<string, unknown>;
}

/** For what only this computer can do (its files, its terminal): a path
 * from another machine's project must not be opened here. */
function callHere<T>(repo: string, command: string, args: Record<string, unknown>): Promise<T> {
  if (parseRepo(repo).machine) return Promise.reject(new Error("That's on another computer."));
  return call<T>(command, args);
}

/** A pons-api `Request`, sent to ponsd or run in-process. */
function request<T>(repo: string, method: string, params?: Record<string, unknown>): Promise<T> {
  return call<T>("pons", { repo, request: params === undefined ? { method } : { method, params } });
}

/** Listen to an event from the backend (`pons://...`). In the browser
 * preview the mock sends them as window events. Returns the unsubscribe. */
export function onEvent<T>(name: string, handler: (payload: T) => void): () => void {
  if (!inTauri) {
    const listener = (e: Event) => handler((e as CustomEvent<T>).detail);
    window.addEventListener(name, listener);
    return () => window.removeEventListener(name, listener);
  }
  let stop: (() => void) | null = null;
  let cancelled = false;
  void listen<T>(name, (e) => handler(e.payload)).then((unlisten) => {
    if (cancelled) unlisten();
    else stop = unlisten;
  });
  return () => {
    cancelled = true;
    stop?.();
  };
}

/** Arguments for a command that isn't about a project, but is asked of the machine the project is on. */
function onMachineOf(repo: string | undefined): Record<string, unknown> {
  return repo && parseRepo(repo).machine ? { repo } : {};
}

export const api = {
  workerSnapshot: (thread_id: string) =>
    request<unknown>("", "chat_threads", { operation: { op: "snapshot", thread_id } }),
  stopThreadWorker: (thread_id: string, worker_id: string) =>
    request<unknown>("", "chat_threads", { operation: { op: "stop_worker", thread_id, worker_id } }),
  threadEvidence: async (thread_id: string, action: { op: "checkpoint" | "hold" } | { op: "release_reviewed"; cursor: string }) =>
    describeEvidence(thread_id, await request<ThreadEvidence>("", "chat_threads", { operation: { ...action, thread_id } })),
  threads: () => request<Conversation[]>("", "chat_threads", { operation: { op: "list" } }),
  thread: (operation: Exclude<ThreadAction, { op: "send" }>) => request<Conversation>("", "chat_threads", { operation }),
  threadOpen: (thread_id: string, since?: number) =>
    request<{ thread: Conversation; log: ChatLog }>("", "chat_threads", { operation: { op: "open", thread_id, since } }),
  threadSend: (operation: Extract<ThreadAction, { op: "send" }>) =>
    request<{ message_id: number }>("", "chat_threads", { operation }),
  threadAnswer: (threadId: string, card: ChatApproval, allow: boolean, answers?: Record<string, string>) =>
    answerThread(operation => request("", "chat_threads", { operation }), threadId, card, allow, answers),
  threadStop: (thread_id: string) => request<ChatStatus>("", "chat_threads", { operation: { op: "stop", thread_id } }),
  /** MCP tool pons_disk_guard (this machine). */
  diskGuard: (reclaimable = false) => call<DiskGuardReport>("disk_guard_status", { reclaimable }),
  /** MCP tool pons_disk_guard_clean: clean finished lanes where space is low. */
  diskGuardClean: () => call<DiskGuardReport>("disk_guard_clean"),
  /** MCP tool pons_disk_guard_set (the owner's): here, the override. */
  diskGuardOverride: (minutes: number | null) =>
    call<DiskGuardReport>("disk_guard_override", { minutes }),
  notifyList: () => call<NotifyKindSetting[]>("notify_list"),
  notifySet: (kind: NotifyKind, enabled: boolean) => call<NotifyKindSetting[]>("notify_set", { kind, enabled }),
  notifyTest: (kind?: NotifyKind) => call<void>("notify_test", { kind: kind ?? null }),
  /** "Pair a phone": a device token (`pons remote token create`) as a QR code. */
  pairPhone: (name: string, scope: "read" | "write" | "admin", url: string, cfId: string | null, cfSecret: string | null) =>
    call<PhonePairing>("pair_phone", { name, scope, url, cfId, cfSecret }),
  pairRevoke: (id: string) => call<void>("pair_revoke", { id }),
  /** Settings › Paired devices (#146). */
  pairedDevices: () => call<PairedDevice[]>("paired_devices"),
  pairedDeviceRename: (id: string, name: string) => call<PairedDevice>("paired_device_rename", { id, name }),
  pairedDeviceScope: (id: string, scope: TokenScope) => call<PairedDevice>("paired_device_scope", { id, scope }),
  /** Revokes the token and forgets its pushes; only after a confirmDialog. */
  pairedDeviceRemove: (id: string) => call<RemovedDevice>("paired_device_remove", { id }),
  updateStatus: () => call<UpdateStatus>("update_status"),
  updateCheck: () => call<UpdateInfo | null>("update_check"),
  /** Installs the downloaded update and relaunches the app. */
  updateRestart: () => call<void>("update_restart"),

  /** This computer's accounts, or those of the machine `repo` is on. */
  accounts: (repo?: string) => call<GitAccountList>("account_list", onMachineOf(repo)),
  accountAddToken: (token: string, id: string | null = null) => call<GitAccount>("account_add_token", { token, id, label: null }),
  accountGhLogins: () => call<string[]>("account_gh_logins"),
  accountImportGh: (user: string | null) => call<GitAccount>("account_import_gh", { user }),
  accountLoginStart: (clientId: string | null) => call<LoginStart>("account_login_start", { client_id: clientId }),
  accountLoginPoll: (loginId: string) => call<LoginPoll>("account_login_poll", { login_id: loginId }),
  accountRemove: (id: string) => call<boolean>("account_remove", { id }),
  accountDefault: (id: string | null) => call<string | null>("account_default", { id }),
  githubAppStatus: () => call<GithubAppStatus>("github_app_status"),
  githubAppInstallations: () => call<GithubAppInstallations>("github_app_installations"),
  githubAppCreateStart: (org: string | null, webhookUrl: string | null) =>
    call<GithubAppSetupStart>("github_app_create_start", { org, name: null, webhook_url: webhookUrl }),
  githubAppCreatePoll: (setupId: string) => call<GithubAppSetupPoll>("github_app_create_poll", { setup_id: setupId }),
  /** Only after an in-app confirmation. Returns the app's GitHub settings page (to delete it there). */
  githubAppRemove: () => call<string | null>("github_app_remove", { confirm_human: true }),
  githubAppWebhook: (url: string | null) => call<GithubApp>("github_app_webhook", { url }),
  githubAppTrust: (login: string) => call<GithubApp>("github_app_trust", { login }),
  githubAppUntrust: (login: string) => call<GithubApp>("github_app_untrust", { login }),
  /** Which account a repo uses. */
  repoAccount: (repo: string) => request<RepoAccount>(repo, "account", {}),
  /** Assign an account (`"system"`: global git setup; null: the default). */
  repoAccountUse: (repo: string, account: string | null) =>
    request<RepoAccount>(repo, "account", account === null ? { clear: true } : { set: account }),

  repos: () => call<RepoEntry[]>("repos"),
  repoAdd: (path: string) => call<RepoEntry>("repo_add", { path }),
  repoInit: (path: string) => call<unknown>("repo_init", { path }),
  repoRemove: (path: string) => call<boolean>("repo_remove", { path }),
  /** `pons clone`: git clone into `dest` (the full path), start Pons, add it. */
  repoClone: (url: string, dest: string) => call<InitInfo>("repo_clone", { url, dest }),
  /** `pons create`: make the folder, git init, start Pons, add it. */
  repoCreate: (path: string) => call<InitInfo>("repo_create", { path }),
  /** Where new clones and repos go by default (~/Developer, else home). App UI, no MCP tool. */
  defaultRepoDir: () => call<string>("default_repo_dir"),
  /** The system folder picker; null when cancelled. App UI, no MCP tool. */
  pickFolder: (start: string | null = null, title: string | null = null) =>
    call<string | null>("pick_folder", { start, title }),
  daemon: () => call<DaemonStatus>("daemon_status"),
  assets: () => call<Asset[]>("assets"),
  /** Show a file of `repo` in Finder; only for projects on this computer. */
  reveal: (repo: string, path: string) => callHere<void>(repo, "reveal", { path }),

  lanes: (repo: string) => request<LaneView[]>(repo, "lanes"),
  review: (repo: string, lane: string) => request<Review>(repo, "review", { lane }),
  whoami: () => call<string>("whoami"),
  laneNew: async (repo: string, name: string, intent: string, opts: { scope?: string[]; exclusive?: boolean; issue?: string | null } = {}) =>
    request<LaneView>(repo, "lane_new", {
      name, intent, actor: await call<string>("whoami"), thread: null,
      scope: opts.scope ?? [], exclusive: opts.exclusive ?? false, issue: opts.issue ?? null,
    }),
  laneScope: (repo: string, lane: string, change: { set?: string[] | null; clear?: boolean; exclusive?: boolean | null }) =>
    request<LaneView>(repo, "lane_scope", { lane, set: change.set ?? null, clear: change.clear ?? false, exclusive: change.exclusive ?? null }),
  /** Human-only: call only from a click, after a confirmation. */
  /** `review`: what the person was shown; refused if the lane changed since. */
  approve: (repo: string, lane: string, review: Review) =>
    call<Approval>("approve", { repo, lane, confirm_human: true, version: review.tree_id ? { tree_id: review.tree_id, parent_id: review.base_commit_id } : null }),
  note: (repo: string, lane: string) => request<HandoffNote | null>(repo, "note", { lane }),
  noteSet: async (repo: string, lane: string, text: string) =>
    request<HandoffNote | null>(repo, "note", { lane, text, clear: false, actor: await call<string>("whoami") }),
  noteClear: (repo: string, lane: string) => request<null>(repo, "note", { lane, clear: true }),
  checkpoints: (repo: string, lane: string) => request<CheckpointList>(repo, "checkpoints", { lane }),
  undo: (repo: string, lane: string, to: string | null) => request<UndoOutcome>(repo, "undo", { lane, to }),
  scan: (repo: string, lane: string) =>
    request<{ lane: string; commit_id: string; findings: SecretFinding[]; allowed: SecretFinding[] }[]>(repo, "scan", { lane }),

  queue: (repo: string) => request<QueueEntry[]>(repo, "queue_list"),
  queueAdd: (repo: string, lanes: string[]) => request<QueueEntry[]>(repo, "queue_add", { lanes }),
  queueRemove: (repo: string, lane: string) => request<QueueEntry[]>(repo, "queue_remove", { lane }),
  queueRun: (repo: string) => call<QueueRun>("queue_run", { repo }),

  cost: (repo: string, lane: string | null = null, sinceDays: number | null = null) =>
    request<CostReport>(repo, "cost", { lane, since_days: sinceDays }),

  publishStatus: (repo: string, fetch = false) => request<PublishStatus>(repo, "publish_status", { fetch }),
  publish: (repo: string, wait: boolean) => call<PublishOutcome>("publish", { repo, wait }),
  trunkStatus: (repo: string, check = false) => call<TrunkStatus>("trunk_status", { repo, check }),
  trunkRevert: (repo: string, target: string | null = null) => call<RevertOutcome>("trunk_revert", { repo, target }),

  issues: (repo: string, state: IssueState | null, label: string | null = null, milestone: string | null = null) =>
    request<Issue[]>(repo, "issue_list", { state, label, milestone }),
  issue: (repo: string, issue: string) => request<Issue>(repo, "issue_show", { issue }),
  issueNew: async (repo: string, title: string, body: string, labels: string[], milestone: string | null, assignee: string | null) =>
    request<Issue>(repo, "issue_new", { title, body, labels, milestone, assignee, author: await call<string>("whoami") }),
  issueEdit: (repo: string, issue: string, edit: IssueEdit) => request<Issue>(repo, "issue_edit", { issue, edit }),
  issueComment: async (repo: string, issue: string, body: string) =>
    request<Issue>(repo, "issue_comment", { issue, body, author: await call<string>("whoami") }),
  issueSync: (repo: string) => call<IssueSyncOutcome>("issue_sync", { repo }),

  secrets: (repo: string | null) => call<SecretInfo[]>("secret_list", { repo }),
  /** The value goes to the keychain once; nothing returns it. */
  secretSet: (name: string, value: string, repo: string | null, global: boolean, description: string | null) =>
    call<SecretInfo>("secret_set", { name, value, repo, global, description }),
  secretRotate: (name: string, value: string) => call<SecretInfo>("secret_rotate", { name, value }),
  /** Cloud hosts (#15), tested now. Never returns a token. */
  devices: (probe = false) => call<DeviceList>("devices_list", { probe }),
  deviceCode: (url: string | null) => call<DeviceJoinCode>("device_code", { url }),
  deviceAddSsh: (target: string, name: string | null) => call<unknown>("device_add_ssh", { target, name }),
  deviceRemove: (name: string) => call<{ removed: string; device_revoked_token: boolean }>("device_remove", { name }),
  deviceRename: (name: string, newName: string) => call<unknown>("device_rename", { name, newName }),
  deviceLabel: (name: string, add: string[], remove: string[]) => call<unknown>("device_label", { name, add, remove }),
  deviceRoute: (repo: string, checks: string[] | null, clear = false) =>
    call<{ repo: string; routes: { checks?: string[] } }>("device_route", { repo, checks, clear }),
  cloudStatus: () => call<CloudHostStatus[]>("cloud_status"),
  /** The token goes to the keychain once and is never returned. */
  cloudConnect: (url: string, token: string, cfClientId: string | null, cfSecret: string | null) =>
    call<CloudHostStatus>("cloud_connect", { url, token, host: null, cfClientId, cfSecret }),
  cloudDisconnect: (host: string) => call<unknown>("cloud_disconnect", { host }),
  cloudRepos: (host: string) => call<CloudRepo[]>("cloud_repos", { host }),
  cloudHostClone: (host: string, url: string) => call<unknown>("cloud_host_clone", { host, url, name: null }),
  cloudClone: (host: string, repo: string, dest: string) => call<InitInfo>("cloud_clone", { host, repo, dest }),
  secretRemove: (name: string) => call<boolean>("secret_remove", { name }),
  /** Human-only: call only from a click, after a confirmation. */
  secretGrant: (name: string, to: string) => call<SecretInfo>("secret_grant", { name, to, confirm_human: true }),
  secretRevoke: (name: string, from: string) => call<SecretInfo>("secret_revoke", { name, from }),
  /** Connectors (L143): the MCP servers Claude Code and Codex use. `refresh` checks them now (a few seconds). */
  connectors: (refresh = false) => call<ConnectorList>("connector_list", { refresh }),
  connectorAdd: (name: string, url: string, clients: ConnectorClient[]) =>
    call<ConnectorChanged>("connector_add", { name, url, clients }),
  /** `scope` and `project` say which server when a CLI has the name in more than one. */
  connectorRemove: (name: string, client: ConnectorClient | null, scope: string | null, project: string | null) =>
    call<ConnectorChanged>("connector_remove", { name, client, scope, project }),
  /** Human-only: call only from a click. ponsd runs the CLI's own sign-in, which opens the browser. `server` names the row's scope and project. */
  connectorSignIn: (name: string, server: ConnectorTarget, request: number | null = null) =>
    call<ConnectorSignIn>("connector_sign_in", {
      name, client: server.client, scope: server.scope ?? null, project: server.project ?? null, request, confirmHuman: true,
    }),
  /** Human-only: call only from a click. */
  connectorSignInCancel: (name: string, server: ConnectorServerRef) =>
    call<ConnectorSignIn>("connector_sign_in_cancel", {
      name, client: server.client, scope: server.scope, project: server.project ?? null, confirmHuman: true,
    }),
  /** Human-only: call only from a click, after a confirmation. */
  connectorSignOut: (name: string, server: ConnectorServerRef) =>
    call<ConnectorChanged>("connector_sign_out", {
      name, client: server.client, scope: server.scope, project: server.project ?? null, confirmHuman: true,
    }),
  /** MCP connections (L127). `repo` decides `in_scope`. */
  mcpConnections: (repo: string | null = null) => call<McpConnection[]>("mcp_connection_list", { repo }),
  mcpConnectionAdd: (name: string, url: string, auth: string) => call<McpConnection>("mcp_connection_add", { name, url, auth }),
  mcpConnectionRemove: (name: string) => call<McpRemoved>("mcp_connection_remove", { name }),
  /** Human-only: call only from a click. ponsd answers with the URL to open. */
  mcpConnectionSignIn: (name: string) => call<McpSignIn>("mcp_connection_sign_in", { name, confirm_human: true }),
  mcpConnectionSignInStatus: (name: string) => call<McpSignIn>("mcp_connection_sign_in_status", { name }),
  mcpConnectionCheck: (name: string) => call<McpCheck>("mcp_connection_check", { name }),
  /** Human-only: call only from a click, after a confirmation. `repo` null with `all` for every repo. */
  mcpConnectionGrant: (name: string, repo: string | null, all: boolean) =>
    call<unknown>("mcp_connection_grant", { name, repo, all, confirm_human: true }),
  mcpConnectionRevoke: (name: string, repo: string | null, all: boolean) =>
    call<unknown>("mcp_connection_revoke", { name, repo, all }),
  openUrl: (url: string) => (inTauri ? call<void>("open_url", { url }) : Promise.resolve(void window.open(url, "_blank"))),
  describe: (repo: string, lane: string, intent: string) =>
    request<LaneView>(repo, "lane_describe", { lane, intent }),
  laneRemove: (repo: string, lane: string) => request<unknown>(repo, "lane_remove", { lane }),
  /** Remove a lane only if it's still finished (landed, nothing unlanded, nothing running or waiting), checked by
   *  ponsd at the moment of removal under the lane's lock; refused otherwise. MCP tool pons_lane_rm with if_finished.
   *  Its own request, so an older ponsd refuses it (asking to update Pons) instead of removing unchecked; never
   *  retried as lane_remove. */
  laneRemoveFinished: async (repo: string, lane: string) => {
    try {
      return await request<unknown>(repo, "lane_remove_finished", { lane });
    } catch (err) {
      throw new Error(removeFinishedError(errorText(err)));
    }
  },
  /** Delete build output from a lane, or (lane null) every finished lane; MCP tool pons_lane_clean. */
  laneClean: (repo: string, lane: string | null, dryRun: boolean) =>
    request<LaneCleanReport>(repo, "lane_clean", { ...(lane ? { lane } : { finished: true }), dry_run: dryRun }),
  /** What lanes take on disk, from ponsd's last measurement; `refresh` starts a new one (answers at once). MCP tool pons_storage. */
  storage: (repo: string, refresh = false) => request<StorageReport>(repo, "storage", refresh ? { refresh: true } : {}),
  /** MCP tool pons_lane_cleanup. */
  laneCleanup: (repo: string) => request<LaneCleanupSettings>(repo, "lane_cleanup", {}),
  /** The owner's change, only on their Save. */
  laneCleanupSet: (repo: string, change: { auto?: boolean; paths?: string[]; reset?: boolean }) =>
    request<LaneCleanupSettings>(repo, "lane_cleanup", change),
  sync: (repo: string, lane: string | null) => request<SyncOutcome>(repo, "sync", { lane }),
  land: (repo: string, lane: string, allowSecrets: string[] = [], version?: LaneVersion | null) =>
    request<LandOutcome>(repo, "land", { lane, ...waiverArgs(allowSecrets, version) }),
  log: (repo: string, limit = 100) => request<Landing[]>(repo, "log", { limit }),
  /** Take a landing back off trunk into its lane; also `pons unland`, MCP pons_unland. */
  unland: (repo: string, lane: string, changeId: string) => request<unknown>(repo, "unland", { lane, change_id: changeId }),
  why: (repo: string, path: string, lane: string | null) =>
    request<WhyOutcome>(repo, "why", { path, line: null, lane }),
  files: (repo: string, lane: string | null) => request<FileList>(repo, "files", { lane }),
  remote: (repo: string) => request<RemoteStatus>(repo, "authority", { set: null, remote: null }),
  setAuthority: (repo: string, set: "git" | "local") => request<RemoteStatus>(repo, "authority", { set, remote: null }),
  fetch: (repo: string) => request<FetchOutcome>(repo, "fetch"),
  push: (repo: string) => request<{ remote: string; pushed: boolean; commit_id: string }>(repo, "push"),
  addRemote: (repo: string, url: string, name: string | null = null) => request<RemoteStatus>(repo, "add_remote", { name, url }),
  test: (repo: string, lane: string) => call<TestOutcome>("test", { repo, lane }),
  landTested: (repo: string, lane: string, allowSecrets: string[] = [], version?: LaneVersion | null) =>
    call<TestedLanding>("land_tested", { repo, lane, ...waiverArgs(allowSecrets, version) }),

  agents: (repo: string | null) => call<AgentRun[]>("agents", { repo }),
  /** Let a machine removed in Paired devices connect again; `note` says what still keeps it out. Only after a confirmDialog. */
  machineAllow: async (machine: string): Promise<{ note: string | null }> => {
    const done = await call<{ note: string | null }>("machine_allow", { machine, confirm_human: true });
    await loadMachines();
    return done;
  },
  /** Have General live on a machine. Only after a confirmDialog. */
  machineGeneral: async (machine: string): Promise<void> => {
    await call<unknown>("machine_general", { machine, confirm_human: true });
    await loadMachines();
  },
  /** Another machine's agents. */
  machineAgents: async (machine: string): Promise<AgentRun[]> =>
    (await callMachine<AgentRun[]>(machine, "machine_op", { machine, name: "agents", args: {} }))
      .map((r) => ({ ...r, repo: machineRepo(machine, r.repo) })),
  /** `agent` null lets the agent settings pick the subscription (#90). */
  agentStart: (repo: string, lane: string, task: string, agent: string | null, model: string | null,
    opts: { scope?: string[]; exclusive?: boolean; issue?: string | null; effort?: string | null; preset?: string | null;
      /** Outside the sandbox, this run only. Only after a confirmDialog. */
      withoutSandbox?: boolean } = {}) =>
    call<AgentRun>("agent_start", {
      repo, lane, task, agent, model, scope: opts.scope ?? [], exclusive: opts.exclusive ?? false, issue: opts.issue ?? null,
      effort: opts.effort ?? null, preset: opts.preset ?? null,
      ...(opts.withoutSandbox ? { withoutSandbox: true, confirmHuman: true } : {}),
    }),
  /** Queue an agent behind the lane's running one (#80); also `pons_agent_start queue=true`. */
  agentQueueStart: (repo: string, lane: string, task: string, agent: string | null, model: string | null,
    opts: { role?: string | null; tier?: string | null; continueOnFailure?: boolean } = {}) =>
    call<AgentStartResult>("agent_start", {
      repo, lane, task, agent, model, scope: [], exclusive: false, issue: null, queue: true,
      role: opts.role ?? null, tier: opts.tier ?? null, continueOnFailure: opts.continueOnFailure ?? false,
    }),
  // A lane's agent queue (#80); also MCP tools (pons_agent_queue, pons_agent_unqueue).
  agentQueue: (repo: string, lane: string, resume = false) => call<AgentQueue>("agent_queue", { repo, lane, resume }),
  agentUnqueue: (repo: string, lane: string, id: string) => call<AgentQueue>("agent_unqueue", { repo, lane, id }),
  /** The repo's task tree (#79), newest root first; `pons task tree`. */
  taskTree: (repo: string) => call<TaskView[]>("task_tree", { repo }),
  agentLog: (repo: string, lane: string) => call<AgentLog>("agent_log", { repo, lane }),
  /** This computer's, or those of the machine `repo` is on. */
  agentOptions: (repo?: string) => call<AgentOptions>("agent_options", onMachineOf(repo)),
  /** What this computer still needs to run chats (L118). `force` asks the agent CLIs again. */
  agentSetup: (force = false) => call<AgentSetup>("agent_setup", { force }),
  /** Saves the whole Settings › Agents form (validated by the backend). */
  agentConfigSave: (settings: AgentSettings) => call<AgentSettings>("agent_config_save", { settings }),
  agentStop: (repo: string, lane: string) => call<AgentRun>("agent_stop", { repo, lane }),
  // A lane agent's chat (#67); also MCP tools (pons_agent_send, pons_agent_chat_log).
  agentChatLog: (repo: string, lane: string, opts: { since?: number; limit?: number; waitMs?: number } = {}) =>
    call<AgentChatLog>("agent_chat_log", {
      repo, lane, since: opts.since ?? null, limit: opts.limit ?? null, waitMs: opts.waitMs ?? null,
    }),
  agentSend: (repo: string, lane: string, text: string, extras: SendExtras = {}) =>
    call<AgentSent>("agent_send", {
      repo, lane, text, model: extras.model ?? null, effort: extras.effort ?? null, attachments: extras.attachments ?? [],
    }),

  // The repo's main chat. Each is also an MCP tool (pons_chat_*).
  /** `decisionsRev`: the decisions' revision shown, so a wait returns as soon
   * as they change, even between two polls (decision-sync). */
  chatLog: (repo: string, opts: { since?: number; limit?: number; waitMs?: number; decisionsRev?: number } = {}) =>
    request<ChatLog>(repo, "chat_log", {
      ...(opts.since !== undefined ? { since: opts.since } : {}),
      ...(opts.limit !== undefined ? { limit: opts.limit } : {}),
      ...(opts.waitMs !== undefined ? { wait_ms: opts.waitMs } : {}),
      ...(opts.decisionsRev !== undefined ? { decisions_rev: opts.decisionsRev } : {}),
    }),
  /** Opens the chat's session (creating it if needed) without starting the agent (#128). */
  chatOpen: async (repo: string, opts: { limit?: number } = {}): Promise<ChatOpened> => {
    const params = opts.limit !== undefined ? { limit: opts.limit } : {};
    try {
      return await request<ChatOpened>(repo, "chat_open", params);
    } catch (err) {
      // A daemon older than #128 has no chat_open; its chat was lazy anyway.
      if (!/unknown variant/i.test(errorText(err))) throw err;
      return { ...(await request<ChatLog>(repo, "chat_log", params)), created: false };
    }
  },
  chatStatus: (repo: string) => request<ChatStatus>(repo, "chat_status"),
  chatSend: (repo: string, text: string, extras: SendExtras = {}) =>
    request<ChatSent>(repo, "chat_send", {
      text,
      ...(extras.subscription ? { subscription: extras.subscription } : {}),
      ...(extras.model ? { model: extras.model } : {}),
      ...(extras.effort !== undefined ? { effort: extras.effort } : {}),
      ...(extras.attachments?.length ? { attachments: extras.attachments } : {}),
    }),
  /** A sent image attachment as a data: URL (the transcript's preview, #156); only for projects on this computer. */
  attachmentPreview: (repo: string, path: string) => callHere<string>(repo, "chat_attachment_preview", { path }),
  /** A file sent to the main chat, whole, from the machine that has it. */
  chatAttachment: (repo: string, message: number, index: number) =>
    request<ChatAttachmentData>(repo, "chat_attachment", { message, index, full: true }),
  /** The system file picker (chat attachments); [] when cancelled. */
  pickFiles: (title: string | null = null) => call<string[]>("pick_files", { title }),
  /** `background` also stops the chat's background tasks (#163). */
  chatStop: (repo: string, clearQueue = false, background = false) =>
    request<ChatStatus>(repo, "chat_stop", {
      ...(clearQueue ? { clear_queue: true } : {}),
      ...(background ? { background: true } : {}),
    }),
  /** Take back a queued message (#183; `pons_chat_unsend`); refused once a turn has it. Only on the person's click. */
  chatUnsend: (repo: string, id: number) => request<ChatUnsent>(repo, "chat_unsend", { id }),
  /** Starts a new session; only after a confirmDialog. */
  chatReset: (repo: string) => request<ChatStatus>(repo, "chat_reset"),
  /** The owner's choice of approval mode (#144); "full" only after a confirmDialog. */
  chatMode: (repo: string, mode: ApprovalMode | "default") => request<ChatStatus>(repo, "chat_mode", { mode }),
  /** Stop the general chat's watches (L112): one (`id`), some repos, or all. */
  generalUnwatch: (repo: string, opts: { id?: number; repos?: string[]; all?: boolean }) =>
    request<GeneralWatch[]>(repo, "general_unwatch", opts),
  /** A chat's decisions (L116): the open ones, with `all` the latest closed ones too. */
  decisions: (repo: string, all = false) => request<Decision[]>(repo, "chat_decisions", all ? { all: true } : {}),
  /** Explicit choices close the decision. Clarifications leave it open. */
  decisionAnswer: (repo: string, id: number, choice: DecisionResponse) =>
    request<ChatSent & { decision: Decision }>(repo, "chat_decision_answer", { id, ...choice }),
  /** Only on the person's click; nothing is sent. */
  decisionDismiss: (repo: string, id: number) => request<Decision>(repo, "chat_decision_dismiss", { id }),
  /** Save the secret a request (L120) asks for: the value goes once, to the keychain of the chat's computer. Only on
   * the person's click. */
  chatSecretFill: (repo: string, fill: SecretFillInput) =>
    request<SecretAnswered>(repo, "chat_secret_fill", { ...fill }),
  chatSecretDecline: (repo: string, id: number) => request<SecretAnswered>(repo, "chat_secret_decline", { id }),
  chatSecretDelete: (repo: string, id: number) => request<SecretAnswered>(repo, "chat_secret_delete", { id }),
  /** Dismiss a connector sign-in card (L143). Only on the owner's own computer. */
  chatConnectorDecline: (repo: string, id: number) => request<ConnectorRequest>(repo, "chat_connector_decline", { id }),
  chatApprovals: (repo: string, all = false) =>
    request<ChatApproval[]>(repo, "chat_approvals", all ? { all: true } : {}),
  /** What waits for the owner in every project (L119), here or on another machine. Read only. */
  generalWaiting: async (machine: string | null = null): Promise<ProjectWaiting[]> =>
    machine
      ? machineWaiting(machine, await request<unknown>(machineRepo(machine, GENERAL), "general_waiting"))
      : request<ProjectWaiting[]>(GENERAL_CHAT, "general_waiting"),
  /** A person's answer to an approval (only on their click). `askedAt`: the `created_at` of the one they saw. */
  chatAnswer: (repo: string, id: number, allow: boolean, always = false, askedAt?: number) =>
    request<ChatApproval>(repo, "chat_answer", { id, allow, ...(always ? { always: true } : {}), ...(askedAt ? { asked_at: askedAt } : {}) }),
  /** Run a shell command as the person (`!`, Run here; #147): repo root, or the lane's agent chat. Only on their action. */
  chatRun: (repo: string, command: string, lane: string | null = null) =>
    request<ShellCommand>(repo, "chat_run", { command, ...(lane ? { lane } : {}) }),
  chatRunStop: (repo: string, id: number, lane: string | null = null) =>
    request<ShellCommand>(repo, "chat_run_stop", { id, ...(lane ? { lane } : {}) }),
  chatRunOutput: (repo: string, id: number, lane: string | null = null) =>
    request<ShellOutput>(repo, "chat_run_output", { id, ...(lane ? { lane } : {}) }),
  /** Stop one of the chat's background commands (L136 part 2b) by task id (or its call's id): Claude Code is asked
   * to stop it, and it shows `stopping` until it ends. The turn keeps going. Only on the person's click. */
  chatTaskStop: (repo: string, id: string) =>
    request<{ task: ChatBackgroundTask; already: boolean }>(repo, "chat_task_stop", { id }),
  /** Open the person's terminal app in `dir` with `command` typed and run (desktop only). */
  openInTerminal: (repo: string, dir: string, command: string, app: TerminalApp) =>
    callHere<void>(repo, "open_in_terminal", { dir, command, app }),

  // Queued exit (#129); MCP tools pons_exit_queue / pons_exit_cancel / pons_exit_status / pons_deploy.
  exitStatus: (repo: string) => request<ExitState | null>(repo, "exit_status"),
  /** Only on the person's click, after a confirmDialog. */
  exitQueue: (repo: string) => request<ExitState>(repo, "exit_queue", {}),
  /** Cancel a waiting exit, or dismiss one that ended (returns null). */
  exitCancel: (repo: string) => request<ExitState | null>(repo, "exit_cancel"),
  deploy: (repo: string) => request<DeploySettings>(repo, "deploy", {}),
  /** null clears it. */
  deploySet: (repo: string, command: string | null) =>
    request<DeploySettings>(repo, "deploy", command === null ? { clear: true } : { set: command }),
  /** The owner's answers to a question (AskUserQuestion, #157), only on their Submit; null dismisses it. */
  chatReply: (repo: string, id: number, answers: Record<string, string> | null, askedAt?: number) =>
    request<ChatApproval>(repo, "chat_answer", { id, ...(answers ? { allow: true, answers } : { allow: false }), ...(askedAt ? { asked_at: askedAt } : {}) }),

  // App-only UI state and agent setup (not repository actions, so no MCP tools).
  tourState: () => call<{ version: string; state: TourState | null }>("tour_state_get"),
  tourStateSet: (state: TourState) => call<void>("tour_state_set", { state }),
  mcpStatus: () => call<McpStatus>("mcp_status"),
  /** Runs `claude|codex mcp add …`. Only call from a click; show the output. */
  mcpRegister: (agent: "claude" | "codex") => call<McpRegisterOutcome>("mcp_register", { agent }),

  // The command line tools bundled in Pons.app (app setup; the service
  // actions match `pons daemon install --ponsd` / `pons daemon restart`).
  cliToolsStatus: () => call<CliToolsStatus>("cli_tools_status"),
  /** Link `pons` onto PATH into the app. `replace` only after a confirmDialog. */
  cliToolsInstall: (replace = false) => call<CliLinkOutcome>("cli_tools_install", { replace }),
  /** Remove the links into Pons.app and the PATH line Install added. */
  cliToolsUninstall: () => call<CliUninstallOutcome>("cli_tools_uninstall"),
  daemonServiceInstall: () => call<{ message: string }>("daemon_service_install"),
  daemonServiceRestart: () => call<{ message: string }>("daemon_service_restart"),

  // Remote access (`pons remote status`, `pons daemon serve-remote`).
  remoteAccessStatus: () => call<RemoteAccessStatus>("remote_access_status"),
  /** Only after a confirmDialog: restarts the background service. */
  remoteAccessSet: (mode: "off" | "tailscale" | "cloudflare") => call<RemoteAccessChange>("remote_access_set", { mode }),
  /** Read-only: `tailscale status --json` on this Mac. */
  tailscaleState: () => call<TailscaleState>("tailscale_state"),
  /** Opens the Tailscale app (on a click). */
  tailscaleOpen: () => call<void>("tailscale_open"),
};

export function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return JSON.stringify(err);
}

export function actorLabel(actor: Actor | string | null | undefined): string {
  if (!actor) return "unknown";
  if (typeof actor === "string") return actor.replace(/^(human|agent):/, "");
  return actor.model ? `${actor.name} · ${actor.model}` : actor.name;
}

export function isAgent(actor: Actor | string | null | undefined): boolean {
  if (!actor) return false;
  return typeof actor === "string" ? actor.startsWith("agent:") : actor.kind === "agent";
}

export const short = (id: string | null | undefined, n = 8) => (id ?? "").slice(0, n);

export function timeAgo(unixSeconds: number): string {
  const s = Math.max(0, Date.now() / 1000 - unixSeconds);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

/** "$0.42, 38k tokens, 6 min" (a `+` after the cost when some runs reported tokens only). */
/** "tester · tier fast" for a run's (or queued agent's) step (#80), or "". */
export function stepLabel(r: { role?: string | null; tier?: string | null }): string {
  return [r.role, r.tier ? `tier ${r.tier}` : null].filter(Boolean).join(" · ");
}

export function costLine(t: RunTotals | null | undefined): string {
  if (!t || !t.runs) return "no agent runs";
  const parts: string[] = [];
  // cost_usd is Claude Code's estimate at API prices, not a subscription charge.
  if (t.cost_usd !== null) parts.push(`est. $${t.cost_usd.toFixed(2)}${t.runs_without_cost ? "+" : ""}`);
  parts.push(`${tokens(t.total_tokens)} tokens`);
  parts.push(duration(t.duration_ms));
  return parts.join(", ");
}

export function tokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1000) return `${Math.round(n / 1000)}k`;
  return String(n);
}

export function duration(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.round(s / 60)} min`;
  return `${(s / 3600).toFixed(1)} h`;
}

/** Split "a, b\nc" into globs or labels. */
export function splitList(text: string): string[] {
  return text.split(/[,\n]/).map((s) => s.trim()).filter(Boolean);
}

export function slug(text: string): string {
  return (
    text
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .split("-")
      .slice(0, 4)
      .join("-") || "task"
  ).slice(0, 40);
}

/** A connected cloud host (`pons cloud status`). */
export interface CloudHostStatus {
  name: string;
  url: string;
  cf_access: boolean;
  added_at: number;
  reachable: boolean;
  version?: string;
  protocol?: number;
  whoami?: { id: string; name: string; scope: string; principal: unknown; role: string; effective: string };
  error?: string;
}

/** A repo on a cloud host (its `pons repos list`). */
export interface CloudRepo {
  name: string;
  path: string;
  added_at: number;
  remote?: string;
  remote_url?: string;
}
