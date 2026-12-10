// MCP connections (L127 step 3): remote MCP servers whose tools the chats
// and agents of the repos you choose get, through Pons's own `pons` server.
// Add one by address (OAuth, or a bearer token kept as a Pons secret), sign
// in in the browser (ponsd does it: start → open the URL → poll), see
// whether it's connected, expired or unreachable, give repos access and
// remove it. Every action is the owner's, through the same pons-api calls
// `pons mcp-connection` makes. No token ever reaches this page: ponsd alone
// reads them, from the keychain.
//
// A project's chat shows the connections it gets, read-only, with a link
// here (ProjectConnections).

import { useEffect, useState } from "react";
import { api, errorText, type McpCheck, type McpConnection, type McpSignIn, type RepoEntry } from "../api";
import { isRemote } from "../machineRoute";
import {
  accessChips, authLabel, authValue, ConnectionChecks, connectionKey, connectionState, grantConfirm, grantOptions, nameProblem,
  needsSignIn, projectConnections, projectLine, removeConfirm, removedText, revokeAccess, runCheck, signInLabel, signInOutcome,
  signInTimedOut, suggestName, urlProblem, waitText,
} from "../mcpConnectionRules";
import type { AccessChip } from "../mcpConnectionRules";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";

/** The element Shared assets scrolls to for the "mcp-connections" section. */
export const MCP_CONNECTIONS_ID = "assets-mcp-connections";

const now = () => Math.floor(Date.now() / 1000);

export function McpConnectionsSection() {
  const repos = usePoll(() => api.repos(), [], 0);
  const list = usePoll(() => api.mcpConnections(null), [], 15000);
  const [adding, setAdding] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  // Checks by connection identity (not name: a connection removed and added
  // again under its name is another one); stale answers are dropped.
  const [checks] = useState(() => new ConnectionChecks());
  const [, rerender] = useState(0);
  const changedChecks = () => rerender((n) => n + 1);
  const local = (repos.data ?? []).filter((r) => !isRemote(r.path));
  const rows = list.data ?? [];

  const check = (c: McpConnection) =>
    runCheck(checks, c, api.mcpConnectionCheck, changedChecks, (err): McpCheck => ({ check: "error", error: errorText(err), checked_at: now() }));

  // Forget connections no longer listed (removed, or replaced under the same name), then ask each connected
  // server once, when it's first listed, so the page can say "unreachable".
  useEffect(() => {
    if (!list.data) return;
    if (checks.keepOnly(list.data.map(connectionKey))) changedChecks();
    for (const c of list.data) if (c.status === "ready" && checks.unchecked(connectionKey(c))) void check(c);
  }, [list.data]); // eslint-disable-line react-hooks/exhaustive-deps

  const changed = () => void list.reload();

  return (
    <div className="card" id={MCP_CONNECTIONS_ID} style={{ marginBottom: 16 }}>
      <div className="card-head">
        <span className="grow">MCP connections</span>
        <span className="faint" style={{ fontWeight: 400 }}>remote MCP servers · tokens stay in your keychain</span>
        <button className="btn small" onClick={() => setAdding(!adding)}>{adding ? "Cancel" : "Add server"}</button>
      </div>
      {adding && (
        <AddConnection
          onDone={(added) => {
            setAdding(false);
            setNote(
              added.auth === "oauth"
                ? `Added ${added.name}. Sign in, then give the repos that should use it access.`
                : `Added ${added.name}. Give the repos that should use it access.`,
            );
            changed();
          }}
        />
      )}
      {(note || list.error || !list.data || rows.length === 0) && (
        <div className="card-body" style={{ paddingTop: 4, paddingBottom: 4 }}>
          {note && <div className="small-text selectable" style={{ padding: "8px 0" }}>{note}</div>}
          <ErrorBox error={list.error} />
          {!list.data && !list.error && <div style={{ padding: 8 }}><Spinner /></div>}
          {list.data && rows.length === 0 && (
            <div className="faint" style={{ padding: "8px 0" }}>
              No MCP connections yet. Add a remote MCP server here and the chats and agents of the repos you choose get
              its tools through Pons, without Claude Code's own /mcp screen. Pons signs in and keeps the tokens; sessions
              never see them.
            </div>
          )}
        </div>
      )}
      {rows.map((c) => {
        const key = connectionKey(c);
        return (
          <ConnectionRow key={key} connection={c} repos={local} check={checks.result(key)} checking={checks.checking(key)}
            onCheck={() => void check(c)} onRemoved={() => { checks.forget(key); changedChecks(); }} onChanged={changed}
            onNote={setNote} />
        );
      })}
    </div>
  );
}

function StatusChip({ state }: { state: ReturnType<typeof connectionState> }) {
  return (
    <span className={`chip ${state.tone === "bad" || state.tone === "warn" ? "acc" : ""}`} title={state.detail ?? undefined}>
      {state.tone === "wait" ? <Spinner /> : <span className={`dot mcp-dot ${state.tone}`} />}
      {state.label}
    </span>
  );
}

