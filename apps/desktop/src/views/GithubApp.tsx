// Settings › GitHub App (#135): create the Pons GitHub App in one click
// (GitHub's manifest flow, finished in the browser), install it on repos,
// and see which repos it covers. Covered repos push, sync issues and open
// pull requests with short-lived installation tokens instead of the
// personal token, and get Pons checks as GitHub check runs. The app's
// private key and secrets go straight to the keychain; nothing here ever
// sees them.

import { useEffect, useRef, useState } from "react";
import { api, type GithubAppSetupStart, type GithubAppStatus } from "../api";
import { confirmDialog, ErrorBox, ExternalLink, Spinner, useAction, usePoll } from "../ui";
import { SettingsSection } from "./settingsSections";

export function GithubAppCard() {
  const status = usePoll(() => api.githubAppStatus(), [], 15000);
  const action = useAction();
  const [creating, setCreating] = useState(false);
  const st = status.data;
  const reload = () => void status.reload();

  const remove = async () => {
    const ok = await confirmDialog(
      "Remove the Pons GitHub App from this Mac? Its private key and secrets are deleted from the keychain and repos go back to your personal token. The app stays on GitHub until you delete it there (Pons opens that page).",
      "Remove",
    );
    if (!ok) return;
    void action.run("remove", async () => {
      const url = await api.githubAppRemove();
      reload();
      if (url) void api.openUrl(url);
    });
  };

  return (
    <SettingsSection
      id="github-app"
      actions={
        st?.configured ? (
          <>
            <button className="btn ghost small" disabled={!!action.busy} onClick={() => void remove()}>Remove</button>
            {st.install_url && (
              <button className="btn small" onClick={() => void api.openUrl(st.install_url!)}>Install on repos</button>
            )}
          </>
        ) : (
          st && <button className="btn small" onClick={() => setCreating(true)}>Create app</button>
        )
      }
    >
      {status.loading && !st && <div className="card-body"><Spinner /></div>}
      <ErrorBox error={status.error ?? action.error} />
      {creating && <CreateDialog onClose={() => { setCreating(false); reload(); }} />}
      {st && !st.configured && <NotSetUp />}
      {st?.configured && st.app && <SetUp status={st} onChanged={reload} />}
      <OwnerSetup configured={!!st?.configured} />
    </SettingsSection>
  );
}

function NotSetUp() {
  return (
    <div className="card-body small-text">
      A GitHub App of your own lets Pons work on GitHub with short-lived tokens limited to the repos you pick, instead
      of your personal token: issue comments and pull requests come from the Pons bot, and Pons check results show up
      on commits as <code>pons test (this Mac)</code> check runs that branch protection can require.
      <span className="faint"> Optional: without it, Pons keeps using your git account.</span>
    </div>
  );
}

function SetUp({ status: st, onChanged }: { status: GithubAppStatus; onChanged: () => void }) {
  const app = st.app!;
  const list = usePoll(() => api.githubAppInstallations(), [], 0);
  const secretsOk = st.secrets.private_key && st.secrets.webhook_secret;
  const fmt = (at?: number) => (at ? new Date(at * 1000).toLocaleString() : "");
  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div>
            <span style={{ fontWeight: 600 }}>{app.name}</span>
            <span className="faint"> · app {app.id} · owned by {app.owner_login}{app.owner_type === "Organization" ? " (organization)" : ""}</span>
          </div>
          <div className="small-text faint">
            {secretsOk ? "Private key and webhook secret are in your keychain." : "Some of the app's secrets are missing from the keychain: remove the app and create it again."}
            {" "}
            <ExternalLink url={app.html_url || `https://${app.host}/apps/${app.slug}`}>View on GitHub</ExternalLink>
          </div>
        </div>
      </div>

      <div className="setting-row">
        <div className="grow">
          <div style={{ fontWeight: 600 }}>Installations</div>
          {list.loading && !list.data && <Spinner />}
          <ErrorBox error={list.error} />
          {list.data && list.data.installations.length === 0 && (
            <div className="small-text faint">Not installed yet. Press Install on repos, pick the repos, then Re-check.</div>
          )}
          {list.data?.installations.map((i) => (
            <div key={i.id} className="small-text">
              {i.account} <span className="faint">· {i.repository_selection === "all" ? "all repos" : `${i.repos.length} selected`}{i.suspended ? " · suspended" : ""}</span>
            </div>
          ))}
          {list.data && (
            <div className="small-text" style={{ marginTop: 6 }}>
              {list.data.repos.map((r) => (
                <div key={r.path}>
                  {r.name}{" "}
                  <span className="faint">
                    {r.github_repo ? `· ${r.github_repo} · ` : "· "}
                    {!r.github_repo ? "no GitHub remote" : r.installation ? "covered: app tokens and check runs" : "not covered: personal token"}
                  </span>
                </div>
              ))}
            </div>
          )}
        </div>
        <button className="btn ghost small" onClick={() => void list.reload()}>Re-check</button>
      </div>

      <WebhookRow status={st} onChanged={onChanged} />
      <TrustRow status={st} onChanged={onChanged} />

      {(st.activity.last_check_post || st.activity.last_webhook || st.activity.last_poll) && (
        <div className="card-body small-text faint">
          {st.activity.last_check_post && <div>Check runs: {st.activity.last_check_post.detail} · {fmt(st.activity.last_check_post.at)}</div>}
          {st.activity.last_webhook && <div>Last webhook: {st.activity.last_webhook.detail} · {fmt(st.activity.last_webhook.at)}</div>}
          {st.activity.last_poll && <div>Last poll: {st.activity.last_poll.detail} · {fmt(st.activity.last_poll.at)}</div>}
        </div>
      )}
    </>
  );
}

