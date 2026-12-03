// "Use Pons from your phone" (#110): an optional step after "Connect your
// agents" in the first-run setup, and from Help and Settings › Remote access
// any time. Every screen has "Not now".
//
//   1. What this is, in one sentence.
//   2. Get this Mac onto the private network (a NetworkProvider: today the
//      guided personal Tailscale path), and Tailscale on the phone.
//   3. Turn on phone access (remote access in Tailscale mode).
//   4. Pair: the same form as Settings › Pair a phone, with the tailnet
//      address filled in.
//   5. Done.
//
// Steps already done are skipped: a Mac on its tailnet goes straight to
// phone access, and one already serving it straight to pairing.

import { useEffect, useMemo, useState } from "react";
import { api, type PhonePairing, type RemoteAccessStatus } from "../api";
import { PairPhone } from "../pairPhone";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";
import { networkProvider, type NetworkStatus } from "./network";

type Step = "intro" | "network" | "access" | "pair" | "done";
const NUMBERED: Step[] = ["network", "access", "pair"];

/** Remote access is serving the tailnet (or about to). */
function accessOn(s: RemoteAccessStatus | null): boolean {
  return !!s && s.mode === "tailscale" && s.daemon_running && s.listener?.state === "listening";
}

export function PhoneSetup(props: { inTour: boolean; onClose: () => void; onBack?: () => void }) {
  const provider = useMemo(networkProvider, []);
  const [step, setStep] = useState<Step>("intro");
  const [net, setNet] = useState<NetworkStatus | null>(null);
  const [pairing, setPairing] = useState<PhonePairing | null>(null);
  // Poll the network until the Mac is on it; a re-check button forces a look.
  const netPoll = usePoll(async () => {
    const s = await provider.detect();
    setNet(s);
    return s;
  }, [], step === "intro" || step === "network" ? 4000 : 0);
  const remote = usePoll(() => api.remoteAccessStatus(), [], step === "access" || step === "intro" ? 3000 : 0);
  const ready = net?.kind === "ready" ? net : null;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !document.querySelector(".modal-backdrop")) props.onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const recheck = async () => {
    const s = await provider.detect().catch(() => null);
    if (s) setNet(s);
    return s;
  };

  // From the intro, skip what's already done.
  const start = () => setStep(!ready ? "network" : accessOn(remote.data) ? "pair" : "access");
  const back = () => {
    if (step === "intro") props.onBack?.();
    else if (step === "network") setStep("intro");
    else if (step === "access") setStep("network");
    else if (step === "pair") setStep("access");
    else setStep("pair");
  };
  const n = NUMBERED.indexOf(step);

  return (
    <div className="tour-layer dim" onClick={(e) => e.stopPropagation()}>
      <div className="tour-panel phone-setup" role="dialog" aria-modal="true" aria-labelledby="phone-title">
        <div className="row" style={{ marginBottom: 4 }}>
          <h3 id="phone-title" className="tour-title grow">
            {step !== "done" ? "Use Pons from your phone" : pairing ? "Your phone is set up" : "Phone access is on"}
          </h3>
          <span className="faint small-text">
            {n >= 0 ? `Step ${n + 1} of ${NUMBERED.length}` : null}
            {n >= 0 && props.inTour ? " · " : null}
            {props.inTour && step !== "done" ? "Optional" : null}
          </span>
        </div>

        <div className="tour-panel-body phone-body">
          {step === "intro" && <Intro ready={ready} on={accessOn(remote.data)} />}

          {step === "network" && (
            <>
              <p className="muted" style={{ marginTop: 0 }}>
                Tailscale makes the private network. Put it on this Mac first, then on your phone.
              </p>
              {!net && <div className="row muted"><Spinner /> Looking for Tailscale…</div>}
              {net && net.kind !== "ready" && <provider.Join status={net} recheck={recheck} />}
              {ready && <OnNetwork status={ready} />}
              {ready && (
                <div style={{ marginTop: 14 }}>
                  <provider.Phone />
                </div>
              )}
              <ErrorBox error={netPoll.error} />
            </>
          )}

          {step === "access" && <Access status={remote.data} error={remote.error} reload={() => void remote.reload()} />}

          {step === "pair" && (
            <>
              <p className="muted" style={{ marginTop: 0 }}>
                Install the Pons phone app, then scan the code below with it. The code holds a device token for this one
                phone.
              </p>
              <div className="card phone-pair">
                <PairPhone
                  guided
                  url={remote.data?.url ?? undefined}
                  onPaired={setPairing}
                  onDone={() => setStep("done")}
                />
              </div>
            </>
          )}

          {step === "done" && <Done ready={ready} status={remote.data} pairing={pairing} />}
        </div>

        <div className="row" style={{ marginTop: 16 }}>
          {step !== "done" && <button className="btn ghost small" onClick={props.onClose}>Not now</button>}
          <span className="grow" />
          {(step !== "intro" || props.onBack) && step !== "done" && (
            <button className="btn small" onClick={back}>Back</button>
          )}
          {step === "intro" && <button className="btn primary small" autoFocus onClick={start}>Set it up</button>}
          {step === "network" && (
            <button className="btn primary small" disabled={!ready} onClick={() => setStep(accessOn(remote.data) ? "pair" : "access")}
              title={ready ? undefined : "Get this Mac onto Tailscale first"}>
              Continue
            </button>
          )}
          {step === "access" && (
            <button className="btn primary small" disabled={!accessOn(remote.data)} onClick={() => setStep("pair")}
              title={accessOn(remote.data) ? undefined : "Turn on phone access first"}>
              Continue
            </button>
          )}
          {step === "pair" && !pairing && (
            <button className="btn small" onClick={() => setStep("done")}>Skip pairing</button>
          )}
          {step === "done" && <button className="btn primary small" autoFocus onClick={props.onClose}>Done</button>}
        </div>
      </div>
    </div>
  );
}

