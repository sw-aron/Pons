// What waits for the owner in every project (L119): one poll for all of
// them, shared by the General chat, the Decisions page and the sidebar.

import { useSyncExternalStore } from "react";
import { api, type ProjectWaiting, type RepoEntry } from "./api";
import { repoLabels } from "./ui";
import { waitingItems, type WaitingItem } from "./waitingRules";

const POLL_MS = 2000;

export interface Waiting {
  items: WaitingItem[];
  /** Projects that couldn't be read. */
  failed: ProjectWaiting[];
}

let projects: ProjectWaiting[] = [];
let shown: Waiting = { items: [], failed: [] };
// Answered here, until a poll no longer has them.
const answered = new Set<string>();
const listeners = new Set<() => void>();
let timer: number | null = null;
let asked = 0;
let loaded = 0;
let last = "";
let inFlight = 0;

function show() {
  const labels = repoLabels(projects.map((p) => ({ path: p.repo, name: p.name }) as RepoEntry));
  shown = { items: waitingItems(projects, labels, answered), failed: projects.filter((p) => p.error) };
  listeners.forEach((l) => l());
}

/** Look again now (an approval was answered). A failure keeps what was read. */
export async function reloadWaiting(): Promise<void> {
  const mine = ++asked;
  inFlight++;
  const next = await api.generalWaiting().catch(() => null).finally(() => { inFlight--; });
  // A slow answer from before a newer one would bring back what's settled.
  if (!next || mine < loaded) return;
  loaded = mine;
  const text = JSON.stringify(next);
  if (text === last) return;
  last = text;
  projects = next;
  const present = new Set(waitingItems(next, new Map(), new Set()).map((i) => i.key));
  for (const key of answered) if (!present.has(key)) answered.delete(key);
  show();
}

/** It's answered, or can't be any more: clear it at once. */
export function waitingAnswered(key: string) {
  answered.add(key);
  show();
}

// When one leaves a list, the next moves under the pointer: a click on its way
// (or a double click's second half) must not answer that one.
export const SETTLE_MS = 600;
let movedAt = -Infinity;
/** What can be answered just changed place. */
export const moved = () => { movedAt = performance.now(); };
export const justMoved = () => performance.now() - movedAt < SETTLE_MS;

const poll = () => {
  // Expire locally even while the daemon is unreachable. Slow polls must
  // not accumulate another full-project read every two seconds.
  if (shown.items.some((i) => i.approval.expires_at <= Date.now())) show();
  if (!document.hidden && !inFlight) void reloadWaiting();
};

function subscribe(listener: () => void) {
  listeners.add(listener);
  if (timer === null) {
    poll();
    timer = window.setInterval(poll, POLL_MS);
    document.addEventListener("visibilitychange", poll);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size || timer === null) return;
    clearInterval(timer);
    timer = null;
    document.removeEventListener("visibilitychange", poll);
  };
}

export function useWaiting(): Waiting {
  return useSyncExternalStore(subscribe, () => shown);
}
