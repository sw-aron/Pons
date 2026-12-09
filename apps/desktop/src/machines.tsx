// What the views need to know about the owner's other computers (L117): the
// list, the one a project is on, and the line shown while it's away. Commands
// are sent to the right machine in api.ts, not here.

import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { api, machineStore, machineUp, onEvent, type AgentRun, type Machine, type MachineEvent } from "./api";
import { parseRepo } from "./machineRoute";

/** Every computer; null until loaded. */
export function useMachines(): Machine[] | null {
  return useSyncExternalStore(machineStore.subscribe, machineStore.get);
}

/** Whether a machine's projects are listed: one that's offline keeps them, one that was removed doesn't. */
export const listsProjects = (m: Machine) => !m.this && !m.removed && m.state !== "refused" && m.state !== "excluded";

/** The other computer a project is on. */
export interface RepoMachine {
  id: string;
  name: string;
  /** It can be used right now. */
  up: boolean;
  /** Why not, in a word; null when it's up. */
  away: string | null;
}

export function repoMachine(list: Machine[] | null, repo: string): RepoMachine | null {
  const { machine: id } = parseRepo(repo);
  if (!id) return null;
  const m = list?.find((x) => x.id === id);
  if (!m) return { id, name: "That computer", up: false, away: list ? "offline" : "connecting" };
  const up = machineUp(m);
  return { id, name: m.name, up, away: up ? null : m.state === "connecting" ? "connecting" : "offline" };
}

/** The other computer `repo` is on; null for a project on this one. */
export function useRepoMachine(repo: string): RepoMachine | null {
  return repoMachine(useMachines(), repo);
}

/** "Mac mini is offline", while it is. `tail` adds a sentence. */
export function AwayLine({ machine, tail, className }: { machine: RepoMachine | null; tail?: string; className?: string }) {
  if (!machine?.away) return null;
  const text = machine.away === "connecting" ? `Connecting to ${machine.name}…` : `${machine.name} is offline${tail ? `. ${tail}` : ""}`;
  return <div className={`machine-away faint small-text ${className ?? ""}`} role="status"><span className="dot" /> {text}</div>;
}

/** The computer's name, for a title bar. */
export function MachineChip({ machine, what = "This project" }: { machine: RepoMachine | null; what?: string }) {
  if (!machine) return null;
  return <span className="chip" title={`${what} is on ${machine.name}`}>{machine.name}{machine.away ? ` · ${machine.away}` : ""}</span>;
}

/** Each other machine's agents, by machine. One that hasn't answered is missing; one that's away keeps its last answer. */
export function useMachineAgents(machines: Machine[]): { byMachine: Record<string, AgentRun[]>; reload: () => void } {
  const [byMachine, set] = useState<Record<string, AgentRun[]>>({});
  const ids = machines.filter(machineUp).map((m) => m.id);
  const busy = useRef(new Map<string, number>());
  const load = () => {
    for (const id of ids) {
      // Its last question may still be out on a slow connection.
      if (Date.now() - (busy.current.get(id) ?? 0) < 30_000) continue;
      busy.current.set(id, Date.now());
      api.machineAgents(id)
        .then((runs) => set((all) => ({ ...all, [id]: runs })), () => {})
        .finally(() => busy.current.delete(id));
    }
  };
  const latest = useRef(load);
  latest.current = load;
  useEffect(() => {
    latest.current();
    const timer = setInterval(() => latest.current(), 15_000);
    return () => clearInterval(timer);
  }, [ids.join("\n")]); // eslint-disable-line react-hooks/exhaustive-deps
  useMachineEvents(ids.join("\n"), (e) => ids.includes(e.machine), (what) => { if (what === "repo") load(); });
  return { byMachine, reload: () => latest.current() };
}

/** What happens together is asked about together, which takes one check of the machine rather than many. */
const EVENTS_EVERY = 3000;

/** Called soon after something `wanted` happens on another machine, at most
 * every 3 s. `chat` when it was only in a chat. `key` is what `wanted` depends on ("": nothing is). */
function useMachineEvents(key: string, wanted: (e: MachineEvent) => boolean, handler: (what: "chat" | "repo") => void) {
  const latest = useRef({ wanted, handler });
  latest.current = { wanted, handler };
  useEffect(() => {
    if (!key) return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let what: "chat" | "repo" = "chat";
    const stop = onEvent<MachineEvent>("pons://machine-event", (e) => {
      if (!e.event?.repo || !latest.current.wanted(e)) return;
      if (e.event.type !== "chat" && e.event.type !== "agent_chat") what = "repo";
      timer ??= setTimeout(() => {
        timer = null;
        const was = what;
        what = "chat";
        latest.current.handler(was);
      }, EVENTS_EVERY);
    });
    return () => { stop(); if (timer) clearTimeout(timer); };
  }, [key]);
}

/** The same, for one project; never for one on this machine. `as`: what its events call it, when that isn't its path (General's workspace). */
export function useRepoEvents(repo: string, handler: (what: "chat" | "repo") => void, as?: string) {
  const { machine, path: named } = parseRepo(repo);
  const path = as ?? named;
  useMachineEvents(machine ? repo : "", (e) => e.machine === machine && e.event.repo === path, handler);
}
