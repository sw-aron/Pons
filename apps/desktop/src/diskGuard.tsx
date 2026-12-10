// The disk guard's banner (lane storage, stage 2): shown while free space
// on a volume holding lanes is below the warning line. It says how much
// finished lanes' build output would free and offers to clean it now;
// below the action line, that agent starts are paused, with "Start agents
// anyway" (the owner's override, an hour). Notifications come separately,
// through the notification watcher.

import { useEffect, useState } from "react";
import { api, type DiskGuardReport } from "./api";
import { formatBytes } from "./cleanupOutcome";
import { diskBanner, keepDismissal } from "./diskGuardRules";
import { Spinner, useAction, usePoll } from "./ui";

export function DiskGuardBanner() {
  const status = usePoll(() => api.diskGuard(), [], 60_000);
  const action = useAction();
  const [dismissed, setDismissed] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const banner = diskBanner(status.data);
  const key = banner?.key ?? null;
  const loaded = status.data != null;
  // Forget a dismissal once space recovers or the level changes (only on
  // a real report: not before the first one arrives).
  useEffect(() => {
    if (loaded) setDismissed((d) => keepDismissal(d, banner));
  }, [key, loaded]); // eslint-disable-line react-hooks/exhaustive-deps
  if (!banner || dismissed === banner.key) return null;

  const after = async (work: () => Promise<DiskGuardReport>, say?: (r: DiskGuardReport) => string) => {
    const report = await action.run("disk", work);
    if (report && say) setDone(say(report));
    await status.reload();
  };
  const clean = () =>
    void after(api.diskGuardClean, (r) => {
      const freed = (r.cleanups ?? []).reduce((n, c) => n + c.freed, 0);
      return freed > 0 ? `Deleted ${formatBytes(freed)} of build output.` : (r.cleanups?.[0]?.message ?? "Nothing was deleted.");
    });

  return (
    <div className={`toast disk-toast ${banner.tone}`} role="status">
      <span className={`dot ${banner.tone === "act" ? "pulse" : "acc"}`} />
      <div className="grow">
        <div><b>{banner.title}</b></div>
        <div className="small-text faint selectable">{action.error ?? done ?? banner.detail}</div>
      </div>
      {banner.clean && (
        <button className="btn primary small" disabled={!!action.busy} onClick={clean}>
          {action.busy && <Spinner />} Clean now
        </button>
      )}
      {banner.override === "start" && (
        <button className="btn small" disabled={!!action.busy} onClick={() => void after(() => api.diskGuardOverride(60))}>
          Start agents anyway (1 hour)
        </button>
      )}
      {banner.override === "end" && (
        <button className="btn small" disabled={!!action.busy} onClick={() => void after(() => api.diskGuardOverride(null))}>
          Pause agent starts again
        </button>
      )}
      <button className="btn ghost small" disabled={!!action.busy} onClick={() => setDismissed(banner.key)}>
        Dismiss
      </button>
    </div>
  );
}
