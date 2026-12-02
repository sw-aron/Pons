// The repo's main chat (M8, #66): a Claude Code conversation that works only
// through Pons. History loads with `chat_log {limit}`, then follows with
// `chat_log {since, wait_ms}` long-polls; sending, Stop and Reset are
// `chat_send`, `chat_stop` and `chat_reset` (also MCP tools).

import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, duration, errorText, tokens, type ChatEntry, type ChatStatus } from "../api";
import type { Go } from "../App";
import { Markdown } from "../markdown";
import { confirmDialog, ErrorBox, ExternalLink, Spinner } from "../ui";
import { describeTool, toolName, type ActionLink } from "./chatActions";

const HISTORY = 200;
const WAIT_MS = 25000;
const COST_NOTE = "An estimate at API prices. With a Claude subscription you aren't billed per turn.";

type ResultEntry = Extract<ChatEntry, { kind: "tool_result" }>;

export function ChatTab({ repo, go }: { repo: string; go: Go }) {
  const [entries, setEntries] = useState<ChatEntry[]>([]);
  const [status, setStatus] = useState<ChatStatus | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [connError, setConnError] = useState<string | null>(null);
  const [generation, setGeneration] = useState(0);
  const lastSeq = useRef(0);

  // Load history, then follow it.
  useEffect(() => {
    let cancelled = false;
    lastSeq.current = 0;
    setLoaded(false);
    const add = (incoming: ChatEntry[]) => {
      if (!incoming.length) return;
      lastSeq.current = Math.max(lastSeq.current, ...incoming.map((e) => e.seq));
      // A reset (here or anywhere else) archives the transcript; what came
      // before its notice belongs to the old session.
      const reset = incoming.filter((e) => e.kind === "notice" && /^(started (a new )?session|session \d+ ended)/i.test(e.text)).pop();
      setEntries((prev) => {
        if (reset) prev = prev.filter((e) => e.seq >= reset.seq);
        const seen = new Set(prev.map((e) => e.seq));
        const fresh = incoming.filter((e) => !seen.has(e.seq));
        return fresh.length ? [...prev, ...fresh].sort((a, b) => a.seq - b.seq) : prev;
      });
    };
    void (async () => {
      while (!cancelled) {
        try {
          const first = await api.chatLog(repo, { limit: HISTORY });
          if (cancelled) return;
          setEntries([]);
          add(first.entries);
          lastSeq.current = Math.max(lastSeq.current, first.status.last_seq);
          setStatus(first.status);
          setLoaded(true);
          setConnError(null);
          break;
        } catch (err) {
          if (cancelled) return;
          setConnError(errorText(err));
          setLoaded(true);
          await sleep(3000);
        }
      }
      while (!cancelled) {
        try {
          const next = await api.chatLog(repo, { since: lastSeq.current, waitMs: WAIT_MS });
          if (cancelled) return;
          add(next.entries);
          setStatus(next.status);
          setConnError(null);
        } catch (err) {
          if (cancelled) return;
          setConnError(errorText(err));
          await sleep(3000);
        }
      }
    })();
    return () => { cancelled = true; };
  }, [repo, generation]);

  const send = async (text: string) => {
    setError(null);
    try {
      const sent = await api.chatSend(repo, text);
      setStatus(sent.status);
      return true;
    } catch (err) {
      setError(errorText(err));
      return false;
    }
  };
  const stop = async (clearQueue: boolean) => {
    if (clearQueue && !(await confirmDialog(
      `Stop the running turn and drop ${status?.queued === 1 ? "the queued message" : `${status?.queued ?? 0} queued messages`}?`,
      "Stop and drop",
    ))) return;
    setError(null);
    try { setStatus(await api.chatStop(repo, clearQueue)); } catch (err) { setError(errorText(err)); }
  };
  const reset = async () => {
    if (!(await confirmDialog(
      "Start a new chat session? The chat forgets this conversation (the transcript is archived, not deleted). Queued messages go to the new session.",
      "Start new session",
    ))) return;
    setError(null);
    try {
      setStatus(await api.chatReset(repo));
      setEntries([]);
      setGeneration((g) => g + 1);
    } catch (err) { setError(errorText(err)); }
  };

  return (
    <div className="chat">
      <ChatHeader status={status} onReset={() => void reset()} />
      <Transcript repo={repo} go={go} entries={entries} status={status} loaded={loaded} />
      <div className="chat-bottom">
        <div className="chat-column">
          <ErrorBox error={error ?? (connError ? `Can't reach the chat: ${connError}` : null)} />
          <Composer repo={repo} status={status} onSend={send} onStop={(clear) => void stop(clear)} />
        </div>
      </div>
    </div>
  );
}

