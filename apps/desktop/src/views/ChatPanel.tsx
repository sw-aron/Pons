// The chat panel shared by the repo's main chat (ChatTab, #66) and lane
// agent chats (the lane view, #67): a transcript of `ChatEntry`s that loads
// with `log {limit}` (or `open`) and follows with `log {since, waitMs}` long-polls, and a
// composer that sends (queued while a turn runs) and stops.

import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, duration, errorText, type ApprovalStatus, type ChatEntry, type ChatStatus, type SendExtras } from "../api";
import type { Go } from "../App";
import { Markdown } from "../markdown";
import { confirmDialog, ErrorBox, ExternalLink, Spinner } from "../ui";
import { describeTool, toolName, type ActionLink } from "./chatActions";
import { Composer, PaperclipIcon, size } from "./ChatComposer";
import { askQuestions, emptyPick, questionAnswers, togglePick, typeOther, type QuestionPick } from "../questions";
import { useAgentOptions } from "./ModelPicker";

const HISTORY = 200;
const WAIT_MS = 25000;
export const COST_NOTE = "An estimate at API prices. With a Claude subscription you aren't billed per turn.";

type ResultEntry = Extract<ChatEntry, { kind: "tool_result" }>;

/** Where a chat panel's transcript comes from and goes to. */
export interface ChatSource<S extends ChatStatus = ChatStatus> {
  log: (opts: { since?: number; limit?: number; waitMs?: number }) => Promise<{ entries: ChatEntry[]; status: S }>;
  /** The first load, when opening also makes the session (the main chat's `chat_open`, #128). */
  open?: (opts: { limit: number }) => Promise<{ entries: ChatEntry[]; status: S }>;
  send: (text: string, extras: SendExtras) => Promise<{ status: S }>;
  /** Stop the running turn; `clearQueue` also drops queued messages. */
  stop: (clearQueue: boolean) => Promise<S | void>;
  /** Whether `stop` can drop the queue. */
  canClearQueue: boolean;
}

export interface ChatPanelProps<S extends ChatStatus> {
  repo: string;
  go: Go;
  source: ChatSource<S>;
  /** Changing it reloads the transcript (e.g. after starting a new session). */
  reloadKey: string;
  /** sessionStorage key for the unsent draft. */
  draftKey: string;
  /** "the chat", "the agent": used in the composer. */
  noun: string;
  /** The main chat (orchestrator defaults) or a lane agent's (worker defaults). */
  kind: "main" | "agent";
  /** The lane whose files `@` completes (lane agent chats). */
  lane?: string | null;
  /** Shown above the transcript. */
  header?: (ctx: { status: S | null; setError: (error: string | null) => void; clear: () => void }) => ReactNode;
  /** Shown when the transcript is empty. */
  empty: ReactNode;
  /** Shown above the entries when only the latest ones are loaded. */
  historyHint: string;
  /** When set, the composer is replaced by this note (an archived chat). */
  readOnly?: (status: S) => string | null;
}

export function ChatPanel<S extends ChatStatus>(props: ChatPanelProps<S>) {
  const { repo, go, source, reloadKey, draftKey, noun, kind, lane, header, empty, historyHint, readOnly } = props;
  const agentOptions = useAgentOptions();
  const defaults = useMemo(() => {
    const s = agentOptions?.settings;
    if (!s) return { model: null, effort: null };
    if (kind === "main") return { model: s.orchestrator.model ?? null, effort: s.orchestrator.effort ?? null };
    const claude = s.subscriptions.claude;
    return { model: claude?.default_model ?? null, effort: claude?.default_effort ?? null };
  }, [agentOptions, kind]);
  const [entries, setEntries] = useState<ChatEntry[]>([]);
  const [status, setStatus] = useState<S | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [connError, setConnError] = useState<string | null>(null);
  const lastSeq = useRef(0);
  const sourceRef = useRef(source);
  sourceRef.current = source;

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
          const src = sourceRef.current;
          const first = await (src.open ? src.open({ limit: HISTORY }) : src.log({ limit: HISTORY }));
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
          const next = await sourceRef.current.log({ since: lastSeq.current, waitMs: WAIT_MS });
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
  }, [reloadKey]);

  const send = async (text: string, extras: SendExtras) => {
    setError(null);
    try {
      const sent = await source.send(text, extras);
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
    try {
      const next = await source.stop(clearQueue);
      if (next) setStatus(next);
    } catch (err) { setError(errorText(err)); }
  };

  const locked = status && readOnly ? readOnly(status) : null;
  return (
    <div className="chat">
      {header?.({ status, setError, clear: () => setEntries([]) })}
      <Transcript repo={repo} go={go} entries={entries} status={status} loaded={loaded} empty={empty} historyHint={historyHint} />
      <div className="chat-bottom">
        <div className="chat-column">
          <ErrorBox error={error ?? (connError ? `Can't reach the chat: ${connError}` : null)} />
          {locked ? (
            <div className="chat-notice">{locked}</div>
          ) : (
            <Composer repo={repo} lane={lane ?? null} draftKey={draftKey} noun={noun} status={status}
              canClearQueue={source.canClearQueue} defaults={defaults}
              onSend={send} onStop={(clear) => void stop(clear)} />
          )}
        </div>
      </div>
    </div>
  );
}

