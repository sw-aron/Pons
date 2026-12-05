import assert from "node:assert/strict";
import { test } from "node:test";
import { enablePush, pushTarget, type PushPermission, type PushPlatform } from "../src/push";
import type { PushDevice } from "../src/types";

const EXPO = "ExponentPushToken[abcdefghijkl]";
const device: PushDevice = { id: "d1", platform: "ios", token_id: "t1", token_name: "phone", created_at: 0, expo_token: "x" };

function platform(over: Partial<PushPlatform> & { initial?: PushPermission; answer?: PushPermission } = {}) {
  const calls: string[] = [];
  const p: PushPlatform = {
    isDevice: true,
    os: "ios",
    getPermission: async () => {
      calls.push("get");
      return over.initial ?? "granted";
    },
    requestPermission: async () => {
      calls.push("request");
      return over.answer ?? "granted";
    },
    getExpoToken: async (projectId) => {
      calls.push(`token:${projectId}`);
      return EXPO;
    },
    ...over,
  };
  return { p, calls };
}

test("registers the Expo token with the host", async () => {
  const registered: [string, string | null][] = [];
  const client = { pushRegister: async (t: string, os: string | null) => (registered.push([t, os]), device) };
  const { p, calls } = platform({ initial: "undetermined" });
  const r = await enablePush(client, p, "proj-1");
  assert.deepEqual(r, { ok: true, device, expoToken: EXPO });
  assert.deepEqual(registered, [[EXPO, "ios"]]);
  assert.deepEqual(calls, ["get", "request", "token:proj-1"]);
});

test("says why pushes can't be turned on", async () => {
  const client = { pushRegister: async () => device };
  assert.equal((await enablePush(client, platform({ isDevice: false }).p, "p")).ok, false);
  const noProject = await enablePush(client, platform().p, undefined);
  assert.equal(!noProject.ok && noProject.reason, "no_project");
  const denied = platform({ initial: "denied" });
  const r = await enablePush(client, denied.p, "p");
  assert.equal(!r.ok && r.reason, "denied");
  assert.deepEqual(denied.calls, ["get"], "doesn't re-ask after a no");
  const tokenFails = await enablePush(client, platform({ getExpoToken: async () => { throw new Error("offline"); } }).p, "p");
  assert.equal(!tokenFails.ok && tokenFails.message, "Couldn't get a push token: offline");
  const refused = await enablePush({ pushRegister: async () => { throw new Error("403 forbidden"); } }, platform().p, "p");
  assert.equal(!refused.ok && refused.reason, "register_failed");
});

test("a tapped push opens the right screen", () => {
  assert.deepEqual(pushTarget({ kind: "chat_reply", repo: "/r" }), { screen: "chat", repo: "/r" });
  assert.deepEqual(pushTarget({ kind: "chat_approval", repo: "/r", lane: "x" }), { screen: "inbox" });
  assert.deepEqual(pushTarget({ kind: "approval_needed", repo: "/r", lane: "x" }), { screen: "inbox" });
  assert.deepEqual(pushTarget({ kind: "landed", repo: "/r", lane: "x" }), { screen: "lane", repo: "/r", lane: "x" });
  assert.deepEqual(pushTarget({ kind: "agent_finished", repo: "/r", lane: null }), { screen: "project", repo: "/r" });
  assert.deepEqual(pushTarget({ kind: "trunk_red", repo: "/r", lane: null }), { screen: "chat", repo: "/r" });
  assert.deepEqual(pushTarget({ kind: "trunk_red", repo: "" }), { screen: "inbox" });
  assert.equal(pushTarget(null), null);
  assert.equal(pushTarget({ kind: "landed" }), null);
});

test("a build without pushes says so without asking the OS", async () => {
  const client = { pushRegister: async () => assert.fail("should not register") };
  const { p, calls } = platform({ supported: false });
  const r = await enablePush(client, p, "proj-1");
  assert.equal(r.ok, false);
  assert.equal(!r.ok && r.reason, "unsupported");
  assert.deepEqual(calls, []);
});
