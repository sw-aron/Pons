// The owner's other computers (L117) in the browser preview, with
// `?machines=two`: a Mac mini that's connected (one of its projects is at the
// same path as one here), a PC that's offline, and two that aren't connected.
// `window.ponsMachineOffline("mini")` takes one away, and
// `ponsMachineOffline("mini", false)` brings it back.
//
// General lives on the Mac mini (`&general=here`: on this computer;
// `&general=own`: the others have an older Pons, so each has its own;
// `&general=unsettled`). With `&waiting`, things wait there too. `&clock=-31`
// puts its clock 31 minutes back.
//
// Each project there has its own small chat, so a mix-up with the project at
// the same path here shows. Anything else is answered from the sample repo
// when it only reads, and refused when it writes.

import type { AgentRun, ChatApproval, ChatEntry, Decision, LaneView, Machine } from "./api";
import { GENERAL } from "./machineRoute";

type Mock = (command: string, args: Record<string, unknown>) => Promise<unknown>;
type Obj = Record<string, unknown>;

const query = new URLSearchParams(typeof location === "undefined" ? "" : location.search);
const on = query.get("machines") === "two";
const general = query.get("general") ?? "mini";
const WORKSPACE = "/Users/you/.pons/general";
const now = Math.floor(Date.now() / 1000);
const DEMO = "/Users/you/code/demo";
const ATLAS = "/Users/you/code/atlas";

const machines: Machine[] = !on ? [] : [
  { id: "nBook1CNTRL", name: "MacBook Pro", this: true, online: true, state: "connected", error: null, version: "0.2.14", os: "macOS", last_seen: now, repos: [] },
  {
    id: "nMini2CNTRL", name: "Mac mini", this: false, online: true, state: "connected", error: null, version: "0.2.14", os: "macOS", last_seen: now,
    repos: [
      { path: DEMO, name: "demo", added_at: now, remote: "origin", remote_url: "git@github.com:you/demo.git" },
      { path: ATLAS, name: "atlas", added_at: now },
    ],
  },
  {
    id: "nPc3CNTRL", name: "Studio PC", this: false, online: false, state: "offline", error: null, version: "0.2.14", os: "Windows", last_seen: now - 7200,
    repos: [{ path: "C:\\code\\render", name: "render", added_at: now }],
  },
  { id: "nDesk4CNTRL", name: "Front desk iMac", this: false, online: true, state: "excluded", error: "It's labeled shared.", version: null, os: "macOS", last_seen: now, repos: [] },
  { id: "nOld5CNTRL", name: "Old laptop", this: false, online: true, state: "refused", error: "It runs an older Pons. Update it to connect.", version: "0.2.9", os: "Linux", last_seen: now, repos: [] },
  { id: "nAir6CNTRL", name: "MacBook Air", this: false, online: true, state: "refused", error: null, version: "0.2.14", os: "macOS", last_seen: now, removed: true, repos: [] },
];

for (const m of machines) {
  m.one_general = m.this || (general !== "own" && m.state !== "excluded" && m.state !== "refused");
  m.general_home = (general === "mini" && m.id === "nMini2CNTRL") || (general === "here" && m.this);
}

if (on) {
  (window as unknown as Obj).ponsMachineOffline = (name: string, offline = true) => {
    const m = machines.find((x) => x.name.toLowerCase().includes(name.toLowerCase()));
    if (!m) return;
    m.online = !offline;
    m.state = offline ? "offline" : "connected";
    m.last_seen = Math.floor(Date.now() / 1000);
    window.dispatchEvent(new CustomEvent("pons://machines-changed"));
  };
}

interface Chat {
  entries: ChatEntry[];
  queue: { id: number; text: string; from: string; source: string; at: number; attachments?: unknown[] }[];
  files: Map<number, { name: string; mime: string; data: string }[]>;
  decisions: Decision[];
  approvals: ChatApproval[];
  turn: number;
  running: number | null;
  model: string | null;
  waiters: Set<() => void>;
}
const chats = new Map<string, Chat>();
const theirNow = () => Date.now() + Number(query.get("clock") ?? 0) * 60_000;

