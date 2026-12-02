// The right-click menus for a repo and a lane, shared by the sidebar rows and
// the view headers, and the sidebar's collapsed projects (remembered across
// launches). Every action here is an existing MCP tool (lane_remove,
// repo_remove) or local UI (show in Finder, collapse).

import { useSyncExternalStore } from "react";
import { api } from "./api";
import type { MenuItem } from "./contextMenu";
import { confirmDialog } from "./ui";

// ---------- collapsed projects ----------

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

export const collapse = {
  toggle: (repo: string) => setCollapsedState({ ...collapsed, [repo]: !collapsed[repo] }),
  all: (repos: string[]) => setCollapsedState(Object.fromEntries(repos.map((r) => [r, true]))),
  none: () => setCollapsedState({}),
};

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
}): MenuItem[] {
  const everything = allCollapsed(o.state, o.repos);
  return [
    { label: "Show in Finder", onSelect: () => void api.reveal(o.repo), title: o.repo },
    { label: "New lane", onSelect: o.newLane },
    { label: o.state[o.repo] ? "Expand" : "Collapse", onSelect: () => collapse.toggle(o.repo) },
    everything
      ? { label: "Expand all projects", onSelect: collapse.none }
      : { label: "Collapse all projects", onSelect: () => collapse.all(o.repos) },
    "divider",
    { label: "Remove from list…", onSelect: o.forget },
  ];
}

export function laneMenu(o: {
  path: string;
  /** Omitted when the lane is already open. */
  open?: () => void;
  /** Ask, then remove; the caller shows errors. */
  remove: () => void;
}): MenuItem[] {
  return [
    ...(o.open ? [{ label: "Open", onSelect: o.open }] : []),
    { label: "Show in Finder", onSelect: () => void api.reveal(o.path), title: o.path },
    "divider",
    { label: "Remove lane…", onSelect: o.remove },
  ];
}
