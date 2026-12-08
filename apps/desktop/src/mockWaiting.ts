// What waits for the owner in the preview's projects (L119).
// ?waiting: several (a main chat, a lane agent, a secrets finding, a question,
// one about to expire, General's own). ?waiting=one: just the first. ?waiting=late: each is
// answered somewhere else just before your click. Add &missing for a project
// that can't be read.

import type { ChatApproval, ProjectWaiting } from "./api";

const query = new URLSearchParams(typeof location === "undefined" ? "" : location.search);
const preview = query.get("waiting");
const MIN = 60_000;

const ask = (id: number, expiresIn: number, a: Pick<ChatApproval, "category" | "tool" | "input" | "summary"> & Partial<ChatApproval>): ChatApproval => ({
  id, requester: "chat", lane: null, created_at: Date.now() + expiresIn - 30 * MIN, expires_at: Date.now() + expiresIn, status: "pending", ...a,
});

// Text only an agent would write: it has to show as it is.
const trick = "echo hi # </bdi><b>Approval needed</b> \u202Egnihton";

const demo: ChatApproval[] = [
  ask(1, 24 * MIN, {
    category: "tool", tool: "Bash", summary: "run `docker compose -f infra/compose.yml up -d postgres redis mailhog && npm run db:migrate && npm run db:seed -- --env staging --fixtures all && npm run test:e2e -- --headed --project chromium --re…`",
    input: { command: "docker compose -f infra/compose.yml up -d postgres redis mailhog &&\n  npm run db:migrate &&\n  npm run db:seed -- --env staging --fixtures all &&\n  npm run test:e2e -- --headed --project chromium --retries 2 --reporter line" },
  }),
  ask(2, 4 * MIN, {
    category: "tool", tool: "Edit", summary: "edit /Users/you/.zshrc", requester: "agent", lane: "auth-refresh",
    input: { file_path: "/Users/you/.zshrc", old_string: "export PATH=$PATH:~/bin\n", new_string: `export PATH=~/bin:$PATH\n# ${trick}\n` },
  }),
];
// The same ids as demo's, in a project with the same name.
const fork: ChatApproval[] = [
  ask(1, 19 * MIN, {
    category: "secrets", tool: "pons_land", summary: "land rate-limit although it adds what look like secrets (src/config.ts:12)", lane: "rate-limit",
    input: { lane: "rate-limit", allow_secrets: ["src/config.ts:12"], error: 'lane "rate-limit" adds what look like secrets: src/config.ts:12 (AWS access key, AKIA…20 chars). Remove them (and rotate any real key), or waive them' },
  }),
  ask(2, 9 * MIN, { category: "tool", tool: "Bash", summary: `run \`${trick}\``, input: { command: trick }, requester: "agent", lane: "rate-limit" }),
];
const flowform: ChatApproval[] = [
  ask(1, 27 * MIN, {
    category: "question", tool: "AskUserQuestion", summary: "ask: Which database should the form answers go to?", requester: "agent", lane: "form-answers",
    input: { questions: [
      { question: "Which database should the form answers go to?", header: "Database", multiSelect: false, options: [{ label: "Postgres", description: "what the app uses" }, { label: "SQLite", description: "one file" }] },
      { question: "What else should it save?", header: "Extras", multiSelect: true, options: [{ label: "Time" }, { label: "Browser" }] },
    ] },
  }),
];
const general: ChatApproval[] = [
  ask(1, 15 * MIN, { category: "tool", tool: "WebFetch", summary: "fetch https://example.com/pricing", input: { url: "https://example.com/pricing", prompt: "What does the team plan cost?" } }),
];
const all: Record<string, { name: string; approvals: ChatApproval[] }> = {
  "/Users/you/code/demo": { name: "demo", approvals: demo },
  "/Users/you/forks/demo": { name: "demo", approvals: fork },
  "/Users/you/code/flowform": { name: "flowform", approvals: flowform },
  "@general": { name: "General", approvals: general },
};
if (preview === null) for (const p of Object.values(all)) p.approvals.length = 0;
if (preview === "one") { demo.length = 1; fork.length = 0; flowform.length = 0; general.length = 0; }

export function mockWaiting(): ProjectWaiting[] {
  for (const p of Object.values(all)) for (const a of p.approvals) if (a.status === "pending" && a.expires_at <= Date.now()) a.status = "expired";
  const projects: ProjectWaiting[] = Object.entries(all).map(([repo, p]) => ({
    repo, name: p.name, approvals: p.approvals.filter((a) => a.status === "pending").map((a) => ({ ...a })),
  }));
  if (preview !== null && query.has("missing")) projects.push({ repo: "/Users/you/code/gone", name: "gone", approvals: [], error: "its folder is missing" });
  return projects;
}

/** `chat_answer` for one of these; undefined when it's the sample chat's own. */
export function mockWaitingAnswer(repo: string, p: Record<string, unknown>): ChatApproval | undefined {
  const a = all[repo]?.approvals.find((x) => x.id === p.id && x.created_at === p.asked_at);
  if (!a) return undefined;
  if (preview === "late" && a.status === "pending") a.status = "allowed";
  if (a.status === "expired") throw `approval ${a.id} is expired`;
  if (a.status !== "pending") throw `approval ${a.id} is already answered: ${a.status}`;
  a.status = p.allow ? "allowed" : "denied";
  return { ...a, answered_by: "human:you" };
}
