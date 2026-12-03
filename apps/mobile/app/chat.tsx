// The project's main chat: the orchestrator that works only through Pons.
// Read, send (queued while a turn runs), stop, answer approvals inline, and
// manage sessions: end with a handoff (the chat writes a summary and notes),
// start over, or read earlier sessions.
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { ChatView } from "../components/Chat";
import { HeaderAction } from "../components/ui";
import { confirm } from "../lib/confirm";
import { useFollowChat } from "../lib/chat";
import { canAdmin, canWrite, useClient, useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export default function MainChat() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const { repo, draft } = useLocalSearchParams<{ repo: string; draft?: string }>();
  const name = repo.split("/").pop() ?? repo;
  const chat = useFollowChat(`main:${repo}`, (since) => client.chatLog(repo, since === undefined ? { limit: 300 } : { since }), repo);
  const st = chat.status;

  const menu = async () => {
    // Native action sheets differ per platform; three plain questions keep it simple.
    if (await confirm("End this session?", "The chat writes a summary and handoff notes, then the next message starts a new session with that summary.", "End with handoff")) {
      await client.chatEnd(repo);
      await chat.refresh();
    }
  };

  const contextPct = st?.context_tokens && st.context_limit ? Math.round((100 * st.context_tokens) / st.context_limit) : null;
  return (
    <>
      <Stack.Screen
        options={{
          title: name,
          headerRight: () => (
            <HeaderAction label="Sessions" onPress={() => router.push({ pathname: "/sessions", params: { repo } })} />
          ),
        }}
      />
      <ChatView
        entries={chat.entries}
        status={st}
        error={chat.error}
        canAnswer={canAdmin(me, demo)}
        cantSend={canWrite(me, demo) ? null : "Talking to the chat needs a write token (it starts agents and lands)."}
        onSend={async (text) => {
          const sent = await client.chatSend(repo, text);
          chat.setStatus(sent.status);
          await chat.refresh();
        }}
        onStop={async () => {
          chat.setStatus(await client.chatStop(repo));
        }}
        onAnswer={async (id, allow, always) => {
          await client.chatAnswer(repo, id, allow, always);
          await chat.refresh();
        }}
        initialText={draft}
        empty="Ask the chat to do something in this project. It works in its own lanes and lands through Pons."
        header={
          st ? (
            <View style={[s.head, { borderBottomColor: t.border }]}>
              <Text style={{ color: t.text3, fontSize: 12 }}>
                Session {st.session ?? 1}
                {st.model ? ` · ${st.model}` : ""}
                {typeof st.session_cost_usd === "number" ? ` · est. $${st.session_cost_usd.toFixed(2)}` : ""}
                {contextPct !== null ? ` · context ${contextPct}%` : ""}
              </Text>
              {canWrite(me, demo) && (
                <Pressable onPress={() => void menu()} hitSlop={8}>
                  <Text style={{ color: t.accText, fontSize: 12, fontWeight: "600" }}>End session</Text>
                </Pressable>
              )}
            </View>
          ) : null
        }
      />
    </>
  );
}

const s = StyleSheet.create({
  head: { flexDirection: "row", justifyContent: "space-between", alignItems: "center", paddingBottom: space.sm, borderBottomWidth: StyleSheet.hairlineWidth, marginBottom: space.sm },
});
