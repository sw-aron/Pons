import { workerNotice } from "../../../../packages/pons-client/src/workerNotice.ts";
// The chat panel shared by the repo's main chat (ChatTab, #66) and lane
// agent chats (the lane view, #67): a transcript of `ChatEntry`s that loads
// with `log {limit}` (or `open`) and follows with `log {since, waitMs}` long-polls, and a
// composer that sends (queued while a turn runs) and stops. `!command` in the
// composer, and Run here on a shell code block, run a command as the person
// in the chat's directory (#147); it shows as a terminal-style entry.

import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  api, duration, errorText, inTauri, MACHINE_BACK, terminalApp, type ApprovalMode, type ChatEntry, type ChatQueued,
  type AttachmentInput, type ChatAttachmentData, type ChatStatus, type SendExtras, type ShellOutput,
} from "../api";
import { acknowledge, newBrief, requestKey } from "../threadRules";
import type { Go } from "../App";
import { closeDecisionStatus, readDecisionStatus, type DecisionStatus } from "../decisionRules";
import { isGeneral, isRemote } from "../machineRoute";
import { AwayLine, useRepoMachine } from "../machines";
import { Markdown, type CodeActions } from "../markdown";
import { confirmDialog, ErrorBox, ExternalLink, Spinner } from "../ui";
import { describeTool, toolName, type ActionLink } from "./chatActions";
import { UserMessage, type ReadAttachment } from "./ChatAttachments";
import { Composer, type ComposerHandle } from "./ChatComposer";
import { useAgentOptions } from "./ModelPicker";
import { decisionNotice } from "../decisionFollowUp";
import { ChatDecisions } from "./Decisions";
import { ApprovalCard, QuestionCard, requestEntry, type AnswerEntry } from "./ApprovalCards";
import { callKey, suggestions, turnActivity, type Activity } from "../chatTurns";
import { useWaiting } from "../waiting";
import { WaitingList } from "./WaitingList";
import { SecretRequestCard, type SecretActions } from "./SecretCards";
import { ConnectorSignInCard } from "./ConnectorCards";
import { ProgressRows } from "./ProgressRows";
import { ActivityLayout } from "./ChatActivity";
import { RunningRows } from "./RunningRows";

const HISTORY = 200;
const WAIT_MS = 25000;
/** Between one answer about a chat on another computer and asking for the next: each takes a check of that computer. */
const REMOTE_GAP_MS = 1000;
export const COST_NOTE = "Estimated at API prices. Your subscription billing may differ.";

type ResultEntry = Extract<ChatEntry, { kind: "tool_result" }>;

/** Where a chat panel's transcript comes from and goes to. */
export interface ChatSource<S extends ChatStatus = ChatStatus> {
  thread?: { id: string; answered(): void };
  /** `decisionsRev`: the decisions' revision shown (decision-sync), so a wait returns once they change. */
  log: (opts: { since?: number; limit?: number; waitMs?: number; decisionsRev?: number }) => Promise<{ entries: ChatEntry[]; status: S }>;
  /** Content-free timing of client commits for locally submitted turns. */
  committed?: (entries: ChatEntry[], previewTurn?: number) => void;
  /** The first load, when opening also makes the session (the main chat's `chat_open`, #128). */
  open?: (opts: { limit: number }) => Promise<{ entries: ChatEntry[]; status: S }>;
  send: (text: string, extras: SendExtras) => Promise<{ status: S } | void>;
  /** Stop the running turn; `clearQueue` also drops queued messages. */
  stop: (clearQueue: boolean) => Promise<S | void>;
  /** Whether `stop` can drop the queue. */
  canClearQueue: boolean;
  /** `!` commands (#147): run one as the person in the chat's directory. */
  run?: (command: string) => Promise<unknown>;
  runStop?: (id: number) => Promise<unknown>;
  runOutput?: (id: number) => Promise<ShellOutput>;
  /** The chat's directory (repo root, or the lane), for Open in Terminal. */
  cwd?: string | null;
  /** Choose the approval mode (#144; the main chat only). */
  setMode?: (mode: ApprovalMode | "default") => Promise<S>;
  /** Take back a queued message (#183; the main chat only). */
  unsend?: (id: number) => Promise<{ message: ChatQueued; status: S }>;
  /** A sent message's file, from the computer that has it (the main chat only). */
  attachment?: (message: number, index: number) => Promise<ChatAttachmentData>;
  /** Answer the chat's secret requests (L120): fill in, decline, delete. */
  secrets?: SecretActions;
  /** Stop one of the chat's running commands (L136 part 2b; the main chat only). */
  taskStop?: (id: string) => Promise<unknown>;
  /** Stop all its background tasks (asks first; the main chat only). */
  stopAllTasks?: () => Promise<unknown>;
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
  kind: "main" | "agent" | "thread";
  workerThread?: string;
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
  /** What to do while the chat's computer is away, after the line that says so. */
  whileAway?: ReactNode;
}

// The one General on another computer (L117), as it was last seen: it's still
// there to read when that computer is away.
const lastSeen = new Map<string, { entries: ChatEntry[]; status: ChatStatus | null }>();

