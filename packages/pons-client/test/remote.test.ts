import assert from "node:assert/strict";
import { test } from "node:test";
import { createMockClient } from "../src/mock";
import { remoteClient, RemoteError } from "../src/remote";
import { GENERAL_CHAT, type Review } from "../src/types";

function fakeFetch(reply: (url: string, init: RequestInit) => { status: number; body: unknown }) {
  const calls: { url: string; init: RequestInit }[] = [];
  const f = (async (url: string, init: RequestInit) => {
    calls.push({ url, init });
    const r = reply(url, init);
    return { ok: r.status < 300, status: r.status, json: async () => r.body } as Response;
  }) as unknown as typeof fetch;
  return { f, calls };
}

test("chat requests go to /v1/rpc with the envelope; ops to /v1/op", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { id: 1, result: { id: 7, queued: false, status: {} } } }));
  const c = remoteClient("https://h.example/", "pons_t", { fetch: f, actor: "human:phone", headers: { "CF-Access-Client-Id": "i" } });
  await c.chatSend("/r", "hello");
  assert.equal(calls[0].url, "https://h.example/v1/rpc");
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { id: 1, repo: "/r", method: "chat_send", params: { text: "hello", from: "human:phone" } });
  const headers = calls[0].init.headers as Record<string, string>;
  assert.equal(headers.Authorization, "Bearer pons_t");
  assert.equal(headers["CF-Access-Client-Id"], "i");

  await c.pushRegister("ExponentPushToken[x]", "ios");
  assert.equal(calls[1].url, "https://h.example/v1/op/push_register");
  assert.deepEqual(JSON.parse(String(calls[1].init.body)), { expo_token: "ExponentPushToken[x]", platform: "ios" });

  await c.chatAnswer("/r", { id: 4, created_at: 400 }, true);
  assert.deepEqual(JSON.parse(String(calls[2].init.body)).params, { id: 4, asked_at: 400, allow: true });

  await c.devices();
  assert.equal(calls[3].url, "https://h.example/v1/op/devices");
  await c.chatMode("/r", "auto");
  assert.equal(calls[4].url, "https://h.example/v1/rpc");
  assert.deepEqual(JSON.parse(String(calls[4].init.body)), { id: 3, repo: "/r", method: "chat_mode", params: { mode: "auto" } });

  await c.chatSend("/r", "look at [Image #1]", [{ name: "photo.jpg", mime: "image/jpeg", data: "UE5H" }]);
  assert.deepEqual(JSON.parse(String(calls.at(-1)!.init.body)).params, {
    text: "look at [Image #1]", from: "human:phone", attachments: [{ name: "photo.jpg", mime: "image/jpeg", data: "UE5H" }],
  });
  // Questions (#157): answers ride on chat_answer; null dismisses.
  await c.chatReply("/r", { id: 5, created_at: 500 }, { "Which database?": "Postgres" });
  assert.deepEqual(JSON.parse(String(calls.at(-1)!.init.body)), {
    id: JSON.parse(String(calls.at(-1)!.init.body)).id,
    method: "chat_answer",
    repo: "/r",
    params: { id: 5, asked_at: 500, allow: true, answers: { "Which database?": "Postgres" } },
  });
  await c.chatReply("/r", { id: 6, created_at: 600 }, null);
  assert.deepEqual(JSON.parse(String(calls.at(-1)!.init.body)).params, { id: 6, asked_at: 600, allow: false });
  // The GitHub App's status is a read-only op (#135).
  await c.githubAppStatus();
  assert.equal(calls.at(-1)!.url, "https://h.example/v1/op/github_app_status");
});

test("chatOpen falls back to chat_log on a host without chat_open", async () => {
  const { f, calls } = fakeFetch((_url, init) => {
    const method = JSON.parse(String(init.body)).method;
    return method === "chat_open"
      ? { status: 400, body: { error: "bad request: unknown variant `chat_open`" } }
      : { status: 200, body: { id: 1, result: { entries: [], status: { repo: "/r" } } } };
  });
  const c = remoteClient("https://h.example", "t", { fetch: f });
  const opened = await c.chatOpen("/r", { limit: 50 });
  assert.equal(opened.created, false);
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { id: 1, repo: "/r", method: "chat_open", params: { limit: 50 } });
  assert.equal(JSON.parse(String(calls[1].init.body)).method, "chat_log");
});

