import assert from "node:assert/strict";
import { test } from "node:test";
import { hasEarlierChat, inboxRequests, requestKey, requestExpiry } from "./inboxRequests.ts";

const common = { id: 1, created_at: 1 };
const open = { ...common, repo: "/host/local", lane: "agent", status: "open" };
const pending = { ...common, status: "pending" };

test("a lane request uses its authorized route and closed cards disappear", async () => {
  const client = {
    chatStatus: async () => ({ approvals: [pending, { ...pending, status: "allowed" }] }),
    chatSecrets: async path => {
      assert.equal(path, "/asking");
      return [open, { ...open, status: "saved" }, { ...open, status: "gone" }];
    },
    chatApprovals: assert.fail,
  };
  const result = await inboxRequests(client, "/asking", true, false);
  assert.equal(result.incomplete, false);
  assert.deepEqual(result.secrets, [open]);
  assert.deepEqual(result.approvals, [pending]);
  assert.notEqual(requestKey("/asking", open), requestKey("/another", open));
  assert.notEqual(requestKey("/asking", open), requestKey("/asking", { ...open, lane: "other" }));
});

test("existing host cards need no repo and no lane lookup", async () => {
  const client = {
    chatStatus: async path => {
      assert.equal(path, "@general");
      return { approvals: [pending], secret_requests: [open] };
    },
    chatSecrets: assert.fail, chatApprovals: assert.fail,
  };
  const result = await inboxRequests(client, "@general", true, true);
  assert.deepEqual(result.approvals, [pending]);
  assert.deepEqual(result.secrets, [open]);
  assert.notEqual(requestKey("@general", pending), requestKey("/project", pending));
});

test("readers never request or display secret metadata in Inbox", async () => {
  const client = {
    chatStatus: async () => ({ secret_requests: [open] }),
    chatSecrets: assert.fail, chatApprovals: async () => [pending],
  };
  const result = await inboxRequests(client, "/project", false, false);
  assert.deepEqual(result.secrets, []);
  assert.deepEqual(result.approvals, [pending]);
});

test("one missing endpoint keeps other cards visible and reports partial results", async () => {
  const result = await inboxRequests({
    chatStatus: async () => { throw Error("offline"); },
    chatSecrets: async () => [open], chatApprovals: async () => [pending],
  }, "/project", true, false);
  assert.equal(result.incomplete, true);
  assert.deepEqual(result.secrets, [open]);
  assert.deepEqual(result.approvals, [pending]);
});

test("expiry uses the host clock and warns for the last five minutes", async () => {
  const result = await inboxRequests({
    chatStatus: async () => ({ approvals: [pending], host_now: 100_000 }),
  }, "@general", true, true);
  assert.ok(Math.abs(Date.now() + result.offset - 100_000) < 1000);
  assert.equal(requestExpiry(400_000, 100_000).label, "Expires in 5 min");
  assert.equal(requestExpiry(400_001, 100_000).label, "");
  assert.equal(requestExpiry(400_000, 400_000).expired, true);
  assert.equal(requestExpiry(null, 400_000).expired, false);
});

test("a fresh host never needs a General workspace", async () => {
  const host = rows => ({ threads: { list: async () => rows } });
  assert.equal(await hasEarlierChat(host([]), "@general"), false);
  assert.equal(await hasEarlierChat(host([{ repo: "@general" }]), "@general"), false);
  assert.equal(await hasEarlierChat(host([{ legacy_route: "@general" }]), "@general"), true);
  assert.equal(await hasEarlierChat({}, "@general"), true);
});
