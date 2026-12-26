import { workerNotice } from "../../../packages/pons-client/src/workerNotice.ts";
// A chat transcript and composer, shared by the main chat (orchestrator) and
// lane agent chats. Mirrors the desktop's ChatPanel at phone size: replies as
// text, tool calls folded into one line per run, approval cards inline with
// Allow (filled) and Always allow / Deny (text), question cards for
// AskUserQuestion (options, Other, Submit), a working line, the queue,
// and Stop. A message starting with `!` runs a shell command on the Mac
// (#147); its output streams back as a shell row.
//
// Where the host takes attachments (the main chat), the composer's photo
// button attaches pictures and puts an `[Image #n]` token at the cursor
// (#156), kept in step with the chips like on the desktop. Sent messages
// show their tokens in the accent color with the attachments below: photos
// as thumbnails read back from the Mac (#199, `chatAttachment` by message id
// and index; small JPEGs, cached for the session), tap one for full size;
// other files by name.
//
// A person's message no turn has yet (queued, or sent mid-turn and waiting
// for the turn's next step, L103) can be taken back where the host allows it
// (the main chat, #183): Edit and Unsend under its bubble, or long-press it.
// Edit puts its text and attachments back in the composer, read back from
// the Mac (#199), whichever device sent them. One that can't be read back,
// or is too big to send from the phone, is left out (after asking) and its
// token removed.
import {
  chatCost,
  waitingMessages,
  askQuestions,
  emptyPick,
  questionAnswers,
  togglePick,
  typeOther,
  insertTokens,
  removeAttachmentToken,
  splitAttachmentTokens,
  syncAttachmentTokens,
  type ApprovalStatus,
  type AttachmentInput,
  type ChatApproval,
  renumberAttachmentTokens,
  type ChatAttachment,
  type ChatAttachmentData,
  type ChatEntry,
  type ChatQueued,
  type ChatStatus,
  type QuestionPick,
  type ShellOutput,
} from "@pons/client";
import * as ImagePicker from "expo-image-picker";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ActivityIndicator, FlatList, Image, KeyboardAvoidingView, Modal, Platform, Pressable, ScrollView, StyleSheet, Text, TextInput, View, type TextInputInstance } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import type { ThreadMemory } from "../lib/threadMemory";
import { choose, confirm } from "../lib/confirm";
import { activity, brief, eventSummary, stepSummary, taskProgress, type Activity } from "../lib/chatActivity";
import { mono, space, useTheme } from "../lib/theme";
import { Markdown, type CodeActions } from "./Markdown";
import { SecretRequestCard, type SecretActions, type SecretRequestEntry } from "./Secrets";
import { Button, ErrorBox } from "./ui";

type Step = { key: string; kind: "assistant"; text: string } | { key: string; kind: "tools"; calls: Activity[] };
type Item =
  | { key: string; kind: "user"; text: string; from: string; ts: number; attachments: ChatAttachment[] }
  | Step
  | { key: string; kind: "progress"; steps: Step[]; title: string }
  | { key: string; kind: "line"; text: string; strong?: boolean; decision?: number }
  | { key: string; kind: "event"; text: string; source: string }
  | { key: string; kind: "approval"; approval: ChatApproval }
  | { key: string; kind: "shell"; shell: ShellItem }
  | { key: string; kind: "secret"; entry: SecretRequestEntry };

