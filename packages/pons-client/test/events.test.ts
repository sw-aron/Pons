import assert from "node:assert/strict";
import { test } from "node:test";
import { connectEvents, reconnectDelay, SseParser, type EventsState, type StreamHandlers } from "../src/events";
import type { PonsEvent } from "../src/types";

test("the SSE parser handles chunks split anywhere, comments and CRLF", () => {
  const p = new SseParser();
  assert.deepEqual(p.push(": keep-alive\n\nda"), []);
  assert.deepEqual(p.push('ta: {"a":1}\n'), []);
  assert.deepEqual(p.push("\n"), ['{"a":1}']);
  assert.deepEqual(p.push('data: {"b":2}\r\n\r\ndata: x\ndata: y\n\n'), ['{"b":2}', "x\ny"]);
  // A lone \r at the end waits for a possible \n.
  assert.deepEqual(p.push("data: z\r"), []);
  assert.deepEqual(p.push("\n\r\n"), ["z"]);
  assert.deepEqual(p.push("event: ping\nid: 3\n\n"), []);
});

test("reconnect delays back off to 30 s with jitter", () => {
  const mid = () => 0.5;
  assert.deepEqual([0, 1, 2, 3, 4, 5, 6, 20].map((n) => reconnectDelay(n, mid)), [1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
  assert.equal(reconnectDelay(0, () => 0), 800);
  assert.equal(reconnectDelay(0, () => 1), 1200);
});

/** A fake transport and clock. */
function harness() {
  const streams: { url: string; headers: Record<string, string>; h: StreamHandlers; aborted: boolean }[] = [];
  const timers: { fn: () => void; ms: number; id: number; cleared: boolean }[] = [];
  let nextId = 0;
  const events: PonsEvent[] = [];
  const states: EventsState[] = [];
  const conn = connectEvents("https://h.example/", "pons_tok", {
    headers: { "CF-Access-Client-Id": "id" },
    transport: (url, headers, h) => {
      const s = { url, headers, h, aborted: false };
      streams.push(s);
      return () => {
        s.aborted = true;
      };
    },
    onEvent: (e) => events.push(e),
    onState: (s) => states.push(s),
    setTimeout: (fn, ms) => {
      const t = { fn, ms, id: nextId++, cleared: false };
      timers.push(t);
      return t.id;
    },
    clearTimeout: (id) => {
      const t = timers.find((x) => x.id === id);
      if (t) t.cleared = true;
    },
    random: () => 0.5,
    idleMs: 45_000,
  });
  /** Run the pending timer with this delay. */
  const fire = (ms: number) => {
    const t = timers.find((x) => !x.cleared && x.ms === ms);
    assert.ok(t, `no pending ${ms} ms timer`);
    t.cleared = true;
    t.fn();
  };
  return { streams, timers, events, states, conn, fire };
}

test("follows events and reconnects with backoff after drops", () => {
  const { streams, events, states, fire, conn } = harness();
  assert.equal(streams.length, 1);
  assert.equal(streams[0].url, "https://h.example/v1/events");
  assert.equal(streams[0].headers.Authorization, "Bearer pons_tok");
  assert.equal(streams[0].headers["CF-Access-Client-Id"], "id");

  streams[0].h.onOpen(200);
  streams[0].h.onChunk('data: {"type":"notification","kind":"landed","repo":"/r","repo_name":"r","lane":"x","title":"t","body":"b","ts":1}\n\n');
  streams[0].h.onChunk("data: not json\n\n");
  assert.equal(events.length, 1);
  assert.equal(events[0].type, "notification");

  // Dropped: retry in 1 s, then 2 s while it keeps failing.
  streams[0].h.onClose("connection failed");
  assert.deepEqual(states.at(-1), { state: "retrying", attempt: 0, inMs: 1000, error: "connection failed" });
  fire(1000);
  assert.equal(streams.length, 2);
  streams[1].h.onOpen(502);
  assert.deepEqual(states.at(-1), { state: "retrying", attempt: 1, inMs: 2000, error: "HTTP 502" });
  assert.ok(streams[1].aborted);
  fire(2000);
  // A good connection resets the backoff.
  streams[2].h.onOpen(200);
  assert.deepEqual(states.at(-1), { state: "open" });
  streams[2].h.onClose();
  assert.deepEqual(states.at(-1), { state: "retrying", attempt: 0, inMs: 1000, error: "the host closed the stream" });
  // Late callbacks from an old stream are ignored.
  streams[1].h.onChunk('data: {"type":"request"}\n\n');
  assert.equal(events.length, 1);

  conn.close();
  assert.deepEqual(states.at(-1), { state: "closed" });
});

test("a silent connection is treated as dead", () => {
  const { streams, states, fire } = harness();
  streams[0].h.onOpen(200);
  streams[0].h.onChunk(": keep-alive\n\n");
  fire(45_000);
  assert.ok(streams[0].aborted);
  assert.equal(states.at(-1)?.state, "retrying");
});

test("a revoked token stops retrying", () => {
  const { streams, states, timers } = harness();
  streams[0].h.onOpen(401);
  assert.deepEqual(states.at(-1), { state: "unauthorized", status: 401 });
  streams[0].h.onClose();
  assert.equal(streams.length, 1);
  assert.ok(timers.every((t) => t.cleared || t.ms !== 1000));
});
