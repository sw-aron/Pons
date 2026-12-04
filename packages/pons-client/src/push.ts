// Turning on phone pushes: ask the OS, get an Expo push token, register it
// with the host (`push_register`, tied to this device's token). The
// platform parts (expo-notifications) are passed in, so this is testable.

import type { PonsClient } from "./client";
import type { PushDevice } from "./types";

export type PushPermission = "granted" | "denied" | "undetermined";

export interface PushPlatform {
  /** Real device? (Simulators can't get push tokens.) */
  isDevice: boolean;
  os: string;
  /**
   * False when this build can't receive pushes at all (a free Apple ID
   * build has no push entitlement). Defaults to true.
   */
  supported?: boolean;
  getPermission(): Promise<PushPermission>;
  requestPermission(): Promise<PushPermission>;
  /** The Expo push token. Needs the EAS project id (owner setup). */
  getExpoToken(projectId: string): Promise<string>;
}

export type PushSetup =
  | { ok: true; device: PushDevice; expoToken: string }
  | { ok: false; reason: "unsupported" | "simulator" | "denied" | "no_project" | "token_failed" | "register_failed"; message: string };

/**
 * Ask for permission (only if not decided yet), get the Expo push token and
 * register it with the host. Never throws; says why it didn't work.
 */
export async function enablePush(
  client: Pick<PonsClient, "pushRegister">,
  platform: PushPlatform,
  projectId: string | null | undefined,
): Promise<PushSetup> {
  if (platform.supported === false) {
    return {
      ok: false,
      reason: "unsupported",
      message: "This build has no push notifications (installed with a free Apple ID). Everything else works.",
    };
  }
  if (!platform.isDevice) {
    return { ok: false, reason: "simulator", message: "Push notifications need a real phone, not a simulator." };
  }
  if (!projectId) {
    return {
      ok: false,
      reason: "no_project",
      message: "This build has no EAS project id, so it can't get a push token. See the paid account install steps in apps/mobile/README.md (eas init).",
    };
  }
  let permission = await platform.getPermission();
  if (permission === "undetermined") permission = await platform.requestPermission();
  if (permission !== "granted") {
    return { ok: false, reason: "denied", message: "Notifications are off for Pons. Turn them on in the phone's Settings." };
  }
  let expoToken: string;
  try {
    expoToken = await platform.getExpoToken(projectId);
  } catch (e) {
    return { ok: false, reason: "token_failed", message: `Couldn't get a push token: ${e instanceof Error ? e.message : String(e)}` };
  }
  try {
    const device = await client.pushRegister(expoToken, platform.os === "ios" || platform.os === "android" ? platform.os : null);
    return { ok: true, device, expoToken };
  } catch (e) {
    return { ok: false, reason: "register_failed", message: `The host refused: ${e instanceof Error ? e.message : String(e)}` };
  }
}

/** What a tapped push opens: the data ponsd puts in every push. */
export type PushTarget =
  | { screen: "chat"; repo: string }
  | { screen: "lane"; repo: string; lane: string }
  | { screen: "inbox" }
  | { screen: "project"; repo: string }
  | null;

export function pushTarget(data: unknown): PushTarget {
  if (!data || typeof data !== "object") return null;
  const d = data as Record<string, unknown>;
  const repo = typeof d.repo === "string" && d.repo ? d.repo : null;
  const lane = typeof d.lane === "string" && d.lane ? d.lane : null;
  switch (d.kind) {
    case "chat_reply":
      return repo ? { screen: "chat", repo } : null;
    // Red trunk (#166): the repo's chat has the event and the revert offer.
    case "trunk_red":
      return repo ? { screen: "chat", repo } : { screen: "inbox" };
    case "chat_approval":
    case "approval_needed":
      return { screen: "inbox" };
    case "summary":
      return { screen: "inbox" };
    default:
      if (repo && lane) return { screen: "lane", repo, lane };
      if (repo) return { screen: "project", repo };
      return null;
  }
}
