// Decisions (L116): questions the chat left for you without stopping, above
// the composer as "Decisions · N" with the newest question. Tapping an option
// sends it to the chat as your message, after a few seconds to take it back;
// taps just after the panel changed are ignored (L138). The questions are the
// agent's: always plain text.
import type { Decision, DecisionChoice } from "@pons/client";
import { useFocusEffect } from "expo-router";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AppState, Pressable, ScrollView, type ScrollViewInstance, StyleSheet, Text, TextInput, View } from "react-native";
import { CLOSED_PANEL, decisionKey, newestDecision, panelRead, stillSend, tapAllowed, UNDO_MS } from "../lib/decisionRules";
import { clarify, decisionDraft } from "../lib/decisionDraft";
import { requestId } from "../lib/threadMemory";
import { useClient } from "../lib/session";
import { space, useTheme } from "../lib/theme";
import { Button, ErrorBox } from "./ui";

export interface DecisionActions {
  answer(id: number, choice: DecisionChoice): Promise<void>;
  dismiss(id: number): Promise<void>;
}

/** A tapped answer or Dismiss: waiting out Undo, on its way, or not sent. */
interface Outgoing {
  phase: "waiting" | "sending" | "failed" | "dropped";
  /** The answer; null: Dismiss. */
  answer: string | null;
  error?: string;
}

/** What was tapped, held for UNDO_MS before it's sent. Leaving the chat or the
 * app drops what's still waiting, so nothing goes while Undo can't be seen. */
function useOutbox(keys: string[]) {
  const [items, setItems] = useState<Record<string, Outgoing>>({});
  const timers = useRef(new Map<string, ReturnType<typeof setTimeout>>());

  const put = useCallback((key: string, item: Outgoing | null) => setItems((all) => {
    const { [key]: _, ...rest } = all;
    return item ? { ...rest, [key]: item } : rest;
  }), []);
  const cancel = useCallback((key: string) => {
    clearTimeout(timers.current.get(key));
    timers.current.delete(key);
  }, []);

  const send = (key: string, answer: string | null, run: () => Promise<void>) => {
    if (timers.current.has(key)) return;
    const tappedAt = Date.now();
    put(key, { phase: "waiting", answer });
    timers.current.set(key, setTimeout(async () => {
      timers.current.delete(key);
      if (!stillSend(tappedAt, Date.now())) return put(key, { phase: "dropped", answer });
      put(key, { phase: "sending", answer });
      try {
        // It stays "sending" until the decision leaves the list.
        await run();
      } catch (e) {
        put(key, { phase: "failed", answer, error: e instanceof Error ? e.message : String(e) });
      }
    }, UNDO_MS));
  };
  const undo = (key: string) => {
    cancel(key);
    put(key, null);
  };

  const drop = useCallback(() => {
    const waiting = [...timers.current.keys()];
    waiting.forEach(cancel);
    setItems((all) => {
      const next = { ...all };
      for (const key of waiting) if (next[key]) next[key] = { ...next[key], phase: "dropped" };
      return next;
    });
  }, [cancel]);
  useEffect(() => {
    const sub = AppState.addEventListener("change", (state) => { if (state === "background") drop(); });
    return () => sub.remove();
  }, [drop]);
  // Another screen on top, or this one closed.
  useFocusEffect(useCallback(() => drop, [drop]));

  // Closed elsewhere (another device, the chat withdrew it): nothing to send.
  useEffect(() => {
    for (const key of [...timers.current.keys()]) if (!keys.includes(key)) cancel(key);
    setItems((all) => Object.keys(all).every((k) => keys.includes(k))
      ? all
      : Object.fromEntries(Object.entries(all).filter(([k]) => keys.includes(k))));
  }, [keys.join()]); // eslint-disable-line react-hooks/exhaustive-deps

  return { items, send, undo };
}

