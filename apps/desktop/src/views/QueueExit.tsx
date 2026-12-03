// Queued exit (#129): while agents run, the person queues an exit; when the
// work settles, ponsd finishes (lands, the main chat updates docs and
// issues, push, deploy) or pauses (handoff notes, lanes saved to
// `pons/wip/<lane>`). This is the project's status row (under the top bar)
// with Queue exit / Cancel / Dismiss, the sidebar's short label, and the
// per-project deploy command editor opened from the project menu.

import { useEffect, useState } from "react";
import { api, errorText, type AgentRun, type ExitState } from "../api";
import { confirmDialog, usePoll } from "../ui";

const DEPLOY_EVENT = "pons:deploy-edit";

/** Open the deploy command editor for `repo` (from the project menu). */
export function openDeployEditor(repo: string) {
  window.dispatchEvent(new CustomEvent(DEPLOY_EVENT, { detail: repo }));
}

/** Ask, then queue an exit. Returns the error text, or null. */
export async function queueExit(repo: string, running: number): Promise<string | null> {
  const message = running
    ? `Queue an exit? When the ${running} running agent${running === 1 ? "" : "s"} and the main chat are done, Pons finishes ` +
      "(tests and lands finished lanes, the main chat updates docs and issues, pushes trunk, runs the deploy command if set) " +
      "or, if something can't finish, pauses (handoff notes, unfinished lanes saved to branches; nothing lands or deploys)."
    : "Queue an exit? Nothing is running, so Pons wraps up now: it finishes (lands finished lanes, docs, issues, push, " +
      "deploy if set) or pauses if something can't finish.";
  if (!(await confirmDialog(message, "Queue exit"))) return null;
  try {
    await api.exitQueue(repo);
    window.dispatchEvent(new CustomEvent("pons:exit-changed", { detail: repo }));
    return null;
  } catch (err) {
    return errorText(err);
  }
}

/** One or two words for the sidebar, or null when there's nothing to say. */
export function exitLabel(e: ExitState | null | undefined): string | null {
  if (!e) return null;
  switch (e.phase) {
    case "queued":
    case "waiting":
      return "exit queued";
    case "finishing":
      return "finishing";
    case "pausing":
      return "pausing";
    case "done":
      return e.outcome === "pause" ? "paused" : "finished";
    case "failed":
      return "exit failed";
    case "cancelled":
      return null;
  }
}

function exitTitle(e: ExitState): string {
  switch (e.phase) {
    case "queued":
      return "Exit queued";
    case "waiting":
      return e.waiting_for?.length ? `Exit queued · waiting for ${e.waiting_for.join(", ")}` : "Exit queued · settling";
    case "finishing":
      return `Finishing · ${stageText(e)}`;
    case "pausing":
      return `Pausing · ${stageText(e)}`;
    case "done":
      return e.outcome === "pause" ? "Paused" : "Finished";
    case "failed":
      return "Exit failed";
    case "cancelled":
      return "Exit cancelled";
  }
}

function stageText(e: ExitState): string {
  if (e.waiting_for?.length) return `waiting for ${e.waiting_for.join(", ")}`;
  switch (e.stage) {
    case "land": {
      const now = e.lanes?.find((l) => l.detail === "testing and landing");
      return now ? `testing and landing ${now.lane}` : "landing finished lanes";
    }
    case "wrap_up":
      return e.outcome === "pause" ? "the main chat is writing handoff notes" : "the main chat is updating docs and issues";
    case "publish":
      return e.outcome === "pause" ? "saving unfinished lanes to branches" : "pushing and deploying";
    default:
      return "starting";
  }
}

/** The project's exit row: Queue exit while agents run, the exit's state
 * while one is queued, and how it ended until it's dismissed. */
