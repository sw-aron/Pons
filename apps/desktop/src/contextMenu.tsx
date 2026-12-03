// Right-click menus. The webview's own menu ("Reload", "Inspect") means
// nothing to someone using the app, so <ContextMenuHost /> (mounted once in
// App) suppresses it everywhere except text fields, where copy and paste
// still matter. Parts of the app that have actions call
// `openContextMenu(event, items)` from their onContextMenu handler.

import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";

export type MenuItem =
  | { label: string; onSelect: () => void; disabled?: boolean; title?: string }
  | "divider";

interface MenuRequest {
  x: number;
  y: number;
  items: MenuItem[];
  /** Put the menu's right edge at x (a dropdown under a button on the right). */
  alignRight?: boolean;
}

let showMenu: ((req: MenuRequest | null) => void) | null = null;

export function openContextMenu(e: ReactMouseEvent | MouseEvent, items: MenuItem[]) {
  e.preventDefault();
  e.stopPropagation();
  showMenu?.({ x: e.clientX, y: e.clientY, items });
}

/** A menu at a point, e.g. a follow-up menu where the last one was. */
export function openMenuAt(x: number, y: number, items: MenuItem[]) {
  showMenu?.({ x, y, items });
}

/** A dropdown: the same menu, under a button (right edges lined up). */
export function openMenuBelow(anchor: HTMLElement, items: MenuItem[]) {
  const r = anchor.getBoundingClientRect();
  showMenu?.({ x: r.right, y: r.bottom + 4, items, alignRight: true });
}

/** Text fields keep the native menu (copy, paste, spelling). */
function wantsNativeMenu(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  const field = target.closest("input, textarea, [contenteditable=''], [contenteditable='true']");
  if (!field) return false;
  if (field instanceof HTMLInputElement) {
    return !["button", "checkbox", "radio", "range", "color", "file", "submit", "reset", "image"].includes(field.type);
  }
  return true;
}

const EDGE = 6;

export function ContextMenuHost() {
  const [req, setReq] = useState<MenuRequest | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const restoreFocus = useRef<Element | null>(null);

  useEffect(() => {
    showMenu = (next) => {
      if (next && !req) restoreFocus.current = document.activeElement;
      setPos(null);
      setReq(next);
    };
    return () => {
      showMenu = null;
    };
  });

  // No native menu outside text fields, app-wide.
  useEffect(() => {
    const onContext = (e: MouseEvent) => {
      if (!wantsNativeMenu(e.target)) e.preventDefault();
    };
    document.addEventListener("contextmenu", onContext);
    return () => document.removeEventListener("contextmenu", onContext);
  }, []);

  const close = (refocus = true) => {
    setReq(null);
    const el = restoreFocus.current;
    restoreFocus.current = null;
    if (refocus && el instanceof HTMLElement && document.contains(el)) el.focus({ preventScroll: true });
  };

  // Keep the menu inside the window: flip left/up when it would overflow.
  useLayoutEffect(() => {
    if (!req || !ref.current) return;
    const { width, height } = ref.current.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let left = req.alignRight ? Math.max(EDGE, req.x - width) : req.x;
    let top = req.y;
    if (left + width > vw - EDGE) left = Math.max(EDGE, req.x - width);
    if (top + height > vh - EDGE) top = Math.max(EDGE, req.y - height);
    setPos({ left: Math.min(left, vw - width - EDGE), top: Math.min(top, vh - height - EDGE) });
  }, [req]);

  // Focus the first item once placed, so the keyboard works right away.
  useEffect(() => {
    if (req && pos) items()[0]?.focus({ preventScroll: true });
  }, [req, pos]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!req) return;
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) close(false);
    };
    const onScroll = (e: Event) => {
      if (ref.current && e.target instanceof Node && ref.current.contains(e.target)) return;
      close(false);
    };
    const onBlur = () => close(false);
    window.addEventListener("mousedown", onDown, true);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("wheel", onScroll, { capture: true, passive: true });
    window.addEventListener("resize", onBlur);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("mousedown", onDown, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("wheel", onScroll, true);
      window.removeEventListener("resize", onBlur);
      window.removeEventListener("blur", onBlur);
    };
  }, [req]); // eslint-disable-line react-hooks/exhaustive-deps

  const items = () =>
    Array.from(ref.current?.querySelectorAll<HTMLButtonElement>("button.menu-item:not(:disabled)") ?? []);

  const onKeyDown = (e: React.KeyboardEvent) => {
    const list = items();
    const at = list.indexOf(document.activeElement as HTMLButtonElement);
    const move = (i: number) => list[(i + list.length) % list.length]?.focus();
    switch (e.key) {
      case "ArrowDown": move(at + 1); break;
      case "ArrowUp": move(at < 0 ? list.length - 1 : at - 1); break;
      case "Home": move(0); break;
      case "End": move(list.length - 1); break;
      case "Escape": close(); break;
      case "Tab": close(); break;
      case "Enter":
      case " ":
        if (at >= 0) list[at].click();
        break;
      default:
        return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  if (!req) return null;
  return (
    <div
      ref={ref}
      className="context-menu"
      role="menu"
      style={pos ? { left: pos.left, top: pos.top } : { left: req.x, top: req.y, visibility: "hidden" }}
      onKeyDown={onKeyDown}
      onContextMenu={(e) => e.preventDefault()}
    >
      {req.items.map((item, i) =>
        item === "divider" ? (
          <div key={`d${i}`} className="menu-divider" role="separator" />
        ) : (
          <button
            key={`${i}-${item.label}`}
            role="menuitem"
            className="menu-item"
            disabled={item.disabled}
            title={item.title}
            tabIndex={-1}
            onMouseEnter={(e) => e.currentTarget.focus({ preventScroll: true })}
            onClick={() => {
              close();
              item.onSelect();
            }}
          >
            {item.label}
          </button>
        ),
      )}
    </div>
  );
}
