import type { AgentRun, ChatStatus, LaneView, RepoEntry } from "@pons/client";
import { useRouter } from "expo-router";
import { StyleSheet, Text, View } from "react-native";
import { ConnectionNote } from "../../components/HostBar";
import { Screen } from "../../components/Screen";
import { Card, Chip, Empty, ErrorBox, Row, Spinner } from "../../components/ui";
import { anyChange, usePoll } from "../../lib/hooks";
import { useClient } from "../../lib/session";
import { space, useTheme } from "../../lib/theme";

interface Summary {
  repo: RepoEntry;
  lanes: LaneView[];
  running: AgentRun[];
  chat: ChatStatus | null;
}

export default function Projects() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { data, error, loading, reload } = usePoll(
    async (): Promise<Summary[]> => {
      const repos = await client.repos();
      return Promise.all(
        repos.map(async (repo) => {
          const [lanes, agents, chat] = await Promise.all([
            client.lanes(repo.path),
            client.agents(repo.path),
            client.chatStatus(repo.path).catch(() => null),
          ]);
          return { repo, lanes, running: agents.filter((a) => a.running), chat };
        }),
      );
    },
    [],
    5000,
    anyChange,
  );

  return (
    <Screen onRefresh={reload}>
      <ConnectionNote />
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      {data && data.length === 0 && <Empty>No projects yet. Add a repo on your Mac and it appears here.</Empty>}
      {data && data.length > 0 && (
        <Card>
          {data.map(({ repo, lanes, running, chat }, i) => {
            const asks = chat?.approvals?.filter((a) => a.status === "pending").length ?? 0;
            return (
              <Row key={repo.path} last={i === data.length - 1} onPress={() => router.push({ pathname: "/project", params: { repo: repo.path } })}>
                <View style={s.grow}>
                  <Text style={[s.name, { color: t.text }]}>{repo.name}</Text>
                  <Text numberOfLines={1} ellipsizeMode="head" style={[s.path, { color: t.text3 }]}>
                    {repo.path}
                  </Text>
                  <View style={s.chips}>
                    <Chip>
                      {lanes.length} lane{lanes.length === 1 ? "" : "s"}
                    </Chip>
                    {running.length > 0 && <Chip accent>● {running.length} agent{running.length === 1 ? "" : "s"} running</Chip>}
                    {chat?.running && <Chip accent>chat working</Chip>}
                    {asks > 0 && <Chip accent>! {asks} to approve</Chip>}
                    {lanes.some((l) => l.has_conflict) && <Chip>! conflict</Chip>}
                  </View>
                </View>
                <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
              </Row>
            );
          })}
        </Card>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  grow: { flex: 1, gap: 6 },
  name: { fontSize: 18, fontWeight: "600" },
  path: { fontSize: 12 },
  chips: { flexDirection: "row", flexWrap: "wrap", gap: space.sm, marginTop: 2 },
});
