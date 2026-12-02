import { errorText, short, timeAgo, type LandOutcome } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useState } from "react";
import { Alert, StyleSheet, Text, View } from "react-native";
import { DiffView } from "../components/Diff";
import { Screen } from "../components/Screen";
import { ActorChip, Banner, Button, CheckRow, Card, Chip, Dot, Empty, ErrorBox, Label, Row, Spinner, StatusMark } from "../components/ui";
import { client } from "../lib/client";
import { usePoll } from "../lib/hooks";
import { mono, space, useTheme } from "../lib/theme";

const KIND: Record<string, string> = { added: "A", modified: "M", deleted: "D", conflict: "!" };

const landed = (out: LandOutcome) =>
  `Landed on ${out.trunk} at ${short(out.commit_id, 10)}` +
  (out.pushed_to ? ` and pushed to ${out.pushed_to}` : "") +
  (out.push_error ? `, but NOT pushed: ${out.push_error}` : "") +
  ". The lane continues with a fresh change.";

export default function LaneReview() {
  const t = useTheme();
  const router = useRouter();
  const { repo, lane } = useLocalSearchParams<{ repo: string; lane: string }>();
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [failure, setFailure] = useState<string | null>(null);

  const { data, error, loading, reload } = usePoll(
    async () => {
      const [review, agents] = await Promise.all([client.review(repo, lane), client.agents(repo)]);
      return { review, agent: agents.find((a) => a.lane === lane) ?? null };
    },
    [repo, lane],
    3000,
  );

  const run = async (name: string, fn: () => Promise<string | null>) => {
    setBusy(name);
    setFailure(null);
    try {
      setNotice(await fn());
    } catch (e) {
      setFailure(errorText(e));
    } finally {
      setBusy(null);
      await reload();
    }
  };

  const r = data?.review;
  const agent = data?.agent;
  const hasChecks = (r?.configured_checks.length ?? 0) > 0;

  const doSync = () =>
    run("sync", async () => {
      const out = await client.sync(repo, lane);
      return out.moved
        ? out.has_conflict
          ? "Moved onto trunk, with conflicts to resolve."
          : "Moved onto the latest trunk. Run checks again before landing."
        : "Already on the latest trunk.";
    });
  const doTest = () =>
    run("test", async () => {
      const out = await client.test(repo, lane);
      return out.passed ? "All checks passed." : "Some checks did not pass.";
    });
  const doLand = () =>
    Alert.alert(hasChecks ? "Test and land?" : "Land?", `"${r?.intent}" goes onto trunk${hasChecks ? " if every check passes" : ""}.`, [
      { text: "Cancel", style: "cancel" },
      {
        text: "Land",
        onPress: () =>
          void run("land", async () => {
            if (hasChecks) {
              const out = await client.landTested(repo, lane);
              return out.land ? landed(out.land) : "Not landed: some checks did not pass.";
            }
            return landed(await client.land(repo, lane));
          }),
      },
    ]);
  const doStop = () =>
    Alert.alert("Stop the agent?", "It stops where it is. Work it already did stays in the lane.", [
      { text: "Cancel", style: "cancel" },
      { text: "Stop agent", style: "destructive", onPress: () => void run("stop", async () => (await client.agentStop(repo, lane), "Agent stopped.")) },
    ]);

  const canLand = !!r && r.files.length > 0 && !r.has_conflict && !agent?.running;

  const footer = r ? (
    <>
      <Button title="Sync" onPress={() => void doSync()} busy={busy === "sync"} disabled={!!busy || r.on_trunk_tip} style={s.flex} />
      <Button
        title={hasChecks ? "Test & land" : "Land"}
        kind="primary"
        onPress={doLand}
        busy={busy === "land"}
        disabled={!!busy || !canLand}
        style={s.flex2}
      />
    </>
  ) : undefined;

  return (
    <Screen onRefresh={reload} footer={footer}>
      <Stack.Screen options={{ title: lane }} />
      {error && !r && <ErrorBox message={error} />}
      {loading && !r && <Spinner />}
      {r && (
        <>
          <Text style={[s.intent, { color: r.intent ? t.text : t.text3 }]}>{r.intent || "No intent yet"}</Text>
          <View style={s.chips}>
            <ActorChip actor={r.provenance.actor} />
            {r.provenance.thread && <Chip mono>{r.provenance.thread}</Chip>}
            <Chip mono>change {short(r.change_id)}</Chip>
            <Chip>{r.has_conflict ? "! conflicts" : r.on_trunk_tip ? "on trunk tip" : "behind trunk"}</Chip>
          </View>
          <Text style={{ color: t.text3, fontSize: 13, marginTop: space.sm }}>started {timeAgo(r.created_at)}</Text>

          {notice && <Banner onClose={() => setNotice(null)}>{notice}</Banner>}
          {failure && <ErrorBox message={failure} />}

          {agent && (
            <>
              <Label>Agent</Label>
              <Card>
                <Row>
                  <Dot live={agent.running} />
                  <View style={{ flex: 1, gap: 2 }}>
                    <Text style={{ color: t.text, fontSize: 16, fontWeight: "500" }}>
                      {agent.agent} {agent.running ? "is working" : agent.exit_code === 0 ? "finished" : "stopped"}
                    </Text>
                    <Text style={{ color: t.text2, fontSize: 13 }}>started {timeAgo(agent.started_at)}</Text>
                  </View>
                </Row>
                <View style={s.agentButtons}>
                  <Button
                    title="View log"
                    kind="default"
                    style={s.flex}
                    onPress={() => router.push({ pathname: "/agent", params: { repo, lane } })}
                  />
                  {agent.running && <Button title="Stop agent" style={s.flex} busy={busy === "stop"} disabled={!!busy} onPress={doStop} />}
                </View>
              </Card>
            </>
          )}

          <Label>{r.ready ? "Ready to land" : "Not ready yet"}</Label>
          {r.ready ? (
            <Text style={{ color: t.text2, fontSize: 14 }}>✓ Checks passed, on the trunk tip, no conflicts.</Text>
          ) : (
            <View style={{ gap: 4 }}>
              {r.blockers.map((b) => (
                <Text key={b} style={{ color: t.text2, fontSize: 14, lineHeight: 20 }}>
                  – {b}
                </Text>
              ))}
            </View>
          )}

          {hasChecks && (
            <>
              <Label
                right={
                  <Button
                    title="Run checks"
                    kind="ghost"
                    onPress={() => void doTest()}
                    busy={busy === "test"}
                    disabled={!!busy || r.files.length === 0}
                    style={s.small}
                  />
                }
              >
                Checks
              </Label>
              <Card>
                {r.configured_checks.map((name, i) => {
                  const result = r.checks.find((c) => c.name === name);
                  const last = i === r.configured_checks.length - 1;
                  return result ? (
                    <CheckRow key={name} check={result} last={last} />
                  ) : (
                    <Row key={name} last={last}>
                      <StatusMark status="none" />
                      <Text style={{ flex: 1, color: t.text, fontSize: 16, fontWeight: "500" }}>{name}</Text>
                      <Text style={{ color: t.text3, fontSize: 13 }}>not run</Text>
                    </Row>
                  );
                })}
              </Card>
            </>
          )}

          <Label>Files · {r.files.length}</Label>
          {r.files.length === 0 ? (
            <Empty>No changes yet.</Empty>
          ) : (
            <Card>
              {r.files.map((f, i) => {
                const st = r.stats.find((x) => x.path === f.path);
                return (
                  <Row key={f.path} last={i === r.files.length - 1}>
                    <Text style={[s.kind, { color: f.kind === "conflict" ? t.text : t.text3 }]}>{KIND[f.kind]}</Text>
                    <Text numberOfLines={1} ellipsizeMode="head" style={[s.path, { color: t.text }]}>
                      {f.path}
                    </Text>
                    {st && st.added !== null && <Text style={[s.num, { color: t.accText }]}>+{st.added}</Text>}
                    {st && st.deleted !== null && <Text style={[s.num, { color: t.text2 }]}>−{st.deleted}</Text>}
                  </Row>
                );
              })}
            </Card>
          )}

          <Label>Diff</Label>
          <DiffView diff={r.diff} truncated={r.diff_truncated} />
        </>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  intent: { fontSize: 22, fontWeight: "700", lineHeight: 28, marginBottom: space.md },
  chips: { flexDirection: "row", flexWrap: "wrap", gap: space.sm },
  flex: { flex: 1 },
  flex2: { flex: 2 },
  small: { minHeight: 32, paddingHorizontal: space.sm },
  agentButtons: { flexDirection: "row", gap: space.md, padding: space.md, paddingTop: 0 },
  kind: { width: 16, fontFamily: mono, fontSize: 13, fontWeight: "700" },
  path: { flex: 1, fontFamily: mono, fontSize: 13 },
  num: { fontFamily: mono, fontSize: 12, fontWeight: "600" },
});
