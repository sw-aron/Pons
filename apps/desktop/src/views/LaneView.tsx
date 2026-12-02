// One lane: what it's for, who's working on it, its diff and checks, and the
// buttons to sync, test and land it. If Pons started an agent here, its live
// output is shown too.

import { useState } from "react";
import { api, actorLabel, costLine, isAgent, short, timeAgo, type AgentRun, type TestOutcome } from "../api";
import type { Go } from "../App";
import { CheckList, confirmDialog, DiffView, Empty, ErrorBox, IssueChips, Spinner, StatusMark, useAction, usePoll } from "../ui";
import { Checkpoints, findingKey, NoteCard, RulesPanel, ScopeChip, SecretFindings } from "./LanePanels";

export function LaneView(props: {
  repo: string;
  lane: string;
  go: Go;
  agent: AgentRun | null;
  onAgentsChanged: () => void;
}) {
  const { repo, lane, go, agent, onAgentsChanged } = props;
  const review = usePoll(() => api.review(repo, lane), [repo, lane], agent?.running ? 3000 : 6000);
  const action = useAction();
  const [notice, setNotice] = useState<string | null>(null);
  const [test, setTest] = useState<TestOutcome | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [waived, setWaived] = useState<string[]>([]);
  const queue = usePoll(() => api.queue(repo), [repo], 10000);

  const r = review.data;
  const repoName = repo.split("/").pop();

  const after = async () => {
    await review.reload();
  };
  const doSync = () =>
    action.run("sync", async () => {
      const out = await api.sync(repo, lane);
      setNotice(out.moved ? (out.has_conflict ? "Moved onto trunk, with conflicts to resolve." : "Moved onto the latest trunk.") : "Already on the latest trunk.");
      await after();
    });
  const doTest = () =>
    action.run("test", async () => {
      setNotice(null);
      const out = await api.test(repo, lane);
      setTest(out);
      await after();
    });
  const doLand = (withChecks: boolean) =>
    action.run(withChecks ? "land-test" : "land", async () => {
      setNotice(null);
      const allow = waived.filter((k) => (r?.secrets ?? []).some((f) => findingKey(f) === k));
      if (withChecks) {
        const out = await api.landTested(repo, lane, allow);
        setTest(out.test);
        setNotice(
          out.land
            ? `Landed on ${out.land.trunk} at ${short(out.land.commit_id, 10)}` +
                (out.land.pushed_to ? ` and pushed to ${out.land.pushed_to}` : "") +
                (out.land.push_error ? `, but NOT pushed: ${out.land.push_error}` : "") +
                (out.land.publish_pending ? ". Waiting to be published through a pull request" : "") +
                (out.land.issue ? `. ${out.land.issue.key} updated` : "") + "."
            : "Not landed: some checks didn't pass.",
        );
      } else {
        const out = await api.land(repo, lane, allow);
        setTest(null);
        setNotice(
          `Landed on ${out.trunk} at ${short(out.commit_id, 10)}` +
            (out.pushed_to ? ` and pushed to ${out.pushed_to}` : "") +
            (out.push_error ? `, but NOT pushed: ${out.push_error}` : "") +
            (out.publish_pending ? ". Waiting to be published through a pull request" : "") +
            (out.issue ? `. ${out.issue.key} updated` : "") +
            ". The lane continues with a fresh change.",
        );
      }
      setWaived([]);
      await after();
    });
  const doQueue = () =>
    action.run("queue", async () => {
      await api.queueAdd(repo, [lane]);
      await queue.reload();
      setNotice("Added to the landing queue. Run it from the repo's Landing tab.");
    });
  const doRemove = async () => {
    if (!(await confirmDialog(`Remove lane "${lane}"? Its working copy is deleted and unlanded work is dropped.`, "Remove"))) return;
    void action.run("remove", async () => {
      await api.laneRemove(repo, lane);
      go({ kind: "repo", repo, tab: "code" });
    });
  };
  const saveIntent = () =>
    action.run("describe", async () => {
      if (editing !== null && editing.trim()) await api.describe(repo, lane, editing.trim());
      setEditing(null);
      await after();
    });

  if (review.error && !r) {
    return (
      <>
        <TopBar title={lane} crumb={repoName} />
        <div className="page"><ErrorBox error={review.error} /></div>
      </>
    );
  }
  if (!r) {
    return (
      <>
        <TopBar title={lane} crumb={repoName} />
        <Empty title=""><Spinner /></Empty>
      </>
    );
  }

  const busy = action.busy;
  const canLand = r.files.length > 0 && !r.has_conflict;
  const queued = (queue.data ?? []).find((q) => q.lane === lane);
  const panelBlocker = (b: string) =>
    (b.startsWith("out of scope") && (r.out_of_scope ?? []).length > 0) ||
    (b.startsWith("needs human approval") && (r.protected_files ?? []).length > 0) ||
    (b.startsWith("possible secrets") && (r.secrets ?? []).length > 0);
  const blockers = r.blockers.filter((b) => !panelBlocker(b));

  return (
    <>
      <TopBar title={lane} crumb={repoName}>
        <button className="btn ghost small" onClick={() => api.reveal(r.path)} title={r.path}>Reveal</button>
        <button className="btn ghost small" onClick={() => void doRemove()} disabled={!!busy}>Remove</button>
      </TopBar>
      <div className="content">
        <div className="page">
          {editing === null ? (
            <h1 className="intent editable" title="Click to edit the intent" onClick={() => setEditing(r.intent)}>
              {r.intent || <span className="faint">No intent yet. Click to describe this change</span>}
            </h1>
          ) : (
            <div className="row">
              <input
                className="input"
                autoFocus
                value={editing}
                onChange={(e) => setEditing(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void saveIntent();
                  if (e.key === "Escape") setEditing(null);
                }}
                placeholder="What is this change for?"
              />
              <button className="btn primary" onClick={() => void saveIntent()}>Save</button>
            </div>
          )}

          <div className="meta-row" data-tour="lane-meta">
            <span className={`chip ${isAgent(r.provenance.actor) ? "acc" : ""}`}>
              {isAgent(r.provenance.actor) ? "agent" : "human"} · {actorLabel(r.provenance.actor)}
            </span>
            {r.provenance.thread && <span className="chip mono" title="Conversation that produced this change">{r.provenance.thread}</span>}
            <span className="chip mono" title={r.change_id}>change {short(r.change_id)}</span>
            <span className="chip">{r.on_trunk_tip ? "on trunk tip" : "behind trunk"}</span>
            <ScopeChip repo={repo} lane={lane} scope={r.scope} onChanged={() => void after()} />
            {r.issue && <IssueChips issue={r.issue} />}
            {queued && (
              <span className={`chip ${queued.status === "failed" ? "strong" : "acc"}`} title={queued.reason ?? undefined}>
                {queued.status === "failed" ? "queue: failed" : "queued to land"}
              </span>
            )}
            <span className="faint small-text">started {timeAgo(r.created_at)}</span>
          </div>
          <div className="cost-line small-text faint" title={r.runs ? `${r.runs.runs} runs (${r.runs.fix_runs} fix) · ${r.runs.agents.join(", ")}` : "No agent run Pons started has worked on this change"}>
            {r.runs?.runs ? (
              <>cost {costLine(r.runs)} · {r.runs.runs} {r.runs.runs === 1 ? "run" : "runs"}: {r.runs.agents.join(", ")}</>
            ) : (
              "No agent cost on this change"
            )}
          </div>

          <NoteCard repo={repo} lane={lane} note={r.note} onChanged={() => void after()} />

          {agent && <AgentPanel repo={repo} run={agent} onChanged={onAgentsChanged} />}

          <div className="actions" data-tour="land">
            <button className="btn primary" disabled={!!busy || !canLand} onClick={() => void doLand(r.configured_checks.length > 0)}>
              {busy === "land" || busy === "land-test" ? <Spinner /> : null}
              {r.configured_checks.length > 0 ? "Test & land" : "Land"}
            </button>
            {r.configured_checks.length > 0 && (
              <button className="btn" disabled={!!busy || r.files.length === 0} onClick={() => void doTest()}>
                {busy === "test" && <Spinner />} Run checks
              </button>
            )}
            {r.configured_checks.length > 0 && !r.require_checks && (
              <button className="btn" disabled={!!busy || !canLand} onClick={() => void doLand(false)}>Land without checks</button>
            )}
            <button className="btn" disabled={!!busy} onClick={() => void doSync()}>
              {busy === "sync" && <Spinner />} Sync with trunk
            </button>
            <button className="btn" disabled={!!busy || !canLand || queued?.status === "queued"} onClick={() => void doQueue()}
              title="Land it in order with other lanes, from the repo's Landing tab">
              {busy === "queue" && <Spinner />} {queued?.status === "failed" ? "Retry in queue" : queued ? "In queue" : "Add to queue"}
            </button>
          </div>
          {busy === "test" || busy === "land-test" ? (
            <div className="faint small-text" style={{ marginTop: 8 }}>
              Running checks in a throwaway checkout. Agent checks can take a few minutes.
            </div>
          ) : null}

          <div className="section"><ErrorBox error={action.error} /></div>
          {notice && <div className="banner acc" style={{ marginTop: 12 }}>{notice}</div>}

          <div className="section">
            {r.ready ? (
              <div className="banner acc"><StatusMark status="pass" /> <div><b>Ready to land.</b></div></div>
            ) : (
              <div className="banner">
                <span className="status">!</span>
                <div>
                  <b>Not ready yet</b>
                  {blockers.length > 0 && <ul>{blockers.map((b) => <li key={b}>{b}</li>)}</ul>}
                  {blockers.length < r.blockers.length && (
                    <div className="muted small-text">{blockers.length ? "More below." : "See the items below."}</div>
                  )}
                </div>
              </div>
            )}
          </div>

          <RulesPanel repo={repo} lane={lane} review={r} onChanged={() => void after()} />
          <SecretFindings findings={r.secrets ?? []} waived={waived} setWaived={setWaived} />

          {(r.configured_checks.length > 0 || test) && (
            <div className="section">
              <h3 className="section-title">
                Checks {r.require_checks && <span className="faint">· required to land</span>}
              </h3>
              <CheckList checks={test?.results ?? r.checks} configured={r.configured_checks} />
            </div>
          )}

          <div className="section">
            <h3 className="section-title">
              {r.stats.length} {r.stats.length === 1 ? "file" : "files"} changed
            </h3>
            {r.stats.length > 0 && (
              <div className="list">
                {r.stats.map((s) => {
                  const kind = r.files.find((f) => f.path === s.path)?.kind;
                  return (
                    <div className="list-row clickable" key={s.path}
                      onClick={() => document.getElementById(`diff-${s.path}`)?.scrollIntoView({ behavior: "smooth" })}>
                      <span className="faint small-text" style={{ width: 60 }}>{kind ?? ""}</span>
                      <span className="grow ellipsis mono">{s.path}</span>
                      {s.added === null ? <span className="faint">binary</span> : (
                        <>
                          <span className="stat-add mono">+{s.added}</span>
                          <span className="stat-del mono">−{s.deleted}</span>
                        </>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          <div className="section">
            <DiffView diff={r.diff} truncated={r.diff_truncated} />
          </div>

          <Checkpoints repo={repo} lane={lane} version={r.commit_id} onChanged={() => void after()} />
        </div>
      </div>
    </>
  );
}

function AgentPanel({ repo, run, onChanged }: { repo: string; run: AgentRun; onChanged: () => void }) {
  const [open, setOpen] = useState(run.running);
  const log = usePoll(() => api.agentLog(repo, run.lane), [repo, run.lane, open], open && run.running ? 2000 : 0);
  const action = useAction();
  const state = run.running ? "working" : run.exit_code === 0 ? "finished" : run.exit_code === null ? "stopped" : `exited with ${run.exit_code}`;
  return (
    <div className="card" style={{ marginTop: 16 }}>
      <div className="card-head">
        {run.running ? <span className="dot pulse" /> : <StatusMark status={run.exit_code === 0 ? "pass" : "fail"} />}
        <span className="grow">
          {run.agent}{run.model ? ` · ${run.model}` : ""} {state}
          <span className="faint" style={{ fontWeight: 400 }}> · started {timeAgo(run.started_at)}</span>
        </span>
        {run.running && (
          <button className="btn small" disabled={!!action.busy}
            onClick={() => void action.run("stop", async () => { await api.agentStop(repo, run.lane); onChanged(); })}>
            Stop
          </button>
        )}
        <button className="btn ghost small" onClick={() => setOpen(!open)}>{open ? "Hide output" : "Show output"}</button>
      </div>
      {open && (
        <pre className="log mono">
          {log.data ? (log.data.truncated ? "…\n" : "") + (log.data.output || "No output yet.") : log.error ?? "Loading…"}
        </pre>
      )}
      <ErrorBox error={action.error} />
    </div>
  );
}

export function TopBar({ title, crumb, children }: { title: string; crumb?: string; children?: React.ReactNode }) {
  return (
    <div className="topbar">
      {crumb && <span className="crumb">{crumb} /</span>}
      <span className="title">{title}</span>
      <span className="spacer" />
      {children}
    </div>
  );
}
