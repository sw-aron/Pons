// Shared assets › Machines (#134): the owner's other machines and where each
// repo's checks run. A machine joins over Tailscale (this host shows a one-time
// code / QR, the machine runs `pons device join`) or is added over SSH (the
// owner's ssh keys and config, BatchMode; Pons stores no passwords or keys).
// Same actions as `pons device ...`; agents can only list them.

import { useState } from "react";
import { machineUp, type Machine } from "../api";
import { homeChoices } from "../generalHomeRules";
import { useMachines } from "../machines";
import { api, timeAgo, type DeviceJoinCode, type DeviceView, type RepoEntry } from "../api";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";
import "../pairPhone.css";

const GB = 1024 ** 3;

/** The owner's computers that run Pons (L117): they connect by themselves. */
export function YourMachines() {
  const machines = useMachines();
  const sorted = [...(machines ?? [])].sort((a, b) => Number(b.this) - Number(a.this));
  return (
    <div className="card machines" id="assets-machines" style={{ marginBottom: 16 }}>
      <div className="card-head">
        <span className="grow">Your computers</span>
      </div>
      <div className="card-body small-text faint">
        Computers signed in to your Tailscale account connect by themselves, except ones labeled shared.
      </div>
      {!machines && <div className="card-body"><Spinner /></div>}
      {sorted.map((m) => <ConnectedMachine key={m.id} machine={m} />)}
      <GeneralHome machines={sorted} />
    </div>
  );
}

/** Which computer the one General chat lives on (L117). */
function GeneralHome({ machines }: { machines: Machine[] }) {
  const action = useAction();
  const choices = homeChoices(machines);
  if (!choices.length) return null;
  const home = choices.find((m) => m.general_home);
  const label = (m: Machine) => (m.this ? `${m.name} (this computer)` : m.name);
  const move = (id: string) =>
    action.run("general", async () => {
      const to = choices.find((m) => m.id === id);
      if (!to || to === home) return;
      const stays = home ? ` The conversation on ${home.name} stays there and isn't moved.` : "";
      if (!(await confirmDialog(`Have General live on ${to.name}? All your computers then open the one there.${stays}`, "Use it"))) return;
      await api.machineGeneral(id);
    });
  return (
    <div className="setting-row machine-row">
      <div className="grow" style={{ minWidth: 0 }}>
        <label htmlFor="general-home" style={{ fontWeight: 500 }}>General lives on</label>
        <div className="small-text faint">
          {home ? "All your computers open the same General chat, on this one." : "It's settled by itself, on the computer where General is used first."}
        </div>
        <ErrorBox error={action.error} />
      </div>
      <select id="general-home" className="select" style={{ width: "auto", maxWidth: "50%" }} value={home?.id ?? ""} disabled={!!action.busy} onChange={(e) => void move(e.target.value)}>
        {!home && <option value="">Not settled yet</option>}
        {choices.map((m) => <option key={m.id} value={m.id}>{label(m)}</option>)}
      </select>
    </div>
  );
}

function machineState(m: Machine): string {
  if (m.this) return "This computer";
  if (machineUp(m)) return "Connected";
  switch (m.state) {
    case "connecting": return "Connecting…";
    case "refused": return "Not connected";
    case "excluded": return "Left out";
    default: return m.last_seen ? `Offline, seen ${timeAgo(m.last_seen)}` : "Offline";
  }
}

