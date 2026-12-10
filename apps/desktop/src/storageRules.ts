// What the Storage page says (views/StorageView.tsx, lane storage stage 3),
// from `pons storage` and `pons disk-guard`: sizes said honestly ("up to"
// where copy-on-write clones share blocks that can't be told apart), each
// lane's status and what may be done to it, the volumes and the guard's
// lines, and the confirmations that say exactly what goes.

import type { DiskGuardReport, LaneCleanReport, LaneStorage, StorageReport, StorageSize } from "./api";
import { formatBytes } from "./cleanupOutcome";

/** A size as the page shows it: exact when every block is the files' own,
 * otherwise "up to" (shared clone blocks are counted in full). */
export function sizeText(size: StorageSize | null | undefined): string {
  if (!size) return "–";
  if (size.own === size.bytes) return formatBytes(size.bytes);
  return `up to ${formatBytes(size.bytes)}`;
}

/** The other side of "up to", for a tooltip: what only these files hold,
 * or why there's no exact figure. Empty when the size is exact. */
export function sizeDetail(size: StorageSize | null | undefined): string {
  if (!size || size.own === size.bytes) return "";
  const shared = size.shared
    ? ` ${formatBytes(size.shared)} of it is files with another name (a hard link) outside, which keeps them on disk: deleting frees none of that.`
    : "";
  if (size.own === undefined) {
    return `Blocks shared with copy-on-write clones (the main checkout, other lanes) are counted in full, and this file system can't say how many are shared.${shared}`;
  }
  return `At least ${formatBytes(size.own)} is only here and would be freed at once; the rest is shared with clones (the main checkout, other lanes) or other names of the same files and stays until those go too.${shared}`;
}

/** Two sizes together: `own` only when both know theirs. */
export function addSizes(a: StorageSize, b: StorageSize): StorageSize {
  const shared = (a.shared ?? 0) + (b.shared ?? 0);
  return {
    bytes: a.bytes + b.bytes,
    own: a.own !== undefined && b.own !== undefined ? a.own + b.own : undefined,
    entries: a.entries + b.entries,
    ...(shared ? { shared } : {}),
  };
}

export type LaneState = "open" | "landed" | "busy";

/** The status chip: busy wins over what's recorded. */
export function laneState(lane: LaneStorage): { state: LaneState; title: string } {
  if (lane.busy) return { state: "busy", title: `Busy: ${lane.busy}.` };
  if (lane.status === "landed") return { state: "landed", title: "Its last change is on trunk and nothing new has been recorded." };
  return { state: "open", title: "Being worked on, or its work hasn't landed." };
}

/** What the page offers for a lane. Cleaning and removing only for a
 * landed lane nothing is using; the backend checks again before either. */
export function laneActions(lane: LaneStorage): { clean: boolean; remove: boolean; why: string | null } {
  if (lane.blocked) return { clean: false, remove: false, why: `Not from here: ${lane.blocked}.` };
  const nothing = lane.would_free !== undefined && lane.would_free.bytes === 0;
  return { clean: !nothing, remove: true, why: nothing ? "No build output to delete." : null };
}

/** "just now", "12 min ago", "3 h ago", "5 days ago". */
export function agoText(unixSeconds: number, nowMs = Date.now()): string {
  if (!unixSeconds) return "–";
  const secs = Math.max(0, Math.round(nowMs / 1000 - unixSeconds));
  if (secs < 60) return "just now";
  if (secs < 3600) return `${Math.floor(secs / 60)} min ago`;
  if (secs < 86400) return `${Math.floor(secs / 3600)} h ago`;
  const days = Math.floor(secs / 86400);
  return `${days} day${days === 1 ? "" : "s"} ago`;
}

/** Whether a repo's figures are being worked out, and what to say. */
export function measuringText(report: StorageReport | null | undefined): string | null {
  if (!report) return null;
  if (report.measuring) return report.measuring_lane ? `Measuring ${report.measuring_lane}…` : "Measuring…";
  if (report.measured_at === undefined) return "Not measured yet.";
  return null;
}

/** Why removing must not go ahead, from stage 1's dry run of that lane
 * (a fresh snapshot: unlanded work, conflicts, agents, previews), or null. */
export function removeRefusal(dry: LaneCleanReport, lane: string): string | null {
  const result = dry.lanes.find((l) => l.lane === lane);
  if (!result) return `Lane ${lane} couldn't be checked.`;
  if (result.status !== "skipped") return null;
  return `Lane ${lane} can't be removed from here: ${result.reason ?? "it's busy"}.`;
}

