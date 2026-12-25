import assert from 'node:assert/strict';
import { test } from 'node:test';
import { describeEvidence } from './threadEvidence.ts';

const choice = { id: 7, state: "answered", recommended_option: 1, selected_option: 2 };
const current = { held: true, observed_ms: 42, decisions: [choice] };
const read = (overrides = {}) => describeEvidence("a", { thread_id: "a", current, blockers: [], ...overrides });

test("evidence belongs to the open thread and requires explicit hold state", () => {
  assert.throws(() => read({ thread_id: "b" }));
  assert.throws(() => read({ current: { ...current, held: null } }));
  assert.deepEqual(read(), { held: true, at: 42, lines: ["Decision 7 · Selected option 2 · Suggested option 1"] });
});

test("withdrawals and custom answers never inherit an option or disclose text", () => {
  for (const change of [{ state: "dismissed" }, { state: "withdrawn" }, { state: "open" }, { custom_answer: true }]) {
    const decisions = [{ ...choice, ...change, answer: "secret" }];
    assert.doesNotMatch(read({ current: { ...current, decisions } }).lines.join(), /Selected|secret/);
  }
});

test("distinguish local evidence from incomplete work and unknown deployment", () => {
  const landing_receipts = ["recorded_locally", "unverified", "secret"].map(status =>
    ({ outcome: { status, commit_id: "a".repeat(40) } }));
  const result = read({ current: { ...current, decisions: [], landing_receipts },
    blockers: ["unknown_deployment_base", "secret"] });
  assert.deepEqual(result.lines, ["Landed locally · aaaaaaaaaaaa", "Landing unverified", "Landing unverified",
    "Deployed revision unknown", "Unrecognized blocker"]);
});
