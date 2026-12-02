import type { PonsClient } from "./client";
import type {
  AgentLog,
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

export interface RemoteOptions {
  /** Who creates lanes from this device, `human:<name>`. Default `human:remote`. */
  actor?: string;
  /**
   * Extra headers on every request, e.g. Cloudflare Access service-token
   * headers (`CF-Access-Client-Id`, `CF-Access-Client-Secret`).
   */
  headers?: Record<string, string>;
  /** Override `fetch` (tests, React Native polyfills). */
  fetch?: typeof fetch;
}

/** An error from the remote transport; `status` is the HTTP status (401, 403, 429...). */
export class RemoteError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
    this.name = "RemoteError";
  }
}

interface ReplyBody {
  result?: unknown;
  error?: string;
}

/**
 * A client for a user's daemon over M5's remote transport: `ponsd` serving
 * HTTP (`pons daemon serve-remote`), usually behind Cloudflare Tunnel.
 * `token` is a device token from `pons remote token create`.
 *
 * Methods map to pons-api Requests the same way `api` in
 * apps/desktop/src/api.ts does: plain Requests go to `POST /v1/rpc`, and
 * the helpers the desktop runs in its own process (checks, agents) go to
 * `POST /v1/op/<name>`, which runs them in the daemon's process.
 */
export function remoteClient(baseUrl: string, token: string, options: RemoteOptions = {}): PonsClient {
  const base = baseUrl.replace(/\/+$/, "");
  const doFetch = options.fetch ?? fetch;
  const actor = options.actor ?? "human:remote";
  let nextId = 1;

  async function post<T>(path: string, body: unknown): Promise<T> {
    const res = await doFetch(`${base}${path}`, {
      method: "POST",
      headers: { ...options.headers, "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify(body),
    });
    let reply: ReplyBody;
    try {
      reply = (await res.json()) as ReplyBody;
    } catch {
      throw new RemoteError(`ponsd replied ${res.status} without JSON`, res.status);
    }
    if (!res.ok) throw new RemoteError(reply.error ?? `HTTP ${res.status}`, res.status);
    if (reply.error !== undefined) throw new RemoteError(reply.error, res.status);
    return reply.result as T;
  }

  /** A pons-api `Request`, as on the Unix socket. */
  const request = <T>(repo: string, method: string, params?: Record<string, unknown>): Promise<T> =>
    post<T>("/v1/rpc", params === undefined ? { id: nextId++, repo, method } : { id: nextId++, repo, method, params });

  const op = <T>(name: string, args: Record<string, unknown> = {}): Promise<T> => post<T>(`/v1/op/${name}`, args);

  return {
    repos: () => op<RepoEntry[]>("repos"),
    remote: (repo) => request<RemoteStatus>(repo, "authority", { set: null, remote: null }),
    lanes: (repo) => request<LaneView[]>(repo, "lanes"),
    review: (repo, lane) => request<Review>(repo, "review", { lane }),
    laneNew: (repo, name, intent) => request<LaneView>(repo, "lane_new", { name, intent, actor, thread: null }),
    sync: (repo, lane) => request<SyncOutcome>(repo, "sync", { lane }),
    test: (repo, lane) => op<TestOutcome>("test", { repo, lane }),
    land: (repo, lane) => request<LandOutcome>(repo, "land", { lane }),
    landTested: (repo, lane) => op<TestedLanding>("land_tested", { repo, lane }),
    log: (repo, limit = 100) => request<Landing[]>(repo, "log", { limit }),
    agents: (repo) => op<AgentRun[]>("agents", { repo }),
    agentLog: (repo, lane) => op<AgentLog>("agent_log", { repo, lane }),
    agentStop: (repo, lane) => op<AgentRun>("agent_stop", { repo, lane }),
    agentStart: (repo, lane, task, agent, model) =>
      op<AgentRun>("agent_start", { repo, lane, task, agent, model: model ?? null }),
  };
}

/** `GET /v1/health` (no token needed): the daemon's name, version and protocol. */
export async function remoteHealth(
  baseUrl: string,
  options: Pick<RemoteOptions, "headers" | "fetch"> = {},
): Promise<{ name: string; version: string; protocol: number }> {
  const doFetch = options.fetch ?? fetch;
  const res = await doFetch(`${baseUrl.replace(/\/+$/, "")}/v1/health`, { headers: options.headers });
  if (!res.ok) throw new RemoteError(`HTTP ${res.status}`, res.status);
  return (await res.json()) as { name: string; version: string; protocol: number };
}