/** A `!` command: its start, streamed output and end, as one row. */
export interface ShellItem {
  agent?: boolean;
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

const money = (n: number | null | undefined) => (typeof n === "number" ? chatCost(n) : null);
const secs = (ms: number) => (ms < 60_000 ? `${Math.round(ms / 1000)} s` : `${Math.round(ms / 60_000)} min`);

/** Leave the final reply visible. Never fold past a message, card, error or command. */
function foldAgentSteps(items: Item[]) {
  const final = items.at(-1);
  if (final?.kind !== "assistant") return;
  let start = items.length - 1;
  while (start > 0) {
    const step = items[start - 1];
    if (step.kind !== "assistant" && step.kind !== "tools") break;
    if (step.kind === "tools" && step.calls.some(c => c.failed || c.agent)) break;
    start--;
  }
  const steps = items.slice(start, -1) as Step[];
  if (steps.length < 2) return;
  const calls = steps.flatMap(step => step.kind === "tools" ? step.calls : []);
  const title = stepSummary(calls, steps.flatMap(step => step.kind === "assistant" ? [step.text] : []));
  items.splice(start, steps.length, { key: steps[0].key + "-progress", kind: "progress", steps, title });
}

/** Turn entries into display items. Approvals take their latest status. */
export function chatItems(entries: ChatEntry[], pending: ChatApproval[], agent = false): Item[] {
  const answers = new Map<number, { status: ApprovalStatus; by?: string | null; always?: boolean; answers?: Record<string, string> | null; message?: string | null }>();
  const results = new Map<string, Extract<ChatEntry, { kind: "tool_result" }>>();
  const calls = new Set<string>();
  const spoken = new Set<number>();
  // Messages taken back before the chat saw them (#183).
  const unsent = new Set<number>();
  for (const e of entries) {
    if (e.kind === "approval_answer") answers.set(e.id, { status: e.status, by: e.by, always: e.always, answers: e.answers, message: e.message });
    if (e.kind === "tool_result") results.set(e.id, e);
    if (e.kind === "tool_call") calls.add(e.id);
    if (e.kind === "assistant" && e.turn !== undefined && e.text.trim()) spoken.add(e.turn);
    if (e.kind === "message_unsent") unsent.add(e.id);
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
        if (sh) Object.assign(sh, { command: e.command, cwd: e.cwd, agent: e.by?.startsWith("agent:") });
        else {
          const item: ShellItem = { id: e.id, command: e.command, cwd: e.cwd, agent: e.by?.startsWith("agent:"), output: "", capped: false, end: null };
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
        if (unsent.has(e.seq)) break;
        out.push({ key, kind: "user", text: e.text, from: e.from, ts: e.ts, attachments: e.attachments ?? [] });
        break;
      case "assistant":
        if (e.text.trim()) out.push({ key, kind: "assistant", text: e.text });
        break;
      case "tool_result":
      case "tool_call": {
        if (e.kind === "tool_result" && calls.has(e.id)) break;
        const last = out[out.length - 1];
        const call = activity(toolLabel(e.name ?? "Tool"), e.kind === "tool_call" ? e.input : undefined, results.get(e.id));
        if (!call.agent && last?.kind === "tools" && !last.calls[0].agent) last.calls.push(call);
        else out.push({ key, kind: "tools", calls: [call] });
        break;
      }
      case "event":
        if (!taskProgress(e)) out.push({ key, kind: "event", text: e.text, source: e.source });
        break;
      case "notice": {
        const followUp = /^Decision (\d+) · (?:You asked|Explanation): /.exec(e.text);
        out.push({ key, kind: "line", text: e.text, decision: followUp ? Number(followUp[1]) : undefined });
        break;
      }
      case "turn_end": {
        if ((e.turn === undefined || !spoken.has(e.turn)) && e.result?.trim()) out.push({ key: key + "-result", kind: "assistant", text: e.result });
        if (agent && !e.stopped && !e.error && e.exit_code === 0) foldAgentSteps(out);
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
        // Transcript answers can arrive before the next status refresh.
        // An old pending snapshot must not keep a settled card actionable.
        const approval: ChatApproval = live && !answer ? live : {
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
          answers: answer?.answers,
          message: answer?.message,
        };
        out.push({ key, kind: "approval", approval });
        break;
      }
      case "secret_request":
        out.push({ key, kind: "secret", entry: e });
        break;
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
  if (a.category === "question") return `${who} has a question`;
  return `${who} wants to use ${toolLabel(a.tool)}`;
}

export function ApprovalCard(props: {
  approval: ChatApproval;
  onAnswer: (allow: boolean, always: boolean) => Promise<void>;
  /** Answer a question (null dismisses it); without it, questions can't be answered here. */
  onReply?: (answers: Record<string, string> | null) => Promise<void>;
  canAnswer: boolean;
  cantWhy?: string;
  showRepo?: string;
}) {
  if (props.approval.category === "question") return <QuestionCard {...props} />;
  return <PermissionCard {...props} />;
}

function PermissionCard({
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

// A question from AskUserQuestion: each question's options (one, or any for
// multi-select), an Other field, then Submit. Never answered for the owner;
// Dismiss tells the run they didn't answer.
function QuestionCard({
  approval,
  onReply,
  canAnswer,
  cantWhy,
  showRepo,
}: {
  approval: ChatApproval;
  onReply?: (answers: Record<string, string> | null) => Promise<void>;
  canAnswer: boolean;
  cantWhy?: string;
  showRepo?: string;
}) {
  const t = useTheme();
  const questions = useMemo(() => askQuestions(approval.input), [approval.input]);
  const [picks, setPicks] = useState<QuestionPick[]>(() => questions.map(emptyPick));
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const pending = approval.status === "pending";
  const answers = questionAnswers(questions, picks);
  const setPick = (i: number, p: QuestionPick) => setPicks((all) => all.map((x, j) => (j === i ? p : x)));
  const send = async (name: string, value: Record<string, string> | null) => {
    if (!onReply) return;
    if (!value && !(await confirm("Dismiss the question?", "The chat hears you didn't answer.", "Dismiss", true))) return;
    setBusy(name);
    setErr(null);
    try {
      await onReply(value);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  const done = approval.answers ?? null;
  return (
    <View style={[s.card, { backgroundColor: pending ? t.accSoft : t.raised, borderColor: pending ? t.accBorder : t.border }]}>
      {showRepo && <Text style={[s.meta, { color: t.text3 }]}>{showRepo}</Text>}
      <Text style={[s.cardTitle, { color: t.text }]}>{approvalTitle(approval)}</Text>
      {questions.map((q, i) => {
        const pick = picks[i] ?? emptyPick();
        const answered = done?.[q.id ?? q.question];
        return (
          <View key={i} style={s.question}>
            {!!q.header && <Text style={[s.qHeader, { color: t.text3 }]}>{q.header.toUpperCase()}{q.multiSelect ? " · pick any" : ""}</Text>}
            <Text selectable style={[s.qText, { color: t.text }]}>{q.question}</Text>
            {pending && canAnswer && onReply ? (
              <>
                {q.options.map((o) => {
                  const on = pick.labels.includes(o.label);
                  return (
                    <Pressable
                      key={o.label}
                      accessibilityRole={q.multiSelect ? "checkbox" : "radio"}
                      accessibilityState={{ checked: on }}
                      disabled={!!busy}
                      onPress={() => setPick(i, togglePick(q, pick, o.label))}
                      style={[s.option, { borderColor: on ? t.acc : t.border }]}
                    >
                      <Text style={[s.optionMark, { color: on ? t.acc : t.text3 }]}>{q.multiSelect ? (on ? "☑" : "☐") : on ? "◉" : "○"}</Text>
                      <View style={{ flex: 1 }}>
                        <Text style={{ color: t.text, fontSize: 15 }}>{o.label}</Text>
                        {!!o.description && <Text style={[s.meta, { color: t.text2 }]}>{o.description}</Text>}
                      </View>
                    </Pressable>
                  );
                })}
                <TextInput
                  secureTextEntry={q.isSecret}
                  value={pick.other}
                  onChangeText={(v) => setPick(i, typeOther(q, pick, v))}
                  placeholder="Other…"
                  placeholderTextColor={t.text3}
                  editable={!busy}
                  style={[s.other, { color: t.text, borderColor: pick.other.trim() ? t.acc : t.border }]}
                />
              </>
            ) : (
              <Text selectable style={[s.meta, { color: t.text2 }]}>
                {answered ? `→ ${q.isSecret ? "••••••" : answered}` : q.options.map((o) => o.label).join(" · ")}
              </Text>
            )}
          </View>
        );
      })}
      {pending ? (
        canAnswer && onReply ? (
          <View style={s.answerRow}>
            <Button title="Submit" kind="primary" busy={busy === "submit"} disabled={!!busy || !answers} onPress={() => void send("submit", answers)} />
            <Button title="Dismiss" kind="ghost" busy={busy === "dismiss"} disabled={!!busy} onPress={() => void send("dismiss", null)} />
          </View>
        ) : (
          <Text style={[s.meta, { color: t.text2 }]}>{onReply ? cantWhy ?? "Answering needs an admin token." : "Answer it in the chat."}</Text>
        )
      ) : (
        <Text style={[s.meta, { color: t.text2 }]}>
          {approval.status === "allowed" ? "✓ Answered" : approval.status === "denied" ? "Dismissed" : approval.status === "cancelled" ? "Cancelled" : "Expired, not answered"}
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
  const [expanded, setExpanded] = useState(false);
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
  const fold = !running && sh.end?.exit_code === 0 && !sh.end.stopped && (more || lines.length > 3 || shown.length > 240);
  const how = running ? "running" : !sh.end ? "ended" : sh.end.stopped ? "stopped" : sh.end.exit_code === null ? "ended" : `exit ${sh.end.exit_code}`;
  return (
    <View style={[s.shell, { borderColor: t.border }]}>
      <View style={s.shellHead}>
        <Text selectable numberOfLines={2} style={[s.shellCommand, { color: t.text }]}>
          <Text style={{ color: t.text3 }}>{sh.agent ? "GPT $ " : "$ "}</Text>
          {sh.command || `command ${sh.id}`}
        </Text>
        <Text style={[s.meta, { color: how === "running" ? t.accText : how === "exit 0" ? t.text3 : t.text }]}>
          {how}
          {sh.end ? ` · ${secs(sh.end.duration_ms)}` : ""}
        </Text>
      </View>
      {(!fold || expanded) && (shown || running) && (
        <ScrollView horizontal style={[s.shellOut, { backgroundColor: t.raised }]}>
          <Text selectable style={[s.shellText, { color: t.text2 }]}>
            {shown || " "}
          </Text>
        </ScrollView>
      )}
      <View style={s.shellActions}>
        {fold && <Button kind="ghost" title={expanded ? "Hide output" : "Show output"} onPress={() => setExpanded(!expanded)} />}
        {(!fold || expanded) && more && !all && <Text style={[s.meta, { color: t.text3, flex: 1 }]}>Showing the end of its output.</Text>}
        {(!fold || expanded) && (more || all) && onOutput && (
          <Button title={all ? "Show less" : "Show all"} kind="ghost" busy={busy === "all"} disabled={!!busy}
            onPress={() => void act("all", async () => setAll(all ? null : await onOutput(sh.id)))} />
        )}
        {running && onStop && (
          <Button title="Stop" kind="ghost" busy={busy === "stop"} disabled={!!busy} onPress={() => void act("stop", () => onStop(sh.id))} />
        )}
        {!running && !sh.agent && sh.command && onRun && (
          <Button title="Run again" kind="ghost" busy={busy === "again"} disabled={!!busy} onPress={() => void act("again", () => onRun(sh.command))} />
        )}
      </View>
      {!!sh.end?.note && <Text style={[s.meta, { color: t.text3 }]}>{sh.end.note}</Text>}
      {err && <ErrorBox message={err} />}
    </View>
  );
}

function Disclosure({ title, children, strong = false }: { title: string; children: ReactNode; strong?: boolean }) {
  const t = useTheme();
  const [open, setOpen] = useState(false);
  return (
    <View style={s.tools}>
      <Pressable onPress={() => setOpen(!open)} accessibilityRole="button" accessibilityState={{ expanded: open }}
        style={{ paddingVertical: 5, flexDirection: "row", gap: 7 }} hitSlop={5}>
        <Text style={{ color: t.text2 }}>{open ? "▾" : "▸"}</Text>
        <Text numberOfLines={open ? undefined : 2} style={[s.toolsText, { flex: 1, lineHeight: 18, color: strong ? t.text : t.text2, fontWeight: strong ? "600" : "400" }]}>
          {title}
        </Text>
      </Pressable>
      {open && <View style={{ paddingLeft: 16, gap: 8 }}>{children}</View>}
    </View>
  );
}

function ToolLine({ calls }: { calls: Activity[] }) {
  const t = useTheme();
  const failed = calls.filter(c => c.failed).length;
  const title = calls.length === 1 ? calls[0].title :
    calls.length + " steps · " + [...new Set(calls.map(c => c.title.split(" · ")[0]))].slice(0, 3).join(", ");
  if (calls.length === 1 && !calls[0].detail && !failed) return <Text style={[s.toolsText, { color: t.text2 }]}>{title}</Text>;
  return (
    <Disclosure title={(failed ? "! " + failed + " failed · " : "") + title} strong={failed > 0 || calls[0].agent}>
      {calls.map((c, i) => (
        <View key={i}>
          {(calls.length > 1 || !c.detail) && <Text selectable style={{ color: t.text, fontSize: 14 }}>{c.failed ? "! " : ""}{c.title}</Text>}
          {!!c.detail && <Text selectable style={{ color: t.text2, fontSize: 14, lineHeight: 20 }}>{c.detail}</Text>}
        </View>
      ))}
    </Disclosure>
  );
}

function EventRow({ text, source }: { text: string; source: string }) {
  const t = useTheme();
  const event = eventSummary(text, source);
  const summary = event.title + " · " + event.line;
  return (
    <View style={[s.event, { borderColor: t.border }]}>
      {event.details || event.instructions || summary.length > 120 ? (
        <Disclosure title={summary} strong={/fail|error/i.test(text)}>
          <Text selectable style={{ color: t.text2 }}>{event.details || event.line}</Text>
          {!!event.instructions && <Text selectable style={{ color: t.text2 }}>Your instructions{"\n"}{event.instructions}</Text>}
        </Disclosure>
      ) : <Text selectable style={{ color: t.text2, fontSize: 14 }}>{summary}</Text>}
    </View>
  );
}

export interface ChatViewProps {
  entries: ChatEntry[];
  status: ChatStatus | null;
  error?: string | null;
  /** null: may send. Otherwise why not (shown instead of the composer). */
  cantSend: string | null;
  canAnswer: boolean;
  /** Resolves to the sent message's id where known. */
  onSend(text: string, attachments: AttachmentInput[]): Promise<number | void>;
  /** Take back a message no turn has yet (#183); unset where the host can't. */
  onUnsend?(id: number): Promise<ChatQueued>;
  /** Read back a stored attachment (#199): a thumbnail, or `full` the
   * stored file. Unset: attachments show by name and Edit can't restore them. */
  onAttachment?(message: number, index: number, opts?: { full?: boolean }): Promise<ChatAttachmentData>;
  /** Names this chat (host, repo), to key its cached thumbnails. */
  chatKey?: string;
  /** Show the photo button (the host takes attachments in this chat). */
  canAttach?: boolean;
  onStop?(): Promise<void>;
  renderPending?(approval: ChatApproval): ReactNode;
  onAnswer?(approval: ChatApproval, allow: boolean, always: boolean): Promise<void>;
  /** Answer a question (AskUserQuestion); null dismisses it. */
  onReply?(approval: ChatApproval, answers: Record<string, string> | null): Promise<void>;
  /** Above the transcript (session line, links). */
  header?: ReactNode;
  /** Above the composer, whatever the scroll position (decisions, L116). */
  aboveComposer?: ReactNode;
  onDecision?(id: number): void;
  placeholder?: string;
  empty?: string;
  /** Prefilled message (e.g. "Work on issue #12"). */
  initialText?: string;
  memory?: ThreadMemory;
  /** Focus the composer once loaded when the transcript is empty (a fresh session). */
  autoFocus?: boolean;
  /** `!` commands (#147): run on the Mac in the chat's directory. Unset: no
   * `!` and no Run here (they need an admin token). */
  onRun?(command: string): Promise<void>;
  onRunStop?(id: number): Promise<void>;
  onRunOutput?(id: number): Promise<ShellOutput>;
  /** Where `!` commands run, for the hint ("the repo", "the lane"). */
  runWhere?: string;
  /** Answer secret requests (L120): fill, decline, delete. Unset: the cards
   * say only the owner can (they need an admin token). */
  secrets?: SecretActions;
  /** The lane whose agent chat this is (secret scopes); null: a main chat or General. */
  lane?: string | null;
}

/** The most attachments a message takes (the host's limit). */
const MAX_FILES = 10;
/** The host takes request bodies up to 4 MB; leave room for the rest. */
const MAX_DATA_CHARS = 3_500_000;

interface Picked extends AttachmentInput {
  key: string;
  mime: string;
  uri: string;
}

/** Thumbnails read back from the Mac (#199), as `data:` URLs by
 * `chatKey:message:index`, so scrolling and refreshes don't fetch them again.
 * A failed fetch is forgotten, to retry on the next render. */
const thumbs = new Map<string, Promise<string>>();
const THUMBS_KEPT = 200;
function thumbFor(key: string, load: () => Promise<ChatAttachmentData>): Promise<string> {
  let hit = thumbs.get(key);
  if (!hit) {
    hit = load().then((d) => `data:${d.mime};base64,${d.data}`);
    hit.catch(() => thumbs.delete(key));
    thumbs.set(key, hit);
    while (thumbs.size > THUMBS_KEPT) thumbs.delete(thumbs.keys().next().value!);
  }
  return hit;
}
const isImage = (mime: string) => /^image\/(png|jpeg|gif|webp)$/.test(mime);

/** A stored photo in a sent message: its thumbnail, tap for full size. */
function AttachmentThumb(props: { cacheKey: string; n: number; name: string; load: () => Promise<ChatAttachmentData>; onOpen(uri: string | null): void }) {
  const t = useTheme();
  const [uri, setUri] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true;
    thumbFor(props.cacheKey, props.load).then(
      (u) => { if (live) setUri(u); },
      () => { if (live) setFailed(true); },
    );
    return () => { live = false; };
  }, [props.cacheKey]);
  return (
    <Pressable onPress={() => props.onOpen(uri)} accessibilityRole="imagebutton" accessibilityLabel={`Image ${props.n}: ${props.name}. Tap for full size`}
      style={[s.photo, { borderColor: t.border, backgroundColor: t.raised }]}>
      {uri ? <Image source={{ uri }} style={s.photoImg} resizeMode="cover" />
        : failed ? <Text numberOfLines={3} style={[s.meta, { color: t.text3, padding: 4 }]}>{props.name}</Text>
        : <ActivityIndicator size="small" color={t.text3} />}
      <Text style={[s.photoNum, { color: "#fff" }]}>#{props.n}</Text>
    </Pressable>
  );
}

/** Full size (#199): the thumbnail at once, the stored image when it arrives. */
function PhotoViewer(props: { photo: { name: string; thumb: string | null; load: () => Promise<ChatAttachmentData> } | null; onClose(): void }) {
  const [full, setFull] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const insets = useSafeAreaInsets();
  const photo = props.photo;
  useEffect(() => {
    setFull(null);
    setError(null);
    if (!photo) return;
    let live = true;
    photo.load().then(
      (d) => { if (live) setFull(`data:${d.mime};base64,${d.data}`); },
      (e) => { if (live) setError(e instanceof Error ? e.message : String(e)); },
    );
    return () => { live = false; };
  }, [photo]);
  const uri = full ?? photo?.thumb ?? null;
  return (
    <Modal visible={!!photo} transparent animationType="fade" onRequestClose={props.onClose} supportedOrientations={["portrait", "landscape"]}>
      <Pressable onPress={props.onClose} accessibilityRole="button" accessibilityLabel="Close" style={s.viewer}>
        {uri ? <Image source={{ uri }} style={s.viewerImg} resizeMode="contain" /> : null}
        <View style={[s.viewerBar, { paddingTop: insets.top + space.sm }]}>
          <Text numberOfLines={1} style={{ color: "#fff", fontSize: 14, flex: 1 }}>{photo?.name}</Text>
          {!full && !error && <ActivityIndicator size="small" color="#fff" />}
          <Text style={{ color: "#fff", fontSize: 14, fontWeight: "600" }}>Done</Text>
        </View>
        {error && <Text style={[s.viewerError, { paddingBottom: insets.bottom + space.md }]}>{error}</Text>}
      </Pressable>
    </Modal>
  );
}

export function ChatView(p: ChatViewProps) {
  const t = useTheme();
  const insets = useSafeAreaInsets();
  const list = useRef<FlatList<Item>>(null);
  const [text, setText] = useState(p.memory?.text ?? p.initialText ?? "");
  const restoreOffset = useRef(p.memory?.offset);
  useEffect(() => {
    if (p.memory) p.memory.text = text;
  }, [text, p.memory]);
  const [files, setFiles] = useState<Picked[]>([]);
  const latest = useRef({ text, files });
  latest.current = { text, files };
  const selection = useRef({ start: text.length, end: text.length });
  const [caret, setCaret] = useState<{ start: number; end: number } | undefined>(undefined);
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());
  const atBottom = useRef(true);
  // Opening the chat lands on the latest message: until the list has settled
  // (rows keep measuring in), every size change scrolls to the end.
  const settling = useRef(true);
  const settleTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Scrolled up: how many items were shown when the reader left the bottom,
  // so new ones below can be announced with a jump button.
  const [away, setAway] = useState(false);
  const seen = useRef(0);
  const input = useRef<TextInputInstance>(null);
  const focused = useRef(false);
  const pending = useMemo(() => (p.status?.approvals ?? []).filter((a) => a.status === "pending"), [p.status]);
  const progress = useMemo(() => p.entries.filter((e): e is Extract<ChatEntry, { kind: "event" }> => taskProgress(e)), [p.entries]);
  const independent = !!p.renderPending;
  const items = useMemo(() => {
    const rows = chatItems(p.entries, pending, !!p.lane);
    if (independent && pending.length) {
      // The entry can predate the loaded page. Never revive an answer
      // already present in a newer transcript than our status.
      const seen = new Set<number>();
      for (const e of p.entries) {
        if (e.kind === "approval_request" || e.kind === "approval_answer") seen.add(e.id);
      }
      for (const approval of pending) {
        if (!seen.has(approval.id)) rows.push({ kind: "approval", key: "pending-" + approval.id, approval });
      }
    }
    return rows;
  }, [p.entries, pending, p.lane, independent]);
  useEffect(() => { if (atBottom.current) seen.current = items.length; }, [items.length]);
  useEffect(() => () => { if (settleTimer.current) clearTimeout(settleTimer.current); }, []);
  const unseen = away ? Math.max(0, items.length - seen.current) : 0;
  const toBottom = () => {
    atBottom.current = true;
    if (p.memory) delete p.memory.offset;
    seen.current = items.length;
    setAway(false);
    list.current?.scrollToEnd({ animated: true });
  };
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
  // Queued only behind a running turn; otherwise a message is starting one
  // and shows as a normal bubble with a quiet "starting…" (#144).
  const waiting = useMemo(() => waitingMessages(p.status), [p.status]);
  const starting = useMemo(() => new Set(waiting.starting), [waiting]);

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

  const putText = (next: string, nextFiles: Picked[], at?: number) => {
    latest.current = { text: next, files: nextFiles };
    setText(next);
    setFiles(nextFiles);
    if (at !== undefined) {
      selection.current = { start: at, end: at };
      setCaret({ start: at, end: at });
    }
  };

  const attach = async () => {
    setSendError(null);
    const room = MAX_FILES - latest.current.files.length;
    if (room <= 0) {
      setSendError(`A message takes at most ${MAX_FILES} attachments.`);
      return;
    }
    const picked = await ImagePicker.launchImageLibraryAsync({
      mediaTypes: ["images"],
      allowsMultipleSelection: true,
      selectionLimit: room,
      base64: true,
      quality: 0.6,
      exif: false,
    });
    if (picked.canceled) return;
    const stamp = Date.now();
    const added: Picked[] = picked.assets
      .filter((a) => !!a.base64)
      .slice(0, room)
      .map((a, i) => {
        // The picker hands back JPEG data unless the photo is a GIF or PNG kept as is.
        const mime = a.mimeType ?? "image/jpeg";
        const ext = mime === "image/png" ? "png" : mime === "image/gif" ? "gif" : "jpg";
        return { key: `${stamp}-${i}`, name: a.fileName || `photo-${stamp}${i ? `-${i}` : ""}.${ext}`, mime, data: a.base64!, uri: a.uri };
      });
    if (!added.length) return;
    const { text: cur, files: prev } = latest.current;
    const total = [...prev, ...added].reduce((n, f) => n + f.data.length, 0);
    if (total > MAX_DATA_CHARS) {
      setSendError("Those photos are too big to send from the phone together (about 2.5 MB at most). Pick fewer.");
      return;
    }
    const next = insertTokens(cur, selection.current.start, added, prev.length + 1);
    putText(next.text, [...prev, ...added], next.caret);
  };

  const removeFile = (key: string) => {
    const { text: cur, files: prev } = latest.current;
    const i = prev.findIndex((f) => f.key === key);
    if (i < 0) return;
    putText(removeAttachmentToken(cur, prev, i), prev.filter((f) => f.key !== key));
  };

  const onChangeText = (value: string) => {
    const { text: prevText, files: prev } = latest.current;
    const synced = prev.length ? syncAttachmentTokens(prevText, value, prev) : null;
    if (!synced) {
      latest.current = { text: value, files: prev };
      setText(value);
      setCaret(undefined);
      return;
    }
    putText(synced.text, prev.filter((_, i) => synced.keep[i]));
  };

  const send = async () => {
    const body = text.trim();
    if (!body && !files.length) return;
    setSending(true);
    setSendError(null);
    try {
      if (shellMode) {
        const command = body.slice(1).trim();
        if (!command) throw new Error("Type a command after the !");
        if (files.length) throw new Error("Attachments can't go with a ! command.");
        await p.onRun!(command);
      } else {
        await p.onSend(body, files.map(({ name, mime, data }) => ({ name, mime, data })));
      }
      putText("", []);
      atBottom.current = true;
    } catch (e) {
      setSendError(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  };

  // Read a message's attachments back from the Mac for Edit (#199), as
  // composer files, within what the phone can send in one message. `keep[i]`
  // says whether attachment i came back.
  const readBack = async (id: number, attachments: ChatAttachment[]) => {
    const got = await Promise.all(
      attachments.map((_, i) => (p.onAttachment ? p.onAttachment(id, i, { full: true }).catch(() => null) : Promise.resolve(null))),
    );
    let room = MAX_DATA_CHARS;
    const files: Picked[] = [];
    const keep = got.map((d, i) => {
      if (!d || d.data.length > room) return false;
      room -= d.data.length;
      files.push({ key: `${id}-${i}-${Date.now()}`, name: d.name, mime: d.stored_mime, data: d.data, uri: `data:${d.stored_mime};base64,${d.data}` });
      return true;
    });
    return { files, keep };
  };

  // Edit or Unsend a message no turn has yet (#183, L103). Edit asks before
  // replacing a draft, and before dropping attachments it can't put back.
  const [takingBack, setTakingBack] = useState<number | null>(null);
  const takeBack = async (id: number, edit: boolean, attachments: ChatAttachment[]) => {
    if (!p.onUnsend || p.cantSend || takingBack !== null) return;
    if (edit) {
      const { text: cur, files: curFiles } = latest.current;
      if ((cur.trim() || curFiles.length) && !(await confirm(
        "Replace your draft?",
        "Edit puts this message in the composer instead of what you're writing.",
        "Replace",
      ))) return;
    }
    setTakingBack(id);
    setSendError(null);
    try {
      // Read the files back first: the host keeps them after unsending, but
      // asking now lets the person keep the message if some won't come back.
      const back = edit && attachments.length ? await readBack(id, attachments) : { files: [], keep: [] as boolean[] };
      const missing = back.keep.filter((k) => !k).length;
      if (missing && !(await confirm(
        back.files.length ? `Edit without ${missing === 1 ? "one attachment" : `${missing} attachments`}?` : "Edit the text only?",
        `${missing === 1 ? "One attachment" : `${missing} attachments`} couldn't be read back from your Mac, or ${missing === 1 ? "is" : "are"} too big to send from the phone. Attach ${missing === 1 ? "it" : "them"} again if you still want ${missing === 1 ? "it" : "them"}.`,
        "Edit",
      ))) return;
      const message = await p.onUnsend(id);
      if (edit) {
        // Tokens of attachments that didn't come back would point at nothing;
        // the rest are renumbered by their new place.
        const body = missing ? renumberAttachmentTokens(message.text, attachments, back.keep).replace(/ {2,}/g, " ").trim() : message.text;
        putText(body, back.files, body.length);
        input.current?.focus();
      }
    } catch (e) {
      setSendError(e instanceof Error ? e.message : String(e));
    } finally {
      setTakingBack(null);
    }
  };
  const [viewing, setViewing] = useState<{ name: string; thumb: string | null; load: () => Promise<ChatAttachmentData> } | null>(null);
  const ask = async (id: number, attachments: ChatAttachment[]) => {
    const picked = await choose(
      "Queued message",
      "The chat hasn't read it yet. Edit puts it back in the composer; Unsend takes it back.",
      [
        { value: "edit", label: "Edit" },
        { value: "unsend", label: "Unsend" },
      ],
    );
    if (picked) await takeBack(id, picked === "edit", attachments);
  };
  // Messages no turn has, and which of them wait for the turn's next step.
  const takeable = useMemo(() => new Set([...waiting.queued, ...waiting.starting]), [waiting]);
  const nextStep = useMemo(
    () => new Set(running ? (p.status?.queue ?? []).filter((q) => q.next_step && !q.sent).map((q) => q.id) : []),
    [running, p.status],
  );
  const queuedIds = useMemo(() => new Set(waiting.queued), [waiting]);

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
      ? pending.some((a) => a.category === "question")
        ? "Waiting for your answer"
        : "Waiting for your approval"
      : `Working${started ? ` · ${secs(Math.max(0, now - started))}` : "…"}`
    : null;

  const render = ({ item }: { item: Item }) => {
    switch (item.kind) {
      case "user": {
        const mine = item.from.startsWith("human:");
        if (item.from.startsWith("agent:") && !item.attachments.length && (item.text.includes("\n") || item.text.length > 110)) {
          return <Disclosure title={item.from.slice(6) + " · " + brief(item.text)}>
            <Markdown text={item.text} actions={actions} />
          </Disclosure>;
        }
        const id = Number(item.key);
        const canTake = !!p.onUnsend && !p.cantSend && mine && takeable.has(id);
        const busy = takingBack === id;
        return (
          <View style={[s.userRow, !mine && { justifyContent: "flex-start" }]}>
            <Pressable
              onLongPress={canTake ? () => void ask(id, item.attachments) : undefined}
              disabled={!canTake || busy}
              delayLongPress={350}
              accessibilityHint={canTake ? "Long-press to edit or unsend" : undefined}
              style={[s.bubble, { backgroundColor: mine ? t.accSoft : t.raised, borderColor: mine ? t.accBorder : t.border, opacity: busy ? 0.5 : 1 }]}>
              {!mine && <Text style={[s.meta, { color: t.text3 }]}>{item.from}</Text>}
              {!!item.text && (
                <Text selectable style={[s.userText, { color: t.text }]}>
                  {splitAttachmentTokens(item.text).map((part, i) =>
                    typeof part === "string" || !item.attachments[part.n - 1] ? (
                      typeof part === "string" ? part : part.token
                    ) : (
                      <Text key={i} style={{ color: t.accText, fontWeight: "600" }}>
                        {part.token}
                      </Text>
                    ),
                  )}
                </Text>
              )}
              {p.onAttachment && item.attachments.some((a) => isImage(a.mime)) && (
                <View style={s.photos}>
                  {item.attachments.map((a, i) => {
                    if (!isImage(a.mime)) return null;
                    const load = () => p.onAttachment!(id, i);
                    return (
                      <AttachmentThumb key={a.path} cacheKey={`${p.chatKey ?? ""}:${id}:${i}`} n={i + 1} name={a.name} load={load}
                        onOpen={(thumb) => setViewing({ name: a.name, thumb, load: () => p.onAttachment!(id, i, { full: true }) })} />
                    );
                  })}
                </View>
              )}
              {item.attachments.map((a, i) =>
                p.onAttachment && isImage(a.mime) ? null : (
                  <Text key={a.path} numberOfLines={1} style={[s.meta, { color: t.text2 }]}>
                    #{i + 1} {a.name}
                  </Text>
                ),
              )}
            </Pressable>
            {(canTake || starting.has(id) || queuedIds.has(id)) && (
              <View style={s.userActions}>
                {queuedIds.has(id) && (
                  <Text style={[s.meta, { color: t.text3 }]}>{nextStep.has(id) ? "sends at the next step" : "queued"}</Text>
                )}
                {starting.has(id) && <Text style={[s.meta, { color: t.text3 }]}>starting…</Text>}
                {canTake && (
                  <>
                    <Pressable onPress={() => void takeBack(id, true, item.attachments)} disabled={busy} hitSlop={8}
                      accessibilityRole="button" accessibilityLabel="Edit this message">
                      <Text style={[s.meta, s.action, { color: t.accText }]}>Edit</Text>
                    </Pressable>
                    <Pressable onPress={() => void takeBack(id, false, item.attachments)} disabled={busy} hitSlop={8}
                      accessibilityRole="button" accessibilityLabel="Unsend this message">
                      <Text style={[s.meta, s.action, { color: t.accText }]}>Unsend</Text>
                    </Pressable>
                  </>
                )}
              </View>
            )}
          </View>
        );
      }
      case "assistant":
        return (
          <View style={s.assistant}>
            <Markdown text={item.text} actions={actions} />
          </View>
        );
      case "progress":
        return <Disclosure title={item.title}>
          {item.steps.map(step => step.kind === "tools"
            ? <ToolLine key={step.key} calls={step.calls} />
            : <Markdown key={step.key} text={step.text} actions={actions} />)}
        </Disclosure>;
      case "tools":
        return <ToolLine calls={item.calls} />;
      case "event":
        return <EventRow text={item.text} source={item.source} />;
      case "line": {
        const result = workerNotice(item.text);
        if (result) return <View style={{ gap: space.xs, paddingVertical: space.sm }}>
          <Text selectable style={{ color: t.text, fontSize: 16, fontWeight: "600" }}>{result.heading}</Text>
          {!!result.body && <Text selectable style={{ color: t.text, fontSize: 16, lineHeight: 23 }}>{result.body}</Text>}
        </View>;
        if (item.decision !== undefined) {
          const id = item.decision;
          return <View style={{ gap: space.xs, paddingVertical: space.sm }}>
            <Text selectable style={{ color: t.text, fontSize: 16, lineHeight: 23 }}>{item.text}</Text>
            {p.onDecision && p.status?.decisions?.some(d => d.id === id) &&
              <Button title={`View decision ${id}`} onPress={() => p.onDecision?.(id)} />}
          </View>;
        }
        return <Text style={[s.line, { color: item.strong ? t.text : t.text3, fontWeight: item.strong ? "600" : "400" }]}>{item.text}</Text>;
      }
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
      case "approval": {
        if (item.approval.status === "pending" && p.renderPending) {
          const request = p.renderPending(item.approval);
          if (request) return request;
        }
        const card = (
          <ApprovalCard
            key={JSON.stringify([item.approval.id, item.approval.created_at])}
            approval={item.approval}
            canAnswer={p.canAnswer && !!p.onAnswer}
            onAnswer={(allow, always) => p.onAnswer!(item.approval, allow, always)}
            onReply={p.onReply ? (answers) => p.onReply!(item.approval, answers) : undefined}
          />
        );
        if (item.approval.status === "pending" || item.approval.category === "question") return card;
        return <Disclosure title={item.approval.status + " · " + (brief(item.approval.summary) || toolLabel(item.approval.tool))}
          strong={item.approval.status !== "allowed"}>{card}</Disclosure>;
      }
      case "secret":
        return (
          <SecretRequestCard
            entry={item.entry}
            request={p.status?.secret_requests?.find((r) => r.id === item.entry.id)}
            chat={{ lane: p.lane ?? null, general: !!p.status?.general }}
            actions={p.secrets}
          />
        );
    }
  };

  const queue = (p.status?.queue ?? []).filter((q) => waiting.queued.includes(q.id));
  return (
    <KeyboardAvoidingView style={[s.fill, { backgroundColor: t.bg }]} behavior={Platform.OS === "ios" ? "padding" : undefined} keyboardVerticalOffset={90}>
      <View style={s.fill}>
      <FlatList
        ref={list}
        data={items}
        keyExtractor={(i) => i.key}
        renderItem={render}
        contentContainerStyle={s.content}
        ListHeaderComponent={
          <>
            {p.header}
            {progress.length > 0 && <Disclosure title={`Task activity · ${progress.length}`}>
              {progress.map(e => <Text key={e.seq} selectable style={[s.toolsText, { color: t.text2 }]}>{e.text}</Text>)}
            </Disclosure>}
            {p.error && <ErrorBox message={p.error} />}
          </>
        }
        ListEmptyComponent={<Text style={[s.line, { color: t.text3, marginTop: space.xl }]}>{p.empty ?? "No messages yet."}</Text>}
        ListFooterComponent={<>
          {running && !p.error && p.status?.prose_preview && p.status.turn === p.status.prose_preview.turn &&
            <Text selectable style={[s.line, { color: t.text }]}>{p.status.prose_preview.text}</Text>}
          {working && <Text style={[s.working, { color: t.accText }]}>● {working}</Text>}
        </>}
        onScroll={(e) => {
          if (settling.current) return;
          const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
          const bottom = contentOffset.y + layoutMeasurement.height >= contentSize.height - 80;
          if (p.memory) p.memory.offset = bottom ? undefined : Math.max(0, contentOffset.y);
          atBottom.current = bottom;
          if (bottom) seen.current = items.length;
          setAway(!bottom);
        }}
        // The reader dragging the list ends the settling scroll-to-end.
        onScrollBeginDrag={() => { settling.current = false; }}
        scrollEventThrottle={100}
        initialNumToRender={Math.min(Math.max(items.length, 10), 60)}
        onContentSizeChange={() => {
          if (!(settling.current || atBottom.current)) return;
          if (settling.current && restoreOffset.current !== undefined) {
            list.current?.scrollToOffset({ offset: restoreOffset.current, animated: false });
            atBottom.current = false;
          } else {
            list.current?.scrollToEnd({ animated: false });
          }
          if (settling.current && items.length) {
            if (settleTimer.current) clearTimeout(settleTimer.current);
            settleTimer.current = setTimeout(() => { settling.current = false; }, 600);
          }
        }}
        keyboardShouldPersistTaps="handled"
      />
      {unseen > 0 && (
        <Pressable onPress={toBottom} style={[s.jump, { backgroundColor: t.raised, borderColor: t.border }]}
          accessibilityRole="button" accessibilityLabel="Scroll to the latest message">
          <Text style={{ color: t.accText, fontSize: 13, fontWeight: "600" }}>
            {unseen === 1 ? "1 new message" : `${unseen} new messages`} ↓
          </Text>
        </Pressable>
      )}
      </View>
      <View style={[s.composer, { borderTopColor: t.border, backgroundColor: t.bg, paddingBottom: Math.max(insets.bottom, space.sm) }]}>
        {p.aboveComposer}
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
          <>
          {files.length > 0 && (
            <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerStyle={s.chips} keyboardShouldPersistTaps="handled">
              {files.map((f, i) => (
                <View key={f.key} style={[s.chip, { borderColor: t.border, backgroundColor: t.raised }]}>
                  {isImage(f.mime) ? <Image source={{ uri: f.uri }} style={s.thumb} />
                    : <Text numberOfLines={1} style={[s.meta, { color: t.text2, maxWidth: 120 }]}>{f.name}</Text>}
                  <Text style={[s.meta, { color: t.text2 }]}>#{i + 1}</Text>
                  <Pressable onPress={() => removeFile(f.key)} hitSlop={8} accessibilityLabel={`Remove image ${i + 1}`}>
                    <Text style={[s.meta, { color: t.text3 }]}>✕</Text>
                  </Pressable>
                </View>
              ))}
            </ScrollView>
          )}
          <View style={s.inputRow}>
            {p.canAttach && (
              <Pressable
                onPress={() => void attach()}
                disabled={sending}
                hitSlop={6}
                accessibilityLabel="Attach photos"
                style={[s.attach, { borderColor: t.border }]}
              >
                <Text style={{ color: t.text2, fontSize: 20, lineHeight: 22 }}>+</Text>
              </Pressable>
            )}
            <TextInput
              ref={input}
              style={[s.input, shellMode && { fontFamily: mono, fontSize: 14 }, { color: t.text, backgroundColor: t.raised, borderColor: t.border }]}
              placeholder={p.placeholder ?? (running ? (p.status?.live ? "Sends at its next step" : "Queued until this turn ends") : p.onRun ? "Message, or ! to run a command" : "Message")}
              placeholderTextColor={t.text3}
              value={text}
              onChangeText={onChangeText}
              selection={caret}
              onSelectionChange={(e) => {
                selection.current = e.nativeEvent.selection;
                if (caret) setCaret(undefined);
              }}
              multiline
              editable={!sending}
            />
            {running && p.onStop && !text.trim() && !files.length ? (
              <Pressable onPress={() => void stop()} disabled={stopping} hitSlop={6} accessibilityRole="button" accessibilityLabel="Stop"
                style={[s.round, { borderWidth: StyleSheet.hairlineWidth, borderColor: t.border, opacity: stopping ? 0.5 : 1 }]}>
                {stopping ? <ActivityIndicator size="small" color={t.text2} /> : <View style={[s.stopMark, { backgroundColor: t.text }]} />}
              </Pressable>
            ) : (() => {
              // Round, like the + and the field's ends.
              const off = sending || (shellMode ? !text.trim() : !text.trim() && !files.length);
              return (
                <Pressable onPress={() => void send()} disabled={off} hitSlop={6} accessibilityRole="button"
                  accessibilityLabel={shellMode ? "Run" : "Send"}
                  style={[s.round, { backgroundColor: t.acc, opacity: off && !sending ? 0.4 : 1 }]}>
                  {sending ? <ActivityIndicator size="small" color="#fff" />
                    : <Text style={s.sendMark}>{shellMode ? "▶" : "↑"}</Text>}
                </Pressable>
              );
            })()}
          </View>
          </>
        )}
      </View>
      <PhotoViewer photo={viewing} onClose={() => setViewing(null)} />
    </KeyboardAvoidingView>
  );
}

const s = StyleSheet.create({
  fill: { flex: 1 },
  jump: {
    position: "absolute", bottom: space.md, alignSelf: "center", borderRadius: 999, borderWidth: StyleSheet.hairlineWidth,
    paddingHorizontal: space.md, paddingVertical: space.sm,
    shadowColor: "#000", shadowOpacity: 0.25, shadowRadius: 8, shadowOffset: { width: 0, height: 2 }, elevation: 4,
  },
  content: { padding: space.lg, gap: space.md, paddingBottom: space.xl },
  userRow: { flexDirection: "row", justifyContent: "flex-end", flexWrap: "wrap" },
  userActions: { width: "100%", flexDirection: "row", justifyContent: "flex-end", alignItems: "center", gap: space.md, marginTop: 3 },
  action: { fontWeight: "600" },
  bubble: { maxWidth: "88%", borderRadius: 14, borderWidth: StyleSheet.hairlineWidth, paddingHorizontal: space.md, paddingVertical: space.sm, gap: 2 },
  userText: { fontSize: 15, lineHeight: 21 },
  assistant: { paddingRight: space.lg },
  tools: { gap: 3 },
  toolsText: { fontSize: 13 },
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
  question: { gap: space.xs },
  qHeader: { fontSize: 11, fontWeight: "600", letterSpacing: 0.5 },
  qText: { fontSize: 15, lineHeight: 21 },
  option: { flexDirection: "row", alignItems: "flex-start", gap: space.sm, borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, paddingVertical: space.sm },
  optionMark: { fontSize: 16, lineHeight: 21 },
  other: { minHeight: 40, borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, fontSize: 15 },
  composer: { borderTopWidth: StyleSheet.hairlineWidth, paddingHorizontal: space.md, paddingTop: space.sm, gap: space.xs },
  inputRow: { flexDirection: "row", alignItems: "flex-end", gap: space.sm },
  round: { width: 42, height: 42, borderRadius: 21, alignItems: "center", justifyContent: "center" },
  sendMark: { color: "#fff", fontSize: 20, fontWeight: "700", lineHeight: 22 },
  stopMark: { width: 12, height: 12, borderRadius: 2 },
  attach: { width: 42, height: 42, borderRadius: 21, borderWidth: StyleSheet.hairlineWidth, alignItems: "center", justifyContent: "center" },
  chips: { gap: space.xs, paddingVertical: 2 },
  chip: { flexDirection: "row", alignItems: "center", gap: 6, borderRadius: 8, borderWidth: StyleSheet.hairlineWidth, paddingLeft: 3, paddingRight: 8, height: 30 },
  thumb: { width: 24, height: 24, borderRadius: 5 },
  photos: { flexDirection: "row", flexWrap: "wrap", gap: space.xs, marginTop: 4 },
  photo: { width: 96, height: 96, borderRadius: 10, borderWidth: StyleSheet.hairlineWidth, overflow: "hidden", alignItems: "center", justifyContent: "center" },
  photoImg: { position: "absolute", top: 0, left: 0, right: 0, bottom: 0 },
  photoNum: { position: "absolute", left: 5, bottom: 3, fontSize: 11, fontWeight: "700", textShadowColor: "rgba(0,0,0,0.6)", textShadowRadius: 3 },
  viewer: { flex: 1, backgroundColor: "rgba(0,0,0,0.94)", justifyContent: "center" },
  viewerImg: { width: "100%", height: "100%" },
  viewerBar: { position: "absolute", top: 0, left: 0, right: 0, flexDirection: "row", alignItems: "center", gap: space.md, paddingHorizontal: space.lg, paddingBottom: space.sm },
  viewerError: { position: "absolute", bottom: 0, left: 0, right: 0, color: "#fca5a5", fontSize: 13, textAlign: "center", paddingHorizontal: space.lg },
  input: { flex: 1, minHeight: 42, maxHeight: 140, borderRadius: 20, borderWidth: StyleSheet.hairlineWidth, paddingHorizontal: space.md, paddingTop: 11, paddingBottom: 11, fontSize: 15 },
});
