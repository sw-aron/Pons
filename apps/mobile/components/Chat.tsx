// A chat transcript and composer, shared by the main chat (orchestrator) and
// lane agent chats. Mirrors the desktop's ChatPanel at phone size: replies as
// text, tool calls folded into one line per run, approval cards inline with
// Allow (filled) and Always allow / Deny (text), a working line, the queue,
// and Stop. A message starting with `!` runs a shell command on the Mac
// (#147); its output streams back as a shell row.
import type { ApprovalStatus, ChatApproval, ChatEntry, ChatStatus, ShellOutput } from "@pons/client";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { FlatList, KeyboardAvoidingView, Platform, Pressable, ScrollView, StyleSheet, Text, TextInput, View, type TextInputInstance } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { mono, space, useTheme } from "../lib/theme";
import { Markdown, type CodeActions } from "./Markdown";
import { Button, ErrorBox } from "./ui";

type Item =
  | { key: string; kind: "user"; text: string; from: string; ts: number }
  | { key: string; kind: "assistant"; text: string }
  | { key: string; kind: "tools"; calls: { name: string; error: boolean; detail: string }[] }
  | { key: string; kind: "line"; text: string; strong?: boolean }
  | { key: string; kind: "event"; text: string; source: string }
  | { key: string; kind: "approval"; approval: ChatApproval }
  | { key: string; kind: "shell"; shell: ShellItem };

/** A `!` command: its start, streamed output and end, as one row. */
export interface ShellItem {
  id: number;
  command: string;
  cwd: string;
  output: string;
  capped: boolean;
  end: Extract<ChatEntry, { kind: "shell_end" }> | null;
}

const SHELL_LINES = 40;

export function toolLabel(name: string): string {
  return name.replace(/^mcp__pons__/, "").replace(/^mcp__[^_]+__/, "");
}

function toolDetail(input: unknown): string {
  if (!input || typeof input !== "object") return "";
  const o = input as Record<string, unknown>;
  for (const k of ["file_path", "path", "lane", "command", "pattern", "query", "issue", "url"]) {
    if (typeof o[k] === "string") return String(o[k]).split("\n")[0].slice(0, 80);
  }
  return "";
}

const money = (n: number | null | undefined) => (typeof n === "number" ? `est. $${n.toFixed(2)}` : null);
const secs = (ms: number) => (ms < 60_000 ? `${Math.round(ms / 1000)} s` : `${Math.round(ms / 60_000)} min`);

