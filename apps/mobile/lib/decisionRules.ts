// Decisions (L116, L138): the toggle by the composer and the guards against
// stray taps. The same as the second half of apps/desktop/src/decisionRules.ts,
// whose tests (decisionRules.test.mjs) run this file too: change both.

import type { Decision } from "@pons/client";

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