test("queued exits (#129) are requests: exit_queue, exit_cancel, exit_status", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { id: 1, result: null } }));
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  await c.exitQueue("/r");
  await c.exitCancel("/r");
  await c.exitStatus("/r");
  assert.deepEqual(
    calls.map((call) => [call.url, JSON.parse(String(call.init.body))]),
    [
      ["https://h.example/v1/rpc", { id: 1, repo: "/r", method: "exit_queue", params: {} }],
      ["https://h.example/v1/rpc", { id: 2, repo: "/r", method: "exit_cancel" }],
      ["https://h.example/v1/rpc", { id: 3, repo: "/r", method: "exit_status" }],
    ],
  );
});

test("! commands are chat requests with an optional lane", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { id: 1, result: { id: 9, command: "ls", running: true } } }));
  const c = remoteClient("https://h.example", "pons_t", { fetch: f, actor: "human:phone" });
  await c.chatRun("/r", "npm test");
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { id: 1, repo: "/r", method: "chat_run", params: { command: "npm test", by: "human:phone" } });
  await c.chatRunStop("/r", 9, "fix-auth");
  assert.deepEqual(JSON.parse(String(calls[1].init.body)).params, { id: 9, lane: "fix-auth" });
  await c.chatRunOutput("/r", 9);
  assert.equal(JSON.parse(String(calls[2].init.body)).method, "chat_run_output");
  await c.chatTaskStop("/r", "bgtask1");
  assert.deepEqual(JSON.parse(String(calls[3].init.body)), { id: 4, repo: "/r", method: "chat_task_stop", params: { id: "bgtask1", by: "human:phone" } });
});

test("whoami reads the plain reply; errors carry the status", async () => {
  const { f } = fakeFetch((url) =>
    url.endsWith("/v1/whoami")
      ? { status: 200, body: { id: "a", name: "phone", scope: "admin", role: "owner", effective: "owner" } }
      : { status: 403, body: { error: "needs owner" } },
  );
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  assert.equal((await c.whoami()).name, "phone");
  await assert.rejects(c.approve("/r", "x"), (e: unknown) => e instanceof RemoteError && e.status === 403 && e.message === "needs owner");
});

test("an unreachable host is a RemoteError with status 0", async () => {
  const f = (async () => {
    throw new TypeError("Network request failed");
  }) as unknown as typeof fetch;
  await assert.rejects(remoteClient("https://h.example", "t", { fetch: f }).repos(), (e: unknown) => e instanceof RemoteError && e.status === 0);
});

test("phone approvals carry the displayed version and keep older requests compatible", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { result: {} } }));
  const c = remoteClient("https://h.example", "t", { fetch: f, actor: "human:phone" });
  await c.approve("/r", "x", { tree_id: "shown", base_commit_id: "base" } as Review);
  assert.deepEqual(JSON.parse(String(calls[0].init.body)).params, {
    lane: "x", actor: "human:phone", version: { tree_id: "shown", parent_id: "base" },
  });
  await c.approve("/r", "x");
  assert.deepEqual(JSON.parse(String(calls[1].init.body)).params, { lane: "x", actor: "human:phone" });
});

test("paired devices are ops; removing one names it", async () => {
  const { f, calls } = fakeFetch((url) => ({
    status: 200,
    body: url.endsWith("/paired_devices")
      ? { result: { devices: [{ id: "a1", name: "phone", kind: "phone", scope: "admin", created_at: 1, last_seen_at: null, last_seen_addr: null, pushes: 1, push_platforms: ["ios"], this_device: true }], can_manage: true } }
      : { result: { id: "a1", name: "phone", kind: "phone", pushes_removed: 1 } },
  }));
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  const list = await c.pairedDevices();
  assert.equal(list.can_manage, true);
  assert.equal(list.devices[0].kind, "phone");
  await c.pairedDeviceRename("a1", "my-phone");
  assert.equal(calls[1].url, "https://h.example/v1/op/paired_device_rename");
  assert.deepEqual(JSON.parse(String(calls[1].init.body)), { id: "a1", name: "my-phone" });
  await c.pairedDeviceScope("a1", "write");
  assert.deepEqual(JSON.parse(String(calls[2].init.body)), { id: "a1", scope: "write" });
  assert.equal((await c.pairedDeviceRemove("a1")).pushes_removed, 1);
  assert.equal(calls[3].url, "https://h.example/v1/op/paired_device_remove");
});

