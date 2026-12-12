// What waits for the owner across projects (L119): which approvals and
// secret requests (L120) the General chat shows, and how their text is put
// on a card. Pure, so `node --test src/waitingRules.test.mjs` covers it.

import type { ChatApproval, ChatEntry, ProjectWaiting, SecretRequest } from "./api";
import { msLeft } from "./hostClock.ts";
import { isRemote, machineRepo } from "./machineRoute.ts";

/** A transcript row must not borrow the timestamp of a reused approval id. */
export function matchesApproval(e: Extract<ChatEntry, { kind: "approval_request" }>, a?: ChatApproval): boolean {
  return !!a && a.status === "pending" && a.id === e.id && a.created_at <= e.ts
    && a.category === e.category && a.tool === e.tool && a.requester === e.requester
    && (a.lane ?? null) === (e.lane ?? null) && a.summary === e.summary
    && JSON.stringify(a.input) === JSON.stringify(e.input);
}

/** One approval or question in the General chat. */
export interface WaitingItem {
  /** Tells approvals apart: their ids repeat between projects. */
  key: string;
  /** Where its answer goes, as it came; only ever compared and sent back. */
  repo: string;
  project: string;
  /** The computer it's on, when that isn't this one. */
  machine: string | null;
  approval: ChatApproval;
}

/** A secret request (L120) in General: the card of the chat or lane agent that asked, filled in against its project. */
export interface WaitingSecret {
  /** Tells requests apart: ids count up per computer, so they repeat between computers. */
  key: string;
  /** Where its answer goes, as it came; only ever compared and sent back. */
  repo: string;
  project: string;
  /** The computer it's on, when that isn't this one. */
  machine: string | null;
  request: SecretRequest;
}

const isApproval = (a: Partial<ChatApproval> | null): a is ChatApproval => !!a
  && [a.id, a.created_at, a.expires_at].every((n) => typeof n === "number")
  && [a.category, a.tool, a.summary, a.requester, a.status].every((t) => typeof t === "string");

const SCOPES = ["chat", "lane", "project"];
const isSecretRequest = (r: Partial<SecretRequest> | null): r is SecretRequest => !!r
  && [r.id, r.created_at].every((n) => typeof n === "number")
  && [r.name, r.reason, r.asked_by, r.status].every((t) => typeof t === "string")
  && SCOPES.includes(r.scope as string)
  && (r.lane == null || typeof r.lane === "string")
  && (r.expires_at == null || typeof r.expires_at === "number");

/** What another machine says waits there, as this computer's app names its projects. */
export function machineWaiting(machine: string, reply: unknown): ProjectWaiting[] {
  return (Array.isArray(reply) ? reply as (Partial<ProjectWaiting> | null)[] : []).flatMap((p) => {
    // A project there has a path there.
    if (!p || typeof p.repo !== "string" || !p.repo || isRemote(p.repo)) return [];
    if (typeof p.name !== "string" || !Array.isArray(p.approvals)) return [];
    const secrets = Array.isArray(p.secret_requests) ? p.secret_requests.filter(isSecretRequest) : [];
    return [{
      repo: machineRepo(machine, p.repo), name: p.name, approvals: p.approvals.filter(isApproval),
      ...(secrets.length ? { secret_requests: secrets } : {}),
      ...(typeof p.error === "string" ? { error: p.error } : {}),
    }];
  });
}

export function waitingKey(repo: string, a: ChatApproval): string {
  return JSON.stringify([repo, a.requester, a.lane ?? null, a.id, a.created_at]);
}

export function secretKey(repo: string, r: SecretRequest): string {
  return JSON.stringify([repo, "secret", r.lane ?? null, r.id, r.created_at]);
}

/** Every open secret request, oldest first, without those just answered here. `left`: how long one has. */
export function waitingSecrets(projects: ProjectWaiting[], labels: Map<string, string>, answered: ReadonlySet<string>, left = msLeft): WaitingSecret[] {
  return projects
    .flatMap((p) => (p.secret_requests ?? []).map((request) => ({
      key: secretKey(p.repo, request), repo: p.repo, project: labels.get(p.repo) ?? p.name, machine: p.machine ?? null, request,
    })))
    .filter((s) => s.request.status === "open" && (s.request.expires_at == null || left(s.repo, s.request.expires_at) > 0)
      && !answered.has(s.key))
    .sort((a, b) => a.request.created_at - b.request.created_at || (a.key < b.key ? -1 : 1));
}

