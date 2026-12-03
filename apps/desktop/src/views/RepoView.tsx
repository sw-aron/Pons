// A repo: browse code (hover a line to see which change wrote it, who and
// why), history of landings, and the agents Pons has started here.

import { forwardRef, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, actorLabel, costLine, isAgent, short, stepLabel, timeAgo, type AgentRun, type HandoffNote, type LaneView, type RepoAccount, type WhyHunk } from "../api";
import type { Go } from "../App";
import { confirmDialog, Empty, ErrorBox, PublishChip, remoteChanged, Spinner, StatusMark, useAction, usePoll, useRemoteChanged } from "../ui";
import { TopBar } from "./LaneView";
import { LandingTab } from "./LandingTab";
import { IssuesTab } from "./IssuesTab";
import { CostTab } from "./CostTab";
import { RunningPreviews } from "./PreviewPanel";
import { ChatTab } from "./ChatTab";
import { openContextMenu, openMenuAt, openMenuBelow } from "../contextMenu";
import { accountMenu, confirmForgetRepo, repoMenu, useCollapsed } from "../menus";

export type RepoTab = "chat" | "code" | "history" | "landing" | "issues" | "agents" | "cost";

const TAB_LABEL: Record<RepoTab, string> = {
  chat: "Chat",
  code: "Code",
  history: "History",
  landing: "Landing",
  issues: "Issues",
  agents: "Agents",
  cost: "Cost",
};

export function RepoView(props: {
  repo: string;
  name: string;
  tab: RepoTab;
  /** History: the commit to scroll to. */
  focus?: string;
  go: Go;
  agents: AgentRun[];
  repos: string[];
  onRemoved: () => void;
}) {
  const { repo, name, tab, go, agents, onRemoved } = props;
  const collapsed = useCollapsed();
  const action = useAction();
  const setTab = (t: RepoTab) => go({ kind: "repo", repo, tab: t });
  const forget = async () => {
    if (!(await confirmForgetRepo(name))) return;
    void action.run("forget", async () => {
      await api.repoRemove(repo);
      onRemoved();
    });
  };
  return (
    <>
      <TopBar title={name} tip={repo} onContextMenu={(e) => {
        const { clientX: x, clientY: y } = e;
        openContextMenu(e, repoMenu({
          repo,
          repos: props.repos,
          state: collapsed,
          newLane: () => go({ kind: "new", repo }),
          forget: () => void forget(),
          gitAccount: () => void Promise.all([api.accounts(), api.repoAccount(repo)]).then(([list, current]) =>
            openMenuAt(x, y, accountMenu({
              list,
              current,
              pick: (account) => void api.repoAccountUse(repo, account).then(() => remoteChanged(repo)),
            }))),
        }));
      }}>
        <div className="tabs">
          {(Object.keys(TAB_LABEL) as RepoTab[]).map((t) => (
            <button key={t} data-tour={`tab-${t}`} className={`tab ${tab === t ? "active" : ""}`} onClick={() => setTab(t)}>
              {TAB_LABEL[t]}{t === "agents" && agents.some((a) => a.running) ? " ●" : ""}
            </button>
          ))}
        </div>
        <span style={{ width: 8 }} />
        <RemoteControls repo={repo} />
        <button className="btn small" data-tour="new-lane" onClick={() => go({ kind: "new", repo })}>New lane</button>
      </TopBar>
      <ErrorBox error={action.error} />
      <RunningPreviews repo={repo} go={go} />
      <div className="content" style={{ overflow: tab === "code" || tab === "chat" ? "hidden" : "auto" }}>
        {tab === "chat" && <ChatTab repo={repo} go={go} />}
        {tab === "code" && <CodeTab repo={repo} go={go} />}
        {tab === "history" && <HistoryTab repo={repo} focus={props.focus} />}
        {tab === "agents" && <AgentsTab repo={repo} agents={agents} go={go} />}
        {tab === "landing" && <LandingTab repo={repo} go={go} />}
        {tab === "issues" && <IssuesTab repo={repo} go={go} />}
        {tab === "cost" && <CostTab repo={repo} go={go} />}
      </div>
    </>
  );
}

// ---------- remote ----------

