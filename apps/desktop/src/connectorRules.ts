// Connectors (L143): what the Connectors section and the chats' "needs
// sign-in" cards show and ask, kept apart from the views so it can be
// tested. Nothing here ever sees a token: the CLIs keep those.

import type { Connector, ConnectorClient, ConnectorList, ConnectorRequest, ConnectorServerRef, ConnectorSignIn } from "./api";

export const CLIENT_LABEL: Record<ConnectorClient, string> = { claude: "Claude Code", codex: "Codex" };

/** One server as the page shows it: a name (in a place) and the CLIs that have it. */
export interface ConnectorGroup {
  key: string;
  name: string;
  scope: string;
  project: string | null;
  url: string | null;
  entries: Connector[];
}

/** Group only the same address and scope; a name alone needn't identify a server. */
export function groupConnectors(list: ConnectorList | null): ConnectorGroup[] {
  const groups = new Map<string, ConnectorGroup>();
  for (const c of list?.connectors ?? []) {
    const key = JSON.stringify([c.scope, c.project ?? null, c.name, c.url ?? null]);
    let g = groups.get(key);
    if (!g) {
      g = { key, name: c.name, scope: c.scope, project: c.project ?? null, url: c.url ?? null, entries: [] };
      groups.set(key, g);
    }
    g.entries.push(c);
  }
  const rank = (s: string) => ({ user: 0, other: 1, local: 2, project: 3 } as Record<string, number>)[s] ?? 4;
  return [...groups.values()]
    .map((g) => ({ ...g, entries: [...g.entries].sort((a, b) => a.client.localeCompare(b.client)) }))
    .sort((a, b) => rank(a.scope) - rank(b.scope) || a.name.localeCompare(b.name) || (a.project ?? "").localeCompare(b.project ?? ""));
}

/** Where a server lives, in words. */
export function scopeLabel(g: Pick<ConnectorGroup, "scope" | "project">): string {
  const project = g.project ? g.project.split("/").filter(Boolean).pop() : null;
  switch (g.scope) {
    case "user": return "Your config";
    case "local": return project ? `Only in ${project}` : "One project";
    case "project": return project ? `${project}'s .mcp.json` : "A project's .mcp.json";
    case "other": return "claude.ai or a plugin";
    default: return g.scope;
  }
}

export type Tone = "ok" | "warn" | "bad" | "idle" | "wait";

/** A CLI's status chip: its tone and words, a running sign-in first. */
export function statusChip(c: Connector, running: ConnectorSignIn | undefined): { tone: Tone; label: string } {
  if (running) return { tone: "wait", label: "Signing in…" };
  switch (c.status) {
    case "connected": return { tone: "ok", label: "Connected" };
    case "needs_sign_in": return { tone: "warn", label: "Needs sign-in" };
    case "error": return { tone: "bad", label: "Error" };
    case "disabled": return { tone: "idle", label: "Disabled" };
    default: return { tone: "idle", label: "Not checked" };
  }
}

/** Which server a row is: its CLI, scope and project. */
export const serverRef = (c: Pick<Connector, "client" | "scope" | "project">): ConnectorServerRef =>
  ({ client: c.client, scope: c.scope, project: c.project ?? null });

const same = (s: ConnectorSignIn, name: string, server: ConnectorServerRef) =>
  s.client === server.client && s.name === name && s.scope === server.scope && (s.project ?? null) === (server.project ?? null);

/** The sign-in ponsd is running for this very server (CLI, scope and project), if any. */
export function runningSignIn(list: ConnectorList | null, name: string, server: ConnectorServerRef) {
  return list?.sign_ins.find((s) => s.state === "running" && same(s, name, server));
}

/** The latest sign-in for this very server that ended after `since` (ms), if any. */
export function endedSignIn(list: ConnectorList | null, name: string, server: ConnectorServerRef, since: number) {
  return list?.sign_ins.find((s) => s.state !== "running" && same(s, name, server) && (s.finished_at ?? 0) >= since);
}

/** The server a card's Sign in acts on for `client`: the one the request names (older requests named only the CLI). */
export function cardServer(r: Pick<ConnectorRequest, "servers"> | undefined, client: ConnectorClient): ConnectorServerRef | null {
  return r?.servers?.find((s) => s.client === client) ?? null;
}

