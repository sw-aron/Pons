// Paired devices (#146): every device token on the host (this phone, other
// phones, machines from Devices #134, laptops), with access, last seen and
// pushes. With an admin token (the owner) rename, change access and remove
// any of them; otherwise only this device's own row, which it may rename or
// remove. Removing revokes the token and forgets its pushes; removing this
// phone also forgets the host here. Same list as Settings › Paired devices
// on the Mac and `pons remote token list`.
import type { PairedDevice } from "@pons/client";
import { timeAgo } from "@pons/client";
import { useState } from "react";
import { StyleSheet, Text, TextInput, View } from "react-native";
import { Screen } from "../components/Screen";
import { Banner, Button, Card, Chip, Empty, ErrorBox, Label, Row, Spinner } from "../components/ui";
import { confirm } from "../lib/confirm";
import { removeHost } from "../lib/hosts";
import { useAction, usePoll } from "../lib/hooks";
import { useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

const KIND: Record<PairedDevice["kind"], string> = { phone: "Phone", machine: "Machine", other: "Other" };
const SCOPES: PairedDevice["scope"][] = ["read", "write", "admin"];

export default function Devices() {
  const t = useTheme();
  const session = useSession();
  const { client, host, demo } = session;
  const list = usePoll(() => client.pairedDevices(), [client], 30000);
  const action = useAction();
  const [editing, setEditing] = useState<{ id: string; what: "name" | "access" } | null>(null);
  const [name, setName] = useState("");
  const devices = list.data?.devices ?? [];
  const manage = !!list.data?.can_manage;

  const rename = (d: PairedDevice) =>
    void action.run(`rename:${d.id}`, async () => {
      const r = await client.pairedDeviceRename(d.id, name.trim());
      setEditing(null);
      await list.reload();
      return `Renamed to ${r.name}.`;
    });
  const setScope = (d: PairedDevice, scope: PairedDevice["scope"]) =>
    void action.run(`scope:${d.id}`, async () => {
      await client.pairedDeviceScope(d.id, scope);
      setEditing(null);
      await list.reload();
      return `${d.name} now has ${scope} access.`;
    });
  const remove = async (d: PairedDevice) => {
    const self = !!d.this_device;
    const ok = await confirm(
      self ? "Remove this phone?" : `Remove ${d.name}?`,
      self
        ? "Its token is revoked and its pushes stop. This phone forgets the host; pair again to come back."
        : `Its token is revoked${d.pushes > 0 ? " and its pushes stop" : ""}; it's signed out at once.`,
      "Remove",
      true,
    );
    if (!ok) return;
    void action.run(`rm:${d.id}`, async () => {
      await client.pairedDeviceRemove(d.id);
      if (self && host && !demo) {
        await removeHost(host.id);
        await session.reloadHosts();
        return "Removed. This phone no longer has access to that host.";
      }
      await list.reload();
      return `Removed ${d.name}.`;
    });
  };

  const input = [s.input, { color: t.text, backgroundColor: t.raised, borderColor: t.border }];

  return (
    <Screen onRefresh={list.reload}>
      <Label>{host ? `On ${host.label}` : "Demo host"}</Label>
      {list.error && <ErrorBox message={list.error} />}
      {list.loading && !list.data && <Spinner />}
      {list.data && devices.length === 0 && <Empty>Nothing is paired.</Empty>}
      {devices.length > 0 && (
        <Card>
          {devices.map((d, i) => {
            const mine = !!d.this_device;
            const may = manage || mine;
            const edit = editing?.id === d.id ? editing.what : null;
            return (
              <Row key={d.id} last={i === devices.length - 1}>
                <View style={{ flex: 1, gap: 6 }}>
                  {edit === "name" ? (
                    <View style={s.line}>
                      <TextInput style={[input, { flex: 1 }]} value={name} onChangeText={setName} autoCapitalize="none" autoCorrect={false} autoFocus
                        onSubmitEditing={() => rename(d)} />
                      <Button title="Save" kind="primary" style={s.small} disabled={!name.trim() || !!action.busy} onPress={() => rename(d)} />
                      <Button title="Cancel" kind="ghost" style={s.small} onPress={() => setEditing(null)} />
                    </View>
                  ) : (
                    <Text style={{ color: t.text, fontSize: 16, fontWeight: "500" }}>
                      {d.name}
                      {mine ? <Text style={{ color: t.text3, fontWeight: "400" }}> (this phone)</Text> : null}
                    </Text>
                  )}
                  <View style={s.chips}>
                    <Chip>{KIND[d.kind]}</Chip>
                    <Chip accent={d.scope === "admin"}>{d.scope}</Chip>
                    {d.pushes > 0 && <Chip>pushes</Chip>}
                  </View>
                  <Text style={{ color: t.text3, fontSize: 12 }}>
                    {d.last_seen_at ? `Seen ${timeAgo(d.last_seen_at)}${d.last_seen_addr ? ` from ${d.last_seen_addr}` : ""}` : "Never seen"}
                    {` · paired ${timeAgo(d.created_at)}`}
                  </Text>
                  {edit === "access" && (
                    <View style={s.line}>
                      {SCOPES.map((sc) => (
                        <Button key={sc} title={sc} kind={d.scope === sc ? "primary" : "ghost"} style={s.small}
                          disabled={!!action.busy} onPress={() => (sc === d.scope ? setEditing(null) : setScope(d, sc))} />
                      ))}
                    </View>
                  )}
                  {may && edit === null && (
                    <View style={s.line}>
                      <Button title="Rename" kind="ghost" style={s.small} disabled={!!action.busy}
                        onPress={() => { setName(d.name); setEditing({ id: d.id, what: "name" }); }} />
                      {manage && d.kind !== "machine" && (
                        <Button title="Access" kind="ghost" style={s.small} disabled={!!action.busy}
                          onPress={() => setEditing({ id: d.id, what: "access" })} />
                      )}
                      <Button title="Remove" kind="ghost" style={s.small} disabled={!!action.busy} onPress={() => void remove(d)} />
                    </View>
                  )}
                </View>
              </Row>
            );
          })}
        </Card>
      )}
      {action.notice && <Banner onClose={() => action.setNotice(null)}>{action.notice}</Banner>}
      {action.error && <ErrorBox message={action.error} />}
      <Text style={[s.hint, { color: t.text3 }]}>
        {manage
          ? "Everything that can talk to the host. Last seen updates at most once a minute. Removing a device revokes its token and stops its pushes."
          : "Only this phone is shown: seeing and changing other devices needs an admin token."}
      </Text>
    </Screen>
  );
}

const s = StyleSheet.create({
  small: { minHeight: 32, paddingHorizontal: space.sm },
  chips: { flexDirection: "row", gap: space.sm, flexWrap: "wrap" },
  line: { flexDirection: "row", gap: space.sm, alignItems: "center", flexWrap: "wrap" },
  input: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 8, paddingHorizontal: space.sm, paddingVertical: 6, fontSize: 15 },
  hint: { fontSize: 12, lineHeight: 17, marginTop: space.sm },
});
