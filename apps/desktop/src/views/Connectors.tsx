// Connectors (L143): the MCP servers your Claude Code and Codex use, from
// their own configs, with whether each is connected or needs you to sign
// in. Sign in runs the CLI's own `mcp login` in ponsd: the CLI opens your
// browser, takes the callback and keeps the tokens where it reads them.
// This page (and Pons) never sees a URL, code or token from it, only how it
// ended. Add by URL and Remove change the CLIs' config, through `claude mcp
// add|remove` and `codex mcp add|remove`.
//
// Lives in Shared assets, next to MCP connections (Pons's own pass-through
// servers, L127): these are the CLIs'.

import { useEffect, useRef, useState } from "react";
import { api, errorText, type Connector, type ConnectorClient, type ConnectorList } from "../api";
import {
  anyRunning, CLIENT_LABEL, endedSignIn, groupConnectors, nameProblem, removeConfirm, runningSignIn, scopeLabel, serverRef, signInOutcome,
  signOutConfirm, statusChip, suggestName, urlProblem, type ConnectorGroup, type Tone,
} from "../connectorRules";
import { confirmDialog, ErrorBox, Spinner, useAction } from "../ui";

/** The element Shared assets scrolls to for the "connectors" section. */
export const CONNECTORS_ID = "assets-connectors";

/** The list, polled: every 2 s while a sign-in waits for the browser, else every 20 s. */
function useConnectors() {
  const [data, setData] = useState<ConnectorList | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const asked = useRef(0);
  const load = async (refresh = false) => {
    const mine = ++asked.current;
    if (refresh) setRefreshing(true);
    try {
      const list = await api.connectors(refresh);
      if (mine === asked.current) { setData(list); setError(null); }
    } catch (err) {
      if (mine === asked.current) setError(errorText(err));
    } finally {
      if (refresh) setRefreshing(false);
    }
  };
  const running = anyRunning(data);
  useEffect(() => {
    void load();
    const id = window.setInterval(() => void load(), running ? 2000 : 20000);
    return () => window.clearInterval(id);
  }, [running]); // eslint-disable-line react-hooks/exhaustive-deps
  return { data, error, refreshing, load };
}

export function ConnectorsSection() {
  const list = useConnectors();
  const [adding, setAdding] = useState(false);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  const checkedOnce = useRef(false);
  // Never checked: check once, so the page doesn't only say "Not checked".
  useEffect(() => {
    if (list.data && !list.data.checked_at && !checkedOnce.current && list.data.connectors.length > 0) {
      checkedOnce.current = true;
      void list.load(true);
    }
  }, [list.data]); // eslint-disable-line react-hooks/exhaustive-deps
  const groups = groupConnectors(list.data);
  const missing = (list.data?.clients ?? []).filter((c) => !c.installed);
  const installed = (list.data?.clients ?? []).filter((c) => c.installed).map((c) => c.client);

  return (
    <div className="card" id={CONNECTORS_ID} style={{ marginBottom: 16 }}>
      <div className="card-head">
        <span className="grow">Connectors</span>
        <span className="faint" style={{ fontWeight: 400 }}>Claude Code and Codex MCP servers · tokens stay with each CLI</span>
        <button className="btn ghost small" disabled={list.refreshing} onClick={() => void list.load(true)}
          title="Check every server now with the CLIs' own mcp list (a few seconds)">
          {list.refreshing && <Spinner />} Check now
        </button>
        <button className="btn small" disabled={installed.length === 0} onClick={() => setAdding(!adding)}>
          {adding ? "Cancel" : "Add by URL"}
        </button>
      </div>
      {adding && (
        <AddConnector clients={installed} onDone={(text) => { setAdding(false); setNote({ ok: true, text }); void list.load(); }} />
      )}
      {(note || list.error || !list.data || groups.length === 0 || missing.length > 0 || (list.data?.errors ?? []).length > 0) && (
        <div className="card-body" style={{ paddingTop: 4, paddingBottom: 4 }}>
          {note && <div className={`small-text selectable ${note.ok ? "" : "muted"}`} style={{ padding: "8px 0" }}>{note.text}</div>}
          <ErrorBox error={list.error} />
          {(list.data?.errors ?? []).map((e) => <div key={e} className="faint small-text" style={{ padding: "4px 0" }}>{e}</div>)}
          {missing.length > 0 && list.data && (
            <div className="faint small-text" style={{ padding: "4px 0" }}>
              {missing.map((c) => c.label).join(" and ")} {missing.length === 1 ? "isn't" : "aren't"} installed on this computer.
            </div>
          )}
          {!list.data && !list.error && <div style={{ padding: 8 }}><Spinner /></div>}
          {list.data && groups.length === 0 && (
            <div className="faint" style={{ padding: "8px 0" }}>
              Neither Claude Code nor Codex has an MCP server yet. Add one by its address; when it needs a sign-in, Sign in
              opens your browser, no terminal or /mcp needed.
            </div>
          )}
        </div>
      )}
      {groups.map((g) => (
        <ConnectorRow key={g.key} group={g} list={list.data} onChanged={() => void list.load()} onNote={setNote} />
      ))}
    </div>
  );
}

