// An ended session, read-only.
import { Stack, useLocalSearchParams } from "expo-router";
import { ChatView } from "../components/Chat";
import { usePoll } from "../lib/hooks";
import { useClient } from "../lib/session";

export default function SessionView() {
  const client = useClient();
  const { repo, id } = useLocalSearchParams<{ repo: string; id: string }>();
  const { data, error } = usePoll(() => client.chatShow(repo, Number(id)), [repo, id], 0);
  return (
    <>
      <Stack.Screen options={{ title: `Session ${id}` }} />
      <ChatView
        entries={data?.entries ?? []}
        status={null}
        error={error}
        canAnswer={false}
        cantSend={data?.session.summary ? `Summary: ${data.session.summary}` : "An ended session (read-only)."}
        onSend={async () => {}}
        onAnswer={async () => {}}
      />
    </>
  );
}
