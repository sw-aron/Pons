// Queued exit (#129) on the phone: Queue exit while agents run, the exit's
// state while it waits, finishes or pauses, and how it ended until it's
// dismissed. Same rules as the desktop: queueing and cancelling need a
// write token with maintainer (the host checks), and the host records the
// device as who queued it.
import { errorText, type ExitState } from "@pons/client";
import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { confirm } from "../lib/confirm";
import { useClient } from "../lib/session";
import { space, useTheme } from "../lib/theme";
import { Button, Card, Dot } from "./ui";

function title(e: ExitState): string {
  switch (e.phase) {
    case "queued":
    case "waiting":
      return e.waiting_for?.length ? `Exit queued · waiting for ${e.waiting_for.join(", ")}` : "Exit queued";
    case "finishing":
      return e.waiting_for?.length ? `Finishing · waiting for ${e.waiting_for.join(", ")}` : "Finishing";
    case "pausing":
      return e.waiting_for?.length ? `Pausing · waiting for ${e.waiting_for.join(", ")}` : "Pausing";
    case "done":
      return e.outcome === "pause" ? "Paused" : "Finished";
    case "failed":
      return "Exit failed";
    case "cancelled":
      return "Exit cancelled";
  }
}

export const active = (e: ExitState | null | undefined) =>
  !!e && (e.phase === "queued" || e.phase === "waiting" || e.phase === "finishing" || e.phase === "pausing");

/** Ask, then queue. */
export async function ask(running: number): Promise<boolean> {
  return confirm(
    "Queue exit?",
    running
      ? `When the ${running} running agent${running === 1 ? "" : "s"} and the main chat are done, Pons finishes (lands finished lanes, updates docs and issues, pushes, deploys if set) or pauses if something can't finish (handoff notes, lanes saved to branches).`
      : "Nothing is running, so Pons wraps up now: it finishes (lands, docs, issues, push, deploy if set) or pauses if something can't finish.",
    "Queue exit",
  );
}

/**
 * The exit row. `compact` is the one-line strip for the chat screen, whose
 * header button queues and cancels (only Dismiss stays in the strip);
 * otherwise a card for the project screen. Shows nothing when there's no
 * exit and nothing runs.
 */
export function ExitRow({
  repo,
  exit,
  running,
  canAct,
  onChanged,
  compact,
}: {
  repo: string;
  exit: ExitState | null | undefined;
  running: number;
  canAct: boolean;
  onChanged: () => void;
  compact?: boolean;
}) {
  const t = useTheme();
  const client = useClient();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try { await f(); } catch (err) { setError(errorText(err)); }
    setBusy(false);
    onChanged();
  };
  const e = exit && exit.phase !== "cancelled" ? exit : null;
  if (!e && running === 0 && !error) return null;
  if (!e && !canAct) return null;

  let text: string;
  let action: { label: string; primary: boolean; onPress: () => void } | null = null;
  if (!e) {
    text = `${running} agent${running === 1 ? "" : "s"} running`;
    action = {
      label: "Queue exit",
      primary: true,
      onPress: () => void (async () => { if (await ask(running)) await run(() => client.exitQueue(repo)); })(),
    };
  } else {
    text = title(e);
    if (canAct && (e.phase === "queued" || e.phase === "waiting")) {
      action = { label: "Cancel exit", primary: false, onPress: () => void run(() => client.exitCancel(repo)) };
    } else if (canAct && !active(e)) {
      action = { label: "Dismiss", primary: false, onPress: () => void run(() => client.exitCancel(repo)) };
    }
  }
  const detail = e && !active(e) ? e.summary?.replace(/^(Finished|Paused)( with problems)?\.\s*/, "") : e?.reasons?.[0];

  if (compact) {
    return (
      <View style={[s.strip, { borderBottomColor: t.border }]}>
        <Dot live={!e || active(e)} />
        <Text numberOfLines={1} style={{ flex: 1, color: t.text2, fontSize: 12 }}>
          {text}
          {error ? ` · ${error}` : ""}
        </Text>
        {action?.label === "Dismiss" && (
          <Pressable onPress={action.onPress} disabled={busy} hitSlop={8}>
            <Text style={{ color: t.accText, fontSize: 12, fontWeight: "600", opacity: busy ? 0.5 : 1 }}>{action.label}</Text>
          </Pressable>
        )}
      </View>
    );
  }
  return (
    <Card>
      <View style={s.card}>
        <View style={s.line}>
          <Dot live={!e || active(e)} />
          <Text style={{ flex: 1, color: t.text, fontSize: 15, fontWeight: "500" }}>{text}</Text>
        </View>
        {!!detail && <Text style={{ color: t.text2, fontSize: 13, lineHeight: 18 }}>{detail}</Text>}
        {!!error && <Text style={{ color: t.text, fontSize: 13, fontWeight: "600" }}>{error}</Text>}
        {action && (
          <Button title={action.label} kind={action.primary ? "primary" : "ghost"} busy={busy} onPress={action.onPress}
            style={{ alignSelf: "flex-start" }} />
        )}
      </View>
    </Card>
  );
}

const s = StyleSheet.create({
  strip: { flexDirection: "row", alignItems: "center", gap: space.sm, paddingBottom: space.sm, marginBottom: space.sm, borderBottomWidth: StyleSheet.hairlineWidth },
  card: { padding: space.lg, gap: space.sm },
  line: { flexDirection: "row", alignItems: "center", gap: space.sm },
});