function Dot({ tone }: { tone: Tone }) {
  if (tone === "wait") return <Spinner />;
  return <span className={`dot mcp-dot ${tone === "idle" ? "" : tone}`} />;
}

function ConnectorRow({ group: g, list, onChanged, onNote }: {
  group: ConnectorGroup;
  list: ConnectorList | null;
  onChanged: () => void;
  onNote: (note: { ok: boolean; text: string }) => void;
}) {
  const action = useAction();
  const removable = g.entries.filter((e) => e.can_remove).map((e) => e.client);
  const remove = async () => {
    if (!(await confirmDialog(removeConfirm(g.name, removable), "Remove"))) return;
    void action.run("remove", async () => {
      // One CLI, or every CLI that has it here.
      const client = removable.length === 1 ? removable[0] : null;
      // The row's scope and project: never another server by that name.
      const changed = await api.connectorRemove(g.name, client, g.scope, g.project);
      const failed = changed.results.filter((r) => !r.ok);
      onNote(failed.length
        ? { ok: false, text: failed.map((r) => r.error).join("\n") }
        : { ok: true, text: `Removed ${g.name}.` });
      onChanged();
    });
  };
  return (
    <div className="secret-row">
      <div className="row" style={{ gap: 10 }}>
        <span className="mono" style={{ fontWeight: 600 }}>{g.name}</span>
        <span className="chip" title={g.project ?? undefined}>{scopeLabel(g)}</span>
        <span className="grow faint small-text ellipsis selectable" title={g.url ?? undefined}>
          {g.url ?? g.entries.find((e) => e.command)?.command ?? ""}
        </span>
        {removable.length > 0 && (
          <button className="btn ghost small" disabled={!!action.busy} onClick={() => void remove()}>
            {action.busy === "remove" && <Spinner />} Remove
          </button>
        )}
      </div>
      {g.entries.map((c) => <ClientLine key={c.client} connector={c} list={list} onChanged={onChanged} />)}
      <ErrorBox error={action.error} />
    </div>
  );
}

/** One CLI's view of a server: its status, and Sign in / Sign out / Cancel. */
function ClientLine({ connector: c, list, onChanged }: { connector: Connector; list: ConnectorList | null; onChanged: () => void }) {
  const action = useAction();
  // This row's server: its CLI, scope and project.
  const server = serverRef(c);
  const running = runningSignIn(list, c.name, server);
  const [since, setSince] = useState<number | null>(null);
  const ended = since === null ? undefined : endedSignIn(list, c.name, server, since);
  const outcome = ended ? signInOutcome(ended) : null;
  const chip = statusChip(c, running);
  const signIn = () =>
    action.run("sign-in", async () => {
      setSince(Date.now());
      await api.connectorSignIn(c.name, server);
      onChanged();
    });
  const cancel = () => action.run("cancel", async () => { await api.connectorSignInCancel(c.name, server); onChanged(); });
  const signOut = async () => {
    if (!(await confirmDialog(signOutConfirm(c.name, c.client), "Sign out"))) return;
    void action.run("sign-out", async () => {
      const changed = await api.connectorSignOut(c.name, server);
      const failed = changed.results.find((r) => !r.ok);
      if (failed) throw failed.error ?? "Signing out didn't work.";
      onChanged();
    });
  };
  return (
    <div className="row small-text" style={{ gap: 10, marginTop: 6, paddingLeft: 2 }}>
      <span className="chip" style={{ minWidth: 92, justifyContent: "center" }}>{CLIENT_LABEL[c.client]}</span>
      <span className="row" style={{ gap: 6 }} title={c.checked_at ? `Checked ${new Date(c.checked_at).toLocaleString()}` : undefined}>
        <Dot tone={chip.tone} /> {chip.label}
      </span>
      <span className="faint">{c.transport}</span>
      <span className="grow faint ellipsis">
        {running ? "Finish in your browser." : outcome ? outcome.text : ""}
      </span>
      {running ? (
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void cancel()}>
          {action.busy === "cancel" && <Spinner />} Cancel
        </button>
      ) : c.can_sign_in && (
        <>
          {c.status === "connected" && (
            <button className="btn ghost small" disabled={!!action.busy} onClick={() => void signOut()}>
              {action.busy === "sign-out" && <Spinner />} Sign out
            </button>
          )}
          <button className={`btn small ${c.status === "needs_sign_in" ? "primary" : "ghost"}`} disabled={!!action.busy}
            onClick={() => void signIn()} title="Opens your browser: the CLI signs in and keeps the tokens itself">
            {action.busy === "sign-in" && <Spinner />} {c.status === "connected" ? "Sign in again" : "Sign in"}
          </button>
        </>
      )}
      <ErrorBox error={action.error} />
    </div>
  );
}

