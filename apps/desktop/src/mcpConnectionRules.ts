// What the MCP connections page (L127 step 3) shows and asks, kept apart
// from React so it can be tested: a connection's status in words (from the
// store's status, the latest check of its server and a sign-in under way),
// its access, what adding needs, and the confirmations. Never a token: no
// type here has a place for one.

import type { McpCheck, McpConnection, McpRemoved, McpSignIn, RepoEntry } from "./api";

/** The same rules as `pons_core::mcp_connections` (it decides; these are early hints). */
export const NAME_MAX = 40;
const RESERVED = ["pons"];

export type Tone = "ok" | "warn" | "bad" | "wait";

export interface ConnectionState {
  key: "connected" | "expired" | "signed_out" | "missing_secret" | "unreachable" | "refused" | "signing_in" | "error";
  label: string;
  tone: Tone;
  /** More, for a tooltip or a line under the row. */
  detail: string | null;
}

/**
 * Where a connection stands. A sign-in waiting for the browser comes first,
 * then what the store says (expired, never signed in, secret not set), then
 * what checking its server found. Without a check, ready is "connected".
 */
export function connectionState(c: McpConnection, check?: McpCheck | null, signIn?: McpSignIn | null): ConnectionState {
  if (signIn?.sign_in === "pending") {
    return { key: "signing_in", label: "waiting for the browser", tone: "wait", detail: "Finish signing in in your browser." };
  }
  switch (c.status) {
    case "expired":
      return { key: "expired", label: "expired: sign in again", tone: "bad", detail: "Its tools aren't offered until you sign in again." };
    case "signed_out":
      return { key: "signed_out", label: "never signed in", tone: "warn", detail: "Sign in to give chats and agents its tools." };
    case "missing_secret":
      return { key: "missing_secret", label: c.status_text || "its secret isn't set", tone: "bad", detail: secretHint(c) };
  }
  if (!check) return { key: "connected", label: "connected", tone: "ok", detail: null };
  switch (check.check) {
    case "ok":
      return {
        key: "connected",
        label: check.tools == null ? "connected" : `connected · ${check.tools} tool${check.tools === 1 ? "" : "s"}`,
        tone: "ok",
        detail: null,
      };
    case "unreachable":
      return { key: "unreachable", label: "unreachable", tone: "bad", detail: check.error ?? null };
    case "refused":
      return {
        key: "refused",
        label: c.auth === "oauth" ? "token refused: sign in again" : "token refused",
        tone: "bad",
        detail: check.error ?? null,
      };
    case "not_ready":
      // It changed while checking (a refresh was refused): the next list says so too.
      return { key: "expired", label: check.error ?? "expired: sign in again", tone: "bad", detail: null };
    default:
      return { key: "error", label: "error", tone: "bad", detail: check.error ?? null };
  }
}

function secretHint(c: McpConnection): string | null {
  const secret = secretOf(c.auth);
  return secret ? `Set the secret ${secret} under Secrets above, or run \`pons secret set ${secret}\`.` : null;
}

/** The secret a `secret:<NAME>` connection's bearer token is kept as. */
export function secretOf(auth: string): string | null {
  return auth.startsWith("secret:") ? auth.slice("secret:".length) : null;
}

/** "OAuth", or "Bearer · NAME". */
export function authLabel(auth: string): string {
  const secret = secretOf(auth);
  return secret ? `Bearer · ${secret}` : auth === "oauth" ? "OAuth" : auth;
}

/** The sign-in button an OAuth connection offers, or null (a bearer connection has none). */
export function signInLabel(c: McpConnection): string | null {
  if (c.auth !== "oauth") return null;
  return c.status === "signed_out" ? "Sign in" : "Sign in again";
}

/** Whether signing in is what the row asks for first (a primary button rather than a ghost one). */
export function needsSignIn(c: McpConnection, check?: McpCheck | null): boolean {
  return c.auth === "oauth" && (c.status !== "ready" || check?.check === "refused" || check?.check === "not_ready");
}

