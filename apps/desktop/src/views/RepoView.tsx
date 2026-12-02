// A repo: browse code (with who-wrote-this on every line), history of
// landings, and the agents Pons has started here.

import { useEffect, useMemo, useRef, useState } from "react";
import { api, actorLabel, costLine, isAgent, short, timeAgo, type AgentRun, type WhyHunk } from "../api";
import type { Go } from "../App";
import { confirmDialog, Empty, ErrorBox, PublishChip, remoteChanged, Spinner, StatusMark, useAction, usePoll, useRemoteChanged } from "../ui";
import { TopBar } from "./LaneView";
import { LandingTab } from "./LandingTab";
import { IssuesTab } from "./IssuesTab";
import { CostTab } from "./CostTab";
import { RunningPreviews } from "./PreviewPanel";
import { ChatTab } from "./ChatTab";
import { openContextMenu } from "../contextMenu";
import { confirmForgetRepo, repoMenu, useCollapsed } from "../menus";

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
      <TopBar title={name} tip={repo} onContextMenu={(e) => openContextMenu(e, repoMenu({
        repo,
        repos: props.repos,
        state: collapsed,
        newLane: () => go({ kind: "new", repo }),
        forget: () => void forget(),
      }))}>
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
        {tab === "code" && <CodeTab repo={repo} />}
        {tab === "history" && <HistoryTab repo={repo} />}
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
  useRemoteChanged(repo, () => void status.reload());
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

function CodeTab({ repo }: { repo: string }) {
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
        {file ? <FileWhy key={`${rev}/${file}`} repo={repo} path={file} lane={lane} /> : (
          <Empty title="Pick a file">
            <p>Every line shows which change wrote it, who (person or agent and model), and why.</p>
          </Empty>
        )}
      </div>
    </div>
  );
}

function FileWhy({ repo, path, lane }: { repo: string; path: string; lane: string | null }) {
  const why = usePoll(() => api.why(repo, path, lane), [repo, path, lane]);
  const [selected, setSelected] = useState<WhyHunk | null>(null);
  if (why.error) return <div style={{ padding: 16 }}><ErrorBox error={why.error} /></div>;
  if (!why.data) return <Empty title=""><Spinner /></Empty>;
  return (
    <>
      {selected && (
        <div className="card why-card">
          <div className="card-body">
            <div className="row">
              <b className="grow">{selected.intent || "(no intent)"}</b>
              <button className="icon-btn" onClick={() => setSelected(null)}>✕</button>
            </div>
            <div className="meta-row" style={{ marginTop: 6 }}>
              <span className={`chip ${isAgent(selected.actor) ? "acc" : ""}`}>
                {selected.actor ? actorLabel(selected.actor) : `${selected.author} (git author)`}
              </span>
              <span className="chip">{selected.source === "unlanded" ? "not landed yet" : selected.source === "landed" ? "landed with Pons" : "plain git commit"}</span>
              {selected.lane && <span className="chip">lane {selected.lane}</span>}
              {selected.thread && <span className="chip mono">{selected.thread}</span>}
              <span className="chip mono">{short(selected.change_id ?? selected.commit_id, 10)}</span>
              {selected.checks.map((c) => <span key={c} className="chip acc">✓ {c}</span>)}
              <span className="faint small-text">{timeAgo(selected.author_time)}</span>
            </div>
          </div>
        </div>
      )}
      <table className="blame">
        <tbody>
          {why.data.hunks.flatMap((h) =>
            h.lines.map((text, i) => {
              const line = h.start_line + i;
              const isSel = selected === h;
              return (
                <tr key={line} className={`${i === 0 ? "first" : ""} ${isSel ? "selected" : ""}`}>
                  <td className={`who ${isAgent(h.actor) ? "agent" : ""}`} onClick={() => setSelected(isSel ? null : h)}
                    title={`${h.intent}\n${h.actor ?? h.author}`}>
                    {i === 0 ? `${h.actor ? actorLabel(h.actor) : h.author} · ${h.intent}` : ""}
                  </td>
                  <td className="ln">{line}</td>
                  <td className="code-cell">{text || " "}</td>
                </tr>
              );
            }),
          )}
        </tbody>
      </table>
      {why.data.hunks.length === 0 && <Empty title="Empty file" />}
    </>
  );
}

// ---------- history ----------

function HistoryTab({ repo }: { repo: string }) {
  const log = usePoll(() => api.log(repo, 200), [repo], 10000);
  if (log.error) return <div className="page"><ErrorBox error={log.error} /></div>;
  if (!log.data) return <Empty title=""><Spinner /></Empty>;
  if (!log.data.length) return <Empty title="Nothing landed yet"><p>Landed changes show up here with who made them and why.</p></Empty>;
  return (
    <div className="page">
      <div className="list">
        {log.data.map((l) => (
          <div className="list-row" key={l.commit_id} style={{ alignItems: "flex-start" }}>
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
                  {a.agent}{a.model ? ` · ${a.model}` : ""} · lane {a.lane} ·{" "}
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
