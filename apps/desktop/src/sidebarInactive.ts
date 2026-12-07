// Which of a project's sidebar rows are inactive, so they fold away under
// "Inactive · N". Only what's shown changes: nothing is archived, and a row
// comes back by itself on the next poll after it becomes active.

import type { AgentQueue, AgentRun, ChatApproval, LaneView, QueueEntry, TaskView } from "./api";

/** Everything the rule looks at. `null` means "not known" (a request failed
 * or hasn't answered), and what isn't known keeps rows visible. */
export interface SidebarFacts {
  lanes: LaneView[] | null;
  tasks: TaskView[];
  /** The repo's agent runs, newest first. */
  runs: AgentRun[] | null;
  /** Lanes' agent queues (#80). A lane that's missing here isn't known. */
  agentQueues: Record<string, AgentQueue | null>;
  /** The landing queue. */
  landingQueue: QueueEntry[] | null;
  /** Permission requests and questions waiting for a person. */
  approvals: ChatApproval[] | null;
  /** The lane on screen, if it's one of this repo's. */
  openLane: string | null;
}

/** The names of the inactive lanes and the ids of the inactive root tasks.
 *
 * A lane is inactive only when its work landed and nothing has happened
 * since. "done" in the sidebar isn't enough: it only means the agent exited
 * well, and its changes may not have landed.
 *
 * A task is inactive only when it and all its sub-tasks are finished and none
 * of its lanes holds anything: each has been removed or has landed. Empty
 * open lanes are not evidence of completed work. */
export function inactiveRows(f: SidebarFacts): { lanes: Set<string>; tasks: Set<string> } {
  const { lanes, runs, landingQueue, approvals } = f;
  // Can't tell: everything stays visible.
  if (!lanes || !runs || !landingQueue || !approvals) return { lanes: new Set(), tasks: new Set() };
  const byName = new Map(lanes.map((l) => [l.name, l]));

  /** Nothing in the lane is unlanded, under way or waiting for someone. */
  const quiet = (l: LaneView): boolean => {
    if (l.name === f.openLane) return false;
    // Unlanded changes, or a conflict to resolve.
    if (l.files.length > 0 || l.has_conflict) return false;
    // An agent is running, or ran since the landing. Landing gives the lane a
    // new change id, so a run on an earlier change was settled by it, however
    // it ended. A run that doesn't say which change it was on isn't known.
    if (runs.some((r) => r.lane === l.name && (r.running || !r.change_id || r.change_id === l.change_id))) return false;
    // Agents waiting in the lane, or its queue paused after a failure.
    const queue = f.agentQueues[l.name];
    if (!queue || queue.items.length > 0 || queue.paused || queue.current?.running) return false;
    // In the landing queue, waiting or failed.
    if (landingQueue.some((q) => q.lane === l.name)) return false;
    // Its agent asked for permission or an answer.
    return !approvals.some((a) => a.lane === l.name && a.status === "pending");
  };

  const laneInactive = (l: LaneView): boolean => {
    // "landed" until the lane gets a new intent. An open lane without changes
    // may be new, or its agent's answer may be the result: it stays.
    if (l.status !== "landed" || !quiet(l)) return false;
    return true;
  };

  const taskInactive = (t: TaskView): boolean => {
    if (t.status !== "done" && t.status !== "landed") return false;
    const names = new Set([t.lane, t.combined_lane,
      ...(t.attempts ?? []).map((a) => a.lane),
      ...(t.step_runs ?? []).map((s) => s.lane)]);
    return [...names].every((name) => {
      if (!name) return true;
      if (name === f.openLane || runs.some((r) => r.lane === name && r.running) ||
        landingQueue.some((q) => q.lane === name) ||
        approvals.some((a) => a.lane === name && a.status === "pending")) return false;
      const lane = byName.get(name);
      // Removed lanes were explicitly dropped; existing lanes must have landed.
      return !lane || laneInactive(lane);
    }) && (t.tasks ?? []).every(taskInactive);
  };

  return {
    lanes: new Set(lanes.filter(laneInactive).map((l) => l.name)),
    tasks: new Set(f.tasks.filter(taskInactive).map((t) => t.id)),
  };
}