/** The confirmation for removing a finished lane: everything that goes,
 * and where its private notes are kept. */
export function removeConfirm(lane: LaneStorage, archivePath: string): string {
  const s = lane.sizes;
  const parts = s && !s.error
    ? ` (${sizeText(addSizes(s.source, s.build))}: source ${sizeText(s.source)}, build output ${sizeText(s.build)})`
    : "";
  const notes = s && !s.error && s.private.bytes > 0
    ? ` Its private notes (.pons-private, ${sizeText(s.private)}) move to ${archivePath}/${lane.lane}-<time>/ first; if they can't be archived, nothing is removed.`
    : ` Anything in its .pons-private folder moves to ${archivePath}/${lane.lane}-<time>/ first.`;
  return `Remove lane "${lane.lane}"? Its folder ${lane.path} is deleted${parts}. It has landed and nothing in it is unlanded (checked just now).${notes}`;
}

/** One volume's row: where it is, free of total, and the guard's lines. */
export interface VolumeRow {
  key: string;
  where: string;
  free: string;
  lines: string;
  level: "ok" | "warn" | "act";
}

export function volumeRows(report: DiskGuardReport | null | undefined): VolumeRow[] {
  if (!report) return [];
  return report.volumes.map((v) => {
    const pct = v.total > 0 ? Math.round((v.free / v.total) * 100) : 0;
    const lines = !report.settings.enabled
      ? "The disk guard is off."
      : [
          v.warn_below !== null ? `warns below ${formatBytes(v.warn_below)}` : "doesn't warn",
          v.act_below !== null ? `cleans below ${formatBytes(v.act_below)}` : "doesn't clean",
        ].join(", ");
    const kinds = { lanes: "lanes", repo_lanes: "lanes", main_checkout: "checkout" } as const;
    const where = v.places.map((p) => (p.repo ? `${p.repo} ${kinds[p.kind]}` : p.path)).join(", ");
    return {
      key: v.volume,
      where,
      free: `${formatBytes(v.free)} free of ${formatBytes(v.total)} (${pct}%)`,
      lines: lines.charAt(0).toUpperCase() + lines.slice(1),
      level: v.level,
    };
  });
}

/** Cleaning every finished lane across projects: the confirmation from each
 * project's dry run, or null when nothing would go (with why in `none`). */
export function cleanAllConfirm(dry: { name: string; report: LaneCleanReport }[]): { text: string | null; none: string } {
  const bytes = dry.reduce((n, d) => n + d.report.bytes, 0);
  const items = dry.flatMap((d) =>
    d.report.lanes.flatMap((l) => l.items.map((i) => `${d.name}/${l.lane}/${i.path} (${formatBytes(i.bytes)})`)),
  );
  const skipped = dry.flatMap((d) => d.report.lanes.filter((l) => l.status === "skipped").map((l) => `${d.name}/${l.lane} (${l.reason ?? "busy"})`));
  if (!items.length) {
    return { text: null, none: skipped.length ? `Nothing to delete. Left alone: ${skipped.join(", ")}.` : "No finished lane has build output to delete." };
  }
  const shown = items.slice(0, 8).join(", ") + (items.length > 8 ? ` and ${items.length - 8} more` : "");
  return {
    text:
      `Delete ${formatBytes(bytes)} of build output from finished lanes? ${shown}. ` +
      "Only what builds made goes: anything else in those folders, source, tracked files and each lane's .pons-private folder stay; a build brings the rest back." +
      (skipped.length ? ` Left alone: ${skipped.join(", ")}.` : ""),
    none: "",
  };
}

/** What removing a finished lane says when ponsd doesn't know
 * `lane_remove_finished` (it's older than this app): update Pons. Nothing
 * was removed, and the app never retries with plain `lane_remove`, which
 * doesn't check the lane is finished. Any other error is passed through. */
export const REMOVE_FINISHED_NEEDS_UPDATE =
  "Update Pons on this computer: its background service is too old to remove a lane only if it's finished, so nothing was removed.";
export function removeFinishedError(message: string): string {
  if (message.includes("Update Pons on this computer")) return message;
  return /unknown variant/i.test(message) ? `${REMOVE_FINISHED_NEEDS_UPDATE} (${message})` : message;
}
