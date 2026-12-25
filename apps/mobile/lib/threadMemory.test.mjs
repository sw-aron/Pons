import assert from "node:assert/strict";
import { test } from "node:test";
import { threadMemory, sendOnce, sessionKey } from "./threadMemory.ts";

test("a local conversation id never bridges client sessions", () => {
  const a = {}, b = {};
  assert.notEqual(sessionKey(a), sessionKey(b));
  const draft = threadMemory(a, "1");
  Object.assign(draft, { text: "private", offset: 200, seen: 9 });
  assert.equal(threadMemory(a, "1"), draft);
  assert.deepEqual(threadMemory(a, "2"), { text: "" });
  assert.deepEqual(threadMemory(b, "1"), { text: "" });
});

test("retry reuses its receipt, while repeating a delivered message gets a fresh id", async () => {
  const memory = { text: "hello" };
  const ids = [];
  const send = async id => {
    ids.push(id);
    if (ids.length === 1) throw new Error("lost reply");
    return { message_id: 1 };
  };
  await assert.rejects(sendOnce(memory, "hello", send));
  assert.equal(memory.text, "hello");
  await sendOnce(memory, "hello", send);
  assert.equal(memory.text, "");
  await sendOnce(memory, "hello", send);
  assert.equal(ids[0], ids[1]);
  assert.notEqual(ids[1], ids[2]);
});

test("a late send cannot erase an edited draft", async () => {
  const memory = { text: "first" };
  const pending = Promise.withResolvers();
  const sending = sendOnce(memory, "first", () => pending.promise);
  memory.text = "second";
  pending.resolve({ message_id: 1 });
  await sending;
  assert.equal(memory.text, "second");
});
