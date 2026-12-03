import { Tabs } from "expo-router";
import { type ColorValue, StyleSheet, View } from "react-native";
import { HostButton } from "../../components/HostBar";
import { useSession } from "../../lib/session";
import { useTheme } from "../../lib/theme";

type Kind = "projects" | "inbox" | "agents" | "settings";

/** Plain-shape tab icons (no icon font): lines, tray, ring, dial. */
function Icon({ kind, color }: { kind: Kind; color: ColorValue }) {
  if (kind === "projects") {
    return (
      <View style={{ gap: 3, width: 20 }}>
        {[20, 14, 17].map((w, i) => (
          <View key={i} style={{ height: 3, width: w, borderRadius: 1.5, backgroundColor: color }} />
        ))}
      </View>
    );
  }
  if (kind === "inbox") {
    return (
      <View style={[s.tray, { borderColor: color }]}>
        <View style={[s.trayLip, { backgroundColor: color }]} />
      </View>
    );
  }
  if (kind === "agents") {
    return (
      <View style={[s.ring, { borderColor: color }]}>
        <View style={[s.core, { backgroundColor: color }]} />
      </View>
    );
  }
  return (
    <View style={{ gap: 4, width: 20 }}>
      {[0, 1].map((i) => (
        <View key={i} style={{ height: 2, backgroundColor: color, borderRadius: 1, justifyContent: "center" }}>
          <View style={[s.knob, { borderColor: color, left: i ? 11 : 3 }]} />
        </View>
      ))}
    </View>
  );
}

export default function TabsLayout() {
  const t = useTheme();
  const { feed } = useSession();
  const unread = feed.filter((f) => !f.read).length;
  return (
    <Tabs
      screenOptions={{
        headerStyle: { backgroundColor: t.bg },
        headerTitleStyle: { color: t.text },
        headerShadowVisible: false,
        sceneStyle: { backgroundColor: t.bg },
        tabBarActiveTintColor: t.acc,
        tabBarInactiveTintColor: t.text3,
        tabBarStyle: { backgroundColor: t.bg, borderTopColor: t.border },
        headerLeft: () => <HostButton />,
      }}
    >
      <Tabs.Screen name="index" options={{ title: "Projects", tabBarIcon: ({ color }) => <Icon kind="projects" color={color} /> }} />
      <Tabs.Screen
        name="inbox"
        options={{
          title: "Inbox",
          tabBarIcon: ({ color }) => <Icon kind="inbox" color={color} />,
          tabBarBadge: unread > 0 ? unread : undefined,
          tabBarBadgeStyle: { backgroundColor: t.acc, color: t.onAcc },
        }}
      />
      <Tabs.Screen name="agents" options={{ title: "Agents", tabBarIcon: ({ color }) => <Icon kind="agents" color={color} /> }} />
      <Tabs.Screen name="settings" options={{ title: "Settings", tabBarIcon: ({ color }) => <Icon kind="settings" color={color} /> }} />
    </Tabs>
  );
}

const s = StyleSheet.create({
  ring: { width: 20, height: 20, borderRadius: 10, borderWidth: 2, alignItems: "center", justifyContent: "center" },
  core: { width: 8, height: 8, borderRadius: 4 },
  tray: { width: 20, height: 16, borderWidth: 2, borderRadius: 4, justifyContent: "center", alignItems: "center" },
  trayLip: { width: 10, height: 2, borderRadius: 1 },
  knob: { position: "absolute", width: 7, height: 7, borderRadius: 4, borderWidth: 2, backgroundColor: "transparent", top: -2.5 },
});
