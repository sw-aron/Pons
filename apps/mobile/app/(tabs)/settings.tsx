// Hosts (pair, switch, remove), this device's access, paired devices
// (devices.tsx, #146), push notifications, the host's notification switches
// (`pons notify`, admin only) and the host's GitHub App status (read-only:
// it's set up on the Mac).
import type { NotifyKindSetting } from "@pons/client";
import Constants from "expo-constants";
import { useRouter } from "expo-router";
import { useState } from "react";
import { StyleSheet, Switch, Text, View } from "react-native";
import { Screen } from "../../components/Screen";
import { Banner, Button, Card, Chip, Empty, ErrorBox, Label, Row } from "../../components/ui";
import { confirm } from "../../lib/confirm";
import { removeHost, updateHost } from "../../lib/hosts";
import { useAction, usePoll } from "../../lib/hooks";
import { easProjectId, pushAvailable, turnOffPush, turnOnPush } from "../../lib/push";
import { canAdmin, useSession } from "../../lib/session";
import { space, useTheme } from "../../lib/theme";

const LABEL: Record<string, string> = {
  agent_finished: "Agent finished",
  checks_failed: "Checks failed",
  lane_ready: "Lane ready to land",
  approval_needed: "Approval needed",
  landed: "Landed",
  queue_failed: "Queue failed",
  task_status: "Task status changed",
  chat_reply: "Chat replied",
  chat_approval: "Chat asks to allow something",
  trunk_red: "Trunk is red after a merge",
  lanes_overlap: "Lanes change the same lines",
  disk_space: "Disk space is low",
};