function sleep(ms: number) {
  return new Promise((r) => setTimeout(r, ms));
}

// ---------- transcript ----------

function Transcript(props: {
  repo: string; go: Go; entries: ChatEntry[]; status: ChatStatus | null; loaded: boolean; empty: ReactNode; historyHint: string;
}) {
  const { repo, go, entries, status, loaded, empty, historyHint } = props;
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
    for (const e of entries) {
      if (e.kind === "turn_start" || e.kind === "turn_input") for (const m of e.messages ?? []) map.set(m, e.seq);
    }
    return map;
  }, [entries]);
  // How each approval was answered (an answer entry follows every request).
  const answers = useMemo(() => {
    const map = new Map<number, AnswerEntry>();
    for (const e of entries) if (e.kind === "approval_answer") map.set(e.id, e);
    return map;
  }, [entries]);
  // Messages already written to the live process show in place, not as queued.
  const queued = useMemo(() => new Set((status?.queue ?? []).filter((q) => !q.sent).map((q) => q.id)), [status]);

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
    if (e.kind === "turn_start" || e.kind === "turn_input") rows.push(...(deferred.get(e.seq) ?? []));
    if (e.kind === "turn_input") continue;
    if (e.kind === "approval_answer" && entries.some((x) => x.kind === "approval_request" && x.id === e.id)) continue;
    if (e.kind === "approval_request") {
      rows.push(e.category === "question"
        ? <QuestionCard key={e.seq} repo={repo} entry={e} answer={answers.get(e.id)} />
        : <ApprovalCard key={e.seq} repo={repo} entry={e} answer={answers.get(e.id)} />);
      continue;
    }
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
        {loaded && !entries.length && empty}
        {!loaded && <div className="faint row"><Spinner /> Loading the chat…</div>}
        {entries.length >= HISTORY && entries[0]?.seq > 1 && (
          <div className="chat-notice">Showing the latest {HISTORY} entries. {historyHint}</div>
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
  const pending = (status.approvals ?? []).filter((a) => a.status === "pending");
  const asking = pending.length
    ? pending.some((a) => a.category === "question") ? "Waiting for your answer" : "Waiting for your approval"
    : "Working";
  return (
    <div className="chat-working faint small-text row">
      <span className="dot pulse" /> {asking}{since ? ` · ${since}` : ""}
    </div>
  );
}

type RequestEntry = Extract<ChatEntry, { kind: "approval_request" }>;
type AnswerEntry = Extract<ChatEntry, { kind: "approval_answer" }>;

const OUTCOME: Record<ApprovalStatus, string> = {
  pending: "Waiting",
  allowed: "Allowed",
  denied: "Denied",
  expired: "Expired (denied)",
  cancelled: "Cancelled",
};

// A permission request from the chat or one of its agents. The buttons are
// the person's answer; the chat itself can't answer its own requests.
function ApprovalCard({ repo, entry: e, answer }: { repo: string; entry: RequestEntry; answer?: AnswerEntry }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mine, setMine] = useState<AnswerEntry | null>(null);
  const done = answer ?? mine;
  const who = e.requester === "agent" ? `Agent${e.lane ? ` in ${e.lane}` : ""}` : "The chat";
  const reply = async (allow: boolean, always = false) => {
    setBusy(true);
    setError(null);
    try {
      const a = await api.chatAnswer(repo, e.id, allow, always);
      setMine({ kind: "approval_answer", id: e.id, status: a.status, always: a.always, by: a.answered_by, message: a.message, seq: e.seq, ts: Date.now() } as AnswerEntry);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={`chat-approval ${done ? "answered" : ""}`}>
      <div className="chat-event-head small-text">
        <span>{done ? OUTCOME[done.status] ?? done.status : "Approval needed"}</span>
        <span className="faint">#{e.id} · {e.category === "tool" ? e.tool : e.category.replace(/_/g, " ")}</span>
      </div>
      <div className="selectable">{who} wants to {e.summary}</div>
      {done ? (
        <div className="faint small-text">
          {done.always ? "Always allowed for this " + (e.requester === "agent" ? "lane" : "chat") : null}
          {done.always && done.by ? " · " : null}
          {done.by ? `by ${done.by.replace(/^human:/, "")}` : null}
          {done.message ? ` · ${done.message}` : null}
        </div>
      ) : (
        <div className="chat-approval-actions">
          <button className="btn small" disabled={busy} onClick={() => void reply(true)}>{busy ? <Spinner /> : null} Allow</button>
          {e.category === "tool" && (
            <button className="btn ghost small" disabled={busy} title={`Don't ask again about ${e.tool} this session`}
              onClick={() => void reply(true, true)}>Always allow</button>
          )}
          <button className="btn ghost small" disabled={busy} onClick={() => void reply(false)}>Deny</button>
        </div>
      )}
      {error && <ErrorBox error={error} />}
    </div>
  );
}

const QUESTION_OUTCOME: Record<ApprovalStatus, string> = {
  pending: "Waiting",
  allowed: "Answered",
  denied: "Dismissed",
  expired: "Expired, not answered",
  cancelled: "Cancelled",
};

// A question the chat or one of its agents asked (AskUserQuestion, #157):
// options (one, or any for multi-select), an Other field, then Submit. Only
// the person answers; Dismiss tells the run they didn't.
function QuestionCard({ repo, entry: e, answer }: { repo: string; entry: RequestEntry; answer?: AnswerEntry }) {
  const questions = useMemo(() => askQuestions(e.input), [e.input]);
  const [picks, setPicks] = useState<QuestionPick[]>(() => questions.map(emptyPick));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mine, setMine] = useState<AnswerEntry | null>(null);
  const done = answer ?? mine;
  const who = e.requester === "agent" ? `The agent${e.lane ? ` in ${e.lane}` : ""}` : "The chat";
  const answers = questionAnswers(questions, picks);
  const setPick = (i: number, p: QuestionPick) => setPicks((all) => all.map((x, j) => (j === i ? p : x)));
  const send = async (value: Record<string, string> | null) => {
    if (!value && !(await confirmDialog(`Dismiss the question? ${who} hears you didn't answer.`, "Dismiss"))) return;
    setBusy(true);
    setError(null);
    try {
      const a = await api.chatReply(repo, e.id, value);
      setMine({ kind: "approval_answer", id: e.id, status: a.status, by: a.answered_by, message: a.message, answers: a.answers, seq: e.seq, ts: Date.now() } as AnswerEntry);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={`chat-approval chat-question ${done ? "answered" : ""}`}>
      <div className="chat-event-head small-text">
        <span>{done ? QUESTION_OUTCOME[done.status] ?? done.status : `${who} has a question`}</span>
        <span className="faint">#{e.id}</span>
      </div>
      {questions.map((q, i) => {
        const pick = picks[i] ?? emptyPick();
        const given = done?.answers?.[q.question];
        return (
          <div key={i} className="chat-question-item">
            {q.header && <div className="chat-question-header faint small-text">{q.header}{q.multiSelect ? " · pick any" : ""}</div>}
            <div className="selectable">{q.question}</div>
            {done ? (
              <div className="small-text selectable">{given ? `→ ${given}` : <span className="faint">{q.options.map((o) => o.label).join(" · ")}</span>}</div>
            ) : (
              <div className="chat-question-options" role={q.multiSelect ? "group" : "radiogroup"}>
                {q.options.map((o) => {
                  const on = pick.labels.includes(o.label);
                  return (
                    <label key={o.label} className={`chat-question-option ${on ? "on" : ""}`}>
                      <input type={q.multiSelect ? "checkbox" : "radio"} name={`q${e.id}-${i}`} checked={on} disabled={busy}
                        onChange={() => setPick(i, togglePick(q, pick, o.label))}
                        onClick={() => { if (!q.multiSelect && on) setPick(i, togglePick(q, pick, o.label)); }} />
                      <span>
                        <span>{o.label}</span>
                        {o.description && <span className="faint small-text"> · {o.description}</span>}
                      </span>
                    </label>
                  );
                })}
                <input className="chat-question-other" placeholder="Other…" value={pick.other} disabled={busy}
                  onChange={(ev) => setPick(i, typeOther(q, pick, ev.target.value))}
                  onKeyDown={(ev) => { if (ev.key === "Enter" && answers) void send(answers); }} />
              </div>
            )}
          </div>
        );
      })}
      {done ? (
        (done.by || done.message) && (
          <div className="faint small-text">
            {done.by ? `by ${done.by.replace(/^human:/, "")}` : null}
            {done.by && done.message ? " · " : null}
            {done.message}
          </div>
        )
      ) : (
        <div className="chat-approval-actions">
          <button className="btn small" disabled={busy || !answers} title={answers ? undefined : "Answer every question first"}
            onClick={() => answers && void send(answers)}>{busy ? <Spinner /> : null} Submit</button>
          <button className="btn ghost small" disabled={busy} onClick={() => void send(null)}>Dismiss</button>
        </div>
      )}
      {error && <ErrorBox error={error} />}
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
          {e.text && <div className="chat-bubble selectable">{e.text}</div>}
          {!!e.attachments?.length && (
            <div className="chat-attachments">
              {e.attachments.map((a) => (
                <span key={a.path} className="attachment-chip" title={a.path}>
                  <PaperclipIcon size={12} />
                  <span className="ellipsis">{a.name}</span>
                  <span className="faint">{size(a.size)}</span>
                </span>
              ))}
            </div>
          )}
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