test("repo chat selection sends provider, model and effort explicitly", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { result: {} } }));
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  await c.chatAgentOptions("/r");
  assert.equal(calls[0].url, "https://h.example/v1/op/agent_options");
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { repo: "/r" });
  await c.chatSend("/r", "work", [], { subscription: "codex", model: "gpt-6-sol", effort: "" });
  assert.deepEqual(JSON.parse(String(calls[1].init.body)).params, { text: "work", from: "human:remote", subscription: "codex", model: "gpt-6-sol", effort: "" });
});

test("General loads host models but sends the choice to the General chat", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { result: {} } }));
  const c = remoteClient("https://h.example", "pons_t", { fetch: f });
  await c.chatAgentOptions(GENERAL_CHAT);
  assert.equal(calls[0].url, "https://h.example/v1/op/agent_options");
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), {});
  await c.chatSend(GENERAL_CHAT, "hello", [], { subscription: "codex", model: "gpt-6-sol" });
  const sent = JSON.parse(String(calls[1].init.body));
  assert.equal(sent.repo, GENERAL_CHAT);
  assert.equal(sent.params.subscription, "codex");
  assert.equal(sent.params.model, "gpt-6-sol");
});

test("owner thread RPCs retain conversation identity across repo connection and lost replies", async () => {
  const { f, calls } = fakeFetch((_url, init) => {
    const { params: { operation } } = JSON.parse(String(init.body));
    const result = operation.op === "open" ? { thread: { thread_id: operation.thread_id }, log: { entries: [] } } : {};
    return { status: 200, body: { result } };
  });
  const api = remoteClient("https://paired.example", "test", { fetch: f }).threads!;
  await api.list();
  await api.create("create-1");
  await api.open("a");
  await api.connect("a", "/repo");
  await api.send("a", "send-1", "hello");
  await api.send("a", "send-1", "hello");
  await api.open("b", 9);
  await api.rename("a", "Chat: exact title ");
  await api.stop("b");
  await api.archive("b");
  await api.restore("b");
  const operations = calls.map(({ url, init }) => {
    assert.equal(url, "https://paired.example/v1/rpc");
    const rpc = JSON.parse(String(init.body));
    assert.equal(rpc.repo, "");
    assert.equal(rpc.method, "chat_threads");
    return rpc.params.operation;
  });
  assert.deepEqual(operations, [
    { op: "list" },
    { op: "create", request_id: "create-1" },
    { op: "open", thread_id: "a" },
    { op: "connect", thread_id: "a", repo: "/repo" },
    { op: "send", thread_id: "a", request_id: "send-1", message: "hello" },
    { op: "send", thread_id: "a", request_id: "send-1", message: "hello" },
    { op: "open", thread_id: "b", since: 9 },
    { op: "rename", thread_id: "a", title: "Chat: exact title " },
    { op: "stop", thread_id: "b" },
    { op: "archive", thread_id: "b" },
    { op: "restore", thread_id: "b" },
  ]);
});

test("a mismatched thread reply never reaches the chat", async () => {
  const { f } = fakeFetch(() => ({ status: 200, body: { result: { thread: { thread_id: "b" } } } }));
  const api = remoteClient("https://paired.example", "test", { fetch: f }).threads!;
  await assert.rejects(api.open("a"), /different conversation/);
});

test("Discord origin is host metadata, never a title prefix or a send instruction", async () => {
  const discord = { thread_id: "d", title: "Release notes", origin: "discord" };
  const app = { thread_id: "a", title: "Discord" };
  const { f, calls } = fakeFetch((_url, init) => {
    const { params: { operation } } = JSON.parse(String(init.body));
    const result = operation.op === "list" ? [discord, app]
      : operation.op === "open" ? { thread: operation.thread_id === "d" ? discord : app, log: { entries: [] } }
      : { message_id: 7 };
    return { status: 200, body: { result } };
  });
  const api = remoteClient("https://paired.example", "test", { fetch: f }).threads!;
  const threads = await api.list();
  assert.equal(threads[0].title, "Release notes");
  assert.equal(threads[0].origin, "discord");
  assert.equal((await api.open("d")).thread.origin, "discord");
  assert.equal((await api.open("a")).thread.origin, undefined);
  await api.send("d", "request", "A note in the app");
  assert.deepEqual(JSON.parse(String(calls.at(-1)!.init.body)).params.operation,
    { op: "send", thread_id: "d", request_id: "request", message: "A note in the app" });
});

