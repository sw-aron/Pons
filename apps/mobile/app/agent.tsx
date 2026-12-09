// A lane agent's chat (#67): what it did, follow-up messages (Claude Code
// agents with a session), approvals it asks for, Stop. Agents that can't
// chat (Codex) show their raw log instead.
import { errorText, timeAgo, type AgentChatStatus } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { ChatView } from "../components/Chat";
import { secretActions } from "../components/Secrets";
import { Dot, ErrorBox, headerAction, Spinner } from "../components/ui";
import { useFollowChat } from "../lib/chat";
import { confirm } from "../lib/confirm";
import { usePoll } from "../lib/hooks";
import { canAdmin, canWrite, useClient, useSession } from "../lib/session";
import { mono, space, useTheme } from "../lib/theme";

function RawLog({ repo, lane }: { repo: string; lane: string }) {
  const t = useTheme();
  const client = useClient();
  const { data: log, error } = usePoll(() => client.agentLog(repo, lane), [repo, lane], 1500);
  if (error && !log) return <ErrorBox message={error} />;
  if (!log) return <Spinner />;
  return (
    <ScrollView contentContainerStyle={{ padding: space.lg }}>
      <Text selectable style={{ fontFamily: mono, fontSize: 12, lineHeight: 18, color: t.text }}>
        {log.output}
        {log.running ? "▍" : ""}
      </Text>
    </ScrollView>
  );
}

export default function AgentChat() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo, lane } = useLocalSearchParams<{ repo: string; lane: string }>();
  const [raw, setRaw] = useState(false);
  const chat = useFollowChat<AgentChatStatus>(`agent:${repo}:${lane}`, (since) => client.agentChatLog(repo, lane, since === undefined ? { limit: 300 } : { since }), null, 2000);
  const st = chat.status;
  const noChat = !!chat.error && !st;

  const stop = async () => {
    if (!(await confirm("Stop the agent?", "It stops where it is. Work it already did stays in the lane.", "Stop agent", true))) return;
    await client.agentStop(repo, lane);
    await chat.refresh();
  };

  const cantSend = !canWrite(me, demo)
    ? "Messaging agents needs a write token."
    : st?.archived
      ? `This chat is archived${st.archived_reason ? ` (${st.archived_reason})` : ""}.`
      : st && !st.can_send
        ? "This agent doesn't take follow-up messages (only Claude Code agents with a session do)."
        : null;

  return (
    <View style={{ flex: 1, backgroundColor: t.bg }}>
      <Stack.Screen
        options={{
          title: lane,
          ...headerAction(t, "Review", () => router.push({ pathname: "/lane", params: { repo, lane } })),
        }}
      />
      {st && (
        <View style={[s.head, { borderBottomColor: t.border }]}>
          <Dot live={st.running} />
          <Text style={{ color: t.text2, fontSize: 13, flex: 1 }}>
            {st.agent}
            {st.model ? ` · ${st.model}` : ""} · {st.running ? "working" : "idle"}
            {st.archived_at ? ` · archived ${timeAgo(st.archived_at / 1000)}` : ""}
          </Text>
          <Pressable onPress={() => setRaw(!raw)} hitSlop={8}>
            <Text style={{ color: t.accText, fontSize: 13, fontWeight: "600" }}>{raw ? "Chat" : "Raw log"}</Text>
          </Pressable>
        </View>
      )}
      {raw || noChat ? (
        <>
          {noChat && <Text style={[s.note, { color: t.text3 }]}>No chat for this agent ({errorText(chat.error)}). Showing its log.</Text>}
          <RawLog repo={repo} lane={lane} />
        </>
      ) : (
        <ChatView
          entries={chat.entries}
          status={st}
          error={chat.error}
          canAnswer={canAdmin(me, demo)}
          cantSend={cantSend}
          onSend={async (text) => {
            await client.agentSend(repo, lane, text);
            await chat.refresh();
          }}
          onStop={canWrite(me, demo) ? stop : undefined}
          onAnswer={async (id, allow, always) => {
            await client.chatAnswer(repo, id, allow, always);
            await chat.refresh();
          }}
          {...(canAdmin(me, demo) && !st?.archived
            ? {
                onRun: async (command: string) => {
                  await client.chatRun(repo, command, lane);
                  await chat.refresh();
                },
                onRunStop: async (id: number) => {
                  await client.chatRunStop(repo, id, lane);
                  await chat.refresh();
                },
                onRunOutput: (id: number) => client.chatRunOutput(repo, id, lane),
                runWhere: "the lane",
              }
            : {})}
          onReply={async (id, answers) => {
            await client.chatReply(repo, id, answers);
            await chat.refresh();
          }}
          secrets={canAdmin(me, demo) ? secretActions(client, repo, chat.refresh) : undefined}
          lane={lane}
          placeholder={st?.running ? "Queued until it's done with this step" : "Follow up"}
        />
      )}
    </View>
  );
}

const s = StyleSheet.create({
  head: { flexDirection: "row", alignItems: "center", gap: space.sm, paddingHorizontal: space.lg, paddingVertical: space.sm, borderBottomWidth: StyleSheet.hairlineWidth },
  note: { fontSize: 12, paddingHorizontal: space.lg, paddingTop: space.sm },
});