function sleep(ms: number) {
  return new Promise((r) => setTimeout(r, ms));
}

function ChatHeader({ status, onReset }: { status: ChatStatus | null; onReset: () => void }) {
  const parts: string[] = [];
  if (status?.model) parts.push(status.model);
  if (status?.turns) parts.push(`${status.turns} turn${status.turns === 1 ? "" : "s"}`);
  if (status?.context_tokens && status.context_limit)
    parts.push(`${tokens(status.context_tokens)} / ${tokens(status.context_limit)} context`);
  else if (status?.total_tokens) parts.push(`${tokens(status.total_tokens)} tokens`);
  return (
    <div className="chat-header">
      <div className="chat-column row">
        <span className="grow faint small-text ellipsis" title={status?.session_id ? `Session ${status.session_id}` : undefined}>
          Main chat{parts.length ? ` · ${parts.join(" · ")}` : ""}
          {status && status.cost_usd > 0 && <span title={COST_NOTE}> · ${status.cost_usd.toFixed(2)} est.</span>}
        </span>
        <button className="btn ghost small" disabled={!status || status.running}
          title={status?.running ? "Wait for the turn to finish, or stop it, first" : "Start a new session; this one is archived"}
          onClick={onReset}>
          New session
        </button>
      </div>
    </div>
  );
}

// ---------- transcript ----------

function Transcript(props: { repo: string; go: Go; entries: ChatEntry[]; status: ChatStatus | null; loaded: boolean }) {
  const { repo, go, entries, status, loaded } = props;
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);

  const results = useMemo(() => {
    const map = new Map<string, ResultEntry>();
    for (const e of entries) if (e.kind === "tool_result") map.set(e.id, e);
    return map;
  }, [entries]);
  const calls = useMemo(() => new Set(entries.flatMap((e) => (e.kind === "tool_call" ? [e.id] : []))), [entries]);
  const spoke = useMemo(() => new Set(entries.flatMap((e) => (e.kind === "assistant" && e.turn !== undefined ? [e.turn] : []))), [entries]);
  const answeredBy = useMemo(() => {
    const map = new Map<number, number>();
    for (const e of entries) if (e.kind === "turn_start") for (const m of e.messages ?? []) map.set(m, e.seq);
    return map;
  }, [entries]);
  const queued = useMemo(() => new Set((status?.queue ?? []).map((q) => q.id)), [status]);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [entries, status?.running]);

  const onScroll = () => {
    const el = scroller.current;
    if (el) stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  };

  const running = !!status?.running;
  const liveTurn = running ? status?.turn ?? null : null;

  // Consecutive stderr lines fold into one row.
  const rows: ReactNode[] = [];
  // Messages waiting for the next turn sit below the running one; a message
  // sent while an earlier turn ran shows just before the turn answering it.
  const waiting: ReactNode[] = [];
  const deferred = new Map<number, ReactNode[]>();
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i];
    if (e.kind === "user" || e.kind === "event") {
      const row = <EntryRow key={e.seq} repo={repo} go={go} entry={e} live={false} queued={queued.has(e.seq)} spoke={false} />;
      if (queued.has(e.seq)) { waiting.push(row); continue; }
      const at = answeredBy.get(e.seq);
      if (at !== undefined && at > e.seq + 1) {
        deferred.set(at, [...(deferred.get(at) ?? []), row]);
        continue;
      }
    }
    if (e.kind === "turn_start") rows.push(...(deferred.get(e.seq) ?? []));
    if (e.kind === "stderr") {
      const lines = [e.text];
      while (entries[i + 1]?.kind === "stderr") lines.push((entries[++i] as { text: string }).text);
      rows.push(<StderrRow key={e.seq} lines={lines} />);
      continue;
    }
    if (e.kind === "tool_result" && calls.has(e.id)) continue;
    rows.push(
      <Fragment key={e.seq}>
        <EntryRow repo={repo} go={go} entry={e} result={e.kind === "tool_call" ? results.get(e.id) : undefined}
          live={liveTurn !== null && e.turn === liveTurn} queued={queued.has(e.seq)} spoke={e.turn !== undefined && spoke.has(e.turn)} />
      </Fragment>,
    );
  }

  return (
    <div className="chat-scroll" ref={scroller} onScroll={onScroll}>
      <div className="chat-column chat-log">
        {loaded && !entries.length && (
          <div className="chat-empty">
            <h3>Ask the main chat</h3>
            <p className="muted">
              It works on this repo only through Pons: it answers from the code, makes small changes in its own lane
              and lands them, and starts agents for bigger work. Its actions show up here with links to the lanes and
              landings they touch.
            </p>
          </div>
        )}
        {!loaded && <div className="faint row"><Spinner /> Loading the chat…</div>}
        {entries.length >= HISTORY && entries[0]?.seq > 1 && (
          <div className="chat-notice">Showing the latest {HISTORY} entries. `pons chat log` has the rest.</div>
        )}
        {rows}
        {running && <Working status={status!} />}
        {waiting}
      </div>
    </div>
  );
}

