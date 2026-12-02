// What's new, one entry per app version, newest first. Tour content ships
// with the app: when a change is worth a tour stop, add an item to the entry
// for the version it ships in (add a new entry when you bump the version in
// package.json and src-tauri/tauri.conf.json). `anchor` is a `data-tour`
// value in the UI and `place` is where the app goes to show it.

import type { TourPlace, TourStep } from "../tour/types";

export interface WhatsNewItem {
  title: string;
  text: string;
  anchor?: string;
  place?: TourPlace;
}

export interface WhatsNewEntry {
  version: string;
  /** YYYY-MM-DD */
  date: string;
  items: WhatsNewItem[];
}

export const WHATS_NEW: WhatsNewEntry[] = [
  {
    version: "0.2.1",
    date: "2026-12-02",
    items: [
      {
        title: "Updates install themselves",
        text: "Pons checks for a new version every minute, downloads it in the background and offers a one-click restart that reopens where you were. This note arriving means it worked.",
      },
      {
        title: "Notifications",
        text: "Pons tells you when an agent finishes, checks fail, a lane is ready, an approval is needed, a landing goes through or a queue run fails. Switch each kind on or off in Settings.",
      },
      {
        title: "Lane previews",
        text: "Run a lane's dev server on its own port and try the change before landing it. Pons picks the command from pons.toml or package.json.",
        anchor: "preview",
      },
      {
        title: "Change sets",
        text: "Lanes in several repos can be reviewed and landed together: every repo's checks run first, and nothing lands unless they all pass (pons set).",
      },
      {
        title: "Polish",
        text: "Window controls inside the app, quieter borders, a reason on every disabled button, Add remote for repos without one, Push right after a local landing, and agent answers shown apart from tool warnings.",
        anchor: "remote",
      },
      {
        title: "A normal installer",
        text: "Releases now include a .dmg for first installs.",
      },
    ],
  },
  {
    version: "0.2.0",
    date: "2026-12-01",
    items: [
      {
        title: "Tours",
        text: "A first-run tour, a step that connects Pons to Claude Code, Codex and others, and these what's-new notes after each update. Replay any of them from Help.",
        anchor: "help",
      },
      {
        title: "Landing queue and pull requests",
        text: "Queue lanes to land one at a time (sync, test, land, next). In PR mode, landings go out as pull requests and are squash-merged once CI passes; Publish lives here too.",
        anchor: "tab-landing",
        place: { kind: "repo", tab: "landing" },
      },
      {
        title: "Scopes and protected paths",
        text: "Limit which paths a lane may change, make a scope a lock between lanes, and require a human approval for protected paths. The scope chip on a lane is editable.",
        anchor: "lane-meta",
        place: { kind: "lane" },
      },
      {
        title: "Checkpoints and undo",
        text: "Every snapshot of a lane's change is a checkpoint. Undo restores one, and undo is itself undoable.",
        anchor: "checkpoints",
        place: { kind: "lane" },
      },
      {
        title: "Issues",
        text: "Issues live in the repo, work offline and sync both ways with GitHub. Start work on one and its lane is linked to it.",
        anchor: "tab-issues",
        place: { kind: "repo", tab: "issues" },
      },
      {
        title: "Cost per lane",
        text: "Tokens, dollars and time for every agent run Pons starts, per lane, agent and model.",
        anchor: "tab-cost",
        place: { kind: "repo", tab: "cost" },
      },
      {
        title: "Shared assets and secrets",
        text: "A library of MCP servers, skills, agents and rules that repos inherit, and a secrets broker: values stay in the keychain and agents only get references.",
        anchor: "assets",
      },
      {
        title: "Handoff notes, auto-fix and secret scanning",
        text: "Agents leave a note of what's done and what's next, failed checks can start a fixer agent, and landing scans added lines for keys and tokens.",
      },
      {
        title: "Remote access",
        text: "ponsd can serve phones and other machines over authenticated HTTP: `pons daemon serve-remote` and `pons remote token create`.",
      },
    ],
  },
  {
    version: "0.1.0",
    date: "2026-12-01",
    items: [
      {
        title: "Projects and lanes",
        text: "Every repo Pons manages, with its lanes underneath. A lane is an isolated workspace for one change, by you or an agent.",
        anchor: "projects",
      },
      {
        title: "Agents in their own lanes",
        text: "Start Claude or Codex on a task in a new lane and follow its output.",
        anchor: "new-lane",
        place: { kind: "repo" },
      },
      {
        title: "Test & land",
        text: "Review a lane intent-first, run the checks in pons.toml and land it on trunk.",
        anchor: "land",
        place: { kind: "lane" },
      },
      {
        title: "Code and history",
        text: "Browse code with who wrote each line, which model and why, and every landing with its provenance.",
        anchor: "tab-history",
        place: { kind: "repo", tab: "history" },
      },
      {
        title: "Git bridge",
        text: "Fetch and Push, plain git commits adopted automatically, and a choice of who owns trunk: the git remote or Pons.",
        anchor: "remote",
        place: { kind: "repo" },
      },
      {
        title: "Fast lanes",
        text: "Lanes are copy-on-write clones of the checkout, build output included, so a new lane is ready in about a second even on very large repos.",
      },
    ],
  },
];

/** Compare dotted versions numerically ("0.10.0" > "0.9.1"). */
export function compareVersions(a: string, b: string): number {
  const pa = a.split(/[.+-]/).map((n) => parseInt(n, 10) || 0);
  const pb = b.split(/[.+-]/).map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const d = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (d) return d;
  }
  return 0;
}

/** Entries newer than `lastSeen` and no newer than `current`, newest first. */
export function missedEntries(lastSeen: string, current: string): WhatsNewEntry[] {
  return WHATS_NEW.filter((e) => compareVersions(e.version, lastSeen) > 0 && compareVersions(e.version, current) <= 0)
    .sort((a, b) => compareVersions(b.version, a.version));
}

export function formatDate(date: string): string {
  const d = new Date(`${date}T12:00:00`);
  return Number.isNaN(d.getTime()) ? date : d.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

/** One stacked tour: every entry's items in order, grouped by version. */
export function whatsNewSteps(entries: WhatsNewEntry[]): TourStep[] {
  return entries.flatMap((e) =>
    e.items.map((item) => ({ ...item, group: `What's new in ${e.version}`, groupNote: formatDate(e.date) })),
  );
}
