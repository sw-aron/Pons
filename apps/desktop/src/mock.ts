// A sample repo for running the UI in a plain browser (no Tauri). Only used
// when `inTauri` is false.

import type { Conversation } from "./threadRules";
import type { AgentSetup } from "./generalSetupRules";
import type {
  PairedDevice, Connector, ConnectorClient, ConnectorList, ConnectorSignIn,
  AgentRun, AgentRunRecord, Asset, CheckpointList, CostGroup, CostReport, Issue, IssueEdit, Landing, LaneView,
  AgentOptions, AgentSettings, ApprovalMode, Decision, GitAccount, McpConnection, GithubApp, GithubAppStatus, NotifyKindSetting, PublishStatus, QueueEntry, RemoteAccessStatus, RemoteListener, RemoteStatus, Review, RunTotals, SecretInfo, SecretRequest, TailscaleState, TaskView, UpdateInfo, WhyOutcome,
} from "./api";

import pkg from "../package.json";
import { mockWaiting, mockWaitingAnswer } from "./mockWaiting";
import { mockMachines } from "./mockMachines";

const now = Math.floor(Date.now() / 1000);

// Tours in the browser preview: state lives in localStorage. Query params
// reset it so both tours can be tried:
//   ?tour=first            fresh install: the first-run tour
//   ?tour=whatsnew         an update from the oldest version: every what's-new entry
//   ?whatsnew=0.1.0        an update from 0.1.0: entries newer than that
const TOUR_KEY = "pons.tours";

// Settings › Paired devices (#146): the owner's phone (with pushes), a
// machine from Devices (#134) and a laptop that was never used.
let pairedDevices: PairedDevice[] = [
  { id: "13101017", name: "phone", kind: "phone", scope: "admin", created_at: now - 86400 * 3, purpose: "phone",
    last_seen_at: now - 240, last_seen_addr: "100.101.42.7", pushes: 1, push_platforms: ["ios"] },
  { id: "9c2e41aa", name: "mac-mini", kind: "machine", scope: "admin", created_at: now - 86400 * 9, purpose: "device-runner",
    last_seen_at: now - 3 * 3600, last_seen_addr: "100.88.3.21", pushes: 0, push_platforms: [] },
  { id: "5fd0b7e3", name: "laptop", kind: "other", scope: "write", created_at: now - 86400 * 30,
    last_seen_at: null, last_seen_addr: null, pushes: 0, push_platforms: [] },
];
const mockMcp = {
  pons: true,
  claude: { cli: true, registered: false },
  codex: { cli: true, registered: true },
};
function tourParams() {
  if (typeof window === "undefined") return;
  const q = new URLSearchParams(window.location.search);
  const tour = q.get("tour");
  const from = q.get("whatsnew") ?? (tour === "whatsnew" ? "0.0.0" : null);
  try {
    if (tour === "first") localStorage.removeItem(TOUR_KEY);
    else if (from) localStorage.setItem(TOUR_KEY, JSON.stringify({ firstRunDone: true, lastSeenVersion: from }));
  } catch {
    /* no storage: the preview starts as a fresh install every time */
  }
}
tourParams();
function readTours(): unknown {
  try {
    const raw = localStorage.getItem(TOUR_KEY);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}
const REPO = "/Users/you/code/demo";
const GENERAL_CHAT = "@general";
// Same name as REPO, to show how clashing project names are told apart.
const FORK = "/Users/you/forks/demo";
const NO_REMOTE = "/Users/you/code/flowform";

// Per repo: the sample repo uses git authority and PR mode; the fork is
// local authority (landing there leaves origin behind); flowform has no
// remote until you add one.
const remotes: Record<string, RemoteStatus> = {
  [REPO]: { authority: "git", remote: "origin", trunk: "main", trunk_commit_id: "791b9b985751", remote_commit_id: "791b9b985751", ahead: 2, behind: 0, land_via: "pr" },
  [FORK]: { authority: "local", remote: "origin", trunk: "main", trunk_commit_id: "791b9b985751", remote_commit_id: "791b9b985751", ahead: 0, behind: 0, land_via: "push" },
  [NO_REMOTE]: { authority: "local", remote: null, trunk: "main", trunk_commit_id: "44aa12cd9e01", remote_commit_id: null, ahead: 0, behind: 0, land_via: "push" },
};
function remoteOf(repo: unknown): RemoteStatus {
  return remotes[String(repo)] ?? remotes[REPO];
}
/** Land in the sample repo: what reaches the remote depends on its authority. */
function mockLand(repo: unknown, lane: string) {
  const r = remoteOf(repo);
  const out = { lane, change_id: "x", commit_id: "5e5e5e5e5e5e", trunk: "main", next_change_id: "y" };
  r.trunk_commit_id = out.commit_id;
  if (r.authority === "git" && r.land_via === "pr") {
    r.ahead++;
    return { ...out, publish_pending: true };
  }
  if (r.authority === "git" && r.remote) {
    r.remote_commit_id = r.trunk_commit_id;
    return { ...out, pushed_to: r.remote };
  }
  if (r.remote_commit_id) r.ahead++;
  return out;
}

const claude = { kind: "agent" as const, name: "claude", model: "claude-opus-5-5" };
const codex = { kind: "agent" as const, name: "codex", model: "gpt-6" };
const you = { kind: "human" as const, name: "you", model: null };

const lanes: LaneView[] = [
  {
    name: "auth-refresh",
    path: "/Users/you/.pons/lanes/demo/auth-refresh",
    change_id: "zrrkxvylplulmnop",
    intent: "Fix the token refresh race when two tabs refresh at once",
    provenance: { actor: claude, thread: "t3code:thread/8f2c1a" },
    status: "open",
    created_at: now - 1800,
    commit_id: "6007ef098bbbc1d2",
    files: [
      { path: "src/auth/refresh.ts", kind: "modified" },
      { path: "src/auth/refresh.test.ts", kind: "added" },
    ],
    has_conflict: false,
    on_trunk_tip: true,
    scope: { globs: ["src/auth/**"], exclusive: true },
    note: {
      lane: "auth-refresh",
      text: "Refresh now shares one in-flight request. Done: the fix and a test for two concurrent refreshes.\nNext: the logout path still races; left a TODO in session.ts. pons.toml change needs your approval.",
      actor: "agent:claude@claude-opus-5-5",
      change_id: "zrrkxvylplulmnop",
      updated_at: now - 240,
    },
    issue: { id: 3, key: "#42", number: 42, title: "Token refresh races across tabs", url: "https://github.com/you/demo/issues/42", state: "open", labels: ["type: bug", "P1: high"] },
  },
  {
    name: "docs-setup",
    path: "/Users/you/.pons/lanes/demo/docs-setup",
    change_id: "slmnmnllystnabcd",
    intent: "Document local setup",
    provenance: { actor: you, thread: null },
    status: "open",
    created_at: now - 7200,
    commit_id: "b014549f352f0000",
    files: [{ path: "README.md", kind: "modified" }, { path: "docs/setup.md", kind: "added" }],
    has_conflict: false,
    on_trunk_tip: false,
    scope: null,
    note: null,
    issue: null,
  },
  {
    name: "parser-edge",
    path: "/Users/you/.pons/lanes/demo/parser-edge",
    change_id: "qwerpoiuasdfzxcv",
    intent: "Handle empty input in the config parser",
    provenance: { actor: codex, thread: "pons:agent/parser-edge" },
    status: "open",
    created_at: now - 300,
    commit_id: "1f8cc65368bf1111",
    files: [{ path: "src/config/parse.ts", kind: "conflict" }, { path: "src/auth/session.ts", kind: "modified" }],
    has_conflict: true,
    on_trunk_tip: true,
    scope: { globs: ["src/config/**"], exclusive: false },
    note: null,
    issue: { id: 5, key: "L5", number: null, title: "Config parser crashes on empty input", url: null, state: "open", labels: ["type: bug"] },
  },
  {
    // Landed earlier and continues with a fresh, empty change.
    name: "rate-limit",
    path: "/Users/you/.pons/lanes/demo/rate-limit",
    change_id: "vvkqmzoplsnrtyui",
    intent: "",
    provenance: { actor: you, thread: null },
    status: "open",
    created_at: now - 5400,
    commit_id: "e3e3e3e3e3e30000",
    files: [],
    has_conflict: false,
    on_trunk_tip: true,
    scope: null,
    note: null,
    issue: null,
  },
];

// Tasks (#79) in the sample repo, one tree of each shape so the sidebar
// (#81) shows them all: a root's own small task (1 layer), root -> workers
// (2 layers, with an attempt B), and root -> coordinators -> workers (3).
function taskLane(name: string, intent: string, actor: typeof claude, ago: number, files: string[]): LaneView {
  return {
    name, path: `/Users/you/.pons/lanes/demo/${name}`, change_id: `${name.replace(/[^a-z]/g, "")}zzzzzzzzzzzzzzzz`.slice(0, 16),
    intent, provenance: { actor, thread: `pons:agent/${name}` }, status: "open", created_at: now - ago,
    commit_id: "c0ffee0000000000", files: files.map((path) => ({ path, kind: "modified" as const })),
    has_conflict: false, on_trunk_tip: true, scope: null, note: null, issue: null,
  };
}
const landedLane = (name: string): LaneView => ({ ...taskLane(name, "", claude, 90000, []), status: "landed" });
const TASK_LANES = new Set<string>();
lanes.push(
  // Landed with nothing new: under "Inactive" in the sidebar.
  landedLane("login-copy"), landedLane("greeting"), landedLane("release-notes"),
  // Landed, then changed again: stays visible.
  { ...landedLane("footer-links"), files: [{ path: "web/footer.tsx", kind: "modified" }] },
  taskLane("logout-race", "Close the logout race in session.ts", claude, 1500, ["src/auth/session.ts"]),
  taskLane("logout-race-b", "Close the logout race in session.ts", codex, 400, ["src/auth/session.ts"]),
  taskLane("refund-api", "Refund API", claude, 3600, []),
  taskLane("refund-endpoint", "Refund endpoint", claude, 3400, ["src/pay/refund.ts", "src/pay/refund.test.ts"]),
  taskLane("refund-webhooks", "Refund webhooks", codex, 180, ["src/pay/webhooks.ts"]),
  taskLane("checkout-ui", "Checkout UI", claude, 3500, []),
  taskLane("checkout-cart", "Cart summary", claude, 3300, ["web/cart.tsx"]),
  taskLane("checkout-form", "Address form", codex, 3200, ["web/address.tsx"]),
  taskLane("checkout-pay", "Pay button states", claude, 3100, ["web/pay.tsx"]),
);
lanes.forEach((l) => { if (l.provenance.thread?.startsWith("pons:agent/") && l.name !== "parser-edge") TASK_LANES.add(l.name); });
type MockTask = Omit<TaskView, "attempt" | "can_retry" | "can_land" | "max_attempts" | "layer" | "created_at" | "updated_at" | "tasks"> &
  { attempt?: number; tasks?: MockTask[]; ago?: number };
function mockTask(t: MockTask, layer = 1, parent: string | null = null): TaskView {
  const attempt = t.attempt ?? (t.lane ? 1 : 0);
  const lane = t.lane ?? null;
  const at = now - (t.ago ?? 600);
  return {
    ...t, layer, parent, max_attempts: 2, created_at: at, updated_at: at, attempt,
    attempts: t.attempts ?? (lane && t.kind !== "root" ? [{ n: 1, lane, started_at: at }] : []),
    can_retry: t.status === "failed" && t.kind === "worker" && attempt < 2,
    can_land: t.status === "done" || t.status === "ready",
    tasks: (t.tasks ?? []).map((c) => mockTask(c, layer + 1, t.id)),
  };
}
const tasks: TaskView[] = [
  mockTask({
    id: "t7", goal: "Payments v2", kind: "root", status: "running", step: "subtasks", steps: ["tester"], ago: 3700,
    tasks: [
      { id: "t8", goal: "Refund API", kind: "coordinator", lane: "refund-api", status: "running", step: "subtasks", steps: ["reviewer"], ago: 3600,
        tasks: [
          { id: "t10", goal: "Refund endpoint", kind: "worker", lane: "refund-endpoint", status: "done", ago: 3400 },
          { id: "t11", goal: "Refund webhooks", kind: "worker", lane: "refund-webhooks", status: "running", step: "coder", ago: 180 },
        ] },
      { id: "t9", goal: "Checkout UI", kind: "coordinator", lane: "checkout-ui", status: "failed", reason: "sub-task t14 failed", ago: 3500,
        tasks: [
          { id: "t12", goal: "Cart summary", kind: "worker", lane: "checkout-cart", status: "done", ago: 3300 },
          { id: "t13", goal: "Address form", kind: "worker", lane: "checkout-form", status: "done", ago: 3200 },
          { id: "t14", goal: "Pay button states", kind: "worker", lane: "checkout-pay", status: "failed", reason: "tests failed: pay.test.tsx", ago: 3100 },
        ] },
    ],
  }),
  mockTask({
    id: "t4", goal: "Token refresh across tabs", kind: "root", status: "running", step: "subtasks", steps: ["tester", "reviewer"], ago: 2000,
    tasks: [
      { id: "t5", goal: "Share one in-flight refresh", kind: "worker", lane: "auth-refresh", status: "done", ago: 1800 },
      { id: "t6", goal: "Close the logout race", kind: "worker", lane: "logout-race-b", status: "running", step: "tester", attempt: 2, ago: 400,
        attempts: [
          { n: 1, lane: "logout-race", started_at: now - 1500 },
          { n: 2, lane: "logout-race-b", started_at: now - 400, previous_failure: "the agent exited 1" },
        ] },
    ],
  }),
  mockTask({ id: "t2", goal: "Handle empty input in the config parser", kind: "root", lane: "parser-edge", status: "running", step: "coder", ago: 300 }),
  mockTask({ id: "t1", goal: "Fix typo in README", kind: "root", status: "landed", ago: 90000, landed_at: now - 86000 }),
];

const diff = `diff --git a/src/auth/refresh.ts b/src/auth/refresh.ts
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

function totals(runs: AgentRunRecord[]): RunTotals {
  const t: RunTotals = {
    runs: 0, fix_runs: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0,
    total_tokens: 0, cost_usd: null, runs_without_cost: 0, duration_ms: 0, agents: [],
  };
  for (const r of runs) {
    t.runs++;
    if (r.kind === "fix") t.fix_runs++;
    t.input_tokens += r.input_tokens ?? 0;
    t.output_tokens += r.output_tokens ?? 0;
    t.cache_read_tokens += r.cache_read_tokens ?? 0;
    t.cache_write_tokens += r.cache_write_tokens ?? 0;
    t.total_tokens += (r.input_tokens ?? 0) + (r.output_tokens ?? 0) + (r.cache_read_tokens ?? 0) + (r.cache_write_tokens ?? 0);
    if (r.cost_usd !== null) t.cost_usd = (t.cost_usd ?? 0) + r.cost_usd;
    else if (r.input_tokens !== null) t.runs_without_cost++;
    t.duration_ms += r.duration_ms ?? 0;
    const label = r.model ? `${r.agent}@${r.model}` : r.agent;
    if (!t.agents.includes(label)) t.agents.push(label);
  }
  return t;
}

const run = (id: string, lane: string, change: string, agent: string, model: string | null, kind: string, task: string,
  ago: number, mins: number, inTok: number, outTok: number, cache: number, cost: number | null): AgentRunRecord => ({
  id, lane, change_id: change, agent, model, kind, task, started_at: now - ago, ended_at: now - ago + mins * 60,
  duration_ms: mins * 60000, exit_code: 0, input_tokens: inTok, output_tokens: outTok, cache_read_tokens: cache,
  cache_write_tokens: Math.round(cache / 10), cost_usd: cost, num_turns: Math.round(mins * 2),
});

const runs: AgentRunRecord[] = [
  run("r1", "auth-cache", "mxnlutxsvlrp", "claude", "claude-opus-5-5", "task", "Cache the session lookup per request", 90000, 9, 21000, 6400, 180000, 0.61),
  run("r2", "ci", "olturlyntzmk", "codex", "gpt-6", "task", "Run tests on every push", 175000, 4, 12000, 3100, 40000, null),
  run("r3", "auth-refresh", "zrrkxvylplulmnop", "claude", "claude-opus-5-5", "task", "Fix the token refresh race when two tabs refresh at once", 1800, 6, 18000, 5200, 140000, 0.42),
  run("r4", "auth-refresh", "zrrkxvylplulmnop", "claude", "claude-sonnet-5-5", "fix", "Fix failing check: tests", 900, 2, 7000, 1500, 52000, 0.08),
  run("r5", "parser-edge", "qwerpoiuasdfzxcv", "codex", "gpt-6", "task", "Handle empty input in the config parser", 300, 5, 15000, 2800, 60000, null),
];

const approvals: Record<string, boolean> = {};

function review(lane: string): Review {
  const view = lanes.find((l) => l.name === lane) ?? lanes[0];
  const rules = view.name === "auth-refresh"
    ? { out_of_scope: [], protected_files: ["pons.toml"] }
    : view.name === "parser-edge"
      ? { out_of_scope: ["src/auth/session.ts"], protected_files: [] }
      : { out_of_scope: [], protected_files: [] };
  const approval = approvals[view.name]
    ? { lane: view.name, change_id: view.change_id, commit_id: view.commit_id, tree_id: "t", parent_id: "p", actor: you, files: rules.protected_files, created_at: now - 5 }
    : null;
  const secrets = view.name === "docs-setup"
    ? [{ path: "docs/setup.md", line: 14, kind: "Stripe secret key", redacted: "sk_live…32 chars" },
       { path: "docs/setup.md", line: 22, kind: "password assignment", redacted: "pass…18 chars" }]
    : [];
  const laneRuns = runs.filter((r) => r.change_id === view.change_id);
  const blocked = view.has_conflict || !view.on_trunk_tip;
  return {
    ...view,
    base_commit_id: "791b9b985751aaaa",
    trunk_commit_id: "791b9b985751aaaa",
    stats: view.files.map((f, i) => ({ path: f.path, added: 9 - i * 2, deleted: i === 0 ? 3 : 0 })),
    diff: view.name === "auth-refresh" ? diff : "",
    diff_truncated: false,
    checks:
      view.name === "auth-refresh"
        ? [
            {
              lane, change_id: view.change_id, commit_id: view.commit_id, name: "tests", kind: "command",
              status: "pass", summary: "exit 0", output: "", tester: "command", duration_ms: 8200, created_at: now - 60,
            },
            {
              lane, change_id: view.change_id, commit_id: view.commit_id, name: "tester", kind: "agent",
              status: "pass", summary: "Concurrent refreshes now share one request; old tokens are never written back.",
              output: "", tester: "agent:claude", duration_ms: 64000, created_at: now - 50,
            },
          ]
        : view.files.length === 0
          ? [
              // A result from an earlier run on this same empty version: stale.
              {
                lane, change_id: view.change_id, commit_id: view.commit_id, name: "tester", kind: "agent",
                status: "fail", summary: "Nothing to test: the lane has no changes.", output: "", tester: "agent:claude",
                duration_ms: 21000, created_at: now - 3000,
              },
            ]
          : [],
    configured_checks: ["tests", "tester"],
    require_checks: true,
    ...rules,
    approval,
    secrets,
    runs: laneRuns.length ? totals(laneRuns) : null,
    ready: !blocked && view.name === "auth-refresh" && !!approval,
    blockers: [
      ...(rules.out_of_scope.length ? [`out of scope (${view.scope?.globs.join(", ")}): ${rules.out_of_scope.join(", ")}`] : []),
      ...(rules.protected_files.length && !approval ? [`needs human approval: ${rules.protected_files.join(", ")}; a human runs \`pons approve ${view.name}\``] : []),
      ...(secrets.length ? ["possible secrets: docs/setup.md:14 (Stripe secret key), docs/setup.md:22 (password assignment)"] : []),
    ].concat(view.has_conflict
      ? ["has conflicts to resolve"]
      : !view.on_trunk_tip
        ? ["behind trunk; run `pons sync docs-setup` then `pons test docs-setup`"]
        : view.name === "auth-refresh"
          ? []
          : view.files.length === 0
            ? ["no changes to land"]
            : ["checks not passed: tests (not run), tester (not run)"]),
  };
}

