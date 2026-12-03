// The host's machines (#134): online or not, what they are, and their check
// runs. Read only here: adding, removing and routing are owner actions on the
// host (Shared assets › Machines, or `pons device`).
import { timeAgo, type DeviceView } from "@pons/client";
import { StyleSheet, Text, View } from "react-native";
import { Screen } from "../components/Screen";
import { Card, Chip, Dot, Empty, ErrorBox, Label, Row, Spinner } from "../components/ui";
import { usePoll } from "../lib/hooks";
import { useClient } from "../lib/session";
import { space, useTheme } from "../lib/theme";

const GB = 1024 ** 3;

function about(d: DeviceView): string {
  const parts = [d.info.os, d.info.arch];
  if (d.info.cpus) parts.push(`${d.info.cpus} cores`);
  if (d.info.memory_bytes) parts.push(`${Math.round(d.info.memory_bytes / GB)} GB`);
  parts.push(d.connection === "ssh" ? "SSH" : "Tailscale");
  return parts.filter(Boolean).join(" · ");
}

export default function Machines() {
  const t = useTheme();
  const client = useClient();
  const { data, error, loading, reload } = usePoll(
    () => client.devices(),
    [],
    10000,
    (e) => e.type === "device" || e.type === "check",
  );
  const list = data?.devices ?? [];

  return (
    <Screen onRefresh={reload}>
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      {data && list.length === 0 && (
        <Empty>No machines yet. Add them on the host under Shared assets › Machines.</Empty>
      )}
      {list.length > 0 && (
        <>
          <Label>Machines</Label>
          <Card>
            {list.map((d, i) => {
              const run = d.last_run;
              return (
                <Row key={d.name} last={i === list.length - 1}>
                  <View style={{ flex: 1, gap: 4 }}>
                    <View style={s.head}>
                      <Dot live={d.online} />
                      <Text style={{ color: t.text, fontSize: 16, fontWeight: "600" }}>{d.name}</Text>
                      <Text style={{ color: t.text3, fontSize: 13 }}>
                        {d.online ? "online" : d.last_seen ? `offline, seen ${timeAgo(d.last_seen)}` : "offline"}
                      </Text>
                    </View>
                    <Text style={{ color: t.text2, fontSize: 13 }}>{about(d)}</Text>
                    <View style={s.chips}>
                      {d.labels.slice(0, 8).map((l) => (
                        <Chip key={l} accent={d.owner_labels.includes(l)}>{l}</Chip>
                      ))}
                    </View>
                    {run && (
                      <Text style={{ color: run.state === "running" ? t.accText : t.text2, fontSize: 13 }}>
                        {run.state === "running" ? "Running checks" : `Last run ${run.state}`} · {run.repo.split("/").pop()} › {run.lane}
                        {" · "}{timeAgo(run.finished_at ?? run.started_at)}
                      </Text>
                    )}
                  </View>
                </Row>
              );
            })}
          </Card>
        </>
      )}
      {data && data.runs.length > 0 && (
        <>
          <Label>Recent runs</Label>
          <Card>
            {data.runs.slice(0, 10).map((r, i, all) => (
              <Row key={r.id} last={i === all.length - 1}>
                <View style={{ flex: 1, gap: 2 }}>
                  <Text style={{ color: t.text, fontSize: 15 }}>
                    {r.repo.split("/").pop()} › {r.lane}
                  </Text>
                  <Text style={{ color: t.text3, fontSize: 12 }}>
                    {r.device} · {r.summary} · {timeAgo(r.finished_at ?? r.started_at)}
                  </Text>
                </View>
                <Text style={{ color: r.state === "running" || r.state === "pass" ? t.accText : t.text2, fontSize: 13, fontWeight: "600" }}>
                  {r.state}
                </Text>
              </Row>
            ))}
          </Card>
        </>
      )}
    </Screen>
  );
}

const s = StyleSheet.create({
  head: { flexDirection: "row", alignItems: "center", gap: space.sm },
  chips: { flexDirection: "row", flexWrap: "wrap", gap: 4 },
});
