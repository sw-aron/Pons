import assert from "node:assert/strict";
import { test } from "node:test";
import { answerThread, boundRequest } from "./threadAnswers.ts";

const receipt = "a".repeat(64);
const card = { id: 1, status: "pending", input: { private: "marker" }, category: "tool",
  thread_request: { receipt, thread_id: "first", can_allow: true } };

test("one-time desktop approval sends only the bound request identity", async () => {
  const send = async op => {
    assert.deepEqual(op, { op: "answer", id: 1, thread_id: "first", receipt, allow: true });
    return { id: 1, thread_id: "first", status: "allowed" };
  };
  const done = await answerThread(send, "first", card, true);
  assert.equal(done.always, false);
  assert.equal(boundRequest("first", done), undefined);
  assert.equal(boundRequest("second", card), undefined);
  assert.equal(boundRequest("first", { ...card, thread_request: undefined }), undefined);
  await assert.rejects(answerThread(send, "second", card, true), /Refresh/);
  await assert.rejects(answerThread(async () => ({ id: 1, thread_id: "second", status: "allowed" }), "first", card, true), /Unexpected/);
});

test("questions and holds keep dismissal independent of permission to allow", async () => {
  const question = { ...card, category: "question" };
  const held = { ...question, thread_request: { ...card.thread_request, can_allow: false } };
  const answers = { Choice: "Left" };
  const send = async op => {
    assert.equal(op.answers, op.allow ? answers : undefined);
    return { id: 1, thread_id: "first", status: op.allow ? "allowed" : "denied" };
  };
  await assert.rejects(answerThread(send, "first", held, true, answers), /Refresh/);
  await assert.rejects(answerThread(send, "first", question, true), /Unexpected/);
  assert.equal((await answerThread(send, "first", held, false)).status, "denied");
  assert.deepEqual((await answerThread(send, "first", question, true, answers)).answers, answers);
});