function ConnectionRow({ connection: c, repos, check, checking, onCheck, onRemoved, onChanged, onNote }: {
  connection: McpConnection;
  repos: RepoEntry[];
  check: McpCheck | null;
  checking: boolean;
  onCheck: () => void;
  /** It was removed: forget its check, and drop one under way. */
  onRemoved: () => void;
  onChanged: () => void;
  onNote: (note: string) => void;
}) {
  const action = useAction();
  const [signIn, setSignIn] = useState<McpSignIn | null>(null);
  const [outcome, setOutcome] = useState<{ ok: boolean; text: string } | null>(null);
  const [, tick] = useState(0);
  const state = connectionState(c, check, signIn);
  const signInText = signInLabel(c);

  // A sign-in already waiting (started from the CLI, or before the page was opened): follow it.
  useEffect(() => {
    if (c.auth !== "oauth") return;
    void api.mcpConnectionSignInStatus(c.name).then((p) => { if (p.sign_in === "pending") setSignIn(p); }).catch(() => {});
  }, [c.name, c.auth]);

  // While waiting for the browser, ask ponsd every second until it's connected or failed.
  useEffect(() => {
    if (signIn?.sign_in !== "pending") return;
    const id = window.setInterval(async () => {
      tick((n) => n + 1);
      try {
        const p = await api.mcpConnectionSignInStatus(c.name);
        if (p.sign_in === "pending" && !signInTimedOut(p, now())) return;
        setSignIn(null);
        setOutcome(signInOutcome(p.sign_in === "pending" ? { ...p, sign_in: "none" } : p));
        onChanged();
        if (p.sign_in === "connected") onCheck();
      } catch (err) {
        setSignIn(null);
        setOutcome({ ok: false, text: errorText(err) });
      }
    }, 1000);
    return () => window.clearInterval(id);
  }, [signIn?.sign_in, signIn?.url]); // eslint-disable-line react-hooks/exhaustive-deps

  const startSignIn = () =>
    action.run("sign-in", async () => {
      setOutcome(null);
      const started = await api.mcpConnectionSignIn(c.name);
      setSignIn(started);
      if (started.url) await api.openUrl(started.url);
    });

  const remove = async () => {
    if (!(await confirmDialog(removeConfirm(c), "Remove"))) return;
    void action.run("remove", async () => {
      const removed = await api.mcpConnectionRemove(c.name);
      onRemoved();
      onNote(removedText(c.name, removed));
      onChanged();
    });
  };

  const options = grantOptions(c, repos);
  const grant = async (value: string) => {
    const option = options.find((o) => o.value === value);
    if (!option || !(await confirmDialog(grantConfirm(c.name, option), "Give access"))) return;
    void action.run("grant", async () => { await api.mcpConnectionGrant(c.name, option.repo, option.all); onChanged(); });
  };
  // Asks first, like giving access: every repo's is the widest thing to take away.
  const revoke = (chip: AccessChip) =>
    revokeAccess(c.name, chip, confirmDialog, (repo, all) =>
      action.run(`revoke:${chip.key}`, async () => { await api.mcpConnectionRevoke(c.name, repo, all); onChanged(); }));

  const chips = accessChips(c, repos);
  const primary = needsSignIn(c, check);
  return (
    <div className="secret-row">
      <div className="row" style={{ gap: 10 }}>
        <span className="mono" style={{ fontWeight: 600 }}>{c.name}</span>
        <StatusChip state={state} />
        <span className="chip" title={c.auth === "oauth" ? (c.oauth ? `Signed in with ${c.oauth.issuer}` : "Signs in in your browser") : "A bearer token kept as this Pons secret"}>
          {authLabel(c.auth)}
        </span>
        <span className="grow faint small-text ellipsis selectable" title={c.url}>{c.url}</span>
        {signIn?.sign_in === "pending" && signIn.url && (
          <button className="btn ghost small" onClick={() => void api.openUrl(signIn.url!)}>Open again</button>
        )}
        {signInText && signIn?.sign_in !== "pending" && (
          <button className={`btn small ${primary ? "primary" : "ghost"}`} disabled={!!action.busy} onClick={() => void startSignIn()}>
            {action.busy === "sign-in" && <Spinner />} {signInText}
          </button>
        )}
        {c.status === "ready" && (
          <button className="btn ghost small" disabled={checking} title="Ask its server whether it answers, and how many tools it offers" onClick={onCheck}>
            {checking && <Spinner />} Check
          </button>
        )}
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void remove()}>Remove</button>
      </div>
      {signIn?.sign_in === "pending" && <div className="faint small-text" style={{ marginTop: 6 }}>{waitText(signIn, now())}</div>}
      {outcome?.ok && <div className="small-text muted" style={{ marginTop: 6 }}>{outcome.text}</div>}
      <ErrorBox error={outcome && !outcome.ok ? outcome.text : null} />
      {!outcome && signIn?.sign_in !== "pending" && state.detail && state.tone !== "ok" && (
        <div className="faint small-text selectable" style={{ marginTop: 6 }}>{state.detail}</div>
      )}
      <div className="row wrap" style={{ gap: 6, marginTop: 8 }}>
        <span className="faint small-text">Used by</span>
        {chips.length === 0 && <span className="faint small-text">no repos yet</span>}
        {chips.map((chip) => (
          <span key={chip.key} className="chip acc" title={chip.title}>
            {chip.label}
            <span className="chip-x" title={`Take ${chip.label}'s access away`} onClick={() => { if (!action.busy) void revoke(chip); }}>
              {action.busy === `revoke:${chip.key}` ? "…" : "✕"}
            </span>
          </span>
        ))}
        {options.length > 0 && (
          <select className="select chip-input" style={{ width: 150 }} value="" disabled={!!action.busy}
            onChange={(e) => void grant(e.target.value)}>
            <option value="" disabled>+ give access to…</option>
            {options.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
          </select>
        )}
      </div>
      <ErrorBox error={action.error} />
    </div>
  );
}