/** One thing waits in demo there, and one in its General (`&waiting`). Their ids are also those of what waits here. */
function waits(m: Machine, repo: string): ChatApproval[] {
  if (!query.has("waiting") || m.id !== "nMini2CNTRL" || repo === ATLAS) return [];
  const command = `deploy --from "${m.name}"`;
  return [{
    id: 1, category: "tool", tool: "Bash", input: { command }, summary: `run \`${command}\``, requester: "chat", lane: null,
    created_at: theirNow() - 60_000, expires_at: theirNow() + (repo === GENERAL ? 12 : 6) * 60_000, status: "pending",
  }];
}

function chatOf(m: Machine, repo: string): Chat {
  const key = `${m.id}\n${repo}`;
  let c = chats.get(key);
  if (!c) {
    c = {
      approvals: waits(m, repo), entries: [], queue: [], files: new Map(), turn: 0, running: null, model: "claude-opus-5-5", waiters: new Set(),
      decisions: repo === ATLAS ? [] : [{
        id: 1, question: repo === GENERAL ? `Which project on ${m.name} is next?` : `Should the build on ${m.name} run every night?`, state: "open", created_at: Date.now() - 600_000,
        options: repo === GENERAL ? [{ label: "demo" }, { label: "atlas" }] : [{ label: "Yes" }, { label: "No" }],
      } as Decision],
    };
    chats.set(key, c);
    push(m, repo, c, { kind: "user", text: "Which computer is this?", from: "human:you" });
    push(m, repo, c, { kind: "turn_start", turn: 1, messages: [1], session_id: "mini", resumed: true, model: c.model });
    if (repo === GENERAL) {
      push(m, repo, c, { kind: "tool_call", turn: 1, id: "g1", name: "mcp__pons__pons_log", input: { repo: ATLAS } });
      push(m, repo, c, { kind: "tool_result", turn: 1, id: "g1", name: "mcp__pons__pons_log", text: "[]", is_error: false, truncated: false });
    }
    push(m, repo, c, { kind: "assistant", turn: 1, text: `This is **${m.name}**, in \`${repo}\`.\n\n\`\`\`sh\nnpm test\n\`\`\`` });
    push(m, repo, c, { kind: "turn_end", turn: 1, exit_code: 0, stopped: false, error: null, duration_ms: 4000, usage: {}, model: c.model, result: null });
    c.turn = 1;
  }
  return c;
}

function event(m: Machine, e: Obj) {
  window.dispatchEvent(new CustomEvent("pons://machine-event", { detail: { machine: m.id, event: e } }));
}

function push(m: Machine, repo: string, c: Chat, entry: Obj): number {
  const seq = c.entries.length + 1;
  c.entries.push({ ...entry, seq, ts: Date.now() } as unknown as ChatEntry);
  [...c.waiters].forEach((w) => w());
  event(m, { type: "chat", event: "entry", repo: repo === GENERAL ? WORKSPACE : repo, entry: { kind: entry.kind }, ts: Date.now() });
  return seq;
}

function status(repo: string, c: Chat) {
  return {
    repo: repo === GENERAL ? WORKSPACE : repo, running: c.running !== null, turn: c.running, turn_started_at: c.running !== null ? Date.now() : null,
    queued: c.queue.length, queue: c.queue, session_id: "mini", model: c.model, effort: "medium", turns: c.turn, cost_usd: 0.04,
    total_tokens: 12_000, last_seq: c.entries.length, approvals: c.approvals.filter((a) => a.status === "pending"), host_now: theirNow(), shells: [], exit: null, approval_mode: "auto", approval_mode_chosen: null,
    decisions: c.decisions.filter((d) => d.state === "open"), agent_started: true,
    ...(repo === GENERAL ? { general: true, watches: [{ id: 1, repos: [{ name: "atlas", path: ATLAS }], instructions: "Tell me when it's done", by: "human:you", created_at: Date.now() }] } : {}),
  };
}

function run(m: Machine, repo: string, c: Chat) {
  if (c.running !== null || !c.queue.length) return;
  const messages = c.queue.splice(0);
  const turn = (c.running = ++c.turn);
  push(m, repo, c, { kind: "turn_start", turn, messages: messages.map((x) => x.id), session_id: "mini", resumed: true, model: c.model });
  setTimeout(() => {
    if (c.running !== turn) return;
    push(m, repo, c, { kind: "assistant", turn, text: `Done on ${m.name}: “${messages.map((x) => x.text).join("”, “")}”.` });
  }, 1500);
  setTimeout(() => {
    if (c.running === turn) end(m, repo, c, false);
  }, 4000);
}