function WebhookRow({ status: st, onChanged }: { status: GithubAppStatus; onChanged: () => void }) {
  const [url, setUrl] = useState(st.app?.webhook_url ?? "");
  const action = useAction();
  const save = (value: string | null) =>
    void action.run("webhook", async () => {
      await api.githubAppWebhook(value);
      onChanged();
    });
  return (
    <div className="setting-row">
      <div className="grow">
        <div style={{ fontWeight: 600 }}>Events</div>
        <div className="small-text faint">
          {st.events === "webhook"
            ? `GitHub delivers events to ${st.app?.webhook_url}.`
            : "Pons polls GitHub for issue changes every few minutes. To get events at once, give a public https:// URL that reaches this Mac's /v1/github/webhook (see below)."}
        </div>
        <div className="row" style={{ gap: 8, marginTop: 6 }}>
          <input className="grow" placeholder="https://<mac>.<tailnet>.ts.net/v1/github/webhook" value={url}
            onChange={(e) => setUrl(e.target.value)} />
          <button className="btn small" disabled={!url.trim() || !!action.busy} onClick={() => save(url.trim())}>
            {action.busy ? <Spinner /> : null} Save
          </button>
          {st.events === "webhook" && (
            <button className="btn ghost small" disabled={!!action.busy} onClick={() => { setUrl(""); save(null); }}>Use polling</button>
          )}
        </div>
        <ErrorBox error={action.error} />
      </div>
    </div>
  );
}

