import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { Go, Route } from "../App";
import { api, errorText, GENERAL_CHAT, type RepoEntry } from "../api";
import { PlusIcon } from "../icons";
import { matchesSearch } from "../sidebarAdd";
import { acknowledge, newBrief, requestKey, type Conversation } from "../threadRules";
import { confirmDialog, ErrorBox } from "../ui";
import { ChatPanel, type ChatSource } from "./ChatPanel";
import { threadPolling, threadTimings } from "../threadPolling";
import { TopBar } from "./LaneView";

const readSeq = new Map<string, number>();

export function NewChat({ created, route }: { created: (thread: Conversation) => void; route: Route | null }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const current = useRef(route);
  current.current = route;
  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const request_id = await requestKey("new", "");
      const result = await api.thread({ op: "create", request_id });
      acknowledge("new", request_id);
      if (current.current === route) created(result);
    } catch (e) { setError(errorText(e)); }
    finally { setBusy(false); }
  };
  return (
    <div className="thread-new">
      <button type="button" className="side-item repo-row" disabled={busy} onClick={create}>
        <span className="side-icon"><PlusIcon /></span>New Chat
      </button>
      <ErrorBox error={error} />
    </div>
  );
}

export function ConversationRows({ threads, route, query, go }: {
  threads: Conversation[]; query: string; route: Route | null; go: Go;
}) {
  const matches = threads.filter((t) => matchesSearch(t.title, query));
  const row = (t: Conversation) => {
    const active = route?.kind === "thread" && route.id === t.thread_id;
    const unread = !active && !t.legacy_route && (t.last_seq ?? 0) > (readSeq.get(t.thread_id) ?? 0);
    const select = () => {
      if (t.legacy_route === GENERAL_CHAT) go({ kind: "general", chat: GENERAL_CHAT });
      else if (t.legacy_route) go({ kind: "repo", repo: t.legacy_route, tab: "chat" });
      else go({ kind: "thread", id: t.thread_id });
    };
    return (
      <button type="button" key={t.thread_id} className={`side-item ${active ? "active" : ""}`} onClick={select} title={t.title}>
        <span className="grow">{t.title}</span>
        {t.held && <span className="meta" title="New operations on hold">On hold</span>}
        {t.blocked && <span className="meta" title="Waiting for you">Waiting</span>}
        {t.running && <span className="dot acc pulse" title="Running" />}
        {unread && <span className="dot acc" title="Unread" />}
      </button>
    );
  };
  if (!matches.length) return null;
  const archived = matches.filter((t) => t.archived);
  return (
    <div className="thread-list">
      <div className="side-sub small-text muted">Recents</div>
      {matches.filter((t) => !t.archived).map(row)}
      {archived.length > 0 && <details><summary className="side-sub small-text muted">Archived</summary>{archived.map(row)}</details>}
    </div>
  );
}

function OperationDetails({ thread, reload }: { thread: Conversation; reload: () => Promise<void> }) {
  const [report, setReport] = useState<Awaited<ReturnType<typeof api.threadEvidence>>>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useLayoutEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const inspect = async (op: "checkpoint" | "hold" | "release_reviewed") => {
    if (busy) return;
    setBusy(true);
    try {
      if (op === "hold" && !(await confirmDialog(
        "Place new operations in “" + thread.title + "” on hold? Active processes continue. Only the owner can release the hold.",
        "Place hold",
      ))) return;
      const cursor = report?.release;
      if (op === "release_reviewed" && (!cursor || !(await confirmDialog(
        "Release the hold in “" + thread.title + "”? This allows new requests. No work resumes automatically and pending approvals stay unanswered.",
        "Release hold",
      )))) return;
      if (!alive.current) return;
      setError(null);
      setReport(undefined);
      const next = await api.threadEvidence(thread.thread_id,
        op === "release_reviewed" ? { op, cursor: cursor! } : { op });
      setReport(next);
    } catch {
      setError("Could not verify the checkpoint. Refresh to check the current hold.");
    } finally {
      setBusy(false);
      if (op !== "checkpoint" && alive.current) void reload();
    }
  };
  return (
    <details className="small-text" onToggle={(e) => { if (e.currentTarget.open) void inspect("checkpoint"); }}>
      <summary>{thread.held ? "Operations on hold" : thread.held === null ? "Hold status unknown" : "Operation details"}</summary>
      <div style={{ maxHeight: "24vh", overflowY: "auto" }} aria-live="polite">
        {report && thread.held !== report.held && <div>Hold status differs from the chat list. Refresh to check.</div>}
        {report && <>
          <strong>{report.held ? "On hold" : "No owner hold"}</strong>
          <span className="muted"> · Checked {new Date(report.at).toLocaleString()}</span>
          {report.lines.map((line, i) => <div key={i}>{line}</div>)}
        </>}
        {report?.held && !report.release && <div>Review changed or incomplete evidence with the owner’s checkpoint tools before releasing.</div>}
        <ErrorBox error={error} />
        <div className="row">
          <button type="button" className="btn small ghost" disabled={busy} onClick={() => inspect("checkpoint")}>Refresh evidence</button>
          {report?.release && thread.held &&
            <button type="button" className="btn small" disabled={busy} onClick={() => inspect("release_reviewed")}>Release hold</button>}
          {report && !report.held && !thread.held &&
            <button type="button" className="btn small" disabled={busy} onClick={() => inspect("hold")}>Hold new operations</button>}
        </div>
      </div>
    </details>
  );
}