export function Decisions({ repo, decisions, answer, dismiss, focusRequest, inline = false }: {
  repo: string;
  decisions: Decision[];
  focusRequest?: { id: number };
  inline?: boolean;
} & DecisionActions) {
  const t = useTheme();
  const [saved, setPanel] = useState(CLOSED_PANEL);
  // Set while rendering, so a new one never shows up in an open panel.
  const panel = panelRead(saved, decisions);
  if (panel !== saved) setPanel(panel);
  const keyOf = (d: Decision) => `${decisionKey(d)}:${d.rev ?? 0}`;
  const outbox = useOutbox(decisions.map(keyOf));

  // When the panel last appeared or moved its options.
  const changedAt = useRef(0);
  const layout = [panel.open, focusRequest?.id, ...decisions.map(keyOf), ...Object.entries(outbox.items).map(([k, o]) => `${k} ${o.phase}`)].join();
  useLayoutEffect(() => { changedAt.current = Date.now(); }, [layout]);
  // Coming back to the app shifts the layout too.
  useEffect(() => {
    const sub = AppState.addEventListener("change", (state) => { if (state === "active") changedAt.current = Date.now(); });
    return () => sub.remove();
  }, []);

  const scroll = useRef<ScrollViewInstance>(null);
  useLayoutEffect(() => {
    if (!focusRequest) return;
    setPanel(current => ({ ...current, open: true }));
    scroll.current?.scrollTo({ y: 0, animated: false });
  }, [focusRequest]);
  const latest = newestDecision(decisions);
  if (!latest) return null;
  const ordered = focusRequest
    ? [...decisions].sort((a, b) => Number(b.id === focusRequest.id) - Number(a.id === focusRequest.id))
    : decisions;
  const cards = ordered.map((d) => {
    const key = keyOf(d);
    const tap = (said: string | null, run: () => Promise<void>) => {
      if (tapAllowed(changedAt.current, Date.now())) outbox.send(key, said, run);
    };
    return (
      <DecisionItem key={key} decision={d} outgoing={outbox.items[key]} undo={() => outbox.undo(key)}
        repo={repo}
        onAsk={async choice => {
          await answer(d.id, choice);
          if (!inline) setPanel(current => ({ ...current, open: false }));
        }}
        onOption={(label) => tap(label, () => answer(d.id, { option: label, expected_rev: d.rev ?? 0 }))}
        onText={(text) => tap(text, () => answer(d.id, { text, expected_rev: d.rev ?? 0 }))}
        onDismiss={() => tap(null, () => dismiss(d.id))} />
    );
  });
  if (inline) return <>{cards}</>;
  return (
    <>
      {panel.open && (
        <ScrollView ref={scroll} style={s.panel} keyboardShouldPersistTaps="handled">
          {cards}
        </ScrollView>
      )}
      {/* With the panel closed (a new one closes it), Undo stays in reach. */}
      {!panel.open && decisions.map((d) => {
        const key = keyOf(d);
        const outgoing = outbox.items[key];
        return outgoing ? <OutgoingRow key={key} question={d.question} outgoing={outgoing} undo={() => outbox.undo(key)} /> : null;
      })}
      <Pressable onPress={() => setPanel({ ...panel, open: !panel.open })} hitSlop={8} accessibilityRole="button" accessibilityState={{ expanded: panel.open }}
        style={[s.toggle, { backgroundColor: t.accSoft, borderColor: t.accBorder }]}>
        <Text numberOfLines={1} style={{ color: t.accText, fontSize: 13, fontWeight: "600" }}>
          {panel.open ? "▾" : "▸"} Decisions · {decisions.length}
          {!panel.open && <Text style={{ color: t.text, fontWeight: "400" }}> — {latest.question}</Text>}
        </Text>
      </Pressable>
    </>
  );
}

function OutgoingRow({ question, outgoing: o, undo }: { question?: string; outgoing: Outgoing; undo: () => void }) {
  const t = useTheme();
  const what = o.answer === null ? "Dismiss" : `“${o.answer}”`;
  if (o.phase === "failed") return <ErrorBox message={question ? `${question}: ${o.error}` : (o.error ?? "")} />;
  if (o.phase === "dropped") {
    return <Text style={{ color: t.text2, fontSize: 13 }}>Not sent: {what}. You left before it went.</Text>;
  }
  const doing = o.answer === null ? "Dismissing…" : `Sending ${what}…`;
  return (
    <View style={s.row} accessibilityLiveRegion="polite">
      <Text numberOfLines={2} style={{ color: t.text2, fontSize: 13, flex: 1 }}>{doing}{question ? ` ${question}` : ""}</Text>
      {o.phase === "waiting" && <Button title="Undo" kind="ghost" onPress={undo} />}
    </View>
  );
}

