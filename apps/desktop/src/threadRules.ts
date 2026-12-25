import type { RepoEntry } from "./api";

/** A thread is independent of a repository and provider session. */
export interface Conversation {
  thread_id: string;
  origin?: "discord";
  title: string;
  repo: string | null;
  legacy_route?: string | null;
  created_ms: number;
  archived: boolean;
  running?: boolean;
  blocked?: boolean;
  last_seq?: number;
}

export type ThreadAction =
  | { op: "create"; request_id: string; message?: string; repo?: string }
  | { op: "send"; thread_id: string; request_id: string; message: string }
  | { op: "rename"; thread_id: string; title: string }
  | { op: "connect"; thread_id: string; repo: string }
  | { op: "archive" | "restore"; thread_id: string };

/** Only an explicit standalone imperative transfers a brief. Neither the
 * original conversation nor its repository accompanies that brief. */
export function newBrief(text: string): string | undefined {
  return text.match(/^(?:please\s+)?(?:start|open|create) (?:a |a new |another |new )(?:thread|chat|conversation) (?:to|for) (\S[\s\S]*)$/i)?.[1];
}

export function requestedRepo(text: string, repos: Pick<RepoEntry, "name" | "path">[]) {
  const target = text.match(/^(?:I want to work on|work on|connect (?:the )?(?:repository|repo)) (.+?)(?:[.!](?:\s|$)|$)/i)?.[1];
  if (!target) return undefined;
  const matches = repos.filter((r) => r.name.toLowerCase() === target.toLowerCase());
  return matches.length === 1 ? matches[0].path : undefined;
}

/** Reuse a key only for a retry of the same unacknowledged request. */
export async function requestKey(scope: string, text: string) {
  // A retry token must not keep a second plaintext copy of a discarded draft.
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  const message = Array.from(new Uint8Array(digest)).join(".");
  const storage = `pons.request:${scope}`;
  try {
    const prior = JSON.parse(sessionStorage.getItem(storage) ?? "null");
    if (prior?.message === message && prior.id) return prior.id as string;
  } catch { /* storage unavailable */ }
  const id = crypto.randomUUID();
  try { sessionStorage.setItem(storage, JSON.stringify({ id, message })); } catch { /* this attempt only */ }
  return id;
}

export function acknowledge(scope: string, id: string) {
  const storage = `pons.request:${scope}`;
  try {
    if (JSON.parse(sessionStorage.getItem(storage) ?? "null")?.id === id) sessionStorage.removeItem(storage);
  } catch { /* storage unavailable */ }
}
