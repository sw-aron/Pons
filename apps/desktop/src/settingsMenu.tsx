// Settings, at the bottom of the sidebar (#124). Clicking opens the Settings
// page as before. Hovering shows its table of contents in a popover beside the
// button, like a submenu; picking a section opens Settings scrolled to it.

import { useEffect, useRef, useState } from "react";
import { SETTINGS_SECTIONS, type SettingsSectionId } from "./views/settingsSections";

export function SettingsMenu({ active, open: openSettings }: { active: boolean; open: (section?: SettingsSectionId) => void }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const timer = useRef<number | undefined>(undefined);

  const later = (fn: () => void, ms: number) => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(fn, ms);
  };
  useEffect(() => () => window.clearTimeout(timer.current), []);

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
    <div
      className="help-menu settings-menu"
      ref={ref}
      onMouseEnter={() => later(() => setOpen(true), 100)}
      onMouseLeave={() => later(() => setOpen(false), 250)}
    >
      {open && (
        <div className="menu" role="menu" aria-label="Settings sections">
          <div className="menu-label">Settings</div>
          {SETTINGS_SECTIONS.map((s) => (
            <button key={s.id} role="menuitem" className="menu-item"
              onClick={() => { window.clearTimeout(timer.current); setOpen(false); openSettings(s.id); }}>
              {s.title}
            </button>
          ))}
        </div>
      )}
      <button className={`side-item ${active || open ? "active" : ""}`} aria-haspopup="menu" aria-expanded={open}
        onClick={() => { window.clearTimeout(timer.current); setOpen(false); openSettings(); }}>
        <span className="faint side-icon">⚙</span>
        <span className="grow">Settings</span>
      </button>
    </div>
  );
}