test("a phone never submits approval input or an incomplete request identity", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { result: {} } }));
  const client = remoteClient("https://fixture.example", "pons_t", { fetch: f });
  const bad = { id: 1, created_at: NaN };
  await assert.rejects(client.chatAnswer("/project", bad, true), /Refresh/);
  await assert.rejects(client.chatReply("/project", bad, null), /Refresh/);
  assert.equal(calls.length, 0);
  const request = { id: 1, created_at: 100, input: { private: "marker" } };
  await client.chatAnswer(GENERAL_CHAT, request, true, true);
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), {
    id: 1, repo: GENERAL_CHAT, method: "chat_answer",
    params: { id: 1, asked_at: 100, allow: true, always: true },
  });
});

test("old permissions and dismissed questions cannot settle replacement cards", async () => {
  const client = createMockClient();
  const repo = (await client.repos())[0].path;
  const pending = await client.chatApprovals(repo);
  const tool = pending.find(a => a.category === "tool")!;
  const question = pending.find(a => a.category === "question")!;
  await assert.rejects(client.chatAnswer(repo, { ...tool, created_at: tool.created_at - 1 }, true), /changed/);
  await assert.rejects(client.chatReply(repo, { ...question, created_at: question.created_at - 1 }, null), /changed/);
  assert.deepEqual(await client.chatApprovals(repo), pending);
  await client.chatAnswer(repo, tool, false);
  await client.chatReply(repo, question, null);
  await assert.rejects(client.chatAnswer(repo, tool, true), /already/);
  assert.deepEqual(await client.chatApprovals(repo), []);
});

test("thread answers stay with the issuing session and require a fresh tool review", async () => {
  const thread_id = "one";
  const card = { id: 7, created_at: 42, receipt: "a".repeat(64), category: "tool", can_allow: true };
  let current = card;
  const { f, calls } = fakeFetch((_, init) => {
    const { repo, params: { operation } } = JSON.parse(String(init.body));
    assert.equal(repo, "");
    assert.equal(operation.thread_id, thread_id);
    const result = operation.op === "waiting" ? { thread_id, approvals: [current] }
      : operation.op === "open" ? { thread: { thread_id }, log: { status: { approvals: [
        { ...card, status: "pending", input: { action: "test" } },
      ] } } }
      : { thread_id, id: 7, status: "allowed" };
    return { status: 200, body: { result } };
  });
  const session = () => remoteClient("https://host", "test", { fetch: f, actor: "human:phone" }).threads!;
  const api = session();
  const [shown] = (await api.waiting(thread_id)).approvals;
  await assert.rejects(session().answer(shown!, false), /originating/);
  await assert.rejects(api.answer(shown!, true), /Review/);
  assert.equal(calls.length, 1);
  current = { ...card, receipt: "b".repeat(64) };
  await assert.rejects(api.review(shown!), /changed/);
  const [fresh] = (await api.waiting(thread_id)).approvals;
  assert.deepEqual(await api.review(fresh!), { action: "test" });
  await api.answer(fresh!, true);
  assert.deepEqual(JSON.parse(String(calls.at(-1)!.init.body)).params.operation, {
    op: "answer", thread_id, id: 7, receipt: current.receipt, allow: true,
  });
  await assert.rejects(api.answer(fresh!, true), /originating/);
});

test("thread requests fail closed for wrong destinations and held questions", async () => {
  const { f, calls } = fakeFetch(() => ({ status: 200, body: { result: {
    thread_id: "one", approvals: [{ id: 5, category: "question", can_allow: false, receipt: "b".repeat(64) }],
  } } }));
  const api = remoteClient("https://host", "test", { fetch: f, actor: "human:phone" }).threads!;
  await assert.rejects(api.waiting("two"), /different conversation/);
  const [card] = (await api.waiting("one")).approvals;
  await assert.rejects(api.answer(card!, true, { answer: "yes" }), /Review/);
  assert.equal(calls.length, 2);
  await assert.rejects(api.answer(card!, false), /Unexpected reply/);
});

