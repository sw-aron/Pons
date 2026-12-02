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
  trunk_commit_id: string;
  stats: { path: string; added: number | null; deleted: number | null }[];
  diff: string;
  diff_truncated: boolean;
  checks: CheckResult[];
  configured_checks: string[];
  require_checks: boolean;
  ready: boolean;
  blockers: string[];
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
