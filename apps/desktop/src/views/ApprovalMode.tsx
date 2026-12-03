// The main chat's approval mode (#144): a chip next to the model picker,
// like T3 Code's mode chip. Ask: anything the rules don't allow asks you.
// Auto: Claude Code's auto mode runs safe actions and asks about risky ones.
// Full access: nothing asks (after a confirmation; never the default).
// Landing protected paths and secrets always ask. The chat and its agents
// can't change it; the default for chats that haven't chosen is in
// Settings › Agents.

import { useEffect, useRef, useState } from "react";
import type { ApprovalMode } from "../api";
import { confirmDialog, Spinner } from "../ui";

export const MODE_LABELS: Record<ApprovalMode, string> = { ask: "Ask", auto: "Auto", full: "Full access" };

export const MODE_DESCRIPTIONS: Record<ApprovalMode, string> = {
  ask: "Anything the rules don't allow asks you first.",
  auto: "Safe actions run on their own; risky ones ask you.",
  full: "Everything runs without asking. Use only when you trust the work.",
};

export const FULL_ACCESS_WARNING =
  "Full access lets the chat and its agents run any command, fetch from the web and change files without asking you. " +
  "Only landing protected paths and secrets still ask. Switch to Full access?";

/** Ask the owner before Full access; true to go ahead. */
export async function confirmMode(mode: ApprovalMode | "default", fallback: ApprovalMode): Promise<boolean> {
  const next = mode === "default" ? fallback : mode;
  return next !== "full" || confirmDialog(FULL_ACCESS_WARNING, "Use Full access");
}

export function ModeIcon({ mode, size = 13 }: { mode: ApprovalMode; size?: number }) {
  // A shield: outlined (Ask), half filled (Auto), open (Full access).
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden="true" className="mode-icon">
      <path d="M8 1.6 13.4 3.5v4.1c0 3.3-2.3 5.7-5.4 6.8-3.1-1.1-5.4-3.5-5.4-6.8V3.5Z" fill="none" stroke="currentColor"
        strokeWidth="1.4" strokeLinejoin="round" strokeDasharray={mode === "full" ? "2.2 1.8" : undefined} />
      {mode === "auto" && <path d="M8 3.4v9.2c-2.2-1-3.7-2.8-3.7-5V4.7Z" fill="currentColor" />}
      {mode === "ask" && <path d="M8 5.2v3.2M8 10.4v.1" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />}
    </svg>
  );
}

export function ApprovalModePicker(props: {
  /** The mode in effect. */
  mode: ApprovalMode;
  /** The chat's own choice (null: the default). */
  chosen: ApprovalMode | null;
  /** The default from Settings › Agents. */
  fallback: ApprovalMode;
  onChange: (mode: ApprovalMode | "default") => Promise<void>;
}) {
  const { mode, chosen, fallback, onChange } = props;
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const wrap = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (wrap.current && !wrap.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    window.addEventListener("mousedown", onDown, true);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown, true);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const pick = async (next: ApprovalMode | "default") => {
    setOpen(false);
    if (next === (chosen ?? "default")) return;
    if (!(await confirmMode(next, fallback))) return;
    setBusy(true);
    try { await onChange(next); } finally { setBusy(false); }
  };

  return (
    <div className="model-picker-wrap" ref={wrap}>
      <button type="button" className={`composer-tool mode-button ${mode === "full" ? "full" : ""}`}
        title={`Approval mode: ${MODE_LABELS[mode]}. ${MODE_DESCRIPTIONS[mode]}`} aria-haspopup="menu" aria-expanded={open}
        disabled={busy} onClick={() => setOpen(!open)}>
        {busy ? <Spinner /> : <ModeIcon mode={mode} />}
        <span className="ellipsis">{MODE_LABELS[mode]}</span>
        <span className="caret" aria-hidden="true">▾</span>
      </button>
      {open && (
        <div className="mode-popover" role="menu" aria-label="Approval mode">
          {(["ask", "auto", "full"] as ApprovalMode[]).map((m) => (
            <button key={m} type="button" role="menuitemradio" aria-checked={chosen === m}
              className={`mode-row ${chosen === m ? "selected" : ""} ${m === "full" ? "full" : ""}`} onClick={() => void pick(m)}>
              <ModeIcon mode={m} size={15} />
              <span className="grow">
                <span className="mode-name">{MODE_LABELS[m]}</span>
                <span className="mode-desc small-text">{MODE_DESCRIPTIONS[m]}</span>
              </span>
              {chosen === m && <span className="mode-check" aria-hidden="true">✓</span>}
            </button>
          ))}
          <button type="button" role="menuitemradio" aria-checked={chosen === null}
            className={`mode-row ${chosen === null ? "selected" : ""}`} onClick={() => void pick("default")}>
            <span className="mode-icon-space" />
            <span className="grow">
              <span className="mode-name">Default ({MODE_LABELS[fallback]})</span>
              <span className="mode-desc small-text">Follow Settings › Agents.</span>
            </span>
            {chosen === null && <span className="mode-check" aria-hidden="true">✓</span>}
          </button>
          <div className="mode-foot faint small-text">
            Also applies to this repo's lane agents. Landing protected paths and secrets always asks.
          </div>
        </div>
      )}
    </div>
  );
}
