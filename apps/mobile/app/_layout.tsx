import { Stack, useRouter } from "expo-router";
import { StatusBar } from "expo-status-bar";
import { useEffect } from "react";
import { configurePush, routePushTaps } from "../lib/push";
import { SessionProvider } from "../lib/session";
import { useTheme } from "../lib/theme";

function PushRouting() {
  const router = useRouter();
  useEffect(() => {
    configurePush();
    return routePushTaps(router);
  }, [router]);
  return null;
}

export default function RootLayout() {
  const t = useTheme();
  const sheet = {
    presentation: "formSheet" as const,
    headerShown: false,
    sheetGrabberVisible: true,
    sheetAllowedDetents: [0.75, 1],
    contentStyle: { backgroundColor: t.bg },
  };
  return (
    <SessionProvider>
      <PushRouting />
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
        <Stack.Screen name="chat" options={{ title: "Chat" }} />
        <Stack.Screen name="sessions" options={{ title: "Sessions" }} />
        <Stack.Screen name="session" options={{ title: "Session" }} />
        <Stack.Screen name="lane" options={{ title: "Review" }} />
        <Stack.Screen name="agent" options={{ title: "Agent" }} />
        <Stack.Screen name="issues" options={{ title: "Issues" }} />
        <Stack.Screen name="issue" options={{ title: "Issue" }} />
        <Stack.Screen name="history" options={{ title: "History & cost" }} />
        <Stack.Screen name="machines" options={{ title: "Machines" }} />
        <Stack.Screen name="pair" options={{ title: "Add a host" }} />
        <Stack.Screen name="devices" options={{ title: "Paired devices" }} />
        <Stack.Screen name="start-agent" options={sheet} />
        <Stack.Screen name="issue-new" options={sheet} />
      </Stack>
    </SessionProvider>
  );
}
