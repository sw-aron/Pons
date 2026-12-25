import { errorText, GENERAL_CHAT, RemoteError, type ChatThread, type AgentRun, type ChatStatus, type LaneView, type RepoEntry } from "@pons/client";
import { useFocusEffect, useRouter } from "expo-router";
import { useCallback, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import { ConnectionNote } from "../../components/HostBar";
import { Screen } from "../../components/Screen";
import { Button, Empty, ErrorBox, Spinner } from "../../components/ui";
import { anyChange, useAction, usePoll } from "../../lib/hooks";
import { requestId, sessionKey, threadMemory } from "../../lib/threadMemory";
import { useSession } from "../../lib/session";
import { space, useTheme } from "../../lib/theme";

interface Summary {
  repo: RepoEntry;
  lanes: LaneView[];
  agents: AgentRun[];
  chat: ChatStatus | null;
  /** Why the repo couldn't be read (moved or deleted on the Mac, say). */
  unavailable: string | null;
}

export default function Projects() {
  const { client, me } = useSession();
  return <ChatList key={JSON.stringify([sessionKey(client), me?.id, me?.effective])} />;
}

function ChatList() {
  const t = useTheme();
  const router = useRouter();
  const { client, me, host } = useSession();
  const [query, setQuery] = useState("");
  const [archived, setArchived] = useState(false);
  const action = useAction();
  const creation = useRef<string | null>(null);
  const active = useRef(0);
  useFocusEffect(useCallback(() => {
    active.current++;
    return () => { active.current++; };
  }, []));
  const { data, error, loading, reload } = usePoll(
    async (): Promise<Summary[]> => {
      const repos = await client.repos();
      const list = await Promise.all(
        repos.map(async (repo): Promise<Summary> => {
          try {
            const [lanes, agents, chat] = await Promise.all([
              client.lanes(repo.path),
              client.agents(repo.path),
              client.chatStatus(repo.path).catch(() => null),
            ]);
            return { repo, lanes, agents, chat, unavailable: null };
          } catch (e) {
            // One unreadable repo mustn't hide the others.
            return { repo, lanes: [], agents: [], chat: null, unavailable: errorText(e) };
          }
        }),
      );
      // All of them: more likely the connection, so keep the last good list.
      if (list.length > 0 && list.every((p) => p.unavailable !== null)) throw new Error(list[0].unavailable ?? "");
      return list;
    },
    [],
    5000,
    anyChange,
  );
  // Older hosts and restricted devices keep their previous chat routes.
  const catalog = usePoll(async () => {
    if (client.threads && me?.effective === "owner") {
      try {
        const threads = await client.threads.list();
        // First sight of a conversation establishes this device's baseline.
        for (const row of threads) threadMemory(client, row.thread_id).seen ??= row.last_seq;
        return { threads, legacy: null };
      } catch (e) {
        if (!(e instanceof RemoteError) || (!/unknown variant/i.test(e.message) && e.status !== 403)) throw e;
      }
    }
    return { threads: null, legacy: await client.chatStatus(GENERAL_CHAT).catch(() => null) };
  }, [me?.effective], 5000);
  const threads = catalog.data?.threads;
  const open = (thread: ChatThread) => {
    if (thread.legacy_route) {
      const memory = threadMemory(client, thread.thread_id);
      memory.seen = thread.last_seq;
      memory.title = thread.title;
      router.push({ pathname: "/chat", params: { repo: thread.legacy_route, legacyId: thread.thread_id } });
    } else if (host) {
      router.push({ pathname: "/thread", params: { id: thread.thread_id, hostId: host.id } });
    }
  };
  const create = () => action.run("create", async () => {
    if (!client.threads || !threads) return;
    const generation = active.current;
    const next = await client.threads.create(creation.current ??= requestId());
    creation.current = null;
    if (active.current === generation) open(next);
  });
  const visible = threads?.filter(row => row.archived === archived && row.title.toLowerCase().includes(query.trim().toLowerCase()));
  const pinned = threads && (
    <View style={{ paddingHorizontal: space.lg, paddingVertical: space.sm }}>
      <Button title="New Chat" kind="primary" busy={!!action.busy} onPress={() => void create()} />
    </View>
  );
  return (
    <Screen pinned={pinned} onRefresh={async () => { await Promise.all([reload(), catalog.reload()]); }}>
      <ConnectionNote />
      {catalog.error && <ErrorBox message={catalog.error} />}
      {action.error && <ErrorBox message={action.error} />}
      {catalog.data?.legacy && (
        <Pressable accessibilityRole="button" style={s.row} onPress={() => router.push({ pathname: "/chat", params: { repo: GENERAL_CHAT } })}>
          <Text style={[s.name, { color: t.text }]}>Earlier conversations</Text>
          <Text style={[s.meta, { color: t.accText }]}>{chatState(catalog.data.legacy)}</Text>
        </Pressable>
      )}
      {threads && <>
        <View style={s.row}>
          <TextInput placeholder="Search chats" accessibilityLabel="Search chats" value={query} onChangeText={setQuery}
            placeholderTextColor={t.text3} style={{ flex: 1, backgroundColor: t.raised, color: t.text, borderRadius: 12, padding: 12, fontSize: 16 }} />
          <Button title={archived ? "Recents" : "Archived"} onPress={() => setArchived(!archived)} />
        </View>
        {visible?.length === 0 && <Empty>{query ? "No matching chats" : archived ? "No archived chats" : "Start a conversation with New Chat."}</Empty>}
        {visible?.map(row => {
          const seen = threadMemory(client, row.thread_id).seen;
          const state = [row.blocked ? "Needs attention" : row.running ? "Working" : "",
            seen !== undefined && (row.last_seq ?? 0) > seen ? "Unread" : ""].filter(Boolean).join(" · ");
          return <Pressable key={row.thread_id} accessibilityRole="button" onPress={() => open(row)}
            style={({ pressed }) => [s.row, { backgroundColor: pressed ? t.raised : t.bg }]}>
            <Text numberOfLines={2} style={[s.name, { flex: 1, color: t.text }]}>{row.title}</Text>
            {!!state && <Text style={[s.meta, { color: t.accText }]}>{state}</Text>}
          </Pressable>;
        })}
      </>}
      {error && <ErrorBox message={error} />}
      <Text accessibilityRole="header" style={[s.label, { color: t.text2 }]}>Projects</Text>
      {loading && !data && <Spinner />}
      {data?.length === 0 && <Empty>No projects yet. Add a repo on your Mac and it appears here.</Empty>}
      {data?.map(project => <ProjectThread key={project.repo.path} project={project}
        showPath={data.some(other => other !== project && other.repo.name === project.repo.name)} />)}
    </Screen>
  );
}

function chatState(status: ChatStatus | null): string {
  const pending = status?.approvals?.filter(a => a.status === "pending") ?? [];
  const waiting = pending.some(a => a.category === "question") ? "Needs your answer" :
    pending.length ? "Needs approval" : status?.decisions?.length ? "Decision waiting" : status?.running ? "Working" : "";
  return [waiting, status?.queued && status.queued + " queued"].filter(Boolean).join(" · ");
}

function ProjectThread({ project, showPath }: { project: Summary; showPath: boolean }) {
  const t = useTheme();
  const router = useRouter();
  const { repo, chat, agents, lanes, unavailable } = project;
  const [expanded, setExpanded] = useState(false);
  const open = (pathname: "/project" | "/chat" | "/agent", lane?: string) =>
    router.push({ pathname, params: { repo: repo.path, ...(lane ? { lane } : {}) } });
  const recent = [...agents].sort((a, b) => Number(b.running) - Number(a.running) || b.started_at - a.started_at);
  const seen = new Set<string>();
  const threads = recent.filter(a => {
    if (seen.has(a.lane)) return false;
    seen.add(a.lane);
    return true;
  });
  const active = threads.filter(a => a.running).length;
  const visible = expanded ? threads : threads.slice(0, active);
  const summary = [chatState(chat), lanes.some(l => l.has_conflict) && "Conflict"].filter(Boolean).join(" · ");
  return (
    <View style={[s.project, { borderColor: t.border }]}>
      <View style={s.row}>
        <Pressable style={[s.grow, { minHeight: 44 }]} accessibilityRole="button" accessibilityLabel={"Open " + repo.name + " chat"}
          disabled={unavailable !== null} onPress={() => open("/chat")}>
          <Text numberOfLines={1} style={[s.name, { color: t.text }]}>{repo.name}</Text>
          {(showPath || unavailable !== null) && <Text numberOfLines={1} ellipsizeMode="head" style={[s.meta, { color: t.text2 }]}>{repo.path}</Text>}
          {!!(unavailable || summary) && (
            <Text numberOfLines={2} style={[s.meta, { color: unavailable ? t.text2 : t.accText }]}>{unavailable || summary}</Text>
          )}
        </Pressable>
        {unavailable === null && <>
          {threads.length > active && <Pressable accessibilityRole="button" accessibilityState={{ expanded: !!expanded }}
            accessibilityLabel={repo.name + " agent threads"} onPress={() => setExpanded(!expanded)} style={s.control}>
            <Text style={[s.controlText, { color: t.text2 }]}>{expanded ? "Hide history" : "History"}</Text>
          </Pressable>}
          <Pressable accessibilityRole="button" accessibilityLabel={"Open " + repo.name + " project details"}
            onPress={() => open("/project")} style={s.control}>
            <Text style={[s.controlText, { color: t.text2 }]}>Overview ›</Text>
          </Pressable>
        </>}
      </View>
      {visible.map(a => (
        <Pressable key={a.lane} accessibilityRole="button" onPress={() => open("/agent", a.lane)}
          style={({ pressed }) => [s.child, { borderColor: t.borderStrong, backgroundColor: pressed ? t.raised : t.bg }]}>
          <View style={s.grow}>
            <Text numberOfLines={2} style={[s.task, { color: t.text }]}>{lanes.find(l => l.name === a.lane)?.intent.trim() || a.task.trim() || a.lane}</Text>
            <Text numberOfLines={1} style={[s.meta, { color: a.running ? t.accText : t.text2 }]}>
              {a.running ? "Working" : a.exit_code === 0 ? "Finished" : a.exit_code == null ? "Stopped" : "Failed"} · {a.lane}
            </Text>
          </View>
        </Pressable>
      ))}
    </View>
  );
}

const s = StyleSheet.create({
  grow: { flex: 1, gap: 4, justifyContent: "center", minWidth: 0 },
  label: { fontSize: 14, fontWeight: "500", marginTop: 8, marginBottom: 6 },
  project: { borderBottomWidth: StyleSheet.hairlineWidth, paddingVertical: 6 },
  row: { flexDirection: "row", alignItems: "center", gap: 8, minHeight: 54 },
  name: { fontSize: 17, fontWeight: "600", letterSpacing: -0.2 },
  meta: { fontSize: 13, lineHeight: 17 },
  control: { minHeight: 44, justifyContent: "center", paddingHorizontal: 2 },
  controlText: { fontWeight: "400", fontSize: 14 },
  child: { flexDirection: "row", alignItems: "center", gap: 10, paddingVertical: 9, paddingHorizontal: 14, marginLeft: 3, borderLeftWidth: 1 },
  task: { fontSize: 15, fontWeight: "400" },
});
