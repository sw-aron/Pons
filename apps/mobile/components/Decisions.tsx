// Decisions (L116): questions the chat left for you without stopping, above
// the composer as "Decisions · N". Tapping an option sends it to the chat as
// your message. The questions are the agent's: always plain text.
import type { Decision } from "@pons/client";
import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { space, useTheme } from "../lib/theme";
import { Button, ErrorBox } from "./ui";

export interface DecisionActions {
  answer(id: number, choice: { option: string } | { text: string }): Promise<void>;
  dismiss(id: number): Promise<void>;
}

export function Decisions({ decisions, ...actions }: { decisions: Decision[] } & DecisionActions) {
  const t = useTheme();
  const [open, setOpen] = useState(false);
  if (!decisions.length) return null;
  return (
    <>
      {open && (
        <ScrollView style={s.panel} keyboardShouldPersistTaps="handled">
          {decisions.map((d) => <DecisionItem key={d.id} decision={d} {...actions} />)}
        </ScrollView>
      )}
      <Pressable onPress={() => setOpen(!open)} hitSlop={8} accessibilityRole="button" accessibilityState={{ expanded: open }} style={s.toggle}>
        <Text style={{ color: t.accText, fontSize: 13, fontWeight: "600" }}>
          {open ? "▾" : "▸"} Decisions · {decisions.length}
        </Text>
      </Pressable>
    </>
  );
}

function DecisionItem({ decision: d, answer, dismiss }: { decision: Decision } & DecisionActions) {
  const t = useTheme();
  const [busy, setBusy] = useState(false);
  const [other, setOther] = useState("");
  const [error, setError] = useState<string | null>(null);
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  // The recommended one first.
  const options = [...d.options].sort((a, b) => Number(b.label === d.recommended) - Number(a.label === d.recommended));
  return (
    <View style={[s.item, { borderBottomColor: t.border }]}>
      <Text selectable style={{ color: t.text, fontSize: 15, lineHeight: 21, fontWeight: "600" }}>{d.question}</Text>
      {!!d.context && <Text selectable style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>{d.context}</Text>}
      {options.map((o) => {
        const recommended = o.label === d.recommended;
        return (
          <Pressable key={o.label} accessibilityRole="button" disabled={busy} onPress={() => void act(() => answer(d.id, { option: o.label }))}
            style={({ pressed }) => [
              s.option,
              { borderColor: recommended ? t.acc : t.border, backgroundColor: recommended ? t.accSoft : "transparent", opacity: busy ? 0.45 : pressed ? 0.75 : 1 },
            ]}>
            <Text style={{ color: t.text, fontSize: 15 }}>{o.label}</Text>
            {recommended && <Text style={{ color: t.accText, fontSize: 12 }}>Recommended{d.reason ? `: ${d.reason}` : ""}</Text>}
            {!!o.description && <Text style={{ color: t.text2, fontSize: 12 }}>{o.description}</Text>}
          </Pressable>
        );
      })}
      <View style={s.row}>
        <TextInput value={other} onChangeText={setOther} placeholder="Something else…" placeholderTextColor={t.text3} editable={!busy}
          style={[s.other, { color: t.text, borderColor: t.border }]} />
        {other.trim()
          ? <Button title="Send" kind="primary" disabled={busy} onPress={() => void act(() => answer(d.id, { text: other.trim() }))} />
          : <Button title="Dismiss" kind="ghost" disabled={busy} onPress={() => void act(() => dismiss(d.id))} />}
      </View>
      {error && <ErrorBox message={error} />}
    </View>
  );
}

const s = StyleSheet.create({
  panel: { maxHeight: 320, flexGrow: 0 },
  toggle: { alignSelf: "flex-start", paddingVertical: 2 },
  item: { gap: space.xs, paddingVertical: space.sm, borderBottomWidth: StyleSheet.hairlineWidth },
  option: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, paddingVertical: space.sm },
  row: { flexDirection: "row", alignItems: "center", gap: space.sm },
  other: { flex: 1, minHeight: 40, borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, fontSize: 15 },
});
