import assert from "node:assert/strict";
import { test } from "node:test";
import { createMockClient } from "../src/mock";
import { remoteClient } from "../src/remote";

test("decisions (L116) are answered and dismissed as this device", async () => {
  const calls: { method: string; params: unknown }[] = [];
  const f = (async (_url: string, init: RequestInit) => {
    calls.push(JSON.parse(String(init.body)));
    return { ok: true, status: 200, json: async () => ({ id: 1, result: {} }) } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://h.example", "pons_t", { fetch: f, actor: "human:phone" });
  await c.decisionAnswer("/r", 3, { option: "Yes" });
  await c.decisionAnswer("/r", 4, { text: "ask me on Monday" });
  await c.decisionDismiss("/r", 5);
  assert.deepEqual(calls.map((x) => [x.method, x.params]), [
    ["chat_decision_answer", { id: 3, option: "Yes", by: "human:phone" }],
    ["chat_decision_answer", { id: 4, text: "ask me on Monday", by: "human:phone" }],
    ["chat_decision_dismiss", { id: 5, by: "human:phone" }],
  ]);
});

test("in the mock an answer sends one message and closes the decision", async () => {
  const c = createMockClient();
  const repo = "/Users/you/code/demo";
  const open = (await c.chatStatus(repo)).decisions ?? [];
  assert.ok(open.length >= 2);
  const d = open[0];
  const sent = await c.decisionAnswer(repo, d.id, { option: d.options[0].label });
  assert.equal(sent.decision.answer, d.options[0].label);
  assert.equal(sent.status.decisions?.some((x) => x.id === d.id), false);
  await assert.rejects(c.decisionAnswer(repo, d.id, { option: d.options[0].label }), /already answered/);
  const said = (await c.chatLog(repo)).entries.filter((e) => e.kind === "user" && e.text.includes(d.question));
  assert.equal(said.length, 1);
  await c.decisionDismiss(repo, open[1].id);
  await c.chatStop(repo, true);
});

test("clarifications always target the originating repo, with no fallback answer", async () => {
  const calls: { repo: string; params: unknown }[] = [];
  const f = (async (_url: string, init: RequestInit) => {
    calls.push(JSON.parse(String(init.body)));
    return { ok: false, status: 400, json: async () => ({ error: "provide an option or text" }) } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://paired.example", "test", { fetch: f, actor: "human:phone" });
  const mixed = { clarify: "ELI5", request_id: "retry", expected_rev: 3, text: "never", option: "never" };
  for (const repo of ["/first", "/second"]) await assert.rejects(c.decisionAnswer(repo, 1, mixed));
  assert.deepEqual(calls.map(c => [c.repo, c.params]), ["/first", "/second"].map(repo => [repo,
    { id: 1, clarify: "ELI5", request_id: "retry", expected_rev: 3, by: "human:phone" }]));
});

test("explanations are idempotent, keep the card open, and never start work", async () => {
  const c = createMockClient();
  const repo = "/Users/you/code/demo";
  const before = await c.chatStatus(repo);
  const d = before.decisions![0];
  const choice = { clarify: "ELI5", request_id: "one", expected_rev: d.rev ?? 0 };
  const first = await c.decisionAnswer(repo, d.id, choice);
  const retry = await c.decisionAnswer(repo, d.id, choice);
  assert.equal(first.id, retry.id);
  assert.equal(first.queued, false);
  assert.equal(first.decision.state, "open");
  assert.deepEqual(retry.status.queue, before.queue);
  assert.deepEqual(retry.status.decisions, before.decisions);
  await assert.rejects(c.decisionAnswer(repo, d.id, { ...choice, clarify: "changed" }));
  await assert.rejects(c.decisionAnswer(repo, d.id, { text: "yes", expected_rev: 999 }));
  const log = await c.chatLog(repo, { since: first.id - 1 });
  assert.deepEqual(log.entries.map(e => e.kind), ["notice", "notice"]);
  await c.decisionDismiss(repo, d.id);
  await assert.rejects(c.decisionAnswer(repo, d.id, { ...choice, request_id: "two" }));
});
