import { errorText, timeAgo } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useRef, useState, type ComponentRef } from "react";
import { Alert, ScrollView, StyleSheet, Text, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { Button, Dot, ErrorBox, Spinner } from "../components/ui";
import { client } from "../lib/client";
import { usePoll } from "../lib/hooks";
import { mono, space, useTheme } from "../lib/theme";

export default function AgentScreen() {
  const t = useTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { repo, lane } = useLocalSearchParams<{ repo: string; lane: string }>();
  const scroll = useRef<ComponentRef<typeof ScrollView>>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const { data: log, error, reload } = usePoll(() => client.agentLog(repo, lane), [repo, lane], 1200);

  const stop = () =>
    Alert.alert("Stop the agent?", "It stops where it is. Work it already did stays in the lane.", [
      { text: "Cancel", style: "cancel" },
      {
        text: "Stop agent",
        style: "destructive",
        onPress: async () => {
          setBusy(true);
          try {
            await client.agentStop(repo, lane);
          } catch (e) {
            setFailure(errorText(e));
          } finally {
            setBusy(false);
            await reload();
          }
        },
      },
    ]);

  const status = !log ? "" : log.running ? "running" : log.exit_code === 0 ? "finished" : `stopped (exit ${log.exit_code})`;

  return (
    <View style={[s.fill, { backgroundColor: t.bg }]}>
      <Stack.Screen options={{ title: lane }} />
      <View style={[s.head, { borderBottomColor: t.border }]}>
        {log ? (
          <>
            <Text style={{ color: t.text, fontSize: 17, fontWeight: "600", lineHeight: 23 }}>{log.task}</Text>
            <View style={s.status}>
              <Dot live={log.running} />
              <Text style={{ color: t.text2, fontSize: 13 }}>
                {log.agent}
                {log.model ? ` · ${log.model}` : ""} · {status} · started {timeAgo(log.started_at)}
              </Text>
            </View>
          </>
        ) : null}
        {(error || failure) && <ErrorBox message={failure ?? error ?? ""} />}
      </View>
      {!log && !error && <Spinner />}
      {log && (
        <ScrollView
          ref={scroll}
          style={s.fill}
          contentContainerStyle={{ padding: space.lg }}
          onContentSizeChange={() => log.running && scroll.current?.scrollToEnd({ animated: true })}
        >
          <Text selectable style={[s.out, { color: t.text }]}>
            {log.output}
            {log.running ? "▍" : ""}
          </Text>
        </ScrollView>
      )}
      <View style={[s.foot, { borderTopColor: t.border, paddingBottom: Math.max(insets.bottom, space.md) }]}>
        <Button
          title="Review lane"
          style={s.flex}
          onPress={() => router.push({ pathname: "/lane", params: { repo, lane } })}
        />
        {log?.running && <Button title="Stop agent" style={s.flex} busy={busy} disabled={busy} onPress={stop} />}
      </View>
    </View>
  );
}

const s = StyleSheet.create({
  fill: { flex: 1 },
  flex: { flex: 1 },
  head: { padding: space.lg, gap: space.sm, borderBottomWidth: StyleSheet.hairlineWidth },
  status: { flexDirection: "row", alignItems: "center", gap: space.sm },
  out: { fontFamily: mono, fontSize: 13, lineHeight: 20 },
  foot: { flexDirection: "row", gap: space.md, padding: space.md, paddingHorizontal: space.lg, borderTopWidth: StyleSheet.hairlineWidth },
});
