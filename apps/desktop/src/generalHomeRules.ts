// Which chat General is (L117): the one General lives on one of the owner's
// computers, its home, and the others open that one. Which computer that is
// comes with the list of machines (`pons_core::general_home` settles it);
// this is what a computer does about it. Pure, so `node --test
// src/generalHomeRules.test.mjs` covers it.

import { GENERAL, machineRepo } from "./machineRoute.ts";

/** What matters of a computer (api.ts's Machine). */
export interface HomeMachine {
  id: string;
  name: string;
  this: boolean;
  online: boolean;
  state: string;
  os: string | null;
  removed?: boolean;
  /** General lives on it; missing from a backend that doesn't know. */
  general_home?: boolean;
  /** Its Pons knows about the one General. */
  one_general?: boolean;
}

/** "Use this computer's General for now", while its home (`home`) is away. */
export interface ForNow {
  home: string;
  /** Go back by itself once it can be used. */
  back: boolean;
}

export interface General<M extends HomeMachine = HomeMachine> {
  /** The chat: GENERAL here, or on another computer. */
  repo: string;
  /** The other computer it lives on; null for this one, or when each has its own. */
  home: M | null;
  /** It's this computer's for now, not the one on `home`. */
  forNow: ForNow | null;
}

const up = (m: HomeMachine) => m.online && m.state === "connected";

/** The other computer General lives on. Being away doesn't change it. */
function homeOf<M extends HomeMachine>(machines: M[]): M | null {
  return machines.find((m) => m.general_home && !m.this && !m.removed && m.state !== "excluded") ?? null;
}

/** null: the computers aren't listed yet, so it isn't known. */
export function generalOf<M extends HomeMachine>(machines: M[] | null, forNow: ForNow | null): General<M> | null {
  if (!machines) return null;
  const home = homeOf(machines);
  if (!home) return { repo: GENERAL, home: null, forNow: null };
  if (forNow?.home === home.id) return { repo: GENERAL, home, forNow };
  return { repo: machineRepo(home.id, GENERAL), home, forNow: null };
}

/** What's left of "for now": it's over when General lives elsewhere, or when the person asked to go back and now can. */
export function forNowLeft(machines: HomeMachine[] | null, forNow: ForNow | null): ForNow | null {
  if (!machines || !forNow) return forNow;
  const home = homeOf(machines);
  if (home?.id !== forNow.home) return null;
  return forNow.back && up(home) ? null : forNow;
}

const isWindows = (m: HomeMachine) => m.os?.toLowerCase() === "windows";

/** Every General that can be asked, the one that General opens first: this computer's and each connected
 * one's, whichever that one is. They're different chats, each with its own decisions. */
export function generals<M extends HomeMachine>(machines: M[] | null, general: General<M> | null): { repo: string; name: string }[] {
  const others = (machines ?? []).filter((m) => !m.this && !m.removed && up(m) && !isWindows(m))
    .map((m) => ({ repo: machineRepo(m.id, GENERAL), name: `General · ${m.name}` }));
  return [{ repo: GENERAL, name: general?.home ? "General · This computer" : "General" }, ...others]
    .sort((a, b) => Number(b.repo === general?.repo) - Number(a.repo === general?.repo));
}

/** The computers General can live on, this one first; with no other there's nothing to choose. */
export function homeChoices<M extends HomeMachine>(machines: M[]): M[] {
  const can = machines.filter((m) => m.general_home || (m.one_general && !m.removed
    && m.state !== "excluded" && m.state !== "refused" && !isWindows(m)));
  return can.some((m) => !m.this) ? can.sort((a, b) => Number(b.this) - Number(a.this)) : [];
}
