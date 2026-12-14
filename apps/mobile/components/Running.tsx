// What the chat is running right now, above the composer (#247, L136 part
// 2b): one row per command (one line, cut), its elapsed time ticking, and on
// background commands Stop, which (after a confirm) asks Claude Code to stop
// just that one; the turn carries on. Which rows there are, and what Stop
// shows, is decided in ../lib/runningRules.ts.
import type { ChatEntry, ChatStatus } from "@pons/client";
import { useEffect, useMemo, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { confirm } from "../lib/confirm";
import {
  askStop, hostSkew, nextAsked, rowElapsed, runningRows, stopFailed, stopState, type Asked, type RunningRow,
} from "../lib/runningRules";
import { progressLines } from "../lib/progressRules";
import { mono, space, useTheme } from "../lib/theme";
import { ErrorBox } from "./ui";

export function Running({ status, entries, onStop, onStopAll }: {
  status: ChatStatus | null;
  entries: ChatEntry[];
  /** Stop one command by its task id (owner); none: the rows only show. */
  onStop?: (id: string) => Promise<void>;
  /** Stop every background task (closes the chat's process; asks first). */
  onStopAll?: () => Promise<void>;
}) {
  const t = useTheme();
  const rows = useMemo(() => runningRows(status, entries, 60), [status, entries]);
  const skew = useRef(0);
  useEffect(() => { skew.current = hostSkew(status?.host_now, Date.now()); }, [status]);
  const received = useRef(Date.now());
  useEffect(() => { received.current = Date.now(); }, [status]);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!rows.length && !status?.progress?.length) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [rows.length, status?.progress?.length]);
  // Stops tapped here: "Stopping…" until the task ends or the stop is given up.
  const [asked, setAsked] = useState<Asked>({});
  useEffect(() => { setAsked((a) => nextAsked(a, rows, Date.now())); }, [rows, now]);
  const [error, setError] = useState<string | null>(null);
  const progress = progressLines(status?.progress, now - received.current);
  if (!rows.length && !progress.length) return null;

  const stop = async (row: RunningRow) => {
    if (!onStop || !row.stopId) return;
    const id = row.stopId;
    if (!(await confirm("Stop this command?", `${row.text}\n\nThe chat carries on; it's told you stopped it.`, "Stop", true))) return;
    setError(null);
    setAsked((a) => askStop(a, id, Date.now()));
    try { await onStop(id); } catch (e) {
      setAsked((a) => stopFailed(a, id));
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const background = rows.filter((r) => r.where === "background").length;
  return (
    <View style={[s.box, { borderColor: t.border }]} accessibilityLabel="Running commands">
      {progress.map((line) => <Text key={line.id} style={{ color: line.stalled ? t.text : t.text3, fontSize: 12, fontWeight: line.stalled ? "600" : "400" }}>{line.text}</Text>)}
      {rows.map((row) => {
        const state = stopState(row, asked);
        const stopping = state === "stopping";
        return (
          <View key={row.key} style={s.row}>
            <View style={[s.dot, { backgroundColor: stopping ? t.text3 : t.acc }]} />
            <Text style={[s.text, { color: t.text2, fontFamily: mono }]} numberOfLines={1}>{row.text}</Text>
            <Text style={[s.time, { color: t.text3 }]}>{rowElapsed(row, now, skew.current)}</Text>
            {onStop && state !== "none" && (
              <Pressable onPress={() => void stop(row)} disabled={stopping} hitSlop={8} accessibilityRole="button"
                accessibilityLabel={`Stop ${row.text}`}>
                <Text style={{ color: stopping ? t.text3 : t.accText, fontSize: 12, fontWeight: "600" }}>
                  {stopping ? "Stopping…" : "Stop"}
                </Text>
              </Pressable>
            )}
          </View>
        );
      })}
      {onStopAll && (background > 1 || (background > 0 && !onStop)) && (
        <Pressable onPress={() => { setError(null); onStopAll().catch((e) => setError(e instanceof Error ? e.message : String(e))); }}
          hitSlop={8} accessibilityRole="button" style={s.all}>
          <Text style={{ color: t.accText, fontSize: 12, fontWeight: "600" }}>{background > 1 ? "Stop all background tasks" : "Stop the background task"}</Text>
        </Pressable>
      )}
      {error && <ErrorBox message={error} />}
    </View>
  );
}

const s = StyleSheet.create({
  box: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 8, paddingHorizontal: space.sm, paddingVertical: space.xs, marginBottom: space.sm, gap: 2 },
  row: { flexDirection: "row", alignItems: "center", gap: space.sm, minHeight: 24 },
  dot: { width: 6, height: 6, borderRadius: 3 },
  text: { flex: 1, fontSize: 12 },
  time: { fontSize: 12, fontVariant: ["tabular-nums"], minWidth: 44, textAlign: "right" },
  all: { alignSelf: "flex-end", paddingVertical: 2 },
});
