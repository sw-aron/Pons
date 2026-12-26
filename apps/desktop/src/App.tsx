import { useEffect, useId, useState } from "react";
import { ChatIcon, FoldIcon, PlusIcon } from "./icons";
import { api, GENERAL_CHAT, inTauri, watchedName, type AgentQueue, type AgentRun, type LaneView as Lane, type RepoEntry } from "./api";
import { isRemote, machineRepo, parseRepo, repoFolder, repoPath } from "./machineRoute";
import { listsProjects, repoMachine, useMachineAgents, useMachines, useRepoEvents, useRepoMachine, type RepoMachine } from "./machines";
import { ConfirmHost, Logo, overlayTitleBar, remoteChanged, repoLabels, usePoll } from "./ui";
import { LaneView } from "./views/LaneView";
import { NewLane } from "./views/NewLane";
import { ConversationRows, ConversationView, NewChat } from "./views/Conversations";
import { GeneralChat } from "./views/ChatTab";
import { openCount, type ChatDecisionsState } from "./decisionRules";
import { useGeneral } from "./generalHome";
import { generals } from "./generalHomeRules";
import { rememberGeneralChat, useGeneralSetup, useSetupChecks } from "./generalSetup";
import { DecisionsPage, DecisionsRow, NO_CHAT, useDecisions, useReportDecisions } from "./views/Decisions";
import { WaitingMark } from "./views/WaitingList";
import { normalizeTab, RepoView, type RepoTab } from "./views/RepoView";
import type { ActivitySection } from "./views/ActivityTab";
import { AssetsView, type AssetsSection } from "./views/AssetsView";
import { StorageView } from "./views/StorageView";
import { AddRepo } from "./views/AddRepo";
import { TourHost } from "./tour/Tours";
import { HelpMenu } from "./tour/HelpMenu";
import { SettingsView } from "./views/SettingsView";
import type { SettingsSectionId } from "./views/settingsSections";
import { SettingsMenu } from "./settingsMenu";
import { UpdateToast } from "./updates";
import { DaemonBanner } from "./cliTools";
import { DiskGuardBanner } from "./diskGuard";
import { useNotificationClicks } from "./notifications";
import { ContextMenuHost, openContextMenu } from "./contextMenu";
import { accountMenu, collapse, confirmForgetRepo, confirmRemoveLane, inactiveKey, repoMenu, useCollapsed } from "./menus";
import { LaneRow, TaskRows, taskLanes } from "./sidebarTasks";
import { inactiveRows } from "./sidebarInactive";
import { exitLabel, openDeployEditor, queueExit } from "./views/QueueExit";
import { cleanLaneFromMenu, openCleanupEditor } from "./views/BuildCleanup";
import { matchesSearch, SidebarTopRow } from "./sidebarAdd";
import { ResizeHandle, SIDEBAR, SidebarToggle, useSidebar } from "./sidePanel";
import { shortMachineName } from "./sidePanelRules";
import { sortByOrder, useRepoDrag, useRepoOrder, type DropTarget } from "./repoOrder";

export type Route =
  | { kind: "thread"; id: string }
  | { kind: "lane"; repo: string; lane: string }
  | { kind: "new"; repo: string; issue?: string }
  | { kind: "repo"; repo: string; tab: RepoTab; section?: ActivitySection; /** Activity › Landed: the commit to scroll to. */ focus?: string }
  | { kind: "assets"; section?: AssetsSection; at?: number }
  /** What lanes take on disk (lane storage, stage 3). */
  | { kind: "storage" }
  | { kind: "settings"; section?: SettingsSectionId; /** Changes on each pick, so the same section scrolls again. */ at?: number }
  | { kind: "add" }
  /** The general chat (L112): not tied to a repo. `chat`: a certain computer's, when it isn't the one (L117). */
  | { kind: "general"; chat?: string }
  /** Every chat's open decisions (L116). */
  | { kind: "decisions" };

