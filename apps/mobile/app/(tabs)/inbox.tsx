// Everything waiting for a person: approvals the chat and lane agents ask
// for, lanes whose protected files need an approval, and the notifications
// that came in while the app was open. Answering is the human path: agents
// never answer approvals.
import { errorText, timeAgo, type ChatApproval, type Decision, type RepoEntry, type Review } from "@pons/client";
import { useFocusEffect, useRouter } from "expo-router";
import { useCallback, useRef } from "react";
import { StyleSheet, Text, View } from "react-native";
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
  decisions: { repo: RepoEntry; cards: Decision[] }[];
  approvals: { repo: RepoEntry; approval: ChatApproval }[];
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
  const { me, demo, feed, markFeedRead } = useSession();
  const admin = canAdmin(me, demo);
  const generation = useRef(0);
  useFocusEffect(useCallback(() => {
    generation.current++;
    return () => { generation.current++; };
  }, []));

  useFocusEffect(
    useCallback(() => {
      return () => markFeedRead();
    }, [markFeedRead]),
  );

  const { data, error, loading, reload } = usePoll(
    async (): Promise<Waiting> => {
      const repos = await client.repos();
      const per = await Promise.all(
        repos.map(async (repo) => {
          // One unreadable repo mustn't hide what the others are waiting for.
          let failed: string | null = null;
          const [status, lanes] = await Promise.all([
            client.chatStatus(repo.path).catch(() => null),
            client.lanes(repo.path).catch((e) => {
              failed = errorText(e);
              return [];
            }),
          ]);
          // One status read serves both cards. Older hosts may expose only
          // the dedicated approvals endpoint.
          const approvals = status?.approvals ?? await client.chatApprovals(repo.path).catch(() => []);
          const reviews = await Promise.all(
            lanes.filter((l) => l.files.length > 0).map((l) => client.review(repo.path, l.name).catch(() => null)),
          );
          return {
            repo,
            failed: failed as string | null,
            decisions: status?.decisions ?? [],
            approvals: approvals.filter((a) => a.status === "pending").map((approval) => ({ repo, approval })),
            protectedLanes: reviews
              .filter((r): r is Review => !!r && (r.protected_files?.length ?? 0) > 0 && !r.approval)
              .map((review) => ({ repo, review })),
          };
        }),
      );
      // All of them: more likely the connection, so keep the last good list.
      if (per.length > 0 && per.every((p) => p.failed !== null)) throw new Error(per[0].failed ?? "");
      return {
        decisions: per.filter(p => p.decisions.length).map(p => ({ repo: p.repo, cards: p.decisions })),
        approvals: per.flatMap((p) => p.approvals),
        protectedLanes: per.flatMap((p) => p.protectedLanes),
        unavailable: per.filter((p) => p.failed !== null).map((p) => p.repo),
      };
    },
    [],
    6000,
    anyChange,
  );

  const approveLane = async (repo: string, review: Review) => {
    const ok = await confirm(
      "Approve these protected files?",
      `${review.name}: ${review.protected_files?.join(", ")}\n\nThis version may then land. You're recorded as the approver.`,
      "Approve",
    );
    if (!ok) return;
    await client.approve(repo, review.name, review);
    await reload();
  };

  const count = (data?.decisions.reduce((n, row) => n + row.cards.length, 0) ?? 0) + (data?.approvals.length ?? 0) + (data?.protectedLanes.length ?? 0);
  return (
    <Screen onRefresh={reload}>
      <ConnectionNote />
      {error && <ErrorBox message={error} />}
      {data && data.unavailable.length > 0 && (
        <Text style={{ color: t.text2, fontSize: 13 }}>Couldn't check {data.unavailable.map((r) => r.name).join(", ")}.</Text>
      )}
      {loading && !data && <Spinner />}
      <Label>Waiting for you{count ? ` · ${count}` : ""}</Label>
      {data && count === 0 && <Empty>Nothing waiting for you.</Empty>}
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
        {data?.approvals.map(({ repo, approval }) => (
          <ApprovalCard
            key={`${repo.path}-${approval.id}`}
            approval={approval}
            showRepo={repo.name}
            canAnswer={admin}
            cantWhy="Answering needs an admin token. Pair again with Admin access."
            onAnswer={async (allow, always) => {
              await client.chatAnswer(repo.path, approval.id, allow, always);
              await reload();
            }}
            onReply={async (answers) => {
              await client.chatReply(repo.path, approval.id, answers);
              await reload();
            }}
          />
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
