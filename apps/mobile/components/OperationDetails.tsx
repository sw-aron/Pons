import type { ChatThreads } from "@pons/client";
import { useState } from "react";
import { Text, View } from "react-native";
import { usePoll } from "../lib/hooks";
import { space, useTheme } from "../lib/theme";
import { Button } from "./ui";

type Props = { api: ChatThreads; id: string };

export function OperationDetails({ api, id }: Props) {
  const [expanded, setExpanded] = useState(false);
  return <>
    <Button title={expanded ? "Hide operation details" : "Operation details"} onPress={() => setExpanded(!expanded)} />
    {expanded && <Checkpoint key={id} api={api} id={id} />}
  </>;
}

function Checkpoint({ api, id }: Props) {
  const t = useTheme();
  const { data, error, reload, loading } = usePoll(() => api.checkpoint(id), [api, id]);
  return <View style={{ gap: space.sm, padding: space.md, backgroundColor: t.raised, borderRadius: 12 }}>
    {error ? <Text accessibilityRole="alert" style={{ color: t.text }}>
      Couldn’t verify this checkpoint. Hold status unknown.
    </Text> : data && <>
      <Text style={{ color: t.text, fontWeight: "600" }}>{data.held ? "Operations on hold" : "No owner hold recorded"}</Text>
      <Text style={{ color: t.text2 }}>Checked {new Date(data.at).toLocaleString()}</Text>
      {data.lines.map((line, index) => <Text key={index} style={{ color: t.text }}>{line}</Text>)}
    </>}
    <Button title={loading ? "Checking…" : "Refresh evidence"} disabled={loading} onPress={() => void reload()} />
  </View>;
}