function AddConnection({ onDone }: { onDone: (added: McpConnection) => void }) {
  const secrets = usePoll(() => api.secrets(null), [], 0);
  const [url, setUrl] = useState("");
  const [name, setName] = useState("");
  const [named, setNamed] = useState(false);
  const [kind, setKind] = useState<"oauth" | "secret">("oauth");
  const [secret, setSecret] = useState("");
  const action = useAction();
  const shownName = named ? name : suggestName(url);
  const problem = urlProblem(url) ?? nameProblem(shownName);
  const auth = authValue(kind, secret);
  const names = (secrets.data ?? []).map((s) => s.name);

  const add = () =>
    action.run("add", async () => {
      if (!url.trim()) throw "Give the server's https:// address.";
      if (!shownName) throw "Give the connection a name.";
      if (problem) throw problem;
      if (!auth) throw "Pick the secret that holds the bearer token.";
      onDone(await api.mcpConnectionAdd(shownName, url.trim(), auth));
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
            onChange={(e) => { setNamed(true); setName(e.target.value.toLowerCase().replace(/[^a-z0-9-]/g, "-")); }} />
        </label>
      </div>
      <div className="row wrap" style={{ gap: 10 }}>
        <label className="field" style={{ width: 220 }}>
          <span>Signs in with</span>
          <select className="select" value={kind} onChange={(e) => setKind(e.target.value as "oauth" | "secret")}>
            <option value="oauth">OAuth, in the browser</option>
            <option value="secret">A bearer token (a Pons secret)</option>
          </select>
        </label>
        {kind === "secret" && (
          <label className="field" style={{ width: 220 }}>
            <span>Secret</span>
            <select className="select mono" value={secret} onChange={(e) => setSecret(e.target.value)}>
              <option value="" disabled>{names.length ? "Pick a secret" : "No secrets yet"}</option>
              {names.map((n) => <option key={n} value={n}>{n}</option>)}
            </select>
          </label>
        )}
        <span className="grow" />
        <button className="btn primary small" style={{ alignSelf: "flex-end" }} disabled={!!action.busy} onClick={() => void add()}>
          {action.busy && <Spinner />} Add
        </button>
      </div>
      <div className="faint small-text">
        {kind === "oauth"
          ? "After adding, Sign in opens your browser. The server must support OAuth sign-in with dynamic registration; if it takes a fixed token instead, keep that as a Pons secret and pick a bearer token."
          : names.length
            ? "The token is the secret's value, read by ponsd when it calls the server. Chats and agents never see it."
            : "Add the token under Secrets above first; this page never takes a token itself."}
        {" "}No repo may use it until you give one access.
      </div>
      {problem && (url || named) && <div className="small-text muted">{problem}</div>}
      <ErrorBox error={action.error} />
    </div>
  );
}

/**
 * For a project's chat: the MCP connections its chats and agents get,
 * read-only, linking to Shared assets › MCP connections. Nothing when it
 * gets none, or when the project is on another computer (its connections
 * are that computer's).
 */
export function ProjectConnections({ repo, general, open }: { repo: string; general: boolean; open: () => void }) {
  const remote = isRemote(repo);
  const list = usePoll(() => (remote ? Promise.resolve([] as McpConnection[]) : api.mcpConnections(general ? null : repo)), [repo], 60_000);
  const rows = projectConnections(list.data ?? [], general);
  if (remote || rows.length === 0) return null;
  const off = rows.filter((r) => !r.ready).length;
  return (
    <button className="btn ghost small" title={`${projectLine(rows)}\n\nThis project's chats and agents get these servers' tools through Pons. Change them in Shared assets › MCP connections.`}
      onClick={open}>
      MCP: {rows.length} connection{rows.length === 1 ? "" : "s"}{off ? ` (${off} need${off === 1 ? "s" : ""} you)` : ""}
    </button>
  );
}
