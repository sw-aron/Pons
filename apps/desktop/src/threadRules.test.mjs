import assert from 'node:assert/strict';
import { test } from 'node:test';
import { acknowledge, newBrief, requestKey } from './threadRules.ts';

test('only explicit creation transfers a brief, never conversation context', () => {
  assert.equal(newBrief('Start a thread to investigate Pons startup time.'), 'investigate Pons startup time.');
  assert.equal(newBrief('Please open a new chat for deployment planning'), 'deployment planning');
  for (const prompt of ['What is Pons?', 'Should I start a thread to debug?', 'Continue here.', 'Start a chat']) {
    assert.equal(newBrief(prompt), undefined);
  }
});

test('retries retain an id until acknowledged without affecting another thread', async () => {
  const values = new Map();
  globalThis.sessionStorage = { getItem: key => values.get(key), setItem: (key, value) => values.set(key, value), removeItem: key => values.delete(key) };
  try {
    const key = await requestKey('A', 'Hi');
    assert.equal(await requestKey('A', 'Hi'), key);
    assert.notEqual(await requestKey('B', 'Hi'), key);
    acknowledge('A', key);
    assert.notEqual(await requestKey('A', 'Hi'), key);
  } finally { delete globalThis.sessionStorage; }
});

test("only an anchored instruction opens a fresh chat", () => {
  assert.equal(newBrief(" New chat:  Check logs\nthen summarize "), "Check logs\nthen summarize");
  assert.equal(newBrief("Please create a new conversation about maps"), "maps");
  assert.equal(newBrief("Open a thread:\nWork on Pons"), "Work on Pons");
  for (const prompt of ["New chat:", "Use New Chat: maps", "> New chat: maps", "New chat?", "Please\nstart a chat to test"]) {
    assert.equal(newBrief(prompt), undefined);
  }
});