function TrustRow({ status: st, onChanged }: { status: GithubAppStatus; onChanged: () => void }) {
  const app = st.app!;
  const [login, setLogin] = useState("");
  const action = useAction();
  const trusted = app.trusted ?? [];
  return (
    <div className="setting-row">
      <div className="grow">
        <div style={{ fontWeight: 600 }}>Who can re-run checks</div>
        <div className="small-text faint">
          Only these GitHub users' events can make Pons run anything (pressing Re-run on a Pons check). Anyone else's
          issues and comments are only synced as data, and pull requests from forks are ignored.
        </div>
        <div className="small-text" style={{ marginTop: 6 }}>
          {app.owner_type === "User" && <span className="chip">{app.owner_login} (owner)</span>}
          {trusted.map((t) => (
            <span key={t.id} className="chip" style={{ marginLeft: 6 }}>
              {t.login}{" "}
              <span className="chip-x" title="Remove" onClick={() => void action.run(`untrust:${t.login}`, async () => { await api.githubAppUntrust(t.login); onChanged(); })}>✕</span>
            </span>
          ))}
          {!st.trusted_sender && <span className="faint">Nobody yet: an organization's app needs your own login here.</span>}
        </div>
        <div className="row" style={{ gap: 8, marginTop: 6 }}>
          <input className="grow" placeholder="GitHub login" value={login} onChange={(e) => setLogin(e.target.value)} />
          <button className="btn ghost small" disabled={!login.trim() || !!action.busy}
            onClick={() => void action.run("trust", async () => { await api.githubAppTrust(login.trim()); setLogin(""); onChanged(); })}>
            Add
          </button>
        </div>
        <ErrorBox error={action.error} />
      </div>
    </div>
  );
}

/** The manifest flow: Pons opens GitHub with the app prefilled; the owner presses Create there. */
function CreateDialog({ onClose }: { onClose: () => void }) {
  const [org, setOrg] = useState("");
  const [start, setStart] = useState<GithubAppSetupStart | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const action = useAction();
  const timer = useRef<number | null>(null);

  useEffect(() => () => { if (timer.current) window.clearTimeout(timer.current); }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const poll = (s: GithubAppSetupStart) => {
    timer.current = window.setTimeout(() => {
      api.githubAppCreatePoll(s.setup_id).then((p) => {
        if (p.status === "pending") poll(s);
        else if (p.status === "done") setDone(p.app?.name ?? "the app");
        else action.setError(p.error ?? `Creating the app ${p.status}. Try again.`);
      }, (e) => action.setError(String(e)));
    }, 1500);
  };
  const begin = () =>
    void action.run("start", async () => {
      const s = await api.githubAppCreateStart(org.trim() || null, null);
      setStart(s);
      await api.openUrl(s.url);
      poll(s);
    });

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" role="dialog" aria-modal="true" onClick={(e) => e.stopPropagation()}>
        {done ? (
          <p>Created {done}. Now press <b>Install on repos</b> and pick the repos Pons may use.</p>
        ) : start ? (
          <>
            <p>Your browser is on GitHub with the Pons app filled in. Check the name, then press <b>Create GitHub App</b>.</p>
            <p className="small-text faint">
              Waiting for GitHub <Spinner /> · didn't open? <ExternalLink url={start.url}>Open it again</ExternalLink>
            </p>
          </>
        ) : (
          <>
            <p>
              Pons opens GitHub with a new app already filled in (name, permissions and events). You press one button
              there; GitHub sends the app back to Pons, which keeps its keys in your keychain.
            </p>
            <p className="small-text faint" style={{ marginTop: 8 }}>
              It asks for: contents, issues, pull requests and checks (read and write), metadata and actions (read).
            </p>
            <input style={{ width: "100%", marginTop: 8 }} placeholder="Organization (optional; leave empty for your account)"
              value={org} onChange={(e) => setOrg(e.target.value)} />
          </>
        )}
        <ErrorBox error={action.error} />
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 16, gap: 8 }}>
          <button className="btn ghost" onClick={onClose}>{done ? "Close" : "Cancel"}</button>
          {!start && !done && (
            <button className="btn" autoFocus disabled={!!action.busy} onClick={begin}>
              {action.busy ? <Spinner /> : null} Open GitHub
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/** The owner's steps, in the card so they're there when needed. */
function OwnerSetup({ configured }: { configured: boolean }) {
  const [open, setOpen] = useState(!configured);
  return (
    <div className="card-body small-text">
      <button className="btn ghost small" onClick={() => setOpen(!open)}>{open ? "Hide" : "Show"} setup steps</button>
      {open && (
        <ol style={{ margin: "8px 0 0 18px", padding: 0 }}>
          <li>Press <b>Create app</b>, then <b>Open GitHub</b>. Sign in to GitHub if asked.</li>
          <li>On GitHub, keep or change the name and press <b>Create GitHub App</b>. You land on a "Created" page; come back here.</li>
          <li>Press <b>Install on repos</b>, choose <b>Only select repositories</b>, pick your repos, press <b>Install</b>.</li>
          <li>Press <b>Re-check</b>: your repos show "covered". Done: pushes, issue sync and PRs use the app from now on.</li>
          <li className="faint">
            Optional, for instant events instead of polling: make only the webhook path public, e.g. with Tailscale
            Funnel, pointing at the address ponsd listens on (Remote access above):{" "}
            <code>tailscale funnel --bg --set-path /v1/github/webhook http://&lt;ponsd address&gt;/v1/github/webhook</code>,
            or use your cloud host's public URL. Paste the public <code>https://…/v1/github/webhook</code> under Events.
          </li>
        </ol>
      )}
    </div>
  );
}