function Working({ status }: { status: ChatStatus }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, []);
  const since = status.turn_started_at ? duration(Math.max(0, now - status.turn_started_at)) : null;
  return (
    <div className="chat-working faint small-text row">
      <span className="dot pulse" /> Working{since ? ` · ${since}` : ""}
    </div>
  );
}

function EntryRow(props: {
  repo: string; go: Go; entry: ChatEntry; result?: ResultEntry; live: boolean; queued: boolean; spoke: boolean;
}) {
  const { repo, go, entry: e, result, live, queued, spoke } = props;
  switch (e.kind) {
    case "user":
      return (
        <div className={`chat-user ${queued ? "queued" : ""}`}>
          {(queued || !e.from.startsWith("human:")) && (
            <div className="chat-user-meta faint small-text">
              {!e.from.startsWith("human:") && <span>{e.from.replace(/^agent:/, "")}</span>}
              {queued && <span className="chip">queued</span>}
            </div>
          )}
          <div className="chat-bubble selectable">{e.text}</div>
        </div>
      );
    case "event":
      return (
        <div className={`chat-event ${queued ? "queued" : ""}`}>
          <div className="chat-event-head small-text">
            <span>Pons event</span>
            <span className="faint">{e.source.replace(/_/g, " ")}</span>
            {queued && <span className="chip">queued</span>}
          </div>
          <div className="selectable">{e.text}</div>
        </div>
      );
    case "turn_start":
      return e.resumed ? null : <div className="chat-notice">New session{e.model ? ` · ${e.model}` : ""}</div>;
    case "assistant":
      return <Markdown text={e.text} className="chat-assistant selectable" />;
    case "tool_call":
      return <ToolRow repo={repo} go={go} name={e.name} input={e.input} result={result} live={live} />;
    case "tool_result":
      // A result whose call isn't in view (cut off by the history limit).
      return <ToolRow repo={repo} go={go} name={e.name ?? "tool"} input={undefined} result={e} live={false} />;
    case "turn_end":
      return (
        <>
          {!spoke && e.result && <Markdown text={e.result} className="chat-assistant selectable" />}
          <TurnEnd entry={e} />
        </>
      );
    case "notice":
      return <div className="chat-notice">{e.text}</div>;
    default: {
      // A kind this app doesn't know yet.
      const other = e as { kind?: string; text?: string };
      return <div className="chat-notice">{other.text ?? other.kind ?? "Unknown entry"}</div>;
    }
  }
}

function TurnEnd({ entry: e }: { entry: Extract<ChatEntry, { kind: "turn_end" }> }) {
  const how = e.stopped ? "Stopped" : e.error ? "Failed" : e.exit_code === 0 ? "Done" : `Exited ${e.exit_code ?? "?"}`;
  const cost = e.usage?.cost_usd;
  return (
    <div className="chat-turn-end small-text">
      <span className={e.stopped || e.error || e.exit_code !== 0 ? "" : "faint"}>{how}</span>
      <span className="faint">· {duration(e.duration_ms)}</span>
      {typeof cost === "number" && <span className="faint" title={COST_NOTE}>· ${cost.toFixed(2)} est.</span>}
      {e.error && <span className="muted ellipsis selectable" title={e.error}>· {e.error}</span>}
    </div>
  );
}

function StderrRow({ lines }: { lines: string[] }) {
  return (
    <details className="chat-stderr small-text">
      <summary className="faint">{lines.length === 1 ? "1 line" : `${lines.length} lines`} of Claude Code output</summary>
      <pre className="log">{lines.join("\n")}</pre>
    </details>
  );
}

