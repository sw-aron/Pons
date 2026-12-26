// The project's main chat: the orchestrator that works only through Pons.
// Read, send (queued while a turn runs; Edit or Unsend one no turn has yet,
// #183), stop, answer approvals inline, and
// manage sessions: end with a handoff (the chat writes a summary and notes),
// start over, or read earlier sessions. Opening it opens the session
// (`chat_open`, creating one if there's none) with the composer focused; the
// agent only starts when the first message is sent (#128). The header shows
// the approval mode (#144), which the owner can change here. The general
// chat (L112, repo = GENERAL_CHAT) is this screen without the queued exit.
import { chatCost, type ChatChoice, approvalModeLabel, GENERAL_CHAT, type ApprovalMode } from "@pons/client";
import { Stack, useLocalSearchParams, useRouter } from "expo-router";
import { useMemo, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { ChatModelPicker } from "../components/ChatModelPicker";
import { ChatView } from "../components/Chat";
import { secretActions } from "../components/Secrets";
import { ProjectWorkers } from "../components/ProjectWorkers";
import { Decisions } from "../components/Decisions";
import { Running } from "../components/Running";
import { active as exitActive, ask as askExit, ExitRow } from "../components/Exit";
import { headerAction } from "../components/ui";
import { choose, confirm } from "../lib/confirm";
import { sessionKey, threadMemory } from "../lib/threadMemory";
import { useHandoff } from "../lib/useHandoff";
import { useFollowChat } from "../lib/chat";
import { usePoll } from "../lib/hooks";
import { canAdmin, canWrite, useClient, useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export default function MainChat() {
  const t = useTheme();
  const [focusRequest, setFocusRequest] = useState<{ id: number }>();
  const [details, setDetails] = useState(false);
  const router = useRouter();
  const client = useClient();
  const { me, demo, host } = useSession();
  const { repo, draft, legacyId } = useLocalSearchParams<{ repo: string; draft?: string; legacyId?: string }>();
  const title = legacyId ? threadMemory(client, legacyId).title : undefined;
  const transfer = useHandoff(threadMemory(client, JSON.stringify(["legacy", repo])));
  const general = repo === GENERAL_CHAT;
  const name = title ?? (general ? "Earlier conversations" : (repo.split("/").pop() ?? repo));
  // The first load opens the session; later ones (even before any entry) only read.
  const load = useMemo(() => {
    let opened = false;
    return async (since: number | undefined) => {
      if (since !== undefined) return client.chatLog(repo, { since });
      if (opened || general) return client.chatLog(repo, { limit: 300 });
      const log = await client.chatOpen(repo, { limit: 300 });
      opened = true;
      return log;
    };
  }, [client, repo, general]);
  const chat = useFollowChat(`main:${repo}`, load, repo);
  const st = chat.status;
  const history = general && st?.history_only === true;
  const options = usePoll(() => client.chatAgentOptions(repo), [repo], 60000);
  const [choice, setChoice] = useState<ChatChoice>({});
  const provider = choice.subscription ?? st?.backend ?? options.data?.settings?.orchestrator.subscription ?? "claude";
  // Running agents, for Queue exit (#129).
  const agents = usePoll(() => (general ? Promise.resolve([]) : client.agents(repo)), [repo], 5000);
  const [modeError, setModeError] = useState<string | null>(null);
  const owner = canAdmin(me, demo);

  const pickMode = async () => {
    const picked = await choose(
      "Approval mode",
      "Ask: anything the rules don't allow asks you.\nAuto: safe actions run, risky ones ask.\nFull access: nothing asks.\n\nAlso applies to this project's lane agents. Landing protected paths and secrets always asks.",
      [
        { value: "ask", label: "Ask" },
        { value: "auto", label: "Auto" },
        { value: "full", label: "Full access" },
        { value: "default", label: "Use the default" },
      ],
    );
    if (!picked) return;
    if (picked === "full" && !(await confirm(
      "Use Full access?",
      "The chat and its agents will run any command, fetch from the web and change files without asking you. Only landing protected paths and secrets still ask.",
      "Use Full access",
      true,
    ))) return;
    setModeError(null);
    try {
      chat.setStatus(await client.chatMode(repo, picked as ApprovalMode | "default"));
      await chat.refresh();
    } catch (e) {
      setModeError(e instanceof Error ? e.message : String(e));
    }
  };

  const menu = async () => {
    // Native action sheets differ per platform; three plain questions keep it simple.
    if (await confirm("End this session?", "The chat writes a summary and handoff notes, then the next message starts a new session with that summary.", "End with handoff")) {
      await client.chatEnd(repo);
      await chat.refresh();
    }
  };

  const stopWatch = async (id: number) => {
    if (!(await confirm("Stop watching?", "The general chat stops getting these projects' events.", "Stop watching"))) return;
    try {
      await client.generalUnwatch({ id });
      await chat.refresh();
    } catch (e) {
      setModeError(e instanceof Error ? e.message : String(e));
    }
  };

  const stopBackground = async () => {
    if (await confirm("Stop background tasks?", "This closes the chat's Claude Code process (a running turn stops too). Your next message picks up the same conversation.", "Stop")) {
      chat.setStatus(await client.chatStop(repo, false, true));
      await chat.refresh();
    }
  };

  // The header's button is the queued exit (#129): Queue exit, or Cancel exit
  // while one waits. Sessions moves to the session line below.
  const exit = st?.exit && st.exit.phase !== "cancelled" ? st.exit : null;
  const runningAgents = agents.data?.filter((a) => a.running).length ?? 0;
  const [exitBusy, setExitBusy] = useState(false);
  const exitAction = async (f: () => Promise<unknown>) => {
    setExitBusy(true);
    setModeError(null);
    try { await f(); } catch (e) { setModeError(e instanceof Error ? e.message : String(e)); }
    setExitBusy(false);
    await chat.refresh();
  };
  const exitButton: { label: string; onPress: () => void } | null = general || !canWrite(me, demo) || exitBusy || !st
    ? null
    : exit && (exit.phase === "queued" || exit.phase === "waiting")
      ? { label: "Cancel exit", onPress: () => void exitAction(() => client.exitCancel(repo)) }
      : !exit || !exitActive(exit)
        ? { label: "Queue exit", onPress: () => void (async () => { if (await askExit(runningAgents)) await exitAction(() => client.exitQueue(repo)); })() }
        : null;
  const openSessions = () => router.push({ pathname: "/sessions", params: { repo } });

  const contextPct = st?.context_tokens && st.context_limit ? Math.round((100 * st.context_tokens) / st.context_limit) : null;
  return (
    <>
      <Stack.Screen
        options={{
          title: name,
          ...(exitButton ? headerAction(t, exitButton.label, exitButton.onPress) : headerAction(t, "Sessions", openSessions)),
        }}
      />
      {st && (
        <View style={{ paddingHorizontal: space.md, backgroundColor: t.bg, maxHeight: "42%" }}>
            {!history && <ChatModelPicker options={options.data} error={options.error} reload={options.reload} owner={owner} provider={provider}
              model={choice.model ?? st.model} effort={choice.effort ?? st.effort}
              onChange={(c) => setChoice((old) => ({ ...old, ...c }))}
              controls={<>
              {st.approval_mode && (
                <Pressable
                  onPress={owner ? () => void pickMode() : undefined}
                  disabled={!owner}
                  hitSlop={8}
                  accessibilityRole="button"
                  accessibilityLabel={`Approval mode: ${approvalModeLabel(st.approval_mode)}`}
                  style={[s.mode, { borderColor: st.approval_mode === "full" ? t.accBorder : t.border, backgroundColor: st.approval_mode === "full" ? t.accSoft : "transparent" }]}
                >
                  <Text style={{ color: st.approval_mode === "full" ? t.accText : t.text2, fontSize: 12, fontWeight: "500" }}>
                    {approvalModeLabel(st.approval_mode)}{owner ? " ▾" : ""}
                  </Text>
                </Pressable>
              )}
                <Pressable accessibilityRole="button" accessibilityState={{ expanded: details }} hitSlop={6}
                  style={{ minHeight: 44, justifyContent: "center" }} onPress={() => setDetails(!details)}>
                  <Text style={{ color: t.accText, fontWeight: "500", fontSize: 14 }}>{details ? "Less ▴" : "Details ▾"}</Text>
                </Pressable>
              </>} />}
          <ScrollView keyboardShouldPersistTaps="handled" style={{ flexGrow: 0 }}>
            {details && owner && !general && client.threads && (
              <ProjectWorkers key={JSON.stringify([sessionKey(client), repo])} threads={client.threads} repo={repo} />
            )}
            {details && general && (st.watches ?? []).map((w) => (
              <View key={w.id} style={[s.head, { borderBottomColor: t.border }]}>
                <Text style={{ color: t.text2, fontSize: 12, flex: 1, marginRight: space.sm }} >
                  Watching: {w.repos.map((r) => r.name).join(", ")} · {w.instructions}
                </Text>
                {canWrite(me, demo) && (
                  <Pressable onPress={() => void stopWatch(w.id)} hitSlop={8} accessibilityRole="button">
                    <Text style={{ color: t.accText, fontSize: 12, fontWeight: "600" }}>Stop</Text>
                  </Pressable>
                )}
              </View>
            ))}
            {!general && (
              <ExitRow compact repo={repo} exit={st.exit} running={runningAgents}
                canAct={canWrite(me, demo)} onChanged={() => void chat.refresh()} />
            )}
            {details && <View style={[s.head, { borderBottomColor: t.border }]}>
              <Text style={{ color: t.text2, fontSize: 12, lineHeight: 18, flex: 1 }}>
                {st.backend === "codex" ? "GPT via Codex · " : ""}Session {st.session ?? 1}
                {st.model ? ` · ${st.model}` : ""}
                {typeof st.cost_usd === "number" ? ` · chat total ${chatCost(st.cost_usd, st.cost_unknown_turns, st.backend === "codex")}` : ""}
                {contextPct !== null ? ` · context ${contextPct}%` : ""}
                {st.agent_started === false ? " · ready" : ""}
              </Text>
              {exitButton && (
                <Pressable onPress={openSessions} hitSlop={8} accessibilityRole="button">
                  <Text style={{ color: t.accText, fontSize: 12, fontWeight: "600" }}>Sessions</Text>
                </Pressable>
              )}
              {canWrite(me, demo) && (
                <Pressable onPress={() => void menu()} hitSlop={8}>
                  <Text style={{ color: t.accText, fontSize: 12, fontWeight: "600" }}>End session</Text>
                </Pressable>
              )}
            </View>}
          </ScrollView>
        </View>
      )}
      <ChatView
        entries={chat.entries}
        status={st}
        error={chat.error ?? modeError}
        canAnswer={canAdmin(me, demo)}
        cantSend={general && !st ? "Loading history…" : history ? "Saved history. Use New Chat for a new conversation." : canWrite(me, demo) ? null : "Talking to the chat needs a write token (it starts agents and lands)."}
        canAttach
        chatKey={JSON.stringify([demo ? "demo" : host?.id, "main", repo])}
        onSend={async (text, attachments) => {
          if (await transfer(text, attachments.length)) return;
          const sent = await client.chatSend(repo, text, attachments, choice);
          setChoice({});
          chat.setStatus(sent.status);
          await chat.refresh();
          return sent.id;
        }}
        onUnsend={async (id) => {
          const unsent = await client.chatUnsend(repo, id);
          chat.setStatus(unsent.status);
          await chat.refresh();
          return unsent.message;
        }}
        onAttachment={(message, index, opts) => client.chatAttachment(repo, message, index, opts)}
        onStop={async () => {
          chat.setStatus(await client.chatStop(repo));
        }}
        onAnswer={async (approval, allow, always) => {
          await client.chatAnswer(repo, approval, allow, always);
          await chat.refresh();
        }}
        {...(!history && canAdmin(me, demo)
          ? {
              onRun: async (command: string) => {
                await client.chatRun(repo, command);
                await chat.refresh();
              },
              onRunStop: async (id: number) => {
                await client.chatRunStop(repo, id);
                await chat.refresh();
              },
              onRunOutput: (id: number) => client.chatRunOutput(repo, id),
              runWhere: general ? "the general workspace" : "the repo",
            }
          : {})}
        onReply={async (approval, answers) => {
          await client.chatReply(repo, approval, answers);
          await chat.refresh();
        }}
        secrets={canAdmin(me, demo) ? secretActions(client, repo, chat.refresh) : undefined}
        onDecision={canWrite(me, demo) ? id => setFocusRequest({ id }) : undefined}
        aboveComposer={
          <>
            {/* What it runs now, each with Stop (#247): stopping one is the owner's, like `!`. */}
            <Running
              status={st}
              entries={chat.entries}
              onStop={owner ? async (id) => {
                await client.chatTaskStop(repo, id);
                await chat.refresh();
              } : undefined}
              onStopAll={canWrite(me, demo) ? stopBackground : undefined}
            />
            {canWrite(me, demo) && (
              <Decisions
                key={JSON.stringify([sessionKey(client), repo])}
                repo={repo}
                focusRequest={focusRequest}
                decisions={st?.decisions ?? []}
                answer={async (id, choice) => {
                  chat.setStatus((await client.decisionAnswer(repo, id, choice)).status);
                  await chat.refresh();
                }}
                dismiss={async (id) => {
                  chat.closeDecision(await client.decisionDismiss(repo, id));
                  await chat.refresh();
                }}
              />
            )}
          </>
        }
        initialText={draft}
        autoFocus
        empty={general
          ? "No messages in this session. Use New Chat for new work."
          : "What would you like to work on in this project?"}
      />
    </>
  );
}

const s = StyleSheet.create({
  head: { flexDirection: "row", justifyContent: "space-between", alignItems: "center", gap: space.sm, paddingBottom: space.sm, borderBottomWidth: StyleSheet.hairlineWidth, marginBottom: space.sm },
  mode: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: 8, paddingVertical: 2 },
});
