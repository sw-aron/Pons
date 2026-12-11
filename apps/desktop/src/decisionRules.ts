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
}
export type DecisionsByChat = Record<string, ChatDecisionsState>;

export interface AllDecisions {
  byChat: DecisionsByChat;
  /** Answered or dismissed here: an answer asked for before that still has them. */
  closed: ReadonlySet<string>;
}

export const NO_DECISIONS: AllDecisions = { byChat: {}, closed: new Set() };

const keyOf = (repo: string, d: Decision) => JSON.stringify([repo, d.id, d.created_at]);

const without = (repo: string, decisions: Decision[], closed: ReadonlySet<string>) =>
  decisions.filter((d) => !closed.has(keyOf(repo, d)));

/** A chat was read; null: it isn't listed any more. */
export function chatRead({ byChat, closed }: AllDecisions, repo: string, state: ChatDecisionsState | null): AllDecisions {
  if (state) return { closed, byChat: { ...byChat, [repo]: { ...state, decisions: without(repo, state.decisions, closed) } } };
  const { [repo]: _, ...rest } = byChat;
  return { closed, byChat: rest };
}

/** One was answered or dismissed here. */
export function decisionClosed(all: AllDecisions, repo: string, d: Decision): AllDecisions {
  const next = { ...all, closed: new Set(all.closed).add(keyOf(repo, d)) };
  return all.byChat[repo] ? chatRead(next, repo, all.byChat[repo]) : next;
}

export function openCount(byChat: DecisionsByChat) {
  return Object.values(byChat).reduce((n, c) => n + c.decisions.length, 0);
}

// The toggle by the composer, and the phone's guards against stray taps (L138).
// The phone has the same in apps/mobile/lib/decisionRules.ts; the tests run both.

/** One decision of a chat: a chat that starts over counts ids from 1 again. */
export const decisionKey = (d: Decision) => `${d.id}:${d.created_at}`;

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
