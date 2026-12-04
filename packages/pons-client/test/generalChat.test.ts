import assert from "node:assert/strict";
import { test } from "node:test";
import { createMockClient } from "../src/mock";
import { remoteClient } from "../src/remote";
import { GENERAL_CHAT } from "../src/types";

test("the general chat (L112) is addressed by its reserved id", async () => {
  const calls: unknown[] = [];
  const f = (async (_url: string, init: RequestInit) => {
    calls.push(JSON.parse(String(init.body)));
    const body = { id: 1, result: { repo: "/Users/me/.pons/general", general: true, queued: 0, queue: [] } };
    return { ok: true, status: 200, json: async () => body } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  const status = await c.chatStatus(GENERAL_CHAT);
  assert.deepEqual(calls[0], { id: 1, repo: "@general", method: "chat_status" });
  assert.equal(status.general, true);
});

test("the mock keeps the general chat apart from a project's", async () => {
  const c = createMockClient();
  await c.chatSend(GENERAL_CHAT, "what's running everywhere?");
  const general = await c.chatStatus(GENERAL_CHAT);
  assert.equal(general.general, true);
  const project = await c.chatStatus("/Users/you/code/demo");
  assert.equal(project.general, false);
});

test("generalUnwatch (L112) stops watches on the general chat", async () => {
  const calls: unknown[] = [];
  const f = (async (_url: string, init: RequestInit) => {
    calls.push(JSON.parse(String(init.body)));
    return { ok: true, status: 200, json: async () => ({ id: 1, result: [] }) } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  assert.deepEqual(await c.generalUnwatch({ id: 2 }), []);
  assert.deepEqual(calls[0], { id: 1, repo: "@general", method: "general_unwatch", params: { id: 2 } });
});
