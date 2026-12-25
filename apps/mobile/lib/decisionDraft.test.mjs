import assert from "node:assert/strict";
import { test } from "node:test";
import { clarify, decisionDraft } from "./decisionDraft.ts";

test("same local ids on different hosts, projects and sessions have independent drafts", () => {
  const host = {};
  const decision = { id: 2, created_at: 123 };
  decisionDraft(host, "a", decision).text = "only for A";
  assert.equal(decisionDraft(host, "a", decision).text, "only for A");
  assert.equal(decisionDraft(host, "b", decision).text, "");
  assert.equal(decisionDraft({}, "a", decision).text, "");
  assert.equal(decisionDraft(host, "a", { ...decision, created_at: 124 }).text, "");
});

test("offline clarification retains the draft and receipt, and blocks a second submit", async () => {
  const draft = { text: "Can I undo that?" };
  const requests = [];
  const wait = Promise.withResolvers();
  const submit = () => clarify(draft, 8, false, () => String(requests.length), async choice => {
    requests.push(choice);
    if (requests.length === 1) await wait.promise;
  });
  const first = submit();
  await submit();
  assert.equal(requests.length, 1);
  wait.reject(new Error("offline"));
  await assert.rejects(first);
  assert.equal(draft.text, "Can I undo that?");
  await submit();
  assert.deepEqual(requests[0], { clarify: "Can I undo that?", request_id: "0", expected_rev: 8 });
  assert.deepEqual(requests[1], requests[0]);
  assert.equal(draft.text, "");
});

test("Explain simply preserves typed text, and a changed card needs a fresh receipt", async () => {
  const draft = { text: "save me" };
  const calls = [];
  const ask = rev => clarify(draft, rev, true, () => String(calls.length), async choice => {
    calls.push(choice);
    if (rev === 2) throw new Error("stale");
  });
  await assert.rejects(ask(2));
  await ask(3);
  assert.equal(draft.text, "save me");
  assert.deepEqual(calls[1], { clarify: "ELI5", request_id: "1", expected_rev: 3 });
});
