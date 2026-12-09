// Approvals expire by the clock of the computer that asked, which may not be
// this one's (L117). Another computer says its time with them (`host_now`);
// what's kept here is how far ahead of this app's own count that is, so this
// computer's clock, right or wrong, has no part in it.
// `node --test src/hostClock.test.mjs` covers it.

import { parseRepo } from "./machineRoute.ts";

// A bigger difference than the two clocks have by themselves.
const JUMP_MS = 1000;

let wall = Date.now();
let steady = performance.now();
let count = 0;

/** Milliseconds since the app started, this computer's sleep included. Never goes back. */
export function ticks(): number {
  const w = Date.now();
  const s = performance.now();
  // `performance.now` doesn't follow changes of the clock, but may stop
  // during sleep, which looks like the clock going forward. Either way
  // what's known of other computers is old, and is asked for again.
  count += w - wall - (s - steady) > JUMP_MS ? w - wall : Math.max(0, s - steady);
  wall = w;
  steady = s;
  return count;
}

/** How far each computer's time is ahead of `ticks`. */
const ahead = new Map<string, number>();

/** A computer said its time, in an answer to what was asked at `sent` (`ticks`). */
export function heardTime(machine: string, sent: number, time: number) {
  // It was that time there somewhere between asking and now. What's known
  // stands if it agrees: slow answers would otherwise move it about.
  const least = time - ticks();
  const most = time - sent;
  ahead.set(machine, Math.min(Math.max(ahead.get(machine) ?? least, least), most));
}

const timeIn = (v: unknown): number[] => {
  const t = (v as { host_now?: unknown } | null | undefined)?.host_now;
  return typeof t === "number" && Number.isFinite(t) ? [t] : [];
};

/** The time in a reply, if it has one: a chat's status, what has one, or what waits in each project. */
export function replyTime(reply: unknown): number | null {
  const times = Array.isArray(reply) ? reply.flatMap(timeIn)
    : [...timeIn(reply), ...timeIn((reply as { status?: unknown } | null | undefined)?.status)];
  return times.length ? times.reduce((a, b) => Math.max(a, b)) : null;
}

/** How long is left until `at`, a time on the computer `repo` is on. Infinity: that computer hasn't
 * said its time (an older Pons), so it's left to it to say what expired. */
export function msLeft(repo: string, at: number): number {
  const { machine } = parseRepo(repo);
  if (!machine) return at - Date.now();
  const by = ahead.get(machine);
  return by === undefined ? Infinity : at - (ticks() + by);
}
