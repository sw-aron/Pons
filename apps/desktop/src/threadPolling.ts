import type { ChatEntry } from "./api";

// The daemon's thread_open is a snapshot, not a long poll. A send may be
// acknowledged while a snapshot is in flight. Keep that wakeup until the
// next read starts instead of letting a stale idle snapshot put it to sleep.
export function threadPolling() {
  let pending = false;
  let resume: (() => void) | undefined;
  const initial = [60, 100, 160, 250];
  let attempt = initial.length;
  return {
    wake() {
      attempt = 0;
      if (resume) resume();
      else pending = true;
    },
    async wait(active: boolean) {
      if (pending) {
        pending = false;
        return;
      }
      // Bound the extra reads to the start of a send. Do not speed up idle
      // checks or keep hitting a busy daemon at the initial rate.
      const delay = active ? initial[attempt++] ?? 400 : 2500;
      await new Promise<void>((resolve) => {
        const timer = setTimeout(done, delay);
        function done() {
          clearTimeout(timer);
          resume = undefined;
          resolve();
        }
        resume = done;
      });
    },
  };
}

type Phase = "acknowledged" | "first-text" | "complete";
type Measure = (phase: Phase, start: number) => void;
function measure(phase: Phase, start: number) {
  // Local User Timing entries only. No host timestamps, message IDs, tool
  // names, prompts or responses. Unsupported webviews still send normally.
  const name = `pons.thread.submit-to-${phase}`;
  try {
    if (performance.getEntriesByName(name, "measure").length >= 100) performance.clearMeasures(name);
    performance.measure(name, { start });
  } catch { /* User Timing Level 3 is optional */ }
}

/** One tracker per mounted conversation. The provider's first delta is not
 * necessarily visible. Track the React commit of the first assistant text
 * separately from the turn end. Never attribute an unrelated turn to a send. */
export function threadTimings(record: Measure = measure) {
  const pending = new Map<number, { start: number; turn?: number; inputSeq?: number; initial?: boolean; first?: boolean }>();
  return {
    acknowledged(message: number, start: number) {
      record("acknowledged", start);
      if (pending.size >= 100) pending.delete(pending.keys().next().value!);
      pending.set(message, { start });
    },
    committed(entries: ChatEntry[], previewTurn?: number) {
      if (!pending.size) return;
      for (const e of entries) {
        if (e.kind === "message_unsent") pending.delete(e.id);
        if (e.turn === undefined) continue;
        if (e.kind === "turn_start" || e.kind === "turn_input") {
          for (const id of e.messages ?? []) {
            const sample = pending.get(id);
            if (sample) {
              sample.turn = e.turn;
              sample.inputSeq = e.seq;
              sample.initial = e.kind === "turn_start";
            }
          }
        }
        if (e.kind !== "assistant" && e.kind !== "turn_end") continue;
        for (const [id, sample] of pending) {
          if (sample.turn !== e.turn || sample.inputSeq === undefined || e.seq <= sample.inputSeq) continue;
          const text = e.kind === "assistant" ? e.text : e.result;
          if (!sample.first && text?.trim()) {
            record("first-text", sample.start);
            sample.first = true;
          }
          if (e.kind === "turn_end") {
            record("complete", sample.start);
            pending.delete(id);
          }
        }
      }
      // Steering may join text already in flight. Attribute a preview only
      // to messages that started its turn, once per message.
      if (previewTurn !== undefined) for (const sample of pending.values()) {
        if (sample.initial && sample.turn === previewTurn && !sample.first) {
          record("first-text", sample.start);
          sample.first = true;
        }
      }
    },
  };
}
