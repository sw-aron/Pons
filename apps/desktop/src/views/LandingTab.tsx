// Landing: a red trunk after a merge (#166) with the owner's revert, the
// landing queue (add, run, remove, results) and, in PR mode, publishing
// landings through pull requests. Shown at the top of Activity ›
// Landed (#91) only while there is something to do: queued or failed lanes,
// a run's results, or (in PR mode) landings to publish. Lanes are added with
// "Add to queue" on the lane.

import { useState } from "react";
import { api, short, timeAgo, type PublishOutcome, type QueueRun, type RevertOutcome, type TrunkSuspect } from "../api";
import type { Go } from "../App";
import { useRepoMachine } from "../machines";
import { confirmDialog, ErrorBox, ExternalLink, PublishChip, remoteChanged, Spinner, StatusMark, useAction, usePoll } from "../ui";

export function LandingSections({ repo, go }: { repo: string; go: Go }) {
  const machine = useRepoMachine(repo);
  return (
    <>
      {/* Looking at trunk's CI and reverting are the other computer's own (L117). */}
      {!machine && <TrunkSection repo={repo} go={go} />}
      <QueueSection repo={repo} go={go} />
      <PublishSection repo={repo} go={go} />
    </>
  );
}

// ---------- red trunk ----------

const suspectLabel = (s: TrunkSuspect) =>
  [s.lane, s.pr ? `#${s.pr}` : null].filter(Boolean).join(" ") || short(s.sha, 8);