/** How a sign-in ended, in words. */
export function signInOutcome(s: ConnectorSignIn): { ok: boolean; text: string } {
  const who = CLIENT_LABEL[s.client];
  switch (s.state) {
    case "signed_in": return { ok: true, text: `Signed in to ${s.name} for ${who}.` };
    case "cancelled": return { ok: false, text: `Signing in to ${s.name} for ${who} was cancelled.` };
    case "timed_out": return { ok: false, text: `Nobody finished signing in to ${s.name} for ${who} in time. Try again.` };
    case "failed": return { ok: false, text: `Signing in to ${s.name} for ${who} didn't work: ${s.error ?? "it didn't finish"}.` };
    default: return { ok: true, text: `Signing in to ${s.name} for ${who}: finish in your browser.` };
  }
}

/** Whether any sign-in is waiting for the browser (the page polls faster then). */
export const anyRunning = (list: ConnectorList | null) => !!list?.sign_ins.some((s) => s.state === "running");

/** The name check `pons connector add` makes, for the form. */
export function nameProblem(name: string): string | null {
  const n = name.trim();
  if (!n) return "Give it a name.";
  if (n.length > 64) return "Up to 64 characters.";
  if (!/^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(n)) return "Letters, digits, '_' and '-', starting with a letter or digit.";
  return null;
}

/** The address check `pons connector add` makes, for the form. */
export function urlProblem(url: string): string | null {
  const u = url.trim();
  if (!u) return "Give the server's https:// address.";
  if (/\s/.test(u)) return "An address has no spaces.";
  const m = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\/([^/?#]*)/.exec(u);
  if (!m) return "Start it with https://";
  const [, scheme, authority] = m;
  if (authority.includes("@")) return "Don't put a user name, password or token in the address: add it, then sign in.";
  const host = authority.replace(/:\d+$/, "");
  if (!host) return "The address has no host.";
  const s = scheme.toLowerCase();
  if (s === "https") return null;
  if (s === "http" && ["localhost", "127.0.0.1", "[::1]"].includes(host)) return null;
  if (s === "http") return "Use https:// (plain http:// only for a server on this computer).";
  return "Use an https:// address.";
}

/** A name to suggest from an address: its host's main word. */
export function suggestName(url: string): string {
  const host = /^[a-z]+:\/\/([^/?#:@]+)/i.exec(url.trim())?.[1] ?? "";
  const parts = host.split(".").filter((p) => p && !["www", "mcp", "api", "com", "io", "dev", "app", "ai", "net", "org"].includes(p));
  return (parts[0] ?? "").toLowerCase().replace(/[^a-z0-9_-]/g, "").slice(0, 64);
}

export function removeConfirm(name: string, clients: ConnectorClient[]): string {
  return `Remove ${name} from ${clients.map((c) => CLIENT_LABEL[c]).join(" and ")}? Its tools stop working in new sessions; ` +
    "you can add it again by its address.";
}

export function signOutConfirm(name: string, client: ConnectorClient): string {
  return `Sign out of ${name} in ${CLIENT_LABEL[client]}? ${CLIENT_LABEL[client]} deletes its sign-in; sign in again to use it.`;
}

/** What a request card says about itself, and which CLIs still need signing in. */
export function requestState(r: ConnectorRequest | undefined, now: number): {
  open: boolean;
  outcome: string | null;
  left: ConnectorClient[];
  lastError: string | null;
} {
  if (!r) return { open: false, outcome: "This request is closed.", left: [], lastError: null };
  const done = new Set((r.attempts ?? []).filter((a) => a.state === "signed_in").map((a) => a.client));
  const left = r.clients.filter((c) => !done.has(c));
  const last = (r.attempts ?? []).at(-1);
  const lastError = last && last.state !== "signed_in" ? `${CLIENT_LABEL[last.client]}: ${last.error ?? "it didn't finish"}` : null;
  const status = r.status === "open" && r.expires_at <= now ? "expired" : r.status;
  switch (status) {
    case "open": return { open: true, outcome: null, left, lastError };
    case "signed_in": return { open: false, outcome: `Signed in to ${r.name}.`, left: [], lastError: null };
    case "declined": return { open: false, outcome: "Dismissed.", left, lastError: null };
    default: return { open: false, outcome: "Expired: nobody signed in in time.", left, lastError: null };
  }
}
