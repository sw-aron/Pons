// Start new work: a lane for yourself, or a task for an agent (like starting
// a new thread in T3 Code, but the agent gets its own isolated lane).

import { useState } from "react";
import { api, slug } from "../api";
import type { Go } from "../App";
import { ErrorBox, Spinner, useAction } from "../ui";
import { TopBar } from "./LaneView";

export function NewLane({ repo, go, onAgentsChanged }: { repo: string; go: Go; onAgentsChanged: () => void }) {
  const [who, setWho] = useState<"agent" | "me">("agent");
  const [task, setTask] = useState("");
  const [name, setName] = useState("");
  const [agent, setAgent] = useState("claude");
  const [model, setModel] = useState("");
  const action = useAction();
  const lane = name.trim() || slug(task);

  const submit = () =>
    action.run("start", async () => {
      if (!task.trim()) throw who === "agent" ? "Describe the task for the agent." : "Describe what this change is for.";
      if (who === "agent") {
        await api.agentStart(repo, lane, task.trim(), agent, model.trim() || null);
        onAgentsChanged();
      } else {
        await api.laneNew(repo, lane, task.trim());
      }
      go({ kind: "lane", repo, lane });
    });

  return (
    <>
      <TopBar title="New lane" crumb={repo.split("/").pop()} />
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
                placeholder={who === "agent" ? "Describe the task, e.g. “Add a --verbose flag to the CLI and test it”" : "What is this change for?"}
              />
              <div className="row wrap" style={{ gap: 12 }}>
                <label className="field" style={{ width: 200 }}>
                  <span>Lane name</span>
                  <input className="input mono" value={name} onChange={(e) => setName(e.target.value)} placeholder={slug(task)} />
                </label>
                {who === "agent" && (
                  <>
                    <label className="field" style={{ width: 130 }}>
                      <span>Agent</span>
                      <select className="select" value={agent} onChange={(e) => setAgent(e.target.value)}>
                        <option value="claude">Claude Code</option>
                        <option value="codex">Codex</option>
                      </select>
                    </label>
                    <label className="field grow">
                      <span>Model <span className="faint">(optional)</span></span>
                      <input className="input" value={model} onChange={(e) => setModel(e.target.value)} placeholder="default" />
                    </label>
                  </>
                )}
              </div>
            </div>
            <div className="card-head" style={{ borderTop: "1px solid var(--border)", borderBottom: 0, fontWeight: 400 }}>
              <span className="grow faint small-text">
                {who === "agent"
                  ? "The agent runs in the background in its own lane. You review and land its work when it's done."
                  : "You get a folder to work in. Pons records your edits as you go."}
              </span>
              <button className="btn primary" disabled={!!action.busy} onClick={() => void submit()}>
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
