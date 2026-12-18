import { CODEX_SWITCH, chatModels, chatEfforts, type ChatAgentOptions, type ChatChoice } from "@pons/client";
import { useState, type ReactNode } from "react";
import { Keyboard, Modal, Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { confirm } from "../lib/confirm";
import { useTheme } from "../lib/theme";

function modelLabel(id: string) {
  if (id === "codex") return "GPT";
  if (/^gpt-/i.test(id)) return id.replace(/^gpt-/i, "GPT-").replace(/-([a-z])/gi, (_, c: string) => " " + c.toUpperCase());
  const match = id.match(/^(?:claude-)?(opus|sonnet|haiku|fable)(?:-(\d+)(?:-(\d+))?)?$/i);
  return match ? match[1][0].toUpperCase() + match[1].slice(1) + (match[2] ? " " + match.slice(2).filter(Boolean).join(".") : "") : id;
}

function effortLabel(value: string) {
  if (!value) return "Default";
  return value === "xhigh" ? "Extra high" : value[0].toUpperCase() + value.slice(1);
}

export function ChatModelPicker({ options, error, reload, owner, provider, model, effort, onChange, controls }: {
  controls?: ReactNode;
  options: ChatAgentOptions | null;
  error: string | null;
  reload(): Promise<void>;
  owner: boolean;
  provider: string;
  model: string | null;
  effort?: string | null;
  onChange(choice: ChatChoice): void;
}) {
  const t = useTheme();
  const insets = useSafeAreaInsets();
  const [page, setPage] = useState<"models" | "effort" | null>(null);
  const label = modelLabel(model ?? provider);
  const pick = async (subscription: string, id: string) => {
    if (subscription === "codex" && provider !== "codex" && !(await confirm("Use GPT?", CODEX_SWITCH, "Use GPT"))) return;
    onChange({ subscription, model: id, ...(subscription !== provider ? { effort: "" } : {}) });
    setPage(null);
  };
  const row = (key: string, title: string, selected: boolean, disabled: boolean, press: () => void) => (
    <Pressable key={key} accessibilityRole="button" accessibilityLabel={title}
      accessibilityState={{ selected, disabled }} disabled={disabled} onPress={press}
      style={({ pressed }) => [s.row, { backgroundColor: pressed ? t.active : selected ? t.accSoft : "transparent" }]}>
      <Text style={{ fontSize: 16, fontWeight: selected ? "600" : "400", color: disabled ? t.text3 : selected ? t.accText : t.text }}>{title}</Text>
      {selected && <Text style={{ fontSize: 18, color: t.accText }}>✓</Text>}
    </Pressable>
  );

  return <View>
    <View style={[s.bar, { borderBottomColor: t.border }]}>
      <Pressable style={s.trigger} disabled={!owner} onPress={() => { Keyboard.dismiss(); setPage("models"); void reload(); }}
        accessibilityRole="button" accessibilityLabel={owner ? `Change model, ${label}` : `Model, ${label}`} accessibilityState={{ expanded: !!page }}>
        <Text numberOfLines={1} style={{ color: t.text, fontSize: 15, fontWeight: "600" }}>
          {label}{effort ? <Text style={{ color: t.text2, fontWeight: "400" }}> · {effortLabel(effort)}</Text> : null}{owner ? " ▾" : ""}
        </Text>
      </Pressable>
      {controls}
    </View>
    {page && <Modal transparent animationType="slide" onRequestClose={() => setPage(null)}>
      <View style={s.overlay}>
        <Pressable style={StyleSheet.absoluteFill} accessible={false} onPress={() => setPage(null)} />
        <View style={[s.sheet, { backgroundColor: t.bg, paddingBottom: Math.max(16, insets.bottom) }]}>
          <View style={s.row}>
            <Text style={{ color: t.text, fontWeight: "600", fontSize: 19 }}>{page === "models" ? "Model" : "Reasoning"}</Text>
            <Pressable accessibilityRole="button" hitSlop={10} onPress={() => setPage(null)}>
              <Text style={{ color: t.accText, fontSize: 16 }}>Done</Text>
            </Pressable>
          </View>
          <ScrollView key={page} keyboardShouldPersistTaps="handled">
            {page === "effort" ? ["", ...chatEfforts(provider, options?.efforts)].map(value =>
              row(value, effortLabel(value), value === (effort ?? ""), false, () => {
                onChange({ effort: value });
                setPage("models");
              })
            ) : <>
              {error && <Pressable onPress={() => void reload()} style={s.row}><Text style={{ color: t.text }}>{error} · Retry</Text></Pressable>}
              {!options && !error && <Text style={[s.group, { color: t.text2 }]}>Loading models…</Text>}
              {options && ["claude", "codex"].map(name => {
                const sub = options.settings?.subscriptions[name];
                const installed = options.status?.find(item => item.name === name);
                const models = chatModels(sub?.models, installed?.detected_models, sub?.default_model);
                const reason = !sub || !sub.enabled ? "Disabled in agent settings"
                  : !sub.roles.includes("orchestrator") ? "Orchestrator role not enabled"
                  : installed && !installed.installed ? "CLI not installed"
                  : !models.length ? "No models configured" : null;
                return <View key={name}>
                  <Text style={[s.group, { color: t.text2 }]}>{name === "codex" ? "GPT via Codex" : "Claude"}</Text>
                  {reason && <Text style={{ color: t.text2, paddingHorizontal: 12 }}>{reason}</Text>}
                  {models.map(id => row(id, modelLabel(id), provider === name && model === id, !!reason, () => void pick(name, id)))}
                </View>;
              })}
              <Pressable accessibilityRole="button" onPress={() => setPage("effort")}
                style={[s.row, { marginTop: 12, borderRadius: 0, borderTopWidth: StyleSheet.hairlineWidth, borderTopColor: t.borderStrong }]}>
                <Text style={{ color: t.text, fontSize: 16 }}>Reasoning</Text>
                <Text style={{ color: t.text2, fontSize: 16 }}>{effortLabel(effort ?? "")}  ›</Text>
              </Pressable>
            </>}
          </ScrollView>
        </View>
      </View>
    </Modal>}
  </View>;
}

const s = StyleSheet.create({
  bar: { flexDirection: "row", alignItems: "center", gap: 12, borderBottomWidth: StyleSheet.hairlineWidth },
  trigger: { flex: 1, minHeight: 44, justifyContent: "center" },
  overlay: { flex: 1, justifyContent: "flex-end", backgroundColor: "rgba(0,0,0,0.4)" },
  sheet: { maxHeight: "88%", borderTopLeftRadius: 24, borderTopRightRadius: 24, padding: 12 },
  row: { flexDirection: "row", alignItems: "center", justifyContent: "space-between", paddingHorizontal: 12, minHeight: 46, borderRadius: 12 },
  group: { marginTop: 14, marginBottom: 4, paddingHorizontal: 12, fontSize: 13, fontWeight: "600" },
});
