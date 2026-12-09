// The one General chat (L117), for the views: which chat it is right now, and
// "Use this computer's General for now". generalHomeRules.ts decides.

import { useSyncExternalStore } from "react";
import { machineStore, type Machine } from "./api";
import { forNowLeft, generalOf, type ForNow, type General } from "./generalHomeRules";

// Kept on this computer.
const KEY = "pons.generalForNow";

function remembered(): ForNow | null {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "null") as Partial<ForNow> | null;
    return typeof saved?.home === "string" ? { home: saved.home, back: !!saved.back } : null;
  } catch {
    return null;
  }
}

let forNow = remembered();
let current: General<Machine> | null = null;
const listeners = new Set<() => void>();
let started = false;

function remember(next: ForNow | null) {
  forNow = next;
  try {
    if (next) localStorage.setItem(KEY, JSON.stringify(next));
    else localStorage.removeItem(KEY);
  } catch { /* not remembered */ }
}

function look() {
  const left = forNowLeft(machineStore.get(), forNow);
  if (left !== forNow) remember(left);
  const next = generalOf(machineStore.get(), forNow);
  if (JSON.stringify(next) === JSON.stringify(current)) return;
  current = next;
  listeners.forEach((l) => l());
}

function set(next: ForNow | null) {
  remember(next);
  look();
}

/** "Use this computer's General for now": the one on `home` is away. */
export const stayOnThis = (home: string) => set({ home, back: false });
/** Back to the one General: now, or as soon as its computer can be used. */
export const goBack = (when: "now" | "once it's up") => {
  if (forNow) set(when === "now" ? null : { ...forNow, back: true });
};
/** Not by itself after all. */
export const dontGoBack = () => { if (forNow) set({ ...forNow, back: false }); };

/** Which chat General is; null until the computers are listed. */
export function useGeneral(): General<Machine> | null {
  return useSyncExternalStore(subscribe, () => current);
}

function subscribe(l: () => void) {
  if (!started) {
    started = true;
    machineStore.subscribe(look);
    look();
  }
  listeners.add(l);
  return () => { listeners.delete(l); };
}
