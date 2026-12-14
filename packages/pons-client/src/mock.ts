// An in-memory sample backend, adapted from apps/desktop/src/mock.ts but
// stateful: landing moves trunk, syncing clears "behind trunk", checks can be
// run, and agents write their log over time and finish on their own. Lets the
// apps be built and demoed with no daemon.

import type { PonsClient } from "./client";
import { parseDiff, slug } from "./format";
import { createMockChats } from "./mockChat";
import type {
  Actor,
  AgentLog,
  AgentName,
  AgentRun,
  CheckResult,
  FileChange,
  LandOutcome,
  Landing,
  LaneView,
  RemoteStatus,
  RepoEntry,
  Review,
  SyncOutcome,
  TestOutcome,
  TestedLanding,
  StorageSummary,
} from "./types";

const claude: Actor = { kind: "agent", name: "claude", model: "claude-opus-5-5" };
const codex: Actor = { kind: "agent", name: "codex", model: "gpt-6" };
const you: Actor = { kind: "human", name: "you", model: null };

const DEMO = "/Users/you/code/demo";
const FLOWFORM = "/Users/you/code/flowform";

const AUTH_DIFF = `diff --git a/src/auth/refresh.ts b/src/auth/refresh.ts
index ce01362..a05ff66 100644
--- a/src/auth/refresh.ts
+++ b/src/auth/refresh.ts
@@ -10,9 +10,17 @@ export async function refresh(session: Session) {
   const current = session.token;
-  const next = await fetchToken(current.refresh);
-  session.token = next;
-  return next;
+  // Two tabs can refresh at once; share one in-flight request.
+  if (!inflight) {
+    inflight = fetchToken(current.refresh).finally(() => {
+      inflight = null;
+    });
+  }
+  const next = await inflight;
+  if (session.token === current) session.token = next;
+  return session.token;
 }
diff --git a/src/auth/refresh.test.ts b/src/auth/refresh.test.ts
new file mode 100644
--- /dev/null
+++ b/src/auth/refresh.test.ts
@@ -0,0 +1,8 @@
+import { refresh } from "./refresh";
+
+test("concurrent refreshes share one request", async () => {
+  const session = fakeSession();
+  await Promise.all([refresh(session), refresh(session)]);
+  expect(fetchCount()).toBe(1);
+});
+
`;

/** A small plausible diff for a lane that has no canned one. */
function genDiff(files: FileChange[], intent: string): string {
  return files
    .map((f) =>
      f.kind === "added"
        ? `diff --git a/${f.path} b/${f.path}
new file mode 100644
--- /dev/null
+++ b/${f.path}
@@ -0,0 +1,5 @@
+// ${intent}
+test("handles the case", () => {
+  expect(run("")).toEqual({});
+  expect(run("a=1")).toEqual({ a: "1" });
+});
`
        : `diff --git a/${f.path} b/${f.path}
index 3b18e51..9c2f0a7 100644
--- a/${f.path}
+++ b/${f.path}
@@ -4,6 +4,9 @@ export function run(input: string) {
   const out: Record<string, string> = {};
-  for (const line of input.split("\\n")) {
+  // ${intent}
+  if (input.trim() === "") return out;
+  for (const line of input.split("\\n")) {
     const [k, v] = line.split("=");
     out[k] = v;
   }
`,
    )
    .join("");
}

interface LaneState {
  view: LaneView;
  checks: CheckResult[];
  diff: string | null; // canned; otherwise generated from files
}
interface RepoState {
  entry: RepoEntry;
  trunk: string;
  trunkCommit: string;
  configured: string[];
  lanes: LaneState[];
  landings: Landing[];
}
interface AgentState {
  run: AgentRun;
  lines: string[];
  startedMs: number;
  lineMs: number;
  frozen: boolean;
}

