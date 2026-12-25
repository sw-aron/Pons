// A lane agent's chat (#67): what it did, follow-up messages (Claude Code
// agents with a session), approvals it asks for, Stop. Agents that can't
// chat show their report first.
import { errorText, timeAgo, type AgentChatStatus } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { Markdown } from "../components/Markdown";
import { chatReport } from "../lib/chatActivity";
import { ChatView } from "../components/Chat";
import { secretActions } from "../components/Secrets";
import { Dot, ErrorBox, headerAction, Spinner } from "../components/ui";
import { useFollowChat } from "../lib/chat";
import { confirm } from "../lib/confirm";
import { usePoll } from "../lib/hooks";
import { canAdmin, canWrite, useClient, useSession } from "../lib/session";
import { mono, space, useTheme } from "../lib/theme";

function AgentReport({ repo, lane, running, onChat, onStop }: {
  repo: string; lane: string; running?: boolean; onChat?: () => void; onStop?: () => Promise<void>;
}) {
  const t = useTheme();
  const client = useClient();
  const [expanded, setExpanded] = useState<boolean>();
  const [stopError, setStopError] = useState("");
  const [warnings, setWarnings] = useState(false);
  const { data: log, error } = usePoll(() => client.agentLog(repo, lane), [repo, lane, running], running === false ? 0 : 2000);
  if (error && !log) return <ErrorBox message={error} />;
  if (!log) return <Spinner />;
  const report = chatReport(log);
  const show = expanded ?? (log.running || !report.answer || log.exit_code !== 0);
  return (
    <ScrollView contentContainerStyle={{ padding: space.lg, gap: space.md }}>
      <View style={{ flexDirection: "row", alignItems: "center", justifyContent: "space-between" }}>
        <Text style={{ fontSize: 13, color: t.text2 }}>{report.state}</Text>
        {log.running && onStop && <Pressable style={s.link} accessibilityRole="button" onPress={() => void onStop().catch(e => setStopError(errorText(e)))}>
          <Text style={{ color: t.accText }}>Stop</Text>
        </Pressable>}
      </View>
      {!!stopError && <ErrorBox message={stopError} />}
      <Text selectable style={{ fontSize: 18, fontWeight: "600", color: t.text }}>{log.task}</Text>
      {!!report.answer && <Markdown text={report.answer} />}
      {onChat && <Pressable onPress={onChat} style={s.link} accessibilityRole="button">
        <Text style={{ color: t.accText, fontWeight: "600" }}>Open conversation ›</Text>
      </Pressable>}
      {!!report.output && <Pressable onPress={() => setExpanded(!show)} accessibilityRole="button" accessibilityState={{ expanded: show }} style={s.link}>
        <Text style={{ color: t.text2 }}>{show ? "▾ Hide activity" : "▸ Show activity"}</Text>
      </Pressable>}
      {show && !!report.output && <Text selectable style={{ fontFamily: mono, fontSize: 12, lineHeight: 18, color: t.text }}>{report.output}</Text>}
      {!!report.warnings && <>
        <Pressable onPress={() => setWarnings(!warnings)} accessibilityRole="button" accessibilityState={{ expanded: warnings }} style={s.link}>
          <Text style={{ color: t.text2 }}>{warnings ? "▾ Hide warnings" : "▸ Show warnings"}</Text>
        </Pressable>
        {warnings && <Text selectable style={{ fontFamily: mono, fontSize: 12, color: t.text2 }}>{report.warnings}</Text>}
      </>}
      {error && <ErrorBox message={error} />}
    </ScrollView>
  );
}

export default function AgentChat() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo, lane } = useLocalSearchParams<{ repo: string; lane: string }>();
  const [report, setReport] = useState<boolean>();
  const chat = useFollowChat<AgentChatStatus>(`agent:${repo}:${lane}`, (since) => client.agentChatLog(repo, lane, since === undefined ? { limit: 300 } : { since }), null, 2000);
  const st = chat.status;
  const noChat = !!chat.error && !st;
  // Never put a pending decision, a secret request or a live Stop behind the report.
  const needsChat = st?.approvals?.some(a => a.status === "pending") || st?.secret_requests?.some(r => r.status === "open");
  const showReport = !needsChat && (report ?? (!!st && !st.running && !st.archived && !st.can_send));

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
          {!needsChat && !st.archived && <Pressable onPress={() => setReport(!showReport)} hitSlop={8}>
            <Text style={{ color: t.accText, fontSize: 13, fontWeight: "600" }}>{showReport ? "Chat" : "Report"}</Text>
          </Pressable>}
        </View>
      )}
      {showReport || noChat ? (
        <>
          {noChat && <Text style={[s.note, { color: t.text3 }]}>No chat for this agent ({errorText(chat.error)}). Showing its report.</Text>}
          <AgentReport repo={repo} lane={lane} running={st?.running} onStop={canWrite(me, demo) ? stop : undefined} onChat={noChat ? undefined : () => setReport(false)} />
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
          onAnswer={async (approval, allow, always) => {
            await client.chatAnswer(repo, approval, allow, always);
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
          onReply={async (approval, answers) => {
            await client.chatReply(repo, approval, answers);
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
  link: { minHeight: 44, justifyContent: "center" },
  head: { flexDirection: "row", alignItems: "center", gap: space.sm, paddingHorizontal: space.lg, paddingVertical: space.sm, borderBottomWidth: StyleSheet.hairlineWidth },
  note: { fontSize: 12, paddingHorizontal: space.lg, paddingTop: space.sm },
});
