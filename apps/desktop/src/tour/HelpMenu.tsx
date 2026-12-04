// Help, at the bottom of the sidebar: replay the tour, see what's new, or
// connect agents, or set up the phone.

import { useEffect, useRef, useState } from "react";
import { openTour, type TourRequest } from "./Tours";

const ITEMS: { req: TourRequest; label: string }[] = [
  { req: "first-run", label: "Take the tour" },
  { req: "whats-new", label: "What's new" },
  { req: "connect", label: "Connect your agents" },
  { req: "phone", label: "Use Pons from your phone" },
];

export function HelpMenu() {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);
  return (
    <div className="help-menu" ref={ref}>
      {open && (
        <div className="menu" role="menu">
          {ITEMS.map((item) => (
            <button key={item.req} role="menuitem" className="menu-item"
              onClick={() => { setOpen(false); openTour(item.req); }}>
              {item.label}
            </button>
          ))}
        </div>
      )}
      <button data-tour="help" className={`side-item ${open ? "active" : ""}`} aria-haspopup="menu" aria-expanded={open}
        onClick={() => setOpen(!open)}>
        <span className="faint side-icon">?</span>
        <span className="grow">Help</span>
      </button>
    </div>
  );
}
