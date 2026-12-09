// A step-by-step spotlight: dims the window, cuts a hole around the part of
// the UI a step is about, and anchors a callout next to it. Keyboard: → or
// Enter for next, ← for back, Esc to skip.

import { Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { showSidebar } from "../sidePanel";
import type { TourStep } from "./types";

interface Rect {
  top: number;
  left: number;
  width: number;
  height: number;
}

const PAD = 6;
/** Keep the ring's 2px border inside the window, even for parts at its edge. */
const EDGE = 2;

function ringBox(hole: { top: number; left: number; width: number; height: number }) {
  const left = Math.max(EDGE, hole.left - PAD);
  const top = Math.max(EDGE, hole.top - PAD);
  const right = Math.min(window.innerWidth - EDGE, hole.left + hole.width + PAD);
  const bottom = Math.min(window.innerHeight - EDGE, hole.top + hole.height + PAD);
  return { top, left, width: Math.max(0, right - left), height: Math.max(0, bottom - top) };
}
const GAP = 12;
const CARD_W = 340;

/** The union of every visible element carrying `data-tour="<anchor>"`. */
function measure(anchor: string): Rect | null {
  const els = Array.from(document.querySelectorAll<HTMLElement>(`[data-tour="${anchor}"]`));
  let r: { top: number; left: number; right: number; bottom: number } | null = null;
  for (const el of els) {
    const b = el.getBoundingClientRect();
    if (!b.width || !b.height) continue;
    r = r
      ? { top: Math.min(r.top, b.top), left: Math.min(r.left, b.left), right: Math.max(r.right, b.right), bottom: Math.max(r.bottom, b.bottom) }
      : { top: b.top, left: b.left, right: b.right, bottom: b.bottom };
  }
  return r && { top: r.top, left: r.left, width: r.right - r.left, height: r.bottom - r.top };
}

function sameRect(a: Rect | null, b: Rect | null) {
  return a === b || (!!a && !!b && a.top === b.top && a.left === b.left && a.width === b.width && a.height === b.height);
}

/** Where the callout goes: beside the hole if there's room, else below, else above. */
function place(hole: Rect | null, card: { w: number; h: number }) {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const clampX = (x: number) => Math.max(GAP, Math.min(x, vw - card.w - GAP));
  const clampY = (y: number) => Math.max(GAP, Math.min(y, vh - card.h - GAP));
  if (!hole) return { left: (vw - card.w) / 2, top: Math.max(GAP, (vh - card.h) / 2) };
  const right = hole.left + hole.width + PAD + GAP;
  if (right + card.w + GAP <= vw && hole.width < vw / 3) return { left: right, top: clampY(hole.top - PAD) };
  const below = hole.top + hole.height + PAD + GAP;
  if (below + card.h + GAP <= vh) return { left: clampX(hole.left - PAD), top: below };
  const above = hole.top - PAD - GAP - card.h;
  if (above >= GAP) return { left: clampX(hole.left - PAD), top: above };
  return { left: clampX(hole.left - card.w - PAD - GAP), top: clampY(hole.top) };
}

/** `code` in tour text becomes <code>. */
export function TourText({ text }: { text: string }) {
  return (
    <>
      {text.split(/(`[^`]+`)/).map((part, i) =>
        part.startsWith("`") && part.endsWith("`") ? <code key={i}>{part.slice(1, -1)}</code> : <Fragment key={i}>{part}</Fragment>,
      )}
    </>
  );
}

export function Spotlight(props: {
  steps: TourStep[];
  startAt?: number;
  /** Get the app to where a step's anchor lives (open a repo tab, a lane…). */
  prepare: (step: TourStep) => Promise<void>;
  onFinish: () => void;
  onSkip: () => void;
  finishLabel?: string;
  skipLabel?: string;
  /** Shown when an anchored step can't find its part of the UI. */
  missingNote?: (step: TourStep) => string;
}) {
  const { steps, prepare, onFinish, onSkip } = props;
  const [index, setIndex] = useState(() => Math.min(props.startAt ?? 0, Math.max(0, props.steps.length - 1)));
  const [hole, setHole] = useState<Rect | null>(null);
  const [missing, setMissing] = useState(false);
  const [cardSize, setCardSize] = useState({ w: CARD_W, h: 200 });
  const cardRef = useRef<HTMLDivElement>(null);
  const step = steps[index];

  // Prepare the step, wait for its anchor to appear, then keep tracking it.
  useEffect(() => {
    let alive = true;
    let timer: number | undefined;
    setHole(null);
    setMissing(false);
    showSidebar();
    const anchor = step?.anchor;
    void (async () => {
      if (step) await prepare(step).catch(() => undefined);
      if (!alive || !anchor) return;
      const started = Date.now();
      let scrolled = false;
      const tick = () => {
        if (!alive) return;
        const r = measure(anchor);
        if (r && !scrolled) {
          scrolled = true;
          document.querySelector(`[data-tour="${anchor}"]`)?.scrollIntoView({ block: "nearest", inline: "nearest" });
        }
        setHole((old) => (sameRect(old, r) ? old : r));
        setMissing(!r && Date.now() - started > 1500);
        timer = window.setTimeout(tick, r ? 300 : 100);
      };
      tick();
    })();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [index]); // eslint-disable-line react-hooks/exhaustive-deps

  useLayoutEffect(() => {
    const el = cardRef.current;
    if (!el) return;
    const size = { w: el.offsetWidth, h: el.offsetHeight };
    setCardSize((old) => (old.w === size.w && old.h === size.h ? old : size));
  });

  const [, setTick] = useState(0);
  useEffect(() => {
    const onResize = () => setTick((n) => n + 1);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  useEffect(() => {
    cardRef.current?.focus();
  }, [index]);

  const next = useCallback(() => (index + 1 < steps.length ? setIndex(index + 1) : onFinish()), [index, steps.length, onFinish]);
  const back = useCallback(() => setIndex((i) => Math.max(0, i - 1)), []);

  // Later groups (versions) exist: offer skipping the rest of this one.
  const nextGroup = step?.group ? steps.findIndex((s, i) => i > index && s.group !== step.group) : -1;
  const groupSteps = step?.group ? steps.filter((s) => s.group === step.group) : [];
  const groupPos = step?.group ? groupSteps.indexOf(step) + 1 : 0;
  const hasGroups = new Set(steps.map((s) => s.group ?? "")).size > 1;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (document.querySelector(".modal-backdrop")) return; // a confirm dialog is on top
      if (e.key === "Enter" && (e.target as HTMLElement | null)?.tagName === "BUTTON") return; // the button handles it
      if (e.key === "Escape") { e.preventDefault(); onSkip(); }
      else if (e.key === "ArrowRight" || e.key === "Enter") { e.preventDefault(); next(); }
      else if (e.key === "ArrowLeft") { e.preventDefault(); back(); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [next, back, onSkip]);

  if (!step) return null;
  const pos = place(hole, cardSize);
  const last = index === steps.length - 1;

  let note: ReactNode = null;
  if (missing && props.missingNote) note = <div className="faint small-text tour-missing">{props.missingNote(step)}</div>;

  return (
    <div className={`tour-layer ${hole ? "" : "dim"}`} onClick={(e) => e.stopPropagation()}>
      {/* The overlay covers the title bar; keep the top strip draggable. */}
      <div className="tour-drag" data-tauri-drag-region />
      {hole && <div className="tour-hole" style={ringBox(hole)} />}
      <div
        ref={cardRef}
        className="tour-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="tour-title"
        aria-describedby="tour-text"
        tabIndex={-1}
        style={{ top: pos.top, left: pos.left, width: CARD_W }}
      >
        {step.group && (
          <div className="small-text faint ellipsis" style={{ marginBottom: 4 }}>
            <span className="acc-text" style={{ fontWeight: 600 }}>{step.group}</span>
            {step.groupNote ? ` · ${step.groupNote}` : ""}
          </div>
        )}
        <div className="tour-head">
          <h3 id="tour-title" className="tour-title">{step.title}</h3>
          <span className="small-text faint tour-count" aria-live="polite">
            {hasGroups ? `${groupPos} of ${groupSteps.length}` : `${index + 1} of ${steps.length}`}
          </span>
        </div>
        <p id="tour-text" className="tour-text"><TourText text={step.text} /></p>
        {note}
        <div className="row" style={{ marginTop: 14 }}>
          <button className="btn ghost small" onClick={onSkip}>{props.skipLabel ?? "Skip tour"}</button>
          {nextGroup > 0 && (
            <button className="btn ghost small" onClick={() => setIndex(nextGroup)} title="Skip the rest of this version">
              Skip {step.group?.replace(/^What's new in /, "")}
            </button>
          )}
          <span className="grow" />
          <button className="btn small" disabled={index === 0} onClick={back}>Back</button>
          <button className="btn primary small" onClick={next}>{last ? (props.finishLabel ?? "Done") : "Next"}</button>
        </div>
      </div>
    </div>
  );
}
