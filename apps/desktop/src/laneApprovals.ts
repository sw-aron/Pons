import type { Review } from "./api";

export interface LaneVersion { tree_id: string; parent_id: string }
export interface WaivedFindings {
  repo: string;
  lane: string;
  version: LaneVersion;
  findings: string[];
}

export function reviewVersion(review: Review | null): LaneVersion | null {
  return review?.tree_id ? { tree_id: review.tree_id, parent_id: review.base_commit_id } : null;
}

/** A refreshed review or a late confirmation must not transfer a waiver. */
export function currentWaivers(saved: WaivedFindings | null, repo: string, lane: string, version: LaneVersion | null): string[] {
  return saved && version && saved.repo === repo && saved.lane === lane
    && saved.version.tree_id === version.tree_id && saved.version.parent_id === version.parent_id
    ? saved.findings : [];
}

/** Both landing paths carry the version selected by the person. */
export function waiverArgs(findings: string[], version?: LaneVersion | null) {
  if (findings.length && !version) throw new Error("Refresh the review before waiving findings; update Pons if no version is available.");
  return { allow_secrets: findings, waived_version: findings.length ? version : null };
}