export function ChatPanel<S extends ChatStatus>(props: ChatPanelProps<S>) {
  const { repo, go, source, reloadKey, draftKey, noun, kind, lane, header, empty, historyHint, readOnly, whileAway } = props;
  // The other computer this chat is on (L117). While it's away, what's loaded
  // stays and nothing can be sent; the loop below picks up again by itself.
  const machine = useRepoMachine(repo);
  const away = machine?.away ?? null;
  const agentOptions = useAgentOptions(kind === "thread" ? "" : repo);
  const defaults = useMemo(() => {
    const s = agentOptions?.settings;
    if (!s) return { model: null, effort: null };
    if (kind === "main") return { model: s.orchestrator.model ?? null, effort: s.orchestrator.effort ?? null };
    const claude = s.subscriptions.claude;
    return { model: claude?.default_model ?? null, effort: claude?.default_effort ?? null };
  }, [agentOptions, kind]);
  const keeps = isRemote(repo) && isGeneral(repo);
  const [entries, setEntries] = useState<ChatEntry[]>(() => (keeps && lastSeen.get(repo)?.entries) || []);
  const [decisionStatus, setShown] = useState<DecisionStatus<S>>(() => ({
    status: ((keeps && lastSeen.get(repo)?.status) || null) as S | null,
    closed: new Map(),
  }));
  const { status } = decisionStatus;
  // The decisions' revision shown (decision-sync): the long poll sends it, and
  // a status with older decisions (a reply that was overtaken) keeps them.
  const decisionsRev = useRef<number | undefined>(status?.decisions_rev);
  const setStatus = (next: S) => {
    if (next.decisions_rev !== undefined) {
      decisionsRev.current = Math.max(decisionsRev.current ?? 0, next.decisions_rev);
    }
    setShown((s) => readDecisionStatus(s, next));
  };
  useEffect(() => { if (status?.decisions_rev !== undefined) decisionsRev.current = status.decisions_rev; }, [status]);
  useEffect(() => { if (keeps && status) lastSeen.set(repo, { entries, status }); }, [keeps, repo, entries, status]);
  const [focusedDecision, focusDecision] = useState<{ id: number }>();
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [connError, setConnError] = useState<string | null>(null);
  const preview = !connError && !away && status?.running && status.prose_preview?.turn === status.turn
    ? status.prose_preview : undefined;
  useLayoutEffect(() => { source.committed?.(entries, preview?.turn); }, [source, entries, preview?.turn]);
  const lastSeq = useRef(0);
  const composer = useRef<ComposerHandle | null>(null);
  // Unsent here; hidden before the `message_unsent` entry comes back.
  const [unsentHere, setUnsentHere] = useState<Set<number>>(new Set());
  const sourceRef = useRef(source);
  sourceRef.current = source;

  // It's back: what went wrong while it was away is over.
  useEffect(() => { if (!away) setConnError(null); }, [away]);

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
        const fresh = incoming.filter((e) => {
          if (seen.has(e.seq) || (reset && e.seq < reset.seq)) return false;
          seen.add(e.seq);
          return true;
        });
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
          // Thread status can advance between reading entries and building the
          // response. Only advance through text this view actually received.
          if (!src.thread) lastSeq.current = Math.max(lastSeq.current, first.status.last_seq);
          setStatus(first.status);
          setLoaded(true);
          setConnError(null);
          break;
        } catch (err) {
          if (cancelled) return;
          setConnError(errorText(err));
          setLoaded(true);
          await pause(3000);
        }
      }
      while (!cancelled) {
        try {
          const next = await sourceRef.current.log({ since: lastSeq.current, waitMs: WAIT_MS, decisionsRev: decisionsRev.current });
          if (cancelled) return;
          add(next.entries);
          setStatus(next.status);
          setConnError(null);
          if (isRemote(repo)) await pause(REMOTE_GAP_MS);
        } catch (err) {
          if (cancelled) return;
          setConnError(errorText(err));
          await pause(3000);
        }
      }
    })();
    return () => { cancelled = true; };
  }, [reloadKey]);

  const run = async (command: string) => {
    if (!source.run) return false;
    setError(null);
    try {
      await source.run(command);
      return true;
    } catch (err) {
      setError(errorText(err));
      return false;
    }
  };
  const cwd = source.cwd ?? null;
  const codeActions = useMemo<CodeActions>(() => ({
    run: source.run && !away ? (command) => void run(command) : undefined,
    runOn: machine?.name,
    openInTerminal: cwd && inTauri && !machine
      ? (command) => { api.openInTerminal(repo, cwd, command, terminalApp()).catch((err) => setError(errorText(err))); }
      : undefined,
  }), [source, cwd, machine?.name, away]); // eslint-disable-line react-hooks/exhaustive-deps

  // A late creation response must not steal focus after navigation.
  const selection = useRef(0);
  useLayoutEffect(() => () => { selection.current++; }, [draftKey, reloadKey]);
  const send = async (text: string, extras: SendExtras) => {
    setError(null);
    try {
      const brief = kind !== "agent" && newBrief(text);
      if (brief) {
        if (isRemote(repo)) throw new Error("Start a new chat on the connected computer to keep the request there.");
        if (extras.attachments?.length) throw new Error("Remove attachments to start a new chat. Only the written brief will be sent.");
        const generation = selection.current;
        const scope = source.thread?.id ?? draftKey;
        const request_id = await requestKey(scope, text);
        const child = await api.thread({ op: "create", request_id, message: brief });
        if (!child.thread_id) throw new Error("Missing conversation ID. Retry to recover this chat.");
        acknowledge(scope, request_id);
        if (generation === selection.current) go({ kind: "thread", id: child.thread_id });
        return true;
      }
      const sent = await source.send(text, extras);
      if (sent) setStatus(sent.status);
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

  // Unsend, or Edit (unsend and put it back in the composer), a queued
  // message (#183). The backend refuses one a turn has taken meanwhile.
  const unsend = source.unsend;
  const takeBack = unsend ? async (id: number, edit: boolean) => {
    if (edit && composer.current && !composer.current.isEmpty() && !(await confirmDialog(
      "Replace what you're writing with this message?",
      "Replace",
    ))) return;
    setError(null);
    try {
      // Another computer takes files as bytes, not its own paths: get them
      // first, so a failure leaves the message where it is.
      let bytes: AttachmentInput[] | undefined;
      if (edit && machine) {
        const files = status?.queue.find((q) => q.id === id)?.attachments ?? [];
        bytes = await Promise.all(files.map(async (f, i) => {
          const d = await source.attachment!(id, i);
          return { name: f.name, mime: f.mime, data: d.data };
        }));
      }
      const r = await unsend(id);
      setUnsentHere((prev) => new Set(prev).add(id));
      setStatus(r.status);
      if (edit) composer.current?.fill(r.message.text, r.message.attachments ?? [], bytes);
    } catch (err) { setError(errorText(err)); }
  } : undefined;

  const setMode = source.setMode;
  const fallbackMode: ApprovalMode = agentOptions?.settings.approval_mode ?? "auto";
  const mode = setMode && status ? {
    mode: status.approval_mode ?? status.approval_mode_chosen ?? fallbackMode,
    chosen: status.approval_mode_chosen ?? null,
    fallback: fallbackMode,
    onChange: async (next: ApprovalMode | "default") => {
      setError(null);
      try { setStatus(await setMode(next)); } catch (err) { setError(errorText(err)); }
    },
  } : null;

  const followUps = useMemo(() => loaded && !away && !connError ? suggestions(entries, status) : null, [loaded, away, connError, entries, status]);
  const locked = !status && isGeneral(repo) ? "Loading history…" : status && readOnly ? readOnly(status) : null;
  return (
    <ActivityLayout key={draftKey} chat={draftKey} workerThread={kind === "thread" ? props.workerThread : undefined}
      project={kind === "main" && !isGeneral(repo) && !isRemote(repo) ? repo : undefined} entries={entries} unsent={unsentHere}>
      <div className="chat">
        {header?.({ status, setError, clear: () => setEntries([]) })}
        <Transcript preview={preview?.text} focusDecision={kind === "main" ? focusDecision : undefined} repo={repo} go={go} entries={entries} status={status} loaded={loaded} empty={machine && !status ? null : empty} historyHint={historyHint}
          away={!!away} actions={codeActions} source={source} setError={setError} unsentHere={unsentHere}
          takeBack={locked || away ? undefined : takeBack} onStop={() => void stop(false)} />
        <div className="chat-bottom">
          <div className="chat-column">
            {isGeneral(repo) && status && !status.history_only && <WaitingList go={go} chat={repo} />}
            {kind === "main" && (
              <ChatDecisions focus={focusedDecision} key={`decisions:${repo}`} repo={repo} decisions={status?.decisions ?? []}
                onDone={(done, next) => {
                  if (next) setStatus(next as S);
                  else setShown((s) => closeDecisionStatus(s, done));
                }} />
            )}
            <ErrorBox error={error ?? (connError && !away ? `Can't reach the chat: ${connError}` : null)} />
            <AwayLine machine={machine} tail="Your draft stays here." />
            {away && whileAway}
            {!away && <ProgressRows items={status?.progress} />}
            {!away && (
              <RunningRows status={status} entries={entries} setError={setError}
                onStop={locked ? undefined : source.taskStop} onStopAll={locked ? undefined : source.stopAllTasks} />
            )}
            {locked ? (
              <div className="chat-notice">{locked}</div>
            ) : (
              <Composer thread={kind === "thread"} key={draftKey} followUps={followUps} repo={repo} lane={lane ?? null} draftKey={draftKey} noun={noun} status={status}
                canClearQueue={source.canClearQueue} defaults={defaults} mode={mode}
                onSend={send} onStop={(clear) => void stop(clear)}
                onRun={source.run ? run : undefined} runDir={cwd} handle={composer}
                machine={machine} textOnly={kind === "thread" || (!!machine && kind === "agent")} />
            )}
          </div>
        </div>
      </div>
    </ActivityLayout>
  );
}

/** Wait before trying again; less when another computer is back meanwhile. */
function pause(ms: number) {
  return new Promise<void>((resolve) => {
    const done = () => { clearTimeout(timer); window.removeEventListener(MACHINE_BACK, done); resolve(); };
    const timer = setTimeout(done, ms);
    window.addEventListener(MACHINE_BACK, done);
  });
}

// ---------- transcript ----------

// A reader at the end follows new messages. Otherwise restore the same
// offset after the selected conversation has loaded, never during polling.
const scrollPositions = new Map<string, number>();

/** Scrolled to the end, give or take the log's bottom padding. */
function atEnd(el: HTMLElement) {
  return el.scrollHeight - el.scrollTop - el.clientHeight < 24;
}

function Transcript(props: {
  preview?: string;
  focusDecision?: (focus: { id: number }) => void;
  repo: string; go: Go; entries: ChatEntry[]; status: ChatStatus | null; loaded: boolean; empty: ReactNode; historyHint: string;
  /** The chat's computer is offline (L117). */
  away: boolean;
  actions: CodeActions; source: ChatSource<ChatStatus>; setError: (error: string | null) => void;
  unsentHere: Set<number>; takeBack?: (id: number, edit: boolean) => Promise<void>; onStop: () => void;
}) {
  const { repo, go, entries, status, loaded, empty, historyHint, away, actions, source, setError, unsentHere, takeBack, onStop } = props;
  const scroller = useRef<HTMLDivElement>(null);
  const log = useRef<HTMLDivElement>(null);
  // Whether the reader is at the end, so the view follows it.
  const stick = useRef(true);
  const lastTop = useRef(0);

  const { groups, results, spoke, hidden } = useMemo(() => turnActivity(entries), [entries]);
  const answeredBy = useMemo(() => {
    const map = new Map<number, number>();
    for (const e of entries) {
      if (e.kind === "turn_start" || e.kind === "turn_input") for (const m of e.messages ?? []) map.set(m, e.seq);
    }
    return map;
  }, [entries]);
  // The turn that took each message in.
  const takenBy = useMemo(() => {
    const map = new Map<number, number>();
    for (const e of entries) {
      if ((e.kind === "turn_start" || e.kind === "turn_input") && e.turn !== undefined) {
        for (const m of e.messages ?? []) map.set(m, e.turn);
      }
    }
    return map;
  }, [entries]);
  // Messages taken back before the chat saw them (#183) aren't shown.
  const unsent = useMemo(() => {
    const set = new Set(unsentHere);
    for (const e of entries) if (e.kind === "message_unsent") set.add(e.id);
    return set;
  }, [entries, unsentHere]);
  // The approvals still waiting, with when they expire.
  const asking = useMemo(() => new Map((status?.approvals ?? []).map((a) => [a.id, a])), [status?.approvals]);
  // General's own are by its composer while they wait (L119), not here too.
  const everywhere = useWaiting();
  const byComposer = new Set(isGeneral(repo) ? everywhere.items.filter((i) => i.repo === repo).map((i) => i.approval.id) : []);
  // So are its open secret requests (L120).
  const secretsByComposer = new Set(isGeneral(repo) ? everywhere.secrets.filter((s) => s.repo === repo).map((s) => s.request.id) : []);
  // How each approval was answered (an answer entry follows every request).
  const answers = useMemo(() => {
    const map = new Map<number, AnswerEntry>();
    for (const e of entries) if (e.kind === "approval_answer") map.set(e.id, e);
    return map;
  }, [entries]);
  // `!` commands: their output and end fold into the row of their start.
  const shells = useMemo(() => {
    const map = new Map<number, ShellState>();
    const of = (id: number) => {
      let s = map.get(id);
      if (!s) map.set(id, (s = { id, command: null, cwd: null, chunks: [], capped: false, end: null }));
      return s;
    };
    for (const e of entries) {
      if (e.kind === "shell") Object.assign(of(e.id), { command: e.command, cwd: e.cwd, agent: e.by?.startsWith("agent:") });
      else if (e.kind === "shell_output") {
        const s = of(e.id);
        s.chunks.push(e.text);
        s.capped ||= !!e.capped;
      } else if (e.kind === "shell_end") of(e.id).end = e;
    }
    return map;
  }, [entries]);
  const shown = new Set<number>();
  // Messages waiting to be taken in. Behind a running turn they're queued;
  // with no turn running they're starting one (a new session's process may
  // take a moment), so they show as normal bubbles (#144). Messages already
  // written to the live process show in place either way.
  const pending = useMemo(() => (status?.queue ?? []).filter((q) => !q.sent).map((q) => q.id), [status]);
  const queued = useMemo(() => new Set(status?.running ? pending : []), [status?.running, pending]);
  const starting = useMemo(() => new Set(status?.running ? [] : pending), [status?.running, pending]);
  // Sent mid-turn and held until the running turn's step ends (L103): it
  // joins this turn at its next step, and can be edited or unsent until then.
  const nextStep = useMemo(() => new Set(status?.running ? (status.queue ?? []).filter((q) => q.next_step && !q.sent).map((q) => q.id) : []), [status]);
  // Handed to the live process: the running turn reads it at its next step.
  const handedOver = useMemo(() => new Set((status?.queue ?? []).filter((q) => q.sent).map((q) => q.id)), [status]);

  // Only a moved view changes whether the reader is at the end: the view
  // getting shorter (a taller composer) also leaves the end out of sight.
  const onScroll = () => {
    const el = scroller.current;
    if (!el || el.scrollTop === lastTop.current) return;
    lastTop.current = el.scrollTop;
    stick.current = atEnd(el);
  };
  const follow = () => {
    const el = scroller.current;
    if (!el || !stick.current) return;
    el.scrollTop = el.scrollHeight;
    lastTop.current = el.scrollTop;
  };
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !loaded) return;
    const saved = scrollPositions.get(repo);
    if (saved !== undefined) {
      stick.current = false;
      el.scrollTop = saved;
      lastTop.current = el.scrollTop;
    }
    return () => {
      if (stick.current) scrollPositions.delete(repo);
      else scrollPositions.set(repo, el.scrollTop);
    };
  }, [repo, loaded]);
  useLayoutEffect(follow);
  // The composer (text, chips) and the window change the view's height: stay
  // at the end if the reader was there. A row they opened or closed changes
  // only the log's height, and must not move under them.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !log.current) return;
    const watch = new ResizeObserver((changes) => {
      if (changes.some((c) => c.target === el)) follow();
      else stick.current = atEnd(el);
    });
    watch.observe(el);
    watch.observe(log.current);
    return () => watch.disconnect();
  }, []);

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
    if (e.kind === "message_unsent") continue;
    if (e.kind === "notice") {
      const notice = decisionNotice(e.text);
      if (notice) {
        const open = status?.decisions?.some((d) => d.id === notice.id && d.state === "open" && d.created_at <= e.ts);
        rows.push(
          <div key={e.seq} className="decision-explanation selectable">
            <div className="row small-text muted">
              <b>{notice.heading}</b>
              {open && props.focusDecision && <button type="button" className="btn ghost small"
                onClick={() => props.focusDecision?.({ id: notice.id })}>Open decision {notice.id}</button>}
            </div>
            {notice.text}
          </div>,
        );
        continue;
      }
    }
    if (e.kind === "user" && unsent.has(e.seq)) continue;
    if (e.kind === "event" && hidden.has(e.seq)) continue;
    if (e.kind === "user" || e.kind === "event") {
      // A person's message no turn has yet can be edited or unsent (#183);
      // one the running turn has can't be taken back, only stopped.
      let userActions: ReactNode = null;
      if (e.kind === "user" && takeBack && e.from.startsWith("human:")) {
        const inTurn = running && (handedOver.has(e.seq) || (liveTurn !== null && takenBy.get(e.seq) === liveTurn));
        if (pending.includes(e.seq)) {
          userActions = <MessageActions onEdit={() => takeBack(e.seq, true)} onUnsend={() => takeBack(e.seq, false)} />;
        } else if (inTurn) {
          userActions = <MessageActions taken onStop={onStop} />;
        }
      }
      const row = <EntryRow key={e.seq} repo={repo} go={go} entry={e} live={false} queued={queued.has(e.seq)}
        nextStep={nextStep.has(e.seq)} starting={starting.has(e.seq)} spoke={false} userActions={userActions}
        read={source.attachment && ((index) => source.attachment!(e.seq, index))} />;
      if (queued.has(e.seq)) { waiting.push(row); continue; }
      const at = answeredBy.get(e.seq);
      if (at !== undefined && at > e.seq + 1) {
        deferred.set(at, [...(deferred.get(at) ?? []), row]);
        continue;
      }
    }
    if (e.kind === "turn_start" || e.kind === "turn_input") rows.push(...(deferred.get(e.seq) ?? []));
    const activity = groups.get(e.seq);
    if (activity && (activity.calls.length || activity.quiet)) {
      rows.push(<WorkGroup key={`activity-${e.turn}`} repo={repo} go={go} activity={activity} results={results}
        live={liveTurn !== null && e.turn === liveTurn} />);
    }
    if (hidden.has(e.seq) || e.kind === "turn_input") continue;
    if (e.kind === "approval_answer") {
      if (entries.some((x) => x.kind === "approval_request" && x.id === e.id)) continue;
      // The original question may be off this page. Without its schema
      // we cannot tell which answers must be masked.
      const label = e.answers ? "Question answered" : ({
        allowed: "Request allowed", denied: "Request denied", cancelled: "Request cancelled",
        expired: "Request expired", pending: "Request pending",
      })[e.status];
      rows.push(<div key={e.seq} className="chat-notice">{label} · #{e.id}</div>);
      continue;
    }
    if (e.kind === "approval_request") {
      if (byComposer.has(e.id) && !answers.has(e.id)) continue;
      const pending = asking.get(e.id);
      const Card = e.category === "question" ? QuestionCard : ApprovalCard;
      rows.push(<Card key={pending?.thread_request?.receipt ?? e.seq} repo={repo} entry={e}
        threadId={source.thread?.id} onAnswered={source.thread?.answered} answer={answers.get(e.id)} pending={pending} />);
      continue;
    }
    if (e.kind === "secret_request") {
      if (secretsByComposer.has(e.id)) continue;
      rows.push(<SecretRequestCard key={e.seq} entry={e} request={status?.secret_requests?.find((r) => r.id === e.id)}
        chat={{ lane: (status as { lane?: string } | null)?.lane ?? null, general: !!status?.general }}
        actions={source.secrets ?? null} />);
      continue;
    }
    if (e.kind === "connector_sign_in") {
      rows.push(<ConnectorSignInCard key={e.seq} repo={repo} entry={e}
        request={status?.connector_requests?.find((r) => r.id === e.id)}
        lane={(status as { lane?: string } | null)?.lane ?? null} />);
      continue;
    }
    if (e.kind === "stderr") {
      const lines = [e.text];
      while (entries[i + 1]?.kind === "stderr") lines.push((entries[++i] as { text: string }).text);
      rows.push(<StderrRow key={e.seq} lines={lines} />);
      continue;
    }
    if (e.kind === "shell" || e.kind === "shell_output" || e.kind === "shell_end") {
      // Shown once, where it starts (or where its first entry in view is).
      if (shown.has(e.id)) continue;
      shown.add(e.id);
      const running = !shells.get(e.id)?.end && (status?.shells ? status.shells.some((c) => c.id === e.id) : true);
      rows.push(<ShellRow key={e.seq} shell={shells.get(e.id)!} running={running} source={source} actions={actions} setError={setError} />);
      continue;
    }
    rows.push(
      <Fragment key={e.seq}>
        <EntryRow repo={repo} go={go} entry={e} result={e.kind === "tool_call" ? results.get(callKey(e)) : undefined}
          live={liveTurn !== null && e.turn === liveTurn} queued={queued.has(e.seq)} starting={false}
          spoke={e.turn !== undefined && spoke.has(e.turn)} actions={actions} />
      </Fragment>,
    );
  }

  // A still-open request may predate this history page. Its full input
  // and answer receipt arrive together in the independent thread status.
  if (source.thread && asking.size) {
    const visible = new Set(entries.flatMap(e => e.kind === "approval_request" ? [e.id] : []));
    for (const pending of asking.values()) {
      if (visible.has(pending.id) || answers.has(pending.id) || pending.status !== "pending") continue;
      const Card = pending.category === "question" ? QuestionCard : ApprovalCard;
      rows.push(<Card key={pending.thread_request?.receipt ?? "pending-" + pending.id} repo={repo}
        threadId={source.thread.id} onAnswered={source.thread.answered} entry={requestEntry(pending)} pending={pending} />);
    }
  }

  return (
    <div className="chat-scroll" ref={scroller} onScroll={onScroll}>
      <div className="chat-column chat-log" ref={log}>
        {loaded && !entries.length && !rows.length && empty}
        {!loaded && <div className="faint row"><Spinner /> Loading the chat…</div>}
        {entries.length >= HISTORY && entries[0]?.seq > 1 && (
          <div className="chat-notice">Showing the latest {HISTORY} entries. {historyHint}</div>
        )}
        {rows}
        {props.preview &&
          <div className="chat-assistant selectable" aria-label="Reply in progress"
            style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{props.preview}</div>}
        {running && !away && <Working status={status!} />}
        {waiting}
      </div>
    </div>
  );
}

