// What a chat is running right now (#247, L136 part 2b): one compact row per
// command by the composer, with its elapsed time and a Stop button. Rows
// come from the chat status (`background_tasks`, `foreground_tasks`) and the
// transcript (the running turn's tool calls that have no result yet, so a
// long call shows even when it isn't a task Pons can stop). Pure, so `node
// --test src/runningRules.test.mjs` covers it. apps/mobile/lib/runningRules.ts
// is the same file for the phone (the test runs both): change both.

/** A task as the chat status lists it. */
export interface TaskLike {
  id: string;
  description?: string;
  command?: string | null;
  task_type?: string;
  /** Unix milliseconds, on the chat's computer. */
  started_at: number;
  tool_use_id?: string | null;
  /** The owner asked to stop it and it hasn't ended yet. */
  stopping?: boolean;
}

/** What the rows need of the chat status. */
export interface StatusLike {
  running?: boolean;
  turn?: number | null;
  background_tasks?: TaskLike[];
  foreground_tasks?: TaskLike[];
  /** The chat's computer's time when it answered. */
  host_now?: number | null;
}

/** What the rows need of a transcript entry. */
export interface EntryLike {
  kind: string;
  ts: number;
  turn?: number;
  id?: unknown;
  name?: string | null;
  input?: unknown;
}

export interface RunningRow {
  key: string;
  where: "foreground" | "background";
  /** One line, cut to fit. */
  text: string;
  /** The whole of it, for a tooltip. */
  full: string;
  /** When it started, on the chat's computer (unix ms). */
  startedAt: number;
  /** What `chat_task_stop` takes (a background task's id), or null: a call in the turn's foreground isn't
   * stopped on its own (a Bash call moves to the background after 30 s; stopping the turn stops it sooner). */
  stopId: string | null;
  stopping: boolean;
}

/** `text` on one line (runs of white space as one space), cut to `max` characters with "…". */
export function oneLine(text: string, max = 120): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > max ? `${flat.slice(0, Math.max(1, max - 1)).trimEnd()}…` : flat;
}

/** "8s", "3m 05s", "1h 02m". */
export function elapsedText(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, "0")}m`;
}

/** How far the chat's computer's clock is ahead of this one's, from a status it sent at `localNow`
 * (0 when it didn't say). Elapsed times are counted on its clock. */
export function hostSkew(hostNow: number | null | undefined, localNow: number): number {
  return typeof hostNow === "number" && Number.isFinite(hostNow) ? hostNow - localNow : 0;
}

const str = (v: unknown): string => (typeof v === "string" ? v : "");

/** A tool call in a few words: a Bash call's command, else the tool's name and what it works on. */
export function callLabel(name: string, input: unknown): string {
  const i = (input && typeof input === "object" ? input : {}) as Record<string, unknown>;
  if (name === "Bash") return str(i.command) || "Bash";
  // `mcp__pons__pons_lane_new` reads as `pons_lane_new`.
  const tool = name.startsWith("mcp__") ? name.split("__").slice(2).join("__") || name : name;
  const what = str(i.description) || str(i.file_path) || str(i.url) || str(i.pattern) || str(i.query) || str(i.prompt);
  return what ? `${tool} ${what}` : tool;
}

/** A task's text: its command, else Claude Code's description, else its id. */
function taskText(t: TaskLike): string {
  return (t.command ?? "").trim() || (t.description ?? "").trim() || t.id;
}

/** The rows, foreground (the running turn's calls) first, each group oldest first. */
export function runningRows(status: StatusLike | null | undefined, entries: EntryLike[], max = 120): RunningRow[] {
  if (!status) return [];
  const background = status.background_tasks ?? [];
  const rows: RunningRow[] = [];
  if (status.running && status.turn != null) {
    const answered = new Set<unknown>();
    for (const e of entries) if (e.kind === "tool_result") answered.add(e.id);
    // A call that went to the background is a background row.
    const moved = new Set(background.map((t) => t.tool_use_id).filter(Boolean));
    for (const e of entries) {
      if (e.kind !== "tool_call" || e.turn !== status.turn || answered.has(e.id) || moved.has(e.id as string)) continue;
      const full = callLabel(e.name ?? "tool", e.input);
      rows.push({
        key: `call:${String(e.id)}`,
        where: "foreground",
        text: oneLine(full, max),
        full,
        startedAt: e.ts,
        stopId: null,
        stopping: false,
      });
    }
  }
  const byStart = (a: RunningRow, b: RunningRow) => a.startedAt - b.startedAt;
  rows.sort(byStart);
  const bg: RunningRow[] = background.map((t) => {
    const full = taskText(t);
    return {
      key: `task:${t.id}`,
      where: "background",
      text: oneLine(full, max),
      full,
      startedAt: t.started_at,
      stopId: t.id,
      stopping: !!t.stopping,
    };
  });
  return [...rows, ...bg.sort(byStart)];
}

/** A Stop this app asked for: when (this computer's clock), and whether a status has said the task is stopping. */
export interface AskedStop {
  at: number;
  seen: boolean;
}
/** The stops this app asked for, by task id. */
export type Asked = Record<string, AskedStop>;
/** How long a Stop shows "Stopping…" on the click alone, before any status says the task is stopping. */
export const ASKED_UNSEEN_MS = 10_000;

/** What a row's Stop shows: nothing (it can't be stopped on its own), "stop", or "stopping" (asked, until the
 * task ends, or the stop is given up). */
export type StopState = "none" | "stop" | "stopping";

export function stopState(row: RunningRow, asked: Asked): StopState {
  if (!row.stopId) return "none";
  return row.stopping || asked[row.stopId] ? "stopping" : "stop";
}

/** `asked` after Stop on task `id` at `now`. */
export function askStop(asked: Asked, id: string, now: number): Asked {
  return { ...asked, [id]: { at: now, seen: false } };
}

/** `asked` after the stop request for `id` failed: its row offers Stop again. */
export function stopFailed(asked: Asked, id: string): Asked {
  const next = { ...asked };
  delete next[id];
  return next;
}

/** `asked` after new rows (a new status) at `now`: a task that's gone ended; one the status says is stopping is
 * "seen"; one it no longer says is stopping after it did, or never did within ASKED_UNSEEN_MS, had its stop given
 * up (Claude Code refused it or didn't end the task; the transcript says so), so its row offers Stop again.
 * Returns `asked` itself when nothing changed. */
export function nextAsked(asked: Asked, rows: RunningRow[], now: number): Asked {
  const byId = new Map<string, RunningRow>();
  for (const r of rows) if (r.stopId) byId.set(r.stopId, r);
  let changed = false;
  const next: Asked = {};
  for (const [id, a] of Object.entries(asked)) {
    const row = byId.get(id);
    const keep = !!row && (row.stopping || (!a.seen && now - a.at < ASKED_UNSEEN_MS));
    if (!keep) { changed = true; continue; }
    const seen = a.seen || row.stopping;
    if (seen !== a.seen) changed = true;
    next[id] = seen === a.seen ? a : { ...a, seen };
  }
  return changed ? next : asked;
}

/** A row's elapsed time now, counted on the chat's computer's clock. */
export function rowElapsed(row: RunningRow, localNow: number, skew: number): string {
  return elapsedText(localNow + skew - row.startedAt);
}
