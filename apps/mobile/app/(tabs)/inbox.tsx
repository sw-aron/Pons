// Everything waiting for a person: approvals the chat and lane agents ask
// for, lanes whose protected files need an approval, and the notifications
// that came in while the app was open. Answering is the human path: agents
// never answer approvals.
import { GENERAL_CHAT, type SecretRequest, timeAgo, type ChatApproval, type Decision, type RepoEntry, type Review } from "@pons/client";
import { useFocusEffect, useRouter } from "expo-router";
import { useCallback, useEffect, useRef, useState } from "react";
import { StyleSheet, Text, View } from "react-native";
import { SecretRequestCard, secretActions } from "../../components/Secrets";
import { ThreadRequest } from "../../components/ThreadRequest";
import { conversationInbox, inboxRequests, requestExpiry, requestKey } from "../../lib/inboxRequests";
import { Decisions } from "../../components/Decisions";
import { sessionKey } from "../../lib/threadMemory";
import { ApprovalCard } from "../../components/Chat";
import { ConnectionNote } from "../../components/HostBar";
import { Screen } from "../../components/Screen";
import { Button, Card, Empty, ErrorBox, Label, Row, Spinner } from "../../components/ui";
import { confirm } from "../../lib/confirm";
import { anyChange, usePoll } from "../../lib/hooks";
import { canAdmin, canWrite, useClient, useSession } from "../../lib/session";
import { space, useTheme } from "../../lib/theme";

interface Waiting {
  generation: number;
  chats: Awaited<ReturnType<typeof conversationInbox>>;
  decisions: { repo: RepoEntry; cards: Decision[] }[];
  approvals: { repo: RepoEntry; approval: ChatApproval; offset: number }[];
  secrets: { repo: RepoEntry; request: SecretRequest; offset: number }[];
  protectedLanes: { repo: RepoEntry; review: Review }[];
  /** Repos whose lanes couldn't be read (moved or deleted on the Mac, say). */
  unavailable: RepoEntry[];
}

export default function Inbox() {
  const { client, me } = useSession();
  return <HostInbox key={JSON.stringify([sessionKey(client), me?.effective])} />;
}

