// Secrets broker: names, scopes, grants and stale runs. Values go into the
// keychain once (a password field, cleared right after) and are never shown.

import { useState } from "react";
import { api, timeAgo, type RepoEntry, type SecretInfo } from "../api";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";

const GRANT_EXAMPLES = ["agent:claude", "agent:codex", "all-agents", "lane:<name>"];

export function SecretsSection() {
  const repos = usePoll(() => api.repos(), [], 0);
  const secrets = usePoll(() => api.secrets(null), [], 15000);
  const [adding, setAdding] = useState(false);
  const list = secrets.data ?? [];

  return (
    <div className="card" style={{ marginBottom: 16 }}>
      <div className="card-head">
        <span className="grow">Secrets</span>
        <span className="faint" style={{ fontWeight: 400 }}>in your keychain · values are never shown</span>
        <button className="btn small" onClick={() => setAdding(!adding)}>{adding ? "Cancel" : "Add secret"}</button>
      </div>
      {adding && <SecretForm repos={repos.data ?? []} onDone={() => { setAdding(false); void secrets.reload(); }} />}
      {(secrets.error || !secrets.data || list.length === 0) && <div className="card-body" style={{ paddingTop: 4, paddingBottom: 4 }}>
        <ErrorBox error={secrets.error} />
        {!secrets.data && !secrets.error && <div style={{ padding: 8 }}><Spinner /></div>}
        {secrets.data && list.length === 0 && (
          <div className="faint" style={{ padding: "8px 0" }}>
            No secrets yet. Agents Pons starts get the ones you grant them as environment variables; values never land in a lane, log or transcript.
          </div>
        )}
      </div>}
      {list.map((s) => <SecretRow key={s.name} secret={s} onChanged={() => void secrets.reload()} />)}
    </div>
  );
}

function scopeLabel(s: SecretInfo): string {
  if (s.global) return "everywhere";
  return (s.repos ?? []).map((r) => r.split("/").pop()).join(", ") || "nowhere";
}

function SecretRow({ secret: s, onChanged }: { secret: SecretInfo; onChanged: () => void }) {
  const action = useAction();
  const [grant, setGrant] = useState("");
  const [rotating, setRotating] = useState(false);
  const grants = s.grants ?? [];

  const doGrant = async () => {
    const to = grant.trim();
    if (!to) return;
    const ok = await confirmDialog(
      `Grant ${s.name} to ${to}?\n\nAgents matching it will get the value in their environment from their next run. ` +
        "Only grant secrets to agents you trust with them.",
      "Grant",
    );
    if (!ok) return;
    void action.run("grant", async () => { await api.secretGrant(s.name, to); setGrant(""); onChanged(); });
  };
  const doRevoke = (from: string) =>
    action.run(`revoke:${from}`, async () => { await api.secretRevoke(s.name, from); onChanged(); });
  const doRemove = async () => {
    if (!(await confirmDialog(`Delete ${s.name} from the keychain? Agents and checks that need it will stop getting it.`, "Delete"))) return;
    void action.run("remove", async () => { await api.secretRemove(s.name); onChanged(); });
  };

  return (
    <div className="secret-row">
      <div className="row" style={{ gap: 10 }}>
        <span className="mono" style={{ fontWeight: 600 }}>{s.name}</span>
        <span className="chip" title={(s.repos ?? []).join("\n") || undefined}>{scopeLabel(s)}</span>
        {s.in_scope === false && <span className="chip">not in this repo</span>}
        <span className="faint small-text">v{s.version} · {s.rotated_at ? `rotated ${timeAgo(s.rotated_at)}` : `set ${timeAgo(s.created_at)}`}</span>
        <span className="grow muted small-text ellipsis">{s.description}</span>
        <button className="btn ghost small" onClick={() => setRotating(!rotating)}>{rotating ? "Cancel" : "Rotate"}</button>
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void doRemove()}>Delete</button>
      </div>
      {s.stale_runs.length > 0 && (
        <div className="banner small-text" style={{ marginTop: 8 }}>
          <span className="status">!</span>
          <div>
            <b>{s.stale_runs.length} running {s.stale_runs.length === 1 ? "agent has" : "agents have"} an older version.</b> Restart to give them the new value.
            <ul>{s.stale_runs.map((r) => <li key={`${r.repo}/${r.lane}`}>{r.agent} in {r.repo.split("/").pop()}/{r.lane} (v{r.version}, pid {r.pid})</li>)}</ul>
          </div>
        </div>
      )}
      {rotating && <ValueInput label={`New value for ${s.name}`} submit="Rotate" onSubmit={async (v) => { await api.secretRotate(s.name, v); setRotating(false); onChanged(); }} />}
      <div className="row wrap" style={{ gap: 6, marginTop: 8 }}>
        <span className="faint small-text">Granted to</span>
        {grants.length === 0 && <span className="faint small-text">no agents (people always get secrets in scope)</span>}
        {grants.map((g) => (
          <span key={g} className="chip acc mono">
            {g}
            <span className="chip-x" title={`Revoke from ${g}`} onClick={() => void doRevoke(g)}>
              {action.busy === `revoke:${g}` ? "…" : "✕"}
            </span>
          </span>
        ))}
        <input className="input chip-input mono" style={{ width: 140 }} list="grant-examples" placeholder="+ grant to…" value={grant}
          onChange={(e) => setGrant(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void doGrant(); }} />
        {grant.trim() && <button className="btn primary small" disabled={!!action.busy} onClick={() => void doGrant()}>Grant…</button>}
        <datalist id="grant-examples">{GRANT_EXAMPLES.map((g) => <option key={g} value={g} />)}</datalist>
      </div>
      <ErrorBox error={action.error} />
    </div>
  );
}

