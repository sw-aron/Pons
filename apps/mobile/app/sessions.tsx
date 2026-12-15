import { chatCost } from "@pons/client";
import { timeAgo } from "@pons/client";
import { useLocalSearchParams, useRouter } from "expo-router";
import { Text, View } from "react-native";
import { Screen } from "../components/Screen";
import { Banner, Button, Card, Chip, ErrorBox, Label, Row, Spinner } from "../components/ui";
import { confirm } from "../lib/confirm";
import { useAction, usePoll } from "../lib/hooks";
import { canWrite, useClient, useSession } from "../lib/session";
import { useTheme } from "../lib/theme";

export default function Sessions() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo } = useLocalSearchParams<{ repo: string }>();
  const { data, error, loading, reload } = usePoll(() => client.chatSessions(repo), [repo], 0);
  const action = useAction();
  const write = canWrite(me, demo);

  const end = () =>
    void action.run("end", async () => {
      if (!(await confirm("End with a handoff?", "The chat writes a summary and handoff notes; the next message starts a new session with it.", "End session"))) return;
      const out = await client.chatEnd(repo);
      await reload();
      return out.archived ? `Session ${out.archived.id} ended.` : "The chat is writing its handoff; the session ends when it's done.";
    });
  const reset = () =>
    void action.run("reset", async () => {
      if (!(await confirm("Start over without a handoff?", "The current conversation is archived and forgotten by the chat. Lanes and landings stay.", "Start over", true))) return;
      await client.chatReset(repo);
      await reload();
      return "Started over. The next message begins a new session.";
    });

  return (
    <Screen onRefresh={reload}>
      {write && (
        <View style={{ flexDirection: "row", gap: 8, flexWrap: "wrap" }}>
          <Button title="End with handoff" kind="primary" busy={action.busy === "end"} disabled={!!action.busy} onPress={end} />
          <Button title="Start over" kind="ghost" busy={action.busy === "reset"} disabled={!!action.busy} onPress={reset} />
        </View>
      )}
      {action.notice && <Banner onClose={() => action.setNotice(null)}>{action.notice}</Banner>}
      {(action.error || error) && <ErrorBox message={action.error ?? error ?? ""} />}
      {loading && !data && <Spinner />}
      <Label>Sessions</Label>
      <Card>
        {(data ?? []).map((s, i, all) => (
          <Row
            key={s.id}
            last={i === all.length - 1}
            onPress={s.current ? () => router.back() : () => router.push({ pathname: "/session", params: { repo, id: String(s.id) } })}
          >
            <View style={{ flex: 1, gap: 4 }}>
              <View style={{ flexDirection: "row", gap: 8, alignItems: "center" }}>
                <Text style={{ color: t.text, fontSize: 16, fontWeight: "500" }}>Session {s.id}</Text>
                {s.current && <Chip accent>current</Chip>}
              </View>
              {s.summary ? (
                <Text numberOfLines={3} style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>
                  {s.summary}
                </Text>
              ) : null}
              <Text style={{ color: t.text3, fontSize: 12 }}>
                {s.turns} turn{s.turns === 1 ? "" : "s"} · cost {chatCost(s.cost_usd, s.cost_unknown_turns, s.backend === "codex")}
                {s.lanes.length ? ` · ${s.lanes.join(", ")}` : ""} · {timeAgo((s.ended_at ?? s.started_at) / 1000)}
              </Text>
            </View>
            <Text style={{ color: t.text3, fontSize: 20 }}>›</Text>
          </Row>
        ))}
      </Card>
    </Screen>
  );
}
