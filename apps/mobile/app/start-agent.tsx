import { errorText, slug, type AgentName } from "@pons/client";
import { useLocalSearchParams, useRouter } from "expo-router";
import { useEffect, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { Button, ErrorBox, Label } from "../components/ui";
import { useClient } from "../lib/session";
import { mono, space, useTheme } from "../lib/theme";

function Segmented<T extends string>({ value, options, onChange }: { value: T; options: { value: T; label: string }[]; onChange: (v: T) => void }) {
  const t = useTheme();
  return (
    <View style={[s.seg, { backgroundColor: t.raised, borderColor: t.border }]}>
      {options.map((o) => {
        const on = o.value === value;
        return (
          <Pressable
            key={o.value}
            onPress={() => onChange(o.value)}
            style={[s.segItem, on && { backgroundColor: t.bg, borderColor: t.borderStrong, borderWidth: StyleSheet.hairlineWidth }]}
          >
            <Text style={{ color: on ? t.accText : t.text2, fontWeight: on ? "700" : "500", fontSize: 15 }} numberOfLines={1}>
              {o.label}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}

export default function StartAgent() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const params = useLocalSearchParams<{ repo?: string }>();
  const [repos, setRepos] = useState<{ value: string; label: string }[]>([]);
  const [repo, setRepo] = useState<string | null>(params.repo ?? null);
  const [task, setTask] = useState("");
  const [agent, setAgent] = useState<AgentName>("claude");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    void client.repos().then((rs) => {
      setRepos(rs.map((r) => ({ value: r.path, label: r.name })));
      setRepo((cur) => cur ?? rs[0]?.path ?? null);
    });
  }, [client]);

  const start = async () => {
    if (!repo || !task.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const text = task.trim();
      const lanes = await client.lanes(repo);
      const base = slug(text);
      let name = base;
      for (let n = 2; lanes.some((l) => l.name === name); n++) name = `${base}-${n}`;
      await client.laneNew(repo, name, text);
      await client.agentStart(repo, name, text, agent);
      router.dismiss();
      router.push({ pathname: "/agent", params: { repo, lane: name } });
    } catch (e) {
      setError(errorText(e));
      setBusy(false);
    }
  };

  return (
    <ScrollView
      style={{ backgroundColor: t.bg }}
      contentContainerStyle={{ padding: space.lg, paddingTop: space.xl, paddingBottom: space.xl * 2 }}
      keyboardShouldPersistTaps="handled"
      automaticallyAdjustKeyboardInsets
    >
      <View style={s.titleRow}>
        <Text style={[s.title, { color: t.text }]}>Start an agent</Text>
        <Pressable onPress={() => router.dismiss()} hitSlop={10}>
          <Text style={{ color: t.acc, fontSize: 17 }}>Cancel</Text>
        </Pressable>
      </View>

      <Label>Task</Label>
      <TextInput
        value={task}
        onChangeText={setTask}
        placeholder="What should it do? Type or dictate."
        placeholderTextColor={t.text3}
        multiline
        autoFocus
        style={[s.input, { color: t.text, backgroundColor: t.raised, borderColor: t.border }]}
      />
      {task.trim() !== "" && (
        <Text style={{ color: t.text3, fontFamily: mono, fontSize: 12, marginTop: space.sm }}>lane: {slug(task)}</Text>
      )}

      <Label>Agent</Label>
      <Segmented
        value={agent}
        onChange={setAgent}
        options={[
          { value: "claude", label: "Claude" },
          { value: "codex", label: "Codex" },
        ]}
      />

      {repos.length > 1 && (
        <>
          <Label>Project</Label>
          <Segmented value={repo ?? ""} onChange={setRepo} options={repos} />
        </>
      )}

      {error && <ErrorBox message={error} />}
      <Button
        title="Start"
        kind="primary"
        onPress={() => void start()}
        busy={busy}
        disabled={busy || !task.trim() || !repo}
        style={{ marginTop: space.xl }}
      />
    </ScrollView>
  );
}

const s = StyleSheet.create({
  titleRow: { flexDirection: "row", alignItems: "center", justifyContent: "space-between" },
  title: { fontSize: 22, fontWeight: "700" },
  input: { minHeight: 110, borderRadius: 12, borderWidth: StyleSheet.hairlineWidth, padding: space.md, fontSize: 17, textAlignVertical: "top" },
  seg: { flexDirection: "row", borderRadius: 10, borderWidth: StyleSheet.hairlineWidth, padding: 3, gap: 3 },
  segItem: { flex: 1, alignItems: "center", justifyContent: "center", minHeight: 38, borderRadius: 8, paddingHorizontal: space.sm },
});