/** A password field whose value is sent once and then cleared. */
function ValueInput({ label, submit, onSubmit }: { label: string; submit: string; onSubmit: (value: string) => Promise<void> }) {
  const [value, setValue] = useState("");
  const action = useAction();
  const go = () =>
    action.run("save", async () => {
      const v = value;
      setValue("");
      if (!v) throw "Enter a value.";
      await onSubmit(v);
    });
  return (
    <div className="row" style={{ marginTop: 8 }}>
      <input className="input mono grow" type="password" autoComplete="off" spellCheck={false} placeholder={label} value={value}
        onChange={(e) => setValue(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void go(); }} />
      <button className="btn primary small" disabled={!!action.busy} onClick={() => void go()}>{action.busy && <Spinner />} {submit}</button>
      <ErrorBox error={action.error} />
    </div>
  );
}

function SecretForm({ repos, onDone }: { repos: RepoEntry[]; onDone: () => void }) {
  const [name, setName] = useState("");
  const [scope, setScope] = useState<string>(repos[0]?.path ?? "global");
  const [description, setDescription] = useState("");
  return (
    <div className="card-body" style={{ borderBottom: "1px solid var(--border)", display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="row wrap" style={{ gap: 10 }}>
        <label className="field" style={{ width: 200 }}>
          <span>Name</span>
          <input className="input mono" autoFocus value={name} placeholder="STRIPE_KEY"
            onChange={(e) => setName(e.target.value.toUpperCase().replace(/[^A-Z0-9_]/g, "_"))} />
        </label>
        <label className="field" style={{ width: 180 }}>
          <span>Available in</span>
          <select className="select" value={scope} onChange={(e) => setScope(e.target.value)}>
            {repos.map((r) => <option key={r.path} value={r.path}>{r.name}</option>)}
            <option value="global">every repo</option>
          </select>
        </label>
        <label className="field grow">
          <span>Description <span className="faint">(optional)</span></span>
          <input className="input" value={description} onChange={(e) => setDescription(e.target.value)} />
        </label>
      </div>
      <ValueInput label="Value (stored in the keychain, never shown again)" submit="Save secret"
        onSubmit={async (value) => {
          if (!name.trim()) throw "Give the secret a name.";
          const global = scope === "global";
          await api.secretSet(name.trim(), value, global ? null : scope, global, description.trim() || null);
          onDone();
        }} />
    </div>
  );
}
