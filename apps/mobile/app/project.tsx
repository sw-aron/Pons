import { actorLabel, timeAgo, type AgentRun } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { Screen } from "../components/Screen";
import { AgentRow, LaneRow } from "../components/rows";
import { Card, Chip, Empty, ErrorBox, Label, Row, Spinner } from "../components/ui";
import { client } from "../lib/client";
import { usePoll } from "../lib/hooks";
import { space, useTheme } from "../lib/theme";

export default function Project() {
  const t = useTheme();
  const router = useRouter();
  const { repo } = useLocalSearchParams<{ repo: string }>();
  const name = repo.split("/").pop() ?? repo;

  const { data, error, loading, reload } = usePoll(
    async () => {
      const [lanes, agents, landings, remote] = await Promise.all([
        client.lanes(repo),
        client.agents(repo),
        client.log(repo, 5),
        client.remote(repo),
      ]);
      return { lanes, agents, landings, remote };
    },
    [repo],
    3000,
  );
  const agentFor = (lane: string): AgentRun | undefined => data?.agents.find((a) => a.lane === lane);
  const running = data?.agents.filter((a) => a.running) ?? [];

  return (
    <Screen onRefresh={reload}>
      <Stack.Screen
        options={{
          title: name,
          headerRight: () => (
            <Pressable onPress={() => router.push({ pathname: "/start-agent", params: { repo } })} hitSlop={10}>
              <Text style={{ color: t.acc, fontSize: 17, fontWeight: "600" }}>Start agent</Text>
            </Pressable>
          ),
        }}
      />
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      {data && (
        <>
          <View style={s.chips}>
            <Chip mono>{data.remote.trunk}</Chip>
            {data.remote.remote && <Chip>{data.remote.remote}</Chip>}
            <Chip>
              {data.remote.ahead === 0 && data.remote.behind === 0 ? "in sync" : `↑${data.remote.ahead} ↓${data.remote.behind}`}
            </Chip>
          </View>

          {running.length > 0 && (
            <>
              <Label>Running agents</Label>
              <Card>
                {running.map((a, i) => (
                  <AgentRow
                    key={a.lane}
                    run={a}
                    last={i === running.length - 1}
                    onPress={() => router.push({ pathname: "/agent", params: { repo, lane: a.lane } })}
                  />
                ))}
              </Card>
            </>
          )}

          <Label>Lanes</Label>
          {data.lanes.length === 0 ? (
            <Empty>No lanes. Start an agent to make one.</Empty>
          ) : (
            <Card>
              {data.lanes.map((lane, i) => (
                <LaneRow
                  key={lane.name}
                  lane={lane}
                  agent={agentFor(lane.name)}
                  last={i === data.lanes.length - 1}
                  onPress={() => router.push({ pathname: "/lane", params: { repo, lane: lane.name } })}
                />
              ))}
            </Card>
          )}

          <Label>Recently landed</Label>
          {data.landings.length === 0 ? (
            <Empty>Nothing landed yet.</Empty>
          ) : (
            <Card>
              {data.landings.map((l, i) => (
                <Row key={l.change_id} last={i === data.landings.length - 1}>
                  <View style={{ flex: 1, gap: 2 }}>
                    <Text numberOfLines={2} style={{ color: t.text, fontSize: 15 }}>
                      {l.intent}
                    </Text>
                    <Text style={{ color: t.text2, fontSize: 13 }}>
                      {actorLabel(l.provenance.actor)} · {l.lane} · {timeAgo(l.landed_at)}
                    </Text>
                  </View>
                </Row>
              ))}
            </Card>
          )}
        </>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  chips: { flexDirection: "row", flexWrap: "wrap", gap: space.sm },
});
