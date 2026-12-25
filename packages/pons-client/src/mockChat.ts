// The sample backend's chats, approvals, issues, queue, cost and settings
// (see mock.ts). In memory; the main chat answers after a short "turn".

import type { PonsClient } from "./client";
import { approvalModeLabel } from "./format";
import { GENERAL_CHAT } from "./types";
import type {
  ChatBackgroundTask,
  AgentChatLog,
  ApprovalMode,
  AgentRun,
  ChatApproval,
  ChatEntry,
  ChatQueued,
  ChatSession,
  ChatStatus,
  CostReport,
  ExitState,
  Issue,
  LaneView,
  NotifyKindSetting,
  PairedDevice,
  PushDevice,
  QueueEntry,
  ShellCommand,
  Decision,
  SecretRequest,
  GeneralWatch,
} from "./types";

type Extras = Pick<
  PonsClient,
  | "agentChatLog"
  | "agentSend"
  | "chatLog"
  | "chatOpen"
  | "chatStatus"
  | "chatSend"
  | "chatUnsend"
  | "chatAttachment"
  | "chatStop"
  | "chatReset"
  | "chatEnd"
  | "chatSessions"
  | "chatShow"
  | "chatApprovals"
  | "chatAnswer"
  | "exitStatus"
  | "exitQueue"
  | "exitCancel"
  | "chatRun"
  | "chatRunStop"
  | "chatRunOutput"
  | "chatTaskStop"
  | "chatMode"
  | "generalUnwatch"
  | "decisionAnswer"
  | "decisionDismiss"
  | "chatSecrets"
  | "chatSecretFill"
  | "chatSecretDecline"
  | "chatSecretDelete"
  | "chatReply"
  | "issues"
  | "issue"
  | "issueNew"
  | "issueEdit"
  | "issueComment"
  | "note"
  | "queue"
  | "queueAdd"
  | "queueRemove"
  | "cost"
  | "notifyList"
  | "notifySet"
  | "githubAppStatus"
  | "whoami"
  | "pushRegister"
  | "pushUnregister"
  | "pushDevices"
  | "pushTest"
  | "pairedDevices"
  | "pairedDeviceRename"
  | "pairedDeviceScope"
  | "pairedDeviceRemove"
>;

interface Ctx {
  repos(): string[];
  lanes(repo: string): LaneView[];
  agentLines(repo: string, lane: string): { run: AgentRun; lines: string[] } | null;
}

const delay = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
const nowSec = () => Math.floor(Date.now() / 1000);

interface ChatState {
  entries: ChatEntry[];
  seq: number;
  turn: number;
  running: { turn: number; started: number; timer: ReturnType<typeof setTimeout> | null } | null;
  queue: ChatQueued[];
  approvals: ChatApproval[];
  session: number;
  sessions: ChatSession[];
  cost: number;
  /** The live process's background tasks (#163). */
  background: ChatBackgroundTask[];
  /** `!` commands (#147): a few lines of output each, then exit 0. */
  shells: Map<number, { command: ShellCommand; output: string; timer: ReturnType<typeof setTimeout> | null }>;
  mode: ApprovalMode | null;
  /** Bytes sent with each message (#199), by message id. */
  files: Map<number, { name: string; mime: string; data: string }[]>;
  /** The general chat's watches (L112). */
  watches: GeneralWatch[];
  /** Decisions for the owner (L116). */
  decisions: Decision[];
  /** Secret requests (L120): names and reasons only; the mock never keeps a value. */
  secrets: SecretRequest[];
}

const DEFAULT_NOTIFY: NotifyKindSetting[] = [
  { kind: "agent_finished", enabled: true, description: "An agent finished (exit code and cost)" },
  { kind: "checks_failed", enabled: true, description: "A check failed on a lane" },
  { kind: "lane_ready", enabled: true, description: "A lane is ready to land (checks pass, nothing blocks it)" },
  { kind: "approval_needed", enabled: true, description: "A lane touches protected paths and needs your approval" },
  { kind: "landed", enabled: true, description: "A lane landed on trunk" },
  { kind: "queue_failed", enabled: true, description: "The landing queue couldn't land a lane" },
  { kind: "task_status", enabled: true, description: "A task's status changed (done, failed, ready for its next step, landed)" },
  { kind: "chat_reply", enabled: true, description: "The main chat replied (phone pushes)" },
  { kind: "chat_approval", enabled: true, description: "The chat or an agent asks you to allow something (phone pushes), or that's about to expire" },
  { kind: "trunk_red", enabled: true, description: "CI failed on trunk after a merge (here or on a paired machine)" },
  { kind: "lanes_overlap", enabled: true, description: "Two lanes change the same lines (whichever lands second will conflict)" },
  { kind: "disk_space", enabled: true, description: "Free space is low, Pons cleaned finished lanes' build output, or agent starts are paused" },
];