function HostInbox() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo, host, feed, markFeedRead } = useSession();
  const admin = canAdmin(me, demo);
  const generation = useRef(0);
  const [focused, setFocused] = useState(false);
  const [now, setNow] = useState(Date.now);
  useFocusEffect(useCallback(() => {
    generation.current++;
    setFocused(true);
    setNow(Date.now());
    return () => { generation.current++; setFocused(false); };
  }, []));

  useFocusEffect(
    useCallback(() => {
      return () => markFeedRead();
    }, [markFeedRead]),
  );

  const { data, error, loading, reload } = usePoll(
    async (): Promise<Waiting> => {
      const active = generation.current;
      const [repos, chats] = await Promise.all([
        client.repos(), admin ? conversationInbox(client, GENERAL_CHAT) : { rows: [], earlier: false, incomplete: false },
      ]);
      // The old host chat can still have pending cards. It has no lanes.
      const routes = repos.filter(repo => repo.path !== GENERAL_CHAT);
      if (chats.earlier) routes.push({ path: GENERAL_CHAT, name: "Earlier conversations", added_at: 0 });
      const per = await Promise.all(
        routes.map(async (repo) => {
          const legacy = repo.path === GENERAL_CHAT;
          const [requests, lanes] = await Promise.all([
            inboxRequests(client, repo.path, admin, legacy),
            legacy ? [] : client.lanes(repo.path).catch(() => null),
          ]);
          const { approvals, secrets, decisions, offset } = requests;
          const reviews = await Promise.all(
            (lanes ?? []).filter((l) => l.files.length > 0).map((l) => client.review(repo.path, l.name).catch(() => null)),
          );
          return {
            repo,
            failed: !lanes || requests.incomplete || reviews.some(r => !r),
            decisions,
            approvals: approvals.map(approval => ({ repo, approval, offset })),
            secrets: secrets.map(request => ({ repo, request, offset })),
            protectedLanes: reviews
              .filter((r): r is Review => !!r && (r.protected_files?.length ?? 0) > 0 && !r.approval)
              .map((review) => ({ repo, review })),
          };
        }),
      );
      return {
        generation: active, chats,
        decisions: per.filter(p => p.decisions.length).map(p => ({ repo: p.repo, cards: p.decisions })),
        secrets: per.flatMap(p => p.secrets),
        approvals: per.flatMap((p) => p.approvals),
        protectedLanes: per.flatMap((p) => p.protectedLanes),
        unavailable: per.filter((p) => p.failed).map((p) => p.repo),
      };
    },
    [],
    6000,
    anyChange,
  );

  const fresh = focused && !error && data?.generation === generation.current;
  const timed = !!(data?.chats.rows.length || data?.approvals.length || data?.secrets.length);
  useEffect(() => {
    if (!focused || !timed) return;
    const timer = setInterval(() => setNow(Date.now()), 10_000);
    return () => clearInterval(timer);
  }, [focused, timed]);
  const visible = (row: { offset: number }, expires?: number | null) =>
    !requestExpiry(expires, now + row.offset).expired;
  const requests = data?.chats.rows.filter(row => visible(row, row.card.expires_at)) ?? [];
  const approvals = data?.approvals.filter(row => visible(row, row.approval.expires_at)) ?? [];
  const secrets = data?.secrets.filter(row => visible(row, row.request.expires_at)) ?? [];
  const origin = (repo: RepoEntry, lane: string | null | undefined, expiry: string) => (
    <View style={s.row}>
      <Text style={{ flex: 1, color: t.text2 }}>{[host?.label ?? "Demo", repo.name, lane].filter(Boolean).join(" · ")}</Text>
      {!!expiry && <Text style={{ color: t.accText }}>{expiry}</Text>}
      <Button title="Open chat" onPress={() => router.push(lane
        ? { pathname: "/agent", params: { repo: repo.path, lane } }
        : { pathname: "/chat", params: { repo: repo.path } })} />
    </View>
  );

  const approveLane = async (repo: string, review: Review) => {
    const active = generation.current;
    const ok = await confirm(
      "Approve these protected files?",
      `${review.name}: ${review.protected_files?.join(", ")}\n\nThis version may then land. You're recorded as the approver.`,
      "Approve",
    );
    if (!ok || active !== generation.current) return;
    await client.approve(repo, review.name, review);
    await reload();
  };

  const count = (data?.decisions.reduce((n, row) => n + row.cards.length, 0) ?? 0) + requests.length + approvals.length + secrets.length + (data?.protectedLanes.length ?? 0);
  return (
    <Screen onRefresh={reload}>
      <ConnectionNote />
      {error && <ErrorBox message={error} />}
      {data && data.unavailable.length > 0 && (
        <Text style={{ color: t.text2, fontSize: 13 }}>Couldn't check {data.unavailable.map((r) => r.name).join(", ")}.</Text>
      )}
      {data?.chats.incomplete && <Text style={{ color: t.text2 }}>Some chat requests could not be shown. Refresh after answering.</Text>}
      {loading && !data && <Spinner />}
      <Label>Waiting for you{count ? ` · ${count}` : ""}</Label>
      {data && !error && !data.chats.incomplete && !data.unavailable.length && count === 0 && <Empty>Nothing waiting for you.</Empty>}
      <View style={{ gap: space.md }}>
        {data?.decisions.map(({ repo, cards }) => (
          <View key={repo.path} style={[s.card, { backgroundColor: t.raised, borderColor: t.border }]}>
            <View style={s.row}>
              <Text style={{ flex: 1, color: t.text2 }}>{repo.name}</Text>
              <Button title="Open chat" onPress={() => router.push({ pathname: "/chat", params: { repo: repo.path } })} />
            </View>
            {canWrite(me, demo) ? <Decisions inline repo={repo.path} decisions={cards}
              answer={async (id, choice) => {
                const active = generation.current;
                await client.decisionAnswer(repo.path, id, choice);
                if (active !== generation.current) return;
                if ("clarify" in choice) router.push({ pathname: "/chat", params: { repo: repo.path } });
                else await reload();
              }}
              dismiss={async id => {
                await client.decisionDismiss(repo.path, id);
                await reload();
              }} />
              : cards.map(d => <Text key={d.id} style={{ color: t.text }}>{d.question}</Text>)}
          </View>
        ))}
        {fresh && secrets.map(({ repo, request, offset }) => (
          <View key={requestKey(repo.path, request)} style={{ gap: space.xs }}>
            {origin(repo, request.lane, requestExpiry(request.expires_at, now + offset).label)}
            <SecretRequestCard entry={request} request={request}
              chat={{ lane: request.lane ?? null, general: repo.path === GENERAL_CHAT }}
              actions={admin ? secretActions(client, repo.path, reload) : undefined} />
          </View>
        ))}
        {fresh && host && client.threads && requests.map(({ thread, card, offset }) => (
          <View key={card.receipt} style={{ gap: space.xs }}>
            <View style={s.row}>
              <Text style={{ flex: 1, color: t.text2 }}>{[host.label, thread.title, card.lane,
                requestExpiry(card.expires_at, now + offset).label].filter(Boolean).join(" · ")}</Text>
              <Button title="Open chat" onPress={() => router.push({ pathname: "/thread",
                params: { hostId: host.id, id: thread.thread_id } })} />
            </View>
            <ThreadRequest card={card} api={client.threads!} reload={reload} />
          </View>
        ))}
        {fresh && approvals.map(({ repo, approval, offset }) => (
          <View key={requestKey(repo.path, approval)} style={{ gap: space.xs }}>
            {origin(repo, approval.lane, requestExpiry(approval.expires_at, now + offset).label)}
            <ApprovalCard
              approval={approval}
              canAnswer={admin}
              cantWhy="Answering needs an admin token. Pair again with Admin access."
              onAnswer={async (allow, always) => {
                await client.chatAnswer(repo.path, approval, allow, always);
                await reload();
              }}
              onReply={async (answers) => {
                await client.chatReply(repo.path, approval, answers);
                await reload();
              }}
            />
          </View>
        ))}
        {data?.protectedLanes.map(({ repo, review }) => (
          <View key={`${repo.path}-${review.name}`} style={[s.card, { backgroundColor: t.accSoft, borderColor: t.accBorder }]}>
            <Text style={{ color: t.text3, fontSize: 12 }}>{repo.name}</Text>
            <Text style={[s.title, { color: t.text }]}>{review.name} changes protected files</Text>
            <Text numberOfLines={4} style={{ color: t.text2, fontSize: 13 }}>
              {review.protected_files?.join(", ")}
            </Text>
            <View style={s.row}>
              {admin ? (
                <Button title="Approve" kind="primary" onPress={() => void approveLane(repo.path, review)} />
              ) : (
                <Text style={{ color: t.text2, fontSize: 12 }}>Approving needs an admin token.</Text>
              )}
              <Button title="Review" kind="ghost" onPress={() => router.push({ pathname: "/lane", params: { repo: repo.path, lane: review.name } })} />
            </View>
          </View>
        ))}
      </View>

      <Label>Notifications</Label>
      {feed.length === 0 ? (
        <Empty>Notifications from this host show here while the app is open. Turn on pushes in Settings for the rest.</Empty>
      ) : (
        <Card>
          {feed.map((n, i) => (
            <Row
              key={n.id}
              last={i === feed.length - 1}
              onPress={() =>
                n.kind === "chat_reply"
                  ? router.push({ pathname: "/chat", params: { repo: n.repo } })
                  : n.lane
                    ? router.push({ pathname: "/lane", params: { repo: n.repo, lane: n.lane } })
                    : router.push({ pathname: "/project", params: { repo: n.repo } })
              }
            >
              <View style={[s.unread, { backgroundColor: n.read ? "transparent" : t.acc }]} />
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={{ color: t.text, fontSize: 15, fontWeight: n.read ? "400" : "600" }}>{n.title}</Text>
                <Text numberOfLines={2} style={{ color: t.text2, fontSize: 13 }}>
                  {n.repo_name} · {n.body}
                </Text>
                <Text style={{ color: t.text3, fontSize: 12 }}>{timeAgo(n.received)}</Text>
              </View>
            </Row>
          ))}
        </Card>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  card: { borderRadius: 12, borderWidth: StyleSheet.hairlineWidth, padding: space.md, gap: space.sm },
  title: { fontSize: 15, fontWeight: "600" },
  row: { flexDirection: "row", alignItems: "center", gap: space.sm, flexWrap: "wrap" },
  unread: { width: 8, height: 8, borderRadius: 4 },
});