export function ExitBar({ repo, agents }: { repo: string; agents: AgentRun[] }) {
  const exit = usePoll(() => api.exitStatus(repo), [repo], 3000);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const reloadExit = exit.reload;
  useEffect(() => {
    const changed = (ev: Event) => { if ((ev as CustomEvent<string>).detail === repo) void reloadExit(); };
    window.addEventListener("pons:exit-changed", changed);
    return () => window.removeEventListener("pons:exit-changed", changed);
  }, [repo, reloadExit]);
  const running = agents.filter((a) => a.running).length;
  const e = exit.data ?? null;
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try { await f(); } catch (err) { setError(errorText(err)); }
    setBusy(false);
    exit.reload();
  };
  if (!e && running === 0 && !error) return null;
  if (!e || e.phase === "cancelled") {
    if (running === 0 && !error) return e ? <Dismissable e={e} busy={busy} onDismiss={() => void act(() => api.exitCancel(repo))} /> : null;
    return (
      <div className="exit-bar">
        <span className="dot pulse" />
        <span className="grow small-text">
          {running} agent{running === 1 ? "" : "s"} running
          {error && <span className="exit-error"> · {error}</span>}
        </span>
        <button className="btn small" disabled={busy}
          title="When running work is done, finish (land, docs, push, deploy) or pause (handoff, save lanes)"
          onClick={() => void queueExit(repo, running).then((err) => { setError(err); exit.reload(); })}>
          Queue exit
        </button>
      </div>
    );
  }
  const active = e.phase === "queued" || e.phase === "waiting" || e.phase === "finishing" || e.phase === "pausing";
  if (!active) return <Dismissable e={e} busy={busy} onDismiss={() => void act(() => api.exitCancel(repo))} />;
  const cancellable = e.phase === "queued" || e.phase === "waiting";
  return (
    <div className="exit-bar">
      <span className="dot pulse" />
      <span className="grow small-text ellipsis" title={(e.reasons ?? []).join("\n") || undefined}>
        {exitTitle(e)}
        {e.phase === "pausing" && e.reasons?.length ? <span className="faint"> · {e.reasons[0]}</span> : null}
        {error && <span className="exit-error"> · {error}</span>}
      </span>
      {cancellable && (
        <button className="btn ghost small" disabled={busy} onClick={() => void act(() => api.exitCancel(repo))}>
          Cancel exit
        </button>
      )}
    </div>
  );
}

function Dismissable({ e, busy, onDismiss }: { e: ExitState; busy: boolean; onDismiss: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="exit-bar done">
      <div className="row">
        <span className={e.phase === "failed" ? "dot" : "dot acc"} />
        <span className="grow small-text ellipsis" title={e.summary ?? undefined}>
          <b>{exitTitle(e)}</b>
          {e.summary && <span className="faint"> · {e.summary.replace(/^(Finished|Paused)( with problems)?\.\s*/, "")}</span>}
        </span>
        {(e.lanes?.length || e.report || e.error) ? (
          <button className="btn ghost small" onClick={() => setOpen((o) => !o)}>{open ? "Hide" : "Details"}</button>
        ) : null}
        <button className="btn ghost small" disabled={busy} onClick={onDismiss}>Dismiss</button>
      </div>
      {open && (
        <div className="exit-details small-text">
          {e.error && <div className="exit-error selectable">{e.error}</div>}
          {(e.lanes ?? []).map((l) => (
            <div key={l.lane} className="selectable">
              <span className="mono">{l.lane}</span> <span className="faint">{l.state}{l.detail ? ` · ${l.detail}` : ""}</span>
            </div>
          ))}
          {e.push && <div className="faint selectable">Remote: {e.push}</div>}
          {e.deploy && <div className="faint selectable">Deploy: {e.deploy}</div>}
        </div>
      )}
    </div>
  );
}

/** The deploy command editor (opened from the project menu): a command a
 * finished exit runs in the main checkout after pushing trunk. */
export function DeployEditor({ repo }: { repo: string }) {
  const [open, setOpen] = useState(false);
  const [value, setValue] = useState("");
  const [saved, setSaved] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const show = (ev: Event) => {
      if ((ev as CustomEvent<string>).detail !== repo) return;
      setOpen(true);
      setError(null);
      void api.deploy(repo).then((d) => { setSaved(d.command); setValue(d.command ?? ""); }).catch((err) => setError(errorText(err)));
    };
    window.addEventListener(DEPLOY_EVENT, show);
    return () => window.removeEventListener(DEPLOY_EVENT, show);
  }, [repo]);
  if (!open) return null;
  const save = async (command: string | null) => {
    setBusy(true);
    setError(null);
    try {
      const d = await api.deploySet(repo, command);
      setSaved(d.command);
      setValue(d.command ?? "");
      setOpen(false);
    } catch (err) { setError(errorText(err)); }
    setBusy(false);
  };
  return (
    <div className="exit-bar deploy-editor">
      <span className="small-text">Deploy command</span>
      <input className="input grow mono" value={value} placeholder="e.g. ./scripts/deploy.sh (empty: exits skip deploying)"
        autoFocus onChange={(ev) => setValue(ev.target.value)}
        onKeyDown={(ev) => { if (ev.key === "Enter") void save(value.trim() || null); if (ev.key === "Escape") setOpen(false); }} />
      <button className="btn small" disabled={busy || value.trim() === (saved ?? "")} onClick={() => void save(value.trim() || null)}>Save</button>
      {saved && <button className="btn ghost small" disabled={busy} onClick={() => void save(null)}>Clear</button>}
      <button className="btn ghost small" onClick={() => setOpen(false)}>Close</button>
      {error && <span className="exit-error small-text">{error}</span>}
    </div>
  );
}
