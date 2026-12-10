// The sidebar's live work under each project (#81): the task tree (#79)
// folds, problems (worker lanes, and lanes outside any task) are single rows
// with their current status line underneath. Every row is labelled by its
// goal; roles only appear in the status line ("coder · running 3m").

import { FoldIcon } from "./icons";
import type { AgentRun, LaneView, TaskView } from "./api";
import type { Route } from "./App";
import { openContextMenu } from "./contextMenu";
import { collapse, laneMenu, taskKey } from "./menus";
import { matchesSearch } from "./sidebarAdd";

/** Every lane a task tree uses: own lanes, attempts, combined lanes, steps. */
export function taskLanes(tasks: TaskView[], into = new Set<string>()): Set<string> {
  for (const t of tasks) {
    if (t.lane) into.add(t.lane);
    if (t.combined_lane) into.add(t.combined_lane);
    for (const a of t.attempts ?? []) into.add(a.lane);
    for (const s of t.step_runs ?? []) into.add(s.lane);
    taskLanes(t.tasks ?? [], into);
  }
  return into;
}

/** "3m", "2h", "4d": time since a unix timestamp. */
function elapsed(since: number): string {
  const s = Math.max(0, Date.now() / 1000 - since);
  if (s < 60) return `${Math.max(1, Math.floor(s))}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

const attemptName = (n: number) => `attempt ${String.fromCharCode(64 + Math.min(Math.max(n, 1), 26))}`;
const finished = (t: TaskView) => t.status === "done" || t.status === "landed";

/** The lane a task's row opens: a worker's current attempt, else its own
 * lane (a coordinator's chat lives there). Null: the project's main chat. */
export function taskLane(t: TaskView): string | null {
  const attempts = t.attempts ?? [];
  return attempts.length ? attempts[attempts.length - 1].lane : t.lane ?? null;
}

/** When the current step (or attempt) started, for "running 3m"; a root's
 * own lane has no attempts, so its latest agent run says. */
function stepStarted(t: TaskView, runOf?: (lane: string) => AgentRun | undefined): number | null {
  const runs = (t.step_runs ?? []).filter((r) => r.role === t.step);
  if (runs.length) return runs[runs.length - 1].started_at;
  const attempts = t.attempts ?? [];
  if (attempts.length) return attempts[attempts.length - 1].started_at;
  const run = t.lane ? runOf?.(t.lane) : undefined;
  return run?.running ? run.started_at : null;
}

/** The task's status line: "coder · running 3m", "tester · waiting on 2",
 * "attempt B · reviewer · running", "ready for tester", "done", "failed". */
export function taskStatusLine(t: TaskView, runOf?: (lane: string) => AgentRun | undefined): string {
  const parts: string[] = [];
  if (t.kind === "worker" && t.attempt >= 2) parts.push(attemptName(t.attempt));
  const subs = t.tasks ?? [];
  switch (t.status) {
    case "running":
      if (t.step === "subtasks" || (!t.step && subs.length)) {
        const ran = new Set((t.step_runs ?? []).map((r) => r.role));
        const next = (t.steps ?? []).find((s) => !ran.has(s));
        const waiting = subs.filter((c) => !finished(c)).length;
        parts.push(next ? `${next} · waiting on ${waiting}` : `waiting on ${waiting}`);
      } else {
        const started = stepStarted(t, runOf);
        parts.push(t.step ?? "agent", started ? `running ${elapsed(started)}` : "running");
      }
      break;
    case "ready":
      parts.push(t.step ? `ready for ${t.step}` : "ready");
      break;
    default:
      parts.push(t.status);
  }
  return parts.join(" · ");
}

/** A lane's status line from its latest agent run: "coder · running 3m",
 * "done", "failed", else what it holds. */
export function laneStatusLine(lane: LaneView, run: AgentRun | undefined): string {
  if (run?.running) {
    const who = run.role && !["orchestrator", "coordinator", "worker"].includes(run.role) ? run.role : run.agent;
    return `${who} · running ${elapsed(run.started_at)}`;
  }
  if (lane.has_conflict) return "conflict";
  if (run && run.exit_code !== null) return run.exit_code === 0 ? "done" : "failed";
  if (run && !run.running && run.exit_code === null) return "stopped";
  return lane.files.length ? `${lane.files.length} file${lane.files.length === 1 ? "" : "s"} changed` : "no changes";
}

/** The tasks a search keeps: those whose goal matches, with their ancestors. */
function filterTasks(tasks: TaskView[], query: string): TaskView[] {
  if (!query) return tasks;
  return tasks.flatMap((t) => {
    if (matchesSearch(t.goal, query)) return [t];
    const tasks = filterTasks(t.tasks ?? [], query);
    return tasks.length ? [{ ...t, tasks }] : [];
  });
}

function Mark({ folder, folded, status, onToggle }: { folder: boolean; folded: boolean; status: string; onToggle: () => void }) {
  if (folder) {
    return (
      <span className="task-mark faint" title={folded ? "Expand" : "Collapse"}
        onClick={(e) => { e.stopPropagation(); onToggle(); }}>
        <FoldIcon folded={folded} />
      </span>
    );
  }
  const dot = status === "running" ? "dot pulse" : status === "done" || status === "landed" ? "dot acc" : "dot";
  return <span className="task-mark"><span className={dot} style={{ opacity: status === "running" ? 1 : 0.6 }} /></span>;
}

export function TaskRows(props: {
  repo: string;
  tasks: TaskView[];
  route: Route | null;
  go: (r: Route) => void;
  collapsed: Record<string, boolean>;
  query: string;
  /** A lane's latest agent run. */
  runOf?: (lane: string) => AgentRun | undefined;
}) {
  const { repo, route, go, collapsed, query } = props;
  const row = (t: TaskView, depth: number): React.ReactNode => {
    const subs = t.tasks ?? [];
    const folder = subs.length > 0;
    const folded = folder && !query && !!collapsed[taskKey(repo, t.id)];
    const lane = taskLane(t);
    const active = lane
      ? route?.kind === "lane" && route.repo === repo && route.lane === lane
      : false;
    const open = () => go(lane ? { kind: "lane", repo, lane } : { kind: "repo", repo, tab: "chat" });
    const line = taskStatusLine(t, props.runOf);
    return (
      <div key={t.id}>
        <button
          className={`side-item task-row ${active ? "active" : ""}`}
          style={{ paddingLeft: 26 + depth * 14 }}
          onClick={open}
          title={`${t.goal}\n${line}${t.reason ? `\n${t.reason}` : ""}`}
          onContextMenu={(e) => openContextMenu(e, [
            { label: folder ? (lane ? "Open coordinator chat" : "Open main chat") : "Open lane", onSelect: open },
            ...(folder ? [{ label: folded ? "Expand" : "Collapse", onSelect: () => collapse.toggle(taskKey(repo, t.id)) }] : []),
          ])}
        >
          <Mark folder={folder} folded={folded} status={t.status} onToggle={() => collapse.toggle(taskKey(repo, t.id))} />
          <span className="grow task-text">
            <span className="task-goal">{t.goal}</span>
            {!folded && <span className={`task-status ${t.status === "failed" ? "strong" : ""}`}>{line}</span>}
          </span>
          {folded && <span className="meta">{subs.filter(finished).length}/{subs.length} done</span>}
        </button>
        {folder && !folded && subs.map((c) => row(c, depth + 1))}
      </div>
    );
  };
  return <>{filterTasks(props.tasks, query).map((t) => row(t, 0))}</>;
}

export function LaneRow(props: {
  repo: string;
  lane: LaneView;
  run: AgentRun | undefined;
  route: Route | null;
  go: (r: Route) => void;
  remove: () => void;
  /** Lane menu's "Clean build output…"; the caller asks and shows errors. */
  clean?: () => void;
}) {
  const { repo, lane, run, route, go } = props;
  const active = route?.kind === "lane" && route.repo === repo && route.lane === lane.name;
  const line = laneStatusLine(lane, run);
  const open = () => go({ kind: "lane", repo, lane: lane.name });
  return (
    <button
      className={`side-item task-row ${active ? "active" : ""}`}
      style={{ paddingLeft: 26 }}
      onClick={open}
      title={`${lane.intent || lane.name}\n${line}`}
      onContextMenu={(e) => openContextMenu(e, laneMenu({ repo, path: lane.path, open, remove: props.remove, clean: props.clean }))}
    >
      <span className="task-mark">
        <span className={run?.running ? "dot pulse" : "dot"} style={{ opacity: run?.running ? 1 : 0.6 }} />
      </span>
      <span className="grow task-text">
        <span className="task-goal">{lane.intent || lane.name}</span>
        <span className={`task-status ${line === "failed" || line === "conflict" ? "strong" : ""}`}>{line}</span>
      </span>
    </button>
  );
}
