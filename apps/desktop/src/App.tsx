import { useEffect, useState } from "react";
import { api, inTauri, isAgent, type AgentRun, type LaneView as Lane, type RepoEntry } from "./api";
import { ConfirmHost, Logo, overlayTitleBar, repoLabels, usePoll } from "./ui";
import { LaneView } from "./views/LaneView";
import { NewLane } from "./views/NewLane";
import { RepoView, type RepoTab } from "./views/RepoView";
import { AssetsView } from "./views/AssetsView";
import { AddRepo } from "./views/AddRepo";
import { TourHost } from "./tour/Tours";
import { HelpMenu } from "./tour/HelpMenu";
import { SettingsView } from "./views/SettingsView";
import { UpdateToast } from "./updates";
import { useNotificationClicks } from "./notifications";

export type Route =
  | { kind: "lane"; repo: string; lane: string }
  | { kind: "new"; repo: string; issue?: string }
  | { kind: "repo"; repo: string; tab: RepoTab }
  | { kind: "assets" }
  | { kind: "settings" }
  | { kind: "add" };

function loadRoute(): Route | null {
  try {
    const saved = localStorage.getItem("pons.route");
    return saved ? (JSON.parse(saved) as Route) : null;
  } catch {
    return null;
  }
}

export function App() {
  const repos = usePoll(() => api.repos(), [], 15000);
  const agents = usePoll(() => api.agents(null), [], 4000);
  const daemon = usePoll(() => api.daemon(), [], 10000);
  const [route, setRoute] = useState<Route | null>(loadRoute);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});

  useEffect(() => {
    try {
      if (route) localStorage.setItem("pons.route", JSON.stringify(route));
    } catch {
      /* storage can be unavailable; the route just isn't remembered */
    }
  }, [route]);

  // Start somewhere useful once repos load.
  useEffect(() => {
    if (!repos.data) return;
    const known = (path: string) => repos.data!.some((r) => r.path === path);
    if (!route || ("repo" in route && !known(route.repo))) {
      setRoute(repos.data.length ? { kind: "repo", repo: repos.data[0].path, tab: "code" } : { kind: "add" });
    }
  }, [repos.data]); // eslint-disable-line react-hooks/exhaustive-deps

  const go = (r: Route) => setRoute(r);
  useNotificationClicks(go);
  const labels = repoLabels(repos.data ?? []);
  const runningLanes = new Set(
    (agents.data ?? []).filter((a) => a.running).map((a) => `${a.repo}\n${a.lane}`),
  );

  return (
    <div className={`app ${overlayTitleBar ? "overlay-titlebar" : ""}`}>
      <ConfirmHost />
      <TourHost repos={repos.data} reposFailed={!!repos.error} route={route} go={go} />
      <UpdateToast />
      <aside className="sidebar">
        <div className="side-top" data-tauri-drag-region>
          {overlayTitleBar && !inTauri && <span className="faux-lights" aria-hidden><i /><i /><i /></span>}
          <Logo />
          <span data-tauri-drag-region>Pons</span>
          {!inTauri && <span className="chip" title="Running in a browser with a sample repo">preview</span>}
        </div>
        <div className="side-scroll" data-tour="projects">
          <div className="side-label">
            <span>Projects</span>
            <button className="icon-btn" title="Add a repo" onClick={() => go({ kind: "add" })}>＋</button>
          </div>
          {(repos.data ?? []).map((repo, i) => (
            <RepoGroup
              first={i === 0}
              key={repo.path}
              repo={repo}
              label={labels.get(repo.path) ?? repo.name}
              route={route}
              go={go}
              collapsed={!!collapsed[repo.path]}
              toggle={() => setCollapsed({ ...collapsed, [repo.path]: !collapsed[repo.path] })}
              running={runningLanes}
            />
          ))}
          {repos.error && <div className="side-sub faint">{repos.error}</div>}
        </div>
        <div className="side-bottom">
          <button
            data-tour="assets"
            className={`side-item ${route?.kind === "assets" ? "active" : ""}`}
            onClick={() => go({ kind: "assets" })}
          >
            <span className="faint">◇</span>
            <span className="grow">Shared assets</span>
          </button>
          <HelpMenu />
          <button
            className={`side-item ${route?.kind === "settings" ? "active" : ""}`}
            onClick={() => go({ kind: "settings" })}
          >
            <span className="faint">⚙</span>
            <span className="grow">Settings</span>
          </button>
          <div
            className="side-item"
            title={daemon.data?.running ? `ponsd ${daemon.data.info?.version ?? ""} at ${daemon.data.socket}` : "Without ponsd, Pons runs each request in-process. Start it with `pons daemon install`."}
          >
            <span className={`dot ${daemon.data?.running ? "acc" : ""}`} />
            <span className="grow faint small-text">
              {daemon.data?.running ? "Daemon running" : "Daemon off (running in-process)"}
            </span>
          </div>
        </div>
      </aside>
      <main className="main">
        {route?.kind === "lane" && (
          <LaneView key={`${route.repo}/${route.lane}`} repo={route.repo} lane={route.lane} go={go}
            agent={(agents.data ?? []).find((a) => a.repo === route.repo && a.lane === route.lane) ?? null}
            onAgentsChanged={agents.reload} />
        )}
        {route?.kind === "new" && (
          <NewLane key={`${route.repo}/${route.issue ?? ""}`} repo={route.repo} issue={route.issue} go={go} onAgentsChanged={agents.reload} />
        )}
        {route?.kind === "repo" && (
          <RepoView key={route.repo} repo={route.repo} tab={route.tab} go={go}
            name={labels.get(route.repo) ?? route.repo}
            agents={(agents.data ?? []).filter((a) => a.repo === route.repo)}
            onRemoved={() => { void repos.reload(); setRoute(null); }} />
        )}
        {route?.kind === "assets" && <AssetsView />}
        {route?.kind === "settings" && <SettingsView />}
        {route?.kind === "add" && (
          <AddRepo onAdded={async (repo) => { await repos.reload(); go({ kind: "repo", repo, tab: "code" }); }} />
        )}
      </main>
    </div>
  );
}

