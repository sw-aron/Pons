// A sample repo for running the UI in a plain browser (no Tauri). Only used
// when `inTauri` is false.

import type { AgentRun, Asset, Landing, LaneView, Review, WhyOutcome } from "./api";

const now = Math.floor(Date.now() / 1000);
const REPO = "/Users/you/code/demo";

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
    files: [{ path: "README.md", kind: "modified" }],
    has_conflict: false,
    on_trunk_tip: false,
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
    files: [{ path: "src/config/parse.ts", kind: "conflict" }],
    has_conflict: true,
    on_trunk_tip: true,
  },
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

function review(lane: string): Review {
  const view = lanes.find((l) => l.name === lane) ?? lanes[0];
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
        : [],
    configured_checks: ["tests", "tester"],
    require_checks: true,
    ready: !blocked && view.name === "auth-refresh",
    blockers: view.has_conflict
      ? ["has conflicts to resolve"]
      : !view.on_trunk_tip
        ? ["behind trunk; run `pons sync docs-setup` then `pons test docs-setup`"]
        : view.name === "auth-refresh"
          ? []
          : ["checks not passed: tests (not run), tester (not run)"],
  };
}

const landings: Landing[] = [
  { change_id: "lskznypqrlns", lane: "greeting", commit_id: "3ca50cee9eb3", intent: "Add a greeting line",
    provenance: { actor: you, thread: null }, landed_at: now - 3600 },
  { change_id: "mxnlutxsvlrp", lane: "auth-cache", commit_id: "fc38cc1ab2d4", intent: "Cache the session lookup per request",
    provenance: { actor: claude, thread: "t3code:thread/41ab09" }, landed_at: now - 86400 },
  { change_id: "olturlyntzmk", lane: "ci", commit_id: "a1e644d72cf2", intent: "Run tests on every push",
    provenance: { actor: codex, thread: null }, landed_at: now - 172800 },
];

const why: WhyOutcome = {
  path: "src/auth/refresh.ts",
  revision: "trunk",
  commit_id: "791b9b985751",
  hunks: [
    { start_line: 1, end_line: 9, commit_id: "a1e644d72cf2", source: "git", change_id: null, lane: null,
      intent: "initial import", actor: null, thread: null, checks: [], author: "You", author_time: now - 900000,
      lines: ["import { fetchToken } from \"./api\";", "import type { Session } from \"./types\";", "",
        "let inflight: Promise<Token> | null = null;", "", "/**", " * Refresh the session's access token.", " */",
        "export async function refresh(session: Session) {"] },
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

export async function mock(command: string, args: Record<string, unknown>): Promise<unknown> {
  await Promise.resolve();
  const req = (args.request ?? {}) as { method?: string; params?: Record<string, unknown> };
  switch (command) {
    case "repos":
      return [
        { path: REPO, name: "demo", added_at: now },
        { path: "/Users/you/code/flowform", name: "flowform", added_at: now },
      ];
    case "daemon_status":
      return { running: true, socket: "~/.pons/ponsd.sock", info: { version: "0.1.0", repos: [REPO] } };
    case "assets":
      return assets;
    case "agents":
      return agents;
    case "agent_log":
      return { ...agents[0], output: "Reading src/config/parse.ts…\nAdding a guard for empty input…\nRunning tests: 14 passed\n", truncated: false };
    case "whoami":
      return "human:you";
    case "test":
      return { lane: args.lane, commit_id: "6007ef09", config_source: "trunk", results: review(String(args.lane)).checks, passed: true };
    case "pons":
      switch (req.method) {
        case "lanes":
          return lanes;
        case "review":
          return review(String(req.params?.lane));
        case "log":
          return landings;
        case "why":
          return { ...why, path: String(req.params?.path) };
        case "authority":
          return { authority: "git", remote: "origin", trunk: "main", trunk_commit_id: "791b9b985751", remote_commit_id: "791b9b985751", ahead: 0, behind: 0 };
        case "files":
          return { revision: "trunk", commit_id: "791b9b98", files };
        default:
          throw `The sample repo doesn't support "${req.method}" in the browser preview.`;
      }
    default:
      throw `The sample repo doesn't support "${command}" in the browser preview.`;
  }
}
