// The active host in the tab headers: its name and whether the live stream
// is up (filled dot: live; ring: reconnecting; "demo": the sample backend).
import { useRouter } from "expo-router";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { useSession } from "../lib/session";
import { space, useTheme } from "../lib/theme";

export function HostButton() {
  const t = useTheme();
  const router = useRouter();
  const { host, demo, events } = useSession();
  const live = events.state === "open";
  const label = demo ? "Demo" : host?.label ?? "";
  return (
    <Pressable onPress={() => router.push("/settings")} hitSlop={10} style={s.wrap} accessibilityLabel={`Host: ${label}`}>
      <View style={[s.dot, live ? { backgroundColor: t.acc } : { borderWidth: 1.5, borderColor: demo ? t.text3 : t.accText }]} />
      <Text numberOfLines={1} style={[s.text, { color: t.text2 }]}>
        {label}
      </Text>
    </Pressable>
  );
}

/** One line under a header when the stream is down or the token is refused. */
export function ConnectionNote() {
  const t = useTheme();
  const { events, demo, meError } = useSession();
  let text: string | null = null;
  if (demo) text = meError ?? "Demo data. Pair your Mac in Settings to see your projects.";
  else if (events.state === "unauthorized") text = "The host refused this device's token (revoked?). Pair again in Settings.";
  else if (events.state === "retrying") text = `Reconnecting to the host… (${events.error})`;
  else if (meError) text = meError;
  if (!text) return null;
  return (
    <View style={[s.note, { backgroundColor: t.raised, borderColor: t.border }]}>
      <Text style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>{text}</Text>
    </View>
  );
}

const s = StyleSheet.create({
  wrap: { flexDirection: "row", alignItems: "center", gap: 6, paddingHorizontal: space.lg, maxWidth: 160 },
  dot: { width: 8, height: 8, borderRadius: 4 },
  text: { fontSize: 14, fontWeight: "500" },
  note: { borderRadius: 10, borderWidth: StyleSheet.hairlineWidth, padding: space.md, marginBottom: space.sm },
});