function RepoGroup(props: {
  repo: RepoEntry;
  label: string;
  route: Route | null;
  go: (r: Route) => void;
  collapsed: boolean;
  toggle: () => void;
  running: Set<string>;
  first?: boolean;
}) {
  const { repo, label, route, go, collapsed, toggle, running, first } = props;
  const lanes = usePoll(() => api.lanes(repo.path), [repo.path], 4000);
  const chat = usePoll(() => api.chatStatus(repo.path), [repo.path], 5000);
  const chatHere = route?.kind === "repo" && route.repo === repo.path && route.tab === "chat";
  const here = route && "repo" in route && route.repo === repo.path;
  const open = (lanes.data ?? []).filter((l: Lane) => l.status !== "abandoned");
  return (
    <div style={{ marginBottom: 6 }}>
      <button
        className={`side-item repo-row ${here && route?.kind === "repo" && !chatHere ? "active" : ""}`}
        onClick={() => go({ kind: "repo", repo: repo.path, tab: route?.kind === "repo" ? route.tab : "code" })}
        title={repo.path}
      >
        <span className="faint" onClick={(e) => { e.stopPropagation(); toggle(); }} style={{ width: 10 }}>
          {collapsed ? "▸" : "▾"}
        </span>
        <span className="grow">
          {label === repo.name ? label : <>{repo.name}<span className="faint" style={{ fontWeight: 400 }}>{label.slice(repo.name.length)}</span></>}
        </span>
        <span
          className="icon-btn"
          title="New lane"
          onClick={(e) => { e.stopPropagation(); go({ kind: "new", repo: repo.path }); }}
        >
          ＋
        </span>
      </button>
      {!collapsed && (
        <button
          className={`side-item lane-row ${chatHere ? "active" : ""}`}
          data-tour={first ? "chat" : undefined}
          onClick={() => go({ kind: "repo", repo: repo.path, tab: "chat" })}
          title="The repo's main chat"
        >
          {chat.data?.running ? <span className="dot pulse" /> : <span className="faint chat-glyph">›</span>}
          <span className="grow">Chat</span>
          <span className="meta">{chat.data?.queued ? `${chat.data.queued} queued` : ""}</span>
        </button>
      )}
      {!collapsed && (
        <div data-tour={first ? "lanes" : undefined}>
          {lanes.error && <div className="side-sub faint ellipsis" title={lanes.error}>Can't open: {lanes.error}</div>}
          {open.map((lane) => {
            const active = route?.kind === "lane" && route.repo === repo.path && route.lane === lane.name;
            const busy = running.has(`${repo.path}\n${lane.name}`);
            return (
              <button
                key={lane.name}
                className={`side-item lane-row ${active ? "active" : ""}`}
                onClick={() => go({ kind: "lane", repo: repo.path, lane: lane.name })}
                title={lane.intent || lane.name}
              >
                {busy ? <span className="dot pulse" /> : <span className={`dot ${isAgent(lane.provenance.actor) ? "acc" : ""}`} style={{ opacity: busy ? 1 : 0.5 }} />}
                <span className="grow">{lane.intent || lane.name}</span>
                <span className="meta">
                  {lane.has_conflict ? "conflict" : lane.files.length ? `${lane.files.length}` : ""}
                </span>
              </button>
            );
          })}
          {lanes.data && open.length === 0 && (
            <button className="side-item lane-row faint" onClick={() => go({ kind: "new", repo: repo.path })}>
              <span className="grow">No lanes yet. Start one</span>
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export type Go = (r: Route) => void;
export type { AgentRun };
