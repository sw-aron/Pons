import { errorText, GENERAL_CHAT, type AgentRun, type ChatStatus, type LaneView, type RepoEntry } from "@pons/client";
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
  /** Why the repo couldn't be read (moved or deleted on the Mac, say). */
  unavailable: string | null;
}

export default function Projects() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { data, error, loading, reload } = usePoll(
    async (): Promise<Summary[]> => {
      const repos = await client.repos();
      const list = await Promise.all(
        repos.map(async (repo): Promise<Summary> => {
          try {
            const [lanes, agents, chat] = await Promise.all([
              client.lanes(repo.path),
              client.agents(repo.path),
              client.chatStatus(repo.path).catch(() => null),
            ]);
            return { repo, lanes, running: agents.filter((a) => a.running), chat, unavailable: null };
          } catch (e) {
            // One unreadable repo mustn't hide the others.
            return { repo, lanes: [], running: [], chat: null, unavailable: errorText(e) };
          }
        }),
      );
      // All of them: more likely the connection, so keep the last good list.
      if (list.length > 0 && list.every((p) => p.unavailable !== null)) throw new Error(list[0].unavailable ?? "");
      return list;
    },
    [],
    5000,
    anyChange,
  );
  // The general chat (L112), pinned above the projects. A host too old to
  // have one answers with an error: then there's no card.
  const general = usePoll(() => client.chatStatus(GENERAL_CHAT).catch(() => null), [], 5000, anyChange);
  const generalAsks = general.data?.approvals?.filter((a) => a.status === "pending").length ?? 0;

  return (
    <Screen onRefresh={reload}>
      <ConnectionNote />
      {error && <ErrorBox message={error} />}
      {general.data && (
        <Card>
          <Row last onPress={() => router.push({ pathname: "/chat", params: { repo: GENERAL_CHAT } })}>
            <View style={s.grow}>
              <Text style={[s.name, { color: t.text }]}>General</Text>
              <Text numberOfLines={1} style={[s.path, { color: t.text3 }]}>
                A chat not tied to a project
              </Text>
              {(general.data.running || general.data.queued > 0 || generalAsks > 0) && (
                <View style={s.chips}>
                  {general.data.running && <Chip accent>chat working</Chip>}
                  {general.data.queued > 0 && <Chip>{general.data.queued} queued</Chip>}
                  {generalAsks > 0 && <Chip accent>! {generalAsks} to approve</Chip>}
                </View>
              )}
            </View>
            <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
          </Row>
        </Card>
      )}
      {loading && !data && <Spinner />}
      {data && data.length === 0 && <Empty>No projects yet. Add a repo on your Mac and it appears here.</Empty>}
      {data && data.length > 0 && (
        <Card>
          {data.map(({ repo, lanes, running, chat, unavailable }, i) => {
            if (unavailable !== null) {
              return (
                <Row key={repo.path} last={i === data.length - 1}>
                  <View style={s.grow}>
                    <Text style={[s.name, { color: t.text3 }]}>{repo.name}</Text>
                    <Text style={[s.path, { color: t.text3 }]}>{repo.path}</Text>
                    <View style={s.chips}>
                      <Chip>! unavailable</Chip>
                    </View>
                    <Text style={[s.path, { color: t.text2 }]}>{unavailable}</Text>
                  </View>
                </Row>
              );
            }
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
