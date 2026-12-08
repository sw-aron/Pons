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
