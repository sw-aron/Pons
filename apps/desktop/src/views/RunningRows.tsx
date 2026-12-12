// What the chat is running right now, by the composer (#247, L136 part 2b):
// one row per command with its elapsed time ticking, and on background
// commands a Stop button that asks Claude Code to stop just that one
// (`chat_task_stop`); the turn carries on. Which rows there are, and what
// Stop shows, is decided in ../runningRules.ts.

import { useEffect, useMemo, useRef, useState } from "react";
import type { ChatEntry, ChatStatus } from "../api";
import { errorText } from "../api";
import {
  askStop, hostSkew, nextAsked, rowElapsed, runningRows, stopFailed, stopState, type Asked, type RunningRow,
} from "../runningRules";

export function RunningRows({ status, entries, onStop, onStopAll, setError }: {
  status: ChatStatus | null;
  entries: ChatEntry[];
  /** Stop one command by its task id; none: the rows only show. */
  onStop?: (id: string) => Promise<unknown>;
  /** Stop every background task (closes the chat's process; asks first). */
  onStopAll?: () => Promise<unknown>;
  setError: (error: string | null) => void;
}) {
  const rows = useMemo(() => runningRows(status, entries), [status, entries]);
  // How far the chat's computer's clock is ahead, as of its last status.
  const skew = useRef(0);
  useEffect(() => { skew.current = hostSkew(status?.host_now, Date.now()); }, [status]);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!rows.length) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [rows.length]);
  // Stops clicked here: "Stopping…" until the task ends or the stop is given up.
  const [asked, setAsked] = useState<Asked>({});
  useEffect(() => { setAsked((a) => nextAsked(a, rows, Date.now())); }, [rows, now]);
  if (!rows.length) return null;
  const stop = async (row: RunningRow) => {
    if (!onStop || !row.stopId) return;
    const id = row.stopId;
    setError(null);
    setAsked((a) => askStop(a, id, Date.now()));
    try { await onStop(id); } catch (err) {
      setAsked((a) => stopFailed(a, id));
      setError(errorText(err));
    }
  };
  const background = rows.filter((r) => r.where === "background").length;
  return (
    <div className="chat-running" aria-label="Running commands">
      {rows.map((row) => {
        const state = stopState(row, asked);
        const stopping = state === "stopping";
        return (
          <div key={row.key} className="chat-running-row">
            <span className={`chat-running-dot${stopping ? " stopping" : ""}`} aria-hidden />
            <span className="faint small-text chat-running-where">{row.where === "background" ? "Background" : "Running"}</span>
            <code className="grow ellipsis chat-running-text" title={row.full}>{row.text}</code>
            <span className="faint small-text chat-running-time" title="How long it has been running">
              {rowElapsed(row, now, skew.current)}
            </span>
            {onStop && state !== "none" ? (
              <button className="btn ghost small" disabled={stopping} onClick={() => void stop(row)}
                title="Ask Claude Code to stop this command; the chat carries on">
                {stopping ? "Stopping…" : "Stop"}
              </button>
            ) : (
              <span className="chat-running-nostop" />
            )}
          </div>
        );
      })}
      {onStopAll && (background > 1 || (background > 0 && !onStop)) && (
        <div className="chat-running-row end">
          <button className="btn ghost small"
            onClick={() => { setError(null); onStopAll().catch((err) => setError(errorText(err))); }}
            title="Stop every background task: closes the chat's Claude Code process; your next message picks up the same conversation">
            {background > 1 ? "Stop all background tasks" : "Stop the background task"}
          </button>
        </div>
      )}
    </div>
  );
}
