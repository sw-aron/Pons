import assert from "node:assert/strict";
import { test } from "node:test";
import { workerNotice } from "../src/workerNotice";

test("worker notices keep output verbatim, including commands and line breaks", () => {
  const body = "Worker first finished.\n!example\n\nWorker next exited with code 9.";
  for (const heading of ["2 workers finished successfully.", "2 worker results · 1 needs attention.",
    "2 worker results · 2 need attention.", "Worker job-1 exited with code 9.", "Worker job finished."]) {
    assert.deepEqual(workerNotice(heading + "\n\n" + body), { heading, body });
  }
  assert.equal(workerNotice("New session\nWorker job finished."), undefined);
});