export default function Settings() {
  const t = useTheme();
  const router = useRouter();
  const session = useSession();
  const { host, hosts, demo, me, meError, client } = session;
  const admin = canAdmin(me, demo);
  const action = useAction();
  const [kinds, setKinds] = useState<NotifyKindSetting[] | null>(null);
  const notify = usePoll(() => client.notifyList(), [], 0);
  const ghApp = usePoll(() => client.githubAppStatus(), [], 0);
  const shownKinds = kinds ?? notify.data;
  const canPush = pushAvailable();

  const forget = async (id: string, label: string) => {
    const ok = await confirm(`Remove ${label}?`, "This phone forgets the host and its token. Revoke the token on the Mac too if the phone is lost.", "Remove", true);
    if (!ok) return;
    const h = hosts.find((x) => x.id === id);
    if (h?.push && host?.id === id) await turnOffPush(client).catch(() => {});
    await removeHost(id);
    await session.reloadHosts();
  };

  const togglePush = (on: boolean) =>
    void action.run("push", async () => {
      if (!host) return;
      if (on) {
        const r = await turnOnPush(client);
        if (!r.ok) throw new Error(r.message);
        await updateHost(host.id, { push: true });
        await session.reloadHosts();
        return `Pushes on: this phone (${r.device.token_name}) gets notifications from ${host.label}.`;
      }
      await turnOffPush(client);
      await updateHost(host.id, { push: false });
      await session.reloadHosts();
      return "Pushes off for this host.";
    });

  return (
    <Screen>
      <Label right={<Button title="Add" kind="ghost" onPress={() => router.push("/pair")} style={s.small} />}>Hosts</Label>
      {hosts.length === 0 ? (
        <>
          <Empty>No host yet. You're looking at demo data.</Empty>
          <Button title="Pair your Mac" kind="primary" onPress={() => router.push("/pair")} />
        </>
      ) : (
        <Card>
          {hosts.map((h, i) => (
            <Row key={h.id} last={i === hosts.length - 1} onPress={() => void session.switchHost(h.id)}>
              <View style={[s.radio, { borderColor: host?.id === h.id ? t.acc : t.borderStrong }]}>
                {host?.id === h.id && <View style={[s.radioDot, { backgroundColor: t.acc }]} />}
              </View>
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={{ color: t.text, fontSize: 16, fontWeight: "500" }}>{h.label}</Text>
                <Text numberOfLines={1} style={{ color: t.text3, fontSize: 12 }}>
                  {h.url}
                  {h.deviceName ? ` · as ${h.deviceName}` : ""}
                </Text>
              </View>
              <Button title="Remove" kind="ghost" style={s.small} onPress={() => void forget(h.id, h.label)} />
            </Row>
          ))}
        </Card>
      )}

      {!demo && (
        <>
          <Label>This device</Label>
          <Card>
            <Row last>
              <View style={{ flex: 1, gap: 6 }}>
                {me ? (
                  <>
                    <Text style={{ color: t.text, fontSize: 16 }}>{me.name}</Text>
                    <View style={s.chips}>
                      <Chip accent>{me.scope} token</Chip>
                      <Chip>role: {me.effective}</Chip>
                    </View>
                    <Text style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>
                      {me.effective === "owner"
                        ? "Can chat, land and answer approvals."
                        : me.effective === "maintainer"
                          ? "Can chat, start agents and land. Approvals need an admin token."
                          : me.effective === "contributor"
                            ? "Can make lanes and notes and start scoped agents."
                            : "Read-only."}
                    </Text>
                  </>
                ) : (
                  <Text style={{ color: t.text2 }}>{meError ?? "…"}</Text>
                )}
              </View>
            </Row>
          </Card>

          <Label>Machines</Label>
          <Card>
            <Row last onPress={() => router.push("/machines")}>
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={{ color: t.text, fontSize: 16 }}>Machines on {host?.label}</Text>
                <Text style={{ color: t.text2, fontSize: 13 }}>Which computers run checks, and what they're running.</Text>
              </View>
              <Text style={{ color: t.text3, fontSize: 18 }}>›</Text>
            </Row>
          </Card>

          <Label>Paired devices</Label>
          <Card>
            <Row last onPress={() => router.push("/devices")}>
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={{ color: t.text, fontSize: 16 }}>Devices paired with {host?.label}</Text>
                <Text style={{ color: t.text2, fontSize: 13 }}>
                  {admin ? "Phones, machines and laptops: rename, change access, remove." : "This phone: rename or remove it."}
                </Text>
              </View>
              <Text style={{ color: t.text3, fontSize: 18 }}>›</Text>
            </Row>
          </Card>

          <Label>Push notifications</Label>
          <Card>
            <Row>
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={{ color: t.text, fontSize: 16 }}>Pushes from {host?.label}</Text>
                <Text style={{ color: t.text2, fontSize: 13 }}>Approvals, agents finishing, chat replies. Names only, never code.</Text>
              </View>
              <Switch value={canPush && !!host?.push} disabled={!canPush || action.busy === "push"} onValueChange={togglePush} trackColor={{ true: t.acc }} thumbColor="#ffffff" {...{ activeThumbColor: "#ffffff" }} />
            </Row>
            <View style={s.pad}>
              <Button
                title="Send a test push"
                kind="ghost"
                disabled={!canPush || !host?.push || !!action.busy}
                busy={action.busy === "test"}
                onPress={() => void action.run("test", async () => `Sent to ${(await client.pushTest()).sent} phone(s).`)}
              />
            </View>
          </Card>
          {!canPush ? (
            <Text style={[s.hint, { color: t.text3 }]}>This build has no push notifications (installed with a free Apple ID). Everything else works; reinstall with a paid developer account to get pushes.</Text>
          ) : !easProjectId() && (
            <Text style={[s.hint, { color: t.text3 }]}>This build has no EAS project id yet, so it can't get a push token (owner setup: eas init).</Text>
          )}
        </>
      )}
      {action.notice && <Banner onClose={() => action.setNotice(null)}>{action.notice}</Banner>}
      {action.error && <ErrorBox message={action.error} />}

      <Label>Notification kinds</Label>
      {notify.error && <ErrorBox message={notify.error} />}
      <Card>
        {(shownKinds ?? []).map((k, i, all) => (
          <Row key={k.kind} last={i === all.length - 1}>
            <View style={{ flex: 1, gap: 2 }}>
              <Text style={{ color: t.text, fontSize: 15 }}>{LABEL[k.kind] ?? k.kind}</Text>
              <Text style={{ color: t.text2, fontSize: 12 }}>{k.description}</Text>
            </View>
            <Switch
              value={k.enabled}
              disabled={!admin || action.busy === k.kind}
              trackColor={{ true: t.acc }} thumbColor="#ffffff" {...{ activeThumbColor: "#ffffff" }}
              onValueChange={(on) => void action.run(k.kind, async () => setKinds(await client.notifySet(k.kind, on)))}
            />
          </Row>
        ))}
      </Card>
      <Text style={[s.hint, { color: t.text3 }]}>
        The host's switches (pons notify): they apply to the Mac, this phone and every other device.{admin ? "" : " Changing them needs an admin token."}
      </Text>

      <Label>GitHub App</Label>
      <Card>
        <Row last>
          <View style={{ flex: 1, gap: 4 }}>
            {ghApp.data?.configured && ghApp.data.app ? (
              <>
                <Text style={{ color: t.text, fontSize: 16 }}>{ghApp.data.app.name}</Text>
                <View style={s.chips}>
                  <Chip accent>{ghApp.data.events === "webhook" ? "webhooks" : "polling"}</Chip>
                  <Chip>owner: {ghApp.data.app.owner_login}</Chip>
                </View>
                {ghApp.data.activity.last_check_post && (
                  <Text style={{ color: t.text2, fontSize: 12 }}>Check runs: {ghApp.data.activity.last_check_post.detail}</Text>
                )}
                {ghApp.data.activity.last_webhook && (
                  <Text style={{ color: t.text2, fontSize: 12 }}>Last event: {ghApp.data.activity.last_webhook.detail}</Text>
                )}
              </>
            ) : (
              <Text style={{ color: t.text2, fontSize: 13 }}>
                {ghApp.error ?? (ghApp.data ? "Not set up. Create it on the Mac in Settings › GitHub App." : "…")}
              </Text>
            )}
          </View>
        </Row>
      </Card>
      <Text style={[s.hint, { color: t.text3 }]}>Read-only here: creating, installing and removing the app happen on the Mac.</Text>

      <Label>About</Label>
      <Text style={[s.hint, { color: t.text3 }]}>Pons {Constants.expoConfig?.version ?? ""}. The phone is a remote control: repos stay on your Mac.</Text>
    </Screen>
  );
}

const s = StyleSheet.create({
  small: { minHeight: 32, paddingHorizontal: space.sm },
  radio: { width: 20, height: 20, borderRadius: 10, borderWidth: 2, alignItems: "center", justifyContent: "center" },
  radioDot: { width: 10, height: 10, borderRadius: 5 },
  chips: { flexDirection: "row", gap: space.sm, flexWrap: "wrap" },
  pad: { paddingHorizontal: space.sm, paddingBottom: space.sm, alignItems: "flex-start" },
  hint: { fontSize: 12, lineHeight: 17, marginTop: space.sm },
});
