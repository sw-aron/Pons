// How this Mac gets onto the private network the phone uses (#110). A
// pluggable provider, so "Use Pons from your phone" (PhoneSetup.tsx) doesn't
// care how a device joins:
//
// - `personal-tailscale` (today): a guided path. Explain Tailscale, make a
//   free account, install it on the Mac and the phone, sign in to both.
// - `org` (later): signing in to the company's Pons account provisions it.
//   The org says which tailnet (or tunnel) to use; the provider detects the
//   Mac is already on it (`status --json` → CurrentTailnet matches), joins
//   it with an org-issued auth key, or just sees MDM-managed Tailscale. No
//   steps beyond signing in, so its `Join` would only show progress.
//
// Each provider detects where the Mac stands and, when it isn't on the
// network yet, renders the steps to get it there. Ready means the Mac is on
// the network and remote access can be turned on in `remoteMode`.

import { useState, type ComponentType } from "react";
import { api, type TailscaleState } from "../api";
import { Spinner, useAction } from "../ui";

export type NetworkStatus =
  | { kind: "missing" }
  | { kind: "stopped" }
  | { kind: "signed_out" }
  | { kind: "ready"; device: string | null; network: string | null; address: string | null };

export interface JoinProps {
  status: NetworkStatus;
  /** Look again now (after the person says they did something). */
  recheck: () => Promise<NetworkStatus | null>;
}

export interface NetworkProvider {
  id: "personal-tailscale" | "org";
  /** What the network is called in copy ("Tailscale", "Acme's network"). */
  name: string;
  /** Where this Mac stands. Read-only, cheap enough to poll every few seconds. */
  detect(): Promise<NetworkStatus>;
  /** The steps to get onto the network, for any status but ready. */
  Join: ComponentType<JoinProps>;
  /** The phone's half: what to install and sign in to there. */
  Phone: ComponentType;
  /** The remote access mode that serves this network. */
  remoteMode: "tailscale";
}

const LINKS = {
  macDownload: "https://tailscale.com/download/mac",
  signup: "https://login.tailscale.com/start",
  appStore: "https://apps.apple.com/app/tailscale/id1470499037",
  play: "https://play.google.com/store/apps/details?id=com.tailscale.ipn",
};

/** Tailscale's download page for an operating system (`AgentSetup.os`). */
export function tailscaleDownload(os: string): string {
  return os === "windows" || os === "linux" ? `https://tailscale.com/download/${os}` : LINKS.macDownload;
}

export function fromTailscale(s: TailscaleState): NetworkStatus {
  switch (s.state) {
    case "not_installed":
      return { kind: "missing" };
    case "stopped":
      return { kind: "stopped" };
    case "signed_out":
      return { kind: "signed_out" };
    case "running":
      return { kind: "ready", device: s.device, network: s.tailnet, address: s.dns_name ?? s.ipv4 };
  }
}

function TailscaleJoin({ status, recheck }: JoinProps) {
  const action = useAction();
  // Set after a re-check that found nothing new, so the click visibly did something.
  const [unchanged, setUnchanged] = useState<string | null>(null);
  const check = () =>
    void action.run("check", async () => {
      const before = status.kind;
      const now = await recheck();
      setUnchanged(now?.kind === before ? before : null);
    });
  const open = () =>
    void action.run("open", async () => {
      setUnchanged(null);
      await api.tailscaleOpen();
    });
  const checkButton = (text: string) => (
    <button className="btn small" disabled={!!action.busy} onClick={check}>
      {action.busy === "check" && <Spinner />} {text}
    </button>
  );

  if (status.kind === "missing") {
    return (
      <div className="phone-join">
        <ol className="phone-steps">
          <li>
            <div>Get Tailscale for your Mac. It's free for personal use.</div>
            <div className="row" style={{ gap: 12, marginTop: 6 }}>
              <button className="btn primary small" onClick={() => void api.openUrl(LINKS.macDownload)}>Get Tailscale</button>
            </div>
          </li>
          <li>
            Open it and make an account: choose <b>Sign in with Google, Apple, GitHub or Microsoft</b>. No password to
            remember, no card.{" "}
            <button className="btn ghost small" onClick={() => void api.openUrl(LINKS.signup)}>Or sign up on the web</button>
          </li>
          <li>
            <div>Come back here.</div>
            <div className="row" style={{ marginTop: 6 }}>{checkButton("I've installed it")}</div>
          </li>
        </ol>
        {unchanged === "missing" && (
          <div className="small-text faint">Still can't find Tailscale. It should be in Applications; open it once, then check again.</div>
        )}
        {action.error && <div className="small-text faint">{action.error}</div>}
      </div>
    );
  }

  if (status.kind === "stopped" || status.kind === "signed_out") {
    const signIn = status.kind === "signed_out";
    return (
      <div className="phone-join">
        <div>
          {signIn
            ? "Tailscale is installed but not signed in. Open it and sign in with Google, Apple, GitHub or Microsoft; a personal account is free."
            : "Tailscale is installed but not running. Open it and turn it on."}
        </div>
        <div className="row" style={{ gap: 12 }}>
          <button className="btn primary small" disabled={!!action.busy} onClick={open}>
            {action.busy === "open" && <Spinner />} Open Tailscale
          </button>
          {checkButton(signIn ? "I've signed in" : "I've turned it on")}
        </div>
        {unchanged === status.kind && (
          <div className="small-text faint">
            {signIn ? "Still signed out." : "Still not running."} Pons checks again every few seconds.
          </div>
        )}
        {action.error && <div className="small-text faint">{action.error}</div>}
      </div>
    );
  }
  return null;
}

function TailscalePhone() {
  return (
    <div className="small-text">
      On your phone, install Tailscale and sign in with the <b>same account</b>:{" "}
      <button className="btn ghost small" onClick={() => void api.openUrl(LINKS.appStore)}>App Store</button>
      {" · "}
      <button className="btn ghost small" onClick={() => void api.openUrl(LINKS.play)}>Google Play</button>
    </div>
  );
}

export const personalTailscale: NetworkProvider = {
  id: "personal-tailscale",
  name: "Tailscale",
  detect: async () => fromTailscale(await api.tailscaleState()),
  Join: TailscaleJoin,
  Phone: TailscalePhone,
  remoteMode: "tailscale",
};

/** The provider for this install. Only the personal one exists; an org
 * provider will be picked here when an enterprise sign-in supplies its
 * network settings. */
export function networkProvider(): NetworkProvider {
  return personalTailscale;
}
