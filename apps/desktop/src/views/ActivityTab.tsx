// Activity (#91): the project's metadata in one tab, replacing History,
// Landing, Agents and Cost. Two sections: Landed (the landing queue and
// pull-request publishing when there is something to do, then every landing
// with undo) and Usage (estimated cost per subscription, per task and per
// lane, and the agent runs).

import { useEffect, useRef } from "react";
import { api, actorLabel, costLine, isAgent, short, stepLabel, timeAgo, type AgentRun, type Landing } from "../api";
import type { Go } from "../App";
import { confirmDialog, Empty, ErrorBox, PublishChip, remoteChanged, Spinner, StatusMark, useAction, usePoll } from "../ui";
import { LandingSections } from "./LandingTab";
import { CostTab } from "./CostTab";

export type ActivitySection = "landed" | "usage";

export function ActivityTab(props: { repo: string; section?: ActivitySection; focus?: string; go: Go; agents: AgentRun[] }) {
  const { repo, go } = props;
  const section = props.section ?? "landed";
  return (
    <div className="page">
      <div className="row" style={{ marginBottom: 14 }}>
        <div className="tabs">
          {(["landed", "usage"] as const).map((s) => (
            <button key={s} className={`tab ${section === s ? "active" : ""}`}
              onClick={() => go({ kind: "repo", repo, tab: "activity", section: s })}>
              {s === "landed" ? "Landed" : "Usage"}
            </button>
          ))}
        </div>
        <span className="grow faint small-text">
          {section === "landed" ? "What reached trunk, with who made it and why." : "Agent usage here. Costs are estimates at API prices."}
        </span>
      </div>
      {section === "landed" ? (
        <>
          <LandingSections repo={repo} go={go} />
          <LandedList repo={repo} focus={props.focus} />
        </>
      ) : (
        <>
          <CostTab repo={repo} go={go} />
          <AgentRuns repo={repo} agents={props.agents} go={go} />
        </>
      )}
    </div>
  );
}

// ---------- landed ----------

/** Undo is offered until the landing is on the remote; the engine refuses
 * it after that, or once trunk has moved past it. */
const undoable = (l: Landing) => l.published !== true && (!l.publish_state || l.publish_state === "unpublished");

function LandedList({ repo, focus }: { repo: string; focus?: string }) {
  const log = usePoll(() => api.log(repo, 200), [repo], 10000);
  const action = useAction();
  const focused = useRef<HTMLDivElement>(null);
  const hasLog = !!log.data;
  useEffect(() => { focused.current?.scrollIntoView({ block: "center" }); }, [focus, hasLog]);
  const undo = async (l: Landing) => {
    if (!(await confirmDialog(
      `Take "${l.intent || l.lane}" back off trunk? Its change goes back into lane ${l.lane}, so you can fix it and land again.`,
      "Undo landing",
    ))) return;
    void action.run(`undo:${l.commit_id}`, async () => {
      await api.unland(repo, l.lane, l.change_id);
      remoteChanged(repo);
      await log.reload();
    });
  };
  if (log.error) return <ErrorBox error={log.error} />;
  if (!log.data) return <Spinner />;
  if (!log.data.length) return <Empty title="Nothing landed yet"><p>Landed changes show up here with who made them and why.</p></Empty>;
  return (
    <div className="section">
      <h3 className="section-title">Landed</h3>
      <ErrorBox error={action.error} />
      <div className="list">
        {log.data.map((l) => {
          const isFocus = !!focus && (l.commit_id === focus || l.change_id === focus);
          return (
            <div className={`list-row ${isFocus ? "focused" : ""}`} key={l.commit_id}
              ref={isFocus ? focused : undefined} style={{ alignItems: "flex-start" }}>
              <span className={`dot ${isAgent(l.provenance.actor) ? "acc" : ""}`} style={{ marginTop: 6 }} />
              <div className="grow">
                <div style={{ fontWeight: 500 }}>{l.intent || "(no intent)"}</div>
                <div className="row wrap small-text faint" style={{ marginTop: 3, gap: 10 }}>
                  <span>{actorLabel(l.provenance.actor)}</span>
                  <span>lane {l.lane}</span>
                  {l.provenance.thread && <span className="mono">{l.provenance.thread}</span>}
                  {l.runs?.runs ? <span title={l.runs.agents.join(", ")}>cost {costLine(l.runs)}</span> : null}
                </div>
              </div>
              {l.publish_state ? (
                <PublishChip state={l.publish_state} url={l.pr_url} number={l.pr_number} detail={l.publish_detail} />
              ) : l.published === true ? (
                <span className="chip">published</span>
              ) : null}
              <span className="mono faint small-text">{short(l.commit_id, 10)}</span>
              <span className="faint small-text" style={{ width: 64, textAlign: "right" }}>{timeAgo(l.landed_at)}</span>
              {undoable(l) && (
                <button className="btn ghost small" disabled={!!action.busy} onClick={() => void undo(l)}
                  title="Take it back off trunk and put the change back in its lane (pons unland)">
                  {action.busy === `undo:${l.commit_id}` ? <Spinner /> : "Undo"}
                </button>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

// ---------- agent runs ----------
function AgentRuns({ repo, agents, go }: { repo: string; agents: AgentRun[]; go: Go }) {
  const lanes = usePoll(() => api.lanes(repo), [repo], 5000);
  const viaMcp = (lanes.data ?? []).filter(
    (l) => isAgent(l.provenance.actor) && !agents.some((a) => a.lane === l.name),
  );
  return (
    <div className="section">
      <h3 className="section-title">Agents started from Pons</h3>
      {agents.length === 0 ? (
        <div className="faint">No agents started here yet.</div>
      ) : (
        <div className="list">
          {agents.map((a) => (
            <div className="list-row clickable" key={a.lane} onClick={() => go({ kind: "lane", repo, lane: a.lane })}>
              {a.running ? <span className="dot pulse" /> : <StatusMark status={a.exit_code === 0 ? "pass" : "fail"} />}
              <div className="grow">
                <div className="ellipsis" style={{ fontWeight: 500 }}>{a.task}</div>
                <div className="faint small-text">
                  {a.agent}{a.model ? ` · ${a.model}` : ""}{stepLabel(a) ? ` · ${stepLabel(a)}` : ""} · lane {a.lane} ·{" "}
                  {a.running ? "working" : a.exit_code === 0 ? "finished, ready for review" : a.exit_code === null ? "stopped" : `exited with ${a.exit_code}`}
                </div>
              </div>
              <span className="faint small-text">{timeAgo(a.started_at)}</span>
            </div>
          ))}
        </div>
      )}

      <h3 className="section-title section">Agents working through MCP</h3>
      {viaMcp.length === 0 ? (
        <div className="faint">
          None right now. Agents in Claude Code, Codex or T3 Code that use the <span className="mono">pons</span> MCP server show up here.
        </div>
      ) : (
        <div className="list">
          {viaMcp.map((l) => (
            <div className="list-row clickable" key={l.name} onClick={() => go({ kind: "lane", repo, lane: l.name })}>
              <span className="dot acc" />
              <div className="grow">
                <div className="ellipsis" style={{ fontWeight: 500 }}>{l.intent || l.name}</div>
                <div className="faint small-text">
                  {actorLabel(l.provenance.actor)} · lane {l.name} · {l.files.length} files
                  {l.provenance.thread ? ` · ${l.provenance.thread}` : ""}
                </div>
              </div>
              <span className="faint small-text">{timeAgo(l.created_at)}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
