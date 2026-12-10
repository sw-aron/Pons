// Push notifications on the phone: permission, the Expo push token,
// registration with a host, Android channels, and what a tap opens.
import { enablePush, pushTarget, type PonsClient, type PushPermission, type PushPlatform, type PushSetup } from "@pons/client";
import Constants from "expo-constants";
import * as Device from "expo-device";
import * as Notifications from "expo-notifications";
import type { useRouter } from "expo-router";
import { Platform } from "react-native";

/** The EAS project id, from app.json (`eas init` writes it). */
export function easProjectId(): string | null {
  const extra = Constants.expoConfig?.extra as { eas?: { projectId?: string } } | undefined;
  return extra?.eas?.projectId ?? Constants.easConfig?.projectId ?? null;
}

/**
 * False in a free Apple ID build (`PONS_FREE_SIGNING=1`, see app.config.js):
 * it has no push entitlement, so asking iOS for a token would only fail.
 */
export function pushAvailable(): boolean {
  const extra = Constants.expoConfig?.extra as { pushUnavailable?: boolean } | undefined;
  return !extra?.pushUnavailable;
}

const CHANNELS: [string, string, Notifications.AndroidImportance][] = [
  ["chat_approval", "Approvals the chat or agents ask for", Notifications.AndroidImportance.HIGH],
  ["approval_needed", "Lanes waiting for your approval", Notifications.AndroidImportance.HIGH],
  ["trunk_red", "Trunk is red after a merge", Notifications.AndroidImportance.HIGH],
  ["agent_finished", "Agents finished", Notifications.AndroidImportance.DEFAULT],
  ["chat_reply", "Chat replies", Notifications.AndroidImportance.DEFAULT],
  ["checks_failed", "Checks failed", Notifications.AndroidImportance.DEFAULT],
  ["lane_ready", "Lanes ready to land", Notifications.AndroidImportance.DEFAULT],
  ["landed", "Landed", Notifications.AndroidImportance.LOW],
  ["queue_failed", "Landing queue failures", Notifications.AndroidImportance.DEFAULT],
  ["task_status", "Task status changes", Notifications.AndroidImportance.DEFAULT],
  ["lanes_overlap", "Lanes changing the same lines", Notifications.AndroidImportance.DEFAULT],
  ["disk_space", "Disk space is low", Notifications.AndroidImportance.DEFAULT],
];

let configured = false;

/** Call once at startup: foreground behaviour and Android channels. */
export function configurePush() {
  if (configured || Platform.OS === "web") return;
  configured = true;
  // In the foreground the app's live feed already shows it; just a quiet banner.
  Notifications.setNotificationHandler({
    handleNotification: async () => ({ shouldShowBanner: true, shouldShowList: true, shouldPlaySound: false, shouldSetBadge: false }),
  });
  if (Platform.OS === "android") {
    for (const [id, name, importance] of CHANNELS) {
      void Notifications.setNotificationChannelAsync(id, { name, importance });
    }
  }
}

const platform: PushPlatform = {
  isDevice: Device.isDevice,
  os: Platform.OS,
  get supported() {
    return pushAvailable();
  },
  getPermission: async () => (await Notifications.getPermissionsAsync()).status as PushPermission,
  requestPermission: async () => (await Notifications.requestPermissionsAsync()).status as PushPermission,
  getExpoToken: async (projectId) => (await Notifications.getExpoPushTokenAsync({ projectId })).data,
};

/** Turn pushes on for the active host. */
export async function turnOnPush(client: PonsClient): Promise<PushSetup> {
  if (Platform.OS === "web") {
    return { ok: false, reason: "simulator", message: "Push notifications need the phone app, not the browser preview." };
  }
  return enablePush(client, platform, easProjectId());
}

/** Turn pushes off for the active host (best effort, never throws). */
export async function turnOffPush(client: PonsClient): Promise<void> {
  if (Platform.OS === "web" || !pushAvailable()) return;
  const projectId = easProjectId();
  if (!projectId) return;
  try {
    const { status } = await Notifications.getPermissionsAsync();
    if (status !== "granted") return;
    const token = (await Notifications.getExpoPushTokenAsync({ projectId })).data;
    await client.pushUnregister(token);
  } catch {
    // No token or the host is unreachable: nothing to unregister from here.
  }
}

/** Open what a tapped push is about. Returns the unsubscribe. */
export function routePushTaps(router: ReturnType<typeof useRouter>): () => void {
  if (Platform.OS === "web") return () => {};
  const open = (data: unknown) => {
    const target = pushTarget(data);
    if (!target) return;
    switch (target.screen) {
      case "chat":
        router.push({ pathname: "/chat", params: { repo: target.repo } });
        break;
      case "lane":
        router.push({ pathname: "/lane", params: { repo: target.repo, lane: target.lane } });
        break;
      case "project":
        router.push({ pathname: "/project", params: { repo: target.repo } });
        break;
      case "inbox":
        router.push("/inbox");
        break;
    }
  };
  const last = Notifications.getLastNotificationResponse();
  if (last) open(last.notification.request.content.data);
  const sub = Notifications.addNotificationResponseReceivedListener((r) => open(r.notification.request.content.data));
  return () => sub.remove();
}
