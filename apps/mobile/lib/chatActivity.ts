import type { ChatEntry } from "@pons/client";

/** Standalone running transitions belong in Activity. Keep terminal, mixed
 * and unknown events in the transcript, even if they mention progress. */
export function taskProgress(entry: ChatEntry): boolean {
  return entry.kind === "event" && entry.source === "task_progress" && entry.turn === undefined
    && /^Task t\d+ (sub-tasks|coder|tester|reviewer) running$/.test(entry.text);
}

/** Local transcript summaries. Never interpret a successful launch as a completed assignment. */
export interface Activity {
  title: string;
  detail: string;
  failed: boolean;
  agent: boolean;
  file?: { action: "read" | "edit"; path: string };
}

const labels: Record<string, string> = {
  Read: "Read file", Edit: "Edit file", Write: "Write file", Bash: "Run command",
  Glob: "Find files", Grep: "Search files", WebSearch: "Search the web",
  pons_status: "Check project status", pons_lanes: "List lanes", pons_agents: "List agents",
  pons_agent_log: "Check agent log", pons_agent_stop: "Stop agent", pons_lane_new: "Create lane",
  pons_edit: "Edit file", pons_land: "Land changes", pons_test: "Run checks",
  pons_review: "Review changes", pons_background: "Start background command",
  pons_background_output: "Check background command", pons_question: "Ask a question",
  pons_general_send: "Message project", pons_chat_send: "Message project",
};

export function brief(text: string): string {
  const first = text.trim().split(/\n/).find(line => line.trim()) ?? "";
  return first.replace(/^\s*(?:#+\s+|[-*]\s+)/, "").replace(/\*\*/g, "").trim();
}

export function activity(name: string, input: unknown, result?: { is_error: boolean; text: string }): Activity {
  const data = (input && typeof input === "object" ? input : {}) as Record<string, unknown>;
  const field = (...keys: string[]) => {
    for (const key of keys) {
      const value = data[key];
      if (typeof value === "string" && value.trim()) return value.trim();
    }
    return "";
  };
  const failed = !!result?.is_error;
  const agent = ["Agent", "Task", "pons_agent_start", "pons_agent_send", "pons_agent_queue"].includes(name);
  const target = field("lane", "name", "subagent_type", "agent");
  const task = field("description", "task", "message", "prompt", "issue");
  const detail = field("file_path", "path", "lane", "command", "pattern", "query", "url", "repo");
  if (agent) {
    const report = result?.text.trim();
    const native = name === "Agent" || name === "Task";
    const background = data.run_in_background === true;
    const label = !result || failed ? "Agent" : name === "pons_agent_start" || background ? "Started agent" :
      name === "pons_agent_send" ? "Messaged agent" : name === "pons_agent_queue" ? "Queued task" : "Agent report";
    const outcome = native && report && !background && !failed && !/^[{[]/.test(report) ? brief(report) : "";
    const title = [label, target, outcome || brief(task)].filter(Boolean).join(" · ");
    return { title, failed, agent, detail: [task, report].filter(Boolean).join("\n\n") };
  }
  const label = labels[name] || name.replace(/^pons_/, "").replace(/_/g, " ");
  const object = (data.path || data.file_path) ? detail.split("/").pop() || detail : detail;
  const title = [label, brief(object)].filter(Boolean).join(" · ");
  const path = field("file_path", "path");
  const action = name === "Read" ? "read" : ["Edit", "Write", "MultiEdit", "pons_edit"].includes(name) ? "edit" : null;
  return { title, file: action && path ? { action, path } : undefined, detail: [detail, failed && result?.text].filter(Boolean).join("\n"), failed, agent };
}

export function eventSummary(text: string, source: string) {
  const marker = "\n\nThe owner's instructions:\n";
  const at = text.indexOf(marker);
  const body = at < 0 ? text : text.slice(0, at);
  const instructions = at < 0 ? "" : text.slice(at + marker.length);
  const watched = body.startsWith("From the projects you're watching:");
  const clean = body.replace(/^From the projects you're watching:\s*/, "").trim();
  const lines = clean.split("\n").filter(line => line.trim());
  const line = brief(clean).replace(/\bagent_finished\b/g, "Agent finished").replace(/\bagent_started\b/g, "Agent started")
    .replace(/its main chat answered your message \d+: /, "");
  const updates = lines.filter(l => l.startsWith("- ")).length;
  const title = source === "exit" ? "Queued exit" : watched ? (updates > 1 ? updates + " project updates" : "Project update") : source.replace(/_/g, " ");
  return { title, line, details: lines.length > 1 || line !== clean ? clean : "", instructions };
}

export function chatReport(log: {
  running: boolean; exit_code: number | null; answer?: string | null;
  activity?: string; activity_truncated?: boolean; output: string; truncated: boolean; stderr?: string;
}) {
  const answer = log.running ? "" : log.answer?.trim() ?? "";
  const body = (log.activity ?? log.output).trim();
  const cut = log.activity === undefined ? log.truncated : log.activity_truncated;
  return {
    state: log.running ? "Working" : log.exit_code === 0 ? "Finished" : log.exit_code === null ? "Stopped" : "Failed · exit " + log.exit_code,
    answer,
    output: body === answer ? "" : (cut ? "…\n" : "") + body,
    warnings: log.stderr?.trim() ?? "",
  };
}

/** Count distinct paths, not repeated tool calls. Only quote explicit test totals. */
export function stepSummary(calls: Activity[], notes: string[]): string {
  const reads = new Set<string>();
  const edits = new Set<string>();
  for (const c of calls) {
    if (!c.file || c.failed) continue;
    (c.file.action === "read" ? reads : edits).add(c.file.path);
  }
  const counts = [
    reads.size && reads.size + " read",
    edits.size && edits.size + " edited",
  ].filter(Boolean);
  const tests = notes.join("\n").match(/^\s*\d+ (?:tests? )?(?:passed|failed)(?:, \d+ (?:passed|failed|skipped))*\.?\s*$/gim)?.at(-1)?.trim();
  const files = counts.length ? "Files · " + counts.join(", ") : "";
  return [files || (calls.length ? calls.length + " tool steps" : "Agent activity"), tests].filter(Boolean).join(" · ");
}
