import assert from "node:assert/strict";
import { test } from "node:test";
import { createMockClient } from "../src/mock";
import { remoteClient, RemoteError } from "../src/remote";

test("chatAttachment (#199) asks by message id and index, never by path; full and max pass through", async () => {
  const calls: unknown[] = [];
  let refuse = false;
  const f = (async (_url: string, init: RequestInit) => {
    const body = JSON.parse(String(init.body));
    calls.push(body);
    const reply = refuse
      ? { error: "message 7 has 1 attachment(s); there's no attachment 3 (they count from 0)" }
      : {
          id: body.id,
          result: {
            message: 7, index: 0, name: "photo.jpg", mime: "image/jpeg", stored_mime: "image/jpeg", size: 2_400_000,
            full: !!body.params.full, width: 320, height: 240, data: "/9j/AA==",
          },
        };
    return { ok: !refuse, status: refuse ? 400 : 200, json: async () => reply } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  const thumb = await c.chatAttachment("/r", 7, 0);
  assert.deepEqual(calls[0], { id: 1, repo: "/r", method: "chat_attachment", params: { message: 7, index: 0 } });
  assert.equal(thumb.full, false);
  assert.equal(thumb.mime, "image/jpeg");
  assert.equal(thumb.width, 320);
  await c.chatAttachment("/r", 7, 0, { full: true });
  assert.deepEqual((calls[1] as { params: unknown }).params, { message: 7, index: 0, full: true });
  await c.chatAttachment("/r", 7, 0, { max: 800 });
  assert.deepEqual((calls[2] as { params: unknown }).params, { message: 7, index: 0, max: 800 });
  refuse = true;
  await assert.rejects(c.chatAttachment("/r", 7, 3), (e: unknown) => e instanceof RemoteError && /no attachment 3/.test(e.message));
});

test("the mock reads back what was sent, by message and index", async () => {
  const c = createMockClient();
  const repo = "/Users/you/code/demo";
  const sent = await c.chatSend(repo, "look at [Image #1] and [File #2: notes.txt]", [
    { name: "shot.jpg", mime: "image/jpeg", data: "/9j/AA==" },
    { name: "notes.txt", mime: "text/plain", data: "aGk=" },
  ]);
  const photo = await c.chatAttachment(repo, sent.id, 0);
  assert.equal(photo.name, "shot.jpg");
  assert.equal(photo.data, "/9j/AA==");
  await assert.rejects(c.chatAttachment(repo, sent.id, 1), /isn't an image/);
  const notes = await c.chatAttachment(repo, sent.id, 1, { full: true });
  assert.equal(notes.data, "aGk=");
  await assert.rejects(c.chatAttachment(repo, sent.id, 2));
  await c.chatStop(repo, true);
});