function loadRoute(): Route | null {
  try {
    const saved = localStorage.getItem("pons.route");
    const route = saved ? (JSON.parse(saved) as Route) : null;
    if (route && "repo" in route) parseRepo(route.repo);
    // A saved local General shortcut must not create a workspace on startup.
    // Existing transcripts remain selectable in the conversation catalog.
    if (route?.kind === "general") {
      if (!route.chat || route.chat === GENERAL_CHAT) return null;
      parseRepo(route.chat);
    }
    // A tab remembered from before #91 maps onto the new tabs.
    return route?.kind === "repo" ? { ...route, ...normalizeTab(route.tab) } : route;
  } catch {
    return null;
  }
}

export function App() {
  const catalog = usePoll(() => api.threads(), [], 5000);
  const repos = usePoll(() => api.repos(), [], 15000);
  const agents = usePoll(() => api.agents(null), [], 4000);
  // The owner's other computers (L117) and their projects, whose `path` says which one they're on.
  const machines = useMachines();
  const others = (machines ?? []).filter(listsProjects);
  const elsewhere = others.map((m) => m.repos.map((r) => ({ ...r, path: machineRepo(m.id, r.path) })));
  const machineAgents = useMachineAgents(others);
  const agentsOf = (repo: string): AgentRun[] | null => {
    const { machine } = parseRepo(repo);
    const runs = machine ? machineAgents.byMachine[machine] : agents.data;
    return runs ? runs.filter((a) => a.repo === repo) : null;
  };
  const reloadAgents = () => { void agents.reload(); machineAgents.reload(); };
  const daemon = usePoll(() => api.daemon(), [], 10000);
  const [route, setRoute] = useState<Route | null>(loadRoute);
  const collapsed = useCollapsed();
  const sidebar = useSidebar();
  const [query, setQuery] = useState("");

  useEffect(() => {
    try {
      if (route) localStorage.setItem("pons.route", JSON.stringify(route));
    } catch {
      /* storage can be unavailable; the route just isn't remembered */
    }
  }, [route]);

  const threads = catalog.data ?? [];
  const selected = route?.kind === "thread" ? threads.find((t) => t.thread_id === route.id) : null;
  useEffect(() => {
    if (route?.kind === "thread" && !selected) void catalog.reload();
  }, [route, selected, catalog.reload]);
  // Start somewhere useful once repos load.
  useEffect(() => {
    if (!repos.data || catalog.loading) return;
    if (!route && catalog.data) {
      const recent = threads.find((t) => !t.archived && !t.legacy_route);
      if (recent) setRoute({ kind: "thread", id: recent.thread_id });
      return;
    }
    const known = (repo: string) => {
      const { machine, path } = parseRepo(repo);
      if (!machine) return repos.data!.some((r) => r.path === path);
      const m = others.find((x) => x.id === machine);
      // Only a machine that's here to ask can say the project is gone.
      return !!m && (m.state !== "connected" || m.repos.some((r) => r.path === path));
    };
    // Not decided until the other computers are listed, if it's about them.
    if (!machines && (route ? "repo" in route && isRemote(route.repo) : !repos.data.length)) return;
    if (!route || ("repo" in route && !known(route.repo))) {
      const first = [...repos.data, ...elsewhere.flat()][0];
      setRoute(first ? { kind: "repo", repo: first.path, tab: "chat" } : { kind: "add" });
    }
  }, [repos.data, machines, catalog.loading]); // eslint-disable-line react-hooks/exhaustive-deps

  const go = (r: Route) => setRoute(r);
  useNotificationClicks(go);
  // Names are told apart per computer; its label does the rest.
  const labels = new Map([repos.data ?? [], ...elsewhere].flatMap((list) => [...repoLabels(list)]));
  const order = useRepoOrder();
  const sorted = sortByOrder([...(repos.data ?? []), ...elsewhere.flat()], (r) => r.path, order);
  const hereName = machines?.find((m) => m.this)?.name ?? "This computer";
  /** The computer a row is labeled with: another one, or this one when the same project is on both. */
  const machineLabel = (repo: RepoEntry): string | null => {
    const on = repoMachine(machines, repo.path);
    if (on) return on.name;
    const twin = elsewhere.flat().some((r) => (r.remote_url && repo.remote_url ? r.remote_url === repo.remote_url : r.name === repo.name));
    return twin ? hereName : null;
  };
  /** A project's name where rows aren't labeled. */
  const fullName = (repo: RepoEntry) => [labels.get(repo.path) ?? repo.name, machineLabel(repo)].filter(Boolean).join(" · ");
  const repoPaths = sorted.map((r) => r.path);
  const drag = useRepoDrag(repoPaths);
  const decisions = useDecisions();
  const undecided = openCount(decisions.byChat);
  const general = useGeneral();
  // Each has decisions of its own, so each is read, whichever the row opens.
  const generalChats = generals(machines, general);
  const generalRepo = general?.repo ?? GENERAL_CHAT;
  // Remote histories and older hosts without a catalog still need inbox polling.
  const pollLocalHistory = !!catalog.error || route?.kind === "general"
    || threads.some((t) => t.legacy_route === GENERAL_CHAT);

  return (
    <div className={`app ${overlayTitleBar ? "overlay-titlebar" : ""} ${sidebar.hidden ? "sidebar-hidden" : ""}`}>
      <ConfirmHost />
      <ContextMenuHost />
      <TourHost repos={repos.data} reposFailed={!!repos.error} route={route} go={go} />
      <UpdateToast />
      <DaemonBanner />
      <DiskGuardBanner />
      {sidebar.hidden && <SidebarToggle {...sidebar} />}
      <aside className="sidebar" hidden={sidebar.hidden} style={{ width: `min(${sidebar.width}px, calc(100vw - 480px))` }}>
        <div className="side-top" data-tauri-drag-region>
          {overlayTitleBar && !inTauri && <span className="faux-lights" aria-hidden><i /><i /><i /></span>}
          <Logo />
          <span data-tauri-drag-region>Pons</span>
          {!inTauri && <span className="chip" title="Running in a browser with a sample repo">preview</span>}
          <span className="grow" data-tauri-drag-region />
          <SidebarToggle {...sidebar} />
        </div>
        <NewChat route={route} created={(thread) => {
          setQuery("");
          go({ kind: "thread", id: thread.thread_id });
          void catalog.reload();
        }} />
        {catalog.error && <div className="side-sub small-text muted" title={catalog.error}>
          Conversations unavailable. Check that the Pons service is up to date.
        </div>}
        <SidebarTopRow
          query={query}
          setQuery={setQuery}
          repos={repoPaths}
          collapsed={collapsed}
          onAdded={async (repo) => { await repos.reload(); go({ kind: "repo", repo, tab: "chat" }); }}
          openAddPage={() => go({ kind: "add" })}
        />
        <div className="side-scroll" data-tour="projects">
          {[...new Set([generalRepo, ...generalChats.map((g) => g.repo)])]
            .filter((repo) => repo !== GENERAL_CHAT || pollLocalHistory)
            .map((repo) => (
            <GeneralRow key={repo} repo={repo} one={repo === generalRepo} known={!!general} active={route?.kind === "general"}
              chat={route?.kind === "general" ? route.chat : undefined} go={go} hidden={!!query.trim() || !catalog.error || !!catalog.data} reportDecisions={decisions.report} />
          ))}
          <DecisionsRow open={undecided} active={route?.kind === "decisions"} go={go} />
          <div className="side-results">
          <ConversationRows threads={threads} route={route} query={query} go={go} />
          {catalog.data && generalChats.filter((g) => isRemote(g.repo) && matchesSearch(g.name, query)).map((g) => (
            <button key={g.repo} className="side-item" onClick={() => go({ kind: "general", chat: g.repo })}>
              <span className="grow">Earlier conversations · {repoMachine(machines, g.repo)?.name}</span>
            </button>
          ))}
          {sorted.map((repo, i) => (
            <RepoGroup
              dragging={drag.dragging === repo.path}
              drop={drag.target?.path === repo.path ? drag.target : null}
              onDragStart={drag.start(repo.path)}
              first={i === 0}
              key={repo.path}
              repo={repo}
              label={labels.get(repo.path) ?? repo.name}
              route={route}
              go={go}
              collapsed={collapsed}
              repos={repoPaths}
              machine={repoMachine(machines, repo.path)}
              machineLabel={machineLabel(repo)}
              agents={(agentsOf(repo.path) ?? []).sort((a, b) => b.started_at - a.started_at)}
              agentsKnown={agentsOf(repo.path) !== null && (isRemote(repo.path) || !agents.error)}
              query={query.trim()}
              onRemoved={() => void repos.reload()}
              onChanged={() => void repos.reload()}
              reportDecisions={decisions.report}
            />
          ))}
          </div>
          {query.trim() && <div className="side-no-match faint small-text">No chats, projects, tasks or lanes match “{query.trim()}”.</div>}
          {repos.error && <div className="side-sub faint">{repos.error}</div>}
        </div>
        <div className="side-bottom">
          <button
            data-tour="assets"
            className={`side-item ${route?.kind === "assets" ? "active" : ""}`}
            onClick={() => go({ kind: "assets" })}
          >
            <span className="faint side-icon">◇</span>
            <span className="grow">Shared assets</span>
          </button>
          <button
            className={`side-item ${route?.kind === "storage" ? "active" : ""}`}
            title="What lanes take on disk, and cleaning up finished ones"
            onClick={() => go({ kind: "storage" })}
          >
            <span className="faint side-icon">▤</span>
            <span className="grow">Storage</span>
          </button>
          <HelpMenu />
          <SettingsMenu active={route?.kind === "settings"}
            open={(section) => go(section ? { kind: "settings", section, at: Date.now() } : { kind: "settings" })} />
          <div
            className="side-item"
            title={daemon.data?.running ? `ponsd ${daemon.data.info?.version ?? ""} at ${daemon.data.socket}` : "Without ponsd, Pons runs each request in-process. Start it with `pons daemon install`."}
          >
            <span className="side-icon"><span className={`dot ${daemon.data?.running ? "acc" : ""}`} /></span>
            <span className="grow faint small-text">
              {daemon.data?.running ? "Daemon running" : "Daemon off (running in-process)"}
            </span>
          </div>
        </div>
        <ResizeHandle label="Sidebar width" width={sidebar.width} size={SIDEBAR} onResize={sidebar.resize} onHide={() => sidebar.setHidden(true)} />
      </aside>
      <main className="main">
        {!route && catalog.data && <div className="chat-empty"><h3>Start a conversation</h3>
          <p className="muted">Choose New Chat or open an earlier conversation from the sidebar.</p>
        </div>}
        {route?.kind === "thread" && (selected
          ? <ConversationView key={selected.thread_id} thread={selected} go={go} repos={repos.data ?? []} reload={catalog.reload} />
          : <div className="chat-empty muted">{catalog.error ?? "Opening conversation…"}</div>)}
        {route?.kind === "lane" && (
          <LaneView key={`${route.repo}/${route.lane}`} repo={route.repo} lane={route.lane} go={go}
            agent={(agentsOf(route.repo) ?? []).find((a) => a.lane === route.lane) ?? null}
            onAgentsChanged={reloadAgents} />
        )}
        {route?.kind === "new" && (
          <NewLane key={`${route.repo}/${route.issue ?? ""}`} repo={route.repo} issue={route.issue} go={go} onAgentsChanged={reloadAgents} />
        )}
        {route?.kind === "repo" && (
          <RepoView key={route.repo} repo={route.repo} tab={route.tab} section={route.section} focus={route.focus} go={go}
            name={labels.get(route.repo) ?? (isRemote(route.repo) ? repoFolder(route.repo) : route.repo)}
            repos={repoPaths}
            agents={agentsOf(route.repo) ?? []}
            onRemoved={() => { void repos.reload(); setRoute(null); }} />
        )}
        {route?.kind === "general" && <GeneralChat go={go} chat={route.chat} />}
        {route?.kind === "decisions" && (
          <DecisionsPage byChat={decisions.byChat} onDone={decisions.close} go={go}
            chats={[
              ...generalChats,
              ...sorted.map((r) => ({ repo: r.path, name: fullName(r) })),
            ]} />
        )}
        {route?.kind === "assets" && <AssetsView section={route.section} at={route.at} />}
        {route?.kind === "storage" && <StorageView />}
        {route?.kind === "settings" && (
          <SettingsView section={route.section} at={route.at}
            openMachines={() => go({ kind: "assets", section: "machines", at: Date.now() })} />
        )}
        {route?.kind === "add" && (
          <AddRepo onAdded={async (repo) => { await repos.reload(); go({ kind: "repo", repo, tab: "chat" }); }} />
        )}
      </main>
    </div>
  );
}

