import assert from "node:assert/strict";
import { test } from "node:test";
import { approvalModeLabel, waitingMessages, formatBytes, storageSize, storageSummary } from "../src/format";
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

test("the phone's storage line says sizes honestly, or nothing before a measurement", () => {
  const G = 1_000_000_000;
  const size = (bytes: number, own?: number) => ({ bytes, own, entries: 1 });
  const base = { measuring: false, lanes: [], total: size(42 * G, 31 * G), reclaimable: size(0, 0) };
  assert.equal(storageSummary(null), null);
  assert.equal(storageSummary({ ...base }), null);
  assert.equal(storageSummary({ ...base, measured_at: 1 }), "Lanes take up to 42 GB");
  assert.equal(
    storageSummary({ ...base, measured_at: 1, reclaimable: size(19 * G, 19 * G), trash: size(0.3 * G), archive: size(220_000, 220_000) }),
    "Lanes take up to 42 GB · finished lanes' build output 19 GB · trash up to 300 MB · archived notes 220 KB",
  );
  assert.equal(formatBytes(999), "999 B");
  assert.equal(storageSize(size(5 * G, 5 * G)), "5.0 GB");
});
