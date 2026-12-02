import { Tabs, useRouter } from "expo-router";
import { Pressable, type ColorValue, StyleSheet, Text, View } from "react-native";
import { useTheme } from "../../lib/theme";

function Icon({ kind, color }: { kind: "projects" | "agents"; color: ColorValue }) {
  if (kind === "projects") {
    return (
      <View style={{ gap: 3, width: 20 }}>
        {[20, 14, 17].map((w, i) => (
          <View key={i} style={{ height: 3, width: w, borderRadius: 1.5, backgroundColor: color }} />
        ))}
      </View>
    );
  }
  return (
    <View style={[s.ring, { borderColor: color }]}>
      <View style={[s.core, { backgroundColor: color }]} />
    </View>
  );
}

export default function TabsLayout() {
  const t = useTheme();
  const router = useRouter();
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
      }}
    >
      <Tabs.Screen
        name="index"
        options={{ title: "Projects", tabBarIcon: ({ color }) => <Icon kind="projects" color={color} /> }}
      />
      <Tabs.Screen
        name="agents"
        options={{
          title: "Agents",
          tabBarIcon: ({ color }) => <Icon kind="agents" color={color} />,
          headerRight: () => (
            <Pressable onPress={() => router.push("/start-agent")} hitSlop={10} style={s.headerBtn} accessibilityLabel="Start agent">
              <Text style={{ color: t.acc, fontSize: 17, fontWeight: "600" }}>Start</Text>
            </Pressable>
          ),
        }}
      />
    </Tabs>
  );
}

const s = StyleSheet.create({
  ring: { width: 20, height: 20, borderRadius: 10, borderWidth: 2, alignItems: "center", justifyContent: "center" },
  core: { width: 8, height: 8, borderRadius: 4 },
  headerBtn: { paddingHorizontal: 16 },
});