/** The general chat's row (L112), pinned above the projects: like a project
 * row (running dot, queued count) with what it watches on a second line, but not draggable, with no lanes or + New lane.
 * It may live on another computer (L117), which it then says. The other
 * computers' own Generals have one each too, out of sight, which report their
 * decisions. */
function GeneralRow({ repo, one, known, active, chat: opened, go, hidden, reportDecisions }: {
  repo: string;
  /** The one that General opens. */
  one: boolean;
  /** Whether it's known which that is. */
  known: boolean;
  active: boolean;
  /** The certain computer's that's open (see Route). */
  chat?: string;
  go: (r: Route) => void;
  /** Out of sight during a sidebar search; it still reports its decisions. */
  hidden: boolean;
  reportDecisions: (repo: string, state: ChatDecisionsState | null) => void;
}) {
  const here = known && repo === GENERAL_CHAT;
  const machine = useRepoMachine(repo);
  const away = machine?.away ?? null;
  const chat = usePoll(() => api.chatStatus(repo).then((s) => (repo === GENERAL_CHAT ? rememberGeneralChat(s) : s)), [repo], 5000);
  useRepoEvents(repo, () => void chat.reload(), chat.data?.repo);
  useReportDecisions(repo, away ? NO_CHAT : chat, reportDecisions);
  useSetupChecks(active, one && (here || (known && opened === GENERAL_CHAT)));
  const setup = useGeneralSetup();
  if (hidden || !one) return null;
  const status = known ? chat.data : null;
  const watches = status?.watches ?? [];
  return (
    <div style={{ marginBottom: 6 }} className="repo-group general-group">
      <button
        className={`side-item repo-row ${active ? "active" : ""}`}
        onClick={() => go({ kind: "general" })}
        title={`A chat not tied to a project: general questions, looking across projects, starting work in a named repo.\nIt works in ~/.pons/general${machine ? ` on ${machine.name}` : ""}.`}
      >
        <span className="side-icon faint"><ChatIcon /></span>
        <span className="grow general-label">
          <span>General</span>
          {here && setup.left ? <span className="general-status">Set up</span> : watches.length > 0 && (
            <span className="general-status" title={watches.map((w) => `${w.repos.map(watchedName).join(", ")}: ${w.instructions}`).join("\n")}>
              Watching {[...new Set(watches.flatMap((w) => w.repos.map(watchedName)))].join(", ")}
            </span>
          )}
        </span>
        {machine && <span className="meta machine-label" title={`General is on ${machine.name}`}>{machine.name}</span>}
        {away && <span className="meta">{away}</span>}
        <WaitingMark />
        {!away && status?.queued ? <span className="meta" title="Messages waiting for the general chat">{status.queued} queued</span> : null}
        {!away && status?.running && <span className="dot pulse" title="The general chat is working" />}
      </button>
    </div>
  );
}