function end(m: Machine, repo: string, c: Chat, stopped: boolean) {
  const turn = c.running;
  c.running = null;
  push(m, repo, c, { kind: "turn_end", turn, exit_code: stopped ? 143 : 0, stopped, error: null, duration_ms: 4000, usage: {}, model: c.model, result: null });
  run(m, repo, c);
}

async function chat(m: Machine, repo: string, method: string, p: Obj): Promise<unknown> {
  const c = chatOf(m, repo);
  const st = () => status(repo, c);
  const log = () => ({ entries: typeof p.since === "number" ? c.entries.filter((e) => e.seq > (p.since as number)) : [...c.entries], status: st() });
  switch (method) {
    case "chat_status": return st();
    case "chat_open": return { ...log(), created: false };
    case "chat_log":
      if (!log().entries.length && typeof p.wait_ms === "number") {
        const ms = p.wait_ms;
        await new Promise<void>((resolve) => {
          const done = () => { clearTimeout(t); c.waiters.delete(done); resolve(); };
          const t = setTimeout(done, ms);
          c.waiters.add(done);
        });
        if (!m.online) throw `couldn't reach ${m.name}`;
      }
      return log();
    case "chat_send": {
      const files = (p.attachments ?? []) as { name?: string; mime?: string; path?: string; data?: string }[];
      if (files.some((f) => f.path)) throw "attachments sent from another device must carry their bytes (data), not a path";
      const attachments = files.map((f, i) => ({
        name: f.name ?? `file-${i}`, mime: f.mime ?? "application/octet-stream", path: `/there/${f.name}`, size: Math.floor(((f.data ?? "").length * 3) / 4),
      }));
      const extra = attachments.length ? { attachments } : {};
      const id = push(m, repo, c, { kind: "user", text: p.text, from: "human:you", ...extra });
      c.files.set(id, files.map((f, i) => ({ name: attachments[i].name, mime: attachments[i].mime, data: f.data ?? "" })));
      c.queue.push({ id, text: String(p.text), from: "human:you", source: "user", at: Date.now(), ...extra });
      const queued = c.running !== null;
      setTimeout(() => run(m, repo, c), 200);
      return { id, queued, status: st() };
    }
    case "chat_attachment": {
      const f = c.files.get(Number(p.message))?.[Number(p.index)];
      if (!f) throw `no message ${String(p.message)} with attachments in this chat`;
      return f;
    }
    case "chat_unsend": {
      const i = c.queue.findIndex((q) => q.id === p.id);
      if (i < 0) throw `message ${String(p.id)} isn't queued`;
      const [message] = c.queue.splice(i, 1);
      push(m, repo, c, { kind: "message_unsent", id: message.id, by: "human:you" });
      return { id: message.id, message, status: st() };
    }
    case "chat_stop":
      if (p.clear_queue) c.queue = [];
      if (c.running !== null) end(m, repo, c, true);
      return st();
    case "chat_run": {
      const id = c.entries.length + 1;
      push(m, repo, c, { kind: "shell", id, command: p.command, cwd: repo, by: "human:you" });
      push(m, repo, c, { kind: "shell_output", id, text: `ran on ${m.name}\n` });
      push(m, repo, c, { kind: "shell_end", id, exit_code: 0, stopped: false, duration_ms: 300, bytes: 20 });
      return { id };
    }
    case "chat_decisions": return c.decisions.filter((d) => p.all || d.state === "open");
    case "chat_decision_dismiss":
    case "chat_decision_answer": {
      const d = c.decisions.find((x) => x.id === p.id);
      if (!d) throw `no decision ${String(p.id)} in this chat`;
      if (d.state !== "open" || (p.expected_rev !== undefined && p.expected_rev !== (d.rev ?? 0))) throw "Decision changed";
      if (typeof p.clarify === "string") {
        const id = push(m, repo, c, { kind: "notice", text: `Decision ${d.id} · You asked: ${p.clarify}` });
        push(m, repo, c, { kind: "notice", text: `Decision ${d.id} · Explanation: ${d.question}\n${d.options.map((o, i) => `${i + 1}. ${o.label} ${o.description ?? ""}`).join("\n")}` });
        return { id, queued: false, decision: { ...d }, status: st() };
      }
      d.state = method === "chat_decision_answer" ? "answered" : "dismissed";
      d.closed_at = Date.now();
      if (d.state === "dismissed") return { ...d };
      d.answer = String(p.option ?? p.text);
      const sent = await chat(m, repo, "chat_send", { text: `Decision ${d.id}: ${d.question}\nMy answer: ${d.answer}` });
      return { ...(sent as Obj), decision: { ...d } };
    }
    case "chat_approvals": return c.approvals.filter((a) => a.status === "pending");
    case "chat_answer": {
      const a = c.approvals.find((x) => x.id === p.id && x.created_at === p.asked_at);
      if (!a || a.status !== "pending") throw `approval ${String(p.id)} was already answered or expired`;
      a.status = p.allow ? "allowed" : "denied";
      event(m, { type: "chat", event: "status", repo: repo === GENERAL ? WORKSPACE : repo, ts: Date.now() });
      return { ...a, answered_by: "human:you" };
    }
    case "chat_mode": return st();
    case "chat_reset":
      push(m, repo, c, { kind: "notice", text: "started session 2 (session 1 is archived: `pons chat show 1`)" });
      return st();
    default: throw `The preview's ${m.name} doesn't do "${method}".`;
  }
}

