import { errorText } from "@pons/client";
import { useLocalSearchParams, useRouter } from "expo-router";
import { useState } from "react";
import { ScrollView, StyleSheet, Text, TextInput } from "react-native";
import { Button, ErrorBox, Label } from "../components/ui";
import { useClient } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export default function NewIssue() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { repo } = useLocalSearchParams<{ repo: string }>();
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [labels, setLabels] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = [s.input, { color: t.text, backgroundColor: t.raised, borderColor: t.border }];

  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const issue = await client.issueNew(
        repo,
        title.trim(),
        body.trim(),
        labels.split(",").map((l) => l.trim()).filter(Boolean),
      );
      router.replace({ pathname: "/issue", params: { repo, issue: issue.key } });
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <ScrollView style={{ backgroundColor: t.bg }} contentContainerStyle={s.page} keyboardShouldPersistTaps="handled">
      <Text style={[s.h, { color: t.text }]}>New issue</Text>
      <Label>Title</Label>
      <TextInput style={input} value={title} onChangeText={setTitle} placeholder="What's wrong or wanted" placeholderTextColor={t.text3} autoFocus />
      <Label>Description</Label>
      <TextInput style={[input, { minHeight: 120, textAlignVertical: "top" }]} value={body} onChangeText={setBody} multiline placeholderTextColor={t.text3} placeholder="Details (Markdown)" />
      <Label>Labels (comma-separated)</Label>
      <TextInput style={input} value={labels} onChangeText={setLabels} autoCapitalize="none" placeholder="type: bug, P2: medium" placeholderTextColor={t.text3} />
      {error && <ErrorBox message={error} />}
      <Button title="Create issue" kind="primary" busy={busy} disabled={busy || !title.trim()} onPress={() => void create()} style={{ marginTop: space.lg }} />
    </ScrollView>
  );
}

const s = StyleSheet.create({
  page: { padding: space.lg, paddingBottom: 48 },
  h: { fontSize: 22, fontWeight: "700" },
  input: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, paddingVertical: 10, fontSize: 15 },
});
