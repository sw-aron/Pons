// Which tour is showing, and when. On launch: a fresh install gets the
// first-run tour (then "Connect your agents"); an update gets every
// what's-new entry it missed, newest first, stacked into one tour grouped by
// version. Finishing or skipping either marks the current version seen.
// Help (in the sidebar) replays any of them via `openTour`.

import { useEffect, useRef, useState } from "react";
import { api, type RepoEntry } from "../api";
import type { Route } from "../App";
import { ConnectAgents } from "./ConnectAgents";
import { FIRST_RUN_STEPS } from "./firstRun";
import { Spotlight, TourText } from "./Spotlight";
import type { TourStep } from "./types";
import { formatDate, missedEntries, WHATS_NEW, whatsNewSteps, type WhatsNewEntry } from "../whatsnew";

type Active =
  | { kind: "first-run"; startAt?: number }
  | { kind: "connect"; inTour: boolean }
  | { kind: "whats-new"; entries: WhatsNewEntry[]; markSeen: boolean }
  | { kind: "whats-new-list" };

export type TourRequest = "first-run" | "whats-new" | "connect";

let open: ((req: TourRequest) => void) | null = null;
/** Start a tour from anywhere (the Help menu). */
export function openTour(req: TourRequest) {
  open?.(req);
}

export function TourHost(props: { repos: RepoEntry[] | null; reposFailed: boolean; route: Route | null; go: (r: Route) => void }) {
  const { repos, route, go } = props;
  const [active, setActive] = useState<Active | null>(null);
  const version = useRef<string | null>(null);
  const routeRef = useRef(route);
  routeRef.current = route;
  const reposRef = useRef(repos);
  reposRef.current = repos;
  // Where the person was before a spotlight tour moved them around.
  const before = useRef<Route | null>(null);
  const launched = useRef(false);

  useEffect(() => {
    open = (req) => {
      if (req === "first-run") start({ kind: "first-run" });
      else if (req === "whats-new") setActive({ kind: "whats-new-list" });
      else setActive({ kind: "connect", inTour: false });
    };
    return () => {
      open = null;
    };
  });

  // Decide once, after the repo list has loaded so anchors exist.
  useEffect(() => {
    if (launched.current || (!repos && !props.reposFailed)) return;
    launched.current = true;
    void api.tourState().then(({ version: v, state }) => {
      version.current = v;
      if (!state || !state.firstRunDone) {
        start({ kind: "first-run" });
        return;
      }
      const missed = state.lastSeenVersion ? missedEntries(state.lastSeenVersion, v) : [];
      if (missed.length) start({ kind: "whats-new", entries: missed, markSeen: true });
      else if (state.lastSeenVersion !== v) void api.tourStateSet({ firstRunDone: true, lastSeenVersion: v });
    }).catch(() => undefined);
  }, [repos, props.reposFailed]); // eslint-disable-line react-hooks/exhaustive-deps

  function start(a: Active) {
    if (a.kind === "first-run" || a.kind === "whats-new") before.current = before.current ?? routeRef.current;
    setActive(a);
  }

  const markSeen = async () => {
    try {
      const v = version.current ?? (await api.tourState()).version;
      version.current = v;
      await api.tourStateSet({ firstRunDone: true, lastSeenVersion: v });
    } catch {
      /* not remembered: the tour shows again next launch */
    }
  };

  const restoreRoute = () => {
    if (before.current) go(before.current);
    before.current = null;
  };

  const end = (seen: boolean) => {
    restoreRoute();
    setActive(null);
    if (seen) void markSeen();
  };

  const prepare = async (step: TourStep) => {
    const place = step.place;
    if (!place) return;
    if (place.kind === "assets") {
      go({ kind: "assets" });
      return;
    }
    const cur = routeRef.current;
    const list = reposRef.current ?? [];
    const repo = cur && "repo" in cur && list.some((r) => r.path === cur.repo) ? cur.repo : list[0]?.path;
    if (!repo) return;
    if (place.kind === "repo") {
      const tab = place.tab ?? (cur?.kind === "repo" && cur.repo === repo ? cur.tab : "code");
      go({ kind: "repo", repo, tab });
      return;
    }
    if (cur?.kind === "lane" && cur.repo === repo) return;
    const lanes = await api.lanes(repo).catch(() => []);
    const lane = lanes.find((l) => l.status === "open");
    if (lane) go({ kind: "lane", repo, lane: lane.name });
  };

  const missingNote = (step: TourStep) =>
    step.place?.kind === "lane"
      ? "Open a lane to see this part of the app."
      : step.place?.kind === "repo"
        ? "Add a project to see this part of the app."
        : "This part of the app isn't on screen right now.";

  if (!active) return null;

  if (active.kind === "first-run") {
    return (
      <Spotlight
        key="first-run"
        steps={FIRST_RUN_STEPS}
        startAt={active.startAt}
        prepare={prepare}
        missingNote={missingNote}
        finishLabel="Next: connect agents"
        onFinish={() => { restoreRoute(); setActive({ kind: "connect", inTour: true }); }}
        onSkip={() => end(true)}
      />
    );
  }

  if (active.kind === "connect") {
    return (
      <ConnectAgents
        inTour={active.inTour}
        onBack={active.inTour ? () => start({ kind: "first-run", startAt: FIRST_RUN_STEPS.length - 1 }) : undefined}
        onClose={() => end(active.inTour)}
      />
    );
  }

  if (active.kind === "whats-new") {
    return (
      <Spotlight
        key={`whats-new-${active.entries.map((e) => e.version).join(",")}`}
        steps={whatsNewSteps(active.entries)}
        prepare={prepare}
        missingNote={missingNote}
        skipLabel={active.entries.length > 1 ? "Skip all" : "Skip"}
        onFinish={() => end(active.markSeen)}
        onSkip={() => end(active.markSeen)}
      />
    );
  }

  return (
    <WhatsNewList
      onClose={() => setActive(null)}
      onTour={(entries) => start({ kind: "whats-new", entries, markSeen: false })}
    />
  );
}

function WhatsNewList({ onClose, onTour }: { onClose: () => void; onTour: (entries: WhatsNewEntry[]) => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="tour-layer dim" onClick={onClose}>
      <div className="tour-panel" role="dialog" aria-modal="true" aria-labelledby="whatsnew-title" onClick={(e) => e.stopPropagation()}>
        <div className="row" style={{ marginBottom: 12 }}>
          <h3 id="whatsnew-title" className="tour-title grow">What's new</h3>
          <button className="btn small" onClick={() => onTour(WHATS_NEW)}>Tour everything</button>
        </div>
        <div className="tour-panel-body">
          {WHATS_NEW.map((entry) => (
            <div key={entry.version} className="card" style={{ marginBottom: 12 }}>
              <div className="card-head">
                <span className="grow">{entry.version} <span className="faint" style={{ fontWeight: 400 }}>· {formatDate(entry.date)}</span></span>
                <button className="btn ghost small" onClick={() => onTour([entry])}>Take the tour</button>
              </div>
              <div className="card-body">
                {entry.items.map((item) => (
                  <div key={item.title} className="whatsnew-item">
                    <div style={{ fontWeight: 500 }}>{item.title}</div>
                    <div className="muted small-text"><TourText text={item.text} /></div>
                  </div>
                ))}
              </div>
            </div>
          ))}
        </div>
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 12 }}>
          <button className="btn primary small" autoFocus onClick={onClose}>Close</button>
        </div>
      </div>
    </div>
  );
}
