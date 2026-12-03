// Settings › Git accounts (#97): several GitHub identities, one per repo.
// Tokens go to the keychain and never come back here. Sign in by GitHub's
// device flow (a code shown in a dialog), import a login `gh` already has,
// or paste a token. Each repo picks its account from its right-click menu
// ("Git account ▸"); repos without one use the default.

import { useEffect, useRef, useState } from "react";
import { api, type GitAccountView, type LoginStart } from "../api";
import { confirmDialog, ErrorBox, ExternalLink, Spinner, useAction, usePoll } from "../ui";
import { SettingsSection } from "./settingsSections";

export function GitAccountsCard() {
  const list = usePoll(() => api.accounts(), [], 0);
  const action = useAction();
  const [mode, setMode] = useState<null | "signin" | "import" | "token">(null);
  const accounts = list.data?.accounts ?? [];
  const reload = () => void list.reload();

  return (
    <SettingsSection
      id="git-accounts"
      actions={
        <>
          <button className="btn ghost small" onClick={() => setMode(mode === "import" ? null : "import")}>Import from gh</button>
          <button className="btn ghost small" onClick={() => setMode(mode === "token" ? null : "token")}>Paste a token</button>
          <button className="btn small" onClick={() => setMode("signin")}>Sign in with GitHub</button>
        </>
      }
    >
      {list.loading && !list.data && <div className="card-body"><Spinner /></div>}
      <ErrorBox error={list.error ?? action.error} />
      {mode === "import" && <ImportGh onDone={() => { setMode(null); reload(); }} />}
      {mode === "token" && <PasteToken onDone={() => { setMode(null); reload(); }} />}
      {mode === "signin" && (
        <SignInDialog deviceFlow={!!list.data?.device_flow} onClose={() => { setMode(null); reload(); }} />
      )}
      {list.data && accounts.length === 0 && (
        <div className="card-body small-text faint">
          No accounts: every repo uses your global git and gh setup. Add one to commit, push and open pull requests as
          a different GitHub user in some repos.
        </div>
      )}
      {accounts.map((a) => <AccountRow key={a.id} account={a} onChanged={reload} run={action.run} busy={action.busy} />)}
      <div className="card-body small-text faint">
        A repo uses its account for commit author and committer, fetch, push, pull requests and issue sync. Pons passes
        the token to each git or gh command it runs and never writes it to git config. Pick a repo's account from its
        right-click menu; <code>pons account</code> and the MCP tools change the same settings.
      </div>
    </SettingsSection>
  );
}

function AccountRow({ account: a, onChanged, run, busy }: {
  account: GitAccountView;
  onChanged: () => void;
  run: ReturnType<typeof useAction>["run"];
  busy: string | null;
}) {
  const remove = async () => {
    const ok = await confirmDialog(
      `Remove ${a.id}${a.login ? ` (@${a.login})` : ""}? Its token is deleted from the keychain. Repos using it fall back to the default.`,
      "Remove",
    );
    if (ok) void run(`rm:${a.id}`, async () => { await api.accountRemove(a.id); onChanged(); });
  };
  return (
    <div className="setting-row">
      <div className="grow">
        <div>
          <span style={{ fontWeight: 600 }}>{a.id}</span>
          {a.login && <span className="faint"> · @{a.login}{a.host !== "github.com" ? ` on ${a.host}` : ""}</span>}
          {a.default && <span className="chip" style={{ marginLeft: 8 }}>default</span>}
          {!a.has_token && <span className="chip" style={{ marginLeft: 8 }} title="Fetch and push use SSH or your global setup">no token</span>}
        </div>
        <div className="small-text faint">{a.name} &lt;{a.email}&gt;{a.label ? ` · ${a.label}` : ""}</div>
      </div>
      {!a.default && (
        <button className="btn ghost small" disabled={!!busy} onClick={() => void run(`default:${a.id}`, async () => { await api.accountDefault(a.id); onChanged(); })}>
          Make default
        </button>
      )}
      <button className="btn ghost small" disabled={!!busy} onClick={() => void remove()}>Remove</button>
    </div>
  );
}