export interface AccessChip {
  key: string;
  label: string;
  title: string;
  /** The repo to revoke, or null with `all`. */
  repo: string | null;
  all: boolean;
}

/** Who may use it, as chips: "every repo", or each repo by its name in the sidebar. */
export function accessChips(c: McpConnection, repos: RepoEntry[]): AccessChip[] {
  if (c.global) return [{ key: "*", label: "every repo", title: "Every repo's chats and agents, and the general chat", repo: null, all: true }];
  return (c.repos ?? []).map((path) => ({ key: path, label: repoName(path, repos), title: path, repo: path, all: false }));
}

function repoName(path: string, repos: RepoEntry[]): string {
  return repos.find((r) => r.path === path)?.name ?? path.split("/").filter(Boolean).pop() ?? path;
}

export interface GrantOption {
  value: string;
  label: string;
  repo: string | null;
  all: boolean;
}

/** What "Give access to" offers: the repos that don't have it yet, then every repo. Nothing when it's everywhere. */
export function grantOptions(c: McpConnection, repos: RepoEntry[]): GrantOption[] {
  if (c.global) return [];
  const has = new Set(c.repos ?? []);
  return [
    ...repos.filter((r) => !has.has(r.path)).map((r) => ({ value: r.path, label: r.name, repo: r.path, all: false })),
    { value: "*", label: "every repo", repo: null, all: true },
  ];
}

export function grantConfirm(name: string, option: GrantOption): string {
  const who = option.all ? "every repo's chats and agents (and the general chat)" : `${option.label}'s chats and agents`;
  return (
    `Let ${who} use ${name}?\n\nThey get its tools from their next tool listing, and call them as you: ` +
    "in default mode you approve each call. Only grant servers you trust with those repos."
  );
}

/** A connection's name as the store requires it, or why not. Empty means not typed yet. */
export function nameProblem(name: string): string | null {
  if (!name) return null;
  if (!/^[a-z]/.test(name)) return "Start with a lowercase letter.";
  if (!/^[a-z][a-z0-9-]*$/.test(name)) return "Lowercase letters, digits and '-' only.";
  if (name.length > NAME_MAX) return `At most ${NAME_MAX} characters.`;
  if (RESERVED.includes(name)) return `"${name}" is Pons's own MCP server; pick another name.`;
  return null;
}

/** A name to start from, from the server's address: `https://mcp.example.com/mcp` → `example`. */
export function suggestName(url: string): string {
  const host = hostOf(url);
  if (!host) return "";
  const parts = host.split(".").filter((p) => !["www", "mcp", "api", "com", "net", "org", "io", "dev", "app", "ai"].includes(p));
  const base = (parts[parts.length - 1] ?? host).toLowerCase().replace(/[^a-z0-9-]/g, "-").replace(/^[^a-z]+/, "");
  return base.slice(0, NAME_MAX);
}

function hostOf(url: string): string | null {
  const m = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)/i.exec(url.trim());
  if (!m) return null;
  const authority = m[1];
  if (authority.startsWith("[")) return authority.slice(1).split("]")[0];
  return authority.split(":")[0] || null;
}

