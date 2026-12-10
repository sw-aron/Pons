// One lane: what it's for, who's working on it, its diff and checks, and the
// buttons to sync, test and land it. If Pons started an agent here, its live
// output is shown too, and its chat (#67): message it to steer it. Agents
// queued in the lane (#80) wait in a list below it.

import { useMemo, useState, type ReactNode } from "react";
import { api, actorLabel, costLine, isAgent, short, stepLabel, timeAgo, type AgentChatStatus, type AgentLog, type AgentRun, type LandOutcome, type TestOutcome } from "../api";
import type { Go } from "../App";
import { CheckList, confirmDialog, DiffView, DisabledReason, Empty, ErrorBox, IssueChips, remoteChanged, Spinner, StatusMark, useAction, usePoll } from "../ui";
import { Checkpoints, findingKey, NoteCard, RulesPanel, ScopeChip, SecretFindings } from "./LanePanels";
import { ChatPanel, COST_NOTE, type ChatSource } from "./ChatPanel";
import { PreviewPanel } from "./PreviewPanel";
import { openContextMenu } from "../contextMenu";
import { repoFolder } from "../machineRoute";
import { AwayLine, MachineChip, useRepoMachine } from "../machines";
import { confirmRemoveLane, laneMenu } from "../menus";
import { cleanLaneFromMenu } from "./BuildCleanup";
import { currentWaivers, reviewVersion, type WaivedFindings } from "../laneApprovals";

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
  // After a landing that stayed local (Pons owns trunk): offer to push.
  const [unpushed, setUnpushed] = useState<string | null>(null);
  const [test, setTest] = useState<TestOutcome | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [waiver, setWaiver] = useState<WaivedFindings | null>(null);
  const queue = usePoll(() => api.queue(repo), [repo], 10000);

  const r = review.data;
  const repoName = repoFolder(repo);
  const machine = useRepoMachine(repo);
  const version = reviewVersion(r);
  const waived = currentWaivers(waiver, repo, lane, version);
  const setWaived = (findings: string[]) => setWaiver(version ? { repo, lane, version, findings } : null);

  const after = async () => {
    await review.reload();
  };
  // Landed: refresh the remote chip now, and if the landing didn't reach the
  // remote (local authority), say so and offer Push.
  const afterLand = async (land: LandOutcome) => {
    remoteChanged(repo);
    if (land.pushed_to || land.publish_pending || land.push_error) return;
    try {
      const status = await api.remote(repo);
      if (status.remote && status.authority === "local") setUnpushed(status.remote);
    } catch {
      /* the chip will show it */
    }
  };
  const doPush = () =>
    action.run("push", async () => {
      const out = await api.push(repo);
      setUnpushed(null);
      setNotice(`Pushed ${short(out.commit_id, 10)} to ${out.remote}.`);
      remoteChanged(repo);
    });
  const doSync = () =>
    action.run("sync", async () => {
      const out = await api.sync(repo, lane);
      setNotice(out.moved ? (out.has_conflict ? "Moved onto trunk, with conflicts to resolve." : "Moved onto the latest trunk.") : "Already on the latest trunk.");
      await after();
    });
  const doTest = () =>
    action.run("test", async () => {
      setNotice(null);
      setUnpushed(null);
      const out = await api.test(repo, lane);
      setTest(out);
      await after();
    });
  const doLand = (withChecks: boolean) =>
    action.run(withChecks ? "land-test" : "land", async () => {
      setNotice(null);
      setUnpushed(null);
      const allow = waived.filter((k) => (r?.secrets ?? []).some((f) => findingKey(f) === k));
      if (withChecks) {
        const out = await api.landTested(repo, lane, allow, version);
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
        if (out.land) await afterLand(out.land);
      } else {
        const out = await api.land(repo, lane, allow, version);
        setTest(null);
        setNotice(
          `Landed on ${out.trunk} at ${short(out.commit_id, 10)}` +
            (out.pushed_to ? ` and pushed to ${out.pushed_to}` : "") +
            (out.push_error ? `, but NOT pushed: ${out.push_error}` : "") +
            (out.publish_pending ? ". Waiting to be published through a pull request" : "") +
            (out.issue ? `. ${out.issue.key} updated` : "") +
            ". The lane continues with a fresh change.",
        );
        await afterLand(out);
      }
      setWaived([]);
      await after();
    });
  const doQueue = () =>
    action.run("queue", async () => {
      await api.queueAdd(repo, [lane]);
      await queue.reload();
      setNotice(machine ? `Added to the landing queue. Run it on ${machine.name}.` : "Added to the landing queue. Run it from the project's Activity tab.");
    });
  const doRemove = async () => {
    if (!(await confirmRemoveLane(lane))) return;
    void action.run("remove", async () => {
      await api.laneRemove(repo, lane);
      go({ kind: "repo", repo, tab: "chat" });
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
        <TopBar title={lane} crumb={repoName}><MachineChip machine={machine} /></TopBar>
        <AwayLine machine={machine} className="bar" />
        {!machine?.away && <div className="page"><ErrorBox error={review.error} /></div>}
      </>
    );
  }
  if (!r) {
    return (
      <>
        <TopBar title={lane} crumb={repoName}><MachineChip machine={machine} /></TopBar>
        <Empty title=""><Spinner /></Empty>
      </>
    );
  }

  const busy = action.busy;
  const empty = r.files.length === 0;
  const canLand = !empty && !r.has_conflict;
  const queued = (queue.data ?? []).find((q) => q.lane === lane);
  // Why the land buttons are greyed out, in words (not while busy: that's temporary).
  const landBlocked: ReactNode = empty ? (
    <>Nothing to land yet: edit files in this lane {machine ? `on ${machine.name}` : "(right-click it to show it in Finder)"} or have an agent work in it.</>
  ) : r.has_conflict ? (
    <>Can't land with conflicts: resolve them in the lane's files {machine ? `on ${machine.name}` : "(right-click the lane to show them in Finder)"}, then land.</>
  ) : null;
  const queueBlocked = !landBlocked && queued?.status === "queued" ? machine ? `Already in the landing queue: run it on ${machine.name}.` : "Already in the landing queue: run it from the project's Activity tab." : null;
  const panelBlocker = (b: string) =>
    (b.startsWith("out of scope") && (r.out_of_scope ?? []).length > 0) ||
    (b.startsWith("needs human approval") && (r.protected_files ?? []).length > 0) ||
    (b.startsWith("possible secrets") && (r.secrets ?? []).length > 0);
  const blockers = r.blockers.filter((b) => !panelBlocker(b));

  return (
    <>
      <TopBar title={lane} crumb={repoName} tip={r.path}
        onContextMenu={(e) => openContextMenu(e, laneMenu({ repo, path: r.path, remove: () => void doRemove(), clean: () => void action.run("clean", () => cleanLaneFromMenu(repo, lane)) }))}>
        <MachineChip machine={machine} />
        <button className="btn ghost small" onClick={() => void doRemove()} disabled={!!busy || !!machine?.away}>Remove</button>
      </TopBar>
      <AwayLine machine={machine} className="bar" />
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
          {agent && <AgentQueueCard repo={repo} lane={lane} run={agent} onChanged={onAgentsChanged} />}
          {agent && <AgentChat repo={repo} lane={lane} path={r.path} go={go} onChanged={onAgentsChanged} />}
          <PreviewPanel repo={repo} lane={lane} />

          {empty && (
            <div className="next-steps">
              <b>This lane has no changes yet.</b>
              <div className="muted small-text" style={{ marginTop: 4 }}>
                {agent?.running ? "The agent is working; its edits show up here. Or edit" : "It's an isolated copy of the repo. Next: edit"} files in it (at{" "}
                <span className="mono selectable">{r.path}</span>{machine ? ` on ${machine.name}` : "; right-click the lane to show it in Finder"}), or point an agent at it with the Pons MCP tools.
                Pons picks up the edits on its own; then test and land here.
              </div>
            </div>
          )}

          <div className="actions" data-tour="land">
            <button className="btn primary" disabled={!!busy || !canLand} onClick={() => void doLand(r.configured_checks.length > 0)}
              title={empty ? "Nothing to land yet" : r.has_conflict ? "Resolve the conflicts first" : undefined}>
              {busy === "land" || busy === "land-test" ? <Spinner /> : null}
              {r.configured_checks.length > 0 ? "Test & land" : "Land"}
            </button>
            {r.configured_checks.length > 0 && (
              <button className="btn" disabled={!!busy || empty} onClick={() => void doTest()}
                title={empty ? "Nothing to check yet: the lane has no changes" : undefined}>
                {busy === "test" && <Spinner />} Run checks
              </button>
            )}
            {r.configured_checks.length > 0 && !r.require_checks && (
              <button className="btn" disabled={!!busy || !canLand} onClick={() => void doLand(false)}
                title={empty ? "Nothing to land yet" : r.has_conflict ? "Resolve the conflicts first" : undefined}>Land without checks</button>
            )}
            <button className="btn" disabled={!!busy} onClick={() => void doSync()}>
              {busy === "sync" && <Spinner />} Sync with trunk
            </button>
            <button className="btn" disabled={!!busy || !canLand || queued?.status === "queued"} onClick={() => void doQueue()}
              title={queueBlocked ?? (landBlocked ? "Nothing to queue until the lane can land" : machine ? `Land it in order with other lanes, on ${machine.name}` : "Land it in order with other lanes, from the project's Activity tab")}>
              {busy === "queue" && <Spinner />} {queued?.status === "failed" ? "Retry in queue" : queued ? "In queue" : "Add to queue"}
            </button>
          </div>
          {!busy && landBlocked && <DisabledReason>{landBlocked}</DisabledReason>}
          {!busy && queueBlocked && <DisabledReason>{queueBlocked}</DisabledReason>}
          {busy === "test" || busy === "land-test" ? (
            <div className="faint small-text" style={{ marginTop: 8 }}>
              Running checks in a throwaway checkout. Agent checks can take a few minutes.
            </div>
          ) : null}

          <div className="section"><ErrorBox error={action.error} /></div>
          {notice && (
            <div className="banner acc" style={{ marginTop: 12, alignItems: "center" }}>
              <div className="grow">
                {notice}
                {unpushed && <> <b>Not pushed to {unpushed} yet</b> <span className="muted">(Pons owns trunk here).</span></>}
              </div>
              {unpushed && (
                <button className="btn small" disabled={!!busy} onClick={() => void doPush()}>
                  {busy === "push" && <Spinner />} Push to {unpushed}
                </button>
              )}
            </div>
          )}

          <div className="section">
            {empty ? null : r.ready ? (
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
                {test?.sandboxed && <span className="faint"> · ran in the sandbox</span>}
              </h3>
              <CheckList checks={test?.results ?? r.checks} configured={r.configured_checks} empty={empty && !test} />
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
  const log = usePoll(() => api.agentLog(repo, run.lane), [repo, run.lane, open], open && run.running ? 2000 : 0, 5000);
  const action = useAction();
  const state = run.running ? "working" : run.exit_code === 0 ? "finished" : run.exit_code === null ? "stopped" : `exited with ${run.exit_code}`;
  return (
    <div className="card" style={{ marginTop: 16 }}>
      <div className="card-head">
        {run.running ? <span className="dot pulse" /> : <StatusMark status={run.exit_code === 0 ? "pass" : "fail"} />}
        <span className="grow">
          {run.agent}{run.model ? ` · ${run.model}` : ""} {state}
          <span className="faint" style={{ fontWeight: 400 }}>
            {stepLabel(run) ? ` · ${stepLabel(run)}` : ""} · started {timeAgo(run.started_at)}
            {run.sandboxed ? " · in the sandbox" : ""}
            {run.without_sandbox ? " · outside the sandbox (your choice)" : ""}
          </span>
        </span>
        {run.running && (
          <button className="btn small" disabled={!!action.busy}
            onClick={() => void action.run("stop", async () => { await api.agentStop(repo, run.lane); onChanged(); })}>
            Stop
          </button>
        )}
        <button className="btn ghost small" onClick={() => setOpen(!open)}>{open ? "Hide output" : "Show output"}</button>
      </div>
      {log.data?.answer && !run.running && (
        <div className="agent-answer selectable">{log.data.answer}</div>
      )}
      {open && <AgentOutput log={log.data} error={log.error} />}
      <ErrorBox error={action.error} />
    </div>
  );
}

/** Agents queued in the lane (#80): they run one at a time when the lane is
 * idle. A failed step pauses the queue until someone resumes it. */
function AgentQueueCard({ repo, lane, run, onChanged }: { repo: string; lane: string; run: AgentRun; onChanged: () => void }) {
  const queue = usePoll(() => api.agentQueue(repo, lane), [repo, lane, run.id], 4000);
  const action = useAction();
  const [task, setTask] = useState("");
  const [role, setRole] = useState("");
  const [adding, setAdding] = useState(false);
  const q = queue.data;
  const items = q?.items ?? [];
  const after = () => { queue.reload(); onChanged(); };
  const remove = (id: string, label: string) => void action.run(`rm-${id}`, async () => {
    if (!(await confirmDialog(`Remove ${label} from this lane's queue? It won't run.`, "Remove"))) return;
    await api.agentUnqueue(repo, lane, id);
    after();
  });
  const add = () => void action.run("add", async () => {
    await api.agentQueueStart(repo, lane, task.trim(), run.agent, null, { role: role.trim() || null });
    setTask(""); setRole(""); setAdding(false);
    after();
  });
  return (
    <div className="card" style={{ marginTop: 16 }}>
      <div className="card-head">
        <span className="grow">
          Agent queue
          <span className="faint" style={{ fontWeight: 400 }}>
            {items.length ? ` · ${items.length} waiting` : " · empty"}{q?.paused ? " · paused" : ""}
          </span>
        </span>
        {q?.paused && (
          <button className="btn small" disabled={!!action.busy}
            onClick={() => void action.run("resume", async () => { await api.agentQueue(repo, lane, true); after(); })}>
            Resume
          </button>
        )}
        <button className="btn ghost small" onClick={() => setAdding(!adding)}>{adding ? "Cancel" : "Queue an agent"}</button>
      </div>
      {q?.paused && <div className="card-body small-text">{q.paused.reason}</div>}
      {items.length > 0 && (
        <div>
          {items.map((item, i) => (
            <div className="list-row" key={item.id}>
              <span className="faint small-text mono">{i + 1}.</span>
              <div className="grow">
                <div className="ellipsis">{item.task}</div>
                <div className="faint small-text">
                  {item.id} · {item.agent}{item.model ? ` · ${item.model}` : ""}{stepLabel(item) ? ` · ${stepLabel(item)}` : ""}
                  {item.continue_on_failure ? " · continues on failure" : ""}
                </div>
              </div>
              <button className="btn ghost small" disabled={!!action.busy}
                onClick={() => remove(item.id, item.role ? `the ${item.role} step (${item.id})` : item.id)}>
                Remove
              </button>
            </div>
          ))}
        </div>
      )}
      {adding && (
        <div className="card-body row wrap" style={{ gap: 8 }}>
          <input className="input" style={{ width: 120 }} value={role} onChange={(e) => setRole(e.target.value)} placeholder="role, e.g. tester" />
          <input className="input grow" value={task} onChange={(e) => setTask(e.target.value)} placeholder="What the next agent should do" />
          <button className="btn small" disabled={!task.trim() || !!action.busy} onClick={add}>Queue</button>
        </div>
      )}
      {!items.length && !adding && !q?.paused && (
        <div className="card-body faint small-text">
          Queue agents to run here one after another (e.g. a tester, then a reviewer); each starts when the lane is idle.
        </div>
      )}
      <ErrorBox error={action.error ?? queue.error} />
    </div>
  );
}

/** The lane agent as a chat (#67): its first run and follow-up turns, and a
 * composer that messages it (resuming its session in this lane). */
function AgentChat({ repo, lane, path, go, onChanged }: { repo: string; lane: string; path: string; go: Go; onChanged: () => void }) {
  const source = useMemo<ChatSource<AgentChatStatus>>(() => ({
    log: (opts) => api.agentChatLog(repo, lane, opts),
    send: async (text, extras) => {
      const sent = await api.agentSend(repo, lane, text, extras);
      onChanged();
      return sent;
    },
    stop: async () => { await api.agentStop(repo, lane); onChanged(); },
    canClearQueue: false,
    // `!` commands run in the lane (#147).
    run: (command) => api.chatRun(repo, command, lane),
    runStop: (id) => api.chatRunStop(repo, id, lane),
    runOutput: (id) => api.chatRunOutput(repo, id, lane),
    cwd: path,
    // Secret requests (L120) from this lane's agent.
    secrets: {
      fill: (input) => api.chatSecretFill(repo, input),
      decline: (id) => api.chatSecretDecline(repo, id),
      remove: (id) => api.chatSecretDelete(repo, id),
    },
  }), [repo, lane, path, onChanged]);
  return (
    <div className="card lane-chat" style={{ marginTop: 16 }}>
      <ChatPanel
        repo={repo}
        go={go}
        source={source}
        reloadKey={`${repo}\n${lane}`}
        draftKey={`${repo}#agent:${lane}`}
        noun="the agent"
        kind="agent"
        lane={lane}
        historyHint={`\`pons agent chat-log ${lane}\` has the rest.`}
        header={({ status }) => (
          <div className="chat-header">
            <div className="chat-column row">
              <span className="grow faint small-text ellipsis" title={status?.session_id ? `Session ${status.session_id}` : undefined}>
                Agent chat{status?.turns ? ` · ${status.turns} turn${status.turns === 1 ? "" : "s"}` : ""}
                {status && stepLabel(status) ? ` · ${stepLabel(status)}` : ""}
                {status?.agent_queue?.length ? ` · ${status.agent_queue.length} queued` : ""}
                {status?.agent_queue_paused ? " · queue paused" : ""}
                {status && status.cost_usd > 0 && <span title={COST_NOTE}> · ${status.cost_usd.toFixed(2)} est.</span>}
                {status?.archived && " · archived"}
              </span>
            </div>
          </div>
        )}
        empty={<div className="chat-empty"><p className="muted">The agent's messages and tool calls show up here.</p></div>}
        readOnly={(status) =>
          status.archived
            ? `This agent chat is archived: the lane ${status.archived_reason === "removed" ? "was removed" : "landed"}. It's read-only.`
            : !status.can_send
              ? status.agent === "claude"
                ? "This agent has no Claude Code session to resume."
                : `Follow-up messages need a Claude Code agent; this one is ${status.agent}.`
              : null}
      />
    </div>
  );
}

/** The agent's activity, with stderr (tool warnings) folded away. */
function AgentOutput({ log, error }: { log: AgentLog | null; error: string | null }) {
  if (!log) return <pre className="log mono">{error ?? "Loading…"}</pre>;
  const split = log.activity !== undefined;
  const text = split ? log.activity! : log.output;
  const truncated = split ? log.activity_truncated : log.truncated;
  const stderr = (log.stderr ?? "").trimEnd();
  const lines = stderr ? stderr.split("\n").length : 0;
  return (
    <>
      <pre className="log mono">{(truncated ? "…\n" : "") + (text || "No output yet.")}</pre>
      {lines > 0 && (
        <details className="stderr">
          <summary className="small-text faint">
            {lines} {lines === 1 ? "warning" : "warnings"} from the tool (stderr)
          </summary>
          <pre className="log mono">{stderr}</pre>
        </details>
      )}
    </>
  );
}

// The top bar doubles as the window's drag handle (the macOS title bar is
// drawn over the app). Tauri only drags from the element itself, so the
// text in it carries the attribute too.
export function TopBar({ title, crumb, tip, children, onContextMenu }: {
  title: string;
  crumb?: string;
  tip?: string;
  children?: React.ReactNode;
  /** Right-click on the crumb or title: the repo's or lane's menu. */
  onContextMenu?: (e: React.MouseEvent) => void;
}) {
  return (
    <div className="topbar" data-tauri-drag-region>
      {crumb && <span className="crumb" data-tauri-drag-region onContextMenu={onContextMenu}>{crumb} /</span>}
      <span className="title" title={tip} data-tauri-drag-region onContextMenu={onContextMenu}>{title}</span>
      <span className="spacer" data-tauri-drag-region />
      {children}
    </div>
  );
}
