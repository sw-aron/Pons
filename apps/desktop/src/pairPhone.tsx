// "Pair a phone" (#26): a card in Settings that makes a device token for the
// Pons phone app and shows it as a QR code (`pons://pair?url=...&token=...`).
// The token is made on this machine (`pons remote token create`, host-only);
// the secret is shown once here and only its hash is kept. The public address
// is the Cloudflare hostname (or tailnet address) that reaches this ponsd.
// The same form (`PairPhone`) is the last step of "Use Pons from your
// phone" (tour/PhoneSetup.tsx), with the tailnet address filled in.

import { useEffect, useState } from "react";
import { api, inTauri, type DaemonStatus, type PhonePairing } from "./api";
import { confirmDialog, ErrorBox, useAction } from "./ui";
import "./pairPhone.css";
import { SettingsSection } from "./views/settingsSections";

type DaemonInfo = DaemonStatus["info"];

const URL_KEY = "pons.pair.url";

function storedUrl(): string {
  try {
    return localStorage.getItem(URL_KEY) ?? "";
  } catch {
    return "";
  }
}

/** The address the host reports for phones: its public URL when it knows
 * one, else the remote listener when it's bound to a reachable address. */
export function reportedUrl(info: DaemonInfo | undefined): string {
  // #107's remote access status (`ping.remote`): the MagicDNS name first, it
  // survives the tailnet IP changing. Read defensively: older hosts lack it.
  const remote = info?.remote && typeof info.remote === "object" ? info.remote : undefined;
  const known = remote?.magicdns_url || remote?.url || info?.public_url || info?.url;
  if (known) return known;
  const http = info?.http;
  if (!http) return "";
  const host = http.replace(/:\d+$/, "").replace(/^\[|\]$/g, "");
  if (host === "127.0.0.1" || host === "::1" || host === "localhost" || host === "0.0.0.0" || host === "::") return "";
  return `http://${http}`;
}

const SCOPES: { scope: "read" | "write" | "admin"; label: string; hint: string }[] = [
  { scope: "read", label: "Read", hint: "See projects, chats, lanes and notifications." },
  { scope: "write", label: "Write", hint: "Also chat, start agents, land. Treat it like shell access." },
  { scope: "admin", label: "Admin", hint: "Also answer approvals (protected paths) and change settings." },
];

export function PairPhoneCard() {
  return (
    <SettingsSection id="pair-phone">
      <PairPhone />
    </SettingsSection>
  );
}

/**
 * The pairing form and, once made, the QR code. `url` (the guided setup's
 * tailnet address) replaces the remembered/reported address; `guided` hides
 * the Cloudflare option and explains the access choice for the owner's own
 * phone. `onPaired` / `onDone` let the setup move on.
 */
