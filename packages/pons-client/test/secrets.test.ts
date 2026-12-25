import assert from "node:assert/strict";
import { test } from "node:test";
import { remoteClient } from "../src/remote";
import { createMockClient } from "../src/mock";
import {
  initialScope, lastsLabel, SECRET_FORM_NOTE, secretOutcome, secretScopes, secretValueProblem,
} from "../src/secrets";

// Synthetic; never a real secret.
const VALUE = "sk_test_SYNTHETIC_0123456789";

test("values too short to hide in output are refused before they're sent", () => {
  assert.equal(secretValueProblem(""), null);
  assert.match(secretValueProblem("1234567") ?? "", /8 characters/);
  assert.match(secretValueProblem("1234567\n") ?? "", /8 characters/, "a trailing newline doesn't count");
  assert.equal(secretValueProblem("12345678"), null);
  assert.equal(secretValueProblem("éééé"), null, "bytes, not characters");
  assert.ok(!(secretValueProblem("1234567") ?? "").includes("1234567"), "the message never quotes the value");
});

test("a key keeps its line breaks, and one that lost them is refused before it's sent", () => {
  // Synthetic, PEM-shaped; not a key.
  const pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nSYNTHETIC0123456789abcdef\n-----END OPENSSH PRIVATE KEY-----\n";
  assert.equal(secretValueProblem(pem), null);
  assert.equal(secretValueProblem(pem.replace(/\n/g, "\r\n")), null);
  for (const [mangled, says] of [
    [pem.replace(/\n/g, ""), /line breaks were lost/],
    [pem.replace(/\n/g, " "), /line breaks were lost/],
    ["-----BEGIN OPENSSH PRIVATE KEY-----\nSYNTHETIC0123456789abcdef\n", /only the start/],
  ] as const) {
    const why = secretValueProblem(mangled) ?? "";
    assert.match(why, says);
    assert.ok(!why.includes("SYNTHETIC"), "the message never quotes the value");
  }
  assert.match(secretValueProblem(pem.repeat(300)) ?? "", /16 KB/);
});

test("each chat offers the scopes it can give", () => {
  assert.deepEqual(secretScopes({ lane: null, general: true }).map((s) => s.key), ["chat"]);
  assert.deepEqual(secretScopes({ lane: null, general: false }).map((s) => s.key), ["chat", "project"]);
  assert.deepEqual(secretScopes({ lane: "fix", general: false }).map((s) => s.key), ["lane", "project"]);
  assert.equal(initialScope("project", { lane: null, general: true }), "chat");
  assert.equal(initialScope("project", { lane: "fix", general: false }), "project");
  assert.equal(initialScope("chat", { lane: "fix", general: false }), "lane");
});

test("closed cards say what happened", () => {
  const now = 1_000_000;
  const base = { id: 1, name: "K", scope: "chat", lane: null };
  assert.equal(secretOutcome({ ...base, status: "open" }, now), null);
  assert.equal(
    secretOutcome({ ...base, status: "saved", lasts: "hour", expires_at: now + 3_600_000, closed_by: "human:ann" }, now),
    "Saved by ann for this chat · 1 hour left",
  );
  assert.equal(secretOutcome({ ...base, status: "gone", gone_reason: "used" }, now), "Used once and deleted");
  assert.equal(secretOutcome({ ...base, status: "gone", gone_reason: "lane closed" }, now), "Deleted when the lane closed");
  assert.equal(secretOutcome({ ...base, status: "expired", gone_reason: "lane closed" }, now), "Closed with the lane");
  assert.equal(secretOutcome({ ...base, status: "expired" }, now), "Expired before anyone answered");
  assert.equal(secretOutcome(undefined, now), "closed");
  assert.equal(lastsLabel({ lasts: "until_deleted", expires_at: null }, now), "until deleted");
});

test("the card is honest about what it protects", () => {
  assert.match(SECRET_FORM_NOTE, /could still read it on purpose/);
  assert.match(SECRET_FORM_NOTE, /sandbox doesn't change that/);
});

test("a fill sends the value once, as the device's person, and the reply has no value", async () => {
  const calls: RequestInit[] = [];
  const f = (async (_url: string, init: RequestInit) => {
    calls.push(init);
    const params = JSON.parse(String(init.body)).params;
    return {
      ok: true, status: 200,
      json: async () => ({ id: 1, result: { request: { id: params.id, name: "K", status: "saved" } } }),
    } as Response;
  }) as unknown as typeof fetch;
  const c = remoteClient("https://h.example/", "pons_t", { fetch: f, actor: "human:phone" });
  const saved = await c.chatSecretFill("/r", { id: 3, value: VALUE, lasts: "once" });
  assert.deepEqual(JSON.parse(String(calls[0].body)), {
    id: 1, repo: "/r", method: "chat_secret_fill", params: { id: 3, value: VALUE, lasts: "once", by: "human:phone" },
  });
  assert.ok(!JSON.stringify(saved).includes(VALUE));
  await c.chatSecretDecline("/r", 4);
  assert.deepEqual(JSON.parse(String(calls[1].body)).params, { id: 4, by: "human:phone" });
  await c.chatSecretDelete("/r", 3);
  assert.equal(JSON.parse(String(calls[2].body)).method, "chat_secret_delete");
});

test("the mock keeps names and status, never the value", async () => {
  const c = createMockClient();
  const repo = (await c.repos())[0].path;
  const status = await c.chatStatus(repo);
  assert.deepEqual(await c.chatSecrets(repo), status.secret_requests);
  const open = status.secret_requests?.find((r) => r.status === "open");
  assert.ok(open, "the mock has a request to fill in");
  await assert.rejects(c.chatSecretFill(repo, { id: open.id, value: "short" }), /8 characters/);
  const saved = await c.chatSecretFill(repo, { id: open.id, value: VALUE });
  assert.equal(saved.request.status, "saved");
  const after = await c.chatStatus(repo);
  assert.ok(!JSON.stringify(after).includes(VALUE));
  const requests = await c.chatSecrets(repo);
  assert.equal(requests.find(r => r.id === open.id)?.status, "saved");
  assert.ok(!JSON.stringify(requests).includes(VALUE));
  const gone = await c.chatSecretDelete(repo, open.id);
  assert.equal(gone.request.status, "gone");
});

test("Inbox metadata uses the asking project and includes lane requests", async () => {
  const fetch = (async (_url: string, init: RequestInit) => {
    assert.deepEqual(JSON.parse(String(init.body)), {
      id: 1, repo: "/asking", method: "chat_secrets", params: { all: true },
    });
    return { ok: true, status: 200, json: async () => ({ result: [{ id: 4, lane: "fix" }] }) };
  }) as unknown as typeof globalThis.fetch;
  const client = remoteClient("https://h.example", "pons_t", { fetch });
  assert.deepEqual(await client.chatSecrets("/asking"), [{ id: 4, lane: "fix" }]);
});
