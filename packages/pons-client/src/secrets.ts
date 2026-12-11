// Secret requests (L120): what the desktop and phone cards share. An agent
// asks for a secret by name and reason; the owner fills it into a masked
// field; the value goes to the chat's computer in one request
// (`chatSecretFill`), into its keychain, and the field is cleared. A card's
// record (`SecretRequest`) holds the name, reason and status, never the value.

/** A request's record, as the host's status carries it (names, never values). */
export interface SecretRequestLike {
  id: number;
  name: string;
  status: "open" | "saved" | "declined" | "expired" | "gone" | string;
  scope: "chat" | "lane" | "project" | string;
  lane?: string | null;
  lasts?: SecretLasts | null;
  expires_at?: number | null;
  closed_by?: string | null;
  uses?: number;
  gone_reason?: string | null;
  error?: string | null;
}

/** The shortest value Pons can hide in a command's output, in bytes; the host refuses shorter ones. */
export const SECRET_MIN_BYTES = 8;

function utf8Bytes(text: string): number {
  let n = 0;
  for (const ch of text) {
    const c = ch.codePointAt(0) ?? 0;
    n += c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
  }
  return n;
}

/** The value as the host keeps it: one line without the line breaks a paste brings; several lines (a PEM key) as given. */
function kept(value: string): string {
  const oneLine = value.replace(/[\r\n]+$/, "");
  return oneLine.includes("\n") ? value : oneLine;
}

/** Why `value` can't be saved, or null when it can (empty: null, the form waits for it). The host checks the same. */
export function secretValueProblem(value: string): string | null {
  const v = kept(value);
  if (!v) return null;
  if (utf8Bytes(v) < SECRET_MIN_BYTES) {
    return `At least ${SECRET_MIN_BYTES} characters: a value that short would match ordinary text, so Pons couldn't hide it in a command's output.`;
  }
  if (utf8Bytes(v) > 16 * 1024) return "That's longer than 16 KB.";
  // A key or certificate that lost its line breaks on the way (a one-line field), or came only in part.
  if (v.includes("-----BEGIN ")) {
    if (!v.includes("\n")) return "That looks like a key or certificate whose line breaks were lost (it's all on one line). Paste it again as it is.";
    if (!v.includes("-----END ")) return "That looks like only the start of a key or certificate (no -----END line). Paste all of it.";
  }
  return null;
}

/** What the card promises, and what it doesn't (keep it true: see SPEC › Secret requests). */
export const SECRET_FORM_NOTE =
  "Saved in this computer's keychain, not in the chat: it stays out of the transcript, the chat's history on your other devices and what the model is sent. The agent uses it by name in a command, and that command gets the real value, so an agent could still read it on purpose (the sandbox doesn't change that). Output that shows it is hidden.";

/** How long a saved secret lasts. */
export type SecretLasts = "once" | "hour" | "day" | "until_deleted";

export const SECRET_LASTS: { key: SecretLasts; label: string; title?: string }[] = [
  { key: "once", label: "One use", title: "It goes into one command, then it's deleted (or after 24 hours unused)" },
  { key: "hour", label: "1 hour" },
  { key: "day", label: "24 hours" },
  { key: "until_deleted", label: "Until deleted" },
];

export const DEFAULT_SECRET_LASTS: SecretLasts = "day";

/** The scopes a chat offers: General only itself; a main chat itself or the project; a lane its agents or the project. */
export function secretScopes(chat: { lane: string | null; general: boolean }): { key: "chat" | "lane" | "project"; label: string }[] {
  if (chat.general) return [{ key: "chat", label: "This chat" }];
  return chat.lane
    ? [{ key: "lane", label: "This lane" }, { key: "project", label: "The project" }]
    : [{ key: "chat", label: "This chat" }, { key: "project", label: "The project" }];
}

/** The scope a card starts on: what the agent asked for, if this chat offers it. */
export function initialScope(asked: string, chat: { lane: string | null; general: boolean }): "chat" | "lane" | "project" {
  const offered = secretScopes(chat);
  return offered.find((s) => s.key === asked)?.key ?? offered[0].key;
}

/** "this chat", "this lane's agents", "the project". */
export function secretPlaceLabel(r: Pick<SecretRequestLike, "scope" | "lane">): string {
  if (r.scope === "project") return "the project";
  return r.lane ? "this lane's agents" : "this chat";
}

/** "one use", "1 hour left", "until deleted", ... */
export function lastsLabel(r: Pick<SecretRequestLike, "lasts" | "expires_at">, now: number): string {
  if (r.lasts === "once") return "one use";
  if (r.expires_at == null) return "until deleted";
  const mins = Math.max(0, Math.ceil((r.expires_at - now) / 60_000));
  if (mins <= 0) return "expired";
  if (mins < 60) return `${mins} min left`;
  const hours = Math.round(mins / 60);
  return hours === 1 ? "1 hour left" : `${hours} hours left`;
}

/** A closed card's line: saved, declined, expired or gone. Null while open. */
export function secretOutcome(r: SecretRequestLike | undefined, now: number): string | null {
  if (!r) return "closed";
  const who = r.closed_by ? ` by ${r.closed_by.replace(/^human:/, "")}` : "";
  switch (r.status) {
    case "open":
      return null;
    case "saved":
      return `Saved${who} for ${secretPlaceLabel(r)} · ${lastsLabel(r, now)}${r.uses ? ` · used ${r.uses}×` : ""}`;
    case "declined":
      return `Declined${who}`;
    case "expired":
      return r.gone_reason === "lane closed" ? "Closed with the lane" : "Expired before anyone answered";
    case "gone":
      switch (r.gone_reason) {
        case "used":
          return "Used once and deleted";
        case "expired":
          return "Expired and deleted";
        case "replaced":
          return "Replaced by a newer one";
        case "lane closed":
          return "Deleted when the lane closed";
        case "missing":
          return "Gone from the keychain";
        default:
          return `Deleted${who}`;
      }
    default:
      return r.status;
  }
}
