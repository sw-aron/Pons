import type {
  AgentLog,
  AgentName,
  AgentRun,
  LandOutcome,
  Landing,
  LaneView,
  RemoteStatus,
  RepoEntry,
  Review,
  SyncOutcome,
  TestOutcome,
  TestedLanding,
} from "./types";

/**
 * What an app needs from a Pons backend. Method names and shapes follow
 * `api` in apps/desktop/src/api.ts. `repo` is the repo's path on the host
 * (the key the daemon uses).
 */
export interface PonsClient {
  /** Projects this backend serves. */
  repos(): Promise<RepoEntry[]>;
  remote(repo: string): Promise<RemoteStatus>;

  lanes(repo: string): Promise<LaneView[]>;
  review(repo: string, lane: string): Promise<Review>;
  laneNew(repo: string, name: string, intent: string): Promise<LaneView>;
  /** Move a lane onto the latest trunk. `null` syncs every lane. */
  sync(repo: string, lane: string | null): Promise<SyncOutcome>;
  /** Run the configured checks. */
  test(repo: string, lane: string): Promise<TestOutcome>;
  land(repo: string, lane: string): Promise<LandOutcome>;
  /** Run checks, then land if they all pass. */
  landTested(repo: string, lane: string): Promise<TestedLanding>;
  log(repo: string, limit?: number): Promise<Landing[]>;

  /** Agent runs, for one repo or (null) all of them. */
  agents(repo: string | null): Promise<AgentRun[]>;
  agentLog(repo: string, lane: string): Promise<AgentLog>;
  agentStop(repo: string, lane: string): Promise<AgentRun>;
  agentStart(repo: string, lane: string, task: string, agent: AgentName, model?: string | null): Promise<AgentRun>;
}