const landings: Landing[] = [
  { change_id: "pqmzvnwotrsk", lane: "rate-limit", commit_id: "9d1e7c02aa41", intent: "Rate-limit the login endpoint",
    provenance: { actor: claude, thread: "t3code:thread/77ce10" }, landed_at: now - 1200,
    published: false, publish_state: "checks_pending", pr_url: "https://github.com/you/demo/pull/58", pr_number: 58, publish_detail: null },
  { change_id: "lskznypqrlns", lane: "greeting", commit_id: "3ca50cee9eb3", intent: "Add a greeting line",
    provenance: { actor: you, thread: null }, landed_at: now - 3600,
    published: false, publish_state: "unpublished", pr_url: null, pr_number: null, publish_detail: null },
  { change_id: "mxnlutxsvlrp", lane: "auth-cache", commit_id: "fc38cc1ab2d4", intent: "Cache the session lookup per request",
    provenance: { actor: claude, thread: "t3code:thread/41ab09" }, landed_at: now - 86400,
    published: true, publish_state: "merged", pr_url: "https://github.com/you/demo/pull/55", pr_number: 55, publish_detail: null },
  { change_id: "olturlyntzmk", lane: "ci", commit_id: "a1e644d72cf2", intent: "Run tests on every push",
    provenance: { actor: codex, thread: null }, landed_at: now - 172800,
    published: true, publish_state: null, pr_url: null, pr_number: null, publish_detail: null },
];

let queue: QueueEntry[] = [
  { lane: "auth-refresh", position: 1, status: "queued", reason: null, added_at: now - 400, updated_at: now - 400 },
  { lane: "parser-edge", position: 2, status: "failed", reason: "lane \"parser-edge\" conflicts with trunk after syncing; resolve the conflicts in the lane, then land again", added_at: now - 900, updated_at: now - 200 },
];

function publishStatus(): PublishStatus {
  return {
    land_via: "pr", authority: "git", remote: "origin", trunk: "main", root: REPO, fetch_error: null,
    landings: [
      { change_id: "pqmzvnwotrsk", lane: "rate-limit", commit_id: "9d1e7c02aa41", intent: "Rate-limit the login endpoint",
        message: "Rate-limit the login endpoint", state: "checks_pending", issue: 51,
        pr: { number: 58, url: "https://github.com/you/demo/pull/58", branch: "pons/rate-limit-pqmzvnwo", head_commit: "9d1e7c02aa41", state: "checks_pending", updated_at: now - 60 } },
      { change_id: "lskznypqrlns", lane: "greeting", commit_id: "3ca50cee9eb3", intent: "Add a greeting line",
        message: "Add a greeting line", state: "unpublished", pr: null },
    ],
  };
}

let nextIssue = 7;
const issues: Issue[] = [
  { id: 3, number: 42, url: "https://github.com/you/demo/issues/42", key: "#42", title: "Token refresh races across tabs",
    body: "Two tabs refreshing at the same moment both write a token; the older one can win and log the user out.\n\nRepro: open two tabs, wait for expiry.",
    state: "open", labels: ["type: bug", "P1: high"], milestone: "M2", assignee: "you", author: "human:you",
    created_at: now - 260000, updated_at: now - 1800, pending_sync: false,
    comments: [
      { id: 1, url: "https://github.com/you/demo/issues/42#issuecomment-1", author: "human:sam", body: "Seeing this daily on staging.", created_at: now - 200000 },
      { id: 2, url: null, author: "agent:claude@claude-opus-5-5", body: "Working on it in lane auth-refresh.", created_at: now - 1700 },
    ] },
  { id: 4, number: 51, url: "https://github.com/you/demo/issues/51", key: "#51", title: "Rate-limit the login endpoint",
    body: "Brute force protection: 10 attempts per minute per IP.", state: "open", labels: ["type: feature", "area: auth"],
    milestone: "M2", assignee: null, author: "human:you", created_at: now - 400000, updated_at: now - 1200, pending_sync: false, comments: [] },
  { id: 5, number: null, url: null, key: "L5", title: "Config parser crashes on empty input",
    body: "`parse(\"\")` throws instead of returning defaults.", state: "open", labels: ["type: bug"], milestone: null, assignee: null,
    author: "agent:codex@gpt-6", created_at: now - 3000, updated_at: now - 3000, pending_sync: true, comments: [] },
  { id: 6, number: 39, url: "https://github.com/you/demo/issues/39", key: "#39", title: "Document local setup",
    body: "", state: "closed", labels: ["type: docs"], milestone: "M1", assignee: null, author: "human:you",
    created_at: now - 900000, updated_at: now - 86400, pending_sync: false, comments: [] },
];

