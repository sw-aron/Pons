import { actorLabel, storageSummary, timeAgo, type AgentRun } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { approvalTitle } from "../components/Chat";
import { ExitRow } from "../components/Exit";
import { Screen } from "../components/Screen";
import { AgentRow, LaneRow } from "../components/rows";
import { Card, Chip, Dot, Empty, ErrorBox, headerAction, Label, Row, Spinner } from "../components/ui";
import { aboutRepo, usePoll } from "../lib/hooks";
import { canWrite, useClient, useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export default function Project() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo } = useLocalSearchParams<{ repo: string }>();
  const name = repo.split("/").pop() ?? repo;

  const { data, error, loading, reload } = usePoll(
    async () => {
      const [lanes, agents, landings, remote, chat, queue, storage] = await Promise.all([
        client.lanes(repo),
        client.agents(repo),
        client.log(repo, 5),
        client.remote(repo),
        client.chatLog(repo, { limit: 30 }).catch(() => null),
        client.queue(repo).catch(() => []),
        // Read-only, and an older host doesn't know it.
        client.storage(repo).catch(() => null),
      ]);
      return { lanes, agents, landings, remote, chat, queue, storage };
    },
    [repo],
    4000,
    aboutRepo(repo),
  );
  const agentFor = (lane: string): AgentRun | undefined => data?.agents.find((a) => a.lane === lane);
  const running = data?.agents.filter((a) => a.running) ?? [];
  const lastReply = data?.chat?.entries.filter((e) => e.kind === "assistant").pop();
  const chatStatus = data?.chat?.status;
  const asks = chatStatus?.approvals?.filter((a) => a.status === "pending") ?? [];
  const open = (pathname: string, params: Record<string, string> = {}) => router.push({ pathname: pathname as "/chat", params: { repo, ...params } });

  return (
    <Screen onRefresh={reload}>
      <Stack.Screen
        options={{
          title: name,
          ...(canWrite(me, demo)
            ? headerAction(t, "Start agent", () => router.push({ pathname: "/start-agent", params: { repo } }), { primary: true })
            : {}),
        }}
      />
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      {data && (
        <>
          <View style={s.chips}>
            <Chip mono>{data.remote.trunk}</Chip>
            {data.remote.remote && <Chip>{data.remote.remote}</Chip>}
            <Chip>{data.remote.ahead === 0 && data.remote.behind === 0 ? "in sync" : `↑${data.remote.ahead} ↓${data.remote.behind}`}</Chip>
          </View>

          <Label>Chat</Label>
          <Card>
            <Row last onPress={() => open("/chat")}>
              <Dot live={!!chatStatus?.running} />
              <View style={{ flex: 1, gap: 3 }}>
                <Text style={{ color: t.text, fontSize: 16, fontWeight: "500" }}>
                  {chatStatus?.running ? (asks.length ? (asks.some((a) => a.category === "question") ? "Waiting for your answer" : "Waiting for your approval") : "Working…") : "Main chat"}
                </Text>
                <Text numberOfLines={2} style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>
                  {lastReply && lastReply.kind === "assistant" ? lastReply.text.replace(/[*`#]/g, "") : "Ask it to do something here; it works through lanes."}
                </Text>
                {chatStatus?.running && (chatStatus?.queued ?? 0) > 0 && <Text style={{ color: t.text3, fontSize: 12 }}>{chatStatus?.queued} queued</Text>}
              </View>
              <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
            </Row>
          </Card>

          <View style={{ marginTop: space.md }}>
            <ExitRow repo={repo} exit={chatStatus?.exit} running={running.length} canAct={canWrite(me, demo)} onChanged={() => void reload()} />
          </View>

          {asks.length > 0 && (
            <>
              <Label>Waiting for you</Label>
              <Card>
                {asks.map((a, i) => (
                  <Row key={a.id} last={i === asks.length - 1} onPress={() => (a.requester === "agent" && a.lane ? open("/agent", { lane: a.lane }) : open("/chat"))}>
                    <Text style={{ color: t.accText, fontWeight: "700" }}>!</Text>
                    <Text style={{ flex: 1, color: t.text, fontSize: 15 }}>{approvalTitle(a)}</Text>
                    <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
                  </Row>
                ))}
              </Card>
            </>
          )}

          {running.length > 0 && (
            <>
              <Label>Running agents</Label>
              <Card>
                {running.map((a, i) => (
                  <AgentRow key={a.lane} run={a} last={i === running.length - 1} onPress={() => open("/agent", { lane: a.lane })} />
                ))}
              </Card>
            </>
          )}

          <Label>Lanes</Label>
          {data.lanes.length === 0 ? (
            <Empty>No lanes. Ask the chat or start an agent to make one.</Empty>
          ) : (
            <Card>
              {data.lanes.map((lane, i) => (
                <LaneRow key={lane.name} lane={lane} agent={agentFor(lane.name)} last={i === data.lanes.length - 1} onPress={() => open("/lane", { lane: lane.name })} />
              ))}
            </Card>
          )}

          {data.queue.length > 0 && (
            <>
              <Label>Landing queue</Label>
              <Card>
                {data.queue.map((q, i) => (
                  <Row key={q.lane} last={i === data.queue.length - 1} onPress={() => open("/lane", { lane: q.lane })}>
                    <Text style={{ color: t.text3, width: 20 }}>{q.position}</Text>
                    <View style={{ flex: 1 }}>
                      <Text style={{ color: t.text, fontSize: 15 }}>{q.lane}</Text>
                      {q.status === "failed" && <Text style={{ color: t.text2, fontSize: 13 }}>! failed{q.reason ? `: ${q.reason}` : ""}</Text>}
                    </View>
                  </Row>
                ))}
              </Card>
            </>
          )}

          {storageSummary(data.storage) && (
            <>
              <Label>Storage</Label>
              <Card>
                <Row last>
                  <View style={{ flex: 1, gap: 3 }}>
                    <Text style={{ color: t.text, fontSize: 15 }}>{storageSummary(data.storage)}</Text>
                    <Text style={{ color: t.text3, fontSize: 12 }}>Clean up from the Storage page in Pons on the computer.</Text>
                  </View>
                </Row>
              </Card>
            </>
          )}

          <Label>More</Label>
          <Card>
            <Row onPress={() => open("/issues")}>
              <Text style={{ flex: 1, color: t.text, fontSize: 16 }}>Issues</Text>
              <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
            </Row>
            <Row onPress={() => open("/history")}>
              <Text style={{ flex: 1, color: t.text, fontSize: 16 }}>History & cost</Text>
              <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
            </Row>
            <Row last onPress={() => open("/sessions")}>
              <Text style={{ flex: 1, color: t.text, fontSize: 16 }}>Chat sessions</Text>
              <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
            </Row>
          </Card>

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