function ImportGh({ onDone }: { onDone: () => void }) {
  const logins = usePoll(() => api.accountGhLogins(), [], 0);
  const action = useAction();
  return (
    <div className="card-body">
      {logins.loading && !logins.data && <Spinner />}
      <ErrorBox error={logins.error ?? action.error} />
      {logins.data && logins.data.length === 0 && (
        <div className="small-text faint">The GitHub CLI has no logins. Run <code>gh auth login</code> first, or sign in here instead.</div>
      )}
      <div className="row" style={{ gap: 8, flexWrap: "wrap" }}>
        {(logins.data ?? []).map((login) => (
          <button key={login} className="btn ghost small" disabled={!!action.busy}
            onClick={() => void action.run(login, async () => { await api.accountImportGh(login); onDone(); })}>
            {action.busy === login ? <Spinner /> : null} Import @{login}
          </button>
        ))}
      </div>
    </div>
  );
}

function PasteToken({ onDone }: { onDone: () => void }) {
  const [token, setToken] = useState("");
  const action = useAction();
  const save = () =>
    void action.run("token", async () => {
      await api.accountAddToken(token.trim());
      setToken("");
      onDone();
    });
  return (
    <div className="card-body">
      <div className="row" style={{ gap: 8 }}>
        <input className="grow" type="password" autoComplete="off" placeholder="ghp_… or github_pat_…" value={token}
          onChange={(e) => setToken(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" && token.trim()) save(); }} />
        <button className="btn small" disabled={!token.trim() || !!action.busy} onClick={save}>
          {action.busy ? <Spinner /> : null} Add
        </button>
      </div>
      <div className="small-text faint" style={{ marginTop: 6 }}>
        A classic token with <code>repo</code>, or a fine-grained one with contents, pull requests and issues. Pons reads
        the login, name and email from GitHub and keeps the token in your keychain.
      </div>
      <ErrorBox error={action.error} />
    </div>
  );
}

/** Device-flow sign-in: show the code, open GitHub, poll until done. */
function SignInDialog({ deviceFlow, onClose }: { deviceFlow: boolean; onClose: () => void }) {
  const [clientId, setClientId] = useState("");
  const [start, setStart] = useState<LoginStart | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const action = useAction();
  const timer = useRef<number | null>(null);

  useEffect(() => () => { if (timer.current) window.clearTimeout(timer.current); }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const poll = (s: LoginStart, interval: number) => {
    timer.current = window.setTimeout(() => {
      api.accountLoginPoll(s.login_id).then((p) => {
        if (p.status === "pending") poll(s, p.interval);
        else if (p.status === "done") setDone(p.account?.login ?? p.account?.id ?? "account");
        else action.setError(`Sign-in ${p.status}. Try again.`);
      }, (e) => action.setError(String(e)));
    }, Math.max(1, interval) * 1000);
  };
  const begin = () =>
    void action.run("start", async () => {
      const s = await api.accountLoginStart(clientId.trim() || null);
      setStart(s);
      poll(s, s.interval);
    });

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" role="dialog" aria-modal="true" onClick={(e) => e.stopPropagation()}>
        {done ? (
          <p>Signed in as @{done}. Pick it for a repo from the repo's right-click menu.</p>
        ) : start ? (
          <>
            <p>Enter this code on GitHub to let Pons act as you:</p>
            <div className="mono" style={{ fontSize: 24, fontWeight: 600, letterSpacing: 2, margin: "12px 0" }}>{start.user_code}</div>
            <p className="small-text">
              <ExternalLink url={start.verification_uri}>{start.verification_uri}</ExternalLink>
              <span className="faint"> · waiting for you to approve <Spinner /></span>
            </p>
          </>
        ) : (
          <>
            <p>Pons shows a code; you enter it on GitHub in your browser, signed in as the account you want to add.</p>
            {!deviceFlow && (
              <>
                <p className="small-text faint" style={{ marginTop: 8 }}>
                  Device sign-in needs a GitHub OAuth app's client id (GitHub › Settings › Developer settings › OAuth
                  Apps, with device flow enabled). Pons remembers it. Or close this and import from gh or paste a token.
                </p>
                <input style={{ width: "100%", marginTop: 8 }} placeholder="OAuth app client id" value={clientId}
                  onChange={(e) => setClientId(e.target.value)} />
              </>
            )}
          </>
        )}
        <ErrorBox error={action.error} />
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 16, gap: 8 }}>
          <button className="btn ghost" onClick={onClose}>{done ? "Close" : "Cancel"}</button>
          {!start && !done && (
            <button className="btn" autoFocus disabled={!!action.busy || (!deviceFlow && !clientId.trim())} onClick={begin}>
              {action.busy ? <Spinner /> : null} Get a code
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
