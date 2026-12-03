import { timeAgo } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useState } from "react";
import { StyleSheet, Text, TextInput, View } from "react-native";
import { Markdown } from "../components/Markdown";
import { Screen } from "../components/Screen";
import { Banner, Button, Card, Chip, ErrorBox, Label, Spinner } from "../components/ui";
import { useAction, usePoll } from "../lib/hooks";
import { canWrite, useClient, useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export default function IssueScreen() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo, issue } = useLocalSearchParams<{ repo: string; issue: string }>();
  const { data: i, error, reload } = usePoll(() => client.issue(repo, issue), [repo, issue], 0);
  const [comment, setComment] = useState("");
  const action = useAction();
  const write = me?.effective !== "viewer" || demo;

  return (
    <Screen onRefresh={reload}>
      <Stack.Screen options={{ title: issue }} />
      {error && <ErrorBox message={error} />}
      {!i && !error && <Spinner />}
      {i && (
        <>
          <Text style={[s.title, { color: t.text }]}>{i.title}</Text>
          <View style={s.chips}>
            <Chip accent={i.state === "open"}>{i.state}</Chip>
            {i.labels.map((l) => (
              <Chip key={l}>{l}</Chip>
            ))}
            {i.pending_sync && <Chip>not synced to GitHub yet</Chip>}
          </View>
          <Text style={{ color: t.text3, fontSize: 12, marginTop: space.sm }}>
            {i.author.replace(/^(human|agent):/, "")} · opened {timeAgo(i.created_at)}
          </Text>
          {!!i.body && (
            <View style={{ marginTop: space.lg }}>
              <Markdown text={i.body} />
            </View>
          )}

          {i.comments.length > 0 && <Label>Comments</Label>}
          <View style={{ gap: space.md }}>
            {i.comments.map((c) => (
              <Card key={c.id}>
                <View style={{ padding: space.md, gap: 4 }}>
                  <Text style={{ color: t.text3, fontSize: 12 }}>
                    {c.author.replace(/^(human|agent):/, "")} · {timeAgo(c.created_at)}
                  </Text>
                  <Markdown text={c.body} />
                </View>
              </Card>
            ))}
          </View>

          {action.notice && <Banner onClose={() => action.setNotice(null)}>{action.notice}</Banner>}
          {action.error && <ErrorBox message={action.error} />}
          {write && (
            <>
              <Label>Comment</Label>
              <TextInput
                style={[s.input, { color: t.text, backgroundColor: t.raised, borderColor: t.border }]}
                value={comment}
                onChangeText={setComment}
                placeholder="Write a comment"
                placeholderTextColor={t.text3}
                multiline
              />
              <View style={s.row}>
                <Button
                  title="Comment"
                  kind="primary"
                  disabled={!comment.trim() || !!action.busy}
                  busy={action.busy === "comment"}
                  onPress={() =>
                    void action.run("comment", async () => {
                      await client.issueComment(repo, issue, comment.trim());
                      setComment("");
                      await reload();
                    })
                  }
                />
                <Button
                  title={i.state === "open" ? "Close issue" : "Reopen"}
                  kind="ghost"
                  busy={action.busy === "state"}
                  disabled={!!action.busy}
                  onPress={() =>
                    void action.run("state", async () => {
                      await client.issueEdit(repo, issue, { state: i.state === "open" ? "closed" : "open" });
                      await reload();
                    })
                  }
                />
                {i.state === "open" && canWrite(me, demo) && (
                  <Button
                    title="Work on it"
                    kind="ghost"
                    onPress={() => router.push({ pathname: "/chat", params: { repo, draft: `Work on issue ${i.key}: ${i.title}` } })}
                  />
                )}
              </View>
              <Text style={{ color: t.text3, fontSize: 12, marginTop: space.sm }}>Changes go to GitHub on the next issue sync on the Mac.</Text>
            </>
          )}
        </>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  title: { fontSize: 21, fontWeight: "700", lineHeight: 27, marginBottom: space.sm },
  chips: { flexDirection: "row", flexWrap: "wrap", gap: space.sm },
  input: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, padding: space.md, minHeight: 90, fontSize: 15, textAlignVertical: "top" },
  row: { flexDirection: "row", flexWrap: "wrap", gap: space.sm, marginTop: space.sm },
});
