// Secret requests (L120), as on the desktop: the card an agent's request for
// a secret shows as, in the main chat, General and lane agent chats. The
// owner fills it into a masked field, says who may use it and for how long,
// and saves it; or declines. Once saved, the card says so and can delete it.
//
// The value lives only in the masked field while it's typed: it goes to the
// chat's computer in one request, into its keychain, and the field is
// cleared first (whether that works or not) and when the card goes away. It
// is never in a draft, a log, an error or the transcript. The card's state
// comes from the chat's status (`secret_requests`), never from the value.
//
// What the card promises is SECRET_FORM_NOTE: kept out of the chat and the
// model's conversation; not a sandbox (a command given it gets the value).
import {
  DEFAULT_SECRET_LASTS,
  errorText,
  initialScope,
  SECRET_FORM_NOTE,
  SECRET_LASTS,
  secretOutcome,
  secretScopes,
  secretValueProblem,
  type ChatEntry,
  type PonsClient,
  type SecretAnswered,
  type SecretFillInput,
  type SecretLasts,
  type SecretRequest,
} from "@pons/client";
import { useEffect, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View, type TextInputInstance } from "react-native";
import { confirm } from "../lib/confirm";
import { mono, space, useTheme } from "../lib/theme";
import { Button, ErrorBox } from "./ui";

export type SecretRequestEntry = Extract<ChatEntry, { kind: "secret_request" }>;

/** What a chat can do with its secret requests (only an admin token has these). */
export interface SecretActions {
  fill(input: SecretFillInput): Promise<SecretAnswered>;
  decline(id: number): Promise<SecretAnswered>;
  remove(id: number): Promise<SecretAnswered>;
}

/** A chat's secret actions on `repo` (the host finds a lane's request by its id), refreshing after each. */
export function secretActions(client: PonsClient, repo: string, refresh: () => Promise<void>): SecretActions {
  const then = async (r: Promise<SecretAnswered>) => {
    const answered = await r;
    void refresh();
    return answered;
  };
  return {
    fill: (input) => then(client.chatSecretFill(repo, input)),
    decline: (id) => then(client.chatSecretDecline(repo, id)),
    remove: (id) => then(client.chatSecretDelete(repo, id)),
  };
}

const RANK: Record<string, number> = { open: 0, saved: 1, declined: 2, expired: 2, gone: 3 };

/** The newer of what the status says and what this card was just told. */
function latest(status: SecretRequest | undefined, mine: SecretRequest | null): SecretRequest | undefined {
  if (!mine) return status;
  if (!status) return mine;
  return (RANK[mine.status] ?? 0) > (RANK[status.status] ?? 0) ? mine : status;
}

/** Re-render every half minute, for "N min left". */
function useNow(): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);
  return now;
}

function Choices<T extends string>({ label, value, options, onChange, disabled }: {
  label: string;
  value: T;
  options: { key: T; label: string }[];
  onChange(v: T): void;
  disabled?: boolean;
}) {
  const t = useTheme();
  return (
    <View style={s.choices} accessibilityRole="radiogroup" accessibilityLabel={label}>
      <Text style={[s.meta, { color: t.text3 }]}>{label}</Text>
      <View style={s.row}>
        {options.map((o) => {
          const on = o.key === value;
          return (
            <Pressable key={o.key} onPress={() => onChange(o.key)} disabled={disabled} hitSlop={4}
              accessibilityRole="radio" aria-checked={on} accessibilityState={{ checked: on, disabled }}
              style={[s.choice, { borderColor: on ? t.accBorder : t.border, backgroundColor: on ? t.accSoft : "transparent", opacity: disabled ? 0.5 : 1 }]}>
              <Text style={{ color: on ? t.accText : t.text2, fontSize: 13, fontWeight: on ? "600" : "400" }}>{o.label}</Text>
            </Pressable>
          );
        })}
      </View>
    </View>
  );
}

function useMountedCard() {
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  return mounted;
}