function RepoGroup(props: {
  repo: RepoEntry;
  label: string;
  /** The other computer it's on; null for this one. */
  machine: RepoMachine | null;
  /** The computer's name, when the row says it. */
  machineLabel: string | null;
  route: Route | null;
  go: (r: Route) => void;
  collapsed: Record<string, boolean>;
  repos: string[];
  /** This repo's agent runs, newest first per lane. */
  agents: AgentRun[];
  /** Agents have been listed, so a lane missing from `agents` has none. */
  agentsKnown: boolean;
  onRemoved: () => void;
  /** The repo's listing changed (e.g. its git account). */
  onChanged: () => void;
  first?: boolean;
  /** Being dragged to a new place in the list. */
  dragging: boolean;
  /** The dragged project would land just before or after this one. */
  drop: DropTarget | null;
  onDragStart: (e: React.PointerEvent) => void;
  /** Sidebar search: show the repo if its name matches, else only its matching tasks and lanes. */
  query: string;
  reportDecisions: (repo: string, state: ChatDecisionsState | null) => void;
}) {
  const { repo, label, route, go, first, query, machine } = props;
  const toggle = () => collapse.toggle(repo.path);
  const [error, setError] = useState<string | null>(null);
  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e));
  const forget = async () => {
    if (!(await confirmForgetRepo(label))) return;
    try {
      await api.repoRemove(repo.path);
      props.onRemoved();
    } catch (e) {
      fail(e);
    }
  };
  const removeLane = async (lane: string) => {
    if (!(await confirmRemoveLane(lane))) return;
    try {
      await api.laneRemove(repo.path, lane);
      if (route?.kind === "lane" && route.repo === repo.path && route.lane === lane) go({ kind: "repo", repo: repo.path, tab: "chat" });
      await lanes.reload();
    } catch (e) {
      fail(e);
    }
  };
  const pickAccount = async () => {
    const [list, current] = await Promise.all([api.accounts(repo.path), api.repoAccount(repo.path)]);
    return accountMenu({
      list,
      current,
      pick: (account) => {
        api.repoAccountUse(repo.path, account).then(() => {
          props.onChanged();
          remoteChanged(repo.path);
        }, fail);
      },
    });
  };
  const onRepoMenu = (e: React.MouseEvent) => {
    openContextMenu(e, repoMenu({
      repo: repo.path,
      repos: props.repos,
      state: props.collapsed,
      newLane: () => go({ kind: "new", repo: repo.path }),
      forget: () => void forget(),
      gitAccount: pickAccount,
      queueExit: () => void queueExit(repo.path, props.agents.filter((a) => a.running && a.repo === repo.path).length)
        .then((err) => { if (err) setError(err); else void chat.reload(); }),
      deploy: () => {
        go({ kind: "repo", repo: repo.path, tab: "chat" });
        // The project view mounts its editor first.
        setTimeout(() => openDeployEditor(repo.path), 50);
      },
      cleanup: () => {
        go({ kind: "repo", repo: repo.path, tab: "chat" });
        setTimeout(() => openCleanupEditor(repo.path), 50);
      },
    }));
  };
  const inactiveId = useId();
  const tasks = usePoll(() => api.taskTree(repo.path), [repo.path], 4000);
  // The lanes, with what else decides whether one is inactive. Those extras
  // failing must not hide the lanes: null means "not known".
  const lanes = usePoll(async () => {
    const [list, landingQueue] = await Promise.all([
      api.lanes(repo.path),
      api.queue(repo.path).catch(() => null),
    ]);
    // Only for lanes that could be inactive: asking also moves a queue along.
    const finished = taskLanes((tasks.data ?? []).filter((t) => t.status === "done" || t.status === "landed"));
    const agentQueues: Record<string, AgentQueue | null> = {};
    await Promise.all(list
      .filter((l) => l.files.length === 0 && !l.has_conflict && (l.status === "landed" || finished.has(l.name)))
      .map(async (l) => { agentQueues[l.name] = await api.agentQueue(repo.path, l.name).catch(() => null); }));
    return { list, landingQueue, agentQueues };
  }, [repo.path], 4000);
  const chat = usePoll(() => api.chatStatus(repo.path), [repo.path], 5000);
  // The rest, too, reloads by itself.
  useRepoEvents(repo.path, (what) => { if (what === "chat") void chat.reload(); });
  useReportDecisions(repo.path, machine?.away ? NO_CHAT : chat, props.reportDecisions);
  // The project row is the main chat (#81); it stays lit on the project's other tabs.
  const here = route?.kind === "repo" && route.repo === repo.path;
  const inTasks = taskLanes(tasks.data ?? []);
  const allOpen = (lanes.data?.list ?? []).filter((l: Lane) => l.status !== "abandoned" && !inTasks.has(l.name));
  const repoHit = !query || matchesSearch(`${label} ${repo.name} ${props.machineLabel ?? ""}`, query);
  const taskQuery = repoHit ? "" : query;
  const open = repoHit ? allOpen : allOpen.filter((l) => matchesSearch(`${l.intent} ${l.name}`, query));
  const taskHit = repoHit || (tasks.data ?? []).some(function hit(t): boolean {
    return matchesSearch(t.goal, query) || (t.tasks ?? []).some(hit);
  });
  if (!repoHit && !taskHit && open.length === 0) return null;
  const collapsed = !query && !!props.collapsed[repo.path];
  // The project's light: its main chat or any of its agents is working.
  const runningAgents = props.agents.filter((a) => a.running).length;
  // What an offline computer was doing is old news.
  const working = machine?.away ? "" : [
    chat.data?.running && "The main chat is working",
    runningAgents > 0 && `${runningAgents} agent${runningAgents === 1 ? "" : "s"} running`,
  ].filter(Boolean).join(" · ");
  const latestRun = (lane: string) => props.agents.find((a) => a.lane === lane);
  // Inactive rows fold under "Inactive · N". A search looks through all of them.
  const showInactive = !!props.collapsed[inactiveKey(repo.path)];
  const inactive = inactiveRows({
    lanes: lanes.error || tasks.error ? null : lanes.data?.list ?? null,
    tasks: tasks.data ?? [],
    runs: props.agentsKnown ? props.agents : null,
    agentQueues: lanes.data?.agentQueues ?? {},
    landingQueue: lanes.data?.landingQueue ?? null,
    approvals: chat.data && !chat.error ? chat.data.approvals ?? [] : null,
    openLane: route?.kind === "lane" && route.repo === repo.path ? route.lane : null,
  });
  const rows = (wantInactive: boolean) => {
    const pick = (isInactive: boolean) => !!query || isInactive === wantInactive;
    return (
      <>
        <TaskRows repo={repo.path} tasks={(tasks.data ?? []).filter((t) => pick(inactive.tasks.has(t.id)))} route={route} go={go}
          collapsed={props.collapsed} query={taskQuery} runOf={latestRun} />
        {open.filter((l) => pick(inactive.lanes.has(l.name))).map((lane) => (
          <LaneRow key={lane.name} repo={repo.path} lane={lane} run={latestRun(lane.name)} route={route} go={go}
            remove={() => void removeLane(lane.name)}
            clean={() => void cleanLaneFromMenu(repo.path, lane.name).catch(fail)} />
        ))}
      </>
    );
  };
  const inactiveCount = query ? 0 : inactive.tasks.size + open.filter((l) => inactive.lanes.has(l.name)).length;
  const away = machine?.away ?? null;
  const nothing = !away && lanes.data && tasks.data && !query && open.length === 0 && tasks.data.length === 0;
  return (
    <div style={{ marginBottom: 6 }} data-repo-path={repo.path}
      className={`repo-group ${away ? "away" : ""} ${props.dragging ? "dragging" : ""} ${props.drop ? (props.drop.before ? "drop-before" : "drop-after") : ""}`}>
      <button
        className={`side-item repo-row ${here ? "active" : ""}`}
        onPointerDown={props.onDragStart}
        data-tour={first ? "chat" : undefined}
        onClick={() => go({ kind: "repo", repo: repo.path, tab: "chat" })}
        title={`${repoPath(repo.path)}${machine ? ` on ${machine.name}` : ""}\nOpens the project's main chat. Drag to reorder.`}
        onContextMenu={onRepoMenu}
      >
        <span className="fold-btn faint" title={collapsed ? "Expand" : "Collapse"} onClick={(e) => { e.stopPropagation(); toggle(); }}>
          <FoldIcon folded={collapsed} />
        </span>
        <span className="grow repo-name">
          {repo.name}
          <span className="faint" style={{ fontWeight: 400 }}>
            {label.slice(repo.name.length)}
            {/* "remote" here is git's, so not by a computer's name. */}
            {!machine && <>{" · "}<span title={repo.remote ? `${repo.remote}: ${repo.remote_url ?? ""}` : "No git remote: changes stay on this Mac"}>
              {repo.remote ? "remote" : "local"}
            </span></>}
          </span>
        </span>
        {props.machineLabel && (
          <span className="meta machine-label" title={machine ? `This project is on ${machine.name}` : `This project is on ${props.machineLabel}, this computer`}>
            {shortMachineName(props.machineLabel)}
          </span>
        )}
        {away && <span className="meta">{away}</span>}
        {!away && exitLabel(chat.data?.exit) ? (
          <span className="meta" title={chat.data?.exit?.summary ?? "Queued exit (#129): finishes or pauses when running work is done"}>
            {exitLabel(chat.data?.exit)}
          </span>
        ) : null}
        {!away && chat.data?.queued ? <span className="meta" title="Messages waiting for the main chat">{chat.data.queued} queued</span> : null}
        {working && <span className="dot pulse" title={working} />}
        {!away && <span
          className="icon-btn"
          title="New lane"
          data-tour={first ? "new-lane" : undefined}
          onClick={(e) => { e.stopPropagation(); go({ kind: "new", repo: repo.path }); }}
        >
          <PlusIcon />
        </span>}
      </button>
      {error && (
        <div className="side-sub faint ellipsis" title={error} onClick={() => setError(null)}>{error}</div>
      )}
      {!collapsed && (
        <div data-tour={first ? "lanes" : undefined}>
          {!away && lanes.error && <div className="side-sub faint ellipsis" title={lanes.error}>Can't open: {lanes.error}</div>}
          {!away && tasks.error && <div className="side-sub faint ellipsis" title={tasks.error}>Tasks: {tasks.error}</div>}
          {rows(false)}
          {inactiveCount > 0 && (
            <>
              <button className="side-item lane-row inactive-row" aria-expanded={showInactive} aria-controls={inactiveId}
                title={`${showInactive ? "Hide" : "Show"} finished work: landed, with nothing new`}
                onClick={() => collapse.toggle(inactiveKey(repo.path))}>
                <span className="task-mark faint"><FoldIcon folded={!showInactive} /></span>
                <span className="grow">Inactive · {inactiveCount}</span>
              </button>
              <div id={inactiveId} role="group" aria-label="Inactive lanes and tasks" hidden={!showInactive}>
                {showInactive && rows(true)}
              </div>
            </>
          )}
          {nothing && (
            <button className="side-item lane-row side-empty faint" title="Opens the project's main chat"
              onClick={() => go({ kind: "repo", repo: repo.path, tab: "chat" })}>
              <span className="grow">Nothing running yet. Ask the main chat to start something</span>
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export type Go = (r: Route) => void;
export type { AgentRun };
