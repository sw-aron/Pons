// The first-run tour: one stop per part of the app. "Connect your agents"
// follows it as its own skippable step (ConnectAgents.tsx).

import type { TourStep } from "./types";

export const FIRST_RUN_STEPS: TourStep[] = [
  {
    title: "Welcome to Pons",
    text: "Pons is source control built for agents: every agent (and you) works in its own lane, Pons records everything on disk, and each change keeps who made it, why, and in which conversation. Your history stays plain git. This tour takes a minute; skip it any time and replay it from Help.",
  },
  {
    title: "Projects",
    text: "Every repo Pons manages. Add one with ＋, or run `pons init` in a terminal. Click a project to open its main chat; the ＋ on it starts a new lane.",
    anchor: "projects",
  },
  {
    title: "Tasks and lanes",
    text: "Under each project: tasks fold open to show their sub-tasks, and each problem is one row with its status underneath (coder · running, tester, done). A lane is an isolated workspace (a copy-on-write clone and a git worktree) for one change; click a row to open it. The dot pulses while an agent is working.",
    anchor: "lanes",
  },
  {
    title: "Start work",
    text: "The ＋ on a project (or New lane in its right-click menu) opens a lane, for yourself or with Claude or Codex. Pick an issue to work on and limit which paths the lane may change.",
    anchor: "new-lane",
  },
  {
    title: "Land, or Test & land",
    text: "A lane shows its intent, diff, checks and handoff note. Land puts the change on trunk, rebased onto the latest; with checks in pons.toml it becomes Test & land. Sync, undo and Add to queue are here too.",
    anchor: "land",
    place: { kind: "lane" },
  },
  {
    title: "Landing queue",
    text: "Lanes queued here land one at a time: sync, test, land, next. In PR mode you also publish landings as pull requests from here.",
    anchor: "tab-landing",
    place: { kind: "repo", tab: "landing" },
  },
  {
    title: "Issues",
    text: "Issues live in the repo, work offline and sync with GitHub Issues. Start work on one and its lane links back to it.",
    anchor: "tab-issues",
    place: { kind: "repo", tab: "issues" },
  },
  {
    title: "History",
    text: "Every landing with its intent, author (human or agent, which model), checks and conversation. Code shows the same for each line.",
    anchor: "tab-history",
    place: { kind: "repo", tab: "history" },
  },
  {
    title: "Remote, Fetch and Push",
    text: "The chip says who owns trunk (the git remote or Pons) and whether you're in sync; click it to switch. Fetch brings trunk up to date, and Push appears when there's something to push.",
    anchor: "remote",
    place: { kind: "repo", tab: "code" },
  },
  {
    title: "Shared assets and secrets",
    text: "MCP servers, skills, agents and rules shared across repos, and secrets kept in the keychain: agents get references, never values.",
    anchor: "assets",
  },
  {
    title: "Help",
    text: "Replay this tour, see what's new, or connect your agents later from here.",
    anchor: "help",
  },
];