function findIssue(sel: unknown): Issue {
  const key = String(sel);
  const i = issues.find((x) => x.key === key || String(x.number) === key.replace(/^#/, "") || `L${x.id}` === key);
  if (!i) throw `no issue ${key}`;
  return i;
}

function costReport(sinceDays: number | null): CostReport {
  const list = runs.filter((r) => sinceDays === null || r.started_at >= now - sinceDays * 86400).sort((a, b) => a.started_at - b.started_at);
  const group = (key: (r: AgentRunRecord) => string): CostGroup[] => {
    const m = new Map<string, AgentRunRecord[]>();
    for (const r of list) m.set(key(r), [...(m.get(key(r)) ?? []), r]);
    return [...m.entries()].map(([k, rs]) => ({ key: k, ...totals(rs) })).sort((a, b) => (b.cost_usd ?? 0) - (a.cost_usd ?? 0));
  };
  return {
    lane: null, since_days: sinceDays, total: totals(list), runs: list,
    by_lane: group((r) => r.lane), by_agent: group((r) => (r.model ? `${r.agent}@${r.model}` : r.agent)),
  };
}

function checkpoints(lane: string): CheckpointList {
  const view = lanes.find((l) => l.name === lane) ?? lanes[0];
  return {
    lane, change_id: view.change_id,
    checkpoints: [
      { commit_id: view.commit_id, time: now - 120, operation: `pons: snapshot ${lane}`, files: view.files, summary: "src/auth/refresh.test.ts added", current: true },
      { commit_id: "a8c1f00d93e2", time: now - 600, operation: `pons: snapshot ${lane}`, files: view.files.slice(0, 1), summary: "src/auth/refresh.ts modified (+8 −3)", current: false },
      { commit_id: "4b2e9a17c0d5", time: now - 1500, operation: `pons: snapshot ${lane}`, files: view.files.slice(0, 1), summary: "src/auth/refresh.ts modified (+2)", current: false },
      { commit_id: "e01c7d3b5f68", time: now - 1800, operation: `pons: lane new ${lane}`, files: [], summary: "started from trunk", current: false },
    ],
  };
}

// MCP connections (L127): one connected, one never signed in, one bearer whose server is down.
const mcpConnections: McpConnection[] = [
  { name: "docs", url: "https://mcp.example.com/mcp", transport: "http", auth: "oauth", global: false, repos: [REPO],
    created_at: now - 86400 * 2, oauth: { issuer: "https://auth.example.com", signed_in_at: now - 86400, expires_at: now + 3000,
      refreshable: true, expired: false }, in_scope: null, status: "ready", status_text: "connected" },
  { name: "tracker", url: "https://tracker.example.com/mcp", transport: "http", auth: "oauth", global: false, created_at: now - 3600,
    in_scope: null, status: "signed_out", status_text: "never signed in" },
  { name: "search", url: "https://search.example.com/mcp", transport: "http", auth: "secret:STRIPE_KEY", global: true,
    created_at: now - 86400 * 9, in_scope: null, status: "ready", status_text: "connected" },
];
const mcpSignIns = new Map<string, { started: number }>();

// Connectors (L143): the CLIs' servers. A sign-in "finishes in the browser" after 3 s.
const mockConnectors: Connector[] = [
  { name: "foundation", client: "claude", scope: "user", transport: "http", url: "https://foundation.example/mcp", enabled: true,
    status: "connected", status_text: "Connected", checked_at: Date.now(), can_sign_in: true, can_remove: true },
  { name: "github", client: "claude", scope: "user", transport: "http", url: "https://api.githubcopilot.com/mcp/", enabled: true,
    status: "needs_sign_in", status_text: "Needs sign-in", checked_at: Date.now(), can_sign_in: true, can_remove: true },
  { name: "github", client: "codex", scope: "user", transport: "http", url: "https://api.githubcopilot.com/mcp/", enabled: true,
    status: "needs_sign_in", status_text: "Needs sign-in", checked_at: Date.now(), can_sign_in: true, can_remove: true },
  { name: "slack", client: "codex", scope: "user", transport: "http", url: "https://mcp.slack.example/mcp", enabled: true,
    status: "connected", status_text: "Connected", checked_at: Date.now(), can_sign_in: true, can_remove: true },
  { name: "claude.ai Figma", client: "claude", scope: "other", transport: "unknown", enabled: true,
    status: "connected", status_text: "Connected", checked_at: Date.now(), can_sign_in: true, can_remove: false },
];
const mockConnectorSignIns: ConnectorSignIn[] = [];

function mockConnectorList(): ConnectorList {
  for (const s of mockConnectorSignIns) {
    if (s.state === "running" && Date.now() - s.started_at > 3000) {
      s.state = "signed_in";
      s.finished_at = Date.now();
      const c = mockConnectors.find((x) => x.name === s.name && x.client === s.client && x.scope === s.scope
        && (x.project ?? null) === (s.project ?? null));
      if (c) { c.status = "connected"; c.status_text = "Connected"; }
    }
  }
  return {
    connectors: mockConnectors.map((c) => ({ ...c })),
    clients: [{ client: "claude", label: "Claude Code", installed: true }, { client: "codex", label: "Codex", installed: true }],
    checked_at: Date.now(),
    sign_ins: [...mockConnectorSignIns].reverse().map((s) => ({ ...s })),
  };
}

function mockConnectorCommand(command: string, args: Record<string, unknown>): unknown {
  const name = String(args.name ?? "");
  const client = String(args.client ?? "claude") as ConnectorClient;
  const scope = (args.scope as string | null) ?? null;
  const project = (args.project as string | null) ?? null;
  // Like ponsd: the row's scope and project, and a name meaning more than one server is refused.
  const one = () => {
    const found = mockConnectors.filter((x) => x.name === name && x.client === client && (!scope || x.scope === scope)
      && (!project || x.project === project));
    if (found.length !== 1) throw found.length ? `${name} means ${found.length} servers: say which with its scope` : `no MCP server named ${name}`;
    return found[0];
  };
  switch (command) {
    case "connector_list":
      return mockConnectorList();
    case "connector_add": {
      const clients = (args.clients as ConnectorClient[]) ?? ["claude", "codex"];
      for (const c of clients) {
        mockConnectors.push({ name, client: c, scope: "user", transport: "http", url: String(args.url), enabled: true,
          status: "needs_sign_in", status_text: "Needs sign-in", checked_at: Date.now(), can_sign_in: true, can_remove: true });
      }
      return { name, results: clients.map((c) => ({ client: c, ok: true })), list: mockConnectorList() };
    }
    case "connector_remove": {
      const gone = mockConnectors.filter((c) => c.name === name && (!args.client || c.client === args.client)
        && (!scope || c.scope === scope) && (!project || c.project === project));
      for (const c of gone) mockConnectors.splice(mockConnectors.indexOf(c), 1);
      return { name, results: gone.map((c) => ({ client: c.client, ok: true })), list: mockConnectorList() };
    }
    case "connector_sign_in": {
      const c = one();
      const s: ConnectorSignIn = { id: mockConnectorSignIns.length + 1, client, name, scope: c.scope, project: c.project ?? null,
        state: "running", started_at: Date.now(), request: (args.request as number) ?? null, by: "human:you" };
      mockConnectorSignIns.push(s);
      return s;
    }
    case "connector_sign_in_cancel": {
      const s = [...mockConnectorSignIns].reverse().find((x) => x.state === "running" && x.name === name && x.client === client
        && (!scope || x.scope === scope) && (!project || x.project === project));
      if (!s) throw `no sign-in to ${name} to cancel`;
      s.state = "cancelled";
      s.finished_at = Date.now();
      s.error = "cancelled";
      return s;
    }
    case "connector_sign_out": {
      const c = one();
      c.status = "needs_sign_in";
      c.status_text = "Needs sign-in";
      return { name, results: [{ client, ok: true }], list: mockConnectorList() };
    }
  }
  return null;
}

function mockMcpConnections(command: string, args: Record<string, unknown>): unknown {
  const name = String(args.name ?? "");
  const found = mcpConnections.find((c) => c.name === name);
  const t = Math.floor(Date.now() / 1000);
  switch (command) {
    case "mcp_connection_list":
      return mcpConnections.map((c) => ({ ...c, in_scope: args.repo ? c.global || (c.repos ?? []).includes(String(args.repo)) : null }));
    case "mcp_connection_add": {
      if (found) throw `an MCP connection named ${name} already exists`;
      const c: McpConnection = { name, url: String(args.url), transport: "http", auth: String(args.auth), global: false, created_at: t,
        in_scope: null, status: args.auth === "oauth" ? "signed_out" : "ready", status_text: args.auth === "oauth" ? "never signed in" : "connected" };
      mcpConnections.push(c);
      return c;
    }
    case "mcp_connection_remove": {
      if (!found) return { removed: false };
      mcpConnections.splice(mcpConnections.indexOf(found), 1);
      return { removed: true, tokens: found.oauth ? "revoked" : undefined };
    }
    case "mcp_connection_sign_in":
      if (args.confirm_human !== true) throw "signing in needs confirm_human";
      mcpSignIns.set(name, { started: t });
      return { name, sign_in: "pending", url: "https://auth.example.com/authorize?mock=1", expires_at: t + 600 };
    case "mcp_connection_sign_in_status": {
      const s = mcpSignIns.get(name);
      if (!s) return { name, sign_in: "none" };
      if (t - s.started < 4) return { name, sign_in: "pending", url: "https://auth.example.com/authorize?mock=1", expires_at: s.started + 600 };
      if (found) {
        found.status = "ready"; found.status_text = "connected";
        found.oauth = { issuer: "https://auth.example.com", signed_in_at: t, expires_at: t + 3600, refreshable: true, expired: false };
      }
      return { name, sign_in: "connected" };
    }
    case "mcp_connection_check":
      if (name === "search") return { check: "unreachable", error: "couldn't reach the MCP connection search: unreachable: the connection was refused", checked_at: t };
      return found?.status === "ready" ? { check: "ok", tools: 7, checked_at: t } : { check: "not_ready", error: found?.status_text, checked_at: t };
    case "mcp_connection_grant":
      if (args.confirm_human !== true) throw "granting needs confirm_human";
      if (args.all) found!.global = true;
      else found!.repos = [...(found!.repos ?? []).filter((r) => r !== args.repo), String(args.repo)];
      return found;
    case "mcp_connection_revoke":
      if (args.all) found!.global = false;
      else found!.repos = (found!.repos ?? []).filter((r) => r !== args.repo);
      return found;
  }
  return undefined;
}

const secrets: SecretInfo[] = [
  { name: "STRIPE_KEY", description: "Test-mode key for checkout tests", global: false, repos: [REPO], created_at: now - 600000,
    rotated_at: now - 7200, version: 3, grants: ["agent:claude", "lane:payments"], in_scope: null,
    stale_runs: [{ repo: REPO, lane: "parser-edge", agent: "codex", pid: 4242, version: 2 }] },
  { name: "DATABASE_URL", description: null, global: false, repos: [REPO, "/Users/you/code/flowform"], created_at: now - 900000,
    rotated_at: null, version: 1, grants: ["all-agents"], in_scope: null, stale_runs: [] },
  { name: "OPENAI_API_KEY", description: "For the eval harness", global: true, repos: [], created_at: now - 100000,
    rotated_at: null, version: 1, grants: [], in_scope: null, stale_runs: [] },
];

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

const why: WhyOutcome = {
  path: "src/auth/refresh.ts",
  revision: "trunk",
  commit_id: "791b9b985751",
  hunks: [
    { start_line: 1, end_line: 5, commit_id: "a1e644d72cf2", source: "git", change_id: null, lane: null,
      intent: "initial import", actor: null, thread: null, checks: [], author: "You", author_time: now - 900000,
      lines: ["import { fetchToken } from \"./api\";", "import type { Session } from \"./types\";", "",
        "let inflight: Promise<Token> | null = null;", ""] },
    // An older engine reported the raw trailer as the intent (#92); the UI
    // falls back to the lane's intent.
    { start_line: 6, end_line: 8, commit_id: "b7d0e2a9c311", source: "unlanded", change_id: "zrrkxvylplulmnop", lane: "auth-refresh",
      intent: "Pons-Change: zrrkxvylplulmnop", actor: "agent:claude@claude-opus-5-5", thread: null, checks: [], author: "You",
      author_time: now - 1800, lines: ["/**", " * Refresh the session's access token.", " */"] },
    { start_line: 9, end_line: 9, commit_id: "a1e644d72cf2", source: "git", change_id: null, lane: null,
      intent: "initial import", actor: null, thread: null, checks: [], author: "You", author_time: now - 900000,
      lines: ["export async function refresh(session: Session) {"] },
    { start_line: 10, end_line: 18, commit_id: "fc38cc1ab2d4", source: "landed", change_id: "mxnlutxsvlrp",
      lane: "auth-cache", intent: "Cache the session lookup per request", actor: "agent:claude@claude-opus-5-5",
      thread: "t3code:thread/41ab09", checks: ["tests", "tester"], author: "You", author_time: now - 86400,
      lines: ["  const current = session.token;", "  if (!inflight) {", "    inflight = fetchToken(current.refresh).finally(() => {",
        "      inflight = null;", "    });", "  }", "  const next = await inflight;", "  if (session.token === current) session.token = next;",
        "  return session.token;"] },
    { start_line: 19, end_line: 19, commit_id: "a1e644d72cf2", source: "git", change_id: null, lane: null,
      intent: "initial import", actor: null, thread: null, checks: [], author: "You", author_time: now - 900000, lines: ["}"] },
  ],
};

const agents: AgentRun[] = [
  { repo: REPO, lane: "parser-edge", lane_path: lanes[2].path, agent: "codex", model: null,
    task: "Handle empty input in the config parser", pid: 4242, log: "", started_at: now - 300, running: true, exit_code: null },
  { repo: REPO, lane: "auth-refresh", lane_path: lanes[0].path, agent: "claude", model: "claude-opus-5-5",
    task: "Fix the token refresh race when two tabs refresh at once", pid: 4100, log: "", started_at: now - 1800,
    running: false, exit_code: 0 },
  { repo: REPO, lane: "greeting", lane_path: "/Users/you/.pons/lanes/demo/greeting", agent: "claude", model: "claude-opus-5-5",
    task: "Add a greeting line", pid: 4000, log: "", started_at: now - 90000, running: false, exit_code: 0, change_id: "lskznypqrlns" },
];

const assets: Asset[] = [
  { kind: "mcp_server", name: "pons", scope: "user", tool: "claude", source: "~/.claude.json", detail: "stdio: pons" },
  { kind: "mcp_server", name: "github", scope: "user", tool: "codex", source: "~/.codex/config.toml", detail: "http: api.githubcopilot.com" },
  { kind: "mcp_server", name: "github", scope: REPO, tool: "claude", source: `${REPO}/.mcp.json`, detail: "http: api.githubcopilot.com" },
  { kind: "mcp_server", name: "postgres", scope: REPO, tool: "claude", source: `${REPO}/.mcp.json`, detail: "stdio: pg-mcp" },
  { kind: "skill", name: "deploy", scope: REPO, tool: "claude", source: `${REPO}/.claude/skills/deploy/SKILL.md`, detail: "Ship a release to production" },
  { kind: "skill", name: "workflow", scope: "/Users/you/code/flowform", tool: "agents", source: "/Users/you/code/flowform/.agents/skills/workflow/SKILL.md", detail: "Orchestrate managers and workers across models" },
  { kind: "agent", name: "reviewer", scope: "user", tool: "claude", source: "~/.claude/agents/reviewer.md", detail: "Reviews diffs for correctness" },
  { kind: "instructions", name: "AGENTS.md", scope: REPO, tool: "any", source: `${REPO}/AGENTS.md`, detail: "48 lines; Working on demo" },
  { kind: "env_keys", name: ".env", scope: REPO, tool: "any", source: `${REPO}/.env`, detail: "3 keys: DATABASE_URL, STRIPE_KEY, SENTRY_DSN" },
];

const files = [
  "README.md", "package.json", "pons.toml", "src/auth/refresh.ts", "src/auth/refresh.test.ts", "src/auth/session.ts",
  "src/config/parse.ts", "src/index.ts",
];

// Repos added in the preview (clone, create, add existing), until reload.
const addedRepos: { path: string; name: string; added_at: number }[] = [];

// Git accounts (#97): two, like the owner's personal and work logins. The
// device flow "completes" on the second poll.
const gitAccounts: GitAccount[] = [
  { id: "you", name: "You", email: "you@example.com", login: "you", host: "github.com", has_token: true, created_at: now - 86400 },
  { id: "work", label: "Acme", name: "You at Acme", email: "you@acme.test", login: "you-acme", host: "github.com", has_token: true, created_at: now - 3600 },
];
let defaultAccount: string | null = "you";
const repoAccounts: Record<string, string | null> = { [FORK]: "work" };
let loginPolls = 0;
function accountView() {
  return {
    accounts: gitAccounts.map((a) => ({ ...a, default: a.id === defaultAccount })),
    default: defaultAccount,
    device_flow: true,
  };
}
function repoAccount(repo: unknown) {
  const assigned = repoAccounts[String(repo)] ?? null;
  const id = assigned === "system" ? null : (assigned ?? defaultAccount);
  const account = gitAccounts.find((a) => a.id === id) ?? null;
  return { assigned, account, source: assigned === "system" || !account ? "system" : assigned ? "repo" : "default" };
}
function withAccount<T extends { path: string }>(r: T) {
  const a = repoAccount(r.path).account;
  return a ? { ...r, account: a.id, account_login: a.login ?? undefined } : r;
}
const takenPaths = [REPO, NO_REMOTE, FORK, "/Users/you/Developer/demo"];

function mockAddRepo(path: string, how: "add" | "new") {
  const clean = path.trim().replace(/^~\//, "/Users/you/").replace(/\/+$/, "");
  if (!clean) throw "pick a folder first";
  const taken = takenPaths.includes(clean) || addedRepos.some((r) => r.path === clean);
  if (how === "new" && taken) throw `${clean} already exists. Pick another folder or name.`;
  if (how === "add" && taken) return addedRepos.find((r) => r.path === clean) ?? { path: clean, name: clean.split("/").pop()!, added_at: now };
  const entry = { path: clean, name: clean.split("/").pop() || clean, added_at: Math.floor(Date.now() / 1000) };
  addedRepos.push(entry);
  return entry;
}

// Devices (#134): the Mac mini's other machines, for the browser preview.
// `?devices=none` starts empty.
const GB = 1024 ** 3;
let mockDevices: import("./api").DeviceView[] =
  new URLSearchParams(typeof location === "undefined" ? "" : location.search).get("devices") === "none"
    ? []
    : [
        {
          name: "studio", connection: "ssh", url: "", ssh: "flowform-lab-server-agent",
          labels: ["macos", "arm64", "cpus:14", "mem:36g", "node", "git", "xcode", "fast"], owner_labels: ["fast"],
          info: { hostname: "studio", os: "macos", arch: "arm64", cpus: 14, memory_bytes: 36 * GB, tools: ["node", "git", "xcode"], version: "" },
          added_at: Date.now() / 1000 - 86400 * 3, online: true, last_seen: Date.now() / 1000 - 20,
          last_run: { id: "r1", device: "studio", repo: REPO, lane: "feat-login", commit_id: "a1b2c3d4e5f6", state: "running", summary: "1 check(s)", started_at: Date.now() / 1000 - 40 },
        },
        {
          name: "laptop", connection: "ssh", url: "", ssh: "owner@192.168.0.74",
          labels: ["windows", "x86_64", "cpus:22", "mem:63g", "cargo", "node", "git"], owner_labels: [],
          info: { hostname: "LAPTOP", os: "windows", arch: "x86_64", cpus: 22, memory_bytes: 63 * GB, tools: ["cargo", "node", "git"], version: "" },
          added_at: Date.now() / 1000 - 86400, online: false, last_seen: Date.now() / 1000 - 7200, error: "ssh: connect to host 192.168.0.74 port 22: Operation timed out",
          last_run: { id: "r0", device: "laptop", repo: REPO, lane: "fix-paths", commit_id: "0f9e8d7c6b5a", state: "pass", summary: "tests pass", started_at: Date.now() / 1000 - 9000, finished_at: Date.now() / 1000 - 8700 },
        },
      ];
const mockRoutes: Record<string, { checks?: string[] }> = { [REPO]: { checks: ["studio", "label:macos"] } };

function mockDeviceList(): import("./api").DeviceList {
  return {
    devices: mockDevices,
    routes: mockRoutes,
    joined: [],
    runs: mockDevices.flatMap((d) => (d.last_run ? [d.last_run] : [])),
  };
}

function mockDevice(name: unknown) {
  const d = mockDevices.find((x) => x.name === name);
  if (!d) throw `no device named "${String(name)}"`;
  return d;
}

let mockCloud: Record<string, unknown> | null = null;

export async function mock(command: string, args: Record<string, unknown>): Promise<unknown> {
  await Promise.resolve();
  const req = (args.request ?? {}) as { method?: string; params?: Record<string, unknown> };
  const p = req.params ?? {};
  switch (command) {
    // ?machines=two: the owner's other computers (mockMachines.ts).
    case "machines":
    case "machine_pons":
    case "machine_op":
    case "machine_allow":
    case "machine_general":
      return mockMachines(command, args, mock);
    case "tour_state_get":
      return { version: pkg.version, state: readTours() };
    case "open_in_terminal":
      if (mockSetupCommand(String(args.command))) return null;
      throw "The browser preview can't open a terminal.";
    case "tour_state_set":
      try {
        localStorage.setItem(TOUR_KEY, JSON.stringify(args.state));
      } catch {
        /* not remembered */
      }
      return null;
    case "mcp_status":
      return mockMcp;
    case "mcp_register": {
      const agent = args.agent as "claude" | "codex";
      const command = agent === "claude" ? "claude mcp add --scope user pons -- pons mcp" : "codex mcp add pons -- pons mcp";
      mockMcp[agent].registered = true;
      return { command, ok: true, code: 0, output: `(preview) would run: ${command}\nAdded stdio MCP server pons with command: pons mcp` };
    }
    case "cli_tools_status":
    case "cli_tools_install":
    case "cli_tools_uninstall":
    case "daemon_service_install":
    case "daemon_service_restart":
      return mockCliTools(command);
    case "remote_access_status":
    case "remote_access_set":
      return mockRemoteAccess(command, args);
    case "tailscale_state":
    case "tailscale_open":
      return mockTailscale(command);
    case "github_app_status":
    case "github_app_installations":
    case "github_app_create_start":
    case "github_app_create_poll":
    case "github_app_remove":
    case "github_app_webhook":
    case "github_app_trust":
    case "github_app_untrust":
      return mockGithubApp(command, args);
    case "disk_guard_status":
    case "disk_guard_clean":
    case "disk_guard_override":
      return mockDiskGuard(command, args);
    case "notify_list":
      return notifySettings;
    case "pair_phone": {
      // A sample code (not a real QR) so the card can be seen in a browser.
      const cells = Array.from({ length: 21 * 21 }, (_, i) => ((i * 7919) % 5 < 2 ? 1 : 0));
      const d = cells.map((on, i) => (on ? `M${(i % 21) + 4},${Math.floor(i / 21) + 4}h1v1h-1z` : "")).join("");
      return {
        record: { id: "a1b2c3d4", name: String(args.name), scope: args.scope, created_at: Date.now() / 1000 },
        pair_url: `pons://pair?url=${encodeURIComponent(String(args.url))}&token=pons_sample`,
        qr_svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 29 29"><rect width="100%" height="100%" fill="#fff"/><path d="${d}" fill="#000"/></svg>`,
      };
    }
    case "pair_revoke":
      return null;
    case "paired_devices":
      return pairedDevices;
    case "paired_device_rename": {
      const d = pairedDevices.find((x) => x.id === args.id);
      if (!d) throw `no token with id or name "${String(args.id)}"`;
      const name = String(args.name).trim();
      if (!/^[A-Za-z0-9._-]{1,64}$/.test(name)) throw `token name "${name}" must be 1-64 letters, digits, '-', '_' or '.'`;
      if (pairedDevices.some((x) => x.id !== d.id && x.name === name)) throw `another token is already named "${name}"`;
      d.name = name;
      return d;
    }
    case "paired_device_scope": {
      const d = pairedDevices.find((x) => x.id === args.id);
      if (!d) throw `no token with id or name "${String(args.id)}"`;
      d.scope = args.scope as PairedDevice["scope"];
      return d;
    }
    case "paired_device_remove": {
      const d = pairedDevices.find((x) => x.id === args.id);
      if (!d) throw `no token with id or name "${String(args.id)}"`;
      pairedDevices = pairedDevices.filter((x) => x.id !== d.id);
      return { id: d.id, name: d.name, kind: d.kind, pushes_removed: d.pushes };
    }
    case "notify_set": {
      const row = notifySettings.find((k) => k.kind === args.kind);
      if (!row) throw `unknown notification kind "${String(args.kind)}"`;
      row.enabled = Boolean(args.enabled);
      return notifySettings;
    }
    case "notify_test":
      return null;
    case "devices_list":
      await sleep(args.probe ? 600 : 100);
      return mockDeviceList();
    case "device_code": {
      const cells = Array.from({ length: 25 * 25 }, (_, i) => ((i * 7919) % 5 < 2 ? 1 : 0));
      const d = cells.map((on, i) => (on ? `M${(i % 25) + 4},${Math.floor(i / 25) + 4}h1v1h-1z` : "")).join("");
      const code = `pons://device?url=${encodeURIComponent(String(args.url ?? "http://mac-mini.tail1234.ts.net:7878"))}&token=ponsjoin_sample&host=mac-mini`;
      return {
        code, url: String(args.url ?? "http://mac-mini.tail1234.ts.net:7878"), host: "mac-mini",
        expires_at: Date.now() / 1000 + 600, command: `pons device join '${code}'`,
        qr_svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 33 33"><rect width="100%" height="100%" fill="#fff"/><path d="${d}" fill="#000"/></svg>`,
      };
    }
    case "device_add_ssh": {
      await sleep(900);
      const target = String(args.target ?? "").trim();
      if (!target || target.startsWith("-") || /\s/.test(target)) throw `"${target}" isn't an ssh target: use an alias from ~/.ssh/config or user@host[:port]`;
      if (target.includes("offline")) throw `ssh ${target} failed: Connection refused (Pons uses your ssh keys and config with BatchMode)`;
      const name = String(args.name ?? "") || target.replace(/^.*@/, "").replace(/[^a-z0-9-]/gi, "-").toLowerCase();
      const device: import("./api").DeviceView = {
        name, connection: "ssh", url: "", ssh: target, labels: ["linux", "x86_64", "cpus:8", "mem:32g", "git"], owner_labels: [],
        info: { hostname: name, os: "linux", arch: "x86_64", cpus: 8, memory_bytes: 32 * GB, tools: ["git"], version: "" },
        added_at: Date.now() / 1000, online: true, last_seen: Date.now() / 1000,
      };
      mockDevices = [...mockDevices, device];
      return device;
    }
    case "device_remove": {
      const d = mockDevice(args.name);
      mockDevices = mockDevices.filter((x) => x !== d);
      return { removed: d.name, device_revoked_token: d.connection === "ponsd" && d.online };
    }
    case "device_rename": {
      const d = mockDevice(args.name);
      const to = String(args.newName ?? "");
      if (!/^[A-Za-z0-9._-]{1,64}$/.test(to)) throw `device name "${to}" must be 1-64 letters, digits, '-', '_' or '.'`;
      for (const r of Object.values(mockRoutes)) r.checks = r.checks?.map((t) => (t === d.name ? to : t));
      d.name = to;
      return d;
    }
    case "device_label": {
      const d = mockDevice(args.name);
      const add = (args.add as string[]) ?? [];
      const remove = (args.remove as string[]) ?? [];
      d.owner_labels = [...d.owner_labels.filter((l) => !remove.includes(l)), ...add.filter((l) => !d.owner_labels.includes(l))];
      const auto = d.labels.filter((l) => !remove.includes(l) || !d.owner_labels.includes(l));
      d.labels = [...new Set([...auto.filter((l) => !remove.includes(l)), ...d.owner_labels])];
      return d;
    }
    case "device_route": {
      const repo = String(args.repo);
      if (args.clear) delete mockRoutes[repo];
      else if (args.checks) mockRoutes[repo] = { checks: args.checks as string[] };
      return { repo, routes: mockRoutes[repo] ?? {} };
    }
    case "cloud_status":
      return mockCloud ? [mockCloud] : [];
    case "cloud_connect": {
      await sleep(500);
      if (!String(args.token ?? "").startsWith("pons_")) throw "not connected: the host refused the device token (401)";
      mockCloud = {
        name: "cloud", url: String(args.url), cf_access: !!args.cfClientId, added_at: Date.now() / 1000,
        reachable: true, version: pkg.version, protocol: 1,
        whoami: { id: "ab12cd34", name: "owner", scope: "admin", principal: { token: "owner" }, role: "owner", effective: "owner" },
      };
      return mockCloud;
    }
    case "cloud_disconnect":
      mockCloud = null;
      return null;
    case "cloud_repos":
      return [{ name: "app", path: "/data/repos/app", added_at: 0, remote: "origin", remote_url: "https://github.com/me/app.git" }];
    case "cloud_host_clone":
      await sleep(600);
      return null;
    case "cloud_clone":
      await sleep(800);
      return { root: String(args.dest), trunk: "main", authority: "git", lanes_dir: "" };
    case "agent_options":
      await sleep(200);
      return { ...mockAgentOptions, settings: structuredClone(mockAgentSettings) };
    case "agent_setup":
      return mockAgentSetup();
    case "agent_config_save": {
      const next = args.settings as AgentSettings;

      for (const [name, sub] of Object.entries(next.subscriptions)) {
        if (sub.default_model && sub.models.length && !sub.models.includes(sub.default_model))
          throw `subscriptions.${name}.default_model: unknown model "${sub.default_model}" for ${name}`;
      }
      mockAgentSettings = structuredClone(next);
      return mockAgentSettings;
    }
    case "update_status":
      return {
        enabled: false,
        reason: "browser preview (try ?simulate-update or window.ponsSimulateUpdate())",
        current_version: "0.1.0",
        ready: simulatedUpdate,
        last_error: null,
      };
    case "update_check":
      simulateUpdate();
      return simulatedUpdate;
    case "update_restart":
      await sleep(300);
      window.location.reload();
      return null;
    case "reveal":
      return null; // Finder isn't reachable from the browser preview.
    case "chat_attachment_preview": {
      const path = String(args.path ?? "");
      if (!mockMime(path).startsWith("image/")) throw `${path.split("/").pop()} isn't an image`;
      return mockAttachmentData.get(path) ?? MOCK_PICTURE;
    }
    case "repo_remove":
      return true; // The sample list is fixed; the repo comes back on the next poll.
    case "repos":
      return [
        { path: REPO, name: "demo", added_at: now, remote: "origin", remote_url: "git@github.com:you/demo.git" },
        { path: NO_REMOTE, name: "flowform", added_at: now },
        { path: FORK, name: "demo", added_at: now, remote: "origin", remote_url: "git@github.com:acme/demo.git" },
        ...addedRepos,
      ].map(withAccount);
    case "account_list":
      return accountView();
    case "account_gh_logins":
      return ["you", "you-acme"];
    case "account_import_gh":
    case "account_add_token": {
      const login = String(args.user ?? args.id ?? "new-login");
      const a: GitAccount = { id: login.toLowerCase(), name: login, email: `${login}@example.com`, login, host: "github.com", has_token: true, created_at: now };
      const i = gitAccounts.findIndex((x) => x.id === a.id);
      if (i >= 0) gitAccounts[i] = a; else gitAccounts.push(a);
      defaultAccount ??= a.id;
      return a;
    }
    case "account_login_start":
      loginPolls = 0;
      return { login_id: "mock", user_code: "WDJB-MJHT", verification_uri: "https://github.com/login/device", expires_in: 900, interval: 2 };
    case "account_login_poll": {
      loginPolls++;
      if (loginPolls < 2) return { status: "pending", interval: 2 };
      const a: GitAccount = { id: "octo", name: "Octo Cat", email: "octo@example.com", login: "octo", host: "github.com", has_token: true, created_at: now };
      if (!gitAccounts.some((x) => x.id === a.id)) gitAccounts.push(a);
      return { status: "done", account: a, interval: 2 };
    }
    case "account_remove": {
      const i = gitAccounts.findIndex((x) => x.id === args.id);
      if (i >= 0) gitAccounts.splice(i, 1);
      if (defaultAccount === args.id) defaultAccount = null;
      return i >= 0;
    }
    case "account_default":
      defaultAccount = (args.id as string | null) ?? null;
      return defaultAccount;
    case "default_repo_dir":
      return "/Users/you/Developer";
    case "pick_files":
      return ["/Users/you/Desktop/screenshot.png", "/Users/you/Documents/spec.pdf"];
    case "pick_folder":
      // No system picker in a browser: pretend the person chose a folder.
      await sleep(150);
      if (args.title === "Add Existing Repository") return "/Users/you/Developer/existing-app";
      return args.start ? String(args.start) : "/Users/you/Developer";
    case "repo_add":
      return mockAddRepo(String(args.path ?? ""), "add");
    case "repo_clone": {
      const url = String(args.url ?? "").trim();
      if (!url) throw "give the URL of a git repository to clone";
      await sleep(900);
      if (/private|secret/.test(url)) {
        throw `couldn't sign in to clone ${url}. Set up git credentials (an SSH key or a credential helper) and try again.\ncould not read Username for 'https://github.com': terminal prompts disabled`;
      }
      if (/nope|missing/.test(url)) throw `git clone failed: repository '${url}' not found`;
      const entry = mockAddRepo(String(args.dest ?? ""), "new");
      return { root: entry.path, trunk: "main", lanes_dir: `~/.pons/lanes/${entry.name}`, cloned_from: url };
    }
    case "repo_create": {
      await sleep(300);
      const entry = mockAddRepo(String(args.path ?? ""), "new");
      return { root: entry.path, trunk: "main", lanes_dir: `~/.pons/lanes/${entry.name}` };
    }
    case "daemon_status":
      return { running: true, socket: "~/.pons/ponsd.sock", info: { version: "0.1.0", repos: [REPO], http: "100.101.102.103:7878" } };
    case "assets":
      return assets;
    case "agents":
      return agents;
    case "task_tree":
      return args.repo === REPO ? tasks : [];
    case "agent_log": {
      // Claude Code's settings warnings arrive on stderr, mixed into the log.
      const stderr = "Warning: ignoring invalid permission rule \"Bash(npm:*)\" in ~/.claude/settings.json\nWarning: 2 permission rules in ~/.claude/settings.json were skipped\n";
      const activity = "[started, model gpt-6]\nReading src/config/parse.ts…\n→ Edit src/config/parse.ts\n→ Bash npm test\n— finished: success, 4 turns, 21k tokens, 3 min\n";
      return {
        ...agents[0], output: stderr + activity, truncated: false, activity, activity_truncated: false, stderr,
        answer: "Empty input now returns the default config instead of throwing. Added a test for \"\" and whitespace-only input; all 14 tests pass.",
      };
    }
    case "agent_chat_log":
    case "agent_send": {
      // A lane agent's chat (#67): its first run as one finished turn.
      const run = agents.find((r) => r.lane === args.lane) ?? agents[0];
      const t0 = run.started_at * 1000;
      const usage = { input_tokens: 12, output_tokens: 820, cache_read_tokens: 21_000, cache_write_tokens: 900, cost_usd: 0.31, num_turns: 4 };
      const entries = [
        { seq: 1, ts: t0, kind: "user", text: run.task, from: "human:you" },
        { seq: 2, ts: t0, turn: 1, kind: "turn_start", messages: [1], session_id: "8d3c0b7e-0000-4000-8000-000000000001", resumed: false, model: run.model },
        { seq: 3, ts: t0 + 4000, turn: 1, kind: "assistant", text: "Reading `src/config/parse.ts`." },
        { seq: 4, ts: t0 + 9000, turn: 1, kind: "tool_call", id: "t1", name: "Edit", input: { file_path: "src/config/parse.ts" } },
        { seq: 5, ts: t0 + 9500, turn: 1, kind: "tool_result", id: "t1", name: "Edit", is_error: false, text: "ok", truncated: false },
        { seq: 6, ts: t0 + 180_000, turn: 1, kind: "turn_end", exit_code: 0, stopped: false, error: null, duration_ms: 180_000, usage, model: run.model, result: "Empty input now returns the default config." },
      ];
      const status = {
        repo: REPO, lane: run.lane, agent: run.agent, model: run.model, running: false, turn: null, turn_started_at: null,
        run_id: run.id ?? null, queued: 0, queue: [], session_id: "8d3c0b7e-0000-4000-8000-000000000001", turns: 1,
        cost_usd: 0.31, total_tokens: 22_000, last_seq: 6, archived: false, archived_reason: null, archived_at: null,
        can_send: run.agent === "claude",
      };
      if (command === "agent_send") throw "The browser preview can't run agents.";
      const since = typeof args.since === "number" ? args.since : null;
      if (since !== null && typeof args.waitMs === "number") await sleep(Math.min(args.waitMs, 30000));
      return { entries: since === null ? entries : entries.filter((e) => e.seq > since), status };
    }
    case "agent_queue":
    case "agent_unqueue":
      return { repo: REPO, lane: args.lane, items: [], paused: null, current: agents.find((r) => r.lane === args.lane) ?? null };
    case "whoami":
      return "human:you";
    case "trunk_status":
      return {
        repo: args.repo, remote: "you/demo", trunk: "main", watching: false, head: null, health: "green",
        failed_checks: [], last_green: null, alert: null, proposals: [], checked_at: null, error: null, new_alert: false,
      };
    case "trunk_revert":
      throw "The browser preview can't revert trunk.";
    case "land_tested": {
      await sleep(1200);
      const test = { lane: args.lane, commit_id: "6007ef09", config_source: "trunk", results: review(String(args.lane)).checks, passed: true };
      return { test, land: mockLand(args.repo, String(args.lane)) };
    }
    case "test":
      await sleep(1200);
      return { lane: args.lane, commit_id: "6007ef09", config_source: "trunk", results: review(String(args.lane)).checks, passed: true };
    case "approve":
      if (args.confirm_human !== true) throw "approving protected changes needs confirm_human";
      approvals[String(args.lane)] = true;
      return review(String(args.lane)).approval;
    case "queue_run": {
      await sleep(2500);
      const results = queue.filter((q) => q.status === "queued").map((q) => ({
        lane: q.lane, landed: true, commit_id: "c0ffee1234abcd", reason: null,
        test: { lane: q.lane, commit_id: "c0ffee12", config_source: "trunk", results: review(q.lane).checks, passed: true },
      }));
      queue = queue.filter((q) => q.status !== "queued");
      return { results, queue };
    }
    case "publish":
      await sleep(args.wait ? 4000 : 1500);
      return {
        actions: [
          { change_id: "pqmzvnwotrsk", action: args.wait ? "merged" : "checks_pending", pr_url: "https://github.com/you/demo/pull/58", detail: null },
          { change_id: "lskznypqrlns", action: "opened_pr", pr_url: "https://github.com/you/demo/pull/59", detail: null },
        ],
        merged: args.wait ? 1 : 0, done: false, waiting: true, timed_out: false, failed: null, status: publishStatus(),
      };
    case "issue_sync":
      await sleep(1500);
      for (const i of issues) if (i.pending_sync) { i.pending_sync = false; i.number = 60; i.key = "#60"; i.url = "https://github.com/you/demo/issues/60"; }
      return { github_repo: "you/demo", pulled_new: 0, pulled_updated: 1, created: [{ id: 5, number: 60, url: "https://github.com/you/demo/issues/60" }], pushed_updated: 0, pushed_comments: 1, errors: [], cursor: null };
    case "agent_start":
      return { ...agents[0], lane: args.lane, task: args.task, agent: args.agent ?? "claude", effort: args.effort ?? null, running: true,
        sandboxed: mockAgentSettings.sandbox && !args.withoutSandbox, without_sandbox: !!(mockAgentSettings.sandbox && args.withoutSandbox) };
    case "connector_list":
    case "connector_add":
    case "connector_remove":
    case "connector_sign_in":
    case "connector_sign_in_cancel":
    case "connector_sign_out":
      return mockConnectorCommand(command, args);
    case "mcp_connection_list":
    case "mcp_connection_add":
    case "mcp_connection_remove":
    case "mcp_connection_sign_in":
    case "mcp_connection_sign_in_status":
    case "mcp_connection_check":
    case "mcp_connection_grant":
    case "mcp_connection_revoke":
      return mockMcpConnections(command, args);
    case "secret_list":
      return secrets.map((s) => ({ ...s, in_scope: args.repo ? s.global || (s.repos ?? []).includes(String(args.repo)) : null }));
    case "secret_set": {
      const existing = secrets.find((s) => s.name === args.name);
      if (existing) { existing.version++; existing.rotated_at = now; return existing; }
      const s: SecretInfo = { name: String(args.name), description: (args.description as string) ?? null, global: !!args.global,
        repos: args.global ? [] : [String(args.repo)], created_at: Math.floor(Date.now() / 1000), rotated_at: null, version: 1, grants: [], in_scope: null, stale_runs: [] };
      secrets.push(s);
      return s;
    }
    case "secret_rotate": {
      const s = secrets.find((x) => x.name === args.name)!;
      s.version++; s.rotated_at = Math.floor(Date.now() / 1000);
      return s;
    }
    case "secret_remove": {
      const i = secrets.findIndex((x) => x.name === args.name);
      if (i >= 0) secrets.splice(i, 1);
      return i >= 0;
    }
    case "secret_grant": {
      if (args.confirm_human !== true) throw "granting a secret needs confirm_human";
      const s = secrets.find((x) => x.name === args.name)!;
      s.grants = [...(s.grants ?? []).filter((g) => g !== args.to), String(args.to)];
      return s;
    }
    case "secret_revoke": {
      const s = secrets.find((x) => x.name === args.name)!;
      s.grants = (s.grants ?? []).filter((g) => g !== args.from);
      return s;
    }
    case "pons":
      if (req.method === "general_waiting") return mockWaiting();
      if (String(req.method).startsWith("chat_")) return mockChat(String(req.method), p, String(args.repo));
      switch (req.method) {
        case "exit_status":
          return exitMock[String(args.repo)] ? { ...exitMock[String(args.repo)] } : null;
        case "exit_queue":
          return exitQueueMock(String(args.repo));
        case "exit_cancel":
          return exitCancelMock(String(args.repo));
        case "deploy": {
          const repo = String(args.repo);
          if (p.clear) deployMock[repo] = null;
          else if (typeof p.set === "string") deployMock[repo] = p.set.trim() || null;
          return { command: deployMock[repo] ?? null };
        }
        case "lane_cleanup": {
          const repo = String(args.repo);
          const c = (cleanupMock[repo] ??= { auto: true, paths: null });
          if (typeof p.auto === "boolean") c.auto = p.auto;
          if (p.reset) c.paths = null;
          if (Array.isArray(p.paths)) c.paths = p.paths.map(String);
          return { auto: c.auto, paths: c.paths ?? ["target/debug", "target/release", "target/*-*/debug", "target/*-*/release", "target/doc", "node_modules/*[package.json]", "node_modules/.bin"], default: c.paths === null, archive: "~/.pons/private/sample", kept: [] };
        }
        case "lane_clean": {
          // A sample: the named lane (or "parser-fix" for finished lanes) has build output once.
          const lane = typeof p.lane === "string" ? p.lane : "parser-fix";
          const items = cleanedMock.has(lane) ? [] : [{ path: "target/debug", bytes: 18_400_000_000 }, { path: "target/doc", bytes: 90_000_000 }, { path: "web/node_modules/react", bytes: 4_000_000 }];
          if (!p.dry_run) cleanedMock.add(lane);
          const bytes = items.reduce((n, i) => n + i.bytes, 0);
          const status = items.length === 0 ? "nothing" : p.dry_run ? "would_clean" : "cleaned";
          return { dry_run: !!p.dry_run, bytes, lanes: [{ lane, path: `/Users/you/.pons/lanes/sample/${lane}`, status, items, bytes }] };
        }
        case "storage":
          return storageMock(String(args.repo));
        case "lane_remove":
        case "lane_remove_finished":
          return null; // The sample lanes are fixed; the lane comes back on the next poll.
        case "lanes":
          // The task trees' lanes only exist in the sample repo.
          return args.repo === REPO ? lanes : lanes.filter((l) => !TASK_LANES.has(l.name));
        case "review":
          return review(String(req.params?.lane));
        case "unland": {
          const i = landings.findIndex((l) => l.change_id === p.change_id);
          if (i < 0) throw "no such landing";
          if (i > 0) throw "trunk has moved past this landing; undo the newer landings first";
          landings.splice(i, 1);
          return { lane: p.lane, change_id: p.change_id };
        }
        case "log":
          return landings.map((l) => {
            const rs = runs.filter((r) => r.change_id === l.change_id);
            return { ...l, runs: rs.length ? totals(rs) : null };
          });
        case "why":
          return { ...why, path: String(req.params?.path) };
        case "account": {
          if (p.clear) repoAccounts[String(args.repo)] = null;
          else if (typeof p.set === "string") {
            if (p.set !== "system" && !gitAccounts.some((a) => a.id === p.set)) throw `no git account "${p.set}"`;
            repoAccounts[String(args.repo)] = p.set;
          }
          return repoAccount(args.repo);
        }
        case "authority": {
          const r = remoteOf(args.repo);
          if (p.set === "git" || p.set === "local") r.authority = p.set;
          return { ...r };
        }
        case "add_remote": {
          const r = remoteOf(args.repo);
          const url = String(p.url ?? "").trim();
          if (!url) throw "the remote's URL is empty";
          if (r.remote) throw `this repo already has a git remote named "${r.remote}"`;
          await sleep(400);
          r.remote = (p.name as string) || "origin";
          r.remote_commit_id = null;
          return { ...r };
        }
        case "fetch": {
          await sleep(600);
          const r = remoteOf(args.repo);
          if (!r.remote) throw "this repo has no git remote; add one with `git remote add origin <url>`";
          return { ...r, status: { ...r }, fast_forwarded: false, rebased: 0, diverged: false, conflict: null };
        }
        case "push": {
          await sleep(600);
          const r = remoteOf(args.repo);
          if (!r.remote) throw "this repo has no git remote; add one with `git remote add origin <url>`";
          r.remote_commit_id = r.trunk_commit_id;
          r.ahead = 0;
          return { remote: r.remote, pushed: true, commit_id: r.trunk_commit_id };
        }
        case "files":
          return { revision: "trunk", commit_id: "791b9b98", files };
        case "lane_new":
          return lanes[0];
        case "lane_scope": {
          const lane = lanes.find((l) => l.name === p.lane)!;
          lane.scope = p.clear ? null : { globs: (p.set as string[]) ?? lane.scope?.globs ?? [], exclusive: (p.exclusive as boolean) ?? lane.scope?.exclusive ?? false };
          return lane;
        }
        case "note": {
          const lane = lanes.find((l) => l.name === p.lane);
          if (!lane) return null;
          if (p.clear) lane.note = null;
          else if (typeof p.text === "string")
            lane.note = { lane: lane.name, text: p.text, actor: String(p.actor), change_id: lane.change_id, updated_at: Math.floor(Date.now() / 1000) };
          return lane.note ?? null;
        }
        case "checkpoints":
          return checkpoints(String(p.lane));
        case "undo":
          return { lane: p.lane, change_id: "x", restored: p.to ?? "a8c1f00d93e2", previous_commit_id: "6007ef098bbb", commit_id: "77aa00bb11cc", files: [], has_conflict: false };
        case "scan":
          return [{ lane: p.lane, commit_id: "6007ef09", findings: review(String(p.lane)).secrets, allowed: [] }];
        case "land":
          return mockLand(args.repo, String(p.lane));
        case "queue_list":
          return queue;
        case "queue_add":
          for (const lane of p.lanes as string[]) {
            const q = queue.find((e) => e.lane === lane);
            if (q) { q.status = "queued"; q.reason = null; }
            else queue.push({ lane, position: queue.length + 1, status: "queued", reason: null, added_at: now, updated_at: now });
          }
          return queue;
        case "queue_remove":
          queue = queue.filter((q) => q.lane !== p.lane);
          return queue;
        case "cost":
          return costReport((p.since_days as number | null) ?? null);
        case "publish_status":
          if (p.fetch) await sleep(800);
          return publishStatus();
        case "issue_list":
          return issues
            .filter((i) => (!p.state || i.state === p.state) && (!p.label || i.labels.includes(String(p.label))) && (!p.milestone || i.milestone === p.milestone))
            .sort((a, b) => (a.state === b.state ? b.updated_at - a.updated_at : a.state === "open" ? -1 : 1));
        case "issue_show":
          return findIssue(p.issue);
        case "issue_new": {
          const id = nextIssue++;
          const i: Issue = { id, number: null, url: null, key: `L${id}`, title: String(p.title), body: String(p.body ?? ""), state: "open",
            labels: (p.labels as string[]) ?? [], milestone: (p.milestone as string) ?? null, assignee: (p.assignee as string) ?? null,
            author: String(p.author), created_at: Math.floor(Date.now() / 1000), updated_at: Math.floor(Date.now() / 1000), pending_sync: true, comments: [] };
          issues.push(i);
          return i;
        }
        case "issue_edit": {
          const i = findIssue(p.issue);
          const e = p.edit as IssueEdit;
          if (e.state) i.state = e.state;
          if (e.title) i.title = e.title;
          i.labels = [...i.labels.filter((l) => !(e.remove_labels ?? []).includes(l)), ...(e.add_labels ?? []).filter((l) => !i.labels.includes(l))];
          i.pending_sync = true;
          return i;
        }
        case "issue_comment": {
          const i = findIssue(p.issue);
          i.comments.push({ id: Date.now(), url: null, author: String(p.author), body: String(p.body), created_at: Math.floor(Date.now() / 1000) });
          i.pending_sync = true;
          return i;
        }
        default:
          throw `The sample repo doesn't support "${req.method}" in the browser preview.`;
      }
    default:
      throw `The sample repo doesn't support "${command}" in the browser preview.`;
  }
}

// Notifications and updates in the browser preview. There's no OS
// notification here; the update toast can be simulated with
// `?simulate-update` in the URL or `window.ponsSimulateUpdate("0.2.0")`.
let mockAgentSettings: AgentSettings = {
  soft_cap: 0,
  soft_cap_mode: "warn",
  approval_mode: "auto",
  sandbox: false,
  orchestrator: { subscription: "claude", model: "claude-opus-5-5", effort: "medium" },
  subscriptions: {
    claude: { enabled: true, roles: ["orchestrator", "coordinator", "worker"], models: ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"], default_model: null, default_effort: null, max_concurrent: 0 },
    codex: { enabled: true, roles: ["orchestrator", "coordinator", "worker"], models: ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"], default_model: null, default_effort: null, max_concurrent: 0 },
  },
  presets: {},
};
const mockAgentOptions: Omit<AgentOptions, "settings"> = {
  status: [
    { name: "claude", installed: true, path: "/usr/local/bin/claude", signed_in: true, auth: "claude.ai", plan: "max", detected_models: [], running: 1, limited: false, limited_at: null },
    { name: "codex", installed: true, path: "/usr/local/bin/codex", signed_in: true, auth: "ChatGPT", plan: null, detected_models: ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"], running: 0, limited: false, limited_at: null },
  ],
  running: 1,
  global_file: "~/.pons/agents.toml",
  repo_file: null,
  efforts: ["low", "medium", "high", "xhigh", "max"],
  roles: ["orchestrator", "coordinator", "worker"],
  effort_flags: ["claude: --effort <level>", "codex: -c model_reasoning_effort=\"<level>\""],
  sandbox_supported: true,
};

// The general chat's setup page (L118): ?agents=none | signedout | codex
// (Codex only) | ready shows this computer as new, and ?tailscale=missing
// adds that step; &used gives it chat history; &os=windows | linux; &slow
// and &fail are a check that takes long or doesn't work. Its buttons finish a
// step after a few seconds. Without ?agents, the computer is set up.
const setupQuery = new URLSearchParams(typeof location === "undefined" ? "" : location.search);
const setupStart = setupQuery.get("agents");
if (setupStart) {
  try { localStorage.removeItem("pons.generalSetup"); } catch { /* nothing remembered */ }
}
const setupMock = {
  claude: { installed: setupStart !== "none" && setupStart !== "codex", signed_in: setupStart === "signedout" ? false : true, command: "claude" },
  codex: { installed: setupStart !== "none" && setupStart !== "signedout", signed_in: true, command: "codex" },
};
async function mockAgentSetup(): Promise<AgentSetup> {
  await sleep(setupQuery.has("slow") ? 5000 : 150);
  if (setupQuery.has("fail")) throw "the check failed (preview)";
  const os = setupQuery.get("os") ?? "macos";
  const of = (c: typeof setupMock.claude) => ({ ...c, signed_in: c.installed ? c.signed_in : null });
  return {
    os,
    agents_run: os !== "windows",
    used: !setupStart || setupQuery.has("used"),
    home: "/Users/you",
    claude: of(setupMock.claude),
    codex: of(setupMock.codex),
  };
}
/** The preview's stand-in for running a setup step's command in a terminal. */
function mockSetupCommand(command: string): boolean {
  const cli = /claude/.test(command) ? setupMock.claude : /codex/.test(command) ? setupMock.codex : null;
  if (!setupStart || !cli) return false;
  setTimeout(() => {
    if (/login/.test(command)) cli.signed_in = true;
    else Object.assign(cli, { installed: true, signed_in: false, command: `~/.local/bin/${cli.command}` });
  }, 2000);
  return true;
}

const notifySettings: NotifyKindSetting[] = [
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

let simulatedUpdate: UpdateInfo | null = null;

function simulateUpdate(version = "0.2.0") {
  simulatedUpdate = { version, current_version: "0.1.0", notes: "A sample update in the browser preview." };
  window.dispatchEvent(new CustomEvent("pons://update-ready", { detail: simulatedUpdate }));
}

if (typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window)) {
  (window as unknown as { ponsSimulateUpdate: (v?: string) => void }).ponsSimulateUpdate = simulateUpdate;
  if (new URLSearchParams(window.location.search).has("simulate-update")) {
    setTimeout(() => simulateUpdate(), 1500);
  }
}

// ---------- command line tools (Settings card, first-run step) ----------
// ?cli=missing (default) | foreign | installed | old-daemon | cargo-daemon |
// restart-failed | shadowed picks the starting state. cargo-daemon (the
// service runs ~/.cargo/bin/ponsd 0.2.1) and restart-failed (our ponsd is
// stale and the automatic restart failed) show the daemon banner; shadowed
// has ~/.cargo/bin/pons ahead of the linked one on PATH. no-path has nothing
// writable on the login PATH, so Install uses ~/.local/bin and adds a line to
// ~/.zprofile (and Connect your agents says pons is missing).

const APP_BIN = "/Applications/Pons.app/Contents/MacOS";
const cliStart = new URLSearchParams(typeof location === "undefined" ? "" : location.search).get("cli") ?? "missing";
const CARGO_BIN = "/Users/you/.cargo/bin";
const cliMock = {
  linked: ["installed", "old-daemon", "cargo-daemon", "restart-failed", "shadowed"].includes(cliStart),
  foreign: cliStart === "foreign",
  shadowed: cliStart === "shadowed",
  daemon:
    cliStart === "missing" ? "none"
    : cliStart === "old-daemon" || cliStart === "restart-failed" ? "old"
    : cliStart === "cargo-daemon" ? "cargo"
    : "ok",
  restartFailed: cliStart === "restart-failed",
  noPath: cliStart === "no-path",
};
if (cliMock.noPath) mockMcp.pons = false;

async function mockCliTools(command: string): Promise<unknown> {
  await sleep(250);
  const v = pkg.version;
  const linkDir = cliMock.noPath ? "/Users/you/.local/bin" : "/usr/local/bin";
  const link = `${linkDir}/pons`;
  if (command === "cli_tools_uninstall") {
    const removed = cliMock.linked ? [link] : [];
    const profiles = cliMock.noPath && cliMock.linked ? ["/Users/you/.zprofile"] : [];
    cliMock.linked = false;
    mockMcp.pons = false;
    return {
      removed, profiles,
      message: [...removed.map((l) => `Removed ${l}`), ...profiles.map(() => "Removed the Pons PATH line from ~/.zprofile")].join("\n")
        || "Nothing to remove: no pons linked into Pons.app.",
    };
  }
  if (command === "cli_tools_install") {
    const first = cliMock.noPath && !cliMock.linked;
    cliMock.linked = true;
    mockMcp.pons = true;
    const line = `export PATH="$HOME/.local/bin:$PATH" # added by Pons: command line tools`;
    return {
      path: link, target: `${APP_BIN}/pons`, on_path: !first,
      shadowed_by: cliMock.foreign ? "/Users/you/.cargo/bin/pons" : null, path_hint: null,
      profile: first ? { profile: "/Users/you/.zprofile", line, added: true } : null,
      new_terminal: first,
      message: `Linked ${link} → ${APP_BIN}/pons`
        + (cliMock.foreign ? "\n/Users/you/.cargo/bin/pons comes first on your PATH, so `pons` still runs that one." : "")
        + (first ? `\nAdded ${linkDir} to your PATH in ~/.zprofile.\nOpen a new terminal window to use pons.` : ""),
    };
  }
  if (command === "daemon_service_install" || command === "daemon_service_restart") {
    if (command === "daemon_service_restart" && cliMock.daemon === "cargo") {
      return { message: `Restarted ponsd (${CARGO_BIN}/ponsd)` };
    }
    cliMock.daemon = "ok";
    cliMock.restartFailed = false;
    return { message: command === "daemon_service_install" ? `Installed ponsd as a background service\n  binary:  ${APP_BIN}/ponsd` : `Restarted ponsd (${APP_BIN}/ponsd)` };
  }
  const installed = cliMock.foreign || cliMock.shadowed
    ? { path: `${CARGO_BIN}/pons`, target: `${CARGO_BIN}/pons`, version: cliMock.shadowed ? "0.2.1" : "0.1.0", owner: "foreign" }
    : cliMock.linked
      ? { path: link, target: `${APP_BIN}/pons`, version: v, owner: "this_app" }
      : null;
  const advice = !installed ? "install" : installed.owner === "foreign" ? "foreign_older" : "up_to_date";
  return {
    app_version: v,
    cli: {
      bundled: { dir: APP_BIN, pons: `${APP_BIN}/pons`, ponsd: `${APP_BIN}/ponsd`, version: v, in_app_bundle: true },
      installed,
      link: cliMock.noPath && !cliMock.linked
        ? { dir: linkDir, path: link, on_path: false, existing: null, profile: "/Users/you/.zprofile",
            path_hint: `${linkDir} isn't on your PATH yet. Install adds it in ~/.zprofile (one line, removed on uninstall).` }
        : { dir: linkDir, path: link, on_path: true, existing: cliMock.linked ? "this_app" : null, path_hint: null, profile: null },
      profile_line: cliMock.noPath && cliMock.linked ? "/Users/you/.zprofile" : null,
      advice,
      shadow: cliMock.shadowed
        ? { path: `${CARGO_BIN}/pons`, version: "0.2.1", owner: "foreign", ours: link, fix: ["cargo uninstall pons-cli", `rm ${CARGO_BIN}/pons`] }
        : null,
    },
    daemon: (() => {
      const on = cliMock.daemon !== "none";
      const cargo = cliMock.daemon === "cargo";
      const binary = !on ? null : cargo ? `${CARGO_BIN}/ponsd` : `${APP_BIN}/ponsd`;
      const version = cliMock.daemon === "old" ? "0.1.0" : cargo ? "0.2.1" : on ? v : null;
      return {
        installed: on,
        service_file: on ? "~/Library/LaunchAgents/dev.pons.ponsd.plist" : null,
        binary,
        binary_owner: !on ? null : cargo ? "foreign" : "this_app",
        running: on,
        version,
        outdated: cliMock.daemon === "old" || cargo,
        needs_restart: cliMock.daemon === "old",
        // Daemons before 0.2.2 don't say which binary they run.
        running_binary: cliMock.daemon === "ok" ? binary : null,
        effective_binary: binary,
        match: !on ? "unknown" : cargo ? "different" : cliMock.daemon === "old" ? "stale" : "matches",
        auto_restart_error: cliMock.restartFailed ? "launchctl load: Input/output error" : null,
      };
    })(),
  };
}

// ---------- main chat ----------
// A short sample conversation, and a fake turn for every message sent:
// it "creates a lane", "lands" it and answers, a step every ~0.7 s.

type MockChatEntry = Record<string, unknown> & { seq: number; ts: number; kind: string; turn?: number };
const mockQuestion = {
  id: 1, category: "question", tool: "AskUserQuestion", requester: "chat", lane: null,
  summary: "ask: Where should the greeting live? (and 1 more)",
  input: {
    questions: [
      { question: "Where should the greeting live?", header: "Location", multiSelect: false,
        options: [{ label: "Repo root", description: "hello.txt next to README" }, { label: "docs/", description: "With the other docs" }] },
      { question: "Which languages?", header: "Languages", multiSelect: true,
        options: [{ label: "English", description: "" }, { label: "Spanish", description: "" }, { label: "Japanese", description: "" }] },
    ],
  },
  created_at: Date.now(), expires_at: Date.now() + 1800_000, status: "pending" as string,
  answered_by: null as string | null, answers: null as Record<string, string> | null,
};
// Decisions (L116) the demo project's chat and the general chat left.
const decisionMock: Record<string, Decision[]> = {
  [REPO]: [
    {
      id: 1, question: "Should we pay for the hosted error tracker?", state: "open", created_at: Date.now() - 3 * 3600_000,
      context: "The free plan keeps errors for 7 days. The paid one is $26 a month and keeps them for 90.",
      options: [{ label: "Not yet" }, { label: "Yes, pay for it", description: "$26 a month" }],
      recommended: "Yes, pay for it", reason: "last week's crash was already gone when we looked",
    },
    {
      id: 2, question: "Should the greeting be translated before the release?", state: "open", created_at: Date.now() - 2 * 3600_000,
      options: [{ label: "Ship in English", description: "Translate next week" }, { label: "Wait for Spanish" }, { label: "<b>Drop it</b>" }],
      recommended: "Ship in English",
    },
  ],
  [GENERAL_CHAT]: [
    {
      id: 1, question: "Which project should get the new logo first?", state: "open", created_at: Date.now() - 3600_000,
      options: [{ label: "demo" }, { label: "Both at once" }], recommended: "demo", reason: "it's the smaller one",
    },
  ],
};
// Secret requests (L120): names and reasons only; the mock never keeps a value.
const secretMock: Record<string, SecretRequest[]> = {
  [REPO]: [
    {
      id: 1, name: "STRIPE_TEST_KEY", reason: "Run the payment tests against Stripe's test mode", repo: REPO, scope: "chat",
      status: "open", asked_by: "agent:main-chat@claude-opus-5-5", created_at: Date.now() - 600_000,
      expires_at: Date.now() + 86_400_000,
    },
  ],
};
function secretOf(repo: string, id: unknown): SecretRequest {
  const r = Object.values(secretMock).flat().find((x) => x.id === id && (x.repo === repo || repo === REPO));
  if (!r) throw `no secret request #${String(id)} in this chat`;
  return r;
}
const previewQuestions = new Map<number, string>();
const chatMock = {
  entries: [] as MockChatEntry[],
  /** The live process's background tasks (#163). */
  background: [
    { id: "b1", description: "Start Metro from the main checkout", task_type: "local_bash", started_at: Date.now() - 6 * 60_000 },
  ] as { id: string; description: string; task_type: string; started_at: number; stopping?: boolean }[],
  queue: [] as { id: number; text: string; from: string; source: string; at: number; attachments?: { name: string; mime: string; path: string; size: number }[] }[],
  running: null as null | { turn: number; started_at: number; timer: number | null },
  turns: 0,
  cost: 0,
  session: "4b1f0c2e-6d1a-4f53-9a57-3c1f2d7e8a90" as string | null,
  model: "claude-opus-5-5",
  effort: "medium" as string | null,
  mode: null as ApprovalMode | null,
  waiters: [] as (() => void)[],
};
function chatPush(entry: Record<string, unknown>, ts = Date.now()) {
  const seq = (chatMock.entries.at(-1)?.seq ?? 0) + 1;
  chatMock.entries.push({ ...entry, seq, ts } as MockChatEntry);
  const w = chatMock.waiters.splice(0);
  w.forEach((f) => f());
  return seq;
}
function chatStatusMock(repo: string) {
  return {
    decisions: (decisionMock[repo] ?? []).filter((d) => d.state === "open").map((d) => ({ ...d })),
    secret_requests: (secretMock[repo] ?? []).filter((r) => !r.lane).map((r) => ({ ...r })),
    repo: REPO,
    running: !!chatMock.running,
    turn: chatMock.running?.turn ?? null,
    turn_started_at: chatMock.running?.started_at ?? null,
    queued: chatMock.queue.length,
    queue: chatMock.queue,
    session_id: chatMock.session,
    model: chatMock.model,
    effort: chatMock.effort,
    turns: chatMock.turns,
    cost_usd: chatMock.cost,
    total_tokens: chatMock.turns * 41_000,
    last_seq: chatMock.entries.at(-1)?.seq ?? 0,
    context_tokens: chatMock.turns ? 38_000 + chatMock.turns * 3000 : null,
    context_limit: 200_000,
    background_tasks: chatMock.background.map((t) => ({ ...t })),
    host_now: Date.now(),
    agent_started: chatMock.turns > 0 || !!chatMock.running,
    exit: exitMock[REPO] ?? null,
    shells: [...shellMock.keys()].filter((id) => !shellMock.get(id)!.done).map(shellCommandMock),
    approval_mode: chatMock.mode ?? mockAgentSettings.approval_mode ?? "auto",
    approval_mode_chosen: chatMock.mode,
  };
}

// ---------- queued exit (#129) ----------
// Queue exit walks through waiting → finishing (land, wrap-up, publish) →
// done on timers, so the status row and the sidebar label can be seen.
const exitMock: Record<string, Record<string, unknown> | null> = {};
const deployMock: Record<string, string | null> = { [REPO]: null };
const cleanupMock: Record<string, { auto: boolean; paths: string[] | null }> = {};
const cleanedMock = new Set<string>();
function exitStep(repo: string, patch: Record<string, unknown>, next?: () => void, ms = 2500) {
  const e = exitMock[repo];
  if (!e) return;
  Object.assign(e, patch, { updated_at: Date.now() });
  if (next) window.setTimeout(() => { if (exitMock[repo] === e && e.phase !== "cancelled") next(); }, ms);
}
function exitQueueMock(repo: string) {
  const current = exitMock[repo];
  if (current && ["queued", "waiting", "finishing", "pausing"].includes(String(current.phase))) {
    throw `an exit is already ${String(current.phase)} (\`pons exit status\`)`;
  }
  const now = Date.now();
  const e: Record<string, unknown> = { repo, phase: "queued", queued_by: "human:you", queued_at: now, updated_at: now };
  exitMock[repo] = e;
  const deploy = deployMock[repo] ?? null;
  exitStep(repo, { phase: "waiting", waiting_for: ["agent running in parser-fix"] }, () =>
    exitStep(repo, { waiting_for: [] }, () =>
      exitStep(repo, {
        phase: "finishing", outcome: "finish", stage: "land", started_at: Date.now(),
        lanes: [{ lane: "parser-fix", intent: "Fix the parser's edge cases", files: 3, state: "ready", detail: "testing and landing" }],
      }, () =>
        exitStep(repo, {
          stage: "wrap_up", waiting_for: ["the main chat's wrap-up"],
          lanes: [{ lane: "parser-fix", intent: "Fix the parser's edge cases", files: 3, state: "landed", detail: "landed; lane removed" }],
        }, () =>
          exitStep(repo, { stage: "publish", waiting_for: [] }, () => {
            const deployText = deploy ? `ran \`${deploy}\`` : "skipped: no deploy command is set for this repo";
            exitStep(repo, {
              phase: "done", finished_at: Date.now(), push: "pushed trunk to origin", deploy: deployText,
              summary: `Finished. Landed: parser-fix. Trunk: pushed trunk to origin. Deploy: ${deployText}.`,
            });
          }), 4000), 3000), 1500), 3000);
  return { ...e };
}
function exitCancelMock(repo: string) {
  const e = exitMock[repo];
  if (!e) throw "no exit is queued";
  if (e.phase === "queued" || e.phase === "waiting") {
    Object.assign(e, { phase: "cancelled", waiting_for: [], finished_at: Date.now(), summary: "Cancelled before it started." });
    return { ...e };
  }
  if (e.phase === "finishing" || e.phase === "pausing") {
    throw `the exit is already ${String(e.phase)}, so it can't be cancelled; stop the main chat's turn to cut its wrap-up short`;
  }
  exitMock[repo] = null;
  return null;
}
function sampleTurn(turn: number, messages: number[], t0: number, slug: string, live: boolean) {
  const usage = { input_tokens: 12, output_tokens: 820, cache_read_tokens: 38_000, cache_write_tokens: 2100, cost_usd: 0.07, num_turns: 6 };
  const call = (id: string, name: string, input: unknown) => ({ kind: "tool_call", turn, id, name, input });
  const res = (id: string, name: string, text: string, is_error = false) => ({ kind: "tool_result", turn, id, name, is_error, text, truncated: false });
  return [
    { kind: "turn_start", turn, messages, session_id: chatMock.session, resumed: turn > 1, model: "claude-opus-5-5" },
    { kind: "assistant", turn, text: "I'll make that change in its own lane, check it, and land it." },
    call(`t${turn}a`, "mcp__pons__pons_lane_new", { name: slug, intent: "Add hello.txt with a greeting" }),
    res(`t${turn}a`, "mcp__pons__pons_lane_new", JSON.stringify({ name: slug, path: `/Users/you/.pons/lanes/demo/${slug}`, intent: "Add hello.txt with a greeting", status: "open" }, null, 2)),
    call(`t${turn}b`, "Write", { file_path: `/Users/you/.pons/lanes/demo/${slug}/hello.txt`, content: "Hello from Pons\n" }),
    res(`t${turn}b`, "Write", "File created successfully"),
    call(`t${turn}c`, "mcp__pons__pons_land", { lane: slug, test: true }),
    res(`t${turn}c`, "mcp__pons__pons_land", JSON.stringify({ test: { passed: true, results: [] }, land: { lane: slug, commit_id: "9f2c1e7a", trunk: "main" } }, null, 2)),
    call(`t${turn}d`, "mcp__pons__pons_publish", { wait: false }),
    res(`t${turn}d`, "mcp__pons__pons_publish", JSON.stringify({ actions: [{ action: "opened_pr", pr_url: "https://github.com/you/demo/pull/42" }] }, null, 2)),
    { kind: "assistant", turn, text: `Done. **hello.txt** is on trunk:\n\n- lane \`${slug}\`, checks passed\n- opened [PR #42](https://github.com/you/demo/pull/42) for it\n\nAnything else?` },
    { kind: "turn_end", turn, exit_code: 0, stopped: false, error: null, duration_ms: live ? Date.now() - t0 : 41_000, usage, model: "claude-opus-5-5", result: null },
  ];
}
(function seedChat() {
  // A new-computer preview must agree with agent_setup about chat history.
  if (setupStart && !setupQuery.has("used")) {
    chatMock.background = [];
    decisionMock[GENERAL_CHAT] = [];
    return;
  }
  const t0 = Date.now() - 3600_000;
  const id = chatPush({ kind: "user", text: "Add a hello.txt that says hello", from: "human:you" }, t0);
  chatMock.turns = 1;
  chatMock.cost = 0.07;
  sampleTurn(1, [id], t0, "hello-txt", false).forEach((e, i) => chatPush(e, t0 + 1000 + i * 3000));
  chatPush({ kind: "event", text: "Checks failed on lane rate-limit: tests (2 failing).", source: "checks_failed" }, t0 + 60_000);
  // A `!` command the person ran (#147), and an answer with a command for them.
  const t1 = t0 + 120_000;
  const shell = chatPush({ kind: "shell", id: 0, command: "npm test", cwd: REPO, by: "human:you" }, t1);
  chatMock.entries[chatMock.entries.length - 1].id = shell;
  chatPush({ kind: "shell_output", id: shell, text: "> demo@0.1.0 test\n> vitest run\n\n ✓ src/config/parse.test.ts (14)\n ✗ src/limit.test.ts (2 failed)\n" }, t1 + 2000);
  chatPush({ kind: "shell_end", id: shell, exit_code: 1, stopped: false, duration_ms: 3400, bytes: 140 }, t1 + 3400);
  const ask = chatPush({ kind: "user", text: "How do I try it on my phone?", from: "human:you" }, t1 + 60_000);
  chatMock.turns = 2;
  chatPush({ kind: "turn_start", turn: 2, messages: [ask], session_id: chatMock.session, resumed: true, model: "claude-opus-5-5" }, t1 + 61_000);
  chatPush({
    kind: "assistant", turn: 2,
    text: "Start Metro from the repo root, then open the app on your phone:\n\n```sh\nnpx expo start --dev-client\n```\n\nWait for `Logs for your project will appear below.` before opening the app.",
  }, t1 + 64_000);
  chatPush({ kind: "turn_end", turn: 2, exit_code: 0, stopped: false, error: null, duration_ms: 4000, usage: { input_tokens: 12, output_tokens: 120, cache_read_tokens: 40_000, cache_write_tokens: 0, cost_usd: 0.02, num_turns: 1 }, model: "claude-opus-5-5", result: null }, t1 + 65_000);
  // The chat asked for a secret (L120): a card with a masked field.
  const sr = secretMock[REPO][0];
  chatPush({ kind: "secret_request", id: sr.id, name: sr.name, reason: sr.reason, scope: sr.scope, asked_by: sr.asked_by }, t1 + 66_000);
  // ?question shows a pending AskUserQuestion card (#157).
  if (typeof location !== "undefined" && new URLSearchParams(location.search).has("question")) {
    const q = mockQuestion;
    chatPush({ kind: "approval_request", id: q.id, category: q.category, tool: q.tool, input: q.input, summary: q.summary, requester: q.requester, lane: null });
  }
})();

// `!` commands in the preview: a few lines of output, then exit 0 (or
// running until stopped, for commands that look like servers).
const shellMock = new Map<number, { command: string; timer: number | null; started: number; output: string; done: boolean; stopped: boolean }>();
function shellRun(command: string) {
  const id = chatPush({ kind: "shell", id: 0, command, cwd: REPO, by: "human:you" });
  chatMock.entries[chatMock.entries.length - 1].id = id;
  const server = /\b(start|dev|serve|watch)\b/.test(command);
  const lines = server
    ? ["Starting Metro Bundler", "Waiting on http://localhost:8081", "Logs for your project will appear below."]
    : [`$ ${command}`, "working…", "done"];
  const s = { command, timer: null as number | null, started: Date.now(), output: "", done: false, stopped: false };
  shellMock.set(id, s);
  let i = 0;
  const tick = () => {
    if (s.done) return;
    if (i < lines.length) {
      const text = `${lines[i++]}\n`;
      s.output += text;
      chatPush({ kind: "shell_output", id, text });
      s.timer = window.setTimeout(tick, 600);
    } else if (!server) {
      s.done = true;
      chatPush({ kind: "shell_end", id, exit_code: 0, stopped: false, duration_ms: Date.now() - s.started, bytes: s.output.length });
    }
  };
  s.timer = window.setTimeout(tick, 300);
  return id;
}
function shellCommandMock(id: number) {
  const s = shellMock.get(id);
  if (!s) throw `no command ${id} in this chat (see the transcript)`;
  return {
    id, command: s.command, cwd: REPO, repo: REPO, by: "human:you", pid: 4242, started_at: s.started,
    running: !s.done, exit_code: s.done && !s.stopped ? 0 : null, stopped: s.stopped, bytes: s.output.length,
  };
}
function chatRun() {
  if (chatMock.running || !chatMock.queue.length) return;
  const msgs = chatMock.queue.splice(0);
  const turn = ++chatMock.turns;
  const t0 = Date.now();
  const steps = sampleTurn(turn, msgs.map((m) => m.id), t0, `hello-${turn}`, true);
  chatMock.running = { turn, started_at: t0, timer: null };
  let i = 0;
  const tick = () => {
    if (!chatMock.running) return;
    const step = steps[i++];
    if (step.kind === "turn_end") (step as Record<string, unknown>).duration_ms = Date.now() - t0;
    if (step.kind === "turn_end") {
      chatMock.running = null;
      chatMock.cost += 0.07;
    }
    chatPush(step);
    if (step.kind === "turn_end") chatRun();
    else if (chatMock.running) chatMock.running.timer = window.setTimeout(tick, 700);
  };
  tick();
}
// Independent, preview-only conversations cannot see the sample project's log.
const previewThreads = new Map<string, { thread: Conversation; entries: MockChatEntry[] }>();
function previewThread(op: Record<string, unknown>) {
  if (op.op === "list") return [...previewThreads.values()].reverse().map(({ thread }) => ({ ...thread }));
  const id = String(op.op === "create" ? op.request_id : op.thread_id);
  if (op.op === "create" && !previewThreads.has(id)) {
    previewThreads.set(id, { thread: { thread_id: id, title: "Untitled conversation", repo: null, archived: false, created_ms: Date.now() }, entries: [] });
  }
  const data = previewThreads.get(id);
  if (!data) throw new Error("No such conversation in this preview.");
  const { thread, entries } = data;
  const status = { repo: id, session_id: id, running: false, turn: null, queued: 0, queue: [], last_seq: entries.length };
  switch (op.op) {
    case "open": return { thread, log: { status, entries: entries.filter((e) => e.seq > Number(op.since ?? 0)) } };
    case "rename": thread.title = String(op.title); break;
    case "archive": thread.archived = true; break;
    case "restore": thread.archived = false; break;
    case "connect": thread.repo = String(op.repo); break;
    case "stop": return status;
    case "send":
    case "create": {
      if (!op.message || (op.op === "create" && entries.length)) break;
      const text = String(op.message);
      if (!entries.length && thread.title === "Untitled conversation") thread.title = text.slice(0, 64);
      const message_id = entries.length + 1;
      entries.push({ kind: "user", seq: message_id, ts: Date.now(), from: "human:you", text },
        { kind: "assistant", seq: message_id + 1, ts: Date.now(), text: "This browser preview does not contact a model." });
      thread.last_seq = entries.length;
      if (op.op === "send") return { message_id };
      break;
    }
  }
  return { ...thread };
}

async function mockChat(method: string, p: Record<string, unknown>, repo: string): Promise<unknown> {
  const history = () => chatMock.entries.filter((e) => !previewQuestions.has(e.seq) || previewQuestions.get(e.seq) === repo);
  switch (method) {
    case "chat_threads": return previewThread(p.operation as Record<string, unknown>);
    case "chat_decisions":
      return (decisionMock[repo] ?? []).filter((d) => p.all || d.state === "open").map((d) => ({ ...d }));
    case "chat_secret_fill": {
      const r = secretOf(repo, p.id);
      if (r.status !== "open") throw `secret request #${r.id} is already ${r.status}`;
      const value = String(p.value ?? "").replace(/[\r\n]+$/, "");
      if (new TextEncoder().encode(value).length < 8) throw "the value is shorter than 8 characters";
      const lasts = (p.lasts as SecretRequest["lasts"]) ?? "day";
      const now = Date.now();
      Object.assign(r, {
        status: "saved", scope: (p.scope as SecretRequest["scope"]) ?? r.scope, lasts, closed_at: now, closed_by: "human:you",
        expires_at: lasts === "until_deleted" ? null : now + (lasts === "hour" ? 3_600_000 : 86_400_000),
      });
      return { request: { ...r } };
    }
    case "chat_secret_decline": {
      const r = secretOf(repo, p.id);
      if (r.status !== "open") throw `secret request #${r.id} is already ${r.status}`;
      Object.assign(r, { status: "declined", closed_at: Date.now(), closed_by: "human:you" });
      return { request: { ...r } };
    }
    case "chat_secret_delete": {
      const r = secretOf(repo, p.id);
      if (r.status === "saved") Object.assign(r, { status: "gone", gone_reason: "deleted", gone_at: Date.now(), closed_by: "human:you" });
      return { request: { ...r } };
    }
    case "chat_decision_answer":
    case "chat_decision_dismiss": {
      const d = decisionMock[repo]?.find((x) => x.id === p.id);
      if (!d) throw `no decision ${String(p.id)} in this chat`;
      if (d.state !== "open") throw d.answer ? `decision ${d.id} is already answered: ${d.answer}` : `decision ${d.id} is already ${d.state}`;
      if (p.expected_rev !== undefined && p.expected_rev !== (d.rev ?? 0)) throw "Decision changed";
      if (typeof p.clarify === "string") {
        const id = chatPush({ kind: "notice", text: `Decision ${d.id} · You asked: ${p.clarify}` });
        const next = chatPush({ kind: "notice", text: `Decision ${d.id} · Explanation: ${d.question}\n${d.options.map((o, i) => `${i + 1}. ${o.label} ${o.description ?? ""}`).join("\n")}` });
        previewQuestions.set(id, repo);
        previewQuestions.set(next, repo);
        return { id, queued: false, decision: { ...d }, status: chatStatusMock(repo) };
      }
      d.closed_at = Date.now();
      if (method === "chat_decision_dismiss") {
        d.state = "dismissed";
        return { ...d };
      }
      d.state = "answered";
      d.answer = String(p.option ?? p.text);
      const sent = await mockChat("chat_send", { text: `Decision ${d.id}: ${d.question}\nMy answer: ${d.answer}` }, repo);
      return { ...(sent as object), decision: { ...d }, status: chatStatusMock(repo) };
    }
    case "chat_status":
      // A project whose folder is gone (?missing in the preview's URL).
      if (repo !== REPO && repo !== GENERAL_CHAT && new URLSearchParams(location.search).has("missing")) throw `${repo} isn't there any more`;
      return chatStatusMock(repo);
    case "chat_open": {
      const limit = typeof p.limit === "number" ? p.limit : 200;
      return { created: false, entries: history().slice(-limit), status: chatStatusMock(repo) };
    }
    case "chat_log": {
      const since = typeof p.since === "number" ? p.since : null;
      const pick = () => {
        let es = since === null ? history() : history().filter((e) => e.seq > since);
        const limit = typeof p.limit === "number" ? p.limit : since === null ? 200 : Infinity;
        if (es.length > limit) es = es.slice(es.length - limit);
        return es;
      };
      let es = pick();
      if (!es.length && since !== null && typeof p.wait_ms === "number") {
        await new Promise<void>((resolve) => {
          const t = setTimeout(resolve, Math.min(p.wait_ms as number, 30000));
          chatMock.waiters.push(() => { clearTimeout(t); resolve(); });
        });
        es = pick();
      }
      return { entries: es, status: chatStatusMock(repo) };
    }
    case "chat_send": {
      const text = String(p.text ?? "").trim();
      const files = (p.attachments as { name?: string; mime?: string; path?: string; data?: string }[] | undefined) ?? [];
      if (!text && !files.length) throw "the message is empty";
      if (typeof p.effort === "string" && p.effort && !["low", "medium", "high", "xhigh", "max"].includes(p.effort)) throw `unknown effort "${p.effort}"`;
      if (typeof p.model === "string" && p.model) chatMock.model = p.model;
      if (typeof p.effort === "string") chatMock.effort = p.effort || null;
      const seq = (chatMock.entries.at(-1)?.seq ?? 0) + 1;
      const attachments = files.map((f) => {
        const name = f.name ?? f.path?.split("/").pop() ?? "attachment";
        const size = f.data ? Math.floor((f.data.length * 3) / 4) : 48_213;
        if (size > 10 * 1024 * 1024) throw `${name} is ${(size / 1048576).toFixed(1)} MB; attachments can be at most 10.0 MB`;
        const mime = f.mime ?? mockMime(name);
        const path = `/Users/you/.pons/chat/demo-main/attachments/${seq}/${name}`;
        if (f.data && mime.startsWith("image/")) mockAttachmentData.set(path, `data:${mime};base64,${f.data}`);
        return { name, mime, path, size };
      });
      const id = chatPush({ kind: "user", text, from: "human:you", ...(attachments.length ? { attachments } : {}) });
      chatMock.queue.push({ id, text, from: "human:you", source: "user", at: Date.now(), ...(chatMock.running ? { next_step: true } : {}), ...(attachments.length ? { attachments } : {}) });
      const queued = !!chatMock.running;
      setTimeout(chatRun, 300);
      return { id, queued, status: chatStatusMock(repo) };
    }
    case "chat_unsend": {
      const id = Number(p.id);
      const i = chatMock.queue.findIndex((m) => m.id === id);
      if (i < 0) throw `message ${id} isn't queued: it was answered or unsent already, or there's no such message`;
      const [message] = chatMock.queue.splice(i, 1);
      chatPush({ kind: "message_unsent", id, by: "human:you" });
      return { id, message, status: chatStatusMock(repo) };
    }
    case "chat_task_stop": {
      const task = chatMock.background.find((t) => t.id === p.id);
      if (!task) throw `no background command ${p.id} in this chat`;
      if (task.stopping) return { task, already: true };
      task.stopping = true;
      chatPush({ kind: "notice", text: `you stopped the background command: ${task.description}` });
      // Claude Code ends it a moment later.
      setTimeout(() => { chatMock.background = chatMock.background.filter((t) => t !== task); }, 1500);
      return { task, already: false };
    }
    case "chat_stop": {
      const r = chatMock.running;
      if (r) {
        if (r.timer) clearTimeout(r.timer);
        chatMock.running = null;
        chatPush({ kind: "turn_end", turn: r.turn, exit_code: 143, stopped: true, error: null, duration_ms: Date.now() - r.started_at, usage: { input_tokens: null, output_tokens: null, cache_read_tokens: null, cache_write_tokens: null, cost_usd: 0.01, num_turns: null }, model: "claude-opus-5-5", result: null });
      }
      if (p.background && chatMock.background.length) {
        chatPush({ kind: "notice", text: `stopped the chat's background tasks: ${chatMock.background.map((t) => t.description).join("; ")}` });
        chatMock.background = [];
      }
      if (p.clear_queue && chatMock.queue.length) {
        chatPush({ kind: "notice", text: `dropped ${chatMock.queue.length} queued message(s)` });
        chatMock.queue = [];
      }
      setTimeout(chatRun, 300);
      return chatStatusMock(repo);
    }
    case "chat_run": {
      if (p.lane) throw "The browser preview runs ! commands in the main chat only.";
      const command = String(p.command ?? "").trim();
      if (!command) throw "the command is empty";
      return shellCommandMock(shellRun(command));
    }
    case "chat_run_stop": {
      const s = shellMock.get(Number(p.id));
      if (s && !s.done) {
        if (s.timer) clearTimeout(s.timer);
        s.done = true;
        s.stopped = true;
        chatPush({ kind: "shell_end", id: Number(p.id), exit_code: null, stopped: true, duration_ms: Date.now() - s.started, bytes: s.output.length });
      }
      return shellCommandMock(Number(p.id));
    }
    case "chat_run_output": {
      const s = shellMock.get(Number(p.id));
      const output = s?.output ?? "> demo@0.1.0 test\n> vitest run\n";
      return { command: s ? shellCommandMock(Number(p.id)) : null, output, offset: 0, next_offset: output.length, truncated: false };
    }
    case "chat_approvals":
      return mockQuestion.status === "pending" && chatMock.entries.some((e) => e.kind === "approval_request") ? [mockQuestion] : [];
    case "chat_answer": {
      const elsewhere = mockWaitingAnswer(repo, p);
      if (elsewhere) return elsewhere;
      const q = mockQuestion;
      if (p.id !== q.id || q.status !== "pending" || !chatMock.entries.some((e) => e.kind === "approval_request"))
        throw `no approval #${String(p.id)} is waiting`;
      if (p.allow && !p.answers) throw "answer every question";
      q.status = p.allow ? "allowed" : "denied";
      q.answered_by = "human:you";
      q.answers = (p.answers as Record<string, string> | undefined) ?? null;
      chatPush({ kind: "approval_answer", id: q.id, status: q.status, always: false, by: q.answered_by, message: null, answers: q.answers });
      return { ...q };
      }
    case "chat_mode": {
      const mode = String(p.mode ?? "");
      if (!["ask", "auto", "full", "default"].includes(mode)) throw `unknown approval mode "${mode}" (use ask, auto, full)`;
      chatMock.mode = mode === "default" ? null : (mode as ApprovalMode);
      const label = { ask: "Ask", auto: "Auto", full: "Full access" }[chatMock.mode ?? mockAgentSettings.approval_mode ?? "auto"];
      chatPush({ kind: "notice", text: `approval mode: ${chatMock.mode ? label : `the default (${label})`}, set by you (applies from the next message)` });
      return chatStatusMock(repo);
    }
    case "chat_reset": {
      if (chatMock.running) throw "a turn is running; stop it first (`pons chat stop`)";
      chatMock.session = null;
      chatPush({ kind: "notice", text: "started session 2 (session 1 is archived: `pons chat show 1`)" });
      chatMock.entries = chatMock.entries.slice(-1);
      return chatStatusMock(repo);
    }
    default:
      throw `The sample repo doesn't support "${method}" in the browser preview.`;
  }
}

// ---------- remote access (Settings card) ----------
// ?remote=off (default) | tailscale | waiting | retrying | cloudflare | stopped
// picks the starting state. "waiting": Tailscale isn't up yet; "retrying":
// the port is taken; "stopped": ponsd isn't running.

const remoteStart = new URLSearchParams(typeof location === "undefined" ? "" : location.search).get("remote") ?? "off";
const TS_DNS = "http://studio-mac.tail1a2b3.ts.net:7878";
const TS_IP = "http://100.101.102.103:7878";
// ?tailscale=running (default) | missing | stopped | signedout picks where
// Tailscale stands on this Mac. "Open Tailscale" in the preview signs in.
const tsStart = new URLSearchParams(typeof location === "undefined" ? "" : location.search).get("tailscale") ?? "running";
let tsMock: TailscaleState["state"] =
  tsStart === "missing" ? "not_installed" : tsStart === "stopped" ? "stopped" : tsStart === "signedout" ? "signed_out" : "running";

async function mockTailscale(command: string): Promise<unknown> {
  await sleep(300);
  if (command === "tailscale_open") {
    if (tsMock === "not_installed") throw "couldn't open Tailscale: is it in /Applications?";
    tsMock = "running";
    return null;
  }
  const running = tsMock === "running";
  return {
    state: tsMock,
    app: tsMock === "not_installed" ? null : "/Applications/Tailscale.app",
    cli: tsMock === "not_installed" ? null : "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    backend_state: { not_installed: null, stopped: "Stopped", signed_out: "NeedsLogin", running: "Running" }[tsMock],
    device: running ? "studio-mac" : null,
    dns_name: running ? "studio-mac.tail1a2b3.ts.net" : null,
    tailnet: running ? "you@example.com" : null,
    magicdns_suffix: running ? "tail1a2b3.ts.net" : null,
    ipv4: running ? "100.101.102.103" : null,
  } satisfies TailscaleState;
}

let remoteMock: { mode: "off" | "tailscale" | "cloudflare"; listener: string; running: boolean } = {
  mode: remoteStart === "waiting" || remoteStart === "tailscale" ? "tailscale" : remoteStart === "retrying" || remoteStart === "cloudflare" ? "cloudflare" : remoteStart === "stopped" ? "tailscale" : "off",
  listener: remoteStart === "waiting" ? "waiting" : remoteStart === "retrying" ? "retrying" : "listening",
  running: remoteStart !== "stopped",
};

let remoteSettle = 0;

async function mockRemoteAccess(command: string, args: Record<string, unknown>): Promise<unknown> {
  await sleep(250);
  if (command === "remote_access_set") {
    const mode = args.mode as typeof remoteMock.mode;
    if (!["off", "tailscale", "cloudflare"].includes(mode)) throw `unknown remote access mode "${String(mode)}"`;
    // Turning Tailscale on: ponsd restarts and is "waiting" for a couple of
    // polls before it listens, like the real thing.
    remoteMock = { mode, listener: mode === "tailscale" ? "waiting" : "listening", running: true };
    remoteSettle = mode === "tailscale" ? 2 : 0;
    const message = mode === "off"
      ? "remote access is off (restarted the background service)"
      : mode === "tailscale"
        ? "ponsd will serve remote clients on this machine's Tailscale address, port 7878 (tailnet peers only; it waits for Tailscale if it isn't up) (restarted the background service)"
        : "ponsd will serve remote clients on http://127.0.0.1:7878 (restarted the background service)";
    return { mode, restarted: true, message };
  }
  if (remoteSettle > 0 && tsMock === "running" && --remoteSettle === 0) remoteMock.listener = "listening";
  const { mode, running } = remoteMock;
  const ts = mode === "tailscale";
  let listener: RemoteListener | null = null;
  if (running && mode !== "off") {
    const base = { mode: ts ? "tailscale" : "listen", addrs: [] as string[] } as const;
    if (remoteMock.listener === "waiting" || (ts && tsMock !== "running")) {
      listener = { ...base, state: "waiting", detail: "waiting for Tailscale (not running, signed out, or not installed)", addrs: [], retry_in_secs: 8 };
    } else if (remoteMock.listener === "retrying") {
      listener = { ...base, state: "retrying", detail: "binding 127.0.0.1:7878: Address already in use (os error 48)", addrs: [], retry_in_secs: 16 };
    } else if (ts) {
      listener = { ...base, state: "listening", addrs: ["100.101.102.103:7878", "[fd7a:115c:a1e0::1234:5678]:7878"], url: TS_DNS, ip_url: TS_IP, magicdns_url: TS_DNS };
    } else {
      listener = { ...base, state: "listening", addrs: ["127.0.0.1:7878"], url: "http://127.0.0.1:7878", ip_url: "http://127.0.0.1:7878" };
    }
  }
  const listening = listener?.state === "listening";
  const known = ts && remoteMock.listener !== "waiting" && tsMock === "running";
  return {
    mode,
    listen: mode === "cloudflare" ? "127.0.0.1:7878" : null,
    tailscale: ts,
    port: ts ? 7878 : null,
    cf_access: null,
    serving: listening ? listener!.addrs[0] : null,
    daemon_running: running,
    listener,
    url: listening ? listener!.url ?? null : known ? TS_DNS : null,
    ip_url: listening ? listener!.ip_url ?? null : known ? TS_IP : null,
    magicdns_url: listening ? listener!.magicdns_url ?? null : known ? TS_DNS : null,
    tokens: [{ id: "a1b2c3", name: "phone", scope: "write", created_at: 1764600000 }],
  } satisfies RemoteAccessStatus;
}

// Chat attachments (#156): pasted images keep their bytes for the preview;
// picked files (paths) show a stand-in picture.
const mockAttachmentData = new Map<string, string>();
const MOCK_PICTURE = `data:image/svg+xml;utf8,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400"><rect width="640" height="400" fill="#f4f4f5"/><rect x="40" y="40" width="560" height="44" rx="8" fill="#e4e4e7"/><rect x="40" y="110" width="360" height="250" rx="8" fill="#e4e4e7"/><rect x="420" y="110" width="180" height="250" rx="8" fill="#d4d4d8"/></svg>',
)}`;
function mockMime(name: string): string {
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  return ({ png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml", pdf: "application/pdf" } as Record<string, string>)[ext]
    ?? "application/octet-stream";
}

// ---------- the Pons GitHub App (Settings card, #135) ----------
// ?githubapp=none (default) | installed | org picks the starting state.
// "Create app" finishes on the second poll; "Install" adds an installation
// the next time the list loads.

const ghStart = new URLSearchParams(typeof location === "undefined" ? "" : location.search).get("githubapp") ?? "none";
const ghSample = (org: boolean): GithubApp => ({
  id: 123456,
  slug: org ? "pons-acme" : "pons-studio-mac",
  name: org ? "Pons (Acme)" : "Pons (Studio Mac)",
  host: "github.com",
  owner_login: org ? "acme" : "you",
  owner_id: org ? 900 : 1000,
  owner_type: org ? "Organization" : "User",
  html_url: `https://github.com/apps/${org ? "pons-acme" : "pons-studio-mac"}`,
  client_id: "Iv23liExample",
  webhook_url: null,
  trusted: [],
  created_at: now - 3600,
});
let ghApp: GithubApp | null = ghStart === "none" ? null : ghSample(ghStart === "org");
let ghInstalled = ghStart === "installed";
let ghPolls = 0;
let ghListCalls = 0;

function ghStatus(): GithubAppStatus {
  const app = ghApp;
  return {
    configured: !!app,
    app,
    secrets: { private_key: !!app, webhook_secret: !!app, client_secret: !!app },
    install_url: app ? `https://github.com/apps/${app.slug}/installations/new` : null,
    settings_url: app ? `https://github.com/settings/apps/${app.slug}` : null,
    trusted_sender: !!app && (app.owner_type === "User" || (app.trusted ?? []).length > 0),
    events: app?.webhook_url ? "webhook" : "poll",
    activity: app && ghInstalled
      ? {
        last_check_post: { at: now - 600, ok: true, detail: "demo 3f9c2a1b: 1 check run posted" },
        last_poll: { at: now - 120, ok: true, detail: "synced issues of 1 repo(s)" },
      }
      : {},
  };
}

async function mockGithubApp(command: string, args: Record<string, unknown>): Promise<unknown> {
  await sleep(250);
  switch (command) {
    case "github_app_status":
      return ghStatus();
    case "github_app_installations":
      if (!ghApp) throw "no Pons GitHub App yet: create one in Settings › GitHub App, or run `pons github-app create`";
      // The preview "installs" the app by the time the list is re-checked.
      if (++ghListCalls >= 2) ghInstalled = true;
      return {
        installations: ghInstalled
          ? [{ id: 42, account: ghApp.owner_login, account_type: ghApp.owner_type, repository_selection: "selected", html_url: "https://github.com/settings/installations/42", suspended: false, repos: [`${ghApp.owner_login}/demo`] }]
          : [],
        repos: [
          { name: "demo", path: REPO, github_repo: "you/demo", installation: ghInstalled ? 42 : null },
          { name: "flowform", path: NO_REMOTE, github_repo: null, installation: null },
          { name: "demo", path: FORK, github_repo: "acme/demo", installation: null },
        ],
      };
    case "github_app_create_start":
      if (ghApp) throw "a Pons GitHub App is already set up; remove it first";
      ghPolls = 0;
      return { setup_id: "mock-setup", url: "about:blank", expires_in: 900 };
    case "github_app_create_poll":
      ghPolls++;
      if (ghPolls < 2) return { status: "pending" };
      ghApp = ghSample(false);
      return { status: "done", app: ghApp };
    case "github_app_remove": {
      const url = ghApp ? `https://github.com/settings/apps/${ghApp.slug}` : null;
      ghApp = null;
      ghInstalled = false;
      ghListCalls = 0;
      return url;
    }
    case "github_app_webhook":
      if (!ghApp) throw "no app";
      ghApp = { ...ghApp, webhook_url: (args.url as string | null) ?? null };
      return ghApp;
    case "github_app_trust":
      if (!ghApp) throw "no app";
      ghApp = { ...ghApp, trusted: [...(ghApp.trusted ?? []), { id: 4242, login: String(args.login) }] };
      return ghApp;
    case "github_app_untrust":
      if (!ghApp) throw "no app";
      ghApp = { ...ghApp, trusted: (ghApp.trusted ?? []).filter((t) => t.login !== args.login) };
      return ghApp;
  }
  return null;
}

// The disk guard: plenty of room in the browser preview, unless
// `localStorage["pons.mockDisk"]` says "warn" or "act" (to see the banner).
function mockDiskGuard(command: string, args: Record<string, unknown>) {
  const G = 1_000_000_000;
  let level: "ok" | "warn" | "act" = "ok";
  try {
    const v = localStorage.getItem("pons.mockDisk");
    if (v === "warn" || v === "act") level = v;
  } catch { /* not remembered */ }
  if (command === "disk_guard_clean") level = "ok";
  const free = level === "ok" ? 212 * G : level === "warn" ? 22 * G : 9 * G;
  const until = command === "disk_guard_override" && args.minutes ? Date.now() / 1000 + Number(args.minutes) * 60 : 0;
  const overridden = level === "act" && until > 0;
  return {
    settings: { enabled: true, warn_percent: 15, warn_gb: 30, act_percent: 8, act_gb: 15, starts_allowed_until: until },
    level,
    volumes: [{
      volume: "1", places: [{ path: "~/.pons/lanes", kind: "lanes" }], total: 1000 * G, free,
      warn_below: 30 * G, act_below: 15 * G, level, reclaimable: level === "ok" ? 0 : 41 * G,
      reclaimable_lanes: level === "ok" ? 0 : 6, reclaimable_by_hand: 0,
    }],
    starts_refused: level === "act" && !overridden,
    starts_overridden: overridden,
    checked_at: Date.now() / 1000,
  };
}

/** `storage` (lane storage, stage 3): sample sizes for the browser preview.
 * Cloned lanes share most of their source with the main checkout. */
function storageMock(repo: string) {
  const G = 1_000_000_000;
  const now = Math.floor(Date.now() / 1000);
  const size = (bytes: number, own?: number) => ({ bytes, own, entries: 1 });
  const lane = (name: string, status: "open" | "landed", build: number, extra: Record<string, unknown> = {}) => {
    const built = cleanedMock.has(name) ? 0 : build;
    const sizes = { measured_at: now - 120, change_id: "x", source: size(1.4 * G, 0.06 * G), build: size(built, built), private: size(48_000, 48_000), newest: now - 3600 };
    const blocked = (extra.busy as string | undefined) ?? (status === "landed" ? undefined : "it hasn't landed");
    return { lane: name, path: `/Users/you/.pons/lanes/sample/${name}`, intent: `Sample lane ${name}`, status, last_activity: now - 3600, sizes, would_free: blocked ? undefined : sizes.build, blocked, ...extra };
  };
  const lanes = [
    lane("parser-fix", "landed", 18.5 * G),
    lane("docs-pass", "landed", 0.2 * G),
    lane("api-v2", "open", 12 * G),
    lane("tests-flaky", "landed", 6 * G, { busy: "an agent is running in it" }),
  ];
  const total = lanes.reduce((n, l) => n + l.sizes.source.bytes + l.sizes.build.bytes + l.sizes.private.bytes, 0);
  const free = lanes.reduce((n, l) => n + (l.would_free?.bytes ?? 0), 0);
  return {
    repo, measured_at: now - 120, measuring: false, lanes, total: size(total), reclaimable: size(free, free),
    trash: size(0.3 * G, 0.3 * G), trash_path: "/Users/you/.pons/lanes/sample/.pons-trash",
    archive: size(220_000, 220_000), archive_path: "/Users/you/.pons/private/sample",
    archive_all: size(1_400_000, 1_400_000), archive_all_path: "/Users/you/.pons/private", auto_clean: true,
  };
}
