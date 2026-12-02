import { timeAgo, type AgentRun, type LaneView } from "@pons/client";
import { StyleSheet, Text, View } from "react-native";
import { mono, space, useTheme } from "../lib/theme";
import { ActorChip, Chip, Dot, Row } from "./ui";

export function laneState(lane: LaneView, agent?: AgentRun | null): string {
  if (agent?.running) return "agent working";
  if (lane.has_conflict) return "! conflicts";
  if (!lane.on_trunk_tip) return "behind trunk";
  if (lane.files.length === 0) return "no changes";
  return `${lane.files.length} file${lane.files.length === 1 ? "" : "s"}`;
}

export function LaneRow({ lane, agent, onPress, last }: { lane: LaneView; agent?: AgentRun | null; onPress: () => void; last?: boolean }) {
  const t = useTheme();
  return (
    <Row onPress={onPress} last={last}>
      <View style={s.grow}>
        <Text numberOfLines={2} style={[s.title, { color: t.text }]}>
          {lane.intent || "No intent yet"}
        </Text>
        <View style={s.meta}>
          <Text style={[s.lane, { color: t.text2 }]}>{lane.name}</Text>
          <ActorChip actor={lane.provenance.actor} />
        </View>
        <View style={s.meta}>
          {agent?.running && <Dot live />}
          <Text style={[s.sub, { color: lane.has_conflict ? t.text : t.text2, fontWeight: lane.has_conflict ? "700" : "400" }]}>
            {laneState(lane, agent)}
          </Text>
          <Text style={[s.sub, { color: t.text3 }]}>· {timeAgo(lane.created_at)}</Text>
        </View>
      </View>
      <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
    </Row>
  );
}

export function AgentRow({ run, onPress, last, showRepo }: { run: AgentRun; onPress: () => void; last?: boolean; showRepo?: boolean }) {
  const t = useTheme();
  const repo = run.repo.split("/").pop();
  return (
    <Row onPress={onPress} last={last}>
      <Dot live={run.running} />
      <View style={s.grow}>
        <Text numberOfLines={2} style={[s.title, { color: t.text }]}>
          {run.task}
        </Text>
        <View style={s.meta}>
          <Text style={[s.lane, { color: t.text2 }]}>{showRepo ? `${repo} / ${run.lane}` : run.lane}</Text>
          <Chip accent={run.running}>{run.agent}</Chip>
        </View>
        <Text style={[s.sub, { color: t.text2 }]}>
          {run.running ? "running" : run.exit_code === 0 ? "finished" : `stopped (exit ${run.exit_code})`} · {timeAgo(run.started_at)}
        </Text>
      </View>
      <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
    </Row>
  );
}

const s = StyleSheet.create({
  grow: { flex: 1, gap: 6 },
  title: { fontSize: 16, fontWeight: "500", lineHeight: 21 },
  meta: { flexDirection: "row", alignItems: "center", flexWrap: "wrap", gap: space.sm },
  lane: { fontFamily: mono, fontSize: 12 },
  sub: { fontSize: 13 },
});
