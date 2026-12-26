import type { ChatThreads, ThreadWorker } from "@pons/client";
import { useState } from "react";
import { Pressable, Text, View } from "react-native";
import { usePoll } from "../lib/hooks";
import { space, useTheme } from "../lib/theme";

type Source = { repo: string; threadId?: never } | { threadId: string; repo?: never };

export function ProjectWorkers({ threads, repo, threadId }: { threads: ChatThreads } & Source) {
  const t = useTheme();
  const [selected, setSelected] = useState<ThreadWorker>();
  const [busy, setBusy] = useState(false);
  const [uncertain, setUncertain] = useState(false);
  const workers = usePoll(() => threadId === undefined ? threads.projectWorkers(repo) : threads.workers(threadId),
    [threads, repo, threadId], 10000);

  async function stop(worker: ThreadWorker) {
    if (busy || !selected || selected.thread_id !== worker.thread_id || selected.worker_id !== worker.worker_id) return;
    setSelected(undefined);
    setBusy(true);
    try {
      await threads.stopWorker(worker);
      setUncertain(false);
    } catch {
      setUncertain(true);
    } finally {
      await workers.reload();
      setBusy(false);
    }
  }

  if (!workers.error && !uncertain && !busy && !workers.data?.length) return null;
  const button = (label: string, action: () => void, name = label) => (
    <Pressable accessibilityRole="button" accessibilityLabel={name} onPress={action}
      style={{ minHeight: 44, justifyContent: "center", paddingHorizontal: space.sm }}>
      <Text style={{ color: t.accText, fontWeight: "600" }}>{label}</Text>
    </Pressable>
  );
  return (
    <View style={{ paddingVertical: space.sm }}>
      <Text style={{ color: t.text, fontWeight: "600" }}>Recent workers</Text>
      {uncertain && <Text accessibilityRole="alert" style={{ color: t.text }}>Stop unconfirmed. Check status before retrying.</Text>}
      {busy ? <Text style={{ color: t.text2 }}>Stopping worker…</Text>
        : workers.error ? <Text style={{ color: t.text2 }}>Worker status unavailable. Retrying…</Text>
        : workers.data?.map(w => {
          const reviewing = selected?.thread_id === w.thread_id && selected.worker_id === w.worker_id;
          return (
            <View key={w.worker_id} style={{ paddingTop: space.sm }}>
              <View style={{ flexDirection: "row", alignItems: "center" }}>
                <Text style={{ flex: 1, color: t.text }}>{w.lane} · {w.running ? "Running" : w.exit_code === 0 ? "Completed" : "Ended"}</Text>
                {w.running && !reviewing && button("Stop", () => setSelected(w), "Stop worker " + w.lane)}
              </View>
              {w.running && reviewing && <>
                <Text style={{ color: t.text2 }}>Stop this worker? Its lane will remain.</Text>
                <View style={{ flexDirection: "row", flexWrap: "wrap" }}>
                  {button("Cancel", () => setSelected(undefined))}
                  {button("Confirm stop", () => void stop(w))}
                </View>
              </>}
            </View>
          );
        })}
    </View>
  );
}
