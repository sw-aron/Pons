// Settings: Remote access. How phones and other machines reach ponsd: off,
// over Tailscale (the tailnet address, tailnet peers only) or for Cloudflare
// Tunnel (127.0.0.1). The same settings as `pons daemon serve-remote` and
// `pons remote status` (pons_api::remote_access). Device tokens are still
// made with `pons remote token create`; pairing a phone lives elsewhere.
// "Set up a phone step by step" opens the guided setup (tour/PhoneSetup.tsx).

import { useState } from "react";
import { api, inTauri, type RemoteAccessStatus, type RemoteMode } from "../api";
import { ErrorBox, Spinner, confirmDialog, useAction, usePoll } from "../ui";
import { openTour } from "../tour/Tours";
import { SettingsSection } from "./settingsSections";

type Choice = Exclude<RemoteMode, "listen">;

const CHOICES: { mode: Choice; label: string }[] = [
  { mode: "off", label: "Off" },
  { mode: "tailscale", label: "Tailscale" },
  { mode: "cloudflare", label: "Cloudflare (localhost)" },
];

const CONFIRM: Record<Choice, { message: string; ok: string }> = {
  off: {
    message: "Turn remote access off? Phones and other machines lose access to ponsd. The background service restarts, which takes a moment.",
    ok: "Turn off",
  },
  tailscale: {
    message:
      "Serve ponsd on this Mac's Tailscale address? Only devices signed in to your tailnet can reach it, and each still needs a device token. If Tailscale isn't running yet, ponsd waits for it. The background service restarts.",
    ok: "Use Tailscale",
  },
  cloudflare: {
    message:
      "Serve ponsd on 127.0.0.1:7878 for Cloudflare Tunnel? Nothing outside this Mac can reach it until a tunnel points at it. The background service restarts.",
    ok: "Use Cloudflare",
  },
};

export function RemoteAccessCard() {
  const status = usePoll(() => api.remoteAccessStatus(), [], 5000);
  const action = useAction();
  const [message, setMessage] = useState<string | null>(null);
  const s = status.data;

  const choose = async (mode: Choice) => {
    if (!s || s.mode === mode) return;
    const c = CONFIRM[mode];
    if (!(await confirmDialog(c.message, c.ok))) return;
    const done = await action.run(mode, () => api.remoteAccessSet(mode));
    if (done) {
      setMessage(done.message);
      await status.reload();
    }
  };

  return (
    <SettingsSection
      id="remote-access"
      actions={<button className="btn ghost small" onClick={() => openTour("phone")}>Set up a phone step by step</button>}
    >
      {status.loading && !s && <div className="card-body"><Spinner /></div>}
      {s && (
        <>
          <div className="setting-row">
            <div className="grow">
              <div>How phones and other machines reach ponsd</div>
              {s.mode === "listen" && (
                <div className="small-text faint">
                  Custom address <code>{s.listen}</code> (set with <code>pons daemon serve-remote --listen</code>).
                </div>
              )}
            </div>
            <div className="row" style={{ gap: 12 }} role="group" aria-label="Remote access">
              {CHOICES.map((c) => (
                <button
                  key={c.mode}
                  className={s.mode === c.mode ? "btn small" : "btn ghost small"}
                  aria-pressed={s.mode === c.mode}
                  disabled={!!action.busy}
                  onClick={() => void choose(c.mode)}
                >
                  {action.busy === c.mode && <Spinner />} {c.label}
                </button>
              ))}
            </div>
          </div>
          <div className="card-body small-text">
            <StatusLines s={s} />
            {message && <div className="faint">{message}</div>}
          </div>
        </>
      )}
      <ErrorBox error={status.error ?? action.error} />
      <div className="card-body small-text faint">
        {s?.mode === "tailscale" ? (
          <>
            Only devices on your tailnet can connect, traffic between them is encrypted by WireGuard, and every request
            still needs a device token. Install Tailscale on this Mac and your phone and sign in to both.
          </>
        ) : s?.mode === "cloudflare" ? (
          <>ponsd listens on this Mac only; point Cloudflare Tunnel at it to reach it from outside.</>
        ) : (
          <>Tailscale needs no domain: install it on this Mac and your phone. Cloudflare needs a tunnel and a domain.</>
        )}{" "}
        Devices sign in with a token from <code>pons remote token create --name phone --scope write</code>
        {s ? ` (${s.tokens.length} so far)` : ""}.
        {!inTauri && " (Browser preview: sample data; try ?remote=tailscale, waiting, retrying, cloudflare or stopped.)"}
      </div>
    </SettingsSection>
  );
}

function StatusLines({ s }: { s: RemoteAccessStatus }) {
  if (s.mode === "off") return <div>Off. Nothing outside this Mac can reach ponsd.</div>;
  const l = s.listener;
  return (
    <>
      {!s.daemon_running ? (
        <div>ponsd isn't running. This applies when it starts.</div>
      ) : !l ? (
        <div>ponsd is running without remote access; restart it to apply this.</div>
      ) : l.state === "listening" ? (
        <div>{l.mode === "tailscale" ? "Serving your tailnet." : `Listening on ${l.addrs.join(", ")}.`}</div>
      ) : l.state === "waiting" ? (
        <div>
          Waiting for Tailscale. Open Tailscale on this Mac and sign in; ponsd keeps trying
          {l.retry_in_secs ? ` (next try in ${l.retry_in_secs}s)` : ""}.
        </div>
      ) : l.state === "retrying" ? (
        <div>
          Not listening yet: {l.detail}. ponsd keeps trying{l.retry_in_secs ? ` (next try in ${l.retry_in_secs}s)` : ""}.
        </div>
      ) : l.state === "error" ? (
        <div>Remote access is off: {l.detail}</div>
      ) : (
        <div>Starting…</div>
      )}
      {s.url && <UrlRow label={s.mode === "tailscale" && s.magicdns_url ? "Address" : "URL"} url={s.url} />}
      {s.ip_url && s.ip_url !== s.url && <UrlRow label="IP address" url={s.ip_url} />}
      {s.mode === "tailscale" && s.cf_access && (
        <div className="faint">
          Cloudflare Access is still required, and requests over Tailscale don't carry it. Turn it off with{" "}
          <code>pons daemon serve-remote --no-cf-access</code>.
        </div>
      )}
    </>
  );
}

function UrlRow({ label, url }: { label: string; url: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard?.writeText(url).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  };
  return (
    <div className="row" style={{ gap: 8, marginTop: 4 }}>
      <span className="faint">{label}</span>
      <code className="selectable">{url}</code>
      <button className="btn ghost small" onClick={copy}>{copied ? "Copied" : "Copy"}</button>
    </div>
  );
}