// Hover actions on a person's message (#183): Edit and Unsend while it's
// queued (including one sent mid-turn until the turn's step ends, L103);
// once the running turn has it, it can't be taken back, so Stop
// (then send a corrected message) is all there is.
function MessageActions(props:
  | { taken?: false; onEdit: () => Promise<void>; onUnsend: () => Promise<void> }
  | { taken: true; onStop: () => void }) {
  const [busy, setBusy] = useState(false);
  if (props.taken) {
    return (
      <div className="chat-user-actions small-text">
        <span className="faint" title="The chat is already working on it, so it can't be unsent or edited. Stop the turn, then send a corrected message.">
          Being worked on
        </span>
        <button type="button" className="btn ghost small" title="Stop the running turn; then send a corrected message"
          onClick={props.onStop}>Stop</button>
      </div>
    );
  }
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    try { await f(); } finally { setBusy(false); }
  };
  return (
    <div className="chat-user-actions small-text">
      <button type="button" className="btn ghost small" disabled={busy}
        title="Take it back and put it in the composer to change it" onClick={() => void act(props.onEdit)}>Edit</button>
      <button type="button" className="btn ghost small" disabled={busy}
        title="Take it back; the chat never sees it" onClick={() => void act(props.onUnsend)}>Unsend</button>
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

/** What comes before the watches' instructions in the general chat's events (pons-api's chat/general.rs). */
const WATCH_INSTRUCTIONS = "\n\nThe owner's instructions:\n";

/** An event's text. The general chat's events repeat their watches' instructions (L112): those fold away. */
function EventText({ text, general }: { text: string; general: boolean }) {
  const at = general ? text.indexOf(WATCH_INSTRUCTIONS) : -1;
  if (at < 0) return <div className="selectable">{text}</div>;
  return (
    <div className="selectable">
      {text.slice(0, at)}
      <details className="chat-event-more">
        <summary className="faint small-text">Your instructions</summary>
        {text.slice(at + WATCH_INSTRUCTIONS.length)}
      </details>
    </div>
  );
}

/** When a message was sent: the time, with the date if it wasn't today. */
function SentTime({ ts }: { ts: number }) {
  const sent = new Date(ts);
  const today = sent.toDateString() === new Date().toDateString();
  const time = sent.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return (
    <time className="chat-time" dateTime={sent.toISOString()} title={sent.toLocaleString()}>
      {today ? time : `${sent.toLocaleDateString(undefined, { month: "short", day: "numeric" })}, ${time}`}
    </time>
  );
}

function EntryRow(props: {
  repo: string; go: Go; entry: ChatEntry; result?: ResultEntry; live: boolean; queued: boolean; starting: boolean; spoke: boolean;
  /** Queued for the running turn's next step (L103) rather than the next turn. */
  nextStep?: boolean;
  actions?: CodeActions;
  /** Edit / Unsend on a person's message (#183). */
  userActions?: ReactNode;
  /** Reads a person's message's files. */
  read?: ReadAttachment;
}) {
  const { repo, go, entry: e, result, live, queued, starting, spoke, actions, userActions, nextStep, read } = props;
  const queuedChip = queued && (nextStep
    ? <span className="chip" title="The chat reads it when its current step ends (a tool finishes or it finishes a message). Until then you can edit or unsend it.">sends at the next step</span>
    : <span className="chip">queued</span>);
  switch (e.kind) {
    case "user":
      return (
        <div className={`chat-user ${queued ? "queued" : ""}`}>
          {(queued || starting || !e.from.startsWith("human:")) && (
            <div className="chat-user-meta faint small-text">
              {!e.from.startsWith("human:") && <span>{e.from.replace(/^agent:/, "")}</span>}
              {queuedChip}
              {starting && <span className="starting">starting…</span>}
            </div>
          )}
          <div className="chat-user-row">
            <div className="chat-user-body"><UserMessage repo={repo} text={e.text} attachments={e.attachments ?? []} read={read} /></div>
            <SentTime ts={e.ts} />
          </div>
          {userActions}
        </div>
      );
    case "event":
      return (
        <div className={`chat-event ${queued ? "queued" : ""}`}>
          <div className="chat-event-head small-text">
            <span>{e.source === "exit" ? "Queued exit" : "Pons event"}</span>
            <span className="faint">{e.source === "exit" ? "wrap-up for the main chat" : e.source.replace(/_/g, " ")}</span>
            {queued && (
              <span className="chip" title="It has already happened; the chat reads about it when its current turn ends.">
                {isGeneral(repo) ? "Waiting for General" : "Waiting for this chat"}
              </span>
            )}
            {starting && <span className="starting">starting…</span>}
          </div>
          {e.source === "exit" ? (
            <details className="selectable">
              <summary>{e.text.split("\n")[0]}</summary>
              <div style={{ whiteSpace: "pre-wrap" }}>{e.text.split("\n").slice(1).join("\n").trim()}</div>
            </details>
          ) : (
            <EventText text={e.text} general={isGeneral(repo)} />
          )}
        </div>
      );
    case "turn_start":
      return e.resumed ? null : <div className="chat-notice">New session{e.model ? ` · ${e.model}` : ""}</div>;
    case "assistant":
      return e.text.trim() ? <Markdown text={e.text} className="chat-assistant selectable" actions={actions} /> : null;
    case "tool_call":
      return <ToolRow repo={repo} go={go} name={e.name} input={e.input} result={result} live={live} />;
    case "tool_result":
      // A result whose call isn't in view (cut off by the history limit).
      return <ToolRow repo={repo} go={go} name={e.name ?? "tool"} input={undefined} result={e} live={false} />;
    case "turn_end":
      return (
        <>
          {!spoke && e.result && <Markdown text={e.result} className="chat-assistant selectable" actions={actions} />}
          <TurnEnd entry={e} />
        </>
      );
    case "notice": {
      const result = workerNotice(e.text);
      if (result) return <div className="chat-worker-result">
        <strong>{result.heading}</strong>
        {result.body && <div>{result.body}</div>}
      </div>;
      return <div className="chat-notice">{e.text}</div>;
    }
    case "message_unsent":
      return null;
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
      {typeof cost === "number" && <span className="faint" title={COST_NOTE}>· {cost > 0 && cost < 0.01 ? "<$0.01" : `$${cost.toFixed(2)}`} est.</span>}
      {e.error && <span className="muted ellipsis selectable" title={e.error}>· {e.error}</span>}
    </div>
  );
}

type ShellEnd = Extract<ChatEntry, { kind: "shell_end" }>;
interface ShellState {
  agent?: boolean;
  id: number;
  /** Null when its start is outside the loaded history. */
  command: string | null;
  cwd: string | null;
  chunks: string[];
  /** The transcript got no more of its output (Show all reads the rest). */
  capped: boolean;
  end: ShellEnd | null;
}

/** Lines of output shown before Show all. */
const SHELL_LINES = 200;

/** A finished command's result in a line or two: how its output starts, or
 * how it ends when it failed. Null when the output is that short anyway. */
function shellBrief(text: string, ok: boolean, more: boolean): string | null {
  const lines = text.split("\n").filter((l) => l.trim());
  if (!more && lines.length <= 3 && text.length <= 300) return null;
  return (ok ? lines.slice(0, 1) : lines.slice(-3)).map((l) => (l.length > 160 ? `${l.slice(0, 160)}…` : l)).join("\n");
}

// A `!` command (#147), as a card marked as the person's: `$ command`, its result (Show output opens the last
// lines, and Show all reads everything), Stop while it runs, and how it ended.
function ShellRow(props: {
  shell: ShellState; running: boolean; source: ChatSource<ChatStatus>; actions: CodeActions; setError: (error: string | null) => void;
}) {
  const { shell: s, running, source, actions, setError } = props;
  const [all, setAll] = useState<ShellOutput | null>(null);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState<"stop" | "all" | null>(null);
  const streamed = s.chunks.join("");
  const lines = streamed.replace(/\n$/, "").split("\n");
  const cut = lines.length > SHELL_LINES;
  let text = cut ? lines.slice(-SHELL_LINES).join("\n") : lines.join("\n");
  if (s.end?.tail) text += `${text ? "\n" : ""}…\n${s.end.tail.replace(/\n$/, "")}`;
  const more = cut || s.capped || !!s.end?.tail;
  const stop = async () => {
    if (!source.runStop) return;
    setBusy("stop");
    setError(null);
    try { await source.runStop(s.id); } catch (err) { setError(errorText(err)); } finally { setBusy(null); }
  };
  const showAll = async () => {
    if (all) { setAll(null); return; }
    if (!source.runOutput) return;
    setBusy("all");
    setError(null);
    try { setAll(await source.runOutput(s.id)); } catch (err) { setError(errorText(err)); } finally { setBusy(null); }
  };
  const how = running ? null : !s.end ? "ended" : s.end.stopped ? "stopped" : s.end.exit_code === null ? "ended" : `exit ${s.end.exit_code}`;
  const brief = running ? null : shellBrief(how === "exit 0" && streamed ? streamed : text, how === "exit 0", more);
  const folded = brief !== null && !open;
  const shown = folded ? brief : all ? (all.truncated ? "… (earlier output cut)\n" : "") + all.output.replace(/\n$/, "") : text;
  return (
    <div className="chat-shell">
      <div className="chat-shell-head">
        <span className="chat-shell-label small-text">{s.agent ? (running ? "GPT is running" : "GPT ran") : (running ? "You're running" : "You ran")}</span>
        <span className="grow" />
        {running ? <span className="faint small-text row"><Spinner /> running</span> : (
          <span className={`small-text ${how === "exit 0" ? "faint" : ""}`}>
            {how}{s.end ? <span className="faint"> · {duration(s.end.duration_ms)}</span> : null}
          </span>
        )}
        {brief !== null && (
          <button type="button" className="btn ghost small" aria-expanded={open} onClick={() => setOpen(!open)}>
            {open ? "Hide output" : "Show output"}
          </button>
        )}
        {running && source.runStop && (
          <button type="button" className="btn ghost small" disabled={busy === "stop"} onClick={() => void stop()}>Stop</button>
        )}
        {!running && !s.agent && s.command && actions.run && (
          <button type="button" className="btn ghost small" title={actions.runOn ? `Run it again on ${actions.runOn}` : "Run it again"} onClick={() => actions.run!(s.command!)}>Run again</button>
        )}
        {!s.agent && s.command && actions.openInTerminal && (
          <button type="button" className="btn ghost small" title="Open your terminal here and run it there (best for servers)"
            onClick={() => actions.openInTerminal!(s.command!)}>Open in Terminal</button>
        )}
      </div>
      <div className="mono chat-shell-command" title={s.cwd ? `In ${s.cwd}` : undefined}>
        <span className="chat-shell-prompt">$</span>
        <span className="selectable">{s.command ?? `command ${s.id}`}</span>
      </div>
      {(shown || running) && <pre className={`log selectable chat-shell-output ${folded ? "brief" : ""}`}>{shown || " "}</pre>}
      {!folded && (more || all) && source.runOutput && (
        <div className="chat-shell-foot small-text">
          {more && !all && <span className="faint">Showing the end of its output. </span>}
          <button type="button" className="btn ghost small" disabled={busy === "all"} onClick={() => void showAll()}>
            {all ? "Show less" : "Show all"}
          </button>
        </div>
      )}
      {s.end?.note && <div className="faint small-text">{s.end.note}</div>}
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

/** One stable disclosure per turn, even with interleaved calls and events. */
function WorkGroup(props: {
  repo: string; go: Go; activity: Activity; results: Map<string, ResultEntry>; live: boolean;
}) {
  const { repo, go, activity: { calls, events, quiet }, results, live } = props;
  const [open, setOpen] = useState(false);
  const done = calls.filter((c) => results.has(callKey(c))).length;
  const labels = [];
  if (events.length) labels.push(`${events.length} event${events.length === 1 ? "" : "s"}${quiet ? " handled quietly" : ""}`);
  if (calls.length) labels.push(`${live ? done + "/" : ""}${calls.length} tool call${calls.length === 1 ? "" : "s"}`);
  return (
    <div className={`chat-tool ${open ? "open" : ""}`}>
      <button type="button" aria-expanded={open} className="chat-tool-head muted" onClick={() => setOpen(!open)}
        style={{ width: "100%", border: 0, background: "transparent" }}>
        {live && done < calls.length && <Spinner />}
        Activity · {labels.join(" · ")}
        <span className="faint caret" aria-hidden>{open ? "▾" : "▸"}</span>
      </button>
      {open && (
        <div className="chat-work-body">
          {events.map((e) => (
            <div key={e.seq} className="chat-event"><EventText text={e.text} general={isGeneral(repo)} /></div>
          ))}
          {calls.map((c) => (
            <ToolRow key={c.seq} repo={repo} go={go} name={c.name} input={c.input} result={results.get(callKey(c))} live={live} />
          ))}
          {quiet && <TurnEnd entry={quiet} />}
        </div>
      )}
    </div>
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
      <div className="chat-tool-head" title={toolName(name)}>
        <button type="button" className="btn ghost small" aria-expanded={open} onClick={() => setOpen(!open)}
          style={{ display: "flex", gap: 7, alignItems: "center", minWidth: 0 }}>
          {mark}
          <span className={act.pons ? "" : "muted"}>{act.verb}</span>
          {act.object && <span className="mono ellipsis chat-tool-object">{act.object}</span>}
          <span className="faint caret" aria-hidden>{open ? "▾" : "▸"}</span>
        </button>
        {act.links.map((l, i) => <LinkChip key={i} link={l} go={go} />)}
        <span className="grow" />
        {result?.is_error && <span className="faint small-text">error</span>}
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