/** Turn entries into display items. Approvals take their latest status. */
export function chatItems(entries: ChatEntry[], pending: ChatApproval[]): Item[] {
  const answers = new Map<number, { status: ApprovalStatus; by?: string | null; always?: boolean }>();
  const results = new Map<string, boolean>();
  for (const e of entries) {
    if (e.kind === "approval_answer") answers.set(e.id, { status: e.status, by: e.by, always: e.always });
    if (e.kind === "tool_result") results.set(e.id, e.is_error);
  }
  const out: Item[] = [];
  const shells = new Map<number, ShellItem>();
  const shellOf = (id: number, key: string) => {
    let sh = shells.get(id);
    if (!sh) {
      // Output whose start is outside the loaded history.
      sh = { id, command: "", cwd: "", output: "", capped: false, end: null };
      shells.set(id, sh);
      out.push({ key, kind: "shell", shell: sh });
    }
    return sh;
  };
  for (const e of entries) {
    const key = String(e.seq);
    switch (e.kind) {
      case "shell": {
        const sh = shells.get(e.id);
        if (sh) Object.assign(sh, { command: e.command, cwd: e.cwd });
        else {
          const item: ShellItem = { id: e.id, command: e.command, cwd: e.cwd, output: "", capped: false, end: null };
          shells.set(e.id, item);
          out.push({ key, kind: "shell", shell: item });
        }
        break;
      }
      case "shell_output": {
        const sh = shellOf(e.id, key);
        sh.output += e.text;
        if (e.capped) sh.capped = true;
        break;
      }
      case "shell_end":
        shellOf(e.id, key).end = e;
        break;
      case "user":
        out.push({ key, kind: "user", text: e.text, from: e.from, ts: e.ts });
        break;
      case "assistant":
        if (e.text.trim()) out.push({ key, kind: "assistant", text: e.text });
        break;
      case "tool_call": {
        const last = out[out.length - 1];
        const call = { name: toolLabel(e.name), error: results.get(e.id) === true, detail: toolDetail(e.input) };
        if (last?.kind === "tools") last.calls.push(call);
        else out.push({ key, kind: "tools", calls: [call] });
        break;
      }
      case "event":
        out.push({ key, kind: "event", text: e.text, source: e.source });
        break;
      case "notice":
        out.push({ key, kind: "line", text: e.text });
        break;
      case "turn_end": {
        const parts: string[] = [];
        if (e.stopped) parts.push("Stopped");
        else if (e.error || (e.exit_code !== null && e.exit_code !== 0)) parts.push(`Failed${e.error ? `: ${e.error}` : ` (exit ${e.exit_code})`}`);
        else parts.push("Done");
        if (e.duration_ms) parts.push(secs(e.duration_ms));
        const cost = money(e.usage?.cost_usd);
        if (cost) parts.push(cost);
        out.push({ key, kind: "line", text: parts.join(" · "), strong: parts[0] !== "Done" });
        break;
      }
      case "approval_request": {
        const live = pending.find((p) => p.id === e.id);
        const answer = answers.get(e.id);
        const approval: ChatApproval = live ?? {
          id: e.id,
          category: e.category,
          tool: e.tool,
          input: e.input,
          summary: e.summary,
          requester: e.requester,
          lane: e.lane,
          created_at: e.ts,
          expires_at: 0,
          status: answer?.status ?? "expired",
          answered_by: answer?.by,
          always: answer?.always,
        };
        out.push({ key, kind: "approval", approval });
        break;
      }
      default:
        break;
    }
  }
  return out;
}

export function approvalTitle(a: Pick<ChatApproval, "category" | "tool" | "requester" | "lane">): string {
  const who = a.requester === "agent" ? `The agent in ${a.lane ?? "a lane"}` : "The chat";
  if (a.category === "protected_paths") return `${who} wants to land changes to protected files`;
  if (a.category === "secrets") return `${who} wants to land what look like secrets`;
  return `${who} wants to use ${toolLabel(a.tool)}`;
}