function ConnectedMachine({ machine: m }: { machine: Machine }) {
  const on = m.this || machineUp(m);
  const action = useAction();
  const [note, setNote] = useState<string | null>(null);
  const allow = () =>
    action.run("allow", async () => {
      if (!(await confirmDialog(`Let ${m.name} connect to this computer again? It can use the projects and chats here and run commands, like you.`, "Allow again"))) return;
      setNote((await api.machineAllow(m.id)).note);
    });
  return (
    <div className="setting-row machine-row" style={{ alignItems: "flex-start" }}>
      <span className={`dot ${on ? "acc" : ""}`} style={{ marginTop: 6 }} aria-hidden />
      <div className="grow" style={{ minWidth: 0 }}>
        <div style={{ fontWeight: 500 }}>{m.name}</div>
        <div className="small-text faint">
          {[machineState(m), m.os, m.version ? `Pons ${m.version}` : null,
            !m.this && m.repos.length ? `${m.repos.length} project${m.repos.length === 1 ? "" : "s"}` : null].filter(Boolean).join(" · ")}
        </div>
        {!on && m.error && <div className="small-text faint">{m.error}</div>}
        {m.removed && <div className="small-text faint">You removed it, so it and this computer can't use each other.</div>}
        {note && <div className="small-text faint">Allowed here, but {note}.</div>}
        <ErrorBox error={action.error} />
      </div>
      {m.removed && <button className="btn small" disabled={!!action.busy} onClick={() => void allow()}>Allow again</button>}
    </div>
  );
}

export function MachinesSection() {
  const devices = usePoll(() => api.devices(), [], 10000);
  const repos = usePoll(() => api.repos(), [], 0);
  const [adding, setAdding] = useState<"ssh" | "tailscale" | null>(null);
  const action = useAction();
  const list = devices.data?.devices ?? [];
  const reload = () => void devices.reload();

  return (
    <div className="card machines" style={{ marginBottom: 16 }}>
      <div className="card-head">
        <span className="grow">Machines</span>
        <span className="faint" style={{ fontWeight: 400 }}>where checks can run</span>
        <button className="btn ghost small" disabled={!!action.busy}
          onClick={() => void action.run("probe", async () => { await api.devices(true); reload(); })}>
          {action.busy === "probe" ? "Checking…" : "Check now"}
        </button>
        <button className="btn ghost small" onClick={() => setAdding(adding === "tailscale" ? null : "tailscale")}>
          {adding === "tailscale" ? "Cancel" : "Pair over Tailscale"}
        </button>
        <button className="btn small" onClick={() => setAdding(adding === "ssh" ? null : "ssh")}>
          {adding === "ssh" ? "Cancel" : "Add over SSH"}
        </button>
      </div>
      {adding === "ssh" && <AddSsh onDone={() => { setAdding(null); reload(); }} />}
      {adding === "tailscale" && <PairTailscale onDone={() => { setAdding(null); reload(); }} />}
      <ErrorBox error={devices.error ?? action.error} />
      {!devices.data && !devices.error && <div className="card-body"><Spinner /></div>}
      {devices.data && list.length === 0 && !adding && (
        <div className="card-body faint">
          No machines yet. Add a Mac, Linux box or Windows laptop you reach with <code>ssh</code>, or pair one running Pons
          on your tailnet. Then choose below which repos run their checks there.
        </div>
      )}
      {list.map((d) => <MachineRow key={d.name} device={d} onChanged={reload} />)}
      {list.length > 0 && <Routing devices={list} repos={repos.data ?? []} routes={devices.data?.routes ?? {}} onChanged={reload} />}
      {(devices.data?.joined ?? []).map((h) => (
        <div className="card-body small-text faint" key={h.url}>
          This machine runs checks for {h.host} ({h.url}).
        </div>
      ))}
    </div>
  );
}

function summary(d: DeviceView): string {
  const parts = [d.info.os, d.info.arch];
  if (d.info.cpus) parts.push(`${d.info.cpus} cores`);
  if (d.info.memory_bytes) parts.push(`${Math.round(d.info.memory_bytes / GB)} GB`);
  return parts.filter(Boolean).join(" · ");
}

function MachineRow({ device: d, onChanged }: { device: DeviceView; onChanged: () => void }) {
  const action = useAction();
  const [renaming, setRenaming] = useState<string | null>(null);
  const [label, setLabel] = useState("");
  const auto = d.labels.filter((l) => !d.owner_labels.includes(l));

  const remove = () =>
    action.run("remove", async () => {
      const ok = await confirmDialog(
        `Remove ${d.name}? Checks routed to it run here instead.` +
          (d.connection === "ponsd" ? " It is also told to revoke this host's token." : " Nothing on the machine is changed."),
        "Remove",
      );
      if (!ok) return;
      await api.deviceRemove(d.name);
      onChanged();
    });
  const rename = () =>
    action.run("rename", async () => {
      const to = (renaming ?? "").trim();
      if (!to || to === d.name) return setRenaming(null);
      await api.deviceRename(d.name, to);
      setRenaming(null);
      onChanged();
    });
  const addLabel = () =>
    action.run("label", async () => {
      const l = label.trim();
      if (!l) return;
      await api.deviceLabel(d.name, [l], []);
      setLabel("");
      onChanged();
    });
  const removeLabel = (l: string) =>
    action.run("label", async () => {
      await api.deviceLabel(d.name, [], [l]);
      onChanged();
    });

  const run = d.last_run;
  return (
    <div className="setting-row machine-row" style={{ alignItems: "flex-start" }}>
      <span className={`dot ${d.online ? "acc" : ""}`} style={{ marginTop: 6 }} title={d.online ? "Online" : d.error ?? "Offline"} />
      <div className="grow" style={{ minWidth: 0 }}>
        <div className="row" style={{ gap: 8 }}>
          {renaming === null ? (
            <span style={{ fontWeight: 500 }}>{d.name}</span>
          ) : (
            <input className="input small" autoFocus value={renaming} style={{ width: 160 }}
              onChange={(e) => setRenaming(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Enter") void rename(); if (e.key === "Escape") setRenaming(null); }} />
          )}
          <span className="faint mono small-text ellipsis">
            {d.connection === "ssh" ? `ssh ${d.ssh}` : d.url}
          </span>
        </div>
        <div className="small-text faint">
          {d.online ? "Online" : d.last_seen ? `Offline, seen ${timeAgo(d.last_seen)}` : "Offline"}
          {summary(d) && ` · ${summary(d)}`}
          {d.connection === "ponsd" ? " · paired over Tailscale" : " · over SSH"}
        </div>
        {!d.online && d.error && <div className="small-text faint ellipsis" title={d.error}>{d.error}</div>}
        <div className="row wrap" style={{ gap: 4, marginTop: 6 }}>
          {auto.map((l) => <span className="chip" key={l}>{l}</span>)}
          {d.owner_labels.map((l) => (
            <span className="chip acc" key={l}>
              {l}{" "}
              <button className="btn ghost small" title={`Remove label ${l}`} disabled={!!action.busy} onClick={() => void removeLabel(l)}>×</button>
            </span>
          ))}
          <input className="input small" style={{ width: 110 }} placeholder="add label" value={label}
            onChange={(e) => setLabel(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void addLabel(); }} />
        </div>
        {run && (
          <div className="small-text" style={{ marginTop: 6 }}>
            <span style={run.state === "running" ? { color: "var(--acc-text)" } : undefined}>
              {run.state === "running" ? "Running checks" : `Last run ${run.state}`}
            </span>
            <span className="faint">
              {" "}· {run.repo.split("/").pop()} › {run.lane} · {run.summary} · {timeAgo(run.finished_at ?? run.started_at)}
            </span>
          </div>
        )}
        <ErrorBox error={action.error} />
      </div>
      <div className="row" style={{ gap: 10 }}>
        {renaming === null ? (
          <button className="btn ghost small" onClick={() => setRenaming(d.name)}>Rename</button>
        ) : (
          <button className="btn ghost small" disabled={!!action.busy} onClick={() => void rename()}>Save</button>
        )}
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void remove()}>Remove</button>
      </div>
    </div>
  );
}

function AddSsh({ onDone }: { onDone: () => void }) {
  const [target, setTarget] = useState("");
  const [name, setName] = useState("");
  const action = useAction();
  const add = () =>
    action.run("add", async () => {
      if (!target.trim()) throw "Enter an ssh target: an alias from ~/.ssh/config or user@host[:port].";
      await api.deviceAddSsh(target.trim(), name.trim() || null);
      onDone();
    });
  return (
    <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="small-text faint">
        Pons connects with your own <code>ssh</code> setup (keys, agent, <code>~/.ssh/config</code>) and never asks for or
        stores a password. Run <code>ssh {target.trim() || "<target>"}</code> once in a terminal first so its host key is
        known. The machine needs <code>git</code>; macOS, Linux and Windows (OpenSSH server) work.
      </div>
      <div className="row wrap" style={{ gap: 10 }}>
        <label className="field grow">
          <span>SSH target</span>
          <input className="input mono" value={target} placeholder="studio-alias or me@192.168.1.20:22" autoFocus
            onChange={(e) => setTarget(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void add(); }} />
        </label>
        <label className="field" style={{ width: 180 }}>
          <span>Name (optional)</span>
          <input className="input" value={name} placeholder="its hostname" onChange={(e) => setName(e.target.value)} />
        </label>
      </div>
      <div className="row">
        <button className="btn small" disabled={!!action.busy} onClick={() => void add()}>
          {action.busy && <Spinner />} {action.busy ? "Connecting…" : "Connect and add"}
        </button>
      </div>
      <ErrorBox error={action.error} />
    </div>
  );
}

function PairTailscale({ onDone }: { onDone: () => void }) {
  const [code, setCode] = useState<DeviceJoinCode | null>(null);
  const [url, setUrl] = useState("");
  const action = useAction();
  const make = () =>
    action.run("code", async () => {
      setCode(await api.deviceCode(url.trim() || null));
    });
  return (
    <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="small-text faint">
        For a machine running Pons on your tailnet: on it, sign in to Tailscale and run{" "}
        <code>pons daemon serve-remote --tailscale</code>, then the command below. The code works once, for ten minutes.
      </div>
      {!code && (
        <div className="row wrap" style={{ gap: 10, alignItems: "flex-end" }}>
          <label className="field grow">
            <span>This host's address (optional)</span>
            <input className="input mono" value={url} placeholder="from Remote access (Tailscale)" onChange={(e) => setUrl(e.target.value)} />
          </label>
          <button className="btn small" disabled={!!action.busy} onClick={() => void make()}>
            {action.busy && <Spinner />} Make join code
          </button>
        </div>
      )}
      {code && (
        <div className="row" style={{ gap: 16, alignItems: "flex-start" }}>
          <div className="pair-qr" style={{ width: 140, height: 140 }} dangerouslySetInnerHTML={{ __html: code.qr_svg }} />
          <div className="grow" style={{ minWidth: 0 }}>
            <div className="small-text faint">On the new machine:</div>
            <pre className="mono small-text" style={{ whiteSpace: "pre-wrap", wordBreak: "break-all", userSelect: "all" }}>{code.command}</pre>
            <div className="small-text faint">Expires {new Date(code.expires_at * 1000).toLocaleTimeString()}.</div>
            <div className="row" style={{ gap: 10, marginTop: 8 }}>
              <button className="btn small" onClick={() => void navigator.clipboard?.writeText(code.command)}>Copy command</button>
              <button className="btn ghost small" onClick={onDone}>Done</button>
            </div>
          </div>
        </div>
      )}
      <ErrorBox error={action.error} />
    </div>
  );
}

/** Where each repo's checks run: ordered targets, first online wins, else this machine. */
function Routing({ devices, repos, routes, onChanged }: {
  devices: DeviceView[];
  repos: RepoEntry[];
  routes: Record<string, { checks?: string[] }>;
  onChanged: () => void;
}) {
  const [editing, setEditing] = useState<string | null>(null);
  const [text, setText] = useState("");
  const action = useAction();
  const save = (repo: string, clear = false) =>
    action.run(repo, async () => {
      const targets = text.split(/[\s,>]+/).map((t) => t.trim()).filter(Boolean);
      await api.deviceRoute(repo, clear || targets.length === 0 ? null : targets, clear || targets.length === 0);
      setEditing(null);
      onChanged();
    });
  const hint = `e.g. ${devices[0]?.name ?? "studio"}, label:macos`;
  return (
    <>
      <div className="card-head" style={{ borderTop: "1px solid var(--border)" }}>
        <span className="grow">Where checks run</span>
        <span className="faint" style={{ fontWeight: 400 }}>first online machine, else here</span>
      </div>
      {repos.map((r) => {
        const rule = routes[r.path]?.checks ?? [];
        return (
          <div className="setting-row" key={r.path}>
            <div className="grow" style={{ minWidth: 0 }}>
              <div>{r.name}</div>
              {editing === r.path ? (
                <input className="input mono small" autoFocus value={text} placeholder={hint} style={{ width: "100%", marginTop: 4 }}
                  onChange={(e) => setText(e.target.value)}
                  onKeyDown={(e) => { if (e.key === "Enter") void save(r.path); if (e.key === "Escape") setEditing(null); }} />
              ) : (
                <div className="small-text faint">{rule.length ? rule.join(" › ") + " › this machine" : "This machine"}</div>
              )}
            </div>
            {editing === r.path ? (
              <div className="row" style={{ gap: 10 }}>
                <button className="btn small" disabled={!!action.busy} onClick={() => void save(r.path)}>Save</button>
                <button className="btn ghost small" onClick={() => setEditing(null)}>Cancel</button>
              </div>
            ) : (
              <div className="row" style={{ gap: 10 }}>
                {rule.length > 0 && <button className="btn ghost small" disabled={!!action.busy} onClick={() => void save(r.path, true)}>Run here</button>}
                <button className="btn ghost small" onClick={() => { setText(rule.join(", ")); setEditing(r.path); }}>Change</button>
              </div>
            )}
          </div>
        );
      })}
      <ErrorBox error={action.error} />
    </>
  );
}
