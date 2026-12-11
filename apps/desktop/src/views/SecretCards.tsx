// Secret requests (L120): the card an agent's request for a secret shows as,
// in the main chat, General and lane agent chats. The owner fills it into a
// masked field, says who may use it and for how long, and saves it; or
// declines. Once saved, the card says so and can delete it.
//
// The value lives only in the masked field while it's typed: it goes to the
// chat's computer in one request, into its keychain, and the field is
// cleared first (whether that works or not) and when the card goes away. It
// is never in a draft, the log, an error or the transcript. The card's state
// comes from the chat's status (`secret_requests`), never from the value.
//
// The field is a masked textarea, not a password input: an input drops the
// line breaks of what's pasted into it, which breaks a PEM key without a
// word. Enter saves; Shift+Enter starts a new line.
//
// What the card promises is SECRET_FORM_NOTE: kept out of the chat and the
// model's conversation; not a sandbox (a command given it gets the value).

import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { errorText, type ChatEntry, type SecretAnswered, type SecretFillInput, type SecretRequest } from "../api";
import { confirmDialog, ErrorBox, Spinner } from "../ui";
import { moved } from "../waiting";
import {
  DEFAULT_SECRET_LASTS, initialScope, SECRET_FORM_NOTE, SECRET_LASTS, secretOutcome, secretScopes, secretValueProblem,
  type SecretLasts,
} from "../../../../packages/pons-client/src/secrets";
import { Said, useCountdown } from "./ApprovalCards";
import "../approvals.css";

export type SecretRequestEntry = Extract<ChatEntry, { kind: "secret_request" }>;

/** What a chat panel can do with its secret requests (only the owner's app has these). */
export interface SecretActions {
  fill: (input: SecretFillInput) => Promise<SecretAnswered>;
  decline: (id: number) => Promise<SecretAnswered>;
  remove: (id: number) => Promise<SecretAnswered>;
}

export function KeyIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5"
      strokeLinecap="round" strokeLinejoin="round" aria-hidden style={{ display: "block", flex: "none" }}>
      <circle cx="5.5" cy="10.5" r="3" />
      <path d="M7.7 8.3 13 3M11 5l1.6 1.6M9.6 6.4l1.4 1.4" />
    </svg>
  );
}

const RANK: Record<string, number> = { open: 0, saved: 1, declined: 2, expired: 2, gone: 3 };

/** The newer of what the status says and what this card was just told. */
function latest(status: SecretRequest | undefined, mine: SecretRequest | null): SecretRequest | undefined {
  if (!mine) return status;
  if (!status) return mine;
  return (RANK[mine.status] ?? 0) > (RANK[status.status] ?? 0) ? mine : status;
}

