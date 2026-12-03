import { timeAgo, type IssueState } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { Screen } from "../components/Screen";
import { Card, Chip, Empty, ErrorBox, HeaderAction, Row, Spinner } from "../components/ui";
import { aboutRepo, usePoll } from "../lib/hooks";
import { canWrite, useClient, useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export default function Issues() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo } = useLocalSearchParams<{ repo: string }>();
  const [state, setState] = useState<IssueState>("open");
  const { data, error, loading, reload } = usePoll(() => client.issues(repo, state), [repo, state], 0, aboutRepo(repo));
  const write = me?.effective !== "viewer" || demo;

  return (
    <Screen onRefresh={reload}>
      <Stack.Screen
        options={{
          headerRight:
            write || canWrite(me, demo)
              ? () => (
                  <HeaderAction label="New" onPress={() => router.push({ pathname: "/issue-new", params: { repo } })} />
                )
              : undefined,
        }}
      />
      <View style={s.tabs}>
        {(["open", "closed"] as const).map((x) => (
          <Pressable key={x} onPress={() => setState(x)} style={[s.tab, state === x && { borderBottomColor: t.acc }]}>
            <Text style={{ color: state === x ? t.text : t.text3, fontWeight: "600", fontSize: 15 }}>{x === "open" ? "Open" : "Closed"}</Text>
          </Pressable>
        ))}
      </View>
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      {data && data.length === 0 && <Empty>No {state} issues.</Empty>}
      {data && data.length > 0 && (
        <Card>
          {data.map((i, n) => (
            <Row key={i.key} last={n === data.length - 1} onPress={() => router.push({ pathname: "/issue", params: { repo, issue: i.key } })}>
              <View style={{ flex: 1, gap: 4 }}>
                <Text style={{ color: t.text, fontSize: 15, fontWeight: "500", lineHeight: 20 }}>{i.title}</Text>
                <View style={s.chips}>
                  <Text style={{ color: t.text3, fontSize: 12 }}>
                    {i.key} · {timeAgo(i.updated_at)}
                    {i.comments.length ? ` · ${i.comments.length} comment${i.comments.length === 1 ? "" : "s"}` : ""}
                  </Text>
                  {i.labels.slice(0, 3).map((l) => (
                    <Chip key={l}>{l}</Chip>
                  ))}
                  {i.pending_sync && <Chip>not synced</Chip>}
                </View>
              </View>
              <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
            </Row>
          ))}
        </Card>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  tabs: { flexDirection: "row", gap: space.lg, marginBottom: space.md },
  tab: { paddingVertical: space.sm, borderBottomWidth: 2, borderBottomColor: "transparent" },
  chips: { flexDirection: "row", flexWrap: "wrap", gap: space.sm, alignItems: "center" },
});
