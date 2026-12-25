import assert from "node:assert/strict";
import { test } from "node:test";
import { confirmedStop, projectThread, readWorkers } from "./threadWorkers.ts";

const route = { thread_id: "a", repo: "/repo", legacy_route: "/repo", archived: false };
test("only one active project route can supply worker controls", () => {
  const linked = { ...route, thread_id: "b", legacy_route: null };
  assert.equal(projectThread("/repo", [linked, route]), "a");
  for (const catalog of [[linked], [route, route], [{ ...route, archived: true }], [{ ...route, repo: "/other" }]]) {
    assert.equal(projectThread("/repo", catalog), undefined);
  }
});

test("worker snapshots and stop receipts bind to the exact dispatch", () => {
  const worker = { worker_id: "a".repeat(64), lane: "one", running: true, exit_code: null };
  const view = { thread_id: "a", workers: [worker] };
  assert.deepEqual(readWorkers("a", view), [worker]);
  assert.throws(() => readWorkers("b", view));
  for (const invalid of [{ worker_id: "one" }, { running: "false" }, { lane: null }]) {
    assert.throws(() => readWorkers("a", { ...view, workers: [{ ...worker, ...invalid }] }));
  }
  const receipt = { thread_id: "a", worker_id: worker.worker_id, running: false };
  assert.ok(confirmedStop("a", worker.worker_id, receipt));
  assert.ok(!confirmedStop("b", worker.worker_id, receipt));
  assert.ok(!confirmedStop("a", "b".repeat(64), receipt));
  assert.ok(!confirmedStop("a", worker.worker_id, { ...receipt, running: true }));
});
