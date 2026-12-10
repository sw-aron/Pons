// Display helpers shared by the apps (same behavior as apps/desktop/src/api.ts).

import type { Actor, ApprovalMode, ChatStatus, StorageSize, StorageSummary } from "./types";

/** How people see an approval mode (#144). */
export function approvalModeLabel(mode: ApprovalMode): string {
  return mode === "ask" ? "Ask" : mode === "full" ? "Full access" : "Auto";
}

/**
 * Which waiting messages are queued and which are starting a turn (#144).
 * A message is queued only behind a running turn; with no turn running it
 * is starting one (a new session's process can take a moment), so it shows
 * as a normal message. Messages already written to a live process (`sent`)
 * are neither.
 */
export function waitingMessages(status: Pick<ChatStatus, "running" | "queue"> | null | undefined): {
  queued: number[];
  starting: number[];
} {
  const pending = (status?.queue ?? []).filter((q) => !q.sent).map((q) => q.id);
  return status?.running ? { queued: pending, starting: [] } : { queued: [], starting: pending };
}

export function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return JSON.stringify(err);
}

export function actorLabel(actor: Actor | string | null | undefined): string {
  if (!actor) return "unknown";
  if (typeof actor === "string") return actor.replace(/^(human|agent):/, "");
  return actor.model ? `${actor.name} · ${actor.model}` : actor.name;
}

export function isAgent(actor: Actor | string | null | undefined): boolean {
  if (!actor) return false;
  return typeof actor === "string" ? actor.startsWith("agent:") : actor.kind === "agent";
}

export const short = (id: string | null | undefined, n = 8) => (id ?? "").slice(0, n);

export function timeAgo(unixSeconds: number): string {
  const s = Math.max(0, Date.now() / 1000 - unixSeconds);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

export function slug(text: string): string {
  return (
    text
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .split("-")
      .slice(0, 4)
      .join("-") || "task"
  ).slice(0, 40);
}

export type DiffLineKind = "add" | "del" | "hunk" | "ctx";
export interface DiffLine {
  kind: DiffLineKind;
  text: string;
}
export interface DiffFile {
  path: string;
  added: number;
  deleted: number;
  lines: DiffLine[];
}

/** Split a unified diff (`git diff` style) into files with +/- counts. */
export function parseDiff(diff: string): DiffFile[] {
  const files: DiffFile[] = [];
  let cur: DiffFile | null = null;
  let inHeader = false;
  for (const line of diff.split("\n")) {
    if (line.startsWith("diff --git ")) {
      const m = /^diff --git a\/(.+) b\/(.+)$/.exec(line);
      cur = { path: m ? m[2] : line.slice(11), added: 0, deleted: 0, lines: [] };
      files.push(cur);
      inHeader = true;
      continue;
    }
    if (!cur) continue;
    if (inHeader) {
      if (line.startsWith("@@")) inHeader = false;
      else continue; // index / mode / ---/+++ lines
    }
    if (line.startsWith("@@")) cur.lines.push({ kind: "hunk", text: line });
    else if (line.startsWith("+")) {
      cur.added++;
      cur.lines.push({ kind: "add", text: line });
    } else if (line.startsWith("-")) {
      cur.deleted++;
      cur.lines.push({ kind: "del", text: line });
    }
    else if (line !== "" || cur.lines.length > 0) cur.lines.push({ kind: "ctx", text: line });
  }
  for (const f of files) while (f.lines.length && f.lines[f.lines.length - 1].text === "") f.lines.pop();
  return files;
}

/** `1.4 GB`, `320 MB`, `12 KB` (decimal units, like Finder). */
export function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  if (unit === 0) return `${bytes} B`;
  return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
}

/** A size said honestly: exact when every block is the files' own,
 * otherwise "up to" (clones share blocks). */
export function storageSize(size: StorageSize): string {
  return size.own === size.bytes ? formatBytes(size.bytes) : `up to ${formatBytes(size.bytes)}`;
}

/** The phone's one-line storage summary of a project, or null before the
 * host has measured. Read-only: cleaning is done on the computer. */
export function storageSummary(report: StorageSummary | null | undefined): string | null {
  if (!report || report.measured_at === undefined) return null;
  const parts = [`Lanes take ${storageSize(report.total)}`];
  if (report.reclaimable.bytes > 0) parts.push(`finished lanes' build output ${storageSize(report.reclaimable)}`);
  if (report.trash && report.trash.bytes > 0) parts.push(`trash ${storageSize(report.trash)}`);
  if (report.archive && report.archive.bytes > 0) parts.push(`archived notes ${storageSize(report.archive)}`);
  return parts.join(" · ");
}
