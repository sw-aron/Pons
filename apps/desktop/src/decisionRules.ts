// Every chat's open decisions (L116), on this computer and the connected ones
// (L117). Chats are told apart by `repo`, which says the computer; a
// decision's id only means something in its chat. Pure, so `node --test
// src/decisionRules.test.mjs` covers it.

import type { Decision } from "./api";

/** A chat's open decisions, as its sidebar row last read them. */
export interface ChatDecisionsState {
  decisions: Decision[];
  /** Why they couldn't be read. */
  error: string | null;
  /** The chat's `decisions_rev` in that read (decision-sync); absent from
   * hosts older than it. */
  rev?: number;
}
export type DecisionsByChat = Record<string, ChatDecisionsState>;

export interface AllDecisions {
  byChat: DecisionsByChat;
  /** Answered or dismissed here -> the revision the reply gave it. Hidden
   * until a read at that revision or later, which already includes the
   * answer: then the read says, so one opened again shows. From a host
   * without revisions (undefined), until a read no longer has it. */
  closed: ReadonlyMap<string, number | undefined>;
}

export const NO_DECISIONS: AllDecisions = { byChat: {}, closed: new Map() };

const keyOf = (repo: string, d: Decision) => JSON.stringify([repo, d.id, d.created_at]);

const without = (repo: string, decisions: Decision[], closed: AllDecisions["closed"]) =>
  decisions.filter((d) => !closed.has(keyOf(repo, d)));

const chatOf = (key: string): string => JSON.parse(key)[0];

/** Whether a read at `rev` is older than one at `than`; unknown is never older. */
const older = (rev: number | undefined, than: number | undefined) =>
  rev !== undefined && than !== undefined && rev < than;

/** A chat was read; null: it isn't listed any more. A read older than the
 * one shown (an event or poll overtook it) keeps the decisions shown. */
export function chatRead({ byChat, closed }: AllDecisions, repo: string, state: ChatDecisionsState | null): AllDecisions {
  if (!state) {
    const { [repo]: _, ...rest } = byChat;
    return { closed, byChat: rest };
  }
  const shown = byChat[repo];
  if (shown && older(state.rev, shown.rev)) {
    return { closed, byChat: { ...byChat, [repo]: { ...shown, error: state.error } } };
  }
  // Not on a failed read, whose list may be empty for want of one.
  if (!state.error) {
    const read = new Set(state.decisions.map((d) => keyOf(repo, d)));
    const done = [...closed].filter(([k, rev]) => chatOf(k) === repo
      && (rev !== undefined && state.rev !== undefined ? state.rev >= rev : !read.has(k)));
    if (done.length) {
      const next = new Map(closed);
      for (const [k] of done) next.delete(k);
      closed = next;
    }
  }
  return { closed, byChat: { ...byChat, [repo]: { ...state, decisions: without(repo, state.decisions, closed) } } };
}

/** One was answered or dismissed here: `d` as the reply gave it (with its
 * `rev`). A read already that new (an event came first) needs no guard. */
export function decisionClosed(all: AllDecisions, repo: string, d: Decision): AllDecisions {
  const chat = all.byChat[repo];
  if (chat && d.rev !== undefined && chat.rev !== undefined && chat.rev >= d.rev) return all;
  const next = { ...all, closed: new Map(all.closed).set(keyOf(repo, d), d.rev) };
  // This list already hides earlier local closes; it is not a server read
  // acknowledging them. Keep their guards until an actual read arrives.
  return chat ? { ...next, byChat: { ...all.byChat, [repo]: {
    ...chat, decisions: without(repo, chat.decisions, next.closed),
  } } } : next;
}

export function openCount(byChat: DecisionsByChat) {
  return Object.values(byChat).reduce((n, c) => n + c.decisions.length, 0);
}

// The toggle by the composer, and the phone's guards against stray taps (L138).
// The phone has the same in apps/mobile/lib/decisionRules.ts; the tests run both.

/** One decision of a chat: a chat that starts over counts ids from 1 again. */
export const decisionKey = (d: Decision) => `${d.id}:${d.created_at}`;

/** A chat's status arrived: a read, an event, or a reply to something done
 * here. Its decisions replace the ones shown only if they're as new
 * (`decisions_rev`, decision-sync); an older one keeps the decisions shown
 * and brings the rest. */
export function statusRead<S extends { decisions?: Decision[]; decisions_rev?: number }>(shown: S | null, next: S): S {
  const [was, now] = [shown?.decisions_rev, next.decisions_rev];
  if (!shown || was === undefined || now === undefined || now >= was) return next;
  return { ...next, decisions: shown.decisions, decisions_rev: was };
}

/** Partial close replies guard just one decision, never the full read's revision. */
export interface DecisionStatus<S> {
  status: S | null;
  closed: ReadonlyMap<string, number | undefined>;
}

export function readDecisionStatus<S extends { decisions?: Decision[]; decisions_rev?: number }>(
  state: DecisionStatus<S>, next: S,
): DecisionStatus<S> {
  const status = statusRead(state.status, next);
  const closed = new Map(state.closed);
  const keys = new Set(next.decisions?.map(decisionKey));
  for (const [key, rev] of closed) {
    if (rev !== undefined && next.decisions_rev !== undefined
      ? next.decisions_rev >= rev : !keys.has(key)) closed.delete(key);
  }
  return { closed, status: { ...status, decisions: status.decisions?.filter((d) => !closed.has(decisionKey(d))) } };
}

export function closeDecisionStatus<S extends { decisions?: Decision[]; decisions_rev?: number }>(
  state: DecisionStatus<S>, done: Decision,
): DecisionStatus<S> {
  const { status } = state;
  if (done.rev !== undefined && status?.decisions_rev !== undefined && status.decisions_rev >= done.rev) return state;
  const closed = new Map(state.closed).set(decisionKey(done), done.rev);
  return { closed, status: status && { ...status, decisions: status.decisions?.filter((d) => !closed.has(decisionKey(d))) } };
}

/** The one the toggle previews. */
export function newestDecision(decisions: Decision[]): Decision | undefined {
  return [...decisions].sort((a, b) => b.created_at - a.created_at || b.id - a.id)[0];
}

export interface Panel {
  open: boolean;
  /** The decisions it last had. */
  keys: string[];
}

export const CLOSED_PANEL: Panel = { open: false, keys: [] };

/** The open decisions were read: the panel closes when none are left or one
 * wasn't there before. The same object when nothing changed. */
export function panelRead(panel: Panel, decisions: Decision[]): Panel {
  const keys = decisions.map(decisionKey);
  if (keys.length === panel.keys.length && keys.every((k, i) => k === panel.keys[i])) return panel;
  const arrived = keys.some((k) => !panel.keys.includes(k));
  return { keys, open: panel.open && keys.length > 0 && !arrived };
}

/** How long taps are ignored after the panel appears or changes. */
export const TAP_GUARD_MS = 600;

export const tapAllowed = (changedAt: number, now: number) => now - changedAt >= TAP_GUARD_MS;

/** How long a tapped answer waits, with Undo, before it's sent. */
export const UNDO_MS = 4000;

/** False when the timer fired so late (the app was suspended) that Undo was
 * never really on offer: nothing is sent then. */
export const stillSend = (tappedAt: number, now: number) => now - tappedAt <= UNDO_MS + 2000;
