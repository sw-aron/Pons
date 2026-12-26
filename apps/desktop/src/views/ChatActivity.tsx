import { ProjectWorkers } from "./ProjectWorkers";
import { useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { duration, type ChatEntry } from "../api";
import { chatActivity } from "../chatActivity";
import { ExternalLink } from "../ui";

export function ActivityLayout({ project, workerThread, chat, entries, unsent, children }: {
  project?: string; workerThread?: string; chat: string; entries: ChatEntry[]; unsent: ReadonlySet<number>; children: ReactNode;
}) {
  const preference = `pons.chat.activity:${chat}`;
  const [open, setOpen] = useState(() => {
    try { return localStorage.getItem(preference) === "open"; } catch { return false; }
  });
  const [narrow, setNarrow] = useState(false);
  const host = useRef<HTMLDivElement>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const sheet = useRef<HTMLDialogElement>(null);
  const id = useId();
  useLayoutEffect(() => {
    const parent = host.current!;
    const resize = () => setNarrow(parent.clientWidth < 850);
    resize();
    const observer = new ResizeObserver(resize);
    observer.observe(parent);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    const dialog = sheet.current;
    if (open && narrow && dialog) {
      dialog.showModal();
      return () => dialog.close();
    }
  }, [open, narrow]);

  function change(next: boolean) {
    setOpen(next);
    try { localStorage.setItem(preference, next ? "open" : "closed"); } catch { /* session only */ }
    if (!next) {
      sheet.current?.close();
      toggle.current?.focus();
    }
  }
  const panel = open && (
    <ActivityPanel project={project} workerThread={workerThread} entries={entries} unsent={unsent} close={() => change(false)} />
  );
  return (
    <div ref={host} className="activity-layout">
      <div className="activity-conversation">
        <div className="activity-toolbar">
          <button type="button" ref={toggle} className="btn ghost small" aria-expanded={open}
            aria-controls={open ? id : undefined} onClick={() => change(!open)}>
            <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true" stroke="currentColor" fill="none">
              <rect x="1.5" y="2.5" width="13" height="11" rx="2" /><path d="M10 3v10" />
            </svg>
            Activity
          </button>
        </div>
        {children}
      </div>
      {open && (narrow
        ? <dialog ref={sheet} id={id} aria-label="Chat activity" className="activity-panel"
            onCancel={(e) => { e.preventDefault(); change(false); }}>{panel}</dialog>
        : <aside id={id} aria-label="Chat activity" className="activity-panel"
            onKeyDown={(e) => { if (e.key === "Escape") change(false); }}>{panel}</aside>)}
    </div>
  );
}

function ActivityPanel({ project, workerThread, entries, unsent, close }: { project?: string; workerThread?: string; entries: ChatEntry[]; unsent: ReadonlySet<number>; close: () => void }) {
  const { updates, workers, checks, sources } = useMemo(() => chatActivity(entries, unsent), [entries, unsent]);
  const counts = new Map<string, number>();
  for (const w of workers) counts.set(w.state, (counts.get(w.state) ?? 0) + 1);
  return (
    <>
      <div className="activity-heading row">
        <h3 className="grow">Activity</h3>
        <button type="button" className="btn ghost small" onClick={close}>Close activity</button>
      </div>
      {workerThread ? <ProjectWorkers key={workerThread} threadId={workerThread} /> :
        project && <ProjectWorkers key={project} project={project} />}
      {!updates.size && !workers.length && !checks.size && !sources.length &&
        <p className="muted">Updates and sources will appear here as this chat progresses.</p>}
      {[...updates].map(([label, group]) => (
        <section key={label}>
          <h4>{label}</h4>
          {group.slice().reverse().map((e) => (
            <details key={e.seq}>
              <summary>
                <time className="muted small-text" dateTime={new Date(e.ts).toISOString()}>
                  {new Date(e.ts).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}
                </time>
                <span className="ellipsis">{e.text.split("\n").find((line) => line.trim() && !line.endsWith(":")) ?? e.text}</span>
              </summary>
              <div className="selectable">{e.text}</div>
            </details>
          ))}
        </section>
      ))}
      {workers.length > 0 && (
        <section>
          <h4>Agents · {workers.length}</h4>
          <p className="muted small-text">
            Last reported · {[...counts].map(([state, count]) => `${count} ${state.toLowerCase()}`).join(" · ")}
          </p>
          {workers.map((w) => (
            <div key={w.seq}>
              <b>{w.lane}</b> · {w.state}{w.model && ` · ${w.model}`}{w.duration !== undefined && ` · ${duration(w.duration)}`}
              {w.log && <details><summary>Recorded log</summary><pre className="selectable">{w.log}</pre></details>}
            </div>
          ))}
        </section>
      )}
      {checks.size > 0 && <section><h4>Project checks</h4>
        {[...checks].map(([lane, state]) => <div key={lane}>{lane} · {state}</div>)}
      </section>}
      {sources.length > 0 && <section><h4>Sources · {sources.length}</h4>
        <ul>{sources.map((item, i) => <li key={i} className="selectable">
          {item.url ? <ExternalLink url={item.url}>{item.label}</ExternalLink> : item.label}
        </li>)}</ul>
      </section>}
    </>
  );
}