export function ApprovalCard({
  approval,
  onAnswer,
  canAnswer,
  cantWhy,
  showRepo,
}: {
  approval: ChatApproval;
  onAnswer: (allow: boolean, always: boolean) => Promise<void>;
  canAnswer: boolean;
  cantWhy?: string;
  showRepo?: string;
}) {
  const t = useTheme();
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const answer = async (name: string, allow: boolean, always: boolean) => {
    setBusy(name);
    setErr(null);
    try {
      await onAnswer(allow, always);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  const pending = approval.status === "pending";
  return (
    <View style={[s.card, { backgroundColor: pending ? t.accSoft : t.raised, borderColor: pending ? t.accBorder : t.border }]}>
      {showRepo && <Text style={[s.meta, { color: t.text3 }]}>{showRepo}</Text>}
      <Text style={[s.cardTitle, { color: t.text }]}>{approvalTitle(approval)}</Text>
      {!!approval.summary && (
        <Text selectable numberOfLines={6} style={[s.summary, { color: t.text2 }]}>
          {approval.summary}
        </Text>
      )}
      {pending ? (
        canAnswer ? (
          <View style={s.answerRow}>
            <Button title="Allow" kind="primary" busy={busy === "allow"} disabled={!!busy} onPress={() => void answer("allow", true, false)} />
            {approval.category === "tool" && (
              <Button title="Always allow" kind="ghost" busy={busy === "always"} disabled={!!busy} onPress={() => void answer("always", true, true)} />
            )}
            <Button title="Deny" kind="ghost" busy={busy === "deny"} disabled={!!busy} onPress={() => void answer("deny", false, false)} />
          </View>
        ) : (
          <Text style={[s.meta, { color: t.text2 }]}>{cantWhy ?? "Answering needs an admin token."}</Text>
        )
      ) : (
        <Text style={[s.meta, { color: t.text2 }]}>
          {approval.status === "allowed" ? (approval.always ? "✓ Always allowed" : "✓ Allowed") : approval.status === "denied" ? "✕ Denied" : approval.status === "cancelled" ? "Cancelled" : "Expired"}
          {approval.answered_by ? ` by ${approval.answered_by.replace(/^human:/, "")}` : ""}
        </Text>
      )}
      {err && <ErrorBox message={err} />}
    </View>
  );
}

function ShellRow({ shell: sh, running, onStop, onRun, onOutput }: {
  shell: ShellItem;
  running: boolean;
  onStop?: (id: number) => Promise<void>;
  onRun?: (command: string) => Promise<void>;
  onOutput?: (id: number) => Promise<ShellOutput>;
}) {
  const t = useTheme();
  const [all, setAll] = useState<ShellOutput | null>(null);
  const [busy, setBusy] = useState<"stop" | "all" | "again" | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const act = async (name: "stop" | "all" | "again", f: () => Promise<void>) => {
    setBusy(name);
    setErr(null);
    try {
      await f();
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  const lines = sh.output.replace(/\n$/, "").split("\n");
  const cut = lines.length > SHELL_LINES;
  let text = cut ? lines.slice(-SHELL_LINES).join("\n") : lines.join("\n");
  if (sh.end?.tail) text += `${text ? "\n" : ""}…\n${sh.end.tail.replace(/\n$/, "")}`;
  const more = cut || sh.capped || !!sh.end?.tail;
  // The phone shows at most the last 200 KB of "all".
  const LIMIT = 200_000;
  const allText = all ? all.output.slice(-LIMIT) : "";
  const shown = all ? (all.truncated || all.output.length > LIMIT ? "… (earlier output cut)\n" : "") + allText.replace(/\n$/, "") : text;
  const how = running ? "running" : !sh.end ? "ended" : sh.end.stopped ? "stopped" : sh.end.exit_code === null ? "ended" : `exit ${sh.end.exit_code}`;
  return (
    <View style={[s.shell, { borderColor: t.border }]}>
      <View style={s.shellHead}>
        <Text selectable numberOfLines={2} style={[s.shellCommand, { color: t.text }]}>
          <Text style={{ color: t.text3 }}>$ </Text>
          {sh.command || `command ${sh.id}`}
        </Text>
        <Text style={[s.meta, { color: how === "running" ? t.accText : how === "exit 0" ? t.text3 : t.text }]}>
          {how}
          {sh.end ? ` · ${secs(sh.end.duration_ms)}` : ""}
        </Text>
      </View>
      {(shown || running) && (
        <ScrollView horizontal style={[s.shellOut, { backgroundColor: t.raised }]}>
          <Text selectable style={[s.shellText, { color: t.text2 }]}>
            {shown || " "}
          </Text>
        </ScrollView>
      )}
      <View style={s.shellActions}>
        {more && !all && <Text style={[s.meta, { color: t.text3, flex: 1 }]}>Showing the end of its output.</Text>}
        {(more || all) && onOutput && (
          <Button title={all ? "Show less" : "Show all"} kind="ghost" busy={busy === "all"} disabled={!!busy}
            onPress={() => void act("all", async () => setAll(all ? null : await onOutput(sh.id)))} />
        )}
        {running && onStop && (
          <Button title="Stop" kind="ghost" busy={busy === "stop"} disabled={!!busy} onPress={() => void act("stop", () => onStop(sh.id))} />
        )}
        {!running && sh.command && onRun && (
          <Button title="Run again" kind="ghost" busy={busy === "again"} disabled={!!busy} onPress={() => void act("again", () => onRun(sh.command))} />
        )}
      </View>
      {!!sh.end?.note && <Text style={[s.meta, { color: t.text3 }]}>{sh.end.note}</Text>}
      {err && <ErrorBox message={err} />}
    </View>
  );
}

function ToolLine({ calls }: { calls: { name: string; error: boolean; detail: string }[] }) {
  const t = useTheme();
  const [open, setOpen] = useState(false);
  const names = [...new Set(calls.map((c) => c.name))];
  return (
    <Pressable onPress={() => setOpen(!open)} style={s.tools} accessibilityRole="button">
      <Text style={[s.toolsText, { color: t.text3 }]}>
        {open ? "▾" : "▸"} {calls.length === 1 ? "Used" : `${calls.length} tool calls:`} {names.slice(0, 4).join(", ")}
        {names.length > 4 ? "…" : ""}
        {calls.some((c) => c.error) ? "  ! error" : ""}
      </Text>
      {open &&
        calls.map((c, i) => (
          <Text key={i} numberOfLines={1} style={[s.toolDetail, { color: c.error ? t.text : t.text2 }]}>
            {c.error ? "! " : "· "}
            {c.name}
            {c.detail ? `  ${c.detail}` : ""}
          </Text>
        ))}
    </Pressable>
  );
}

export interface ChatViewProps {
  entries: ChatEntry[];
  status: ChatStatus | null;
  error?: string | null;
  /** null: may send. Otherwise why not (shown instead of the composer). */
  cantSend: string | null;
  canAnswer: boolean;
  onSend(text: string): Promise<void>;
  onStop?(): Promise<void>;
  onAnswer(id: number, allow: boolean, always: boolean): Promise<void>;
  /** Above the transcript (session line, links). */
  header?: ReactNode;
  placeholder?: string;
  empty?: string;
  /** Prefilled message (e.g. "Work on issue #12"). */
  initialText?: string;
  /** Focus the composer once loaded when the transcript is empty (a fresh session). */
  autoFocus?: boolean;
  /** `!` commands (#147): run on the Mac in the chat's directory. Unset: no
   * `!` and no Run here (they need an admin token). */
  onRun?(command: string): Promise<void>;
  onRunStop?(id: number): Promise<void>;
  onRunOutput?(id: number): Promise<ShellOutput>;
  /** Where `!` commands run, for the hint ("the repo", "the lane"). */
  runWhere?: string;
}

export function ChatView(p: ChatViewProps) {
  const t = useTheme();
  const insets = useSafeAreaInsets();
  const list = useRef<FlatList<Item>>(null);
  const [text, setText] = useState(p.initialText ?? "");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());
  const atBottom = useRef(true);
  const input = useRef<TextInputInstance>(null);
  const focused = useRef(false);
  const pending = useMemo(() => (p.status?.approvals ?? []).filter((a) => a.status === "pending"), [p.status]);
  const items = useMemo(() => chatItems(p.entries, pending), [p.entries, pending]);
  const running = !!p.status?.running;
  const shellRunning = useMemo(() => new Set((p.status?.shells ?? []).filter((x) => x.running).map((x) => x.id)), [p.status]);
  const shellMode = !!p.onRun && text.startsWith("!");
  const actions = useMemo<CodeActions>(() => ({
    run: p.onRun
      ? async (command: string) => {
          await p.onRun!(command);
          atBottom.current = true;
        }
      : undefined,
  }), [p.onRun]);

  // Ready to type: once the status is in, focus an empty session's composer (once).
  const loaded = !!p.status;
  useEffect(() => {
    if (!p.autoFocus || focused.current || !loaded || p.cantSend) return;
    focused.current = true;
    if (items.length === 0 || p.initialText) input.current?.focus();
  }, [p.autoFocus, loaded, p.cantSend, items.length, p.initialText]);

  useEffect(() => {
    if (!running) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [running]);

  const send = async () => {
    const body = text.trim();
    if (!body) return;
    setSending(true);
    setSendError(null);
    try {
      if (shellMode) {
        const command = body.slice(1).trim();
        if (!command) throw new Error("Type a command after the !");
        await p.onRun!(command);
      } else await p.onSend(body);
      setText("");
      atBottom.current = true;
    } catch (e) {
      setSendError(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  };

  const stop = async () => {
    if (!p.onStop) return;
    setStopping(true);
    try {
      await p.onStop();
    } catch (e) {
      setSendError(e instanceof Error ? e.message : String(e));
    } finally {
      setStopping(false);
    }
  };

  const started = p.status?.turn_started_at ?? null;
  const working = running
    ? pending.length > 0
      ? "Waiting for your approval"
      : `Working${started ? ` · ${secs(Math.max(0, now - started))}` : "…"}`
    : null;

  const render = ({ item }: { item: Item }) => {
    switch (item.kind) {
      case "user": {
        const mine = item.from.startsWith("human:");
        return (
          <View style={[s.userRow, !mine && { justifyContent: "flex-start" }]}>
            <View style={[s.bubble, { backgroundColor: mine ? t.accSoft : t.raised, borderColor: mine ? t.accBorder : t.border }]}>
              {!mine && <Text style={[s.meta, { color: t.text3 }]}>{item.from}</Text>}
              <Text selectable style={[s.userText, { color: t.text }]}>
                {item.text}
              </Text>
            </View>
          </View>
        );
      }
      case "assistant":
        return (
          <View style={s.assistant}>
            <Markdown text={item.text} actions={actions} />
          </View>
        );
      case "tools":
        return <ToolLine calls={item.calls} />;
      case "event":
        return (
          <View style={[s.event, { borderColor: t.border }]}>
            <Text style={[s.meta, { color: t.text3 }]}>Pons event · {item.source}</Text>
            <Text selectable style={{ color: t.text2, fontSize: 14, lineHeight: 20 }}>
              {item.text}
            </Text>
          </View>
        );
      case "line":
        return <Text style={[s.line, { color: item.strong ? t.text : t.text3, fontWeight: item.strong ? "600" : "400" }]}>{item.text}</Text>;
      case "shell":
        return (
          <ShellRow
            shell={item.shell}
            // Not in the status yet (just started) counts as running until it ends.
            running={!item.shell.end && (shellRunning.has(item.shell.id) || !p.status)}
            onStop={p.onRunStop}
            onRun={actions.run}
            onOutput={p.onRunOutput}
          />
        );
      case "approval":
        return (
          <ApprovalCard
            approval={item.approval}
            canAnswer={p.canAnswer}
            onAnswer={(allow, always) => p.onAnswer(item.approval.id, allow, always)}
          />
        );
    }
  };

  const queue = p.status?.queue ?? [];
  return (
    <KeyboardAvoidingView style={[s.fill, { backgroundColor: t.bg }]} behavior={Platform.OS === "ios" ? "padding" : undefined} keyboardVerticalOffset={90}>
      <FlatList
        ref={list}
        data={items}
        keyExtractor={(i) => i.key}
        renderItem={render}
        contentContainerStyle={s.content}
        ListHeaderComponent={
          <>
            {p.header}
            {p.error && <ErrorBox message={p.error} />}
          </>
        }
        ListEmptyComponent={<Text style={[s.line, { color: t.text3, marginTop: space.xl }]}>{p.empty ?? "No messages yet."}</Text>}
        ListFooterComponent={working ? <Text style={[s.working, { color: t.accText }]}>● {working}</Text> : undefined}
        onScroll={(e) => {
          const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
          atBottom.current = contentOffset.y + layoutMeasurement.height >= contentSize.height - 80;
        }}
        scrollEventThrottle={100}
        onContentSizeChange={() => atBottom.current && list.current?.scrollToEnd({ animated: false })}
        keyboardShouldPersistTaps="handled"
      />
      <View style={[s.composer, { borderTopColor: t.border, backgroundColor: t.bg, paddingBottom: Math.max(insets.bottom, space.sm) }]}>
        {queue.length > 0 && (
          <Text numberOfLines={2} style={[s.meta, { color: t.text2 }]}>
            Queued ({queue.length}): {queue.map((q) => q.text).join(" · ")}
          </Text>
        )}
        {sendError && <ErrorBox message={sendError} />}
        {shellMode && (
          <Text numberOfLines={2} style={[s.meta, { color: t.text3 }]}>
            Runs as you on your Mac, in {p.runWhere ?? "the repo"}. The chat sees the output with your next message.
          </Text>
        )}
        {p.cantSend ? (
          <Text style={[s.meta, { color: t.text2, paddingVertical: space.sm }]}>{p.cantSend}</Text>
        ) : (
          <View style={s.inputRow}>
            <TextInput
              ref={input}
              style={[s.input, shellMode && { fontFamily: mono, fontSize: 14 }, { color: t.text, backgroundColor: t.raised, borderColor: t.border }]}
              placeholder={p.placeholder ?? (running ? (p.status?.live ? "It sees this at its next step" : "Queued until this turn ends") : p.onRun ? "Message, or ! to run a command" : "Message")}
              placeholderTextColor={t.text3}
              value={text}
              onChangeText={setText}
              multiline
              editable={!sending}
            />
            {running && p.onStop && !text.trim() ? (
              <Button title="Stop" kind="ghost" busy={stopping} disabled={stopping} onPress={() => void stop()} />
            ) : (
              <Button title={shellMode ? "Run" : "Send"} kind="primary" busy={sending} disabled={sending || !text.trim()} onPress={() => void send()} />
            )}
          </View>
        )}
      </View>
    </KeyboardAvoidingView>
  );
}

const s = StyleSheet.create({
  fill: { flex: 1 },
  content: { padding: space.lg, gap: space.md, paddingBottom: space.xl },
  userRow: { flexDirection: "row", justifyContent: "flex-end" },
  bubble: { maxWidth: "88%", borderRadius: 14, borderWidth: StyleSheet.hairlineWidth, paddingHorizontal: space.md, paddingVertical: space.sm, gap: 2 },
  userText: { fontSize: 15, lineHeight: 21 },
  assistant: { paddingRight: space.lg },
  tools: { gap: 3 },
  toolsText: { fontSize: 13 },
  toolDetail: { fontFamily: mono, fontSize: 12, paddingLeft: space.md },
  event: { borderLeftWidth: 2, paddingLeft: space.md, gap: 2 },
  line: { fontSize: 12, textAlign: "center" },
  working: { fontSize: 13, fontWeight: "600", marginTop: space.sm },
  meta: { fontSize: 12 },
  card: { borderRadius: 12, borderWidth: StyleSheet.hairlineWidth, padding: space.md, gap: space.sm },
  cardTitle: { fontSize: 15, fontWeight: "600", lineHeight: 21 },
  summary: { fontFamily: mono, fontSize: 12, lineHeight: 18 },
  answerRow: { flexDirection: "row", flexWrap: "wrap", gap: space.sm },
  shell: { borderLeftWidth: 2, paddingLeft: space.md, gap: space.xs },
  shellHead: { flexDirection: "row", alignItems: "flex-start", gap: space.sm },
  shellCommand: { flex: 1, fontFamily: mono, fontSize: 13, lineHeight: 19 },
  shellOut: { borderRadius: 8, padding: space.sm, maxHeight: 320 },
  shellText: { fontFamily: mono, fontSize: 12, lineHeight: 17 },
  shellActions: { flexDirection: "row", alignItems: "center", justifyContent: "flex-end", flexWrap: "wrap", gap: space.xs },
  composer: { borderTopWidth: StyleSheet.hairlineWidth, paddingHorizontal: space.md, paddingTop: space.sm, gap: space.xs },
  inputRow: { flexDirection: "row", alignItems: "flex-end", gap: space.sm },
  input: { flex: 1, minHeight: 42, maxHeight: 140, borderRadius: 20, borderWidth: StyleSheet.hairlineWidth, paddingHorizontal: space.md, paddingTop: 11, paddingBottom: 11, fontSize: 15 },
});