function DecisionItem({ repo, decision: d, outgoing, undo, onAsk, onOption, onText, onDismiss }: {
  decision: Decision;
  outgoing?: Outgoing;
  undo: () => void;
  repo: string;
  onAsk: (choice: DecisionChoice) => Promise<void>;
  onOption: (label: string) => void;
  onText: (text: string) => void;
  onDismiss: () => void;
}) {
  const t = useTheme();
  const held = outgoing?.phase === "waiting" || outgoing?.phase === "sending";
  const draft = decisionDraft(useClient(), repo, d);
  const [other, setOther] = useState(draft.text);
  const [asking, setAsking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useFocusEffect(useCallback(() => { setOther(draft.text); }, [draft]));
  const ask = async (shortcut = false) => {
    if (draft.busy || asking || held) return;
    setAsking(true);
    setError(null);
    try {
      await clarify(draft, d.rev ?? 0, shortcut, requestId, onAsk);
      setOther(draft.text);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setAsking(false);
    }
  };
  return (
    <View style={[s.item, { borderBottomColor: t.border }]}>
      <Text selectable style={{ color: t.text, fontSize: 15, lineHeight: 21, fontWeight: "600" }}>{d.question}</Text>
      {!!d.context && <Text selectable style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>{d.context}</Text>}
      {!held && d.options.map((o, i) => {
        const recommended = o.label === d.recommended;
        return (
          <Pressable key={o.label} accessibilityRole="button" disabled={asking} onPress={() => { if (!draft.busy) onOption(o.label); }}
            style={({ pressed }) => [
              s.option,
              { borderColor: recommended ? t.acc : t.border, backgroundColor: recommended ? t.accSoft : "transparent", opacity: pressed ? 0.75 : 1 },
            ]}>
            <Text style={{ color: t.text, fontSize: 15 }}>{i + 1}. {o.label}</Text>
            {recommended && <Text style={{ color: t.accText, fontSize: 12 }}>Recommended{d.reason ? `: ${d.reason}` : ""}</Text>}
            {!!o.description && <Text style={{ color: t.text2, fontSize: 12 }}>{o.description}</Text>}
          </Pressable>
        );
      })}
      {!held && <>
        <View style={s.row}>
          <TextInput value={other} onChangeText={text => { draft.text = text; setOther(text); }}
            placeholder="Ask a follow-up…" accessibilityLabel="Ask about this decision"
            returnKeyType="send" onSubmitEditing={() => void ask()} editable={!asking}
            placeholderTextColor={t.text3} style={[s.other, { color: t.text, borderColor: t.border }]} />
          <Button title="Ask" kind="primary" busy={asking} disabled={!other.trim()} onPress={() => void ask()} />
        </View>
        <View style={[s.row, { flexWrap: "wrap" }]}>
          <Button title="Explain simply" disabled={asking} onPress={() => void ask(true)} />
          {other.trim()
            ? <Button title="Use as my answer" disabled={asking} onPress={() => { if (!draft.busy) onText(other.trim()); }} />
            : <Button title="Dismiss" disabled={asking} onPress={() => { if (!draft.busy) onDismiss(); }} />}
        </View>
        {error && <ErrorBox message={error} />}
      </>}
      {outgoing && <OutgoingRow outgoing={outgoing} undo={undo} />}
    </View>
  );
}

const s = StyleSheet.create({
  panel: { maxHeight: 320, flexGrow: 0 },
  toggle: { alignSelf: "flex-start", maxWidth: "100%", borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.sm, paddingVertical: space.xs },
  item: { gap: space.xs, paddingVertical: space.sm, borderBottomWidth: StyleSheet.hairlineWidth },
  option: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, paddingVertical: space.sm },
  row: { flexDirection: "row", alignItems: "center", gap: space.sm },
  other: { flex: 1, minHeight: 40, borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, fontSize: 15 },
});