/** The server's address as the store requires it, or why not. Empty means not typed yet. */
export function urlProblem(url: string): string | null {
  const u = url.trim();
  if (!u) return null;
  const m = /^([a-z][a-z0-9+.-]*):\/\/([^/?#]*)/i.exec(u);
  if (!m) return "Give the full https:// address.";
  if (m[2].includes("@")) return "No user or password in the address: keep a token as a Pons secret and pick Bearer.";
  if (/\s/.test(u)) return "The address has spaces in it.";
  const host = hostOf(u);
  if (!host) return "The address has no host.";
  const scheme = m[1].toLowerCase();
  if (scheme === "https") return null;
  if (scheme === "http") {
    return ["localhost", "127.0.0.1", "::1"].includes(host) ? null : "Use https://: plain http is only for this machine.";
  }
  return `${scheme}:// isn't an MCP transport; use https://.`;
}

/** What "Add" sends as `auth`: `oauth` or `secret:<NAME>`; null until a secret is picked. */
export function authValue(kind: "oauth" | "secret", secret: string): string | null {
  if (kind === "oauth") return "oauth";
  return secret ? `secret:${secret}` : null;
}

export function removeConfirm(c: McpConnection): string {
  const tools = `Chats and agents stop getting ${c.name}'s tools at once`;
  if (c.auth === "oauth" && c.oauth) {
    return `Remove ${c.name}? ${tools}. Pons signs out: it revokes the sign-in where the server offers that, and deletes it from the keychain.`;
  }
  const secret = secretOf(c.auth);
  if (secret) return `Remove ${c.name}? ${tools}. The secret ${secret} stays in your keychain; delete it under Secrets if nothing else uses it.`;
  return `Remove ${c.name}? ${tools}.`;
}

/** What removing did, in words. */
export function removedText(name: string, r: McpRemoved): string {
  if (!r.removed) return `There was no MCP connection named ${name}.`;
  if (r.tokens === "revoked") return `Removed ${name}; its sign-in was revoked and deleted.`;
  if (r.tokens === "deleted") return `Removed ${name}; its sign-in was deleted${r.note ? ` (${r.note})` : ""}.`;
  return `Removed ${name}.`;
}

/** What a sign-in that ended says; null while it's still waiting. */
export function signInOutcome(p: McpSignIn): { ok: boolean; text: string } | null {
  switch (p.sign_in) {
    case "pending":
      return null;
    case "connected":
      return { ok: true, text: `Signed in to ${p.name}.` };
    case "failed":
      return { ok: false, text: `Signing in to ${p.name} failed: ${p.error ?? "no reason given"}.` };
    default:
      return { ok: false, text: `Signing in to ${p.name} didn't finish; start again.` };
  }
}

/** How long a waiting sign-in has left, in words. */
export function waitText(p: McpSignIn, now: number): string {
  if (!p.expires_at) return "Waiting for you to finish in the browser…";
  const left = Math.max(0, p.expires_at - now);
  const minutes = Math.ceil(left / 60);
  return left <= 0
    ? "The sign-in page has expired; start again."
    : `Waiting for you to finish in the browser (${minutes} minute${minutes === 1 ? "" : "s"} left)…`;
}

/** Whether a waiting sign-in has run out (a little after ponsd's own limit). */
export function signInTimedOut(p: McpSignIn, now: number): boolean {
  return p.sign_in === "pending" && !!p.expires_at && now > p.expires_at + 5;
}

/**
 * The connections a project's chats and agents get, for its read-only line:
 * those its repo may use (the general chat, not a repo, gets only
 * every-repo ones), each with whether its tools are offered now.
 */
export function projectConnections(list: McpConnection[], general: boolean): { name: string; ready: boolean; label: string }[] {
  return list
    .filter((c) => (general ? c.global : c.in_scope === true))
    .map((c) => ({ name: c.name, ready: c.status === "ready", label: c.status === "ready" ? c.name : `${c.name} (${c.status_text})` }));
}

/** The project line's text: "MCP: docs, linear (expired: sign in again)". */
export function projectLine(rows: { label: string }[]): string {
  return rows.length ? `MCP: ${rows.map((r) => r.label).join(", ")}` : "";
}

/**
 * Taking access away, asked first. Every repo's is the widest: every repo's
 * chats and agents, and the general chat, lose its tools at once, and the
 * repos that should keep it have to be given access again one by one.
 */
export function revokeConfirm(name: string, chip: AccessChip): { message: string; ok: string } {
  if (chip.all) {
    return {
      message:
        `Take every repo's access to ${name} away?\n\nEvery repo's chats and agents, and the general chat, stop getting its tools ` +
        "from their next tool listing. To keep it for some repos, give them access again one by one afterwards.",
      ok: "Take away from every repo",
    };
  }
  return {
    message: `Take ${chip.label}'s access to ${name} away?\n\nIts chats and agents stop getting ${name}'s tools from their next tool listing.`,
    ok: "Take access away",
  };
}

/**
 * Which connection a check belongs to: not its name alone, since removing a
 * connection and adding another under the same name (a new address, or a
 * bearer token instead of OAuth) must not inherit the old one's result.
 */
export function connectionKey(c: Pick<McpConnection, "name" | "url" | "auth" | "created_at">): string {
  return JSON.stringify([c.name, c.url, c.auth, c.created_at]);
}

/**
 * The page's checks of its connections' servers, by `connectionKey`. A
 * check's answer is kept only if it's still the latest check of a
 * connection still listed: one that comes back after the connection was
 * removed, replaced or checked again is dropped.
 */
export class ConnectionChecks {
  private results = new Map<string, McpCheck>();
  private pending = new Map<string, number>();
  private next = 0;

  result(key: string): McpCheck | null {
    return this.results.get(key) ?? null;
  }

  checking(key: string): boolean {
    return this.pending.has(key);
  }

  /** Not checked yet, and no check under way: the page asks once when it first lists a ready connection. */
  unchecked(key: string): boolean {
    return !this.results.has(key) && !this.pending.has(key);
  }

  /** Start a check: its token for `finish`, or null when one is already under way. Forgets the last result. */
  begin(key: string): number | null {
    if (this.pending.has(key)) return null;
    const token = ++this.next;
    this.pending.set(key, token);
    this.results.delete(key);
    return token;
  }

  /** A check's answer. Whether it was kept (false: stale, dropped). */
  finish(key: string, token: number, result: McpCheck): boolean {
    if (this.pending.get(key) !== token) return false;
    this.pending.delete(key);
    this.results.set(key, result);
    return true;
  }

  /** Forget a connection (removed): its result, and any check under way, whose answer is then dropped. */
  forget(key: string): void {
    this.results.delete(key);
    this.pending.delete(key);
  }

  /** Keep only the connections listed now (others were removed or replaced). Whether anything was forgotten. */
  keepOnly(keys: Iterable<string>): boolean {
    const live = new Set(keys);
    let changed = false;
    for (const map of [this.results, this.pending] as Map<string, unknown>[]) {
      for (const key of [...map.keys()]) {
        if (!live.has(key)) {
          map.delete(key);
          changed = true;
        }
      }
    }
    return changed;
  }
}

/**
 * Take a chip's access away, after asking: `revoke` (the API call) runs
 * only on a yes. Whether it ran.
 */
export async function revokeAccess(
  name: string,
  chip: AccessChip,
  confirm: (message: string, ok: string) => Promise<boolean>,
  revoke: (repo: string | null, all: boolean) => Promise<unknown>,
): Promise<boolean> {
  const ask = revokeConfirm(name, chip);
  if (!(await confirm(ask.message, ask.ok))) return false;
  await revoke(chip.repo, chip.all);
  return true;
}

/**
 * Check a connection's server and keep the answer in `checks`, unless it
 * comes back stale. `changed` is called when what the page shows changes
 * (the check starts; its answer is kept). A failed request is kept as
 * what `failed` makes of it (an `error` check).
 */
export async function runCheck(
  checks: ConnectionChecks,
  c: McpConnection,
  ask: (name: string) => Promise<McpCheck>,
  changed: () => void,
  failed: (err: unknown) => McpCheck,
): Promise<void> {
  const key = connectionKey(c);
  const token = checks.begin(key);
  if (token == null) return;
  changed();
  let found: McpCheck;
  try {
    found = await ask(c.name);
  } catch (err) {
    found = failed(err);
  }
  if (checks.finish(key, token, found)) changed();
}