/** Shown only while trunk is red (or a revert's result is on screen). */
function TrunkSection({ repo, go }: { repo: string; go: Go }) {
  const status = usePoll(() => api.trunkStatus(repo), [repo], 30000);
  const action = useAction();
  const [outcome, setOutcome] = useState<RevertOutcome | null>(null);
  const alert = status.data?.alert ?? null;
  if (!alert && !outcome) return null;

  const revert = (s: TrunkSuspect) =>
    action.run("revert", async () => {
      const ok = await confirmDialog(
        `Revert ${suspectLabel(s)} (${s.title || short(s.sha, 8)}) as a new landing? Pons makes a lane with its changes undone, runs the checks, lands it and publishes it.`,
        "Revert",
      );
      if (!ok) return;
      setOutcome(null);
      setOutcome(await api.trunkRevert(repo, s.sha));
      remoteChanged(repo);
      await status.reload();
    });
  const recheck = () => action.run("check", async () => { await api.trunkStatus(repo, true); await status.reload(); });

  return (
    <div className="section">
      {alert && (
        <>
          <div className="row" style={{ marginBottom: 10 }}>
            <StatusMark status="fail" />
            <div className="grow">
              <h3 className="section-title" style={{ margin: 0 }}>Trunk is red</h3>
              <div className="faint small-text">
                {alert.failed_checks.join(", ") || "Checks"} failed on {alert.remote}/{alert.trunk} at{" "}
                <span className="mono">{short(alert.head, 8)}</span> · {timeAgo(alert.at)}
              </div>
            </div>
            <button className="btn ghost small" disabled={!!action.busy} onClick={() => void recheck()} title="Look at trunk's CI on GitHub now">
              {action.busy === "check" && <Spinner />} Check again
            </button>
          </div>
          <div className="list">
            {alert.suspects.map((s) => {
              const culprit = s.sha === alert.culprit;
              const proposals = (status.data?.proposals ?? []).filter((p) => p.sha === s.sha);
              return (
                <div className="list-row" key={s.sha}>
                  <div className="grow">
                    <div className="ellipsis" style={{ fontWeight: 500 }}>
                      {culprit && <span className="chip">{alert.certain ? "culprit" : "likely culprit"}</span>} {s.title || short(s.sha, 10)}
                    </div>
                    <div className="faint small-text">
                      {s.lane ? (
                        <a onClick={() => go({ kind: "lane", repo, lane: s.lane! })}>lane {s.lane}</a>
                      ) : (
                        "not from a Pons lane"
                      )}
                      {s.pr ? ` · #${s.pr}` : ""} · <span className="mono">{short(s.sha, 10)}</span> · its checks: {s.health.replace("_", " ")}
                      {proposals.map((p) => (
                        <div key={p.by}>{p.by} proposes reverting it{p.reason ? `: ${p.reason}` : ""}</div>
                      ))}
                    </div>
                  </div>
                  <button className={`btn small ${culprit ? "primary" : ""}`} disabled={!!action.busy} onClick={() => void revert(s)}
                    title="Revert it as a new landing (tested, landed and published)">
                    {action.busy === "revert" && <Spinner />} Revert
                  </button>
                </div>
              );
            })}
          </div>
        </>
      )}
      <ErrorBox error={action.error} />
      {outcome && (
        <div className={`banner ${outcome.landed ? "acc" : ""}`} style={{ marginTop: 12 }}>
          <StatusMark status={outcome.landed ? "pass" : "fail"} />
          <div className="grow">
            <b>{outcome.landed ? `Landed the revert of ${suspectLabel(outcome.reverted)}` : `The revert of ${suspectLabel(outcome.reverted)} didn't land`}</b>
            <div className="small-text">
              <a onClick={() => go({ kind: "lane", repo, lane: outcome.lane })}>lane {outcome.lane}</a>
              {outcome.next ? ` · ${outcome.next}` : ""}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

// ---------- queue ----------

function QueueSection({ repo, go }: { repo: string; go: Go }) {
  const queue = usePoll(() => api.queue(repo), [repo], 5000);
  const lanes = usePoll(() => api.lanes(repo), [repo], 10000);
  const action = useAction();
  const machine = useRepoMachine(repo);
  const [pick, setPick] = useState("");
  const [run, setRun] = useState<QueueRun | null>(null);

  const entries = queue.data ?? [];
  const addable = (lanes.data ?? []).filter((l) => l.status === "open" && l.files.length > 0 && !entries.some((q) => q.lane === l.name && q.status === "queued"));
  const queuedCount = entries.filter((q) => q.status === "queued").length;

  const add = (lane: string) =>
    action.run("add", async () => { await api.queueAdd(repo, [lane]); setPick(""); await queue.reload(); });
  const remove = (lane: string) =>
    action.run(`rm:${lane}`, async () => { await api.queueRemove(repo, lane); await queue.reload(); });
  const runQueue = () =>
    action.run("run", async () => {
      setRun(null);
      const out = await api.queueRun(repo);
      setRun(out);
      if (out.results.some((r) => r.landed)) remoteChanged(repo);
      await Promise.all([queue.reload(), lanes.reload()]);
    });

  if (!entries.length && !run && !action.busy && !action.error && !queue.error) return null;
  return (
    <div className="section" style={{ marginTop: 0 }}>
      <div className="row" style={{ marginBottom: 10 }}>
        <div className="grow">
          <h3 className="section-title" style={{ margin: 0 }}>Landing queue</h3>
          <div className="faint small-text">Lanes land one at a time, in order: sync onto trunk, run checks, land if green.</div>
        </div>
        <select className="select" style={{ width: 200 }} value={pick} onChange={(e) => setPick(e.target.value)} disabled={!!action.busy}>
          <option value="">{addable.length ? "Add a lane…" : "No lanes with changes to add"}</option>
          {addable.map((l) => <option key={l.name} value={l.name}>{l.name}</option>)}
        </select>
        <button className="btn small" disabled={!pick || !!action.busy} onClick={() => void add(pick)}
          title={pick ? undefined : addable.length ? "Pick a lane first" : "Only open lanes with changes can be queued"}>Add</button>
        <button className="btn primary small" disabled={!queuedCount || !!action.busy || !!machine} onClick={() => void runQueue()}
          title={machine ? `Run the queue on ${machine.name}, or ask its chat` : queuedCount ? undefined : "Nothing queued to run"}>
          {action.busy === "run" && <Spinner />} Run queue{queuedCount ? ` (${queuedCount})` : ""}
        </button>
      </div>
      {action.busy === "run" && (
        <div className="banner acc small-text" style={{ marginBottom: 10 }}>
          <Spinner /> Landing queued lanes one by one. Checks run in throwaway checkouts and can take a few minutes; you can keep working.
        </div>
      )}
      <ErrorBox error={action.error ?? queue.error} />
      {queue.data && entries.length === 0 && <div className="faint">Nothing queued. Add a lane here or with “Add to queue” on a lane.</div>}
      {entries.length > 0 && (
        <div className="list">
          {entries.map((q, i) => (
            <div className="list-row clickable" key={q.lane} onClick={() => go({ kind: "lane", repo, lane: q.lane })}>
              <span className="faint small-text mono" style={{ width: 18 }}>{i + 1}</span>
              <span className="status">{q.status === "failed" ? "✕" : "·"}</span>
              <div className="grow">
                <div style={{ fontWeight: 500 }}>{q.lane}</div>
                {q.reason && <div className="small-text muted ellipsis" title={q.reason}>{q.reason}</div>}
              </div>
              <span className={`chip ${q.status === "failed" ? "strong" : "acc"}`}>{q.status}</span>
              <span className="faint small-text">{timeAgo(q.updated_at)}</span>
              {q.status === "failed" && (
                <button className="btn ghost small" disabled={!!action.busy} onClick={(e) => { e.stopPropagation(); void add(q.lane); }}>Retry</button>
              )}
              <button className="btn ghost small" disabled={!!action.busy} onClick={(e) => { e.stopPropagation(); void remove(q.lane); }}>
                {action.busy === `rm:${q.lane}` ? <Spinner /> : "Remove"}
              </button>
            </div>
          ))}
        </div>
      )}
      {run && (
        <div className="card" style={{ marginTop: 12 }}>
          <div className="card-head">
            <span className="grow">Last run</span>
            <span className="faint" style={{ fontWeight: 400 }}>
              {run.results.filter((r) => r.landed).length} landed · {run.results.filter((r) => !r.landed).length} failed
            </span>
            <button className="icon-btn" onClick={() => setRun(null)}>✕</button>
          </div>
          {run.results.length === 0 ? (
            <div className="card-body faint">Nothing was waiting.</div>
          ) : (
            <div>
              {run.results.map((r) => (
                <div className="list-row" key={r.lane}>
                  <StatusMark status={r.landed ? "pass" : "fail"} />
                  <span style={{ fontWeight: 500 }}>{r.lane}</span>
                  <span className="grow ellipsis small-text muted" title={r.reason ?? undefined}>
                    {r.landed ? `landed at ${short(r.commit_id, 10)}` : r.reason}
                  </span>
                  {r.test && (
                    <span className="faint small-text">
                      {r.test.results.filter((c) => c.status === "pass").length}/{r.test.results.length} checks
                    </span>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

// ---------- publish ----------

const ACTION_LABEL: Record<string, string> = {
  opened_pr: "opened a pull request",
  pushed_branch: "pushed the branch",
  checks_pending: "waiting on CI",
  checks_failed: "CI failed",
  blocked: "blocked",
  merged: "merged",
};

function PublishSection({ repo, go }: { repo: string; go: Go }) {
  const status = usePoll(() => api.publishStatus(repo), [repo], 15000);
  const machine = useRepoMachine(repo);
  const action = useAction();
  const [outcome, setOutcome] = useState<PublishOutcome | null>(null);
  const s = status.data;

  const publish = (wait: boolean) =>
    action.run(wait ? "wait" : "publish", async () => {
      setOutcome(null);
      const out = await api.publish(repo, wait);
      setOutcome(out);
      remoteChanged(repo);
      await status.reload();
    });
  const refresh = () => action.run("fetch", async () => { await api.publishStatus(repo, true); await status.reload(); remoteChanged(repo); });

  if (!s) return status.error ? <div className="section"><ErrorBox error={status.error} /></div> : null;

  // Direct pushes (or Pons owning trunk) have nothing to publish here; in PR
  // mode the section shows while landings wait or a result is on screen.
  if (s.land_via !== "pr") return null;
  if (!s.landings.length && !outcome && !action.busy && !action.error && !s.fetch_error) return null;

  const busy = action.busy === "publish" || action.busy === "wait";
  return (
    <div className="section">
      <div className="row" style={{ marginBottom: 10 }}>
        <div className="grow">
          <h3 className="section-title" style={{ margin: 0 }}>Publishing through pull requests</h3>
          <div className="faint small-text">
            One pull request per landing, oldest first, squash-merged into {s.remote ?? "the remote"}/{s.trunk} once CI passes.
          </div>
        </div>
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void refresh()} title="Fetch, and pick up pull requests merged on GitHub">
          {action.busy === "fetch" && <Spinner />} Refresh
        </button>
        {machine ? <span className="faint small-text">Publish on {machine.name}, or ask its chat.</span> : <>
        <button className="btn small" disabled={!s.landings.length || !!action.busy} onClick={() => void publish(false)}
          title={s.landings.length ? "Go as far as possible without waiting on CI" : "Nothing to publish: everything landed is on the remote"}>
          {action.busy === "publish" && <Spinner />} Publish
        </button>
        <button className="btn primary small" disabled={!s.landings.length || !!action.busy} onClick={() => void publish(true)}
          title={s.landings.length ? "Keep going, polling CI, until everything is merged or something fails (up to 30 minutes)" : "Nothing to publish: everything landed is on the remote"}>
          {action.busy === "wait" && <Spinner />} Publish & wait
        </button>
        </>}
      </div>
      {busy && (
        <div className="banner acc small-text" style={{ marginBottom: 10 }}>
          <Spinner />
          {action.busy === "wait"
            ? "Publishing and waiting on CI. This can take a while; you can keep working and come back."
            : "Publishing: pushing branches and opening pull requests…"}
        </div>
      )}
      {s.fetch_error && <div className="banner small-text" style={{ marginBottom: 10 }}>Couldn't fetch: {s.fetch_error}</div>}
      <ErrorBox error={action.error} />
      {s.landings.length === 0 ? (
        <div className="faint">Everything landed is on {s.remote ?? "the remote"}.</div>
      ) : (
        <div className="list">
          {s.landings.map((l, i) => (
            <div className="list-row clickable" key={l.change_id} onClick={() => go({ kind: "lane", repo, lane: l.lane })}>
              <span className="faint small-text mono" style={{ width: 18 }}>{i + 1}</span>
              <div className="grow">
                <div className="ellipsis" style={{ fontWeight: 500 }}>{l.intent || l.message.split("\n")[0]}</div>
                <div className="faint small-text">
                  lane {l.lane} · <span className="mono">{short(l.commit_id, 10)}</span>
                  {l.issue ? ` · closes #${l.issue}` : ""}
                  {l.pr?.detail ? ` · ${l.pr.detail}` : ""}
                </div>
              </div>
              <PublishChip state={l.state} url={l.pr?.url} number={l.pr?.number} detail={l.pr?.detail} />
            </div>
          ))}
        </div>
      )}
      {outcome && (
        <div className={`banner ${outcome.failed ? "" : "acc"}`} style={{ marginTop: 12 }}>
          <StatusMark status={outcome.failed ? "fail" : "pass"} />
          <div className="grow">
            <b>
              {outcome.failed
                ? "Publishing stopped"
                : outcome.done
                  ? "Everything is published"
                  : outcome.timed_out
                    ? "Gave up waiting on CI"
                    : outcome.waiting
                      ? "Waiting on CI. Publish again later, or use Publish & wait"
                      : "Published as far as possible"}
            </b>
            {outcome.failed && <div className="small-text">{outcome.failed}</div>}
            <ul className="small-text">
              {outcome.actions.map((a, i) => (
                <li key={i}>
                  <span className="mono">{short(a.change_id)}</span> {ACTION_LABEL[a.action] ?? a.action}
                  {a.pr_url && <> · <ExternalLink url={a.pr_url}>{a.pr_url.replace(/^https:\/\/github\.com\//, "")}</ExternalLink></>}
                  {a.detail && <span className="faint"> · {a.detail}</span>}
                </li>
              ))}
            </ul>
          </div>
          <button className="icon-btn" onClick={() => setOutcome(null)}>✕</button>
        </div>
      )}
    </div>
  );
}
