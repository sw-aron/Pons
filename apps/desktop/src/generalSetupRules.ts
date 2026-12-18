// When the general chat's setup page shows (L118): only on a definite answer
// that something is missing. What isn't known never hides the chat.

/** One agent CLI on this computer (`pons_api::AgentCli`). */
export interface AgentCli {
  installed: boolean;
  /** null: couldn't tell. Only false means signed out. */
  signed_in: boolean | null;
  /** How to run it in a terminal. */
  command: string;
}

/** `pons_api::AgentSetup`. */
export interface AgentSetup {
  os: string;
  /** Pons runs agents on this system (not on Windows yet). */
  agents_run: boolean;
  /** A chat has worked here before: this isn't a first setup. */
  used: boolean;
  home: string;
  claude: AgentCli;
  codex: AgentCli;
}

export type TailscaleKind = "missing" | "stopped" | "signed_out" | "ready";

export interface SetupFacts {
  /** null: not known yet. */
  agents: AgentSetup | null;
  /** null: not known, or not asked because it doesn't matter. */
  tailscale: TailscaleKind | null;
  /** "Skip for now" on the Tailscale step. */
  skipped: boolean;
  /** General has been ready or used here; keep the chat in reach from now on. */
  done: boolean;
  /** The setup page is showing. */
  open: boolean;
}

/**
 * - `chat`: the general chat.
 * - `notice`: the chat, with what's missing above it (it has history to keep in reach).
 * - `setup`: the setup page in its place.
 */
export type SetupView = "chat" | "notice" | "setup";

export type CliState = "install" | "sign-in" | "ready";

export function cliState(cli: AgentCli): CliState {
  if (!cli.installed) return "install";
  return cli.signed_in === false ? "sign-in" : "ready";
}

/** Whether Tailscale is part of setting this computer up. */
export function wantsTailscale(f: Pick<SetupFacts, "agents" | "done" | "skipped">): boolean {
  if (!f.agents || f.skipped) return false;
  return !f.agents.agents_run || (!f.agents.used && !f.done);
}

/** Whether the Tailscale step keeps the page up. One that's only stopped doesn't
 * bring the page up, but a page that's already there waits for it. */
export function tailscaleLeft(f: SetupFacts): boolean {
  if (!wantsTailscale(f)) return false;
  return f.tailscale === "missing" || f.tailscale === "signed_out" || (f.tailscale === "stopped" && f.open);
}

export function setupView(f: SetupFacts): SetupView {
  if (!f.agents) return "chat";
  // Chats can't work there, so there's no chat to turn into.
  if (!f.agents.agents_run) return "setup";
  const ready = cliState(f.agents.claude) === "ready" || cliState(f.agents.codex) === "ready";
  if (f.agents.used || f.done) return ready ? "chat" : "notice";
  return !ready || tailscaleLeft(f) ? "setup" : "chat";
}

/** Whether there's something left for the person to do (the sidebar's "Set up"). */
export function setupLeft(f: SetupFacts): boolean {
  if (f.agents && !f.agents.agents_run) return tailscaleLeft(f);
  return setupView(f) !== "chat";
}

/** A new answer after `prev`. A check that couldn't tell doesn't undo a "signed out". */
export function nextAgents(prev: AgentSetup | null, next: AgentSetup): AgentSetup {
  const keep = (a: AgentCli | undefined, b: AgentCli): AgentCli =>
    a?.installed && a.signed_in === false && b.installed && b.signed_in === null ? { ...b, signed_in: false } : b;
  return { ...next, used: !!prev?.used || next.used, claude: keep(prev?.claude, next.claude), codex: keep(prev?.codex, next.codex) };
}
