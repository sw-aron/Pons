// What waits for the owner in every project (L119), on this computer and the
// others that are connected (L117): one poll of each computer for all of its
// projects, shared by the General chat, the Decisions page and the sidebar.
// Approvals and questions, and secret requests (L120) since they wait too.

import { useSyncExternalStore } from "react";
import { api, machineStore, machineUp, onEvent, type Machine, type MachineEvent, type ProjectWaiting, type RepoEntry } from "./api";
import { msLeft, ticks } from "./hostClock";
import { parseRepo } from "./machineRoute";
import { repoLabels } from "./ui";
import { waitingItems, waitingSecrets, type WaitingItem, type WaitingSecret } from "./waitingRules";

const POLL_MS = 2000;
// Asking another computer costs a check of it: soon after something happens
// there, and otherwise now and then.
const EVENT_MS = 3000;
const REMOTE_MS = 30_000;

export interface Waiting {
  /** Approvals and questions. */
  items: WaitingItem[];
  /** Secret requests (L120), filled in on the asking chat's card. */
  secrets: WaitingSecret[];
  /** Projects that couldn't be read. */
  failed: ProjectWaiting[];
}

/** How many things wait, of every kind. */
export const waitingCount = (w: Waiting): number => w.items.length + w.secrets.length;

/** One computer's. */
interface Source {
  projects: ProjectWaiting[];
  asked: number;
  loaded: number;
  last: string;
  inFlight: number;
  /** When it was last asked (`ticks`: a clock that's put back must not stop the asking). */
  at: number;
  /** Something happened there since. */
  news: boolean;
}

/** By computer; "" is this one. */
const sources = new Map<string, Source>();
const sourceOf = (id: string): Source => {
  let s = sources.get(id);
  if (!s) sources.set(id, (s = { projects: [], asked: 0, loaded: 0, last: "", inFlight: 0, at: -Infinity, news: true }));
  return s;
};

let shown: Waiting = { items: [], secrets: [], failed: [] };
// Answered here, until a poll no longer has them.
const answered = new Set<string>();
const listeners = new Set<() => void>();
let timer: number | null = null;
let stops: (() => void)[] = [];

/** The other computers to ask. One with an older Pons can't say; one that's away has nothing that could be answered. */
const others = (): Machine[] => (machineStore.get() ?? []).filter((m) => !m.this && !m.removed && m.one_general && machineUp(m));

function show() {
  const lists = [sourceOf("").projects, ...others().map((m) => sourceOf(m.id).projects.map((p) => ({ ...p, machine: m.name })))];
  const projects = lists.flat();
  const labels = new Map(lists.flatMap((list) => [...repoLabels(list.map((p) => ({ path: p.repo, name: p.name }) as RepoEntry))]));
  shown = {
    items: waitingItems(projects, labels, answered),
    secrets: waitingSecrets(projects, labels, answered),
    failed: projects.filter((p) => p.error),
  };
  listeners.forEach((l) => l());
}

async function reload(id: string): Promise<void> {
  const s = sourceOf(id);
  const mine = ++s.asked;
  s.inFlight++;
  s.at = ticks();
  s.news = false;
  const next = await api.generalWaiting(id || null).catch(() => null).finally(() => { s.inFlight--; });
  // Failure isn't new chat activity. Retry on the ordinary interval unless
  // an actual event arrived while this request was in flight.
  // A slow answer from before a newer one would bring back what's settled.
  if (!next || mine < s.loaded) return;
  s.loaded = mine;
  const text = JSON.stringify(next.map((p) => ({ ...p, host_now: undefined })));
  // Another computer's time came with it, which may show or hide some.
  if (text === s.last) return id ? show() : undefined;
  s.last = text;
  s.projects = next;
  const all = [...sources.values()].flatMap((x) => x.projects);
  const present = new Set([...waitingItems(all, new Map(), new Set()), ...waitingSecrets(all, new Map(), new Set())].map((i) => i.key));
  for (const key of answered) if (!present.has(key)) answered.delete(key);
  show();
}

/** Look again now (an approval in `repo` was answered). A failure keeps what was read. */
export const reloadWaiting = (repo: string): Promise<void> => {
  const id = parseRepo(repo).machine ?? "";
  return !id || others().some((m) => m.id === id) ? reload(id) : Promise.resolve();
};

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
  if (shown.items.some((i) => msLeft(i.repo, i.approval.expires_at) <= 0)
    || shown.secrets.some((s) => s.request.expires_at != null && msLeft(s.repo, s.request.expires_at) <= 0)) show();
  if (document.hidden) return;
  if (!sourceOf("").inFlight) void reload("");
  for (const { id } of others()) {
    const s = sourceOf(id);
    if (!s.inFlight && ticks() - s.at >= (s.news ? EVENT_MS : REMOTE_MS)) void reload(id);
  }
};

/** Another computer came, went or was renamed. */
const machinesChanged = () => {
  const up = others().map((m) => m.id);
  // One that's away may have settled anything by the time it's back.
  for (const id of sources.keys()) if (id && !up.includes(id)) sources.delete(id);
  show();
};

const machineEvent = ({ machine, event }: MachineEvent) => {
  if (event?.type !== "chat") return;
  // A turn's ordinary entries change nothing here.
  const entry = event.entry as { kind?: string } | undefined;
  if (event.event !== "entry" || entry?.kind?.startsWith("approval") || entry?.kind === "secret_request") sourceOf(machine).news = true;
};

function subscribe(listener: () => void) {
  listeners.add(listener);
  if (timer === null) {
    stops = [machineStore.subscribe(machinesChanged), onEvent<MachineEvent>("pons://machine-event", machineEvent)];
    poll();
    timer = window.setInterval(poll, POLL_MS);
    document.addEventListener("visibilitychange", poll);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size || timer === null) return;
    clearInterval(timer);
    timer = null;
    stops.forEach((stop) => stop());
    document.removeEventListener("visibilitychange", poll);
  };
}

export function useWaiting(): Waiting {
  return useSyncExternalStore(subscribe, () => shown);
}
