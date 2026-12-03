// A yes/no question. Native: the OS alert. The browser preview has no
// Alert.alert, so it falls back to the browser's confirm (preview only).
import { Alert, Platform } from "react-native";

/** Pick one of a few choices (the OS alert's buttons); null when dismissed. */
export function choose(title: string, message: string, options: { value: string; label: string }[]): Promise<string | null> {
  if (Platform.OS === "web") {
    const typed = globalThis.prompt?.(`${title}\n\n${message}\n\n${options.map((o) => `${o.value}: ${o.label}`).join("\n")}`);
    return Promise.resolve(options.find((o) => o.value === typed?.trim())?.value ?? null);
  }
  return new Promise((resolve) =>
    Alert.alert(title, message, [
      ...options.map((o) => ({ text: o.label, onPress: () => resolve(o.value) })),
      { text: "Cancel", style: "cancel" as const, onPress: () => resolve(null) },
    ], { cancelable: true, onDismiss: () => resolve(null) }),
  );
}

export function confirm(title: string, message: string, ok: string, destructive = false): Promise<boolean> {
  if (Platform.OS === "web") {
    return Promise.resolve(globalThis.confirm?.(`${title}\n\n${message}`) ?? false);
  }
  return new Promise((resolve) =>
    Alert.alert(title, message, [
      { text: "Cancel", style: "cancel", onPress: () => resolve(false) },
      { text: ok, style: destructive ? "destructive" : "default", onPress: () => resolve(true) },
    ], { cancelable: true, onDismiss: () => resolve(false) }),
  );
}