function RemoteControls({ repo }: { repo: string }) {
  const status = usePoll(() => api.remote(repo), [repo], 15000);
  const account = usePoll(() => api.repoAccount(repo), [repo], 0);
  useRemoteChanged(repo, () => { void status.reload(); void account.reload(); });
  const action = useAction();
  const s = status.data;
  if (!s) return null;
  if (!s.remote) return <AddRemote repo={repo} onAdded={() => void status.reload()} />;
  const state =
    s.remote_commit_id === null ? "not pushed yet"
      : s.ahead && s.behind ? `diverged ${s.ahead}↑ ${s.behind}↓`
        : s.ahead ? `${s.ahead} to push`
          : s.behind ? `${s.behind} to fetch`
            : "in sync";
  const flip = async () => {
    const next = s.authority === "git" ? "local" : "git";
    const explain = next === "git"
      ? `Make ${s.remote} the source of truth? Pons lines trunk up with it and pushes after every landing.`
      : `Make Pons the source of truth? ${s.remote} becomes a mirror that only moves when you push.`;
    if (!(await confirmDialog(explain, next === "git" ? `Let ${s.remote} own trunk` : "Let Pons own trunk"))) return;
    void action.run("authority", async () => { await api.setAuthority(repo, next); await status.reload(); });
  };
  return (
    <>
      <button className="chip" data-tour="remote" style={{ cursor: "pointer" }} onClick={() => void flip()}
        title={action.error ?? `Authority: ${s.authority === "git" ? `${s.remote} is the source of truth` : "Pons is the source of truth"}. Click to switch.`}>
        {s.authority === "git" ? `${s.remote} owns trunk` : "Pons owns trunk"} · {state}
      </button>
      <AccountChip repo={repo} current={account.data} onPicked={() => { void account.reload(); remoteChanged(repo); }} />
      <button className="btn ghost small" data-tour="remote" disabled={!!action.busy}
        onClick={() => void action.run("fetch", async () => { await api.fetch(repo); await status.reload(); })}>
        {action.busy === "fetch" ? <Spinner /> : null} Fetch
      </button>
      {(s.ahead > 0 || s.remote_commit_id === null) && (
        <button className="btn ghost small" data-tour="remote" disabled={!!action.busy}
          title={action.error ?? (s.remote_commit_id === null ? `${s.remote} has no ${s.trunk} yet` : `${s.ahead} to push`)}
          onClick={() => void action.run("push", async () => { await api.push(repo); await status.reload(); remoteChanged(repo); })}>
          {action.busy === "push" ? <Spinner /> : null} Push
        </button>
      )}
    </>
  );
}

/** The git account this repo pushes as (#97); click to pick another. */
function AccountChip({ repo, current, onPicked }: { repo: string; current: RepoAccount | null; onPicked: () => void }) {
  const action = useAction();
  if (!current) return null;
  const a = current.account;
  const label = a ? `@${a.login ?? a.id}` : "global git";
  const open = (el: HTMLElement) =>
    void action.run("accounts", async () => {
      const list = await api.accounts();
      openMenuBelow(el, accountMenu({
        list,
        current,
        pick: (account) => void action.run("use", async () => { await api.repoAccountUse(repo, account); onPicked(); }),
      }));
    });
  return (
    <button className="chip" style={{ cursor: "pointer" }} onClick={(e) => open(e.currentTarget)}
      title={action.error ?? (a
        ? `Commits, pushes and pull requests as ${a.name} <${a.email}> (${current.source === "repo" ? "this repo's account" : "the default account"}). Click to change.`
        : "Uses your global git and gh setup. Click to pick a git account.")}>
      {label}
    </button>
  );
}

/**
 * No git remote: say what that means (Fetch and Push need one) and offer to
 * add one (`pons add-remote`, i.e. `git remote add origin <url>`).
 */