function SecretForm({ request, chat, actions, onDone }: {
  request: SecretRequest;
  chat: { lane: string | null; general: boolean };
  actions: SecretActions;
  onDone(r: SecretRequest): void;
}) {
  const t = useTheme();
  const [value, setValue] = useState("");
  const [scope, setScope] = useState(() => initialScope(request.scope, chat));
  const [lasts, setLasts] = useState<SecretLasts>(DEFAULT_SECRET_LASTS);
  const [busy, setBusy] = useState<"save" | "decline" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const mounted = useMountedCard();
  const field = useRef<TextInputInstance>(null);
  // Gone with the card: nothing of it stays in the native field.
  useEffect(() => {
    const el = field.current;
    return () => el?.clear();
  }, []);
  const tooShort = secretValueProblem(value);
  const scopes = secretScopes(chat);
  const save = async () => {
    if (!mounted.current || busy) return;
    if (!value) { setError("Paste the secret first."); return; }
    if (tooShort) { setError(tooShort); return; }
    const sending = value;
    // Out of the field before anything can go wrong.
    setValue("");
    field.current?.clear();
    setBusy("save");
    setError(null);
    try {
      onDone((await actions.fill({ id: request.id, value: sending, scope, lasts })).request);
    } catch {
      // Never display a transport error that might echo request data.
      setError("Couldn’t confirm the save. Check the request before trying again.");
    } finally {
      setBusy(null);
    }
  };
  const decline = async () => {
    if (!mounted.current || busy) return;
    if (!(await confirm("Decline?", `The agent hears you won't give it ${request.name}.`, "Decline", true)) || !mounted.current) return;
    setValue("");
    field.current?.clear();
    setBusy("decline");
    setError(null);
    try {
      onDone((await actions.decline(request.id)).request);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <View style={s.form}>
      <TextInput
        ref={field}
        value={value}
        onChangeText={setValue}
        editable={!busy}
        placeholder="Paste it here"
        placeholderTextColor={t.text3}
        secureTextEntry
        autoComplete="off"
        autoCorrect={false}
        autoCapitalize="none"
        spellCheck={false}
        textContentType="none"
        importantForAutofill="no"
        returnKeyType="done"
        onSubmitEditing={() => void save()}
        style={[s.input, { color: t.text, backgroundColor: t.bg, borderColor: t.border }]}
        accessibilityLabel={`Secret value for ${request.name}`}
      />
      {scopes.length > 1 && <Choices<"chat" | "lane" | "project"> label="Who may use it" value={scope} options={scopes} onChange={setScope} disabled={!!busy} />}
      <Choices<SecretLasts> label="Lasts" value={lasts} options={SECRET_LASTS} onChange={setLasts} disabled={!!busy} />
      {tooShort && <Text style={[s.meta, { color: t.text2 }]}>{tooShort}</Text>}
      <Text style={[s.meta, { color: t.text3 }]}>{SECRET_FORM_NOTE}</Text>
      <View style={s.row}>
        <Button title="Save securely" kind="primary" busy={busy === "save"} disabled={!!busy || !value || !!tooShort} onPress={() => void save()} />
        <Button title="Decline" kind="ghost" busy={busy === "decline"} disabled={!!busy} onPress={() => void decline()} />
      </View>
      {error && <ErrorBox message={error} />}
    </View>
  );
}

/** An agent's request for a secret: open until the owner saves or declines it, or it expires. */
export function SecretRequestCard({ entry: e, request, chat, actions }: {
  entry: Pick<SecretRequestEntry, "id" | "name" | "reason" | "asked_by">;
  /** Its record from the chat's status; missing once it's old and closed. */
  request: SecretRequest | undefined;
  chat: { lane: string | null; general: boolean };
  actions?: SecretActions;
}) {
  const t = useTheme();
  const now = useNow();
  const mounted = useMountedCard();
  const [mine, setMine] = useState<SecretRequest | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const r = latest(request, mine);
  const open = r?.status === "open";
  const who = e.asked_by.startsWith("agent:") ? (chat.lane ? "The agent" : "The chat") : e.asked_by.replace(/^human:/, "");
  const remove = async () => {
    if (!actions || busy || !r) return;
    if (!(await confirm(`Delete ${r.name}?`, "No command gets it after this.", "Delete", true)) || !mounted.current) return;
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
  const outcome = secretOutcome(r, now);
  return (
    <View style={[s.card, { backgroundColor: open ? t.accSoft : t.raised, borderColor: open ? t.accBorder : t.border }]}>
      <Text style={[s.meta, { color: t.text3 }]}>{who} asks for a secret · #{e.id}</Text>
      <Text selectable style={{ color: t.text, fontSize: 15, lineHeight: 21 }}>
        <Text style={{ fontFamily: mono, fontWeight: "600" }}>{e.name}</Text>: {e.reason}
      </Text>
      {open && r && actions && <SecretForm request={r} chat={chat} actions={actions} onDone={setMine} />}
      {open && !actions && <Text style={[s.meta, { color: t.text3 }]}>Only the owner can fill it in, from the Pons app with an admin token.</Text>}
      {!open && outcome && (
        <View style={[s.row, { alignItems: "center" }]}>
          <Text style={[s.meta, { color: t.text2, flex: 1 }]}>{outcome}</Text>
          {r?.status === "saved" && actions && <Button title="Delete" kind="ghost" busy={busy} disabled={busy} onPress={() => void remove()} />}
        </View>
      )}
      {r?.error && <Text style={[s.meta, { color: t.text2 }]}>Deleting it from the keychain failed; Pons tries again. {r.error}</Text>}
      {error && <ErrorBox message={error} />}
    </View>
  );
}

const s = StyleSheet.create({
  card: { borderRadius: 12, borderWidth: StyleSheet.hairlineWidth, padding: space.md, gap: space.sm },
  form: { gap: space.sm },
  meta: { fontSize: 12, lineHeight: 17 },
  input: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 8, paddingHorizontal: space.md, paddingVertical: space.sm, fontSize: 15 },
  choices: { gap: space.xs },
  row: { flexDirection: "row", flexWrap: "wrap", gap: space.sm },
  choice: { borderWidth: 1, borderRadius: 999, paddingHorizontal: space.md, paddingVertical: 5 },
});
