// The sidebar's project order: drag a project row to move it. The order is
// this app's own preference (remembered across launches), not repo state;
// projects it doesn't know yet keep their listed order at the end.

import { useEffect, useRef, useState, useSyncExternalStore } from "react";

const KEY = "pons.repoOrder";

function load(): string[] {
  try {
    const parsed = JSON.parse(localStorage.getItem(KEY) ?? "null") as unknown;
    return Array.isArray(parsed) ? parsed.filter((p): p is string => typeof p === "string") : [];
  } catch {
    return [];
  }
}

let order: string[] = load();
const listeners = new Set<() => void>();

function save(next: string[]) {
  order = next;
  try {
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    /* storage can be unavailable; the order just isn't remembered */
  }
  listeners.forEach((l) => l());
}

export function useRepoOrder(): string[] {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => order,
  );
}

/** `items` in the saved order; ones not in it keep their order, after the rest. */
export function sortByOrder<T>(items: T[], path: (t: T) => string, saved: string[]): T[] {
  const rank = new Map(saved.map((p, i) => [p, i]));
  return items
    .map((item, i) => ({ item, i, r: rank.get(path(item)) ?? saved.length + i }))
    .sort((a, b) => a.r - b.r)
    .map((x) => x.item);
}

/** Move `from` next to `to` (before or after it) in `current`, the shown order. */
export function moveRepo(current: string[], from: string, to: string, before: boolean) {
  if (from === to) return;
  const rest = current.filter((p) => p !== from);
  const at = rest.indexOf(to);
  if (at < 0) return;
  rest.splice(before ? at : at + 1, 0, from);
  save(rest);
}

export type DropTarget = { path: string; before: boolean };

/** Pointer-driven dragging of project rows (HTML5 drag and drop is swallowed by
 * the desktop webview's file-drop handling). Rows carry `data-repo-path`; a
 * drag starts after the pointer moves a few pixels, so plain clicks still work,
 * and the click that ends a drag is swallowed. */
export function useRepoDrag(current: string[]) {
  const [dragging, setDragging] = useState<string | null>(null);
  const [target, setTarget] = useState<DropTarget | null>(null);
  const state = useRef<{ path: string; y: number; active: boolean; target: DropTarget | null } | null>(null);
  const currentRef = useRef(current);
  currentRef.current = current;

  useEffect(() => {
    const targetAt = (x: number, y: number): DropTarget | null => {
      const el = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-repo-path]");
      const path = el?.dataset.repoPath;
      if (!el || !path) return null;
      const r = el.getBoundingClientRect();
      return { path, before: y < r.top + r.height / 2 };
    };
    const onMove = (e: PointerEvent) => {
      const s = state.current;
      if (!s) return;
      if (!s.active) {
        if (Math.abs(e.clientY - s.y) < 5) return;
        s.active = true;
        setDragging(s.path);
        document.body.classList.add("dragging-repo");
      }
      s.target = targetAt(e.clientX, e.clientY);
      setTarget(s.target && s.target.path !== s.path ? s.target : null);
    };
    const end = (drop: boolean) => {
      const s = state.current;
      state.current = null;
      if (!s?.active) return;
      document.body.classList.remove("dragging-repo");
      setDragging(null);
      setTarget(null);
      // The click that ends the drag shouldn't open the project.
      const swallow = (e: MouseEvent) => { e.stopPropagation(); e.preventDefault(); };
      window.addEventListener("click", swallow, { capture: true, once: true });
      setTimeout(() => window.removeEventListener("click", swallow, { capture: true }), 0);
      if (drop && s.target) moveRepo(currentRef.current, s.path, s.target.path, s.target.before);
    };
    const onUp = () => end(true);
    const onCancel = () => end(false);
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") end(false); };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKey);
    };
  }, []);

  /** For the row's onPointerDown. */
  const start = (path: string) => (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    // Not from the fold arrow or the + button.
    if ((e.target as HTMLElement).closest(".fold-btn, .icon-btn")) return;
    state.current = { path, y: e.clientY, active: false, target: null };
  };
  return { dragging, target, start };
}