const delay = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
let counter = 0;
const hex = (n: number) => {
  let s = "";
  while (s.length < n) s += ((Math.imul(++counter, 2654435761) >>> 0) ^ Math.floor(Math.random() * 1e9)).toString(16).padStart(8, "0");
  return s.slice(0, n);
};
const changeId = () => hex(16).replace(/[0-9a-f]/g, (c) => "zyxwvutsrqponmlk"[parseInt(c, 16)]);
const nowSec = () => Math.floor(Date.now() / 1000);

function agentScript(agent: AgentName, task: string, path: string): string[] {
  const impl = path;
  const test = path.replace(/\.ts$/, ".test.ts");
  return [
    `$ ${agent} --task "${task}"`,
    "Reading the repository layout…",
    `Reading ${impl}`,
    "Planning: guard the edge case, then add a test",
    `Editing ${impl} (+6 −1)`,
    `Creating ${test} (+12)`,
    "Running tests…",
    "  14 passed, 0 failed",
    "Writing the handoff note…",
    "Done. Lane is ready for review.",
  ];
}

export function createMockClient(): PonsClient {
  const t0 = nowSec();
  const mkLane = (
    repo: string,
    name: string,
    intent: string,
    actor: Actor,
    thread: string | null,
    age: number,
    files: FileChange[],
    extra: Partial<LaneView> = {},
  ): LaneState => ({
    view: {
      name,
      path: `/Users/you/.pons/lanes/${repo.split("/").pop()}/${name}`,
      change_id: changeId(),
      intent,
      provenance: { actor, thread },
      status: "open",
      created_at: t0 - age,
      commit_id: hex(16),
      files,
      has_conflict: false,
      on_trunk_tip: true,
      ...extra,
    },
    checks: [],
    diff: null,
  });
  const passed = (l: LaneState, name: string, kind: string, tester: string, summary: string, ms: number): CheckResult => ({
    lane: l.view.name, change_id: l.view.change_id, commit_id: l.view.commit_id, name, kind, status: "pass",
    summary, output: "", tester, duration_ms: ms, created_at: nowSec() - 60,
  });

  const authRefresh = mkLane(DEMO, "auth-refresh", "Fix the token refresh race when two tabs refresh at once", claude,
    "t3code:thread/8f2c1a", 1800, [
      { path: "src/auth/refresh.ts", kind: "modified" },
      { path: "src/auth/refresh.test.ts", kind: "added" },
    ]);
  authRefresh.diff = AUTH_DIFF;
  authRefresh.checks = [
    passed(authRefresh, "tests", "command", "command", "exit 0", 8200),
    passed(authRefresh, "tester", "agent", "agent:claude", "Concurrent refreshes now share one request; old tokens are never written back.", 64000),
  ];
  const docsSetup = mkLane(DEMO, "docs-setup", "Document local setup", you, null, 7200,
    [{ path: "README.md", kind: "modified" }], { on_trunk_tip: false });
  const parserEdge = mkLane(DEMO, "parser-edge", "Handle empty input in the config parser", codex,
    "pons:agent/parser-edge", 20, []);

  const billing = mkLane(FLOWFORM, "billing-webhook", "Verify the Stripe signature before parsing the webhook body", claude,
    "t3code:thread/c07d44", 5400, [
      { path: "src/billing/webhook.ts", kind: "modified" },
      { path: "src/billing/webhook.test.ts", kind: "added" },
    ]);
  const uiPolish = mkLane(FLOWFORM, "ui-polish", "Tighten spacing on the form builder toolbar", you, null, 90000,
    [{ path: "src/ui/Toolbar.tsx", kind: "conflict" }], { has_conflict: true });

  const repos: RepoState[] = [
    {
      entry: { path: DEMO, name: "demo", added_at: t0 - 86400 * 30 },
      trunk: "main", trunkCommit: "791b9b985751aaaa", configured: ["tests", "tester"],
      lanes: [authRefresh, docsSetup, parserEdge],
      landings: [
        { change_id: "lskznypqrlns", lane: "greeting", commit_id: "3ca50cee9eb3", intent: "Add a greeting line",
          provenance: { actor: you, thread: null }, landed_at: t0 - 3600 },
        { change_id: "mxnlutxsvlrp", lane: "auth-cache", commit_id: "fc38cc1ab2d4", intent: "Cache the session lookup per request",
          provenance: { actor: claude, thread: "t3code:thread/41ab09" }, landed_at: t0 - 86400 },
        { change_id: "olturlyntzmk", lane: "ci", commit_id: "a1e644d72cf2", intent: "Run tests on every push",
          provenance: { actor: codex, thread: null }, landed_at: t0 - 172800 },
      ],
    },
    {
      entry: { path: FLOWFORM, name: "flowform", added_at: t0 - 86400 * 12 },
      trunk: "main", trunkCommit: "0d4e8a2c91b7bbbb", configured: ["tests"],
      lanes: [billing, uiPolish],
      landings: [
        { change_id: "pqrsmnlkzyxw", lane: "csv-export", commit_id: "5be2d1109a4c", intent: "Export submissions as CSV",
          provenance: { actor: claude, thread: "t3code:thread/9a31f0" }, landed_at: t0 - 21600 },
      ],
    },
  ];

  const agents: AgentState[] = [];
  const addAgent = (repo: string, laneState: LaneState, agent: AgentName, task: string, startedAgoMs: number, lineMs: number, done: boolean) => {
    const path = `src/${slug(task).split("-").slice(0, 2).join("-") || "task"}.ts`;
    const lines = agentScript(agent, task, laneState.view.files[0]?.path ?? path);
    agents.push({
      run: {
        repo, lane: laneState.view.name, lane_path: laneState.view.path, agent,
        model: agent === "claude" ? "claude-opus-5-5" : null, task, pid: 4000 + agents.length * 37,
        log: `/Users/you/.pons/logs/${laneState.view.name}.log`, started_at: nowSec() - Math.floor(startedAgoMs / 1000),
        running: !done, exit_code: done ? 0 : null,
      },
      lines, startedMs: Date.now() - startedAgoMs, lineMs, frozen: done,
    });
  };
  addAgent(DEMO, parserEdge, "codex", parserEdge.view.intent, 4000, 3000, false);
  addAgent(DEMO, authRefresh, "claude", authRefresh.view.intent, 1800_000, 3000, true);
  addAgent(FLOWFORM, billing, "claude", billing.view.intent, 5400_000, 3000, true);
  // The finished agents already show every line.
  for (const a of agents) if (a.frozen) a.startedMs = 0;

  const repo = (path: string): RepoState => {
    const r = repos.find((x) => x.entry.path === path);
    if (!r) throw new Error(`unknown repo ${path}`);
    return r;
  };
  const lane = (path: string, name: string): { r: RepoState; l: LaneState } => {
    const r = repo(path);
    const l = r.lanes.find((x) => x.view.name === name);
    if (!l) throw new Error(`no lane named "${name}"`);
    return { r, l };
  };
  const agentOf = (path: string, name: string) => agents.find((a) => a.run.repo === path && a.run.lane === name);

  /** Advance simulated agents to "now": reveal log lines, finish runs. */
  function tick() {
    for (const a of agents) {
      if (!a.run.running || a.frozen) continue;
      const shown = Math.floor((Date.now() - a.startedMs) / a.lineMs) + 1;
      if (shown >= a.lines.length) {
        a.run.running = false;
        a.run.exit_code = 0;
        const { l } = lane(a.run.repo, a.run.lane);
        if (l.view.files.length === 0) {
          const base = `src/${slug(a.run.task).split("-").slice(0, 2).join("-")}`;
          l.view.files = [
            { path: `${base}.ts`, kind: "modified" },
            { path: `${base}.test.ts`, kind: "added" },
          ];
          l.view.commit_id = hex(16);
        }
      }
    }
  }
  const visibleLines = (a: AgentState) =>
    a.run.running ? a.lines.slice(0, Math.floor((Date.now() - a.startedMs) / a.lineMs) + 1) : a.lines;

  function runChecks(r: RepoState, l: LaneState): CheckResult[] {
    const mk = (name: string, kind: string, tester: string, summary: string, ms: number): CheckResult => ({
      lane: l.view.name, change_id: l.view.change_id, commit_id: l.view.commit_id, name, kind, status: "pass",
      summary, output: "", tester, duration_ms: ms, created_at: nowSec(),
    });
    l.checks = r.configured.map((n) =>
      n === "tests" ? mk("tests", "command", "command", "exit 0", 7400 + Math.floor(Math.random() * 2000))
        : mk(n, "agent", "agent:claude", "Behaves as the intent describes; no regressions found.", 52000),
    );
    return l.checks;
  }

  function reviewOf(r: RepoState, l: LaneState): Review {
    const v = l.view;
    const diff = v.files.length === 0 ? "" : (l.diff ?? genDiff(v.files, v.intent));
    const byPath = new Map(parseDiff(diff).map((f) => [f.path, f]));
    const current = l.checks.filter((c) => c.commit_id === v.commit_id);
    const missing = r.configured.filter((n) => !current.some((c) => c.name === n && c.status === "pass"));
    const running = agentOf(r.entry.path, v.name)?.run.running === true;
    const blockers: string[] = [];
    if (running) blockers.push("an agent is still working in this lane");
    if (v.files.length === 0 && !running) blockers.push("nothing to land yet");
    if (v.has_conflict) blockers.push("has conflicts to resolve");
    else if (!v.on_trunk_tip) blockers.push(`behind trunk; sync ${v.name} then run checks`);
    if (missing.length && v.files.length > 0) blockers.push(`checks not passed: ${missing.map((n) => `${n} (not run)`).join(", ")}`);
    return {
      ...v,
      base_commit_id: r.trunkCommit,
      trunk_commit_id: r.trunkCommit,
      stats: v.files.map((f) => ({ path: f.path, added: byPath.get(f.path)?.added ?? null, deleted: byPath.get(f.path)?.deleted ?? null })),
      diff,
      diff_truncated: false,
      checks: current,
      configured_checks: r.configured,
      require_checks: true,
      ready: blockers.length === 0,
      blockers,
    };
  }

  function doLand(r: RepoState, l: LaneState): LandOutcome {
    const v = l.view;
    if (v.has_conflict) throw new Error("This lane has conflicts. Resolve them first.");
    if (v.files.length === 0) throw new Error("Nothing to land: this lane has no changes.");
    if (agentOf(r.entry.path, v.name)?.run.running) throw new Error("An agent is still working in this lane.");
    const landed = v.commit_id;
    r.landings.unshift({
      change_id: v.change_id, lane: v.name, commit_id: landed.slice(0, 12), intent: v.intent,
      provenance: v.provenance, landed_at: nowSec(),
    });
    r.trunkCommit = landed;
    const next = changeId();
    // The lane continues with a fresh, empty change; other lanes are now behind.
    v.change_id = next; v.commit_id = hex(16); v.files = []; v.intent = ""; l.checks = []; l.diff = null;
    for (const o of r.lanes) if (o !== l) o.view.on_trunk_tip = false;
    return { lane: v.name, change_id: r.landings[0].change_id, commit_id: landed, trunk: r.trunk, next_change_id: next,
      pushed_to: "origin/" + r.trunk, push_error: null };
  }

  const remoteStatus = (r: RepoState): RemoteStatus => ({
    authority: "git", remote: "origin", trunk: r.trunk, trunk_commit_id: r.trunkCommit.slice(0, 12),
    remote_commit_id: r.trunkCommit.slice(0, 12), ahead: 0, behind: 0,
  });

  return {
    async repos() {
      await delay(120);
      return repos.map((r) => ({ ...r.entry }));
    },
    async remote(path) {
      await delay(80);
      return remoteStatus(repo(path));
    },
    async storage(path): Promise<StorageSummary> {
      await delay(80);
      const G = 1_000_000_000;
      return {
        measured_at: Math.floor(Date.now() / 1000) - 120,
        measuring: false,
        lanes: repo(path).lanes.map((l) => ({ lane: l.view.name, status: l.view.status === "landed" ? "landed" : "open" })),
        total: { bytes: 42 * G, own: 31 * G, entries: 1 },
        reclaimable: { bytes: 19 * G, own: 19 * G, entries: 1 },
        trash: { bytes: 0.3 * G, own: 0.3 * G, entries: 1 },
        archive: { bytes: 220_000, own: 220_000, entries: 1 },
      };
    },
    async lanes(path) {
      await delay(120);
      tick();
      return repo(path).lanes.map((l) => ({ ...l.view, files: [...l.view.files] }));
    },
    async review(path, name) {
      await delay(150);
      tick();
      const { r, l } = lane(path, name);
      return reviewOf(r, l);
    },
    async laneNew(path, name, intent) {
      await delay(200);
      const r = repo(path);
      if (r.lanes.some((l) => l.view.name === name)) throw new Error(`a lane named "${name}" already exists`);
      const l = mkLane(path, name, intent, you, null, 0, []);
      r.lanes.unshift(l);
      return { ...l.view };
    },
    async sync(path, name) {
      await delay(500);
      const r = repo(path);
      const targets = name === null ? r.lanes : [lane(path, name).l];
      let moved = false;
      let conflict = false;
      for (const l of targets) {
        if (!l.view.on_trunk_tip) {
          l.view.on_trunk_tip = true;
          l.view.commit_id = hex(16);
          moved = true;
        }
        conflict ||= l.view.has_conflict;
      }
      const out: SyncOutcome = { target: name ?? "all lanes", moved, has_conflict: conflict, trunk_commit_id: r.trunkCommit.slice(0, 12) };
      return out;
    },
    async test(path, name) {
      await delay(1600);
      const { r, l } = lane(path, name);
      if (l.view.files.length === 0) throw new Error("Nothing to check: this lane has no changes.");
      const results = runChecks(r, l);
      const out: TestOutcome = { lane: name, commit_id: l.view.commit_id, config_source: "trunk", results, passed: results.every((c) => c.status === "pass") };
      return out;
    },
    async land(path, name) {
      await delay(500);
      const { r, l } = lane(path, name);
      return doLand(r, l);
    },
    async landTested(path, name) {
      await delay(1600);
      const { r, l } = lane(path, name);
      if (l.view.files.length === 0) throw new Error("Nothing to land: this lane has no changes.");
      const results = runChecks(r, l);
      const test: TestOutcome = { lane: name, commit_id: l.view.commit_id, config_source: "trunk", results, passed: results.every((c) => c.status === "pass") };
      const out: TestedLanding = { test, land: test.passed ? doLand(r, l) : null };
      return out;
    },
    async log(path, limit = 100) {
      await delay(100);
      return repo(path).landings.slice(0, limit).map((x) => ({ ...x }));
    },
    async agents(path) {
      await delay(80);
      tick();
      return agents
        .filter((a) => path === null || a.run.repo === path)
        .map((a) => ({ ...a.run }))
        .sort((a, b) => Number(b.running) - Number(a.running) || b.started_at - a.started_at);
    },
    async agentLog(path, name) {
      await delay(80);
      tick();
      const a = agentOf(path, name);
      if (!a) throw new Error(`no agent has run in lane "${name}"`);
      const lines = visibleLines(a);
      const out: AgentLog = { ...a.run, output: lines.join("\n") + "\n", truncated: false };
      return out;
    },
    async agentStop(path, name) {
      await delay(200);
      tick();
      const a = agentOf(path, name);
      if (!a) throw new Error(`no agent has run in lane "${name}"`);
      if (a.run.running) {
        a.lines = [...visibleLines(a), "^C stopped by you"];
        a.run.running = false;
        a.run.exit_code = 143;
        a.frozen = true;
        a.startedMs = 0;
      }
      return { ...a.run };
    },
    async chatAgentOptions() {
      return { settings: { orchestrator: { subscription: "claude" }, subscriptions: {
        claude: { enabled: true, roles: ["orchestrator"], models: ["opus", "sonnet", "haiku"] },
        codex: { enabled: true, roles: ["orchestrator"], models: ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"] },
      } }, status: [{ name: "claude", installed: true, detected_models: [] }, { name: "codex", installed: true, detected_models: [] }], efforts: ["low", "medium", "high", "xhigh", "max"] };
    },
    async agentStart(path, name, task, agentName, model = null) {
      await delay(300);
      const agent: AgentName = agentName ?? "claude";
      const { l } = lane(path, name);
      const prev = agentOf(path, name);
      if (prev?.run.running) throw new Error(`an agent is already running in "${name}"`);
      if (prev) agents.splice(agents.indexOf(prev), 1);
      l.view.provenance = { actor: { kind: "agent", name: agent, model: model ?? (agent === "claude" ? "claude-opus-5-5" : "gpt-6") }, thread: `pons:agent/${name}` };
      if (!l.view.intent) l.view.intent = task;
      addAgent(path, l, agent, task, 0, 2500, false);
      const a = agents[agents.length - 1];
      a.run.model = model ?? a.run.model;
      return { ...a.run };
    },
    async laneDescribe(path, name, intent) {
      await delay(120);
      const { l } = lane(path, name);
      l.view.intent = intent;
      return { ...l.view };
    },
    async laneRemove(path, name) {
      await delay(200);
      const r = repo(path);
      const { l } = lane(path, name);
      r.lanes.splice(r.lanes.indexOf(l), 1);
      return { removed: name };
    },
    async approve(path, name) {
      await delay(200);
      const { l } = lane(path, name);
      return {
        lane: name, change_id: l.view.change_id, commit_id: l.view.commit_id, tree_id: hex(16), parent_id: hex(16),
        actor: you, files: l.view.files.map((f) => f.path), created_at: nowSec(),
      };
    },
    async devices() {
      await delay(80);
      const gb = 1024 ** 3;
      const studioRun = {
        id: "r1", device: "studio", repo: repos[0]?.entry.path ?? "/Users/you/code/demo", lane: "auth-refresh",
        commit_id: hex(16), state: "running" as const, summary: "1 check(s)", started_at: nowSec() - 40,
      };
      const laptopRun = {
        id: "r0", device: "laptop", repo: repos[0]?.entry.path ?? "/Users/you/code/demo", lane: "parser-edge",
        commit_id: hex(16), state: "pass" as const, summary: "tests pass", started_at: nowSec() - 9000, finished_at: nowSec() - 8700,
      };
      return {
        devices: [
          {
            name: "studio", connection: "ssh" as const, url: "", ssh: "studio-agent",
            labels: ["macos", "arm64", "cpus:14", "mem:36g", "node", "git", "xcode"], owner_labels: [],
            info: { hostname: "studio", os: "macos", arch: "arm64", cpus: 14, memory_bytes: 36 * gb, tools: ["node", "git", "xcode"], version: "" },
            added_at: t0 - 86400 * 3, online: true, last_seen: nowSec() - 20, last_run: studioRun,
          },
          {
            name: "laptop", connection: "ssh" as const, url: "", ssh: "me@laptop",
            labels: ["windows", "x86_64", "cpus:22", "mem:63g", "cargo", "node", "git"], owner_labels: ["builds"],
            info: { hostname: "LAPTOP", os: "windows", arch: "x86_64", cpus: 22, memory_bytes: 63 * gb, tools: ["cargo", "node", "git"], version: "" },
            added_at: t0 - 86400, online: false, last_seen: nowSec() - 7200, last_run: laptopRun,
          },
        ],
        routes: {},
        joined: [],
        runs: [studioRun, laptopRun],
      };
    },
    ...createMockChats({
      repos: () => repos.map((r) => r.entry.path),
      lanes: (path) => repo(path).lanes.map((l) => l.view),
      agentLines: (path, name) => {
        tick();
        const a = agentOf(path, name);
        return a ? { run: { ...a.run }, lines: visibleLines(a) } : null;
      },
    }),
  };
}

/** One shared in-memory backend, for apps that just want sample data. */
export const mockClient: PonsClient = createMockClient();
