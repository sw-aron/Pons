/** Progress uses the host's observed time; do not compare host timestamps
 * with a phone or desktop clock. Elapsed advances only since receipt. */
export interface Progress {
  id: string;
  kind: "chat_turn" | "lane_agent" | "agent_queue" | "project_reply";
  what: string;
  started_at: number;
  elapsed: number;
  last_activity_at: number;
  last_activity: string;
  state: "active" | "quiet" | "stalled";
  observed_at: number;
  show_after_secs: number;
  stalled_after_secs: number;
}

function duration(seconds: number): string {
  const n = Math.max(0, Math.floor(seconds));
  return n < 60 ? `${n} s` : n < 3600 ? `${Math.floor(n / 60)} min` : `${Math.floor(n / 3600)} h ${Math.floor(n % 3600 / 60)} min`;
}

export function progressLines(items: readonly Progress[] | undefined, sinceReceiptMs = 0): { id: string; text: string; stalled: boolean }[] {
  const tick = Math.max(0, sinceReceiptMs) / 1000;
  return (items ?? []).filter((p) => p.elapsed + tick >= p.show_after_secs).map((p) => {
    const idle = Math.max(0, (p.observed_at - p.last_activity_at) / 1000 + tick);
    const stalled = idle >= p.stalled_after_secs;
    return {
      id: p.id, stalled,
      text: `${p.what} · ${duration(p.elapsed + tick)} · ${stalled ? `looks stalled: no activity for ${duration(idle)}` : `last: ${p.last_activity} ${duration(idle)} ago`}`,
    };
  });
}