export function PairPhone(props: { url?: string; guided?: boolean; onPaired?: (p: PhonePairing) => void; onDone?: () => void } = {}) {
  const [name, setName] = useState("phone");
  // Admin by default: it's the owner's own phone, and answering approvals
  // (the main reason to have Pons on a phone) needs Admin.
  const [scope, setScope] = useState<"read" | "write" | "admin">("admin");
  const [url, setUrl] = useState(() => props.url || storedUrl());
  const [cfId, setCfId] = useState("");
  const [cfSecret, setCfSecret] = useState("");
  const [showCf, setShowCf] = useState(false);
  const [pairing, setPairing] = useState<PhonePairing | null>(null);
  const action = useAction();

  useEffect(() => {
    if (props.url) setUrl(props.url);
  }, [props.url]);

  // Nothing remembered yet: start from what the host reports.
  useEffect(() => {
    if (url) return;
    let live = true;
    api
      .daemon()
      .then((d) => {
        const reported = reportedUrl(d.info);
        if (live && reported) setUrl((u) => u || reported);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
    // Only on first show.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const create = () =>
    void action.run("pair", async () => {
      try {
        localStorage.setItem(URL_KEY, url.trim());
      } catch {
        /* private mode: just don't remember it */
      }
      const made = await api.pairPhone(name.trim(), scope, url.trim(), cfId.trim() || null, cfSecret.trim() || null);
      setPairing(made);
      props.onPaired?.(made);
    });

  const cancel = () =>
    void action.run("cancel", async () => {
      if (!pairing) return;
      const ok = await confirmDialog(
        `Revoke the token for "${pairing.record.name}"? A phone that already scanned it is signed out.`,
        "Revoke",
      );
      if (!ok) return;
      await api.pairRevoke(pairing.record.id);
      setPairing(null);
    });

  const done = () => {
    setPairing(null);
    props.onDone?.();
  };

  return (
    <>
      {pairing ? (
        <div className="card-body pair-body">
          <div className="pair-qr" dangerouslySetInnerHTML={{ __html: pairing.qr_svg }} />
          <div className="pair-text">
            <div>
              Scan this with the Pons phone app (Hosts → Add host → Scan QR code), or with the camera. It holds {pairing.record.scope === "admin" ? "an" : "a"}{" "}
              <b>{pairing.record.scope}</b> token for <b>{pairing.record.name}</b>, shown only now.
            </div>
            <div className="small-text faint">
              Token id {pairing.record.id}. Revoke it any time with <code>pons remote token revoke {pairing.record.id}</code>.
            </div>
            <div className="row-gap">
              <button className="btn primary small" onClick={done}>
                {props.guided ? "I've scanned it" : "Done"}
              </button>
              <button className="btn ghost small" disabled={!!action.busy} onClick={cancel}>
                Revoke this token
              </button>
            </div>
          </div>
        </div>
      ) : (
        <div className="card-body pair-form">
          <label className="field">
            <span>Address the phone uses to reach this Mac</span>
            <input
              className="input"
              placeholder="https://pons.example.com"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              spellCheck={false}
              autoCapitalize="off"
            />
          </label>
          <label className="field">
            <span>Phone name (recorded as human:&lt;name&gt; on approvals)</span>
            <input className="input" value={name} onChange={(e) => setName(e.target.value)} spellCheck={false} />
          </label>
          <div className="field">
            <span>Access</span>
            <div className="segmented">
              {SCOPES.map((s) => (
                <button
                  key={s.scope}
                  className={`btn small ${scope === s.scope ? "primary" : "ghost"}`}
                  onClick={() => setScope(s.scope)}
                  aria-pressed={scope === s.scope}
                >
                  {s.label}
                </button>
              ))}
            </div>
            <span className="small-text faint">
              {SCOPES.find((s) => s.scope === scope)?.hint}
              {props.guided && scope === "admin" && " Admin is the right choice for your own phone: approving an agent's request from the phone needs it."}
              {props.guided && scope !== "admin" && " This phone won't be able to answer approvals."}
            </span>
          </div>
          {props.guided ? null : showCf ? (
            <>
              <label className="field">
                <span>Cloudflare Access service token: client id (optional)</span>
                <input className="input" value={cfId} onChange={(e) => setCfId(e.target.value)} spellCheck={false} />
              </label>
              <label className="field">
                <span>Client secret</span>
                <input className="input" type="password" value={cfSecret} onChange={(e) => setCfSecret(e.target.value)} />
              </label>
            </>
          ) : (
            <button className="btn ghost small align-start" onClick={() => setShowCf(true)}>
              Add a Cloudflare Access service token
            </button>
          )}
          <div>
            <button className="btn primary small" disabled={!!action.busy || !url.trim() || !name.trim()} onClick={create}>
              Create pairing code
            </button>
          </div>
          <div className="small-text faint">
            {props.guided
              ? "The code holds a device token for this phone, shown once. You can revoke it any time."
              : <>The phone talks to ponsd's remote transport (<code>pons daemon serve-remote</code>), over Tailscale or Cloudflare Tunnel. Approvals from the phone need an Admin token.</>}
            {!inTauri && " (Browser preview: the code below is a sample.)"}
          </div>
        </div>
      )}
      <ErrorBox error={action.error} />
    </>
  );
}
