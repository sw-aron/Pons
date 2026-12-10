// The right-click menus for a repo and a lane, shared by the sidebar rows and
// the view headers, and the sidebar's collapsed projects (remembered across
// launches). Every action here is an existing MCP tool (lane_remove,
// repo_remove) or local UI (show in Finder, collapse).

import { useSyncExternalStore } from "react";
import { api, type GitAccountList, type RepoAccount } from "./api";
import type { MenuItem, MenuSource } from "./contextMenu";
import { isRemote } from "./machineRoute";
import { confirmDialog } from "./ui";

// ---------- collapsed projects and tasks ----------

const KEY = "pons.collapsed";
type Collapsed = Record<string, boolean>;

function load(): Collapsed {
  try {
    const saved = localStorage.getItem(KEY);
    const parsed = saved ? (JSON.parse(saved) as unknown) : null;
    return parsed && typeof parsed === "object" ? (parsed as Collapsed) : {};
  } catch {
    return {};
  }
}

let collapsed: Collapsed = load();
const listeners = new Set<() => void>();

function setCollapsedState(next: Collapsed) {
  collapsed = next;
  try {
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    /* storage can be unavailable; collapse just isn't remembered */
  }
  listeners.forEach((l) => l());
}

/** Keys are a project's path, or `taskKey(repo, id)` for a folded task
 * (#81); "all"/"none" only touch projects, so folded tasks stay folded. */
export const collapse = {
  toggle: (key: string) => setCollapsedState({ ...collapsed, [key]: !collapsed[key] }),
  all: (repos: string[]) => setCollapsedState({ ...collapsed, ...Object.fromEntries(repos.map((r) => [r, true])) }),
  none: (repos: string[]) => setCollapsedState(Object.fromEntries(Object.entries(collapsed).filter(([k]) => !repos.includes(k)))),
};
export const taskKey = (repo: string, id: string) => `task:${repo}\n${id}`;
/** Whether a project's inactive rows are shown. They're hidden by default, so
 * unlike the others this key being set means open. */
export const inactiveKey = (repo: string) => `inactive:${repo}`;

export function useCollapsed(): Collapsed {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => collapsed,
  );
}

export const allCollapsed = (state: Collapsed, repos: string[]) => repos.length > 0 && repos.every((r) => state[r]);

// ---------- confirmations (the same words wherever the action is offered) ----------

export const confirmForgetRepo = (name: string) =>
  confirmDialog(`Remove ${name} from Pons's list? Its files and lanes are untouched.`, "Forget");

export const confirmRemoveLane = (lane: string) =>
  confirmDialog(`Remove lane "${lane}"? Its working copy is deleted and unlanded work is dropped.`, "Remove");

// ---------- menus ----------

export function repoMenu(o: {
  repo: string;
  repos: string[];
  state: Collapsed;
  newLane: () => void;
  /** Ask, then remove from the list; the caller shows errors. */
  forget: () => void;
  /** Load the git account submenu (see `accountMenu`). */
  gitAccount?: MenuSource;
  /** Ask, then queue an exit (#129); the caller shows errors. */
  queueExit?: () => void;
  /** Open the project's deploy command editor (#129). */
  deploy?: () => void;
  /** Open the project's build output cleanup settings. */
  cleanup?: () => void;
}): MenuItem[] {
  const everything = allCollapsed(o.state, o.repos);
  // Another computer's files and its list of projects aren't reached from here.
  const here = !isRemote(o.repo);
  return [
    ...(here ? [{ label: "Show in Finder", onSelect: () => void api.reveal(o.repo, o.repo), title: o.repo }] : []),
    { label: "New lane", onSelect: o.newLane },
    ...(o.queueExit ? [{ label: "Queue exit…", onSelect: o.queueExit, title: "When running agents are done: finish (land, docs, push, deploy) or pause (handoff, save lanes)" }] : []),
    ...(o.gitAccount ? [{ label: "Git account", submenu: o.gitAccount, title: "Which account commits, pushes and opens pull requests here" }] : []),
    ...(o.deploy ? [{ label: "Deploy command…", onSelect: o.deploy, title: "What a finished exit runs after pushing trunk" }] : []),
    ...(o.cleanup ? [{ label: "Build output cleanup…", onSelect: o.cleanup, title: "Which build output finished lanes lose, and whether that happens on its own" }] : []),
    { label: o.state[o.repo] ? "Expand" : "Collapse", onSelect: () => collapse.toggle(o.repo) },
    everything
      ? { label: "Expand all projects", onSelect: () => collapse.none(o.repos) }
      : { label: "Collapse all projects", onSelect: () => collapse.all(o.repos) },
    ...(here ? ["divider" as const, { label: "Remove from list…", onSelect: o.forget }] : []),
  ];
}

export function laneMenu(o: {
  repo: string;
  path: string;
  /** Omitted when the lane is already open. */
  open?: () => void;
  /** Ask, then remove; the caller shows errors. */
  remove: () => void;
  /** Show what would go, ask, then delete the lane's build output; the caller shows errors. */
  clean?: () => void;
}): MenuItem[] {
  return [
    ...(o.open ? [{ label: "Open", onSelect: o.open }] : []),
    ...(isRemote(o.repo) ? [] : [{ label: "Show in Finder", onSelect: () => void api.reveal(o.repo, o.path), title: o.path }]),
    ...(o.open || !isRemote(o.repo) ? ["divider" as const] : []),
    ...(o.clean ? [{ label: "Clean build output…", onSelect: o.clean, title: "Delete what builds made (target/debug, installed node_modules packages, ...); anything else in those folders, source and .pons-private stay" }] : []),
    { label: "Remove lane…", onSelect: o.remove },
  ];
}

/** The git account picker for a repo (`pons account use`): the default,
 * each account, or the global git setup. A check marks the current one. */
export function accountMenu(o: {
  list: GitAccountList;
  current: RepoAccount;
  /** null: back to the default; "system": global git setup. */
  pick: (account: string | null) => void;
}): MenuItem[] {
  const mark = (on: boolean) => (on ? "✓ " : "   ");
  const def = o.list.accounts.find((a) => a.default);
  const items: MenuItem[] = [
    {
      label: `${mark(o.current.assigned === null)}Default${def ? ` (${def.login ? `@${def.login}` : def.id})` : ": global git setup"}`,
      onSelect: () => o.pick(null),
    },
    ...o.list.accounts.map((a) => ({
      label: `${mark(o.current.assigned === a.id)}${a.id}${a.login ? ` · @${a.login}` : ""}`,
      title: `${a.name} <${a.email}>`,
      onSelect: () => o.pick(a.id),
    })),
    {
      label: `${mark(o.current.assigned === "system")}Global git setup`,
      title: "Your own git and gh config, as without accounts",
      onSelect: () => o.pick("system"),
    },
  ];
  if (o.list.accounts.length === 0) {
    items.push("divider", { label: "Add accounts in Settings › Git accounts", onSelect: () => {}, disabled: true });
  }
  const id = o.current.identity;
  if (id) {
    const from = {
      account: "Pons git account",
      "repo-config": "repo git config",
      "global-config": "global git config",
      "system-config": "system git config",
      command: "GIT_CONFIG_PARAMETERS",
      fallback: "no git identity set",
    }[id.source] ?? id.source;
    items.push("divider", {
      label: `Commits as ${id.name} <${id.email}> · ${from}`,
      title: id.origin,
      onSelect: () => {},
      disabled: true,
    });
  }
  return items;
}