// The masked form. Not a <form>, so the webview doesn't offer to save it as
// a password.
function SecretForm({ request, chat, actions, onDone }: {
  request: SecretRequest;
  chat: { lane: string | null; general: boolean };
  actions: SecretActions;
  /** Saved or declined: the record as it is now. */
  onDone: (r: SecretRequest) => void;
}) {
  const ids = useId();
  const [value, setValue] = useState("");
  const [scope, setScope] = useState(() => initialScope(request.scope, chat));
  const [lasts, setLasts] = useState<SecretLasts>(DEFAULT_SECRET_LASTS);
  const [busy, setBusy] = useState<"save" | "decline" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  // Gone with the card: nothing of it stays in the page.
  useEffect(() => {
    const el = field.current;
    return () => { if (el) el.value = ""; };
  }, []);
  const tooShort = secretValueProblem(value);
  const lines = value.replace(/[\r\n]+$/, "").split("\n").length;
  const scopes = secretScopes(chat);
  const save = async () => {
    if (busy) return;
    if (!value) { setError("Paste the secret first."); return; }
    if (tooShort) { setError(tooShort); return; }
    const sending = value;
    // Out of the field before anything can go wrong.
    setValue("");
    setBusy("save");
    setError(null);
    try {
      const r = await actions.fill({ id: request.id, value: sending, scope, lasts });
      onDone(r.request);
    } catch (err) {
      setError(errorText(err));
      field.current?.focus();
    } finally {
      setBusy(null);
    }
  };
  const decline = async () => {
    if (busy) return;
    if (!(await confirmDialog(`Decline? The agent hears you won't give it ${request.name}.`, "Decline"))) return;
    setValue("");
    setBusy("decline");
    setError(null);
    try {
      onDone((await actions.decline(request.id)).request);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  return (
    <div className="secret-form">
      <label className="secret-field">
        <span className="faint small-text">Secret</span>
        <textarea ref={field} className="secret-input" value={value} disabled={!!busy} rows={Math.min(lines, 4)} wrap="off"
          name={`pons-secret-${request.id}`} autoComplete="off" autoCorrect="off" autoCapitalize="off" spellCheck={false}
          data-1p-ignore="" data-lpignore="true" data-form-type="other" placeholder="Paste it here"
          aria-invalid={!!tooShort} onChange={(e) => setValue(e.target.value)}
          // Like a password field: what's in it can't be copied out.
          onCopy={(e) => e.preventDefault()} onCut={(e) => e.preventDefault()}
          onKeyDown={(e) => { if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); void save(); } }} />
      </label>
      {lines > 1 && <div className="faint small-text">{lines} lines (a key file keeps its line breaks)</div>}
      {scopes.length > 1 && (
        <div className="secret-choices small-text" role="radiogroup" aria-label="Who may use it">
          <span className="faint">Who may use it</span>
          {scopes.map((s) => (
            <label key={s.key}>
              <input type="radio" name={`${ids}-who`} checked={scope === s.key} disabled={!!busy} onChange={() => setScope(s.key)} /> {s.label}
            </label>
          ))}
        </div>
      )}
      <div className="secret-choices small-text" role="radiogroup" aria-label="How long it lasts">
        <span className="faint">Lasts</span>
        {SECRET_LASTS.map((l) => (
          <label key={l.key} title={l.title}>
            <input type="radio" name={`${ids}-lasts`} checked={lasts === l.key} disabled={!!busy} onChange={() => setLasts(l.key)} /> {l.label}
          </label>
        ))}
      </div>
      {tooShort && <div className="small-text">{tooShort}</div>}
      <div className="faint small-text">{SECRET_FORM_NOTE}</div>
      <div className="chat-approval-actions">
        <button type="button" className="btn small" disabled={!!busy || !value || !!tooShort} onClick={() => void save()}>
          {busy === "save" ? <Spinner /> : null} Save securely
        </button>
        <button type="button" className="btn ghost small" disabled={!!busy} onClick={() => void decline()}>
          {busy === "decline" ? <Spinner /> : null} Decline
        </button>
      </div>
      <ErrorBox error={error} />
    </div>
  );
}

/** An agent's request for a secret: open until the owner saves or declines it, or it expires. */
export function SecretRequestCard({ entry: e, request, chat, actions, onAnswered }: {
  entry: SecretRequestEntry;
  /** Its record from the chat's status; missing once it's old and closed. */
  request: SecretRequest | undefined;
  chat: { lane: string | null; general: boolean };
  actions: SecretActions | null;
  /** Saved or declined from this card (General's list takes it away). */
  onAnswered?: (r: SecretRequest) => void;
}) {
  useCountdown();
  const [mine, setMine] = useState<SecretRequest | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const r = latest(request, mine);
  const open = r?.status === "open";
  useLayoutEffect(moved, [open]);
  const who = e.asked_by.startsWith("agent:") ? (chat.lane ? "The agent" : "The chat") : e.asked_by.replace(/^human:/, "");
  const remove = async () => {
    if (!actions || busy || !r) return;
    if (!(await confirmDialog(`Delete the secret ${r.name}? No command gets it after this.`, "Delete"))) return;
    setBusy(true);
    setError(null);
    try {
      setMine((await actions.remove(r.id)).request);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  const outcome = secretOutcome(r, Date.now());
  return (
    <div className={`chat-approval secret-card ${open ? "" : "answered"}`}>
      <div className="chat-event-head small-text">
        <KeyIcon size={13} />
        <span>{who} asks for a secret</span>
        <span className="faint">#{e.id}</span>
      </div>
      <div className="selectable">
        <span className="mono"><Said>{e.name}</Said></span>: <Said>{e.reason}</Said>
      </div>
      {open && r && actions && <SecretForm request={r} chat={chat} actions={actions}
        onDone={(done) => { setMine(done); onAnswered?.(done); }} />}
      {open && !actions && <div className="faint small-text">Only the owner can fill it in, from the Pons app.</div>}
      {!open && outcome && (
        <div className="chat-approval-actions small-text">
          <span className="faint grow">{outcome}</span>
          {r?.status === "saved" && actions && (
            <button type="button" className="btn ghost small" disabled={busy} onClick={() => void remove()}>
              {busy ? <Spinner /> : null} Delete
            </button>
          )}
        </div>
      )}
      {r?.error && <div className="faint small-text">Deleting it from the keychain failed; Pons tries again. {r.error}</div>}
      <ErrorBox error={error} />
    </div>
  );
}
