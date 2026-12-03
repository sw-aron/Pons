// Usage (Activity › Usage, #91): what agent runs Pons started cost here, per
// subscription and model, per task (#79) and per lane. Costs are estimates
// at API prices, not subscription charges.

import { useState } from "react";
import { api, costLine, duration, timeAgo, tokens, type CostGroup, type CostReport, type RunTotals, type TaskView } from "../api";
import { taskLanes } from "../sidebarTasks";
import type { Go } from "../App";
import { Empty, ErrorBox, Spinner, usePoll } from "../ui";

const RANGES: { days: number | null; label: string }[] = [
  { days: 1, label: "24 h" },
  { days: 7, label: "7 days" },
  { days: 30, label: "30 days" },
  { days: null, label: "All time" },
];

export function CostTab({ repo, go }: { repo: string; go: Go }) {
  const [days, setDays] = useState<number | null>(30);
  const cost = usePoll(() => api.cost(repo, null, days), [repo, days], 30000);
  const tasks = usePoll(() => api.taskTree(repo), [repo], 30000);
  const c = cost.data;
  const byTask = c ? taskGroups(c, tasks.data ?? []) : [];

  return (
    <div>
      <div className="row" style={{ marginBottom: 14 }}>
        <h3 className="section-title grow" style={{ margin: 0 }}>Usage (estimates)</h3>
        <div className="tabs">
          {RANGES.map((r) => (
            <button key={r.label} className={`tab ${days === r.days ? "active" : ""}`} onClick={() => setDays(r.days)}>{r.label}</button>
          ))}
        </div>
      </div>
      <ErrorBox error={cost.error} />
      {!c && !cost.error && <Spinner />}
      {c && c.total.runs === 0 && (
        <Empty title="No agent runs yet">
          <p>Runs Pons starts (agents and auto-fixes) are recorded with their tokens and estimated API-equivalent cost against the change they worked on.</p>
        </Empty>
      )}
      {c && c.total.runs > 0 && (
        <>
          <div className="stat-row">
            <Stat label="Est. API cost" value={c.total.cost_usd === null ? "–" : `$${c.total.cost_usd.toFixed(2)}${c.total.runs_without_cost ? "+" : ""}`}
              hint={`Claude Code's estimate at API prices, not a charge on a subscription login${c.total.runs_without_cost ? `; ${c.total.runs_without_cost} runs reported tokens only (Codex)` : ""}`} />
            <Stat label="Tokens" value={tokens(c.total.total_tokens)}
              hint={`${tokens(c.total.input_tokens)} in · ${tokens(c.total.output_tokens)} out · ${tokens(c.total.cache_read_tokens)} cache read`} />
            <Stat label="Runs" value={String(c.total.runs)} hint={c.total.fix_runs ? `${c.total.fix_runs} auto-fix` : undefined} />
            <Stat label="Agent time" value={duration(c.total.duration_ms)} />
          </div>

          <div className="section" style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 16 }}>
            <Groups title="By subscription and model" groups={c.by_agent} max={maxCost(c.by_agent)} />
            {byTask.length > 0 && <Groups title="By task" groups={byTask} max={maxCost(byTask)} />}
            <Groups title="By lane" groups={c.by_lane} onClick={(key) => go({ kind: "lane", repo, lane: key })} max={maxCost(c.by_lane)} />
          </div>

          <div className="section">
            <h3 className="section-title">Runs</h3>
            <div className="list">
              {[...c.runs].reverse().slice(0, 50).map((r) => (
                <div className="list-row" key={r.id}>
                  <div className="grow">
                    <div className="ellipsis" style={{ fontWeight: 500 }}>{r.task}</div>
                    <div className="faint small-text">
                      {r.agent}{r.model ? `@${r.model}` : ""} · lane {r.lane}{r.kind === "fix" ? " · auto-fix" : ""}
                      {r.num_turns ? ` · ${r.num_turns} turns` : ""}
                      {r.exit_code !== null && r.exit_code !== 0 ? ` · exited ${r.exit_code}` : ""}
                    </div>
                  </div>
                  <span className="mono small-text">{r.cost_usd === null ? "–" : `$${r.cost_usd.toFixed(2)}`}</span>
                  <span className="faint small-text" style={{ width: 70, textAlign: "right" }}>
                    {tokens((r.input_tokens ?? 0) + (r.output_tokens ?? 0) + (r.cache_read_tokens ?? 0) + (r.cache_write_tokens ?? 0))} tok
                  </span>
                  <span className="faint small-text" style={{ width: 64, textAlign: "right" }}>{timeAgo(r.started_at)}</span>
                </div>
              ))}
            </div>
          </div>
        </>
      )}
    </div>
  );
}

/** Per root task: the sum of the lanes its tree used (#79). */
function taskGroups(c: CostReport, tasks: TaskView[]): CostGroup[] {
  return tasks.flatMap((t) => {
    const lanes = taskLanes([t]);
    const groups = c.by_lane.filter((g) => lanes.has(g.key));
    if (!groups.length) return [];
    const sum: RunTotals = { ...groups[0], agents: [...groups[0].agents] };
    for (const g of groups.slice(1)) {
      sum.runs += g.runs;
      sum.fix_runs += g.fix_runs;
      sum.input_tokens += g.input_tokens;
      sum.output_tokens += g.output_tokens;
      sum.cache_read_tokens += g.cache_read_tokens;
      sum.cache_write_tokens += g.cache_write_tokens;
      sum.total_tokens += g.total_tokens;
      sum.cost_usd = g.cost_usd === null ? sum.cost_usd : (sum.cost_usd ?? 0) + g.cost_usd;
      sum.runs_without_cost += g.runs_without_cost;
      sum.duration_ms += g.duration_ms;
      for (const a of g.agents) if (!sum.agents.includes(a)) sum.agents.push(a);
    }
    return [{ ...sum, key: t.goal }];
  });
}

const maxCost = (groups: CostGroup[]) => Math.max(0.0001, ...groups.map((g) => g.cost_usd ?? 0));

function Stat({ label, value, hint }: { label: string; value: string; hint?: string }) {
  return (
    <div className="stat" title={hint}>
      <div className="faint small-text">{label}</div>
      <div className="stat-value">{value}</div>
      {hint && <div className="faint small-text ellipsis">{hint}</div>}
    </div>
  );
}

function Groups({ title, groups, onClick, max }: { title: string; groups: CostGroup[]; onClick?: (key: string) => void; max: number }) {
  return (
    <div>
      <h3 className="section-title">{title}</h3>
      <div className="list">
        {groups.map((g) => (
          <div className={`list-row ${onClick ? "clickable" : ""}`} key={g.key} onClick={() => onClick?.(g.key)} title={costLine(g)}>
            <div className="grow">
              <div className="row" style={{ gap: 8 }}>
                <span className="grow ellipsis mono small-text">{g.key}</span>
                <span className="mono small-text">{g.cost_usd === null ? "–" : `$${g.cost_usd.toFixed(2)}`}</span>
              </div>
              <div className="bar"><div style={{ width: `${((g.cost_usd ?? 0) / max) * 100}%` }} /></div>
              <div className="faint small-text">{g.runs} {g.runs === 1 ? "run" : "runs"} · {tokens(g.total_tokens)} tokens · {duration(g.duration_ms)}</div>
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
