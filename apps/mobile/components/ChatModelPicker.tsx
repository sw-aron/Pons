import { CODEX_RELEASE_ONE, chatEfforts, type ChatAgentOptions, type ChatChoice } from "@pons/client";
import { useState, type ReactNode } from "react";
import { Pressable, Text, View } from "react-native";
import { confirm } from "../lib/confirm";
import { useTheme } from "../lib/theme";

export function ChatModelPicker({ options, general, owner, provider, model, effort, onChange, controls }: {
  controls?: ReactNode;
  options: ChatAgentOptions | null; general: boolean; owner: boolean; provider: string;
  model: string | null; effort?: string | null; onChange(choice: ChatChoice): void;
}) {
  const t = useTheme();
  const [open, setOpen] = useState(false);
  const pick = async (subscription: string, model: string) => {
    if (subscription === "codex" && provider !== "codex" && !(await confirm("Use Codex (Experimental)?", CODEX_RELEASE_ONE, "Use Codex"))) return;
    onChange({ subscription, model, ...(subscription !== provider ? { effort: "" } : {}) });
    setOpen(false);
  };
  return <View>
    <View style={{ flexDirection: "row", alignItems: "center", gap: 12, borderBottomWidth: 0.5, borderBottomColor: t.border, marginBottom: 8 }}>
      <Pressable style={{ flex: 1, minHeight: 44, justifyContent: "center" }} disabled={!owner} onPress={() => setOpen(!open)}
        accessibilityRole="button" accessibilityState={{ expanded: open }}>
        <Text numberOfLines={1} style={{ color: t.text, fontSize: 14, fontWeight: "600" }}>
          {model ?? provider}{effort ? " · " + effort : ""}{owner ? " ▾" : ""}
        </Text>
      </Pressable>
      {controls}
    </View>
    {open && <View>
      <Text style={{ color: t.text2, marginVertical: 8 }}>{CODEX_RELEASE_ONE}</Text>
      {["claude", "codex"].map((name) => {
        const sub = options?.settings?.subscriptions[name];
        const installed = options?.status?.find((s) => s.name === name);
        const reason = name === "codex" && general ? "General stays on Claude" : !sub ? "Loading models" : !sub.enabled ? "Disabled in agent settings" : !sub.roles.includes("orchestrator") ? "Orchestrator role not enabled" : installed && !installed.installed ? "CLI not installed" : null;
        const models = [...new Set([...(sub?.models ?? []), ...(installed?.detected_models ?? []), ...(sub?.default_model ? [sub.default_model] : [])])];
        return <View key={name}>
          <Text style={{ color: reason ? t.text3 : t.text }}>{name === "codex" ? "codex (Experimental)" : name}{reason ? ` · ${reason}` : ""}</Text>
          {models.map((m) => <Pressable key={m} disabled={!!reason} accessibilityRole="button" accessibilityState={{ disabled: !!reason }} onPress={() => void pick(name, m)}>
            <Text style={{ color: reason ? t.text3 : t.accText, padding: 8 }}>{m}</Text>
          </Pressable>)}
        </View>;
      })}
      <View style={{ flexDirection: "row", flexWrap: "wrap" }}>
        {["", ...chatEfforts(provider, options?.efforts)].map((e) => <Pressable key={e} onPress={() => onChange({ effort: e })}>
          <Text style={{ color: t.accText, padding: 8 }}>{e || "Default"}</Text>
        </Pressable>)}
      </View>
    </View>}
  </View>;
}
