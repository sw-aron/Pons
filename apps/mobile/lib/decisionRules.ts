// Decisions (L116, L138): the toggle by the composer and the guards against
// stray taps. The same as the second half of apps/desktop/src/decisionRules.ts,
// whose tests (decisionRules.test.mjs) run this file too: change both.

import type { Decision } from "@pons/client";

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
