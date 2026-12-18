import { CODEX_SWITCH, chatModels, chatEfforts, type ChatAgentOptions, type ChatChoice } from "@pons/client";
import { useState, type ReactNode } from "react";
import { Keyboard, Modal, Pressable, ScrollView, Text, View } from "react-native";
import { confirm } from "../lib/confirm";
import { useTheme } from "../lib/theme";

export function ChatModelPicker({ options, error, reload, owner, provider, model, effort, onChange, controls }: {
  controls?: ReactNode;
  options: ChatAgentOptions | null; error: string | null; reload(): Promise<void>; owner: boolean; provider: string;
  model: string | null; effort?: string | null; onChange(choice: ChatChoice): void;
}) {
  const t = useTheme();
  const [open, setOpen] = useState(false);
  const pick = async (subscription: string, model: string) => {
    if (subscription === "codex" && provider !== "codex" && !(await confirm("Use Codex?", CODEX_SWITCH, "Use Codex"))) return;
    onChange({ subscription, model, ...(subscription !== provider ? { effort: "" } : {}) });
    setOpen(false);
  };
  return <View>
    <View style={{ flexDirection: "row", alignItems: "center", gap: 12, borderBottomWidth: 0.5, borderBottomColor: t.border, marginBottom: 8 }}>
      <Pressable style={{ flex: 1, minHeight: 44, justifyContent: "center" }} disabled={!owner} onPress={() => { Keyboard.dismiss(); setOpen(true); void reload(); }}
        accessibilityRole="button" accessibilityLabel={owner ? `Change model, ${model ?? provider}` : `Model, ${model ?? provider}`} accessibilityState={{ expanded: open }}>
        <Text numberOfLines={1} style={{ color: t.text, fontSize: 14, fontWeight: "600" }}>
          {model ?? provider}{effort ? " · " + effort : ""}{owner ? " ▾" : ""}
        </Text>
      </Pressable>
      {controls}
    </View>
    {open && <Modal transparent animationType="fade" onRequestClose={() => setOpen(false)}>
      <View style={{ flex: 1, justifyContent: "center", backgroundColor: "rgba(0,0,0,0.35)", padding: 16 }}>
        <View style={{ maxHeight: "84%", padding: 16, borderRadius: 18, backgroundColor: t.bg }}>
          <View style={{ flexDirection: "row", alignItems: "center", justifyContent: "space-between" }}>
            <Text style={{ color: t.text, fontWeight: "600", fontSize: 18 }}>Choose model</Text>
            <Pressable accessibilityRole="button" onPress={() => setOpen(false)} style={{ minHeight: 44, justifyContent: "center" }}>
              <Text style={{ color: t.accText }}>Done</Text>
            </Pressable>
          </View>
          <ScrollView keyboardShouldPersistTaps="handled">
          {error && <Pressable onPress={() => void reload()}><Text style={{ color: t.text }}>{error} · Retry</Text></Pressable>}
      {["claude", "codex"].map((name) => {
        const sub = options?.settings?.subscriptions[name];
        const installed = options?.status?.find((s) => s.name === name);
        const reason = !sub ? "Loading models" : !sub.enabled ? "Disabled in agent settings" : !sub.roles.includes("orchestrator") ? "Orchestrator role not enabled" : installed && !installed.installed ? "CLI not installed" : null;
        const models = chatModels(sub?.models, installed?.detected_models, sub?.default_model);
        return <View key={name}>
          <Text style={{ color: reason ? t.text3 : t.text }}>{name === "codex" ? "GPT via Codex" : "Claude"}{reason ? ` · ${reason}` : ""}</Text>
          {models.map((m) => <Pressable key={m} disabled={!!reason} accessibilityRole="button" accessibilityState={{ disabled: !!reason }} onPress={() => void pick(name, m)}>
            <Text style={{ color: reason ? t.text3 : t.accText, padding: 12, minHeight: 44 }}>{m}</Text>
          </Pressable>)}
        </View>;
      })}
      <View style={{ flexDirection: "row", flexWrap: "wrap" }}>
        {["", ...chatEfforts(provider, options?.efforts)].map((e) => <Pressable key={e} onPress={() => onChange({ effort: e })}>
          <Text style={{ color: t.accText, padding: 8 }}>{e || "Default"}</Text>
        </Pressable>)}
      </View>
          <Text style={{ color: t.text2, marginVertical: 8 }}>{CODEX_SWITCH}</Text>
          </ScrollView>
        </View>
      </View>
    </Modal>}
  </View>;
}
