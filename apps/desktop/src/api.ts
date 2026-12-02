// Typed access to the Pons backend. Every call goes through pons-api, the
// same layer the CLI and MCP server use. Outside Tauri (plain `npm run dev`
// in a browser) a small in-memory sample repo answers instead, so the UI can
// be worked on without the app shell.

import { invoke } from "@tauri-apps/api/core";
import { mock } from "./mock";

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
}
export interface RemoteStatus {
  authority: "git" | "local";
  remote: string | null;
  trunk: string;
  trunk_commit_id: string;
  remote_commit_id: string | null;
  ahead: number;
  behind: number;
}
export interface FetchOutcome extends RemoteStatus {
  fast_forwarded: boolean;
  rebased: number;
  diverged: boolean;
  conflict: string | null;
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
  info?: { version: string; repos?: string[] };
}

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function call<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!inTauri) return mock(command, args) as Promise<T>;
  return invoke<T>(command, args);
}

/** A pons-api `Request`, sent to ponsd or run in-process. */
function request<T>(repo: string, method: string, params?: Record<string, unknown>): Promise<T> {
  return call<T>("pons", { repo, request: params === undefined ? { method } : { method, params } });
}

export const api = {
  repos: () => call<RepoEntry[]>("repos"),
  repoAdd: (path: string) => call<RepoEntry>("repo_add", { path }),
  repoInit: (path: string) => call<unknown>("repo_init", { path }),
  repoRemove: (path: string) => call<boolean>("repo_remove", { path }),
  daemon: () => call<DaemonStatus>("daemon_status"),
  assets: () => call<Asset[]>("assets"),
  reveal: (path: string) => call<void>("reveal", { path }),

  lanes: (repo: string) => request<LaneView[]>(repo, "lanes"),
  review: (repo: string, lane: string) => request<Review>(repo, "review", { lane }),
  laneNew: async (repo: string, name: string, intent: string) =>
    request<LaneView>(repo, "lane_new", { name, intent, actor: await call<string>("whoami"), thread: null }),
  describe: (repo: string, lane: string, intent: string) =>
    request<LaneView>(repo, "lane_describe", { lane, intent }),
  laneRemove: (repo: string, lane: string) => request<unknown>(repo, "lane_remove", { lane }),
  sync: (repo: string, lane: string | null) => request<SyncOutcome>(repo, "sync", { lane }),
  land: (repo: string, lane: string) => request<LandOutcome>(repo, "land", { lane }),
  log: (repo: string, limit = 100) => request<Landing[]>(repo, "log", { limit }),
  why: (repo: string, path: string, lane: string | null) =>
    request<WhyOutcome>(repo, "why", { path, line: null, lane }),
  files: (repo: string, lane: string | null) => request<FileList>(repo, "files", { lane }),
  remote: (repo: string) => request<RemoteStatus>(repo, "authority", { set: null, remote: null }),
  setAuthority: (repo: string, set: "git" | "local") => request<RemoteStatus>(repo, "authority", { set, remote: null }),
  fetch: (repo: string) => request<FetchOutcome>(repo, "fetch"),
  push: (repo: string) => request<{ remote: string; pushed: boolean; commit_id: string }>(repo, "push"),
  test: (repo: string, lane: string) => call<TestOutcome>("test", { repo, lane }),
  landTested: (repo: string, lane: string) => call<TestedLanding>("land_tested", { repo, lane }),

  agents: (repo: string | null) => call<AgentRun[]>("agents", { repo }),
  agentStart: (repo: string, lane: string, task: string, agent: string, model: string | null) =>
    call<AgentRun>("agent_start", { repo, lane, task, agent, model }),
  agentLog: (repo: string, lane: string) => call<AgentLog>("agent_log", { repo, lane }),
  agentStop: (repo: string, lane: string) => call<AgentRun>("agent_stop", { repo, lane }),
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
