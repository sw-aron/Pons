import assert from "node:assert/strict";
import { test } from "node:test";
import { threadMemory, sendOnce, sessionKey, handoff, newBrief } from "./threadMemory.ts";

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

test("only the desktop's explicit new conversation phrases transfer a brief", async () => {
  assert.equal(newBrief("Start a thread to investigate Pons startup time."), "investigate Pons startup time.");
  assert.equal(newBrief("Please open a new chat for deployment planning"), "deployment planning");
  assert.equal(newBrief("Create another conversation to plan\nthe rollout"), "plan\nthe rollout");
  for (const text of ["What is Pons?", "Should I start a thread to debug?", "Continue here.", "Start a chat",
    "What if I open a chat for planning?", "start a chat to  ", "Please explain how to create a new thread to test."]) {
    assert.equal(newBrief(text), undefined);
    assert.equal(await handoff({ text }, text, 0, { create: assert.fail }, () => true, assert.fail), false);
  }
});

test("a lost create reply preserves the draft and retries just the brief with one ID", async () => {
  const text = "Start a new chat to review a proposal";
  const memory = { text, title: "private", seen: 42, offset: 91 };
  const calls = [], opened = [];
  const api = { create: async (...args) => {
    calls.push(args);
    if (calls.length === 1) throw new Error("lost reply");
    return { thread_id: "child" };
  } };
  const start = () => handoff(memory, text, 0, api, () => true, id => opened.push(id));
  await assert.rejects(start(), /lost reply/);
  assert.equal(memory.text, text);
  assert.equal(await start(), true);
  assert.deepEqual(calls[0], [calls[1][0], { message: "review a proposal" }]);
  assert.deepEqual(opened, ["child"]);
  assert.equal(memory.text, "");
  await start();
  assert.notEqual(calls[2][0], calls[1][0]);
});

test("a delayed reply cannot take focus after switching hosts or erase a new draft", async () => {
  let active = true;
  const text = "Open a conversation for QA";
  const memory = { text };
  const result = Promise.withResolvers();
  const pending = handoff(memory, text, 0, { create: () => result.promise }, () => active, assert.fail);
  active = false;
  memory.text = "another draft";
  result.resolve({ thread_id: "old-host-child" });
  assert.equal(await pending, true);
  assert.equal(memory.text, "another draft");
});

test("unsupported transfer keeps attachments and text in the original draft", async () => {
  const text = "Create a new chat to inspect the file";
  const memory = { text };
  await assert.rejects(handoff(memory, text, 1, { create: assert.fail }, () => true, assert.fail), /attachments/);
  await assert.rejects(handoff(memory, text, 0, undefined, () => true, assert.fail), /owner device/);
  assert.deepEqual(memory, { text });
});

test("only an anchored instruction opens a fresh chat", () => {
  assert.equal(newBrief(" New chat:  Check logs\nthen summarize "), "Check logs\nthen summarize");
  assert.equal(newBrief("Please create a new conversation about maps"), "maps");
  assert.equal(newBrief("Open a thread:\nWork on Pons"), "Work on Pons");
  for (const prompt of ["New chat:", "Use New Chat: maps", "> New chat: maps", "New chat?", "Please\nstart a chat to test"]) {
    assert.equal(newBrief(prompt), undefined);
  }
});