function AddRemote({ repo, onAdded }: { repo: string; onAdded: () => void }) {
  const [open, setOpen] = useState(false);
  const [url, setUrl] = useState("");
  const action = useAction();
  const anchor = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => { if (!anchor.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [open]);
  const add = () =>
    void action.run("add", async () => {
      await api.addRemote(repo, url.trim());
      setOpen(false);
      setUrl("");
      onAdded();
    });
  return (
    <span className="popover-anchor" data-tour="remote" ref={anchor}>
      <button className="chip" style={{ cursor: "pointer" }} onClick={() => setOpen(!open)}
        title="No git remote: Fetch and Push need one. Click to add one.">
        No git remote
      </button>
      <button className="btn ghost small" onClick={() => setOpen(!open)}>Add remote…</button>
      {open && (
        <div className="popover" onKeyDown={(e) => { if (e.key === "Escape") setOpen(false); }}>
          <div style={{ fontWeight: 600 }}>No git remote: Fetch and Push need one</div>
          <div className="muted small-text" style={{ margin: "4px 0 10px" }}>
            Add one here as <span className="mono">origin</span>{" "}
            (<span className="mono">git remote add origin &lt;url&gt;</span>); nothing is pushed until you click Push.
          </div>
          <div className="row">
            <input className="input mono" autoFocus placeholder="git@github.com:you/repo.git" value={url}
              onChange={(e) => setUrl(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" && url.trim()) add(); }} />
            <button className="btn primary small" disabled={!url.trim() || !!action.busy} onClick={add}
              title={url.trim() ? undefined : "Paste the remote's URL first"}>
              {action.busy === "add" && <Spinner />} Add
            </button>
          </div>
          {action.error && <div style={{ marginTop: 8 }}><ErrorBox error={action.error} /></div>}
        </div>
      )}
    </span>
  );
}

// ---------- code ----------

interface TreeNode {
  name: string;
  path: string;
  children: Map<string, TreeNode>;
  file: boolean;
}

function buildTree(files: string[]): TreeNode {
  const root: TreeNode = { name: "", path: "", children: new Map(), file: false };
  for (const f of files) {
    let node = root;
    const parts = f.split("/");
    parts.forEach((part, i) => {
      const path = parts.slice(0, i + 1).join("/");
      if (!node.children.has(part)) node.children.set(part, { name: part, path, children: new Map(), file: i === parts.length - 1 });
      node = node.children.get(part)!;
    });
  }
  return root;
}

function sorted(node: TreeNode): TreeNode[] {
  return [...node.children.values()].sort((a, b) => (a.file === b.file ? a.name.localeCompare(b.name) : a.file ? 1 : -1));
}

function CodeTab({ repo, go }: { repo: string; go: Go }) {
  const lanes = usePoll(() => api.lanes(repo), [repo]);
  const [rev, setRev] = useState<string>("");
  const lane = rev || null;
  const files = usePoll(() => api.files(repo, lane), [repo, rev]);
  const [filter, setFilter] = useState("");
  const [file, setFile] = useState<string | null>(null);
  const [open, setOpen] = useState<Record<string, boolean>>({});

  const shown = useMemo(() => {
    const all = files.data?.files ?? [];
    const q = filter.trim().toLowerCase();
    return q ? all.filter((f) => f.toLowerCase().includes(q)) : all;
  }, [files.data, filter]);
  const tree = useMemo(() => buildTree(shown), [shown]);

  const renderNode = (node: TreeNode, depth: number): React.ReactNode =>
    sorted(node).map((child) => {
      const expanded = filter.trim() !== "" || open[child.path] || depth === 0 && node.children.size === 1;
      return (
        <div key={child.path}>
          <button
            className={`tree-row ${file === child.path ? "active" : ""}`}
            style={{ paddingLeft: 6 + depth * 12 }}
            onClick={() => (child.file ? setFile(child.path) : setOpen({ ...open, [child.path]: !expanded }))}
            title={child.path}
          >
            <span className="caret">{child.file ? "" : expanded ? "▾" : "▸"}</span>
            <span className={child.file ? "" : "muted"}>{child.name}</span>
          </button>
          {!child.file && expanded && renderNode(child, depth + 1)}
        </div>
      );
    });

  return (
    <div className="split">
      <div className="tree">
        <div style={{ display: "flex", flexDirection: "column", gap: 6, padding: "2px 2px 8px" }}>
          <select className="select" value={rev} onChange={(e) => { setRev(e.target.value); }} title="Which version to browse">
            <option value="">trunk</option>
            {(lanes.data ?? []).map((l) => <option key={l.name} value={l.name}>lane: {l.name}</option>)}
          </select>
          <input className="input" placeholder="Filter files" value={filter} onChange={(e) => setFilter(e.target.value)} />
        </div>
        {files.loading && !files.data && <div className="faint" style={{ padding: 8 }}><Spinner /></div>}
        <ErrorBox error={files.error} />
        {renderNode(tree, 0)}
      </div>
      <div className="code-pane">
        {file ? <FileWhy key={`${rev}/${file}`} repo={repo} path={file} lane={lane} lanes={lanes.data ?? []} go={go} /> : (
          <Empty title="Pick a file">
            <p>Hover a line to see which change wrote it, who (person or agent and model), and why.</p>
          </Empty>
        )}
      </div>
    </div>
  );
}

const SHOW_AUTHORS_KEY = "pons.code.showAuthors";

function loadShowAuthors(): boolean {
  try { return localStorage.getItem(SHOW_AUTHORS_KEY) === "1"; } catch { return false; }
}
function saveShowAuthors(on: boolean) {
  try { localStorage.setItem(SHOW_AUTHORS_KEY, on ? "1" : "0"); } catch { /* not persisted; fine */ }
}

/** Drop `Pons-*:` trailer lines an older engine may report as the intent (#92). */
function cleanIntent(text: string | null | undefined): string {
  return (text ?? "")
    .split("\n")
    .filter((l) => !/^\s*Pons-[A-Za-z0-9-]+:/.test(l))
    .join("\n")
    .trim();
}

/** The hunk's intent, falling back to its lane's intent. */
function hunkIntent(h: WhyHunk, lanes: LaneView[]): string {
  return cleanIntent(h.intent) || cleanIntent(lanes.find((l) => l.name === h.lane)?.intent) || "";
}

/** Who wrote it: "Person · Ann", or "Agent · claude · claude-opus-5-5". */
function who(h: WhyHunk): { kind: "Agent" | "Person"; name: string } {
  if (!h.actor) return { kind: "Person", name: h.author || "unknown" };
  const [name, model] = h.actor.replace(/^(human|agent):/, "").split("@");
  return { kind: isAgent(h.actor) ? "Agent" : "Person", name: model ? `${name} · ${model}` : name };
}

const SOURCE_LABEL: Record<WhyHunk["source"], string> = {
  landed: "landed with Pons",
  unlanded: "not landed yet",
  git: "plain git commit",
};

interface Hover { line: number; hunk: WhyHunk; rect: DOMRect; via: "mouse" | "keyboard"; /** Pointer x, to place the card near it. */ x?: number }

function FileWhy({ repo, path, lane, lanes, go }: { repo: string; path: string; lane: string | null; lanes: LaneView[]; go: Go }) {
  const why = usePoll(() => api.why(repo, path, lane), [repo, path, lane]);
  const [showAuthors, setShowAuthors] = useState(loadShowAuthors);
  const [hover, setHover] = useState<Hover | null>(null);
  const [active, setActive] = useState<number | null>(null);
  const openTimer = useRef<number | undefined>(undefined);
  const closeTimer = useRef<number | undefined>(undefined);
  const table = useRef<HTMLTableElement>(null);
  const card = useRef<HTMLDivElement>(null);

  const hunks = why.data?.hunks ?? [];
  // Each change gets one of two tones (agent changes in the accent, the rest
  // in gray), alternating so neighbouring changes stay distinguishable.
  const tone = useMemo(() => {
    const seen = new Map<string, number>();
    let last: string | null = null;
    let flip = 0;
    for (const h of hunks) {
      if (seen.has(h.commit_id)) { last = h.commit_id; continue; }
      if (last !== null) flip ^= 1;
      seen.set(h.commit_id, flip);
      last = h.commit_id;
    }
    return seen;
  }, [hunks]);
  const lineCount = hunks.length ? hunks[hunks.length - 1].end_line : 0;
  const hunkAt = useCallback((line: number) => hunks.find((h) => line >= h.start_line && line <= h.end_line), [hunks]);

  const clearTimers = () => { window.clearTimeout(openTimer.current); window.clearTimeout(closeTimer.current); };
  useEffect(() => clearTimers, []);
  const scheduleClose = () => {
    window.clearTimeout(openTimer.current);
    window.clearTimeout(closeTimer.current);
    closeTimer.current = window.setTimeout(() => setHover(null), 150);
  };
  const rowRect = (line: number) =>
    table.current?.querySelector<HTMLTableRowElement>(`tr[data-line="${line}"]`)?.getBoundingClientRect() ?? null;

  const onRowEnter = (line: number, h: WhyHunk, el: HTMLElement, x: number) => {
    window.clearTimeout(closeTimer.current);
    window.clearTimeout(openTimer.current);
    if (hover?.hunk === h) return; // already showing this change's card
    openTimer.current = window.setTimeout(() => {
      setHover({ line, hunk: h, rect: el.getBoundingClientRect(), via: "mouse", x });
    }, hover ? 120 : 300);
  };

  const showFor = (line: number) => {
    const h = hunkAt(line);
    const rect = rowRect(line);
    setActive(line);
    if (!h || !rect) return;
    table.current?.querySelector(`tr[data-line="${line}"]`)?.scrollIntoView({ block: "nearest" });
    setHover({ line, hunk: h, rect: rowRect(line) ?? rect, via: "keyboard" });
  };
  const onKey = (e: React.KeyboardEvent) => {
    if (!lineCount) return;
    const cur = active ?? 0;
    const next =
      e.key === "ArrowDown" ? Math.min(lineCount, cur + 1)
        : e.key === "ArrowUp" ? Math.max(1, cur - 1)
          : e.key === "Home" ? 1
            : e.key === "End" ? lineCount
              : null;
    if (next !== null) { e.preventDefault(); showFor(next); return; }
    if (e.key === "Escape" && hover) { e.preventDefault(); setHover(null); }
  };

  useEffect(() => {
    if (!hover) return;
    const esc = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      setHover(null);
      if (card.current?.contains(document.activeElement)) table.current?.focus();
    };
    // The card is placed against the row: on scroll a mouse card closes, a
    // keyboard card follows its row.
    const away = () => setHover((cur) => (cur?.via === "keyboard" ? { ...cur, rect: rowRect(cur.line) ?? cur.rect } : null));
    const pane = table.current?.closest(".code-pane");
    document.addEventListener("keydown", esc);
    pane?.addEventListener("scroll", away, { passive: true });
    window.addEventListener("resize", away);
    return () => {
      document.removeEventListener("keydown", esc);
      pane?.removeEventListener("scroll", away);
      window.removeEventListener("resize", away);
    };
  }, [hover]);

  const toggleAuthors = () => { const on = !showAuthors; setShowAuthors(on); saveShowAuthors(on); };

  if (why.error) return <div style={{ padding: 16 }}><ErrorBox error={why.error} /></div>;
  if (!why.data) return <Empty title=""><Spinner /></Empty>;

  return (
    <>
      <div className="file-head">
        <span className="mono ellipsis grow" title={path}>{path}</span>
        <span className="faint small-text">{lineCount} lines · hover a line to see who wrote it</span>
        <button className="btn ghost small" onClick={toggleAuthors} aria-pressed={showAuthors}>
          {showAuthors ? "Hide authors" : "Show authors"}
        </button>
      </div>
      <table
        ref={table}
        className={`blame ${showAuthors ? "with-authors" : ""}`}
        tabIndex={0}
        aria-label={`${path}. Use the arrow keys to see which change wrote each line.`}
        onKeyDown={onKey}
        onFocus={(e) => {
          // Keyboard focus only: a click to select text shouldn't pop a card.
          if (e.target !== e.currentTarget || !e.currentTarget.matches(":focus-visible") || !lineCount) return;
          showFor(active ?? 1);
        }}
        onBlur={(e) => { if (!card.current?.contains(e.relatedTarget as Node)) { if (hover?.via === "keyboard") setHover(null); } }}
        onMouseLeave={scheduleClose}
      >
        <tbody>
          {hunks.flatMap((h) => {
            const agent = isAgent(h.actor);
            const shade = `g-${agent ? "acc" : "gray"}-${tone.get(h.commit_id) ?? 0}`;
            const isHover = hover?.hunk === h;
            return h.lines.map((text, i) => {
              const line = h.start_line + i;
              return (
                <tr key={line} data-line={line}
                  className={`${i === 0 ? "first" : ""} ${isHover ? "hovered" : ""} ${active === line ? "active" : ""}`}
                  onMouseEnter={(e) => onRowEnter(line, h, e.currentTarget, e.clientX)}>
                  {showAuthors && (
                    <td className={`who ${agent ? "agent" : ""}`}>
                      {i === 0 ? `${who(h).name} · ${hunkIntent(h, lanes) || "(no description)"}` : ""}
                    </td>
                  )}
                  <td className="ln">{line}</td>
                  <td className={`gutter ${shade}`} aria-hidden />
                  <td className="code-cell">{text || " "}</td>
                </tr>
              );
            });
          })}
        </tbody>
      </table>
      {hunks.length === 0 && <Empty title="Empty file" />}
      {hover && (
        <OriginCard
          ref={card}
          hunk={hover.hunk}
          anchor={hover.rect}
          x={hover.x}
          intent={hunkIntent(hover.hunk, lanes)}
          laneView={lanes.find((l) => l.name === hover.hunk.lane) ?? null}
          onEnter={() => window.clearTimeout(closeTimer.current)}
          onLeave={scheduleClose}
          openHistory={() => go({ kind: "repo", repo, tab: "history", focus: hover.hunk.change_id ?? hover.hunk.commit_id })}
          openLane={(name) => go({ kind: "lane", repo, lane: name })}
        />
      )}
    </>
  );
}

const OriginCard = forwardRef(function OriginCard(
  props: {
    hunk: WhyHunk;
    anchor: DOMRect;
    x?: number;
    intent: string;
    laneView: LaneView | null;
    onEnter: () => void;
    onLeave: () => void;
    openHistory: () => void;
    openLane: (lane: string) => void;
  },
  ref: React.ForwardedRef<HTMLDivElement>,
) {
  const { hunk: h, anchor, intent, laneView } = props;
  const inner = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const [showNote, setShowNote] = useState(false);
  const note: HandoffNote | null = laneView?.note ?? null;
  const w = who(h);
  const id = h.change_id ?? h.commit_id;

  // Below the row if it fits, else above; always inside the window.
  useLayoutEffect(() => {
    const el = inner.current;
    if (!el) return;
    const pad = 8;
    const { width, height } = el.getBoundingClientRect();
    const codeLeft = (document.querySelector(".code-pane")?.getBoundingClientRect().left ?? anchor.left) + 48;
    let left = Math.min(props.x !== undefined ? props.x + 12 : codeLeft, window.innerWidth - width - pad);
    let top = anchor.bottom + 4;
    if (top + height > window.innerHeight - pad) top = anchor.top - height - 4;
    top = Math.max(pad, Math.min(top, window.innerHeight - height - pad));
    left = Math.max(pad, left);
    setPos({ left, top });
  }, [anchor, h, showNote, props.x]);

  const setRefs = (el: HTMLDivElement | null) => {
    inner.current = el;
    if (typeof ref === "function") ref(el);
    else if (ref) ref.current = el;
  };

  return (
    <div ref={setRefs} className="origin-card" role="dialog" aria-label="Where this line came from"
      style={pos ? { left: pos.left, top: pos.top } : { left: -9999, top: 0, visibility: "hidden" }}
      onMouseEnter={props.onEnter} onMouseLeave={props.onLeave}>
      <div className="origin-intent">{intent || <span className="faint">(no description)</span>}</div>
      <div className="origin-rows">
        <span className="faint">{w.kind}</span>
        <span className={w.kind === "Agent" ? "acc-text" : ""}>{w.name}</span>
        <span className="faint">Change</span>
        <span><span className="mono">{short(id, 10)}</span> <span className="faint">· {SOURCE_LABEL[h.source]}</span></span>
        <span className="faint">When</span>
        <span title={new Date(h.author_time * 1000).toLocaleString()}>{timeAgo(h.author_time)}</span>
        {h.lane && (<><span className="faint">Lane</span><span className="mono ellipsis">{h.lane}</span></>)}
        {h.thread && (<><span className="faint">Task</span><span className="mono ellipsis" title={h.thread}>{h.thread}</span></>)}
        {h.checks.length > 0 && (<><span className="faint">Checks</span><span>{h.checks.map((c) => `✓ ${c}`).join("  ")}</span></>)}
      </div>
      {showNote && note && <div className="origin-note">{note.text}</div>}
      <div className="origin-links">
        {h.source !== "unlanded" && <button className="btn ghost small" onClick={props.openHistory}>Open in History</button>}
        {laneView && <button className="btn ghost small" onClick={() => props.openLane(laneView.name)}>Open lane</button>}
        {note && (
          <button className="btn ghost small" onClick={() => setShowNote(!showNote)} aria-expanded={showNote}>
            {showNote ? "Hide handoff note" : "Handoff note"}
          </button>
        )}
      </div>
    </div>
  );
});

// ---------- history ----------

function HistoryTab({ repo, focus }: { repo: string; focus?: string }) {
  const log = usePoll(() => api.log(repo, 200), [repo], 10000);
  const focused = useRef<HTMLDivElement>(null);
  const hasLog = !!log.data;
  useEffect(() => { focused.current?.scrollIntoView({ block: "center" }); }, [focus, hasLog]);
  if (log.error) return <div className="page"><ErrorBox error={log.error} /></div>;
  if (!log.data) return <Empty title=""><Spinner /></Empty>;
  if (!log.data.length) return <Empty title="Nothing landed yet"><p>Landed changes show up here with who made them and why.</p></Empty>;
  return (
    <div className="page">
      <div className="list">
        {log.data.map((l) => (
          <div className={`list-row ${focus && (l.commit_id === focus || l.change_id === focus) ? "focused" : ""}`} key={l.commit_id}
            ref={focus && (l.commit_id === focus || l.change_id === focus) ? focused : undefined} style={{ alignItems: "flex-start" }}>
            <span className={`dot ${isAgent(l.provenance.actor) ? "acc" : ""}`} style={{ marginTop: 6 }} />
            <div className="grow">
              <div style={{ fontWeight: 500 }}>{l.intent || "(no intent)"}</div>
              <div className="row wrap small-text faint" style={{ marginTop: 3, gap: 10 }}>
                <span>{actorLabel(l.provenance.actor)}</span>
                <span>lane {l.lane}</span>
                {l.provenance.thread && <span className="mono">{l.provenance.thread}</span>}
                {l.runs?.runs ? <span title={l.runs.agents.join(", ")}>cost {costLine(l.runs)}</span> : null}
              </div>
            </div>
            {l.publish_state ? (
              <PublishChip state={l.publish_state} url={l.pr_url} number={l.pr_number} detail={l.publish_detail} />
            ) : l.published === true ? (
              <span className="chip">published</span>
            ) : null}
            <span className="mono faint small-text">{short(l.commit_id, 10)}</span>
            <span className="faint small-text" style={{ width: 64, textAlign: "right" }}>{timeAgo(l.landed_at)}</span>
          </div>
        ))}
      </div>
    </div>
  );
}

// ---------- agents ----------

function AgentsTab({ repo, agents, go }: { repo: string; agents: AgentRun[]; go: Go }) {
  const lanes = usePoll(() => api.lanes(repo), [repo], 5000);
  const viaMcp = (lanes.data ?? []).filter(
    (l) => isAgent(l.provenance.actor) && !agents.some((a) => a.lane === l.name),
  );
  return (
    <div className="page">
      <div className="row" style={{ marginBottom: 12 }}>
        <h3 className="section-title grow" style={{ margin: 0 }}>Started from Pons</h3>
        <button className="btn primary small" onClick={() => go({ kind: "new", repo })}>Start an agent</button>
      </div>
      {agents.length === 0 ? (
        <div className="faint">No agents started here yet.</div>
      ) : (
        <div className="list">
          {agents.map((a) => (
            <div className="list-row clickable" key={a.lane} onClick={() => go({ kind: "lane", repo, lane: a.lane })}>
              {a.running ? <span className="dot pulse" /> : <StatusMark status={a.exit_code === 0 ? "pass" : "fail"} />}
              <div className="grow">
                <div className="ellipsis" style={{ fontWeight: 500 }}>{a.task}</div>
                <div className="faint small-text">
                  {a.agent}{a.model ? ` · ${a.model}` : ""}{stepLabel(a) ? ` · ${stepLabel(a)}` : ""} · lane {a.lane} ·{" "}
                  {a.running ? "working" : a.exit_code === 0 ? "finished, ready for review" : a.exit_code === null ? "stopped" : `exited with ${a.exit_code}`}
                </div>
              </div>
              <span className="faint small-text">{timeAgo(a.started_at)}</span>
            </div>
          ))}
        </div>
      )}

      <h3 className="section-title section">Agents working through MCP</h3>
      {viaMcp.length === 0 ? (
        <div className="faint">
          None right now. Agents in Claude Code, Codex or T3 Code that use the <span className="mono">pons</span> MCP server show up here.
        </div>
      ) : (
        <div className="list">
          {viaMcp.map((l) => (
            <div className="list-row clickable" key={l.name} onClick={() => go({ kind: "lane", repo, lane: l.name })}>
              <span className="dot acc" />
              <div className="grow">
                <div className="ellipsis" style={{ fontWeight: 500 }}>{l.intent || l.name}</div>
                <div className="faint small-text">
                  {actorLabel(l.provenance.actor)} · lane {l.name} · {l.files.length} files
                  {l.provenance.thread ? ` · ${l.provenance.thread}` : ""}
                </div>
              </div>
              <span className="faint small-text">{timeAgo(l.created_at)}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