function AddConnector({ clients, onDone }: { clients: ConnectorClient[]; onDone: (note: string) => void }) {
  const [url, setUrl] = useState("");
  const [name, setName] = useState("");
  const [named, setNamed] = useState(false);
  const [chosen, setChosen] = useState<ConnectorClient[]>(clients);
  const action = useAction();
  const shownName = named ? name : suggestName(url);
  const problem = urlProblem(url) ?? nameProblem(shownName);
  const toggle = (c: ConnectorClient) => setChosen((now) => (now.includes(c) ? now.filter((x) => x !== c) : [...now, c]));
  const add = () =>
    action.run("add", async () => {
      if (problem) throw problem;
      if (chosen.length === 0) throw "Pick Claude Code, Codex or both.";
      const changed = await api.connectorAdd(shownName.trim(), url.trim(), chosen);
      const failed = changed.results.filter((r) => !r.ok);
      if (failed.length === changed.results.length) throw failed.map((r) => r.error).join("\n");
      const needs = changed.list.connectors.some((c) => c.name === changed.name && c.status === "needs_sign_in");
      onDone(
        (failed.length ? `${failed.map((r) => r.error).join("\n")}\n` : "") +
        `Added ${changed.name}.${needs ? " It needs a sign-in: click Sign in." : ""}`,
      );
    });
  return (
    <div className="card-body" style={{ borderBottom: "1px solid var(--border)", display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="row wrap" style={{ gap: 10 }}>
        <label className="field grow">
          <span>Server address</span>
          <input className="input mono" autoFocus spellCheck={false} placeholder="https://mcp.example.com/mcp" value={url}
            onChange={(e) => setUrl(e.target.value)} />
        </label>
        <label className="field" style={{ width: 180 }}>
          <span>Name</span>
          <input className="input mono" spellCheck={false} placeholder="docs" value={shownName}
            onChange={(e) => { setNamed(true); setName(e.target.value.replace(/[^A-Za-z0-9_-]/g, "-")); }} />
        </label>
      </div>
      <div className="row wrap" style={{ gap: 14 }}>
        {clients.map((c) => (
          <label key={c} className="row small-text" style={{ gap: 6 }}>
            <input type="checkbox" checked={chosen.includes(c)} onChange={() => toggle(c)} /> {CLIENT_LABEL[c]}
          </label>
        ))}
        <span className="grow" />
        <button className="btn primary small" disabled={!!action.busy} onClick={() => void add()}>
          {action.busy && <Spinner />} Add
        </button>
      </div>
      <div className="faint small-text">
        Added to your user config as a Streamable HTTP server.
        {chosen.includes("codex")
          ? " Adding to Codex may open your browser to sign in immediately. Add waits up to 30 seconds; if sign-in is still needed, use Check now, then Sign in on the saved server."
          : " If it needs a sign-in, click Sign in afterwards."}
      </div>
      {problem && (url || named) && <div className="small-text muted">{problem}</div>}
      <ErrorBox error={action.error} />
    </div>
  );
}