test("project workers require one active route and a one-use row from this paired host", async () => {
  const route = { thread_id: "a", legacy_route: "/r", repo: "/r", archived: false };
  const row = { lane: "test", worker_id: "a".repeat(64), running: true, exit_code: null };
  let catalog: unknown[] = [{ ...route, legacy_route: null }];
  let view = { thread_id: "a", workers: [row, { ...row, running: false, worker_id: "b".repeat(64) }] };
  let reply = { thread_id: "a", worker_id: row.worker_id, running: false };
  const { f, calls } = fakeFetch((_, init) => {
    const envelope = JSON.parse(String(init.body));
    assert.equal(envelope.repo, "");
    assert.equal(envelope.method, "chat_threads");
    const op = envelope.params.operation;
    if (op.op === "stop_worker") assert.deepEqual(op, { op: "stop_worker", thread_id: "a", worker_id: row.worker_id });
    return { status: 200, body: { result: op.op === "list" ? catalog : op.op === "snapshot" ? view : reply } };
  });
  const a = remoteClient("https://a.example", "pons_a", { fetch: f }).threads!;
  const b = remoteClient("https://b.example", "pons_b", { fetch: f }).threads!;
  assert.deepEqual(await a.projectWorkers(GENERAL_CHAT), []);
  assert.deepEqual(await a.projectWorkers("/r"), []);
  catalog = [route, route];
  assert.deepEqual(await a.projectWorkers("/r"), []);
  assert.equal(calls.length, 2);
  catalog = [route];
  const [worker, ended] = await a.projectWorkers("/r");
  assert.ok(Object.isFrozen(worker));
  await assert.rejects(b.stopWorker(worker));
  await assert.rejects(a.stopWorker({ ...worker }));
  await assert.rejects(a.stopWorker(ended));
  assert.equal(calls.length, 4);
  await a.stopWorker(worker);
  await assert.rejects(a.stopWorker(worker));
  assert.equal(calls.length, 5);
  reply = { ...reply, thread_id: "other" };
  const [again] = await a.projectWorkers("/r");
  await assert.rejects(a.stopWorker(again), /unconfirmed/);
  await assert.rejects(a.stopWorker(again), /Refresh/);
  view = { ...view, thread_id: "other" };
  await assert.rejects(a.projectWorkers("/r"), /snapshot/);
  view = { thread_id: "a", workers: [{ ...row, worker_id: "test" }] };
  await assert.rejects(a.projectWorkers("/r"), /status/);
});

test("phone checkpoints only expose display evidence for the requested conversation", async () => {
  const current = {
    observed_ms: 42, held: true, source_revision: null,
    decisions: [{ id: 7, state: "answered", selected_option: 2, recommended_option: 1, answer: "PRIVATE" }],
  };
  let result = { thread_id: "one", current, blockers: ["owner_hold", "PRIVATE"], release_cursor: "c".repeat(64) };
  const { f, calls } = fakeFetch((_, init) => {
    const envelope = JSON.parse(String(init.body));
    assert.equal(envelope.repo, "");
    assert.equal(envelope.method, "chat_threads");
    assert.deepEqual(envelope.params.operation, { op: "checkpoint", thread_id: "one" });
    return { status: 200, body: { result } };
  });
  const api = remoteClient("https://host", "test", { fetch: f }).threads!;
  assert.deepEqual(await api.checkpoint("one"), {
    held: true, at: 42, lines: ["Decision 7 · Selected option 2 · Suggested option 1", "Unrecognized blocker"],
  });
  result = { ...result, thread_id: "other" };
  await assert.rejects(api.checkpoint("one"), /verify/);
  assert.equal(calls.length, 2);
});

test("independent worker controls never look up a project or transfer between hosts", async () => {
  const worker_id = "a".repeat(64);
  const { f, calls } = fakeFetch((_, init) => {
    const op = JSON.parse(String(init.body)).params.operation;
    assert.ok(["snapshot", "stop_worker"].includes(op.op));
    assert.equal(op.thread_id, "origin");
    const result = op.op === "snapshot"
      ? { thread_id: "origin", workers: [{ worker_id, lane: "parser", running: true, exit_code: null }] }
      : { thread_id: "origin", worker_id, running: false };
    return { status: 200, body: { result } };
  });
  const a = remoteClient("https://a.example", "pons_a", { fetch: f }).threads!;
  const b = remoteClient("https://b.example", "pons_b", { fetch: f }).threads!;
  const [row] = await a.workers("origin");
  assert.equal(row.thread_id, "origin");
  await assert.rejects(b.stopWorker(row));
  await assert.rejects(a.stopWorker({ ...row, thread_id: "other" }));
  await a.stopWorker(row);
  await assert.rejects(a.stopWorker(row));
  assert.equal(calls.length, 2);
});
