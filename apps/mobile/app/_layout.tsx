import { Stack } from "expo-router";
import { StatusBar } from "expo-status-bar";
import { useTheme } from "../lib/theme";

export default function RootLayout() {
  const t = useTheme();
  return (
    <>
      <StatusBar style="auto" />
      <Stack
        screenOptions={{
          headerStyle: { backgroundColor: t.bg },
          headerTintColor: t.acc,
          headerTitleStyle: { color: t.text },
          headerShadowVisible: false,
          contentStyle: { backgroundColor: t.bg },
          headerBackButtonDisplayMode: "minimal",
        }}
      >
        <Stack.Screen name="(tabs)" options={{ headerShown: false }} />
        <Stack.Screen name="project" options={{ title: "" }} />
        <Stack.Screen name="lane" options={{ title: "Review" }} />
        <Stack.Screen name="agent" options={{ title: "Agent" }} />
        <Stack.Screen
          name="start-agent"
          options={{
            presentation: "formSheet",
            headerShown: false,
            sheetGrabberVisible: true,
            sheetAllowedDetents: [0.7, 1],
            contentStyle: { backgroundColor: t.bg },
          }}
        />
      </Stack>
    </>
  );
}
