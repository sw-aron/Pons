// What a build output cleanup did, in words for the person who asked for it
// (BuildCleanup.tsx): quiet when everything went, otherwise what was kept
// and where, and which lanes got busy and were left alone.

import type { LaneCleanReport, LaneCleanupSettings } from "./api";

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

/** After a real cleanup: the message, and whether it can go unsaid
 * (everything went, nothing was left alone). */
export function afterClean(report: LaneCleanReport): { message: string; quiet: boolean } {
  const many = report.lanes.length > 1;
  const deleted = report.bytes > 0 || report.lanes.some((l) => l.items.length > 0);
  const skipped = report.lanes.filter((l) => l.status === "skipped");
  const kept = report.lanes.flatMap((l) => (l.left ?? []).map((k) => `${many ? `${l.lane}/` : ""}${k.path} (${k.reason})`));
  let message = deleted ? `Deleted ${formatBytes(report.bytes)} of build output.` : "Nothing was deleted.";
  for (const l of skipped) message += ` Lane ${l.lane} was left alone: ${l.reason ?? "it's busy"}.`;
  if (kept.length) message += ` Kept, not deleted: ${kept.join(", ")}.`;
  return { message, quiet: deleted && !skipped.length && !kept.length };
}

/** What cleanup kept, from the settings: one sentence, or "" for nothing. */
export function keptText(kept: LaneCleanupSettings["kept"]): string {
  if (!kept?.length) return "";
  return `Kept, not deleted: ${kept.map((k) => `${k.path}${k.lane ? ` in lane ${k.lane}` : ""} (${k.reason})`).join(", ")}.`;
}
