// Issues: the repo's issues (kept locally, synced both ways with GitHub).
// List and filter, open one to comment, close or reopen, start work on it.

import { useEffect, useMemo, useState } from "react";
import { api, actorLabel, isAgent, splitList, timeAgo, type Issue, type IssueState, type IssueSyncOutcome } from "../api";
import type { Go } from "../App";
import { useRepoMachine } from "../machines";
import { confirmDialog, Empty, ErrorBox, ExternalLink, Spinner, useAction, usePoll } from "../ui";

/** How often the open Issues tab syncs with GitHub on its own. */
const AUTO_SYNC_MS = 3 * 60 * 1000;

export function IssuesTab({ repo, go }: { repo: string; go: Go }) {
  const [state, setState] = useState<IssueState | "all">("open");
  const [label, setLabel] = useState("");
  const [milestone, setMilestone] = useState("");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const issues = usePoll(
    () => api.issues(repo, state === "all" ? null : state, label || null, milestone || null),
    [repo, state, label, milestone],
    15000,
  );
  // Every label and milestone, for the filters.
  const all = usePoll(() => api.issues(repo, null), [repo], 60000);
  const sync = useAction();
  // Syncing with GitHub is the other computer's own (L117); its issues are shown as they are there.
  const machine = useRepoMachine(repo);
  const elsewhere = machine !== null;
  const [synced, setSynced] = useState<IssueSyncOutcome | null>(null);

  const labels = useMemo(() => [...new Set((all.data ?? []).flatMap((i) => i.labels))].sort(), [all.data]);
  const milestones = useMemo(() => [...new Set((all.data ?? []).map((i) => i.milestone).filter((m): m is string => !!m))].sort(), [all.data]);
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (issues.data ?? []).filter((i) => !q || `${i.key} ${i.title} ${i.body}`.toLowerCase().includes(q));
  }, [issues.data, query]);
  const pending = (all.data ?? []).filter((i) => i.pending_sync).length;

  const doSync = () =>
    sync.run("sync", async () => {
      setSynced(null);
      setSynced(await api.issueSync(repo));
      await Promise.all([issues.reload(), all.reload()]);
    });
  const reload = async () => { await Promise.all([issues.reload(), all.reload()]); };

  // Keep in step with GitHub without a click: sync quietly when the tab opens
  // and every few minutes while it's open. Only problems are shown.
  const [autoSyncing, setAutoSyncing] = useState(false);
  const [autoError, setAutoError] = useState<string | null>(null);
  useEffect(() => {
    if (elsewhere) return;
    let live = true;
    const quiet = async () => {
      if (!live || document.hidden) return;
      setAutoSyncing(true);
      try {
        const out = await api.issueSync(repo);
        if (!live) return;
        setAutoError(out.errors.length ? out.errors.join("; ") : null);
        await Promise.all([issues.reload(), all.reload()]);
      } catch (e) {
        if (live) setAutoError(e instanceof Error ? e.message : String(e));
      } finally {
        if (live) setAutoSyncing(false);
      }
    };
    void quiet();
    const timer = window.setInterval(() => void quiet(), AUTO_SYNC_MS);
    return () => { live = false; window.clearInterval(timer); };
  }, [repo, elsewhere]); // eslint-disable-line react-hooks/exhaustive-deps

  if (selected) {
    return <IssueDetail repo={repo} issue={selected} go={go} onBack={() => { setSelected(null); void reload(); }} />;
  }

  return (
    <div className="page">
      <div className="row wrap" style={{ marginBottom: 12 }}>
        <div className="tabs">
          {(["open", "closed", "all"] as const).map((s) => (
            <button key={s} className={`tab ${state === s ? "active" : ""}`} onClick={() => setState(s)}>
              {s[0].toUpperCase() + s.slice(1)}
            </button>
          ))}
        </div>
        <select className="select" style={{ width: 150 }} value={label} onChange={(e) => setLabel(e.target.value)}>
          <option value="">Any label</option>
          {labels.map((l) => <option key={l} value={l}>{l}</option>)}
        </select>
        <select className="select" style={{ width: 150 }} value={milestone} onChange={(e) => setMilestone(e.target.value)}>
          <option value="">Any milestone</option>
          {milestones.map((m) => <option key={m} value={m}>{m}</option>)}
        </select>
        <input className="input" style={{ width: 180 }} placeholder="Search" value={query} onChange={(e) => setQuery(e.target.value)} />
        <span className="grow" />
        {machine ? pending > 0 && <span className="faint small-text">{pending} to send. Sync on {machine.name}.</span> : <button className="btn small" disabled={!!sync.busy} onClick={() => void doSync()}
          title="Pull from and push to GitHub Issues (uses your gh login)">
          {sync.busy || autoSyncing ? <Spinner /> : null} Sync with GitHub{pending ? ` (${pending} to send)` : ""}
        </button>}
        <button className="btn primary small" onClick={() => setCreating(true)}>New issue</button>
      </div>

      {sync.busy && <div className="banner acc small-text" style={{ marginBottom: 10 }}><Spinner /> Syncing with GitHub…</div>}
      <ErrorBox error={sync.error} />
      {autoError && !sync.busy && !synced && (
        <div className="banner small-text" style={{ marginBottom: 10 }}>
          <div className="grow">Couldn't sync with GitHub: {autoError}</div>
          <button className="icon-btn" onClick={() => setAutoError(null)}>✕</button>
        </div>
      )}
      {synced && (
        <div className={`banner ${synced.errors.length ? "" : "acc"} small-text`} style={{ marginBottom: 10 }}>
          <div className="grow">
            <b>Synced with {synced.github_repo}</b>: {synced.pulled_new} new, {synced.pulled_updated} updated from GitHub;{" "}
            {synced.created.length} created, {synced.pushed_updated} edits and {synced.pushed_comments} comments sent.
            {synced.errors.length > 0 && <ul>{synced.errors.map((e) => <li key={e}>{e}</li>)}</ul>}
          </div>
          <button className="icon-btn" onClick={() => setSynced(null)}>✕</button>
        </div>
      )}

      {creating && <NewIssue repo={repo} onDone={(created) => { setCreating(false); void reload(); if (created) setSelected(created); }} />}

      <ErrorBox error={issues.error} />
      {!issues.data && !issues.error && <Spinner />}
      {issues.data && shown.length === 0 && (
        <Empty title={state === "open" ? "No open issues" : "No issues"}>
          <p>Issues live in the repo, work offline, and sync both ways with GitHub. Agents can pick them up too.</p>
        </Empty>
      )}
      {shown.length > 0 && (
        <div className="list">
          {shown.map((i) => (
            <div className="list-row clickable" key={i.id} onClick={() => setSelected(i.key)} style={{ alignItems: "flex-start" }}>
              <span className={`dot ${i.state === "open" ? "acc" : ""}`} style={{ marginTop: 6 }} />
              <div className="grow">
                <div className="row wrap" style={{ gap: 6 }}>
                  <span style={{ fontWeight: 500 }}>{i.title}</span>
                  {i.labels.map((l) => <span key={l} className="chip">{l}</span>)}
                </div>
                <div className="faint small-text" style={{ marginTop: 3 }}>
                  <span className="mono">{i.key}</span> · opened {timeAgo(i.created_at)} by {actorLabel(i.author)}
                  {i.milestone ? ` · ${i.milestone}` : ""}
                  {i.assignee ? ` · ${i.assignee}` : ""}
                  {i.comments.length ? ` · ${i.comments.length} comments` : ""}
                </div>
              </div>
              {i.pending_sync && <span className="chip" title="Local changes GitHub doesn't have yet">not synced</span>}
              {i.state === "closed" && <span className="chip">closed</span>}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function NewIssue({ repo, onDone }: { repo: string; onDone: (created: string | null) => void }) {
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [labels, setLabels] = useState("");
  const [milestone, setMilestone] = useState("");
  const [assignee, setAssignee] = useState("");
  const action = useAction();
  const submit = () =>
    action.run("create", async () => {
      if (!title.trim()) throw "Give the issue a title.";
      const issue = await api.issueNew(repo, title.trim(), body, splitList(labels), milestone.trim() || null, assignee.trim() || null);
      onDone(issue.key);
    });
  return (
    <div className="card" style={{ marginBottom: 14 }}>
      <div className="card-head"><span className="grow">New issue</span><button className="icon-btn" onClick={() => onDone(null)}>✕</button></div>
      <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
        <input className="input" autoFocus placeholder="Title" value={title} onChange={(e) => setTitle(e.target.value)} />
        <textarea className="textarea" rows={5} placeholder="What and why (Markdown)" value={body} onChange={(e) => setBody(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void submit(); }} />
        <div className="row wrap" style={{ gap: 10 }}>
          <label className="field grow"><span>Labels <span className="faint">(comma separated)</span></span>
            <input className="input" value={labels} onChange={(e) => setLabels(e.target.value)} placeholder="type: bug, P2: medium" /></label>
          <label className="field" style={{ width: 160 }}><span>Milestone</span>
            <input className="input" value={milestone} onChange={(e) => setMilestone(e.target.value)} /></label>
          <label className="field" style={{ width: 140 }}><span>Assignee</span>
            <input className="input" value={assignee} onChange={(e) => setAssignee(e.target.value)} /></label>
        </div>
        <ErrorBox error={action.error} />
        <div className="row" style={{ justifyContent: "flex-end" }}>
          <span className="grow faint small-text">Created locally; “Sync with GitHub” sends it.</span>
          <button className="btn small" onClick={() => onDone(null)}>Cancel</button>
          <button className="btn primary small" disabled={!!action.busy} onClick={() => void submit()}>
            {action.busy && <Spinner />} Create issue
          </button>
        </div>
      </div>
    </div>
  );
}

function IssueDetail({ repo, issue, go, onBack }: { repo: string; issue: string; go: Go; onBack: () => void }) {
  const data = usePoll(() => api.issue(repo, issue), [repo, issue], 15000);
  const action = useAction();
  const [comment, setComment] = useState("");
  const [addLabel, setAddLabel] = useState("");
  const i: Issue | null = data.data;

  const doComment = (close: boolean) =>
    action.run(close ? "close" : "comment", async () => {
      if (comment.trim()) await api.issueComment(repo, issue, comment.trim());
      if (close) await api.issueEdit(repo, issue, { state: "closed" });
      setComment("");
      await data.reload();
    });
  const reopen = () => action.run("reopen", async () => { await api.issueEdit(repo, issue, { state: "open" }); await data.reload(); });
  const close = async () => {
    if (!comment.trim() && !(await confirmDialog(`Close ${issue} without a comment?`, "Close issue"))) return;
    void doComment(true);
  };
  const labelEdit = (add: string[], remove: string[]) =>
    action.run("labels", async () => { await api.issueEdit(repo, issue, { add_labels: add, remove_labels: remove }); setAddLabel(""); await data.reload(); });

  return (
    <div className="page">
      <button className="btn ghost small" onClick={onBack} style={{ marginBottom: 10 }}>← All issues</button>
      <ErrorBox error={data.error} />
      {!i && !data.error && <Spinner />}
      {i && (
        <>
          <h1 className="intent" style={{ marginBottom: 6 }}>
            {i.title} <span className="faint mono" style={{ fontWeight: 400 }}>{i.key}</span>
          </h1>
          <div className="meta-row">
            <span className={`chip ${i.state === "open" ? "acc" : "strong"}`}>{i.state}</span>
            {i.labels.map((l) => (
              <span key={l} className="chip">
                {l}
                <span className="chip-x" title="Remove label" onClick={() => void labelEdit([], [l])}>✕</span>
              </span>
            ))}
            <input className="input chip-input" placeholder="+ label" value={addLabel} onChange={(e) => setAddLabel(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Enter" && addLabel.trim()) void labelEdit([addLabel.trim()], []); }} />
            {i.milestone && <span className="chip">{i.milestone}</span>}
            {i.assignee && <span className="chip">@{i.assignee}</span>}
            {i.pending_sync && <span className="chip">not synced</span>}
            {i.url && <ExternalLink url={i.url} className="chip">Open on GitHub ↗</ExternalLink>}
            <span className="faint small-text">opened {timeAgo(i.created_at)} by {actorLabel(i.author)}</span>
            <span className="grow" />
            {i.state === "open" && (
              <button className="btn primary small" onClick={() => go({ kind: "new", repo, issue: i.key })}>Start work on this</button>
            )}
          </div>

          <div className="card" style={{ marginTop: 16 }}>
            <div className="card-body note-text">{i.body || <span className="faint">No description.</span>}</div>
          </div>

          {i.comments.map((c) => (
            <div className="card" key={c.id}>
              <div className="card-head" style={{ fontWeight: 400 }}>
                <span className={isAgent(c.author) ? "acc-text" : ""} style={{ fontWeight: 600 }}>{actorLabel(c.author)}</span>
                <span className="faint grow">{timeAgo(c.created_at)}</span>
                {!c.url && <span className="chip">not synced</span>}
                {c.url && <ExternalLink url={c.url} className="faint small-text">↗</ExternalLink>}
              </div>
              <div className="card-body note-text">{c.body}</div>
            </div>
          ))}

          <div className="card" style={{ marginTop: 16 }}>
            <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
              <textarea className="textarea" rows={3} placeholder="Leave a comment" value={comment} onChange={(e) => setComment(e.target.value)}
                onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && comment.trim()) void doComment(false); }} />
              <ErrorBox error={action.error} />
              <div className="row" style={{ justifyContent: "flex-end" }}>
                {i.state === "open" ? (
                  <button className="btn small" disabled={!!action.busy} onClick={() => void close()}>
                    {action.busy === "close" && <Spinner />} {comment.trim() ? "Comment & close" : "Close issue"}
                  </button>
                ) : (
                  <button className="btn small" disabled={!!action.busy} onClick={() => void reopen()}>
                    {action.busy === "reopen" && <Spinner />} Reopen
                  </button>
                )}
                <button className="btn primary small" disabled={!comment.trim() || !!action.busy} onClick={() => void doComment(false)}
                  title={comment.trim() ? undefined : "Write a comment first"}>
                  {action.busy === "comment" && <Spinner />} Comment
                </button>
              </div>
            </div>
          </div>
        </>
      )}
    </div>
  );
}
