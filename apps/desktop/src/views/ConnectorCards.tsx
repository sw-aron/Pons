// Connector sign-in requests (L143): the card an agent's
// `pons_connector_signin` shows as, in the main chat, General and lane agent
// chats. Asking starts nothing: the owner's Sign in click here starts the
// CLI's own sign-in in ponsd (it opens the browser on the chat's computer),
// and Dismiss declines. The card's state comes from the chat's status
// (`connector_requests`) and, while a sign-in runs, from ponsd's list of
// sign-ins. Never a URL, code or token: the CLI keeps those.

import { useEffect, useLayoutEffect, useState } from "react";
import { api, errorText, type ChatEntry, type ConnectorClient, type ConnectorList, type ConnectorRequest } from "../api";
import { cardServer, CLIENT_LABEL, requestState } from "../connectorRules";
import { isRemote } from "../machineRoute";
import { confirmDialog, ErrorBox, Spinner } from "../ui";
import { moved } from "../waiting";
import { Said, useCountdown } from "./ApprovalCards";
import "../approvals.css";

export type ConnectorSignInEntry = Extract<ChatEntry, { kind: "connector_sign_in" }>;

export function PlugIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5"
      strokeLinecap="round" strokeLinejoin="round" aria-hidden style={{ display: "block", flex: "none" }}>
      <path d="M6 1.5v3M10 1.5v3M4 4.5h8v3a4 4 0 0 1-8 0zM8 11.5v3" />
    </svg>
  );
}

/** Poll open cards too, so a remounted card finds an existing sign-in. */
function useSignIns(active: boolean) {
  const [list, setList] = useState<ConnectorList | null>(null);
  useEffect(() => {
    if (!active) return;
    let stop = false;
    const load = () => api.connectors(false).then((l) => { if (!stop) setList(l); }).catch(() => {});
    void load();
    const id = window.setInterval(load, 1500);
    return () => { stop = true; window.clearInterval(id); };
  }, [active]);
  return list;
}

/** An agent asks the owner to sign in to an MCP server: open until it's signed in, dismissed, or expires. */
export function ConnectorSignInCard({ repo, entry: e, request, lane }: {
  repo: string;
  entry: ConnectorSignInEntry;
  /** Its record from the chat's status; missing once it's old and closed. */
  request: ConnectorRequest | undefined;
  lane: string | null;
}) {
  useCountdown();
  const [mine, setMine] = useState<ConnectorRequest | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const r = mine ?? request;
  const state = requestState(r, Date.now());
  const open = state.open;
  useLayoutEffect(moved, [open]);
  // Signing in happens on the chat's own computer, in its browser.
  const here = !isRemote(repo);
  const signIns = useSignIns(open && here);
  const running = (c: ConnectorClient) => signIns?.sign_ins.find((s) =>
    s.state === "running" && s.client === c && s.request === e.id);
  // The server the card names for each CLI (scope and project); a card from
  // before cards named one sends the CLI alone, and ponsd refuses a name
  // that means more than one server.
  const serverFor = (c: ConnectorClient) => cardServer(r, c) ?? cardServer({ servers: e.servers }, c) ?? { client: c };
  const who = e.asked_by.startsWith("agent:") ? (lane ? "The agent" : "The chat") : e.asked_by.replace(/^human:/, "");

  const signIn = async (client: ConnectorClient) => {
    if (busy) return;
    setBusy(client);
    setError(null);
    try {
      await api.connectorSignIn(e.name, serverFor(client), e.id);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  const dismiss = async () => {
    if (busy) return;
    if (!(await confirmDialog(`Dismiss? The agent hears you won't sign in to ${e.name} now.`, "Dismiss"))) return;
    setBusy("dismiss");
    setError(null);
    try {
      setMine(await api.chatConnectorDecline(repo, e.id));
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className={`chat-approval secret-card ${open ? "" : "answered"}`}>
      <div className="chat-event-head small-text">
        <PlugIcon size={13} />
        <span>{who} needs you to sign in</span>
        <span className="faint">#{e.id}</span>
      </div>
      <div className="selectable">
        <span className="mono"><Said>{e.name}</Said></span> ({e.clients.map((c) => CLIENT_LABEL[c]).join(", ")}): <Said>{e.reason}</Said>
      </div>
      {open && here && (
        <>
          <div className="faint small-text">
            Sign in opens your browser; {e.clients.length > 1 ? "each CLI keeps" : `${CLIENT_LABEL[e.clients[0]]} keeps`} the tokens
            itself. Nothing from it goes into the chat.
          </div>
          {state.lastError && <div className="small-text muted">Last try: {state.lastError}</div>}
          <div className="chat-approval-actions">
            {state.left.map((c) => {
              const waiting = running(c);
              return (
                <button key={c} type="button" className="btn small" disabled={!!busy || !!waiting} onClick={() => void signIn(c)}>
                  {busy === c || waiting ? <Spinner /> : null}
                  {waiting ? ` Finish in your browser (${CLIENT_LABEL[c]})` : ` Sign in${e.clients.length > 1 ? ` with ${CLIENT_LABEL[c]}` : ""}`}
                </button>
              );
            })}
            {e.clients.filter((c) => !state.left.includes(c)).map((c) => (
              <span key={c} className="faint small-text">Signed in with {CLIENT_LABEL[c]}</span>
            ))}
            <button type="button" className="btn ghost small" disabled={!!busy} onClick={() => void dismiss()}>
              {busy === "dismiss" ? <Spinner /> : null} Dismiss
            </button>
          </div>
        </>
      )}
      {open && !here && <div className="faint small-text">Sign in on that computer, from its Pons app (it opens its browser).</div>}
      {!open && state.outcome && (
        <div className="chat-approval-actions small-text"><span className="faint grow">{state.outcome}</span></div>
      )}
      <ErrorBox error={error} />
    </div>
  );
}
