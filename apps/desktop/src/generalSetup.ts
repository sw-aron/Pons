// Where setting up the general chat stands on this computer (L118): one
// state for the sidebar's General row and its page. generalSetupRules.ts
// decides what shows; views/GeneralSetup.tsx is the page.

import { useEffect, useState, useSyncExternalStore } from "react";
import { api, errorText, type ChatStatus } from "./api";
import { nextAgents, setupLeft, setupView, wantsTailscale, type SetupFacts, type SetupView } from "./generalSetupRules";
import { networkProvider } from "./tour/network";

/** While its page is up: often enough that a step ticks itself off. */
const PAGE_MS = 4000;
/** While the chat is open, or a step is left but its page isn't up. */
const QUIET_MS = 60_000;
/** How long a first-ever check may hold the General page blank. */
const HOLD_MS = 800;

// Kept on this computer.
const KEY = "pons.generalSetup";

function remembered(): Pick<SetupFacts, "skipped" | "done"> {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "{}") as { skipped?: boolean; done?: boolean };
    return { skipped: !!saved.skipped, done: !!saved.done };
  } catch {
    return { skipped: false, done: false };
  }
}

export interface SetupState extends SetupFacts {
  view: SetupView;
  /** Something is left for the person to do. */
  left: boolean;
  checking: boolean;
  /** Why the last check failed. */
  error: string | null;
}

let state: SetupState = {
  agents: null, tailscale: null, ...remembered(), open: false, view: "chat", left: false, checking: false, error: null,
};
const listeners = new Set<() => void>();

function set(change: Partial<SetupState>) {
  const next = { ...state, ...change };
  if (next.agents?.used) next.done = true;
  next.view = setupView(next);
  next.left = setupLeft(next);
  next.open = next.view === "setup";
  // From here on this computer isn't being set up for the first time.
  if (next.agents && next.view === "chat") next.done = true;
  if (next.skipped !== state.skipped || next.done !== state.done) {
    try {
      localStorage.setItem(KEY, JSON.stringify({ skipped: next.skipped, done: next.done }));
    } catch {
      /* not remembered */
    }
  }
  state = next;
  listeners.forEach((l) => l());
}

let running: Promise<void> | null = null;

async function look(force: boolean) {
  set({ checking: true });
  try {
    const agents = nextAgents(state.agents, await api.agentSetup(force));
    const wanted = wantsTailscale({ ...state, agents });
    // Not finding out about Tailscale is like not asking; what was known stays.
    const tailscale = wanted ? await networkProvider().detect().then((s) => s.kind, () => state.tailscale) : state.tailscale;
    set({ agents: nextAgents(state.agents, agents), tailscale, checking: false, error: null });
  } catch (err) {
    set({ checking: false, error: errorText(err) });
  }
}

/** Chat replies can arrive while a slow setup check still says "unused". */
export function rememberGeneralChat<T extends Pick<ChatStatus, "turns" | "queued">>(status: T): T {
  if (!state.done && (status.turns > 0 || status.queued > 0)) set({ done: true });
  return status;
}

/** Look again, one check at a time. `force` (Check again) really asks the agents. */
export async function checkSetup(force = false): Promise<void> {
  if (running) {
    await running;
    if (!force) return;
  }
  running ??= look(force).finally(() => { running = null; });
  await running;
}

/** "Skip for now" on the Tailscale step, and taking that back. */
export function skipTailscale(skipped: boolean) {
  set({ skipped });
  if (!skipped) void checkSetup();
}

export function useGeneralSetup(): SetupState {
  return useSyncExternalStore((l) => {
    listeners.add(l);
    return () => listeners.delete(l);
  }, () => state);
}

/** Keeps the state fresh. Called once, by the sidebar's General row. `here`: General runs on this computer (L117), so it matters. */
export function useSetupChecks(onPage: boolean, here: boolean) {
  const { left } = useGeneralSetup();
  const every = left ? (onPage ? PAGE_MS : QUIET_MS) : onPage ? QUIET_MS : 0;
  useEffect(() => {
    if (!here) return;
    let stopped = false;
    let timer: number | undefined;
    const tick = async () => {
      clearTimeout(timer);
      if (document.hidden) return; // `shown` carries on
      await checkSetup();
      clearTimeout(timer); // another tick may have set one meanwhile
      if (!stopped && every) timer = window.setTimeout(() => void tick(), every);
    };
    const shown = () => { if (!document.hidden) void tick(); };
    void tick();
    document.addEventListener("visibilitychange", shown);
    if (every) window.addEventListener("focus", shown);
    return () => {
      stopped = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", shown);
      window.removeEventListener("focus", shown);
    };
  }, [every, here]);
}

/**
 * Whether to leave the General page blank for a moment: the first check ever
 * hasn't answered, and neither the chat nor the setup page should flash up.
 * A slow check gives way to the chat.
 */
export function useSetupHold(): boolean {
  const { agents, done, error } = useGeneralSetup();
  const [waited, setWaited] = useState(false);
  useEffect(() => {
    const id = setTimeout(() => setWaited(true), HOLD_MS);
    return () => clearTimeout(id);
  }, []);
  return !agents && !done && !error && !waited;
}
