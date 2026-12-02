// Shared shapes for the first-run tour and the what's-new tours.

/**
 * Where a step needs the app to be before its anchor can be shown:
 * a repo's tab, any lane, or the shared-assets page. Steps without a place
 * point at something that's always visible (the sidebar) or at nothing.
 */
export type TourPlace = { kind: "repo"; tab?: "chat" | "code" | "history" | "landing" | "issues" | "agents" | "cost" } | { kind: "lane" } | { kind: "assets" };

export interface TourStep {
  title: string;
  text: string;
  /** A `data-tour` value; every element carrying it is spotlit together. */
  anchor?: string;
  place?: TourPlace;
  /** Groups steps (a version in what's-new); shown above the title. */
  group?: string;
  /** A short line under the group, e.g. the release date. */
  groupNote?: string;
}
