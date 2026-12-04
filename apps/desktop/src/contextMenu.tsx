// Right-click menus. The webview's own menu ("Reload", "Inspect") means
// nothing to someone using the app, so <ContextMenuHost /> (mounted once in
// App) suppresses it everywhere except text fields, where copy and paste
// still matter. Parts of the app that have actions call
// `openContextMenu(event, items)` from their onContextMenu handler.

import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";

export type MenuSource = MenuItem[] | (() => MenuItem[] | Promise<MenuItem[]>);

export type MenuItem =
  | ({ label: string; disabled?: boolean; title?: string } & (
    | { onSelect: () => void; submenu?: never }
    | { submenu: MenuSource; onSelect?: never }
  ))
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
const HOVER_OPEN = 150;
const HOVER_SWITCH = 350;

/** Each level owns its loading, placement and keyboard focus. Unmounting a
 * level cancels pending loads, so an old account request cannot reopen it. */
function MenuPanel({ source, request, anchor, autoFocus = true, close, back, onEnter }: {
  source: MenuSource;
  request?: MenuRequest;
  anchor?: HTMLButtonElement;
  autoFocus?: boolean;
  close: (refocus?: boolean) => void;
  back?: () => void;
  onEnter?: () => void;
}) {
  const [items, setItems] = useState<MenuItem[]>(Array.isArray(source) ? source : []);
  const [loading, setLoading] = useState(!Array.isArray(source));
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const [child, setChild] = useState<{ index: number; anchor: HTMLButtonElement; keyboard: boolean } | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const cancelHover = () => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  };
  useEffect(() => cancelHover, []);

  useEffect(() => {
    if (Array.isArray(source)) return;
    let cancelled = false;
    Promise.resolve().then(source).then((next) => {
      if (!cancelled) setItems(next);
    }, (error: unknown) => {
      if (!cancelled) setItems([{
        label: "Could not load submenu",
        title: error instanceof Error ? error.message : String(error),
        disabled: true,
        onSelect: () => {},
      }]);
    }).finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [source]);

  useLayoutEffect(() => {
    if (!ref.current) return;
    const { width, height } = ref.current.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const row = anchor?.getBoundingClientRect();
    let left = row ? row.right + 2 : request!.alignRight ? request!.x - width : request!.x;
    let top = row ? row.top - 4 : request!.y;
    if (left + width > vw - EDGE) left = row ? row.left - width - 2 : request!.x - width;
    if (!row && top + height > vh - EDGE) top = request!.y - height;
    setPos({
      left: Math.max(EDGE, Math.min(left, vw - width - EDGE)),
      top: Math.max(EDGE, Math.min(top, vh - height - EDGE)),
    });
  }, [items, loading, request, anchor]);

  const buttons = () => Array.from(ref.current?.querySelectorAll<HTMLButtonElement>("button.menu-item:not(:disabled)") ?? []);
  useEffect(() => {
    if (autoFocus && pos) (buttons()[0] ?? ref.current)?.focus({ preventScroll: true });
  }, [autoFocus, loading, pos]);

  const activate = (index: number, button: HTMLButtonElement, keyboard: boolean) => {
    cancelHover();
    const item = items[index];
    if (!item || item === "divider" || item.disabled) return;
    button.focus({ preventScroll: true });
    setChild(item.submenu ? { index, anchor: button, keyboard } : null);
  };
  const closeChild = () => {
    cancelHover();
    child?.anchor.focus({ preventScroll: true });
    setChild(null);
  };
  const onKeyDown = (e: React.KeyboardEvent) => {
    cancelHover();
    const list = buttons();
    const at = list.indexOf(document.activeElement as HTMLButtonElement);
    const move = (i: number) => {
      setChild(null);
      list[(i + list.length) % list.length]?.focus({ preventScroll: true });
    };
    switch (e.key) {
      case "ArrowDown": move(at + 1); break;
      case "ArrowUp": move(at < 0 ? list.length - 1 : at - 1); break;
      case "Home": move(0); break;
      case "End": move(list.length - 1); break;
      case "ArrowRight":
        if (at >= 0) {
          const button = list[at];
          const index = Number(button.dataset.index);
          if (items[index] !== "divider" && items[index].submenu) activate(index, button, true);
        }
        break;
      case "ArrowLeft":
      case "Escape":
        if (child) closeChild();
        else if (back) back();
        else if (e.key === "Escape") close();
        break;
      case "Tab": close(); break;
      case "Enter":
      case " ":
        if (at >= 0) list[at].click();
        break;
      default: return;
    }
    e.preventDefault();
    e.stopPropagation();
  };
  const selected = child ? items[child.index] : null;
  return (
    <div onMouseEnter={() => { cancelHover(); onEnter?.(); }} onMouseLeave={() => {
      cancelHover();
      // Keep the branch alive across the gap and while crossing other rows
      // diagonally. Entering any descendant cancels the pending switch.
      timer.current = setTimeout(closeChild, HOVER_SWITCH);
    }}>
      <div
        ref={ref}
        className="context-menu"
        role="menu"
        aria-label={anchor?.textContent ?? undefined}
        aria-busy={loading || undefined}
        tabIndex={-1}
        style={pos ?? { left: 0, top: 0, visibility: "hidden" }}
        onKeyDown={onKeyDown}
        onScroll={closeChild}
        onContextMenu={(e) => e.preventDefault()}
      >
        {loading ? <div className="menu-label">Loading…</div> : items.map((item, i) =>
          item === "divider" ? <div key={`d${i}`} className="menu-divider" role="separator" /> : (
            <button
              key={`${i}-${item.label}`}
              role="menuitem"
              className={`menu-item${child?.index === i ? " submenu-open" : ""}`}
              data-index={i}
              aria-haspopup={item.submenu ? "menu" : undefined}
              aria-expanded={item.submenu ? child?.index === i : undefined}
              disabled={item.disabled}
              title={item.title}
              tabIndex={-1}
              onMouseEnter={(e) => {
                cancelHover();
                if (item.disabled) return;
                const button = e.currentTarget;
                if (child?.index === i) return;
                if (child || item.submenu) {
                  timer.current = setTimeout(() => activate(i, button, false), child ? HOVER_SWITCH : HOVER_OPEN);
                } else activate(i, button, false);
              }}
              onMouseLeave={() => cancelHover()}
              onClick={(e) => {
                cancelHover();
                if (item.submenu) activate(i, e.currentTarget, true);
                else { close(); item.onSelect(); }
              }}
            >
              <span className="menu-item-label">{item.label}</span>
              {item.submenu && <span className="menu-chevron" aria-hidden="true">›</span>}
            </button>
          ),
        )}
      </div>
      {child && selected && selected !== "divider" && selected.submenu && (
        <MenuPanel key={child.index} source={selected.submenu} anchor={child.anchor}
          autoFocus={child.keyboard} close={close} back={closeChild}
          onEnter={() => { cancelHover(); onEnter?.(); }} />
      )}
    </div>
  );
}

export function ContextMenuHost() {
  const [req, setReq] = useState<MenuRequest | null>(null);
  const [generation, setGeneration] = useState(0);
  const ref = useRef<HTMLDivElement>(null);
  const restoreFocus = useRef<Element | null>(null);

  useEffect(() => {
    showMenu = (next) => {
      if (next && !req) restoreFocus.current = document.activeElement;
      setGeneration((n) => n + 1);
      setReq(next);
    };
    return () => { showMenu = null; };
  });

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
  }, [req]);

  if (!req) return null;
  return <div ref={ref}><MenuPanel key={generation} source={req.items} request={req} close={close} /></div>;
}
