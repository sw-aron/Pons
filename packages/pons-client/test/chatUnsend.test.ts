import assert from "node:assert/strict";
import { test } from "node:test";
import { createMockClient } from "../src/mock";
import { remoteClient, RemoteError } from "../src/remote";

test("chatUnsend (#183, L103) sends chat_unsend with the id and the actor; refusals surface", async () => {
  const calls: unknown[] = [];
  const message = { id: 9, text: "fix it", from: "human:phone", at: 1, next_step: true, attachments: [{ name: "a.png", mime: "image/png", path: "/x/a.png", size: 3 }] };
  let refuse = false;
  const f = (async (_url: string, init: RequestInit) => {
    calls.push(JSON.parse(String(init.body)));
    const body = refuse
      ? { error: "message 9 was already taken by the running turn" }
      : { id: 1, result: { id: 9, message, status: { repo: "/r", queued: 0, queue: [] } } };
    return { ok: !refuse, status: refuse ? 400 : 200, json: async () => body } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://h.example", "pons_t", { fetch: f, actor: "human:phone" });
  const unsent = await c.chatUnsend("/r", 9);
  assert.deepEqual(calls[0], { id: 1, repo: "/r", method: "chat_unsend", params: { id: 9, by: "human:phone" } });
  assert.equal(unsent.message.text, "fix it");
  assert.equal(unsent.message.attachments?.[0].name, "a.png");
  refuse = true;
  await assert.rejects(c.chatUnsend("/r", 9), (e: unknown) => e instanceof RemoteError && /already taken/.test(e.message));
});

test("the mock holds a mid-turn message for the next step and lets it be unsent", async () => {
  const c = createMockClient();
  await c.chatSend("/Users/you/code/demo", "start a turn");
  const sent = await c.chatSend("/Users/you/code/demo", "actually, use the other file");
  assert.equal(sent.queued, true);
  const held = sent.status.queue.find((m) => m.id === sent.id);
  assert.equal(held?.next_step, true);
  const unsent = await c.chatUnsend("/Users/you/code/demo", sent.id);
  assert.equal(unsent.message.text, "actually, use the other file");
  assert.equal(unsent.status.queue.some((m) => m.id === sent.id), false);
  const log = await c.chatLog("/Users/you/code/demo");
  assert.ok(log.entries.some((e) => e.kind === "message_unsent" && e.id === sent.id));
  await assert.rejects(c.chatUnsend("/Users/you/code/demo", sent.id));
  await c.chatStop("/Users/you/code/demo", true);
});
