// What the disk guard's banner says (diskGuard.tsx), from `pons
// disk-guard`'s report: nothing while there's room; below the warning line
// how much finished lanes' build output would free; below the action line
// that agent starts are paused, or that the owner's override lets them
// through.

import type { DiskGuardReport, DiskGuardVolume } from "./api";
import { formatBytes } from "./cleanupOutcome";

export interface DiskBanner {
  /** What a dismissal remembers: the volume and the level (see keepDismissal). */
  key: string;
  tone: "warn" | "act";
  title: string;
  detail: string;
  /** Offer "Clean now": there's (or may be) build output to delete. */
  clean: boolean;
  /** Offer starting agents anyway (`start`), or ending that (`end`). */
  override: "start" | "end" | null;
}

/** The volume that's lowest: the worst level, then the least free. */
function lowest(volumes: DiskGuardVolume[]): DiskGuardVolume | null {
  const rank = { ok: 0, warn: 1, act: 2 } as const;
  let worst: DiskGuardVolume | null = null;
  for (const v of volumes) {
    if (!worst || rank[v.level] > rank[worst.level] || (rank[v.level] === rank[worst.level] && v.free < worst.free)) {
      worst = v;
    }
  }
  return worst;
}

function clock(unixSeconds: number): string {
  const d = new Date(unixSeconds * 1000);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

export function diskBanner(report: DiskGuardReport | null | undefined): DiskBanner | null {
  if (!report?.settings.enabled || report.level === "ok") return null;
  const v = lowest(report.volumes);
  if (!v || v.level === "ok") return null;
  const where = v.places[0]?.path ?? "a volume";
  let detail = `${formatBytes(v.free)} free on the volume holding ${where}.`;
  if (v.reclaimable && v.reclaimable > 0) {
    const lanes = v.reclaimable_lanes === 1 ? "1 lane" : `${v.reclaimable_lanes} lanes`;
    detail += ` Finished lanes' build output would free ${formatBytes(v.reclaimable)} (${lanes}).`;
  } else if (v.reclaimable === 0) {
    detail += " No finished lane has build output to delete: free some space.";
  }
  if (v.reclaimable_by_hand > 0) {
    detail += ` ${formatBytes(v.reclaimable_by_hand)} more is in projects with automatic cleanup off.`;
  }
  const act = v.level === "act";
  if (act && report.starts_overridden && report.settings.starts_allowed_until) {
    detail += ` Agents start anyway until ${clock(report.settings.starts_allowed_until)}.`;
  }
  return {
    key: `${v.volume}|${v.level}`,
    tone: act ? "act" : "warn",
    title: !act
      ? "Disk space is low"
      : report.starts_refused
        ? "Disk space is critically low: agent starts are paused"
        : "Disk space is critically low",
    detail,
    clean: v.reclaimable === null || v.reclaimable > 0,
    override: !act ? null : report.starts_refused ? "start" : report.starts_overridden ? "end" : null,
  };
}

/** A dismissal lasts one streak: while the banner stays the same. Once
 *  space recovers (no banner) or the level or volume changes, it's
 *  forgotten, so the next time space runs low the banner shows again. */
export function keepDismissal(dismissed: string | null, banner: DiskBanner | null): string | null {
  return banner && dismissed === banner.key ? dismissed : null;
}