export function createMockChats(ctx: Ctx): Extras {
  const chats = new Map<string, ChatState>();
  const issues = new Map<string, Issue[]>();
  const queues = new Map<string, QueueEntry[]>();
  const notify = DEFAULT_NOTIFY.map((k) => ({ ...k }));
  const devices: PushDevice[] = [];
  let paired: PairedDevice[] = [
    { id: "demo", name: "demo", kind: "phone", scope: "admin", created_at: nowSec() - 86400 * 2, purpose: "phone",
      last_seen_at: nowSec(), last_seen_addr: "100.101.42.7", pushes: 0, push_platforms: [], this_device: true },
    { id: "9c2e41aa", name: "mac-mini", kind: "machine", scope: "admin", created_at: nowSec() - 86400 * 9, purpose: "device-runner",
      last_seen_at: nowSec() - 3 * 3600, last_seen_addr: "100.88.3.21", pushes: 0, push_platforms: [] },
    { id: "5fd0b7e3", name: "laptop", kind: "other", scope: "write", created_at: nowSec() - 86400 * 30,
      last_seen_at: null, last_seen_addr: null, pushes: 0, push_platforms: [] },
  ];
  const pairedById = (id: string) => {
    const d = paired.find((x) => x.id === id);
    if (!d) throw new Error(`no token with id or name "${id}"`);
    return d;
  };
  const clarifications = new Map<string, { question: string; seq: number }>();
  let approvalId = 100;

  const add = (c: ChatState, entry: Record<string, unknown>) => {
    const full = { seq: ++c.seq, ts: Date.now(), turn: c.running?.turn, ...entry } as unknown as ChatEntry;
    c.entries.push(full);
    return full;
  };

  function chat(repo: string): ChatState {
    let c = chats.get(repo);
    if (c) return c;
    c = { entries: [], seq: 0, turn: 0, running: null, queue: [], approvals: [], session: 2, sessions: [], cost: 0.84,
      background: [{ id: "b1", description: "Start Metro from the main checkout", task_type: "local_bash", started_at: Date.now() - 6 * 60_000 }],
      shells: new Map(), mode: null, files: new Map(), watches: [], decisions: [], secrets: [] };
    // The general chat (L112) isn't a repo: it starts empty.
    if (repo === GENERAL_CHAT) {
      c.background = [];
      c.session = 1;
      c.cost = 0;
      chats.set(repo, c);
      return c;
    }
    const t = Date.now() - 3600_000;
    const name = repo.split("/").pop();
    c.sessions.push({
      id: 1, session_id: "s-1", started_at: t - 86400_000, ended_at: t - 80000_000, ended_by: "human:you", turns: 6,
      cost_usd: 1.92, lanes: ["parser-edge"], summary: "Fixed the parser's empty-input edge case and landed it. Next: the auth refresh race.",
    });
    c.turn = 1;
    c.running = { turn: 1, started: t, timer: null };
    add(c, { kind: "user", text: `What's left before we can cut a release of ${name}?`, from: "human:you", ts: t });
    add(c, { kind: "turn_start", messages: [1], session_id: "s-2", resumed: false, ts: t + 500 });
    add(c, { kind: "tool_call", id: "t1", name: "mcp__pons__pons_lanes", input: {}, ts: t + 2000 });
    add(c, { kind: "tool_result", id: "t1", name: "mcp__pons__pons_lanes", is_error: false, text: "3 lanes", truncated: false, ts: t + 2500 });
    add(c, {
      kind: "assistant",
      ts: t + 9000,
      text:
        "Two lanes are open:\n\n- **auth-refresh**: the token refresh race. Claude finished; checks pass, but it touches `src/auth/` (protected), so it needs your approval.\n- **parser-edge**: Codex is still working.\n\nOnce auth-refresh lands, I'd cut the release.",
    });
    add(c, {
      kind: "turn_end", exit_code: 0, stopped: false, duration_ms: 9500, ts: t + 9500,
      usage: { input_tokens: 4200, output_tokens: 380, cache_read_tokens: 0, cache_write_tokens: 0, cost_usd: 0.12, num_turns: 2 },
    });
    add(c, { kind: "user", text: "How do I check the release build myself?", from: "human:you", ts: t + 60_000 });
    add(c, { kind: "turn_start", messages: [c.seq], session_id: "s-2", resumed: true, ts: t + 60_500 });
    add(c, {
      kind: "assistant",
      ts: t + 64_000,
      text: "Run the checks and the release build from the repo root:\n\n```sh\nnpm test && npm run build\n```\n\nBoth should end without errors.",
    });
    add(c, {
      kind: "turn_end", exit_code: 0, stopped: false, duration_ms: 4000, ts: t + 64_500,
      usage: { input_tokens: 900, output_tokens: 60, cache_read_tokens: 0, cache_write_tokens: 0, cost_usd: 0.02, num_turns: 1 },
    });
    c.turn = 2;
    c.running = null;
    // One pending approval, from the lane agent, so the inbox has something.
    const lane = ctx.lanes(repo)[0]?.name ?? "auth-refresh";
    const ap: ChatApproval = {
      id: ++approvalId, category: "tool", tool: "Bash", input: { command: "npm test -- auth" },
      summary: "Run `npm test -- auth`", requester: "agent", lane, actor: "agent:claude@claude-opus-5-5",
      created_at: Date.now() - 120_000, expires_at: Date.now() + 1800_000, status: "pending",
    };
    if (repo === ctx.repos()[0]) {
      // Two decisions left for the owner (L116).
      c.decisions.push(
        {
          id: 1, question: "Should we cut the release before parser-edge lands?", state: "open", created_at: t + 9000,
          options: [{ label: "Release now" }, { label: "Wait for parser-edge", description: "About an hour" }],
          recommended: "Release now", reason: "it's a small fix and can go in the next one",
        },
        {
          id: 2, question: "Should old tokens keep working after the refresh fix?", state: "open", created_at: t + 64_000,
          options: [{ label: "Yes, for a week" }, { label: "No" }], recommended: "Yes, for a week",
        },
      );
      // A secret the chat asked for (L120).
      const sr: SecretRequest = {
        id: 1, name: "STRIPE_TEST_KEY", reason: "Run the payment tests against Stripe's test mode", repo, scope: "chat",
        status: "open", asked_by: "agent:main-chat@claude-opus-5-5", created_at: t + 65_000, expires_at: Date.now() + 86_400_000,
      };
      c.secrets.push(sr);
      add(c, { kind: "secret_request", id: sr.id, name: sr.name, reason: sr.reason, scope: sr.scope, asked_by: sr.asked_by, ts: sr.created_at });
      c.approvals.push(ap);
      add(c, { kind: "approval_request", id: ap.id, category: ap.category, tool: ap.tool, input: ap.input, summary: ap.summary, requester: ap.requester, lane: ap.lane, ts: ap.created_at });
      // And a question from the chat (AskUserQuestion, #157).
      const q: ChatApproval = {
        id: ++approvalId, category: "question", tool: "AskUserQuestion",
        input: {
          questions: [
            { question: "Cut the release after auth-refresh lands?", header: "Release", multiSelect: false,
              options: [{ label: "Yes, cut 0.3.0", description: "Tag and publish right after landing" }, { label: "Wait", description: "Hold until parser-edge lands too" }] },
            { question: "Which notes go in the changelog?", header: "Changelog", multiSelect: true,
              options: [{ label: "Auth fix", description: "" }, { label: "Parser fix", description: "" }, { label: "Docs", description: "" }] },
          ],
        },
        summary: "ask: Cut the release after auth-refresh lands? (and 1 more)", requester: "chat",
        created_at: Date.now() - 30_000, expires_at: Date.now() + 1800_000, status: "pending",
      };
      c.approvals.push(q);
      add(c, { kind: "approval_request", id: q.id, category: q.category, tool: q.tool, input: q.input, summary: q.summary, requester: q.requester, lane: null, ts: q.created_at });
    }
    chats.set(repo, c);
    return c;
  }

  function openDecision(repo: string, id: number): Decision {
    const d = chat(repo).decisions.find((x) => x.id === id);
    if (!d) throw new Error(`no decision ${id} in this chat`);
    if (d.state !== "open") throw new Error(d.answer ? `decision ${id} is already answered: ${d.answer}` : `decision ${id} is already ${d.state}`);
    return d;
  }

  function status(repo: string): ChatStatus {
    const c = chat(repo);
    return {
      repo,
      general: repo === GENERAL_CHAT,
      decisions: c.decisions.filter((d) => d.state === "open").map((d) => ({ ...d })),
      secret_requests: c.secrets.map((r) => ({ ...r })),
      ...(repo === GENERAL_CHAT ? { watches: c.watches.map((w) => ({ ...w })) } : {}),
      running: !!c.running,
      turn: c.running?.turn ?? null,
      turn_started_at: c.running?.started ?? null,
      queued: c.queue.length,
      queue: c.queue.map((q) => ({ ...q })),
      session_id: `s-${c.session}`,
      model: "claude-opus-5-5",
      turns: c.turn,
      cost_usd: c.cost,
      total_tokens: 48_000,
      last_seq: c.seq,
      context_tokens: 31_000,
      context_limit: 200_000,
      live: true,
      background_tasks: c.background.map((t) => ({ ...t })),
      host_now: Date.now(),
      approvals: c.approvals.filter((a) => a.status === "pending").map((a) => ({ ...a })),
      session: c.session,
      session_turns: c.turn,
      session_cost_usd: c.cost,
      agent_started: c.turn > 0 || !!c.running,
      exit: exits.get(repo) ? { ...exits.get(repo)! } : null,
      shells: [...c.shells.values()].filter((x) => x.command.running).map((x) => ({ ...x.command })),
      approval_mode: c.mode ?? "auto",
      approval_mode_chosen: c.mode,
    };
  }

  // Queued exits (#129) walk through waiting → finishing → done on timers.
  const exits = new Map<string, ExitState | null>();
  function exitStep(repo: string, patch: Partial<ExitState>, next?: () => void, ms = 2500) {
    const e = exits.get(repo);
    if (!e) return;
    Object.assign(e, patch, { updated_at: Date.now() });
    if (next) setTimeout(() => { if (exits.get(repo) === e && e.phase !== "cancelled") next(); }, ms);
  }

  function shellOf(repo: string, id: number) {
    const sh = chat(repo).shells.get(id);
    if (!sh) throw new Error(`no command ${id} in this chat (see the transcript)`);
    return sh;
  }

  function endShell(repo: string, id: number, stopped: boolean) {
    const c = chat(repo);
    const sh = shellOf(repo, id);
    if (!sh.command.running) return;
    if (sh.timer) clearTimeout(sh.timer);
    sh.command = { ...sh.command, running: false, stopped, exit_code: stopped ? null : 0, ended_at: Date.now() };
    add(c, {
      kind: "shell_end", id, exit_code: sh.command.exit_code ?? null, stopped, duration_ms: Date.now() - sh.command.started_at,
      bytes: sh.output.length,
    });
  }

  function startTurn(repo: string) {
    const c = chat(repo);
    if (c.running || c.queue.length === 0) return;
    const batch = c.queue.splice(0);
    c.turn += 1;
    c.running = { turn: c.turn, started: Date.now(), timer: null };
    add(c, { kind: "turn_start", messages: batch.map((b) => b.id), session_id: `s-${c.session}`, resumed: true });
    c.running.timer = setTimeout(() => {
      add(c, { kind: "tool_call", id: `t${c.seq}`, name: "mcp__pons__pons_status", input: {} });
      add(c, {
        kind: "assistant",
        text: batch.length > 1 ? `Got your ${batch.length} messages. On it: I'll report back here.` : `On it: "${batch[0].text.slice(0, 60)}". I'll report back here.`,
      });
      add(c, {
        kind: "turn_end", exit_code: 0, stopped: false, duration_ms: 2200,
        usage: { input_tokens: 1200, output_tokens: 60, cache_read_tokens: 0, cache_write_tokens: 0, cost_usd: 0.03, num_turns: 1 },
      });
      c.cost += 0.03;
      c.running = null;
      startTurn(repo);
    }, 2200);
  }

  function issuesOf(repo: string): Issue[] {
    let list = issues.get(repo);
    if (!list) {
      const t = nowSec();
      const mk = (n: number, title: string, body: string, labels: string[], state: "open" | "closed" = "open"): Issue => ({
        id: n, number: n, url: null, key: `#${n}`, title, body, state, labels, milestone: null, assignee: null,
        author: "human:you", created_at: t - n * 7200, updated_at: t - n * 3600, pending_sync: false, comments: [],
      });
      list = [
        mk(12, "Token refresh races when two tabs are open", "Two tabs refresh at once and one logs out.", ["type: bug", "P1: high"]),
        mk(9, "Dark mode for the settings page", "", ["type: ux"]),
        mk(4, "Parser crashes on empty input", "Landed in parser-edge.", ["type: bug"], "closed"),
      ];
      issues.set(repo, list);
    }
    return list;
  }

  const findIssue = (repo: string, key: string) => {
    const i = issuesOf(repo).find((x) => x.key === key || String(x.number) === key.replace(/^#/, ""));
    if (!i) throw new Error(`no issue ${key}`);
    return i;
  };

  function agentChat(repo: string, lane: string): AgentChatLog {
    const found = ctx.agentLines(repo, lane);
    if (!found) throw new Error(`no agent has run in lane "${lane}"`);
    const t = found.run.started_at * 1000;
    const entries: ChatEntry[] = [
      { seq: 1, ts: t, kind: "user", text: found.run.task, from: "human:you" } as ChatEntry,
      ...found.lines.slice(1).map((line, i) =>
        (line.startsWith("Editing") || line.startsWith("Creating") || line.startsWith("Reading ")
          ? { seq: i + 2, ts: t + (i + 1) * 3000, kind: "tool_call", id: `a${i}`, name: line.split(" ")[0] === "Reading" ? "Read" : "Edit", input: { file_path: line.split(" ")[1] } }
          : { seq: i + 2, ts: t + (i + 1) * 3000, kind: "assistant", text: line }) as ChatEntry,
      ),
    ];
    if (!found.run.running) {
      entries.push({
        seq: entries.length + 1, ts: Date.now(), kind: "turn_end", exit_code: found.run.exit_code, stopped: found.run.exit_code === 143,
        duration_ms: 60_000, usage: { input_tokens: null, output_tokens: null, cache_read_tokens: null, cache_write_tokens: null, cost_usd: 0.42, num_turns: 4 },
      } as ChatEntry);
    }
    const base = status(repo);
    return {
      entries,
      status: {
        ...base,
        approvals: base.approvals?.filter((a) => a.lane === lane),
        running: found.run.running,
        turn: found.run.running ? 1 : null,
        queued: 0,
        queue: [],
        last_seq: entries.length,
        lane,
        agent: found.run.agent,
        run_id: "run-1",
        archived: false,
        archived_reason: null,
        archived_at: null,
        can_send: found.run.agent === "claude",
      },
    };
  }

  return {
    async chatLog(repo, opts = {}) {
      await delay(100);
      const c = chat(repo);
      const since = opts.since ?? 0;
      let entries = c.entries.filter((e) => e.seq > since);
      if (opts.limit) entries = entries.slice(-opts.limit);
      return { entries: entries.map((e) => ({ ...e })), status: status(repo) };
    },
    async chatOpen(repo, opts = {}) {
      await delay(100);
      const c = chat(repo);
      const entries = opts.limit ? c.entries.slice(-opts.limit) : c.entries;
      return { created: false, entries: entries.map((e) => ({ ...e })), status: status(repo) };
    },
    async chatStatus(repo) {
      await delay(60);
      return status(repo);
    },
    async chatSend(repo, text, files = []) {
      await delay(120);
      const c = chat(repo);
      const seq = c.seq + 1;
      const attachments = files.map((f) => ({
        name: f.name,
        mime: f.mime ?? "application/octet-stream",
        path: `/Users/you/.pons/chat/demo-main/attachments/${seq}/${f.name}`,
        size: Math.floor((f.data.length * 3) / 4),
      }));
      const e = add(c, { kind: "user", text, from: "human:you", ...(attachments.length ? { attachments } : {}) });
      if (files.length) c.files.set(e.seq, files.map((f, i) => ({ name: attachments[i].name, mime: attachments[i].mime, data: f.data })));
      // Mid-turn it waits for the turn's next step (L103).
      c.queue.push({
        id: e.seq, text, from: "human:you", source: "user", at: Date.now(),
        ...(c.running ? { next_step: true } : {}),
        ...(attachments.length ? { attachments } : {}),
      });
      const queued = !!c.running;
      startTurn(repo);
      return { id: e.seq, queued, status: status(repo) };
    },
    async decisionAnswer(repo, id, choice) {
      const d = openDecision(repo, id);
      if (choice.expected_rev !== undefined && choice.expected_rev !== (d.rev ?? 0)) throw new Error("Decision changed. Review it again.");
      if ("clarify" in choice) {
        const question = choice.clarify.trim();
        if (!question || !choice.request_id.trim()) throw new Error("Missing question or request ID");
        const key = JSON.stringify([repo, d.id, d.created_at, choice.request_id]);
        const previous = clarifications.get(key);
        if (previous && previous.question !== question) throw new Error("Request ID already used");
        const c = chat(repo);
        const seq = previous?.seq ?? add(c, { kind: "notice", text: `Decision ${id} · You asked: ${question}` }).seq;
        if (!previous) {
          const lines = [d.question, ...d.options.map((o, i) => `${i + 1}. ${o.label}${o.description ? " — " + o.description : ""}`)];
          if (d.recommended) lines.push(`Recommended: ${d.recommended}${d.reason ? " — " + d.reason : ""}`);
          lines.push("This decision is still open.");
          add(c, { kind: "notice", text: `Decision ${id} · Explanation: ${lines.join("\n")}` });
          clarifications.set(key, { question, seq });
        }
        return { id: seq, queued: false, status: status(repo), decision: { ...d } };
      }
      d.state = "answered";
      d.answer = "option" in choice ? choice.option : choice.text;
      d.closed_at = Date.now();
      const sent = await this.chatSend(repo, `Decision ${d.id}: ${d.question}\nMy answer: ${d.answer}`);
      return { ...sent, decision: { ...d } };
    },
    async chatSecrets(repo) {
      await delay(80);
      return chat(repo).secrets.map((request) => ({ ...request }));
    },
    async chatSecretFill(repo, fill) {
      await delay(150);
      const r = chat(repo).secrets.find((x) => x.id === fill.id);
      if (!r) throw new Error(`no secret request #${fill.id} in this chat`);
      if (r.status !== "open") throw new Error(`secret request #${fill.id} is already ${r.status}`);
      if (new TextEncoder().encode(fill.value.replace(/[\r\n]+$/, "")).length < 8) throw new Error("the value is shorter than 8 characters");
      const now = Date.now();
      const lasts = fill.lasts ?? "day";
      Object.assign(r, {
        status: "saved", scope: fill.scope ?? r.scope, lasts, closed_at: now, closed_by: "human:you",
        expires_at: lasts === "until_deleted" ? null : now + (lasts === "hour" ? 3_600_000 : 86_400_000),
      });
      return { request: { ...r } };
    },
    async chatSecretDecline(repo, id) {
      await delay(80);
      const r = chat(repo).secrets.find((x) => x.id === id);
      if (!r || r.status !== "open") throw new Error(`secret request #${id} isn't open`);
      Object.assign(r, { status: "declined", closed_at: Date.now(), closed_by: "human:you" });
      return { request: { ...r } };
    },
    async chatSecretDelete(repo, id) {
      await delay(80);
      const r = chat(repo).secrets.find((x) => x.id === id);
      if (!r) throw new Error(`no secret request #${id}`);
      if (r.status === "saved") Object.assign(r, { status: "gone", gone_reason: "deleted", gone_at: Date.now() });
      return { request: { ...r } };
    },
    async decisionDismiss(repo, id) {
      await delay(80);
      const d = openDecision(repo, id);
      d.state = "dismissed";
      d.closed_at = Date.now();
      return { ...d };
    },
    async chatUnsend(repo, id) {
      await delay(80);
      const c = chat(repo);
      const i = c.queue.findIndex((m) => m.id === id);
      if (i < 0) throw new Error(`message ${id} isn't queued: it was answered or unsent already, or there's no such message`);
      const [message] = c.queue.splice(i, 1);
      add(c, { kind: "message_unsent", id, by: "human:you" });
      return { id, message: { ...message }, status: status(repo) };
    },
    async chatAttachment(repo, message, index, opts = {}) {
      await delay(60);
      const f = chat(repo).files.get(message)?.[index];
      if (!f) throw new Error(`message ${message} has no attachment ${index}`);
      if (!opts.full && !f.mime.startsWith("image/")) throw new Error(`${f.name} isn't an image (${f.mime}); ask for the full file instead`);
      // The mock doesn't resize: the stored bytes stand in for the thumbnail.
      const size = Math.floor((f.data.length * 3) / 4);
      return { message, index, name: f.name, mime: f.mime, stored_mime: f.mime, size, full: true, data: f.data };
    },
    async chatStop(repo, clearQueue = false, background = false) {
      await delay(120);
      const c = chat(repo);
      if (background && c.background.length) {
        add(c, { kind: "notice", text: `stopped the chat's background tasks: ${c.background.map((t) => t.description).join("; ")}` });
        c.background = [];
      }
      if (c.running) {
        if (c.running.timer) clearTimeout(c.running.timer);
        add(c, {
          kind: "turn_end", exit_code: 143, stopped: true, duration_ms: Date.now() - c.running.started,
          usage: { input_tokens: null, output_tokens: null, cache_read_tokens: null, cache_write_tokens: null, cost_usd: null, num_turns: null },
        });
        c.running = null;
      }
      if (clearQueue) c.queue = [];
      else startTurn(repo);
      return status(repo);
    },
    async chatReset(repo) {
      await delay(150);
      const c = chat(repo);
      if (c.running) throw new Error("a turn is running; stop it first");
      c.entries = [];
      add(c, { kind: "notice", text: "The chat was reset. A new session starts with the next message." });
      c.session += 1;
      return status(repo);
    },
    async chatEnd(repo) {
      await delay(400);
      const c = chat(repo);
      const archived: ChatSession = {
        id: c.session, session_id: `s-${c.session}`, started_at: c.entries[0]?.ts ?? Date.now(), ended_at: Date.now(),
        ended_by: "human:you", turns: c.turn, cost_usd: c.cost, lanes: [],
        summary: "Reviewed the open lanes; auth-refresh waits for approval. Next session: land it and cut the release.",
      };
      c.sessions.unshift(archived);
      c.session += 1;
      c.entries = [];
      add(c, { kind: "notice", text: `Session ${archived.id} ended with a handoff. This is session ${c.session}; it starts with the summary.` });
      return { id: archived.id, archived, status: status(repo) };
    },
    async chatSessions(repo) {
      await delay(100);
      const c = chat(repo);
      const current: ChatSession = {
        id: c.session, session_id: `s-${c.session}`, started_at: c.entries[0]?.ts ?? Date.now(), ended_at: null,
        ended_by: null, turns: c.turn, cost_usd: c.cost, lanes: [], current: true,
      };
      return [current, ...c.sessions.map((s) => ({ ...s, current: false }))];
    },
    async chatShow(repo, id) {
      await delay(100);
      const c = chat(repo);
      const session = c.sessions.find((s) => s.id === id);
      if (!session) throw new Error(`no ended session ${id}`);
      const t = session.started_at;
      return {
        session,
        entries: [
          { seq: 1, ts: t, kind: "user", text: "Fix the parser crash on empty input.", from: "human:you" } as ChatEntry,
          { seq: 2, ts: t + 4000, kind: "assistant", text: "Started an agent in parser-edge. I'll land it when checks pass." } as ChatEntry,
          { seq: 3, ts: t + 9000, kind: "notice", text: session.summary ?? "" } as ChatEntry,
        ],
      };
    },
    async chatApprovals(repo, all = false) {
      await delay(80);
      const c = chat(repo);
      return c.approvals.filter((a) => all || a.status === "pending").map((a) => ({ ...a }));
    },
    async chatAnswer(repo, { id, created_at }, allow, always = false) {
      await delay(150);
      const c = chat(repo);
      const a = c.approvals.find((x) => x.id === id);
      if (!a || a.created_at !== created_at || a.expires_at <= Date.now()) throw new Error("Request changed or expired.");
      if (a.status !== "pending") throw new Error(`approval ${id} is already ${a.status}`);
      a.status = allow ? "allowed" : "denied";
      a.always = always;
      a.answered_by = "human:phone";
      a.answered_at = Date.now();
      add(c, { kind: "approval_answer", id, status: a.status, always, by: "human:phone" });
      return { ...a };
    },
    async exitStatus(repo) {
      await delay(60);
      const e = exits.get(repo);
      return e ? { ...e } : null;
    },
    async exitQueue(repo) {
      await delay(150);
      const current = exits.get(repo);
      if (current && ["queued", "waiting", "finishing", "pausing"].includes(current.phase)) {
        throw new Error(`an exit is already ${current.phase}`);
      }
      const now = Date.now();
      const e: ExitState = { repo, phase: "queued", queued_by: "human:phone", queued_at: now, updated_at: now };
      exits.set(repo, e);
      const lane = ctx.lanes(repo)[0]?.name ?? "auth-refresh";
      exitStep(repo, { phase: "waiting", waiting_for: [`agent running in ${lane}`] }, () =>
        exitStep(repo, {
          phase: "pausing", outcome: "pause", stage: "wrap_up", waiting_for: [],
          reasons: [`${lane}: needs your approval (protected paths)`],
          lanes: [{ lane, intent: "Fix the token refresh race", files: 2, state: "blocked", detail: "needs your approval (protected paths)" }],
        }, () =>
          exitStep(repo, {
            phase: "done", finished_at: Date.now(), push: `saved ${lane} → origin/pons/wip/${lane}`,
            deploy: "skipped: a paused exit never deploys",
            summary: `Paused. ${lane}: needs your approval (protected paths). Saved: saved ${lane} → origin/pons/wip/${lane}.`,
          }), 3000), 3000);
      return { ...e };
    },
    async exitCancel(repo) {
      await delay(100);
      const e = exits.get(repo);
      if (!e) throw new Error("no exit is queued");
      if (e.phase === "queued" || e.phase === "waiting") {
        Object.assign(e, { phase: "cancelled", waiting_for: [], finished_at: Date.now(), summary: "Cancelled before it started." });
        return { ...e };
      }
      if (e.phase === "finishing" || e.phase === "pausing") throw new Error(`the exit is already ${e.phase}, so it can't be cancelled`);
      exits.set(repo, null);
      return null;
    },
    async chatRun(repo, command, lane = null) {
      await delay(120);
      if (lane) throw new Error("the demo runs ! commands in the main chat only");
      const text = command.trim();
      if (!text) throw new Error("the command is empty");
      const c = chat(repo);
      const e = add(c, { kind: "shell", id: c.seq + 1, command: text, cwd: repo, by: "human:phone", turn: undefined });
      const cmd: ShellCommand = { id: e.seq, command: text, cwd: repo, repo, by: "human:phone", pid: 4242, started_at: Date.now(), running: true };
      const sh = { command: cmd, output: "", timer: null as ReturnType<typeof setTimeout> | null };
      c.shells.set(e.seq, sh);
      const lines = [`> ${text}`, "working…", "done"];
      let i = 0;
      const tick = () => {
        if (!sh.command.running) return;
        if (i < lines.length) {
          const out = `${lines[i++]}\n`;
          sh.output += out;
          add(c, { kind: "shell_output", id: e.seq, text: out, turn: undefined });
          sh.timer = setTimeout(tick, 500);
        } else endShell(repo, e.seq, false);
      };
      sh.timer = setTimeout(tick, 300);
      return { ...cmd };
    },
    async chatRunStop(repo, id) {
      await delay(120);
      endShell(repo, id, true);
      return { ...shellOf(repo, id).command };
    },
    async chatTaskStop(repo, id) {
      await delay(120);
      const c = chat(repo);
      const task = c.background.find((t) => t.id === id || t.tool_use_id === id);
      if (!task) throw new Error(`no background command ${id} in this chat`);
      if (task.stopping) return { task: { ...task }, already: true };
      task.stopping = true;
      add(c, { kind: "notice", text: `phone stopped the background command: ${task.command ?? task.description}` });
      // Claude Code ends it a moment later.
      setTimeout(() => { c.background = c.background.filter((t) => t !== task); }, 1500);
      return { task: { ...task }, already: false };
    },
    async chatRunOutput(repo, id) {
      await delay(80);
      const sh = shellOf(repo, id);
      return { command: { ...sh.command }, output: sh.output, offset: 0, next_offset: sh.output.length, truncated: false };
    },
    async generalUnwatch(opts) {
      await delay(80);
      const c = chat(GENERAL_CHAT);
      c.watches = opts.all ? [] : c.watches.filter((w) => w.id !== opts.id).map((w) => ({ ...w, repos: w.repos.filter((r) => !opts.repos?.includes(r.name) && !opts.repos?.includes(r.path)) })).filter((w) => w.repos.length);
      add(c, { kind: "notice", text: "watches changed" });
      return c.watches.map((w) => ({ ...w }));
    },
    async chatMode(repo, mode) {
      await delay(120);
      const c = chat(repo);
      if (!["ask", "auto", "full", "default"].includes(mode)) throw new Error(`unknown approval mode "${mode}"`);
      c.mode = mode === "default" ? null : mode;
      add(c, { kind: "notice", text: `approval mode: ${approvalModeLabel(c.mode ?? "auto")}, set by phone (applies from the next message)` });
      return status(repo);
    },
    async chatReply(repo, { id, created_at }, answers) {
      await delay(150);
      const c = chat(repo);
      const a = c.approvals.find((x) => x.id === id);
      if (!a || a.created_at !== created_at || a.expires_at <= Date.now()) throw new Error("Request changed or expired.");
      if (a.status !== "pending") throw new Error(`approval ${id} is already ${a.status}`);
      a.status = answers ? "allowed" : "denied";
      a.answers = answers;
      a.answered_by = "human:phone";
      a.answered_at = Date.now();
      add(c, { kind: "approval_answer", id, status: a.status, always: false, by: "human:phone", answers });
      return { ...a };
    },
    async agentChatLog(repo, lane) {
      await delay(100);
      return agentChat(repo, lane);
    },
    async agentSend(repo, lane, _text) {
      await delay(150);
      const log = agentChat(repo, lane);
      if (!log.status.can_send) throw new Error("this agent doesn't take follow-up messages (only Claude Code with a session)");
      return { id: log.entries.length + 1, queued: log.status.running, run: null, status: log.status };
    },
    async issues(repo, state) {
      await delay(100);
      return issuesOf(repo).filter((i) => !state || i.state === state).map((i) => ({ ...i }));
    },
    async issue(repo, key) {
      await delay(80);
      return { ...findIssue(repo, key) };
    },
    async issueNew(repo, title, body, labels = []) {
      await delay(150);
      const list = issuesOf(repo);
      const n = Math.max(0, ...list.map((i) => i.number ?? 0)) + 1;
      const t = nowSec();
      const issue: Issue = {
        id: n, number: null, url: null, key: `L${n}`, title, body, state: "open", labels, milestone: null, assignee: null,
        author: "human:phone", created_at: t, updated_at: t, pending_sync: true, comments: [],
      };
      list.unshift(issue);
      return { ...issue };
    },
    async issueEdit(repo, key, edit) {
      await delay(120);
      const i = findIssue(repo, key);
      if (edit.state) i.state = edit.state;
      if (edit.title) i.title = edit.title;
      if (edit.body !== undefined && edit.body !== null) i.body = edit.body;
      i.updated_at = nowSec();
      return { ...i };
    },
    async issueComment(repo, key, body) {
      await delay(120);
      const i = findIssue(repo, key);
      i.comments.push({ id: i.comments.length + 1, url: null, author: "human:phone", body, created_at: nowSec() });
      return { ...i, comments: [...i.comments] };
    },
    async note(repo, lane) {
      await delay(80);
      const l = ctx.lanes(repo).find((x) => x.name === lane);
      if (!l || l.files.length === 0) return null;
      return {
        lane, text: "Done: the change and a test. Next: review the edge case around expired sessions.",
        actor: "agent:claude@claude-opus-5-5", change_id: l.change_id, updated_at: nowSec() - 300,
      };
    },
    async queue(repo) {
      await delay(60);
      return [...(queues.get(repo) ?? [])];
    },
    async queueAdd(repo, lanes) {
      await delay(100);
      const q = queues.get(repo) ?? [];
      for (const lane of lanes) {
        if (!q.some((e) => e.lane === lane)) {
          q.push({ lane, position: q.length + 1, status: "queued", reason: null, added_at: nowSec(), updated_at: nowSec() });
        }
      }
      queues.set(repo, q);
      return [...q];
    },
    async queueRemove(repo, lane) {
      await delay(100);
      const q = (queues.get(repo) ?? []).filter((e) => e.lane !== lane).map((e, i) => ({ ...e, position: i + 1 }));
      queues.set(repo, q);
      return [...q];
    },
    async cost(repo, lane = null, sinceDays = null) {
      await delay(120);
      const lanes = ctx.lanes(repo);
      const group = (key: string, cost: number, runs: number) => ({
        key, runs, fix_runs: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0,
        total_tokens: Math.round(cost * 90_000), cost_usd: cost, runs_without_cost: 0, duration_ms: runs * 540_000, agents: ["claude"],
      });
      const byLane = lanes.map((l, i) => group(l.name, 0.4 + i * 0.35, 1 + i));
      const total = byLane.reduce((a, g) => a + (g.cost_usd ?? 0), 0);
      const { key: _k, ...totals } = group("total", total, byLane.reduce((a, g) => a + g.runs, 0));
      void _k;
      const report: CostReport = {
        lane, since_days: sinceDays, total: totals,
        by_lane: byLane, by_agent: [group("claude@claude-opus-5-5", total * 0.7, 3), group("codex@gpt-6", total * 0.3, 2)], runs: [],
      };
      return report;
    },
    async notifyList() {
      await delay(60);
      return notify.map((k) => ({ ...k }));
    },
    async notifySet(kind, enabled) {
      await delay(80);
      const row = notify.find((k) => k.kind === kind);
      if (!row) throw new Error(`unknown notification kind ${kind}`);
      row.enabled = enabled;
      return notify.map((k) => ({ ...k }));
    },
    async whoami() {
      await delay(40);
      return { id: "demo", name: "demo", scope: "admin", principal: { token: "demo" }, role: "owner", effective: "owner" };
    },
    async pushRegister(expoToken, platform) {
      await delay(100);
      const d: PushDevice = { id: "d1", platform, token_id: "demo", token_name: "demo", created_at: nowSec(), expo_token: expoToken.replace(/\[(.{4}).*(.{4})\]$/, "[$1…$2]") };
      devices.splice(0, devices.length, d);
      return d;
    },
    async pushUnregister() {
      await delay(80);
      const removed = devices.length;
      devices.splice(0);
      return { removed };
    },
    async githubAppStatus() {
      await delay(60);
      return {
        configured: true,
        app: { id: 123456, slug: "pons-studio-mac", name: "Pons (Studio Mac)", owner_login: "you", owner_type: "User", webhook_url: null },
        secrets: { private_key: true, webhook_secret: true, client_secret: true },
        install_url: "https://github.com/apps/pons-studio-mac/installations/new",
        trusted_sender: true,
        events: "poll",
        activity: { last_poll: { at: nowSec() - 120, ok: true, detail: "synced issues of 1 repo(s)" } },
      };
    },
    async pushDevices() {
      await delay(60);
      return [...devices];
    },
    async pushTest() {
      await delay(200);
      if (devices.length === 0) throw new Error("this device hasn't turned on pushes (push_register)");
      return { sent: devices.length };
    },
    async pairedDevices() {
      await delay(60);
      return { devices: paired.map((d) => ({ ...d, pushes: d.this_device ? devices.length : d.pushes })), can_manage: true };
    },
    async pairedDeviceRename(id, name) {
      await delay(80);
      const d = pairedById(id);
      const n = name.trim();
      if (!/^[A-Za-z0-9._-]{1,64}$/.test(n)) throw new Error(`token name "${n}" must be 1-64 letters, digits, '-', '_' or '.'`);
      if (paired.some((x) => x.id !== id && x.name === n)) throw new Error(`another token is already named "${n}"`);
      d.name = n;
      return { ...d };
    },
    async pairedDeviceScope(id, scope) {
      await delay(80);
      const d = pairedById(id);
      d.scope = scope;
      return { ...d };
    },
    async pairedDeviceRemove(id) {
      await delay(80);
      const d = pairedById(id);
      paired = paired.filter((x) => x.id !== id);
      return { id: d.id, name: d.name, kind: d.kind, pushes_removed: d.pushes };
    },
  };
}
