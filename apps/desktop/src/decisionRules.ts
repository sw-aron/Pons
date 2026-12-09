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
