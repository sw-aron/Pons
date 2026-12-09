// Panels at the window's left that can be resized and, the sidebar, hidden.
// Sizes are remembered on this computer.

import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { clampWidth, dragTo, type PanelSize } from "./sidePanelRules";
import { SidebarIcon } from "./icons";

export const SIDEBAR: PanelSize = { initial: 260, min: 190, max: 520, hideBelow: 120 };
export const FILE_TREE: PanelSize = { initial: 270, min: 160, max: 640, hideBelow: 0 };

/** Shows the sidebar again, for parts of the app that point at it (the tour). */
const SHOW = "pons:show-sidebar";
export const showSidebar = () => window.dispatchEvent(new Event(SHOW));

function load(key: string): string | null {
  try { return localStorage.getItem(key); } catch { return null; }
}
function save(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* not remembered */ }
}

export function usePanelWidth(name: string, size: PanelSize) {
  const key = `pons.width.${name}`;
  const [width, setWidth] = useState(() => clampWidth(Number(load(key)) || size.initial, size));
  const resize = useCallback((w: number) => {
    const next = clampWidth(w, size);
    setWidth(next);
    save(key, String(next));
  }, [key, size]);
  return [width, resize] as const;
}

const HIDDEN = "pons.sidebar.hidden";

export function useSidebar() {
  const [width, resize] = usePanelWidth("sidebar", SIDEBAR);
  const [hidden, setHiddenState] = useState(() => load(HIDDEN) === "1");
  const setHidden = useCallback((on: boolean) => {
    setHiddenState(on);
    save(HIDDEN, on ? "1" : "0");
  }, []);
  useEffect(() => {
    const show = () => setHidden(false);
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      if (document.querySelector(".modal-backdrop")) return;
      if (e.key === "\\") {
        e.preventDefault();
        if (!e.repeat) setHidden(!hidden);
      } else if (hidden && (e.key === "k" || e.key === "f")) {
        // The search field is in it, and takes the focus next.
        flushSync(show);
      }
    };
    window.addEventListener(SHOW, show);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener(SHOW, show);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [hidden, setHidden]);
  return { width, resize, hidden, setHidden };
}

export function SidebarToggle({ hidden, setHidden }: { hidden: boolean; setHidden: (on: boolean) => void }) {
  const label = hidden ? "Show sidebar" : "Hide sidebar";
  return (
    <button className="icon-btn sidebar-toggle" aria-label={label} title={`${label} (⌘\\)`} onClick={() => setHidden(!hidden)}>
      <SidebarIcon />
    </button>
  );
}

/** The right edge of a panel: drag it, double-click for the first size, or use the arrow keys. */
export function ResizeHandle({ label, width, size, onResize, onHide }: {
  label: string;
  width: number;
  size: PanelSize;
  onResize: (width: number) => void;
  onHide?: () => void;
}) {
  const el = useRef<HTMLDivElement>(null);
  const end = useRef<(() => void) | null>(null);
  useEffect(() => () => end.current?.(), []);

  const start = (e: React.PointerEvent) => {
    if (e.button !== 0 || !el.current?.parentElement) return;
    e.preventDefault();
    const left = el.current.parentElement.getBoundingClientRect().left;
    const move = (m: PointerEvent) => {
      const to = dragTo(m.clientX - left, size, !!onHide);
      if (to === "hide") {
        end.current?.();
        onHide?.();
      } else {
        onResize(to);
      }
    };
    const stop = () => end.current?.();
    end.current = () => {
      end.current = null;
      document.body.classList.remove("resizing-panel");
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      window.removeEventListener("blur", stop);
    };
    document.body.classList.add("resizing-panel");
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
    window.addEventListener("blur", stop);
  };

  return (
    <div
      ref={el}
      className="resize-handle"
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuenow={width}
      aria-valuemin={size.min}
      aria-valuemax={size.max}
      tabIndex={0}
      title="Drag to resize. Double-click to reset."
      onPointerDown={start}
      onDoubleClick={() => onResize(size.initial)}
      onKeyDown={(e) => {
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        e.preventDefault();
        onResize(width + (e.key === "ArrowLeft" ? -16 : 16));
      }}
    />
  );
}