export function ConversationView({ thread, repos, reload, go }: {
  thread: Conversation; repos: RepoEntry[]; reload: () => Promise<void>; go: Go;
}) {
  const id = thread.thread_id;
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(thread.title);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const alive = useRef(true);
  useLayoutEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const state = useRef({ go });
  state.current = { go };
  const source = useMemo<ChatSource>(() => {
    const poll = threadPolling();
    const timings = threadTimings();
    let active = !!thread.running;
    const read = async (since?: number) => {
      const next = await api.threadOpen(id, since);
      if (next.thread.thread_id !== id) throw new Error("Unexpected conversation. Reopen the chat.");
      if (alive.current) readSeq.set(id, next.log.entries.at(-1)?.seq ?? since ?? 0);
      active = next.log.status.running || next.log.status.queued > 0;
      return next.log;
    };
    return {
      thread: { id, answered: () => {
        if (!alive.current) return;
        poll.wake();
        void reload();
      } },
      committed: timings.committed,
      open: () => read(),
      log: async ({ since }) => {
        await poll.wait(active);
        if (!alive.current) throw new Error("Conversation closed");
        return read(since);
      },
      send: async (message) => {
        const started = performance.now();
        const request_id = await requestKey(id, message);
        const brief = newBrief(message);
        if (brief) {
          const child = await api.thread({ op: "create", request_id, message: brief });
          acknowledge(id, request_id);
          await reload();
          if (alive.current) state.current.go({ kind: "thread", id: child.thread_id });
        } else {
          // The daemon resolves intent against the current authorized registry
          // in the same operation as send, including retries and handoffs.
          const receipt = await api.threadSend({ op: "send", request_id, thread_id: id, message });
          timings.acknowledged(receipt.message_id, started);
          acknowledge(id, request_id);
          active = true;
          poll.wake();
          void reload();
        }
      },
      canClearQueue: false,
      stop: async () => {
        const status = await api.threadStop(id);
        poll.wake();
        void reload();
        return status;
      },
    };
  }, [id, reload]);
  const update = async (op: "rename" | "archive" | "restore" | "connect", repo?: string) => {
    if (op === "archive" && !(await confirmDialog(
      "Move this chat to Archived? Running and queued work continues. Restore the chat to send another message.", "Archive",
    ))) return;
    setBusy(true);
    setError(null);
    try {
      await api.thread(op === "connect" ? { op, repo: repo!, thread_id: id }
        : op === "rename" ? { op, title: name, thread_id: id } : { op, thread_id: id });
      setEditing(false);
      await reload();
    } catch (e) { setError(errorText(e)); }
    finally { setBusy(false); }
  };
  useEffect(() => { if (!editing) setName(thread.title); }, [thread.title, editing]);
  return (
    <>
      <TopBar title={thread.title} tip={thread.title}>
        <button type="button" className="btn ghost small" onClick={() => setEditing(!editing)}>Rename</button>
        <button type="button" className="btn ghost small" disabled={busy}
          onClick={() => update(thread.archived ? "restore" : "archive")}>{thread.archived ? "Restore" : "Archive"}</button>
      </TopBar>
      <div className="thread-actions chat-column">
        <OperationDetails key={id} thread={thread} reload={reload} />
        {thread.origin === "discord" && (
          <details className="muted small-text">
            <summary>Started in Discord · Private replies</summary>
            Discord requests can use this conversation’s history. Only replies to those requests go back to you in Discord.
            Messages you send here stay in Pons.
          </details>
        )}
        {editing && (
          <form className="row" onSubmit={(e) => { e.preventDefault(); void update("rename"); }}>
            <input className="grow" aria-label="Chat title" autoFocus value={name} onChange={(e) => setName(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Escape") setEditing(false); }} />
            <button type="submit" className="btn small" disabled={busy || !name.trim()}>Save</button>
            <button type="button" className="btn ghost small" onClick={() => setEditing(false)}>Cancel</button>
          </form>
        )}
        {!thread.archived && !thread.repo && repos.length > 0 && (
          <select aria-label="Connect repository" value="" disabled={busy} onChange={(e) => void update("connect", e.target.value)}>
            <option value="" disabled>Connect repository</option>
            {repos.map((r) => <option key={r.path} value={r.path}>{r.name} · {r.path}</option>)}
          </select>
        )}
        {thread.repo && (
          <div className="row muted small-text">
            <span className="ellipsis" title={thread.repo}>{repos.find((r) => r.path === thread.repo)?.name ?? thread.repo}</span>
            <span>Review worker requests here. Manage workers in Activity.</span>
          </div>
        )}
        <ErrorBox error={error} />
      </div>
      <div className="content">
        <ChatPanel kind="thread" workerThread={thread.repo ? id : undefined} repo={`@thread:${id}`} reloadKey={id} draftKey={`thread:${id}`} source={source}
          go={go} noun="this chat" historyHint="Showing recent messages."
          readOnly={() => thread.archived ? "Restore this chat to continue." : null}
          empty={<div className="chat-empty"><h3>What would you like to work on?</h3></div>} />
      </div>
    </>
  );
}
