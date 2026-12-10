// Build output cleanup: finished lanes (landed, nothing unlanded, no agent
// running or queued) lose target/, node_modules and the like, on their own
// after landing or by hand. This is the per-project settings row (opened from
// the project menu, like the deploy command editor) and the lane menu's
// "Clean build output…" (a dry run, a confirmation, then the deletion).
// MCP tools pons_lane_clean / pons_lane_cleanup; CLI `pons lane clean`,
// `pons lane-cleanup`.

import { useEffect, useState } from "react";
import { api, errorText, type LaneCleanReport, type LaneCleanupSettings } from "../api";
import { confirmDialog } from "../ui";
import { afterClean, formatBytes, keptText } from "../cleanupOutcome";

const CLEANUP_EVENT = "pons:cleanup-edit";

/** Open the build output cleanup settings for `repo` (from the project menu). */
export function openCleanupEditor(repo: string) {
  window.dispatchEvent(new CustomEvent(CLEANUP_EVENT, { detail: repo }));
}

/** What a dry run found, as one sentence for a confirmation. */
function summary(report: LaneCleanReport): string {
  const items = report.lanes.flatMap((l) => l.items.map((i) => `${report.lanes.length > 1 ? `${l.lane}/` : ""}${i.path} (${formatBytes(i.bytes)})`));
  const shown = items.slice(0, 6).join(", ");
  return items.length > 6 ? `${shown} and ${items.length - 6} more` : shown;
}

/** Why nothing would go, from a dry run. */
function nothingReason(report: LaneCleanReport): string {
  const skipped = report.lanes.filter((l) => l.status === "skipped");
  if (skipped.length === 1 && report.lanes.length === 1) return `Lane ${skipped[0].lane} is left alone: ${skipped[0].reason ?? "it's busy"}.`;
  if (skipped.length > 0) return `Nothing to delete. Left alone: ${skipped.map((l) => `${l.lane} (${l.reason ?? "busy"})`).join(", ")}.`;
  return report.lanes.length ? "No build output to delete." : "No finished lanes.";
}

/** Show what would go, ask, then delete: one lane, or (lane null) every
 * finished lane. Returns a message for the person, `quiet` when everything
 * went (or null if they said no); throws on errors. */
export async function cleanBuildOutput(repo: string, lane: string | null): Promise<{ message: string; quiet: boolean } | null> {
  const dry = await api.laneClean(repo, lane, true);
  if (dry.bytes === 0 && !dry.lanes.some((l) => l.items.length)) return { message: nothingReason(dry), quiet: false };
  const where = lane ? `lane "${lane}"` : "finished lanes";
  const ok = await confirmDialog(
    `Delete ${formatBytes(dry.bytes)} of build output from ${where}? ${summary(dry)}. ` +
      "Only what builds made goes: anything else in those folders, source, tracked files and the lane's .pons-private folder stay; a build brings the rest back.",
    "Delete",
  );
  if (!ok) return null;
  return afterClean(await api.laneClean(repo, lane, false));
}

/** The lane menu's "Clean build output…": like [`cleanBuildOutput`], and
 * says what happened unless everything went: why there's nothing to
 * delete, what was kept and where, or that the lane got busy. Throws on
 * errors. */
export async function cleanLaneFromMenu(repo: string, lane: string): Promise<void> {
  const done = await cleanBuildOutput(repo, lane);
  if (done && !done.quiet) await confirmDialog(done.message, "OK");
}

/** The build output cleanup settings row (opened from the project menu). */
export function CleanupEditor({ repo }: { repo: string }) {
  const [open, setOpen] = useState(false);
  const [saved, setSaved] = useState<LaneCleanupSettings | null>(null);
  const [paths, setPaths] = useState("");
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const show = (s: LaneCleanupSettings) => {
    setSaved(s);
    setPaths(s.paths.join(", "));
  };
  useEffect(() => {
    const onOpen = (ev: Event) => {
      if ((ev as CustomEvent<string>).detail !== repo) return;
      setOpen(true);
      setError(null);
      setNote(null);
      void api.laneCleanup(repo).then(show).catch((err) => setError(errorText(err)));
    };
    window.addEventListener(CLEANUP_EVENT, onOpen);
    return () => window.removeEventListener(CLEANUP_EVENT, onOpen);
  }, [repo]);
  if (!open) return null;
  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNote(null);
    try { await work(); } catch (err) { setError(errorText(err)); }
    setBusy(false);
  };
  const list = paths.split(",").map((p) => p.trim()).filter(Boolean);
  const changed = saved !== null && list.join(",") !== saved.paths.join(",");
  return (
    <div className="exit-bar deploy-editor">
      <span className="small-text">Build output</span>
      <label className="small-text" title="Delete a lane's build output once it has landed and no agent is running or queued">
        <input type="checkbox" checked={saved?.auto ?? true} disabled={busy || !saved}
          onChange={(ev) => void run(async () => show(await api.laneCleanupSet(repo, { auto: ev.target.checked })))} />
        {" "}after landing
      </label>
      <input className="input grow mono" value={paths} placeholder="folder/entry rules, comma separated, e.g. target/debug (empty: delete nothing)"
        title={`Each rule is folder/entry: the folder name matches at any depth and only that entry inside it goes, never the folder (other files in target/ stay). *, ? within a name; a final [file] means folders holding that file. Only git-ignored entries without tracked files are deleted.${saved ? `\nPrivate folders of removed lanes are archived in ${saved.archive}` : ""}`}
        autoFocus onChange={(ev) => setPaths(ev.target.value)}
        onKeyDown={(ev) => {
          if (ev.key === "Enter" && changed) void run(async () => show(await api.laneCleanupSet(repo, { paths: list })));
          if (ev.key === "Escape") setOpen(false);
        }} />
      <button className="btn small" disabled={busy || !changed} onClick={() => void run(async () => show(await api.laneCleanupSet(repo, { paths: list })))}>Save</button>
      {saved && !saved.default && (
        <button className="btn ghost small" disabled={busy} onClick={() => void run(async () => show(await api.laneCleanupSet(repo, { reset: true })))}>Default list</button>
      )}
      <button className="btn ghost small" disabled={busy} title="Show what finished lanes would lose, then ask"
        onClick={() => void run(async () => { const done = await cleanBuildOutput(repo, null); if (done) { setNote(done.message); show(await api.laneCleanup(repo)); } })}>Clean finished lanes…</button>
      <button className="btn ghost small" onClick={() => setOpen(false)}>Close</button>
      {note && <span className="small-text">{note}</span>}
      {!note && keptText(saved?.kept) && <span className="small-text">{keptText(saved?.kept)}</span>}
      {error && <span className="exit-error small-text">{error}</span>}
    </div>
  );
}
