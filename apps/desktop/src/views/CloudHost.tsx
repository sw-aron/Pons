// Settings › Cloud host (#15): connect this machine to an always-on Pons host
// (apps/cloud), test it, see its repos, have it clone one, and clone one here.
// The device token and the Cloudflare Access secret go to the keychain once
// (`cloud_connect` in the app's process) and are never returned or shown.
// The same actions are `pons cloud ...` and the pons_cloud_* MCP tools.

import { useState } from "react";
import { api, type CloudHostStatus } from "../api";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";

export function CloudHostCard() {
  const status = usePoll(() => api.cloudStatus(), [], 0);
  const host = status.data?.[0] ?? null;
  return (
    <div className="card">
      <div className="card-head">
        <span>Cloud host</span>
        <span className="spacer" />
        {host && (
          <button className="btn ghost small" disabled={status.loading} onClick={() => void status.reload()}>
            {status.loading ? "Testing…" : "Test"}
          </button>
        )}
      </div>
      {status.loading && !status.data && <div className="card-body"><Spinner /></div>}
      <ErrorBox error={status.error} />
      {status.data && !host && <ConnectForm onDone={() => void status.reload()} />}
      {host && <Connected host={host} onChange={() => void status.reload()} />}
    </div>
  );
}

function ConnectForm({ onDone }: { onDone: () => void }) {
  const [url, setUrl] = useState("");
  const [token, setToken] = useState("");
  const [access, setAccess] = useState(false);
  const [clientId, setClientId] = useState("");
  const [secret, setSecret] = useState("");
  const action = useAction();
  const connect = () =>
    action.run("connect", async () => {
      if (!url.trim()) throw "Enter the host's URL.";
      if (!token.trim()) throw "Enter the device token.";
      const t = token;
      const s = secret;
      setToken("");
      setSecret("");
      await api.cloudConnect(url.trim(), t, access ? clientId.trim() || null : null, access ? s || null : null);
      onDone();
    });
  return (
    <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="small-text faint">
        An always-on Pons host keeps your repos and runs agents while this machine sleeps. Set one up with{" "}
        <code>apps/cloud</code>, then connect with its URL and the device token you made for it. On Tailscale the URL
        is <code>http://pons-cloud.&lt;tailnet&gt;.ts.net:7878</code> (plain http is fine there: the tailnet encrypts it, and
        no Cloudflare Access is needed); behind Cloudflare it is your <code>https://</code> hostname.
      </div>
      <label className="field">
        <span>Host URL</span>
        <input className="input mono" value={url} placeholder="http://pons-cloud.tailnet.ts.net:7878 or https://pons.example.com" onChange={(e) => setUrl(e.target.value)} />
      </label>
      <label className="field">
        <span>Device token</span>
        <input className="input mono" type="password" autoComplete="off" spellCheck={false} value={token}
          placeholder="pons_… (kept in the keychain, never shown again)" onChange={(e) => setToken(e.target.value)} />
      </label>
      <label className="row small-text">
        <input type="checkbox" checked={access} onChange={(e) => setAccess(e.target.checked)} />
        Behind Cloudflare Access (service token)
      </label>
      {access && (
        <div className="row wrap" style={{ gap: 10 }}>
          <label className="field grow">
            <span>Client id</span>
            <input className="input mono" value={clientId} onChange={(e) => setClientId(e.target.value)} />
          </label>
          <label className="field grow">
            <span>Client secret</span>
            <input className="input mono" type="password" autoComplete="off" spellCheck={false} value={secret}
              onChange={(e) => setSecret(e.target.value)} />
          </label>
        </div>
      )}
      <div className="row">
        <button className="btn primary small" disabled={!!action.busy} onClick={() => void connect()}>
          {action.busy && <Spinner />} Connect
        </button>
      </div>
      <ErrorBox error={action.error} />
    </div>
  );
}

function Connected({ host, onChange }: { host: CloudHostStatus; onChange: () => void }) {
  const repos = usePoll(() => (host.reachable && !host.error ? api.cloudRepos(host.name) : Promise.resolve([])), [host.name, host.reachable, host.error], 0);
  const action = useAction();
  const [gitUrl, setGitUrl] = useState("");
  const [cloned, setCloned] = useState<string | null>(null);

  const disconnect = () =>
    action.run("disconnect", async () => {
      const ok = await confirmDialog(`Disconnect from ${host.url}? Its token is deleted from the keychain. Repos already cloned here stay.`, "Disconnect");
      if (!ok) return;
      await api.cloudDisconnect(host.name);
      onChange();
    });
  const cloneHere = (repo: string) =>
    action.run(`clone:${repo}`, async () => {
      const dir = await api.defaultRepoDir();
      const info = await api.cloudClone(host.name, repo, `${dir}/${repo}`);
      setCloned(info.root);
    });
  const hostClone = () =>
    action.run("host-clone", async () => {
      if (!gitUrl.trim()) throw "Enter a git URL for the host to clone.";
      await api.cloudHostClone(host.name, gitUrl.trim());
      setGitUrl("");
      await repos.reload();
    });

  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div className="mono">{host.url}</div>
          <div className="small-text faint">
            {host.reachable ? `Reachable, ponsd ${host.version ?? "?"}` : "Not reachable"}
            {host.whoami && ` · token ${host.whoami.name} (${host.whoami.scope}), role ${host.whoami.effective}`}
            {host.cf_access && " · through Cloudflare Access"}
            {/^http:\/\/[^/]*\.ts\.net(:|$)/i.test(host.url) && " · over Tailscale"}
          </div>
        </div>
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void disconnect()}>Disconnect</button>
      </div>
      {host.error && <ErrorBox error={host.error} />}
      {(repos.data ?? []).map((r) => (
        <div className="setting-row" key={r.name}>
          <div className="grow">
            <div>{r.name}</div>
            <div className="small-text faint">{r.remote_url ?? "only on the host"}</div>
          </div>
          <button className="btn ghost small" disabled={!!action.busy} onClick={() => void cloneHere(r.name)}>
            {action.busy === `clone:${r.name}` ? "Cloning…" : "Clone here"}
          </button>
        </div>
      ))}
      {host.reachable && !host.error && (
        <div className="card-body row">
          <input className="input mono grow" value={gitUrl} placeholder="https://github.com/me/app.git"
            onChange={(e) => setGitUrl(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void hostClone(); }} />
          <button className="btn primary small" disabled={!!action.busy} onClick={() => void hostClone()}>
            {action.busy === "host-clone" && <Spinner />} Add to host
          </button>
        </div>
      )}
      <ErrorBox error={repos.error ?? action.error} />
      <div className="card-body small-text faint">
        {cloned
          ? `Cloned into ${cloned}. The host owns trunk: landing here pushes there, Fetch brings in what landed there.`
          : "A clone here is a local copy whose source of truth is the host: landing here pushes there (needs the owner role on the host)."}
      </div>
    </>
  );
}
