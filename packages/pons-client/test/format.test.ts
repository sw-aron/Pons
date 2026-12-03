import assert from "node:assert/strict";
import { test } from "node:test";
import { approvalModeLabel, waitingMessages } from "../src/format";
import type { ChatQueued } from "../src/types";

const q = (id: number, sent?: string): ChatQueued => ({ id, text: `m${id}`, from: "human:you", at: 0, ...(sent ? { sent } : {}) });

test("a message is queued only behind a running turn; otherwise it's starting (#144)", () => {
  // The first message of a new session, or any message after a turn ended.
  assert.deepEqual(waitingMessages({ running: false, queue: [q(1)] }), { queued: [], starting: [1] });
  // Sent while a turn runs: queued, except what the live process already took.
  assert.deepEqual(waitingMessages({ running: true, queue: [q(2), q(3, "u")] }), { queued: [2], starting: [] });
  assert.deepEqual(waitingMessages(null), { queued: [], starting: [] });
});

test("approval modes read as people say them", () => {
  assert.equal(approvalModeLabel("ask"), "Ask");
  assert.equal(approvalModeLabel("auto"), "Auto");
  assert.equal(approvalModeLabel("full"), "Full access");
});
