// `GET /v1/events` (Server-Sent Events) for remote clients, with reconnects.
//
// React Native's fetch can't stream a response body, so the transport is
// pluggable: `xhrTransport` (XMLHttpRequest progress events, which work in
// React Native and browsers) by default, a fake in tests. The parser and the
// reconnect policy are plain functions, unit-tested in events.test.ts.

import type { PonsEvent } from "./types";

/** Incremental SSE parser: feed chunks, get each event's `data` (joined lines). */
export class SseParser {
  private buffer = "";
  private data: string[] = [];

  /** Feed a chunk; returns the complete events' data, in order. */
  push(chunk: string): string[] {
    this.buffer += chunk;
    const out: string[] = [];
    let nl: number;
    while ((nl = this.buffer.search(/\r\n|\n|\r/)) >= 0) {
      const line = this.buffer.slice(0, nl);
      const len = this.buffer.startsWith("\r\n", nl) ? 2 : 1;
      // A lone \r at the end may be half of \r\n: wait for more.
      if (len === 1 && this.buffer[nl] === "\r" && nl === this.buffer.length - 1) break;
      this.buffer = this.buffer.slice(nl + len);
      if (line === "") {
        if (this.data.length) out.push(this.data.join("\n"));
        this.data = [];
      } else if (line.startsWith(":")) {
        // comment (keep-alive)
      } else {
        const colon = line.indexOf(":");
        const field = colon < 0 ? line : line.slice(0, colon);
        let value = colon < 0 ? "" : line.slice(colon + 1);
        if (value.startsWith(" ")) value = value.slice(1);
        if (field === "data") this.data.push(value);
      }
    }
    return out;
  }

  reset() {
    this.buffer = "";
    this.data = [];
  }
}

/** Backoff before reconnect attempt `n` (0-based): 1 s, 2 s, 4 s ... 30 s, ±20% jitter. */
export function reconnectDelay(attempt: number, random: () => number = Math.random): number {
  const base = Math.min(30_000, 1000 * 2 ** Math.min(attempt, 10));
  return Math.round(base * (0.8 + 0.4 * random()));
}

export interface StreamHandlers {
  /** Response headers arrived with this status. */
  onOpen(status: number): void;
  onChunk(text: string): void;
  /** The stream ended (`error` set when it failed). */
  onClose(error?: string): void;
}

/** Opens one HTTP stream; returns a function that aborts it. */
export type Transport = (url: string, headers: Record<string, string>, handlers: StreamHandlers) => () => void;

export type EventsState =
  | { state: "connecting"; attempt: number }
  | { state: "open" }
  | { state: "retrying"; attempt: number; inMs: number; error: string }
  /** 401/403: the token was revoked or lacks scope. No more retries. */
  | { state: "unauthorized"; status: number }
  | { state: "closed" };

export interface EventsOptions {
  headers?: Record<string, string>;
  transport?: Transport;
  onEvent(event: PonsEvent): void;
  onState?(state: EventsState): void;
  /** Timers (tests). */
  setTimeout?: (fn: () => void, ms: number) => unknown;
  clearTimeout?: (handle: unknown) => void;
  random?: () => number;
  /** No data (not even the 15 s keep-alive) for this long means a dead connection. Default 45 s. */
  idleMs?: number;
}

/**
 * Follow `/v1/events` until `close()` is called: reconnect with backoff
 * after errors and dead connections, stop for good on 401/403.
 */
export function connectEvents(baseUrl: string, token: string, options: EventsOptions): { close(): void } {
  const url = `${baseUrl.replace(/\/+$/, "")}/v1/events`;
  const headers = { ...options.headers, Authorization: `Bearer ${token}`, Accept: "text/event-stream" };
  const transport = options.transport ?? xhrTransport;
  const setT = options.setTimeout ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearT = options.clearTimeout ?? ((h: unknown) => clearTimeout(h as ReturnType<typeof setTimeout>));
  const idleMs = options.idleMs ?? 45_000;
  const parser = new SseParser();
  let attempt = 0;
  let stopped = false;
  let abort: (() => void) | null = null;
  let retryTimer: unknown = null;
  let idleTimer: unknown = null;
  let generation = 0;

  const state = (s: EventsState) => options.onState?.(s);

  const armIdle = (gen: number) => {
    if (idleTimer !== null) clearT(idleTimer);
    idleTimer = setT(() => {
      if (gen === generation) fail(gen, "no data from the host");
    }, idleMs);
  };

  const fail = (gen: number, error: string) => {
    if (stopped || gen !== generation) return;
    generation++;
    abort?.();
    abort = null;
    if (idleTimer !== null) clearT(idleTimer);
    idleTimer = null;
    const inMs = reconnectDelay(attempt, options.random);
    state({ state: "retrying", attempt, inMs, error });
    attempt++;
    retryTimer = setT(open, inMs);
  };

  function open() {
    if (stopped) return;
    retryTimer = null;
    const gen = ++generation;
    parser.reset();
    state({ state: "connecting", attempt });
    abort = transport(url, headers, {
      onOpen(status) {
        if (gen !== generation) return;
        if (status === 401 || status === 403) {
          stopped = true;
          abort?.();
          state({ state: "unauthorized", status });
          return;
        }
        if (status < 200 || status >= 300) {
          fail(gen, `HTTP ${status}`);
          return;
        }
        attempt = 0;
        state({ state: "open" });
        armIdle(gen);
      },
      onChunk(text) {
        if (gen !== generation || stopped) return;
        armIdle(gen);
        for (const data of parser.push(text)) {
          try {
            options.onEvent(JSON.parse(data) as PonsEvent);
          } catch {
            // Not JSON: ignore (a newer host's event we can't read).
          }
        }
      },
      onClose(error) {
        fail(gen, error ?? "the host closed the stream");
      },
    });
    armIdle(gen);
  }

  open();
  return {
    close() {
      stopped = true;
      generation++;
      abort?.();
      if (retryTimer !== null) clearT(retryTimer);
      if (idleTimer !== null) clearT(idleTimer);
      state({ state: "closed" });
    },
  };
}

/** The default transport: XMLHttpRequest, reading `responseText` as it grows. */
export const xhrTransport: Transport = (url, headers, handlers) => {
  const xhr = new XMLHttpRequest();
  let seen = 0;
  let opened = false;
  let done = false;
  const flush = () => {
    const text = xhr.responseText ?? "";
    if (text.length > seen) {
      handlers.onChunk(text.slice(seen));
      seen = text.length;
    }
  };
  xhr.open("GET", url);
  for (const [k, v] of Object.entries(headers)) xhr.setRequestHeader(k, v);
  xhr.onreadystatechange = () => {
    if (xhr.readyState >= 2 && !opened) {
      opened = true;
      handlers.onOpen(xhr.status);
    }
    if (xhr.readyState >= 3) flush();
    if (xhr.readyState === 4 && !done) {
      done = true;
      handlers.onClose(xhr.status === 0 ? "connection failed" : undefined);
    }
  };
  xhr.onprogress = flush;
  xhr.onerror = () => {
    if (!done) {
      done = true;
      handlers.onClose("connection failed");
    }
  };
  xhr.send();
  return () => {
    done = true;
    xhr.abort();
  };
};