function Intro({ ready, on }: { ready: Extract<NetworkStatus, { kind: "ready" }> | null; on: boolean }) {
  return (
    <>
      <p style={{ marginTop: 0, lineHeight: 1.55 }}>
        Your phone and this Mac join a private network that only your devices can see, so you can check on agents and
        answer their questions from anywhere, while Pons stays off the public internet.
      </p>
      <p className="muted small-text">
        You'll need Tailscale (free) on this Mac and your phone, and the Pons phone app. About five minutes.
      </p>
      {ready && (
        <div className="row small-text" style={{ gap: 8, flexWrap: "wrap" }}>
          <span className="chip acc">✓ This Mac is already on Tailscale</span>
          {on && <span className="chip acc">✓ Phone access is on</span>}
          <span className="faint">{on ? "Straight to pairing." : "A few steps are already done."}</span>
        </div>
      )}
    </>
  );
}

function OnNetwork({ status }: { status: Extract<NetworkStatus, { kind: "ready" }> }) {
  return (
    <div className="phone-facts">
      <span className="chip acc">✓ This Mac is on Tailscale</span>
      <dl>
        {status.device && <><dt>Device</dt><dd>{status.device}</dd></>}
        {status.network && <><dt>Network</dt><dd>{status.network}</dd></>}
      </dl>
    </div>
  );
}

function Access({ status, error, reload }: { status: RemoteAccessStatus | null; error: string | null; reload: () => void }) {
  const action = useAction();
  const s = status;
  const turnOn = () =>
    void action.run("on", async () => {
      if (s && (s.mode === "cloudflare" || s.mode === "listen")) {
        const ok = await confirmDialog(
          `Remote access is set up for ${s.mode === "cloudflare" ? "Cloudflare Tunnel" : `a custom address (${s.listen})`}. Switch it to Tailscale? Anything that reaches ponsd that way stops working.`,
          "Switch to Tailscale",
        );
        if (!ok) return;
      }
      await api.remoteAccessSet("tailscale");
      reload();
    });
  if (!s) return <div className="row muted"><Spinner /> Checking remote access…</div>;
  const on = s.mode === "tailscale";
  const l = s.listener;
  return (
    <>
      <p className="muted" style={{ marginTop: 0 }}>
        Pons starts answering on this Mac's Tailscale address. Only your devices can reach it, and each one still needs
        its own pairing code.
      </p>
      {!on ? (
        <div className="row" style={{ gap: 12 }}>
          <button className="btn primary small" disabled={!!action.busy} onClick={turnOn}>
            {action.busy === "on" && <Spinner />} Turn on phone access
          </button>
          <span className="faint small-text">Restarts the background service; takes a moment.</span>
        </div>
      ) : !s.daemon_running ? (
        <div>The background service isn't running. Phone access starts with it: Settings › Command line tools.</div>
      ) : l?.state === "listening" ? (
        <div className="phone-facts">
          <span className="chip acc">✓ Phone access is on</span>
          {s.url && (
            <dl>
              <dt>Address</dt>
              <dd><code className="selectable">{s.url}</code></dd>
            </dl>
          )}
        </div>
      ) : l?.state === "waiting" || l?.state === "starting" || !l ? (
        <div className="row" style={{ gap: 8 }}>
          <Spinner /> Waiting for Tailscale on this Mac{l?.retry_in_secs ? ` (next try in ${l.retry_in_secs}s)` : "…"}
        </div>
      ) : (
        <div>Not listening yet: {l.detail}. Pons keeps trying.</div>
      )}
      {on && s.cf_access && (
        <div className="small-text faint" style={{ marginTop: 8 }}>
          Cloudflare Access is still required, so the phone can't connect over Tailscale. Turn it off with{" "}
          <code>pons daemon serve-remote --no-cf-access</code>.
        </div>
      )}
      <ErrorBox error={error ?? action.error} />
    </>
  );
}

function Done({ ready, status, pairing }: {
  ready: Extract<NetworkStatus, { kind: "ready" }> | null;
  status: RemoteAccessStatus | null;
  pairing: PhonePairing | null;
}) {
  return (
    <>
      <p style={{ marginTop: 0 }}>
        {pairing
          ? "Open the Pons app on your phone: your projects, chats and approvals are there."
          : "Phone access is on. Pair a phone whenever you're ready."}
      </p>
      <dl className="phone-facts-list">
        {ready?.device && <><dt>This Mac</dt><dd>{ready.device}{ready.network ? ` on ${ready.network}` : ""}</dd></>}
        {status?.url && <><dt>Address</dt><dd><code className="selectable">{status.url}</code></dd></>}
        {pairing && <><dt>Phone</dt><dd>{pairing.record.name} ({pairing.record.scope})</dd></>}
      </dl>
      <p className="muted small-text">
        Change any of this in Settings › Remote access and Pair a phone, or run this again from Help. Revoke a phone any
        time with <code>pons remote token revoke</code>.
      </p>
    </>
  );
}
