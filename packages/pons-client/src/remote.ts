import { describeEvidence, type ThreadEvidence } from "./threadEvidence";
import type { PonsClient } from "./client";
import { GENERAL_CHAT } from "./types";
import type {
  AgentChatLog,
  ChatAgentOptions,
  GithubAppStatus,
  AgentLog,
  AgentRun,
  AgentSent,
  Approval,
  ChatApproval,
  ChatEnded,
  ChatLog,
  ChatThread,
  ThreadApproval,
  ThreadWaiting,
  ThreadWorker,
  ChatOpened,
  ChatSent,
  ChatUnsent,
  ChatAttachmentData,
  ChatSession,
  ChatSessionView,
  ChatStatus,
  CostReport,
  ExitState,
  HandoffNote,
  Issue,
  LandOutcome,
  Landing,
  LaneView,
  NotifyKindSetting,
  DeviceList,
  PairedDevice,
  PairedDeviceList,
  PushDevice,
  RemovedDevice,
  QueueEntry,
  RemoteStatus,
  RepoEntry,
  Review,
  ShellCommand,
  ShellOutput,
  ChatTaskStopped,
  SyncOutcome,
  TestOutcome,
  TestedLanding,
  WhoAmI,
  Decision,
  DecisionSent,
  SecretAnswered,
  SecretRequest,
  GeneralWatch,
  StorageSummary,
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
    return send<T>(path, {
      method: "POST",
      headers: { ...options.headers, "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify(body),
    });
  }

  async function send<T>(path: string, init: RequestInit): Promise<T> {
    let res: Response;
    try {
      res = await doFetch(`${base}${path}`, init);
    } catch (e) {
      throw new RemoteError(`can't reach ${base}: ${e instanceof Error ? e.message : String(e)}`, 0);
    }
    let reply: ReplyBody;
    try {
      reply = (await res.json()) as ReplyBody;
    } catch {
      throw new RemoteError(`ponsd replied ${res.status} without JSON`, res.status);
    }
    if (!res.ok) throw new RemoteError(reply.error ?? `HTTP ${res.status}`, res.status);
    if (reply.error !== undefined) throw new RemoteError(reply.error, res.status);
    return (reply.result === undefined ? reply : reply.result) as T;
  }

  /** A pons-api `Request`, as on the Unix socket. */
  const request = <T>(repo: string, method: string, params?: Record<string, unknown>): Promise<T> =>
    post<T>("/v1/rpc", params === undefined ? { id: nextId++, repo, method } : { id: nextId++, repo, method, params });

  const op = <T>(name: string, args: Record<string, unknown> = {}): Promise<T> => post<T>(`/v1/op/${name}`, args);
  const defined = (o: Record<string, unknown>) =>
    Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined && v !== null));

  // Never fall back to an id-only answer. A reset can reuse a local id.
  const approvalRef = ({ id, created_at }: Pick<ChatApproval, "id" | "created_at">) => {
    if (!Number.isSafeInteger(id) || id < 1 || !Number.isSafeInteger(created_at) || created_at < 1) {
      throw new Error("Refresh the request before answering.");
    }
    return { id, asked_at: created_at };
  };

  // Thread ids never enter the envelope's repository field, including
  // after connecting a repo. Retry ids belong to the originating composer.
  const thread = <T>(operation: Record<string, unknown>) =>
    request<T>("", "chat_threads", { operation });

  // A visible card belongs to one paired session. Never reconstruct a
  // destination from a project, thread title, or the currently selected host.
  const issued = new WeakSet<ThreadApproval>();
  const reviewed = new WeakSet<ThreadApproval>();
  const waiting = async (thread_id: string): Promise<ThreadWaiting> => {
    const result = await thread<ThreadWaiting>({ op: "waiting", thread_id });
    if (result.thread_id !== thread_id) throw new Error("Host returned a different conversation");
    const approvals = result.approvals.map(row => {
      if (!Number.isSafeInteger(row.id) || row.id <= 0 || !/^[a-f0-9]{64}$/.test(row.receipt)) {
        throw new Error("Invalid conversation request");
      }
      const card = Object.freeze({ ...row, thread_id, status: "pending" as const });
      issued.add(card);
      return card;
    });
    return { ...result, approvals };
  };
  const requireCard = (card: ThreadApproval) => {
    if (!issued.has(card)) throw new Error("Refresh requests on the originating host");
  };

  const stoppable = new WeakSet<ThreadWorker>();
  const workers = async (thread_id: string): Promise<ThreadWorker[]> => {
    if (!thread_id) throw new Error("Missing worker conversation");
    const view = await thread<{ thread_id: string; workers: ThreadWorker[] }>({ op: "snapshot", thread_id });
    if (view.thread_id !== thread_id || !Array.isArray(view.workers)) throw new Error("Invalid worker snapshot");
    return view.workers.map(({ worker_id, lane, running, exit_code }) => {
      if (typeof worker_id !== "string" || !/^[a-f0-9]{64}$/.test(worker_id) ||
          typeof lane !== "string" || !lane || typeof running !== "boolean" ||
          !(exit_code === null || Number.isInteger(exit_code))) throw new Error("Invalid worker status");
      const row = Object.freeze({ thread_id, worker_id, lane, running, exit_code });
      if (running) stoppable.add(row);
      return row;
    });
  };
  return {
    threads: {
      async checkpoint(thread_id) {
        const reply = await thread<ThreadEvidence>({ op: "checkpoint", thread_id });
        const { held, at, lines } = describeEvidence(thread_id, reply);
        return { held, at, lines };
      },
      workers,
      async projectWorkers(repo) {
        if (!repo || repo === GENERAL_CHAT) return [];
        const catalog = await thread<ChatThread[]>({ op: "list" });
        const routes = catalog.filter(t => t.legacy_route === repo);
        const route = routes[0];
        if (routes.length !== 1 || route.archived || route.repo !== repo || !route.thread_id) return [];
        const { thread_id } = route;
        return workers(thread_id);
      },
      async stopWorker(worker) {
        if (!stoppable.delete(worker)) throw new Error("Refresh workers on the originating host");
        const { thread_id, worker_id } = worker;
        const reply = await thread<{ thread_id: string; worker_id: string; running: boolean }>({
          op: "stop_worker", thread_id, worker_id,
        });
        if (reply.thread_id !== thread_id || reply.worker_id !== worker_id || reply.running !== false) {
          throw new Error("Worker stop unconfirmed");
        }
      },
      waiting,
      review: async card => {
        requireCard(card);
        const { thread_id, id, receipt } = card;
        const opened = await thread<{ thread: ChatThread; log: ChatLog }>({
          op: "open", thread_id, since: Number.MAX_SAFE_INTEGER,
        });
        const full = opened.log.status.approvals?.find(a =>
          a.id === id && a.created_at === card.created_at && a.status === "pending");
        if (opened.thread.thread_id !== thread_id || !full ||
            !(await waiting(thread_id)).approvals.some(a => a.receipt === receipt && a.can_allow)) {
          throw new Error("Request changed. Refresh this conversation.");
        }
        reviewed.add(card);
        return full.input;
      },
      answer: async (card, allow, answers) => {
        requireCard(card);
        if (allow && (!card.can_allow || (card.category !== "question" && !reviewed.has(card)))) {
          throw new Error("Review this request in its conversation first");
        }
        const { thread_id, id, receipt } = card;
        const result = await thread<{ thread_id: string; id: number; status: string }>({
          op: "answer", thread_id, id, receipt, allow, answers,
        });
        if (result.thread_id !== thread_id || result.id !== id || result.status !== (allow ? "allowed" : "denied")) {
          throw new Error("Unexpected reply. Refresh this conversation.");
        }
        issued.delete(card);
      },
      list: () => thread<ChatThread[]>({ op: "list" }),
      create: (request_id, options) => thread<ChatThread>({ op: "create", request_id, message: options?.message, repo: options?.repo }),
      open: async (thread_id, since) => {
        const result = await thread<{ thread: ChatThread; log: ChatLog }>({ op: "open", thread_id, since });
        if (result.thread.thread_id !== thread_id) throw new Error("Host returned a different conversation");
        return result;
      },
      send: (thread_id, request_id, message) => thread<{ message_id: number }>({ op: "send", thread_id, request_id, message }),
      stop: (thread_id) => thread<ChatStatus>({ op: "stop", thread_id }),
      rename: (thread_id, title) => thread<ChatThread>({ op: "rename", thread_id, title }),
      connect: (thread_id, repo) => thread<ChatThread>({ op: "connect", thread_id, repo }),
      archive: (thread_id) => thread<ChatThread>({ op: "archive", thread_id }),
      restore: (thread_id) => thread<ChatThread>({ op: "restore", thread_id }),
    },
    repos: () => op<RepoEntry[]>("repos"),
    remote: (repo) => request<RemoteStatus>(repo, "authority", { set: null, remote: null }),
    storage: (repo) => request<StorageSummary>(repo, "storage", {}),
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
      op<AgentRun>("agent_start", { repo, lane, task, agent: agent ?? null, model: model ?? null }),
    laneDescribe: (repo, lane, intent) => request<LaneView>(repo, "lane_describe", { lane, intent }),
    laneRemove: (repo, lane) => request<unknown>(repo, "lane_remove", { lane }),
    // The host records the approver as `human:<this device>`.
    approve: (repo, lane, review) =>
      request<Approval>(repo, "approve", {
        lane,
        actor,
        ...(review?.tree_id ? { version: { tree_id: review.tree_id, parent_id: review.base_commit_id } } : {}),
      }),
    note: (repo, lane) => request<HandoffNote | null>(repo, "note", { lane }),
    queue: (repo) => request<QueueEntry[]>(repo, "queue_list"),
    queueAdd: (repo, lanes) => request<QueueEntry[]>(repo, "queue_add", { lanes }),
    queueRemove: (repo, lane) => request<QueueEntry[]>(repo, "queue_remove", { lane }),
    cost: (repo, lane = null, sinceDays = null) => request<CostReport>(repo, "cost", { lane, since_days: sinceDays }),

    agentChatLog: (repo, lane, opts = {}) =>
      op<AgentChatLog>("agent_chat_log", { repo, lane, since: opts.since ?? null, limit: opts.limit ?? null }),
    agentSend: (repo, lane, text) => op<AgentSent>("agent_send", { repo, lane, message: text, from: actor }),

    chatLog: (repo, opts = {}) => request<ChatLog>(repo, "chat_log", defined({ since: opts.since, limit: opts.limit })),
    chatOpen: async (repo, opts = {}) => {
      try {
        return await request<ChatOpened>(repo, "chat_open", defined({ limit: opts.limit }));
      } catch (e) {
        // A host older than #128 has no chat_open; its chat was lazy anyway.
        if (!(e instanceof RemoteError) || !/unknown variant/i.test(e.message)) throw e;
        const log = await request<ChatLog>(repo, "chat_log", defined({ limit: opts.limit }));
        return { ...log, created: false };
      }
    },
    chatStatus: (repo) => request<ChatStatus>(repo, "chat_status"),
    // General uses host defaults. Only registered projects have repo overrides.
    chatAgentOptions: (repo) => op<ChatAgentOptions>("agent_options", repo === GENERAL_CHAT ? {} : { repo }),
    chatSend: (repo, text, attachments = [], choice = {}) =>
      request<ChatSent>(repo, "chat_send", { text, from: actor, ...choice, ...(attachments.length ? { attachments } : {}) }),
    chatUnsend: (repo, id) => request<ChatUnsent>(repo, "chat_unsend", { id, by: actor }),
    chatAttachment: (repo, message, index, opts = {}) =>
      request<ChatAttachmentData>(repo, "chat_attachment", defined({ message, index, full: opts.full || undefined, max: opts.max })),
    chatStop: (repo, clearQueue = false, background = false) =>
      request<ChatStatus>(repo, "chat_stop", {
        ...(clearQueue ? { clear_queue: true } : {}),
        ...(background ? { background: true } : {}),
      }),
    chatReset: (repo) => request<ChatStatus>(repo, "chat_reset"),
    chatEnd: (repo) => request<ChatEnded>(repo, "chat_end"),
    exitStatus: (repo) => request<ExitState | null>(repo, "exit_status"),
    exitQueue: (repo) => request<ExitState>(repo, "exit_queue", {}),
    exitCancel: (repo) => request<ExitState | null>(repo, "exit_cancel"),
    chatSessions: (repo) => request<ChatSession[]>(repo, "chat_sessions"),
    chatShow: (repo, id) => request<ChatSessionView>(repo, "chat_show", { id }),
    chatApprovals: (repo, all = false) => request<ChatApproval[]>(repo, "chat_approvals", all ? { all: true } : {}),
    chatAnswer: async (repo, card, allow, always = false) =>
      request<ChatApproval>(repo, "chat_answer", { ...approvalRef(card), allow, ...(always ? { always: true } : {}) }),
    // `!` commands (#147); the host runs them as `human:<this device>`.
    chatRun: (repo, command, lane = null) => request<ShellCommand>(repo, "chat_run", defined({ command, lane, by: actor })),
    chatRunStop: (repo, id, lane = null) => request<ShellCommand>(repo, "chat_run_stop", defined({ id, lane })),
    chatRunOutput: (repo, id, lane = null) => request<ShellOutput>(repo, "chat_run_output", defined({ id, lane })),
    chatTaskStop: (repo, id) => request<ChatTaskStopped>(repo, "chat_task_stop", { id, by: actor }),
    chatMode: (repo, mode) => request<ChatStatus>(repo, "chat_mode", { mode }),
    decisionAnswer: (repo, id, choice) => {
      // Whitelist the wire fields. Never let an older host interpret a
      // clarification as the owner's answer, even for an untyped caller.
      const payload = "clarify" in choice
        ? { clarify: choice.clarify, request_id: choice.request_id }
        : "option" in choice ? { option: choice.option } : { text: choice.text };
      return request<DecisionSent>(repo, "chat_decision_answer", { id, ...payload, expected_rev: choice.expected_rev, by: actor });
    },
    decisionDismiss: (repo, id) => request<Decision>(repo, "chat_decision_dismiss", { id, by: actor }),
    // Secret requests (L120): the value goes to the host once, in this request.
    chatSecrets: (repo) => request<SecretRequest[]>(repo, "chat_secrets", { all: true }),
    chatSecretFill: (repo, fill) =>
      request<SecretAnswered>(repo, "chat_secret_fill", defined({ id: fill.id, value: fill.value, scope: fill.scope, lasts: fill.lasts, by: actor })),
    chatSecretDecline: (repo, id) => request<SecretAnswered>(repo, "chat_secret_decline", { id, by: actor }),
    chatSecretDelete: (repo, id) => request<SecretAnswered>(repo, "chat_secret_delete", { id, by: actor }),
    generalUnwatch: (opts) => request<GeneralWatch[]>(GENERAL_CHAT, "general_unwatch", opts),
    chatReply: async (repo, card, answers) =>
      request<ChatApproval>(repo, "chat_answer", { ...approvalRef(card), ...(answers ? { allow: true, answers } : { allow: false }) }),

    issues: (repo, state) => request<Issue[]>(repo, "issue_list", { state, label: null, milestone: null }),
    issue: (repo, key) => request<Issue>(repo, "issue_show", { issue: key }),
    issueNew: (repo, title, body, labels = []) =>
      request<Issue>(repo, "issue_new", { title, body, labels, milestone: null, assignee: null, author: actor }),
    issueEdit: (repo, key, edit) => request<Issue>(repo, "issue_edit", { issue: key, edit }),
    issueComment: (repo, key, body) => request<Issue>(repo, "issue_comment", { issue: key, body, author: actor }),

    notifyList: () => op<NotifyKindSetting[]>("notify_list"),
    devices: () => op<DeviceList>("devices"),
    notifySet: (kind, enabled) => op<NotifyKindSetting[]>("notify_set", { kind, enabled }),

    githubAppStatus: () => op<GithubAppStatus>("github_app_status"),

    whoami: () => send<WhoAmI>("/v1/whoami", { headers: { ...options.headers, Authorization: `Bearer ${token}` } }),
    pushRegister: (expoToken, platform) => op<PushDevice>("push_register", { expo_token: expoToken, platform }),
    pushUnregister: (expoToken) => op<{ removed: number }>("push_unregister", { expo_token: expoToken }),
    pushDevices: () => op<PushDevice[]>("push_devices"),
    pushTest: () => op<{ sent: number }>("push_test"),

    pairedDevices: () => op<PairedDeviceList>("paired_devices"),
    pairedDeviceRename: (id, name) => op<PairedDevice>("paired_device_rename", { id, name }),
    pairedDeviceScope: (id, scope) => op<PairedDevice>("paired_device_scope", { id, scope }),
    pairedDeviceRemove: (id) => op<RemovedDevice>("paired_device_remove", { id }),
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
