// Lane previews in the app: start or stop a lane's dev server, open it in the
// browser, see its status and recent logs (PreviewPanel, in the lane view);
// and the previews running in a repo (RunningPreviews, in the repo view).

import { useState } from "react";
import { api, timeAgo } from "../api";
import type { Go } from "../App";
import { isRemote } from "../machineRoute";
import { useRepoMachine } from "../machines";
import { isWebUrl, previewApi, type Preview } from "../previews";
import { ErrorBox, ExternalLink, Spinner, StatusMark, useAction, usePoll } from "../ui";

function stateText(p: Preview): string {
  if (p.running) return p.ready ? "running" : "starting";
  if (p.exit_code === 143 || p.exit_code === null) return "stopped";
  return `exited with ${p.exit_code}`;
}

export function PreviewPanel({ repo, lane }: { repo: string; lane: string }) {
  const machine = useRepoMachine(repo);
  // Its dev server would only answer on that computer.
  if (machine) return <div className="faint small-text" style={{ marginTop: 16 }}>Previews of this lane run on {machine.name}.</div>;
  return <LanePreview repo={repo} lane={lane} />;
}

function LanePreview({ repo, lane }: { repo: string; lane: string }) {
  const [tick, setTick] = useState(0);
  const status = usePoll(() => previewApi.status(repo, lane), [repo, lane, tick], 5000);
  const [showLogs, setShowLogs] = useState(false);
  const [custom, setCustom] = useState<string | null>(null);
  const action = useAction();
  const p = status.data?.preview ?? null;
  const running = !!p?.running;
  const logs = usePoll(
    () => (showLogs && p ? previewApi.logs(repo, lane) : Promise.resolve(null)),
    [repo, lane, showLogs, p?.started_at],
    showLogs && running ? 2000 : 0,
  );
  const plan = status.data?.plan ?? null;
  const planError = status.data?.plan_error ?? null;

  const start = () =>
    action.run("start", async () => {
      await previewApi.start(repo, lane, custom?.trim() || null);
      setCustom(null);
      setTick((t) => t + 1);
    });
  const stop = () =>
    action.run("stop", async () => {
      await previewApi.stop(repo, lane);
      setTick((t) => t + 1);
    });

  const canStart = !running && (!!plan || !!custom?.trim());
  return (
    <div className="card" style={{ marginTop: 16 }} data-tour="preview">
      <div className="card-head">
        {running ? <span className="dot pulse" /> : p ? <StatusMark status={p.exit_code === 143 || p.exit_code === null ? "none" : "fail"} /> : <span className="dot" />}
        <span className="grow">
          Preview{" "}
          {p ? (
            <>
              {stateText(p)}
              {running && isWebUrl(p.url) && (
                <> at <ExternalLink url={p.url} className="mono">{p.url}</ExternalLink></>
              )}
              <span className="faint" style={{ fontWeight: 400 }}> · started {timeAgo(p.started_at)}{p.sandboxed ? " · in the sandbox" : ""}</span>
            </>
          ) : (
            <span className="faint" style={{ fontWeight: 400 }}>· run this lane's dev server on its own port</span>
          )}
        </span>
        {running ? (
          <>
            {isWebUrl(p!.url) && (
              <button className="btn primary small" onClick={() => void api.openUrl(p!.url)}>Open</button>
            )}
            <button className="btn small" disabled={!!action.busy} onClick={() => void stop()}>
              {action.busy === "stop" && <Spinner />} Stop
            </button>
          </>
        ) : (
          <button className="btn small" disabled={!!action.busy || !canStart} onClick={() => void start()}
            title={plan ? `Runs: ${plan.command}` : planError ?? undefined}>
            {action.busy === "start" && <Spinner />} {p ? "Restart" : "Start preview"}
          </button>
        )}
        {p && (
          <button className="btn ghost small" onClick={() => setShowLogs(!showLogs)}>{showLogs ? "Hide logs" : "Logs"}</button>
        )}
      </div>

      {!running && (
        <div className="small-text" style={{ padding: "8px 12px" }}>
          {custom === null ? (
            <>
              {plan ? (
                <span className="faint">
                  Runs <span className="mono">{plan.command}</span> from {plan.source}, port in <span className="mono">${plan.port_env}</span>.
                </span>
              ) : (
                <span className="faint">{planError ?? "Loading…"}</span>
              )}{" "}
              <button className="btn ghost small" onClick={() => setCustom(plan?.command ?? "")}>Use another command</button>
            </>
          ) : (
            <div className="row">
              <input
                className="input mono"
                autoFocus
                value={custom}
                onChange={(e) => setCustom(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && custom.trim()) void start();
                  if (e.key === "Escape") setCustom(null);
                }}
                placeholder="npm run dev -- --port $PORT"
              />
              <button className="btn ghost small" onClick={() => setCustom(null)}>Cancel</button>
            </div>
          )}
        </div>
      )}
      {action.busy === "start" && (
        <div className="faint small-text" style={{ padding: "0 12px 8px" }}>Waiting for the server to answer…</div>
      )}

      {showLogs && p && (
        <pre className="log mono">
          {logs.data ? (logs.data.truncated ? "…\n" : "") + (logs.data.output || "No output yet.") : logs.error ?? "Loading…"}
        </pre>
      )}
      <ErrorBox error={action.error ?? (status.data ? null : status.error)} />
    </div>
  );
}

/** Previews running in a repo, as links; nothing when none are. */
export function RunningPreviews({ repo, go }: { repo: string; go: Go }) {
  const list = usePoll(() => (isRemote(repo) ? Promise.resolve([]) : previewApi.list(repo)), [repo], 8000);
  const running = (list.data ?? []).filter((p) => p.running);
  if (running.length === 0) return null;
  return (
    <div className="meta-row" style={{ padding: "6px 16px" }}>
      <span className="faint small-text">Previews:</span>
      {running.map((p) => (
        <span className="chip acc" key={p.lane}>
          <span className="dot pulse" style={{ marginRight: 6 }} />
          <a href="#" onClick={(e) => { e.preventDefault(); go({ kind: "lane", repo, lane: p.lane }); }}>{p.lane}</a>
          {isWebUrl(p.url) && (
            <>
              {" · "}
              <ExternalLink url={p.url} className="mono">:{p.port}</ExternalLink>
            </>
          )}
        </span>
      ))}
    </div>
  );
}
