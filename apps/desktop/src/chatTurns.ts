import type { ChatEntry, ChatStatus } from "./api";

type Event = Extract<ChatEntry, { kind: "event" }>;
type Call = Extract<ChatEntry, { kind: "tool_call" }>;
type Result = Extract<ChatEntry, { kind: "tool_result" }>;
type End = Extract<ChatEntry, { kind: "turn_end" }>;

export interface Activity {
  events: Event[];
  calls: Call[];
  quiet?: End;
}

export function callKey(entry: Call | Result): string {
  return `${entry.turn ?? "legacy"}:${entry.id}`;
}

// agent_finished also covers nonzero exits. Only fold known successes.
// Unknown kinds, mixed batches and requests for attention stay in place.
function routine(e: Event): boolean {
  // Only the standalone, daemon-verified running transition is panel-only.
  // Never suppress a mixed batch, changed format or terminal task status.
  if (e.source === "task_progress") {
    return e.turn === undefined && /^Task t\d+ (sub-tasks|coder|tester|reviewer) running$/.test(e.text);
  }
  return e.source.split(",").every((s) => ["agent_finished", "landed", "lane_ready", "chat_reply"].includes(s))
    && !/\b(fail(?:ed|ure)?|error|warning|blocked|denied|approval|unsafe|question|decision|secret|permission|sign in|action required)\b/i.test(e.text)
    && (!e.source.includes("chat_reply") || !/[?？]/.test(e.text))
    && (!e.source.includes("agent_finished") || /\b(agent|fixer) finished in\b/i.test(e.text));
}

function completed(end: End): boolean {
  return !end.stopped && !end.error && end.exit_code === 0;
}

/** Derive rows from the persisted transcript, including partial history.
 * Index once per update, independent of the order tools finish in. */
export function turnActivity(entries: ChatEntry[]) {
  const results = new Map<string, Result>();
  const calls = new Set<string>();
  const events = new Map<number, Event>();
  const spoke = new Set<number>();
  const hidden = new Set<number>();
  const groups = new Map<number, Activity>();
  const byTurn = new Map<number, Activity>();
  const inputs = new Map<number, number[]>();
  const ends = new Map<number, End>();
  const problems = new Set<number>();
  const latestText = new Map<number, string>();
  for (const e of entries) {
    if (e.kind === "tool_result") results.set(callKey(e), e);
    if (e.kind === "tool_call") calls.add(callKey(e));
    if (e.kind === "event" && routine(e)) {
      events.set(e.seq, e);
      // Panel-only entries never get turn_start or turn_input.
      hidden.add(e.seq);
    }
    if (e.turn === undefined) continue;
    if (e.kind === "turn_start" || e.kind === "turn_input") {
      const messages = inputs.get(e.turn) ?? [];
      messages.push(...(e.messages ?? []));
      inputs.set(e.turn, messages);
    }
    if (e.kind === "turn_end") ends.set(e.turn, e);
    if (e.kind === "assistant" && e.text.trim()) {
      spoke.add(e.turn);
      if (latestText.get(e.turn) === e.text) hidden.add(e.seq);
      latestText.set(e.turn, e.text);
    }
    if (e.kind === "tool_result" && e.is_error) problems.add(e.turn);
  }
  for (const e of entries) {
    if (e.kind === "tool_result" && calls.has(callKey(e))) hidden.add(e.seq);
    if (e.turn === undefined) continue;
    const turn = e.turn;
    const group = byTurn.get(turn) ?? { calls: [], events: [] };
    if (e.kind === "turn_start" || e.kind === "turn_input") {
      for (const id of e.messages ?? []) {
        const event = events.get(id);
        if (event) group.events.push(event);
      }
    } else if (e.kind === "tool_call" && !results.get(callKey(e))?.is_error) {
      group.calls.push(e);
      hidden.add(e.seq);
    }
    if (!byTurn.has(turn) && (group.calls.length || group.events.length)) {
      groups.set(e.seq, group);
      byTurn.set(turn, group);
    }
  }
  for (const [turn, group] of byTurn) {
    const end = ends.get(turn);
    const messages = inputs.get(turn);
    if (end && completed(end) && !end.result?.trim() && !spoke.has(turn) && !problems.has(turn)
        && messages?.length && messages.every((id) => events.has(id))) {
      group.quiet = end;
      hidden.add(end.seq);
    }
  }
  return { groups, results, spoke, hidden };
}

export interface Suggestions { seq: number; items: string[] }

/** Only suggest follow-ups to the latest successful owner turn, with no
 * additional model request. Never turn model-supplied text into an action. */
export function suggestions(entries: ChatEntry[], status: ChatStatus | null): Suggestions | null {
  const end = entries.at(-1);
  if (!status || status.running || status.queued || status.decisions?.length || status.approvals?.length
    || end?.kind !== "turn_end" || end.seq !== status.last_seq || !completed(end) || end.turn === undefined) return null;
  const messages = new Set<number>();
  let answer = "";
  for (const e of entries) {
    if (e.turn !== end.turn) continue;
    if (e.kind === "turn_start" || e.kind === "turn_input") {
      for (const id of e.messages ?? []) messages.add(id);
    }
    if (e.kind === "assistant" && e.text.trim()) answer = e.text;
  }
  if (!entries.some((e) => e.kind === "user" && messages.has(e.seq) && e.from.startsWith("human:"))) return null;
  const text = (end.result?.trim() || answer).replace(/```[\s\S]*?(?:```|$)/g, "").trim();
  if (!text || /\b(resolved|fixed|now pass(?:es|ing)?|all (?:checks|tests) pass(?:ed)?|no (?:failures|blockers|checks? failed|tests? failed)|(?:0|zero) (?:checks?|tests?) failed|no longer blocked)\b/i.test(text)) return null;
  const items: string[] = [];
  if (/\b(?:(?:checks?|tests?|build) (?:is |are )?fail(?:ed|ing)|failed (?:checks?|tests?|build))\b/i.test(text)) items.push("Show the failed check");
  if (/\b(?:blocked (?:by|on)|waiting for permission|requires approval)\b/i.test(text)) items.push("Explain the blocker");
  if (/\b(?:two options|trade-offs|alternatives are)\b/i.test(text)) items.push("Compare the options");
  return items.length ? { seq: end.seq, items } : null;
}
