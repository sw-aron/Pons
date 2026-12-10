// Start new work: a lane for yourself, or a task for an agent (like starting
// a new thread in T3 Code, but the agent gets its own isolated lane).

import { useState } from "react";
import { api, slug, splitList } from "../api";
import type { Go } from "../App";
import { repoFolder } from "../machineRoute";
import { AwayLine, MachineChip, useRepoMachine } from "../machines";
import { ErrorBox, Spinner, confirmDialog, useAction, usePoll } from "../ui";
import { TopBar } from "./LaneView";

const WITHOUT_SANDBOX =
  "This agent runs without the sandbox: it can change anything you can on this Mac, including Pons's own files and settings, your main checkout and other lanes.\n\n" +
  "Only this run: follow-up messages, queued agents and fixers in its lane run in the sandbox again.";

export function NewLane({ repo, issue: initialIssue, go, onAgentsChanged }: { repo: string; issue?: string; go: Go; onAgentsChanged: () => void }) {
  const machine = useRepoMachine(repo);
  // Another computer can't start an agent from an issue yet (L117).
  const [who, setWho] = useState<"agent" | "me">(machine && initialIssue ? "me" : "agent");
  const [task, setTask] = useState("");
  const [name, setName] = useState("");
  const [agent, setAgent] = useState("claude");
  const [model, setModel] = useState("");
  const [effort, setEffort] = useState("");
  const [issueKey, setIssue] = useState(initialIssue ?? "");
  const [scope, setScope] = useState("");
  const [exclusive, setExclusive] = useState(false);
  const [withoutSandbox, setWithoutSandbox] = useState(false);
  const issues = usePoll(() => api.issues(repo, "open"), [repo]);
  // Agents run in a sandbox here: you may start this one outside it.
  const options = usePoll(() => (machine ? Promise.resolve(null) : api.agentOptions(repo)), [repo, !!machine]);
  const sandboxOn = !machine && !!options.data?.settings.sandbox && !!options.data?.sandbox_supported;
  const action = useAction();
  const noIssue = !!machine && who === "agent";
  const issue = noIssue ? "" : issueKey;
  const picked = (issues.data ?? []).find((i) => i.key === issue);
  const lane = name.trim() || slug(task || picked?.title || "");

  const submit = () =>
    action.run("start", async () => {
      if (!task.trim() && !issue)
        throw who === "agent" ? "Describe the task for the agent, or pick an issue." : "Describe what this change is for, or pick an issue.";
      const opts = { scope: splitList(scope), exclusive: exclusive && splitList(scope).length > 0, issue: issue || null };
      if (who === "agent") {
        const outside = sandboxOn && withoutSandbox;
        if (outside && !(await confirmDialog(WITHOUT_SANDBOX, "Start without the sandbox"))) return;
        await api.agentStart(repo, lane, task.trim(), agent || null, model.trim() || null,
          { ...opts, effort: effort || null, withoutSandbox: outside });
        onAgentsChanged();
      } else {
        await api.laneNew(repo, lane, task.trim(), opts);
      }
      go({ kind: "lane", repo, lane });
    });

  return (
    <>
      <TopBar title="New lane" crumb={repoFolder(repo)}><MachineChip machine={machine} /></TopBar>
      <AwayLine machine={machine} className="bar" />
      <div className="content">
        <div className="page" style={{ maxWidth: 680, paddingTop: 48 }}>
          <h1 className="intent" style={{ marginBottom: 6 }}>What should happen next?</h1>
          <p className="muted" style={{ marginTop: 0 }}>
            Every piece of work gets its own lane: an isolated copy of the repo, so people and agents never step on each other.
          </p>

          <div className="tabs" style={{ margin: "18px 0 12px" }}>
            <button className={`tab ${who === "agent" ? "active" : ""}`} onClick={() => setWho("agent")}>Give it to an agent</button>
            <button className={`tab ${who === "me" ? "active" : ""}`} onClick={() => setWho("me")}>I'll do it myself</button>
          </div>

          <div className="card">
            <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
              <textarea
                className="textarea"
                autoFocus
                rows={4}
                value={task}
                onChange={(e) => setTask(e.target.value)}
                onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void submit(); }}
                placeholder={
                  picked
                    ? `Optional: extra instructions. The issue “${picked.title}” is the task.`
                    : who === "agent" ? "Describe the task, e.g. “Add a --verbose flag to the CLI and test it”" : "What is this change for?"
                }
              />
              <div className="row wrap" style={{ gap: 12 }}>
                <label className="field grow">
                  <span>Issue <span className="faint">(optional; links the lane, and landing closes it)</span></span>
                  <select className="select" value={issue} disabled={noIssue} onChange={(e) => setIssue(e.target.value)}
                    title={noIssue ? `To give an issue to an agent on ${machine.name}, ask its chat` : undefined}>
                    <option value="">None</option>
                    {initialIssue && !picked && <option value={initialIssue}>{initialIssue}</option>}
                    {(issues.data ?? []).map((i) => (
                      <option key={i.id} value={i.key}>
                        {i.key} · {i.title}{i.labels.length ? ` [${i.labels.join(", ")}]` : ""}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              {picked && (picked.body || picked.labels.length > 0) && (
                <div className="banner small-text">
                  <div className="grow" style={{ maxHeight: 96, overflow: "auto" }}>
                    <div className="row wrap" style={{ gap: 4, marginBottom: picked.body ? 4 : 0 }}>
                      {picked.labels.map((l) => <span key={l} className="chip">{l}</span>)}
                    </div>
                    <div className="note-text muted">{picked.body}</div>
                  </div>
                </div>
              )}
              <div className="row wrap" style={{ gap: 12, alignItems: "flex-end" }}>
                <label className="field grow">
                  <span>Scope <span className="faint">(optional; paths the lane may change, comma separated)</span></span>
                  <input className="input mono" value={scope} onChange={(e) => setScope(e.target.value)} placeholder="anything, e.g. src/auth/**, docs/*.md" />
                </label>
                <label className="row small-text" style={{ gap: 6, height: 30 }}
                  title={splitList(scope).length ? "Lock these paths: no other lane's exclusive scope may overlap" : "Set a scope first: only scoped paths can be locked"}>
                  <input type="checkbox" checked={exclusive} disabled={!splitList(scope).length} onChange={(e) => setExclusive(e.target.checked)} />
                  Exclusive
                </label>
              </div>
              <div className="row wrap" style={{ gap: 12 }}>
                <label className="field" style={{ width: 200 }}>
                  <span>Lane name</span>
                  <input className="input mono" value={name} onChange={(e) => setName(e.target.value)} placeholder={slug(task || picked?.title || "")} />
                </label>
                {who === "agent" && (
                  <>
                    <label className="field" style={{ width: 130 }}>
                      <span>Agent</span>
                      <select className="select" value={agent} onChange={(e) => setAgent(e.target.value)}>
                        <option value="">Auto (balance)</option>
                        <option value="claude">Claude Code</option>
                        <option value="codex">Codex</option>
                      </select>
                    </label>
                    <label className="field grow">
                      <span>Model <span className="faint">(optional)</span></span>
                      <input className="input" value={model} onChange={(e) => setModel(e.target.value)} placeholder="default" />
                    </label>
                    <label className="field" style={{ width: 110 }}>
                      <span>Effort</span>
                      <select className="select" value={effort} onChange={(e) => setEffort(e.target.value)}>
                        <option value="">Default</option>
                        {["low", "medium", "high", "xhigh", "max"].map((e) => <option key={e} value={e}>{e}</option>)}
                      </select>
                    </label>
                  </>
                )}
              </div>
              {who === "agent" && sandboxOn && (
                <label className="row small-text" style={{ gap: 6 }}
                  title="Agents run in a sandbox (Settings › Agents). Only you can start one outside it, for this run only.">
                  <input type="checkbox" checked={withoutSandbox} onChange={(e) => setWithoutSandbox(e.target.checked)} />
                  Without the sandbox <span className="faint">(this run only, e.g. for simulators or tools for the whole Mac)</span>
                </label>
              )}
            </div>
            <div className="card-head" style={{ borderTop: "1px solid var(--border)", borderBottom: 0, fontWeight: 400 }}>
              <span className="grow faint small-text">
                {who === "agent"
                  ? "The agent runs in the background in its own lane. You review and land its work when it's done."
                  : "You get a folder to work in. Pons records your edits as you go."}
              </span>
              <button className="btn primary" disabled={!!action.busy || !!machine?.away} onClick={() => void submit()}>
                {action.busy && <Spinner />} {who === "agent" ? "Start agent" : "Create lane"}
              </button>
            </div>
          </div>
          <div style={{ marginTop: 12 }}><ErrorBox error={action.error} /></div>
        </div>
      </div>
    </>
  );
}