function ToolRow(props: { repo: string; go: Go; name: string; input: unknown; result?: ResultEntry; live: boolean }) {
  const { repo, go, name, input, result, live } = props;
  const [open, setOpen] = useState(false);
  const act = describeTool(repo, name, input, result?.text, !!result?.is_error);
  const pending = !result && live;
  const mark = pending ? <Spinner /> : result?.is_error ? <span className="status fail">✕</span>
    : result ? <span className={`status ${act.pons ? "pass" : "none"}`}>{act.pons ? "✓" : "·"}</span>
      : <span className="status none">·</span>;
  const inputText = input === undefined ? null : typeof input === "string" ? input : JSON.stringify(input, null, 2);
  return (
    <div className={`chat-tool ${act.pons ? "pons" : ""} ${open ? "open" : ""}`}>
      <div className="chat-tool-head" onClick={() => setOpen(!open)} title={toolName(name)}>
        {mark}
        <span className={act.pons ? "" : "muted"}>{act.verb}</span>
        {act.object && <span className="mono ellipsis chat-tool-object">{act.object}</span>}
        {act.links.map((l, i) => <LinkChip key={i} link={l} go={go} />)}
        <span className="grow" />
        {result?.is_error && <span className="faint small-text">error</span>}
        <span className="faint caret">{open ? "▾" : "▸"}</span>
      </div>
      {open && (
        <div className="chat-tool-body">
          <div className="faint small-text chat-tool-label mono">{toolName(name)}</div>
          {inputText !== null && inputText !== "{}" && <pre className="log selectable">{inputText}</pre>}
          {result ? (
            <>
              <div className="faint small-text chat-tool-label">{result.is_error ? "Error" : "Result"}{result.truncated ? " (cut short)" : ""}</div>
              <pre className="log selectable">{prettyResult(result.text) || "(empty)"}</pre>
            </>
          ) : (
            <div className="faint small-text chat-tool-label">{live ? "Running…" : "No result recorded"}</div>
          )}
        </div>
      )}
    </div>
  );
}

function prettyResult(text: string): string {
  try { return JSON.stringify(JSON.parse(text), null, 2); } catch { return text; }
}

function LinkChip({ link, go }: { link: ActionLink; go: Go }) {
  if (link.url) {
    return <span onClick={(e) => e.stopPropagation()}><ExternalLink url={link.url} className="chat-link">{link.label}</ExternalLink></span>;
  }
  return (
    <button className="link-btn chat-link" onClick={(e) => { e.stopPropagation(); if (link.route) go(link.route); }}>
      {link.label}
    </button>
  );
}

// ---------- composer ----------

function Composer(props: { repo: string; status: ChatStatus | null; onSend: (text: string) => Promise<boolean>; onStop: (clearQueue: boolean) => void }) {
  const { repo, status, onSend, onStop } = props;
  const [text, setText] = useState(() => readDraft(repo));
  const [sending, setSending] = useState(false);
  const area = useRef<HTMLTextAreaElement>(null);
  const running = !!status?.running;

  useEffect(() => { writeDraft(repo, text); }, [repo, text]);
  useLayoutEffect(() => {
    const el = area.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 220)}px`;
  }, [text]);
  useEffect(() => { area.current?.focus(); }, []);

  const submit = async () => {
    const msg = text.trim();
    if (!msg || sending) return;
    setSending(true);
    setText("");
    const ok = await onSend(msg);
    if (!ok) setText(msg);
    setSending(false);
    area.current?.focus();
  };

  return (
    <div className="chat-composer">
      <textarea
        ref={area}
        className="chat-input"
        rows={1}
        placeholder={running ? "Message the chat (queued until this turn ends)" : "Message the chat"}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            void submit();
          }
        }}
      />
      <div className="chat-composer-bar">
        <span className="faint small-text grow ellipsis">
          {running
            ? `Working on turn ${status?.turn ?? ""}${status?.queued ? ` · ${status.queued} queued` : ""}`
            : "Enter to send · Shift+Enter for a new line"}
        </span>
        {running && status && status.queued > 0 && (
          <button className="btn ghost small" onClick={() => onStop(true)}>Stop and drop queue</button>
        )}
        {running && <button className="btn small" onClick={() => onStop(false)}>Stop</button>}
        <button className="btn primary small" disabled={!text.trim() || sending} onClick={() => void submit()}>
          {sending ? <Spinner /> : null} {running ? "Queue" : "Send"}
        </button>
      </div>
    </div>
  );
}

// An unsent draft survives switching tabs (per-viewer convenience only).
function readDraft(repo: string): string {
  try { return sessionStorage.getItem(`pons.chat.draft:${repo}`) ?? ""; } catch { return ""; }
}
function writeDraft(repo: string, text: string) {
  try { sessionStorage.setItem(`pons.chat.draft:${repo}`, text); } catch { /* not remembered */ }
}
