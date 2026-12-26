import type { ChatStatus, ChatThread, ChatThreads, ThreadApproval, RepoEntry } from "@pons/client";
import { Stack, useLocalSearchParams } from "expo-router";
import { useEffect, useState } from "react";
import { ScrollView, Text, TextInput, View } from "react-native";
import { ProjectWorkers } from "../components/ProjectWorkers";
import { OperationDetails } from "../components/OperationDetails";
import { ThreadRequest } from "../components/ThreadRequest";
import { ChatView } from "../components/Chat";
import { Button, Empty, ErrorBox, Spinner, headerAction } from "../components/ui";
import { useHandoff } from "../lib/useHandoff";
import { useFollowChat } from "../lib/chat";
import { confirm } from "../lib/confirm";
import { useAction } from "../lib/hooks";
import { useSession } from "../lib/session";
import { sendOnce, sessionKey, threadMemory, type ThreadMemory } from "../lib/threadMemory";
import { space, useTheme } from "../lib/theme";

export default function ThreadScreen() {
  const { host, client, me } = useSession();
  const { id, hostId } = useLocalSearchParams<{ id: string; hostId: string }>();
  if (!host || host.id !== hostId || !id || !client.threads || me?.effective !== "owner") {
    return <Empty>Open this chat from its paired host.</Empty>;
  }
  return <Conversation key={JSON.stringify([sessionKey(client), me.id, id])} api={client.threads} id={id} memory={threadMemory(client, id)} />;
}

function Conversation({ api, id, memory }: { api: ChatThreads; id: string; memory: ThreadMemory }) {
  const t = useTheme();
  const { client } = useSession();
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState("");
  const [repos, setRepos] = useState<RepoEntry[] | null>(null);
  const action = useAction();
  const transfer = useHandoff(memory);
  // Repository events may belong to a different chat on the same project.
  // Follow only this thread's cursor and publish metadata with its log.
  const chat = useFollowChat<ChatStatus & { thread: ChatThread; requests?: ThreadApproval[] }>(id, async since => {
    const { thread, log } = await api.open(id, since);
    const waiting = log.status.approvals?.some(a => a.status === "pending")
      ? await api.waiting(id).catch(() => null) : null;
    return { entries: log.entries, status: { ...log.status, thread, requests: waiting?.approvals } };
  }, null, 1500);
  const thread = chat.status?.thread;
  useEffect(() => {
    if (thread) memory.seen = chat.entries.at(-1)?.seq ?? 0;
  }, [thread, chat.entries, memory]);
  if (!thread) return chat.error ? <ErrorBox message={chat.error} /> : <Spinner />;

  const update = (perform: () => Promise<ChatThread>) => action.run("update", async () => {
    await perform();
    setEditing(false);
    setRepos(null);
    await chat.refresh();
  });
  const archive = async () => {
    if (thread.archived) return update(() => api.restore(id));
    if (await confirm("Archive chat?", "Ongoing work continues. You can restore the chat from Archived.", "Archive")) {
      await update(() => api.archive(id));
    }
  };
  const toggle = () => {
    setTitle(thread.title);
    setRepos(null);
    setEditing(!editing);
    action.setError(null);
  };

  return <>
    <Stack.Screen options={{ title: thread.title, ...headerAction(t, editing ? "Done" : "Options", toggle) }} />
    {editing && <ScrollView keyboardShouldPersistTaps="handled" style={{ flexGrow: 0, maxHeight: "45%" }}
      contentContainerStyle={{ paddingHorizontal: space.lg, gap: space.sm }}>
      <View style={{ flexDirection: "row", alignItems: "center" }}>
        <TextInput value={title} onChangeText={setTitle} accessibilityLabel="Chat title"
          style={{ color: t.text, backgroundColor: t.raised, padding: 12, borderRadius: 12, flex: 1, fontSize: 16 }} />
        <Button title="Rename" disabled={!!action.busy || !title.trim() || title === thread.title}
          onPress={() => void update(() => api.rename(id, title))} />
      </View>
      {thread.repo ? <Text style={{ color: t.text2 }}>{thread.repo}</Text> :
        <Button title="Connect repository" disabled={!!action.busy}
          onPress={() => void action.run("repos", async () => setRepos(await client.repos()))} />}
      {repos && <>
        <Text style={{ color: t.text2 }}>{repos.length ? "Connecting keeps your chat here. You’ll review each worker request." : "No repositories registered on this host."}</Text>
        {repos.map(repo => <Button key={repo.path} title={repo.path} disabled={!!action.busy}
          onPress={() => void update(() => api.connect(id, repo.path))} />)}
      </>}
      {thread.repo && <ProjectWorkers threads={api} threadId={id} />}
      <OperationDetails api={api} id={id} />
      <Button title={thread.archived ? "Restore" : "Archive"} disabled={!!action.busy} onPress={() => void archive()} />
      {action.error && <ErrorBox message={action.error} />}
    </ScrollView>}
    <ChatView entries={chat.entries} status={chat.status} error={chat.error}
      autoFocus memory={memory} canAnswer={false}
      renderPending={approval => {
        const card = chat.status?.requests?.find(a => a.id === approval.id && a.created_at === approval.created_at);
        return card && !chat.error && <ThreadRequest key={card.receipt} card={card} api={api} inChat reload={chat.refresh} />;
      }}
      aboveComposer={thread.origin === "discord" && (
        <Text style={{ color: t.text2, fontSize: 13, lineHeight: 18, paddingVertical: space.xs }}>
          Discord requests get private replies. Messages here aren’t automatically sent to Discord, but later Discord requests can use this chat’s context.
        </Text>
      )}
      cantSend={thread.archived ? "Restore this chat in Options to send messages." : null}
      empty="What would you like to explore?"
      onSend={async text => {
        if (await transfer(text)) return;
        const messageId = await sendOnce(memory, text, request => api.send(id, request, text));
        await chat.refresh();
        return messageId;
      }}
      onStop={async () => {
        await api.stop(id);
        await chat.refresh();
      }}
    />
  </>;
}
