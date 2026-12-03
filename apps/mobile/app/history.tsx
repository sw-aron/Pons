// What landed (with who and why) and what agents cost.
import { actorLabel, timeAgo, type RunTotals } from "@pons/client";
import { useLocalSearchParams } from "expo-router";
import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { Screen } from "../components/Screen";
import { Card, Empty, ErrorBox, Label, Row, Spinner } from "../components/ui";
import { aboutRepo, usePoll } from "../lib/hooks";
import { useClient } from "../lib/session";
import { space, useTheme } from "../lib/theme";

const tok = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1000 ? `${Math.round(n / 1000)}k` : String(n));
const line = (x: RunTotals) =>
  [x.cost_usd !== null ? `est. $${x.cost_usd.toFixed(2)}${x.runs_without_cost ? "+" : ""}` : null, `${tok(x.total_tokens)} tokens`, `${x.runs} run${x.runs === 1 ? "" : "s"}`]
    .filter(Boolean)
    .join(" · ");

export default function History() {
  const t = useTheme();
  const client = useClient();
  const { repo } = useLocalSearchParams<{ repo: string }>();
  const [days, setDays] = useState<number | null>(30);
  const { data, error, loading, reload } = usePoll(
    async () => {
      const [landings, cost] = await Promise.all([client.log(repo, 50), client.cost(repo, null, days)]);
      return { landings, cost };
    },
    [repo, days],
    0,
    aboutRepo(repo),
  );

  return (
    <Screen onRefresh={reload}>
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      {data && (
        <>
          <Label
            right={
              <View style={{ flexDirection: "row", gap: space.md }}>
                {([7, 30, null] as const).map((d) => (
                  <Pressable key={String(d)} onPress={() => setDays(d)} hitSlop={6}>
                    <Text style={{ color: days === d ? t.accText : t.text3, fontWeight: "600", fontSize: 13 }}>{d ? `${d} d` : "All"}</Text>
                  </Pressable>
                ))}
              </View>
            }
          >
            Agent cost
          </Label>
          <Text style={{ color: t.text, fontSize: 20, fontWeight: "700" }}>{line(data.cost.total)}</Text>
          <Text style={{ color: t.text3, fontSize: 12, marginTop: 2 }}>Estimates at API prices, not a subscription charge.</Text>
          {data.cost.by_lane.length > 0 && (
            <>
              <Label>By lane</Label>
              <Card>
                {data.cost.by_lane.map((g, i) => (
                  <Row key={g.key} last={i === data.cost.by_lane.length - 1}>
                    <Text style={{ flex: 1, color: t.text, fontSize: 15 }}>{g.key}</Text>
                    <Text style={{ color: t.text2, fontSize: 13 }}>{line(g)}</Text>
                  </Row>
                ))}
              </Card>
              <Label>By agent</Label>
              <Card>
                {data.cost.by_agent.map((g, i) => (
                  <Row key={g.key} last={i === data.cost.by_agent.length - 1}>
                    <Text style={{ flex: 1, color: t.text, fontSize: 15 }}>{g.key}</Text>
                    <Text style={{ color: t.text2, fontSize: 13 }}>{line(g)}</Text>
                  </Row>
                ))}
              </Card>
            </>
          )}

          <Label>Landed</Label>
          {data.landings.length === 0 ? (
            <Empty>Nothing landed yet.</Empty>
          ) : (
            <Card>
              {data.landings.map((l, i) => (
                <Row key={l.change_id} last={i === data.landings.length - 1}>
                  <View style={{ flex: 1, gap: 2 }}>
                    <Text style={{ color: t.text, fontSize: 15, lineHeight: 20 }}>{l.intent}</Text>
                    <Text style={[s.meta, { color: t.text2 }]}>
                      {actorLabel(l.provenance.actor)} · {l.lane} · {timeAgo(l.landed_at)}
                    </Text>
                    {l.provenance.thread && (
                      <Text numberOfLines={1} style={[s.meta, { color: t.text3 }]}>
                        {l.provenance.thread}
                      </Text>
                    )}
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

const s = StyleSheet.create({ meta: { fontSize: 12 } });