const lane = (repo: string, name: string): LaneView => ({
  name, path: `/Users/you/.pons/lanes/there/${name}`, change_id: "zminionlylane", intent: "Nightly build, only on the Mac mini",
  provenance: { actor: { kind: "agent", name: "claude", model: "claude-opus-5-5" }, thread: null }, status: "open", created_at: now - 900,
  commit_id: "abcdef012345", files: [{ path: `${repo.split("/").pop()}.yml`, kind: "modified" }], has_conflict: false, on_trunk_tip: true,
});

const READS = new Set(["review", "log", "why", "account", "authority", "files", "checkpoints", "queue_list", "cost", "publish_status", "issue_list", "issue_show", "deploy"]);

/** `machines`, `machine_pons`, `machine_op`, `machine_allow` and `machine_general`. */
export async function mockMachines(command: string, args: Obj, mock: Mock): Promise<unknown> {
  if (command === "machines") return machines.map((m) => ({ ...m, repos: m.repos.map((r) => ({ ...r })) }));
  const m = machines.find((x) => x.id === args.machine);
  if (!m) throw "no such machine";
  if (command === "machine_allow") {
    m.removed = false;
    m.state = "connected";
    return { machine: m.id, allowed: true, changed: true, note: null };
  }
  if (command === "machine_general") {
    for (const x of machines) x.general_home = x === m;
    return { machine: m.id, name: m.name };
  }
  if (!m.online || m.state !== "connected") throw `couldn't reach ${m.name}`;
  if (command === "machine_pons") {
    const repo = String(args.repo);
    const { method, params = {} } = args.request as { method: string; params?: Obj };
    if (method === "general_waiting") {
      return [...m.repos.map((r) => ({ repo: r.path, name: r.name })), { repo: GENERAL, name: "General" }]
        .map((r) => ({ ...r, host_now: theirNow(), approvals: chatOf(m, r.repo).approvals.filter((a) => a.status === "pending") }));
    }
    if (repo !== GENERAL && !m.repos.some((r) => r.path === repo)) throw `${repo} isn't a project on ${m.name}`;
    if (method.startsWith("chat_")) return chat(m, repo, method, params);
    if (method === "lanes") return repo === DEMO ? [lane(repo, "nightly")] : [];
    if (method === "exit_status") return null;
    if (method === "review") return { ...((await mock("pons", { repo: DEMO, request: { method, params: { lane: "docs-setup" } } })) as Obj), ...lane(repo, "nightly") };
    if (!READS.has(method)) throw `The preview's ${m.name} doesn't do "${method}".`;
    return mock("pons", { repo, request: { method, params } });
  }
  const a = (args.args ?? {}) as Obj;
  switch (args.name) {
    case "agents":
      return [{
        repo: DEMO, lane: "nightly", lane_path: "", agent: "claude", model: "claude-opus-5-5", task: "Nightly build", pid: 1, log: "",
        started_at: now - 200, running: true, exit_code: null,
      } as AgentRun];
    case "tasks": return [];
    case "agent_options": return mock("agent_options", {});
    case "accounts": return mock("account_list", {});
    case "agent_queue": return { repo: a.repo, lane: a.lane, items: [], paused: null, current: null };
    case "agent_log": return mock("agent_log", a);
    case "agent_chat_log": return mock("agent_chat_log", { ...a, waitMs: a.wait_ms });
    default: throw `The preview's ${m.name} doesn't do "${String(args.name)}".`;
  }
}