/** Every pending one, soonest to expire first, without those just answered here. `left`: how long one has. */
export function waitingItems(projects: ProjectWaiting[], labels: Map<string, string>, answered: ReadonlySet<string>, left = msLeft): WaitingItem[] {
  return projects
    .flatMap((p) => p.approvals.map((approval) => ({
      left: left(p.repo, approval.expires_at),
      item: { key: waitingKey(p.repo, approval), repo: p.repo, project: labels.get(p.repo) ?? p.name, machine: p.machine ?? null, approval },
    })))
    .filter(({ left, item }) => item.approval.status === "pending" && left > 0 && !answered.has(item.key))
    // (Two that aren't known are NaN apart.)
    .sort((a, b) => a.left - b.left || (a.item.key < b.item.key ? -1 : 1))
    .map(({ item }) => item);
}

/** The sidebar's Decisions count: everything there, and how much of it blocks work (null: nothing at all). */
export function decisionsCount(waiting: number, decisions: number): string | null {
  const all = waiting + decisions;
  if (!all) return null;
  if (!waiting) return `${all}`;
  return decisions ? `${waiting} of ${all} waiting` : `${waiting} waiting`;
}

/** The card counts down in its last minutes. */
const LAST_MS = 10 * 60_000;

/** "8 min left" in the last 10 minutes, else null. */
export function timeLeft(left: number): string | null {
  if (left > LAST_MS) return null;
  if (left <= 0) return "Expiring";
  return left < 60_000 ? "Under a minute left" : `${Math.ceil(left / 60_000)} min left`;
}

// Characters that don't show, or that change how the text around them does
// (control characters, right-to-left overrides, zero-width spaces, tags).
const UNSEEN = /[\u0000-\u0008\u000B-\u001F\u007F-\u009F\u00AD\u061C\u180E\u200B\u200E\u200F\u2028-\u202E\u2060-\u2069\uFEFF\u{E0000}-\u{E007F}]/gu;

/** An agent's text as it really is: what can't be seen is spelled out. */
export function literal(text: string): string {
  return text.replace(/\r\n/g, "\n")
    .replace(UNSEEN, (c) => `⟨U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0")}⟩`);
}

export interface DetailLine { sign: "" | "+" | "-"; text: string }
/** A labeled box on an approval's card. The label is ours; the lines aren't. */
export interface DetailBlock { label: string; lines: DetailLine[] }

const lines = (text: string, sign: DetailLine["sign"] = ""): DetailLine[] =>
  text.replace(/\n$/, "").split("\n").map((t) => ({ sign, text: t }));
const str = (v: unknown) => (typeof v === "string" ? v : "");

/** What an approval would do, in full: its one-line summary is cut short. */
export function approvalDetail(a: Pick<ChatApproval, "category" | "tool" | "input" | "summary">): DetailBlock[] {
  if (!a.input || typeof a.input !== "object" || a.category === "question") return [];
  const input = a.input as Record<string, unknown>;
  const json = (label: string, value: Record<string, unknown>): DetailBlock[] =>
    Object.keys(value).length ? [{ label, lines: lines(JSON.stringify(value, null, 2)) }] : [];
  // Pons's own: which protected files, or which lines look like secrets.
  if (a.category !== "tool" && str(input.error)) {
    const { error, ...rest } = input;
    return [{ label: "Why it needs you", lines: lines(str(error)) }, ...json("With", rest)];
  }
  if (a.tool === "Bash" && str(input.command)) {
    const { command, ...rest } = input;
    // The summary collapses whitespace. Even a short command can contain
    // significant newlines, so always render the actual command in a pre.
    return [{ label: "Command", lines: lines(str(command)) }, ...json("With", rest)];
  }
  const file = str(input.file_path) || str(input.notebook_path);
  const edits = Array.isArray(input.edits) ? input.edits as Record<string, unknown>[] : [input];
  const changes = edits.flatMap((e) => [
    ...(str(e?.old_string) ? lines(str(e.old_string), "-") : []),
    ...(str(e?.new_string) ? lines(str(e.new_string), "+") : []),
  ]);
  // Keep every argument visible, including long paths, replace_all and
  // notebook cell selectors. A pretty diff alone omits what is being edited.
  if (file && changes.length) return [{ label: "Change", lines: changes }, ...json("Full request", input)];
  const content = str(input.content) || str(input.new_source);
  if (file && content) return [{ label: "New contents", lines: lines(content, "+") }, ...json("Full request", input)];
  return json("Details", input);
}
