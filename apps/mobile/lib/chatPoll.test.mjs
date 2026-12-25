import assert from "node:assert/strict";
import { test } from "node:test";
import { chatPoll } from "./chatPoll.ts";
import { readDecisionStatus } from "./decisionRules.ts";

for (const outcome of ["resolve", "reject"]) {
  test(`late host A ${outcome} cannot affect host B or drain A's queue`, async () => {
    const old = Promise.withResolvers();
    const fresh = Promise.withResolvers();
    const calls = [];
    const errors = [];
    let shown = { status: null, closed: new Map() };
    const follow = (host, reply) => chatPoll(
      (full) => {
        calls.push([host, full]);
        return reply.promise;
      },
      (status) => { shown = readDecisionStatus(shown, status); },
      (err) => errors.push(err),
    );
    const a = follow("a", old);
    const pending = a.refresh(true);
    await a.refresh();
    a.dispose();
    const b = follow("b", fresh);
    const current = b.refresh(true);
    assert.deepEqual(calls, [["a", true], ["b", true]]);
    fresh.resolve({ decisions_rev: 1, decisions: [{ id: 1, question: "B" }] });
    await current;
    old[outcome]({ decisions_rev: 50, decisions: [{ id: 1, question: "A" }] });
    await pending;
    await a.refresh();
    assert.equal(shown.status.decisions[0].question, "B");
    assert.equal(shown.status.decisions_rev, 1);
    assert.deepEqual(errors, []);
    assert.equal(calls.length, 2);
  });
}

test("refreshes during a read coalesce and a full read wins", async () => {
  const calls = [];
  const poll = chatPoll(
    async (full) => calls.push(full),
    () => {},
    assert.fail,
  );
  await Promise.all([poll.refresh(), poll.refresh(true), poll.refresh()]);
  assert.deepEqual(calls, [false, true]);
});
