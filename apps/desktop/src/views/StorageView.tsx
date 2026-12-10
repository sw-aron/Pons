// Storage (lane storage, stage 3): free space per volume with the disk
// guard's lines, then per project each lane's size split into source,
// build output and private notes, with its status, last activity and what
// cleanup would free; and the trash and the private-notes archive.
//
// Sizes come from ponsd's last measurement (`pons storage`, MCP tool
// pons_storage), which it redoes in the background, so the page never
// waits for a walk. Every action is an existing one: cleaning is stage 1's
// flow (a dry run, a confirmation listing what goes, then `lane_clean`),
// removing is `lane_remove_finished` (refused unless the lane is
// still finished when ponsd removes it, checked under the lane's lock)
// after stage 1's dry run has checked it for the confirmation, and only
// landed lanes nothing is using are offered either.

import { useEffect, useState } from "react";
import { api, errorText, type LaneStorage, type RepoEntry, type StorageReport } from "../api";
import { isRemote } from "../machineRoute";
import { afterClean } from "../cleanupOutcome";
import {
  agoText, cleanAllConfirm, laneActions, laneState, measuringText, removeConfirm, removeRefusal, sizeDetail, sizeText,
  volumeRows,
} from "../storageRules";
import { confirmDialog, Empty, ErrorBox, Spinner, usePoll } from "../ui";
import { cleanBuildOutput } from "./BuildCleanup";
import { TopBar } from "./LaneView";

export function StorageView() {
  const repos = usePoll(() => api.repos(), [], 30_000);
  const guard = usePoll(() => api.diskGuard(), [], 60_000);
  // Bumped to make every project measure again (Refresh, after cleaning all).
  const [refresh, setRefresh] = useState(0);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const local = (repos.data ?? []).filter((r) => !isRemote(r.path));

  const cleanAll = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const dry = await Promise.all(local.map(async (r) => ({ repo: r, name: r.name, report: await api.laneClean(r.path, null, true) })));
      const ask = cleanAllConfirm(dry);
      if (!ask.text) {
        setNote(ask.none);
      } else if (await confirmDialog(ask.text, "Delete")) {
        const said: string[] = [];
        for (const d of dry.filter((d) => d.report.bytes > 0)) {
          const done = afterClean(await api.laneClean(d.repo.path, null, false));
          said.push(`${d.name}: ${done.message}`);
        }
        setNote(said.join(" "));
        setRefresh((n) => n + 1);
      }
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  };

  const rows = volumeRows(guard.data);
  return (
    <>
      <TopBar title="Storage">
        <button className="btn ghost small" disabled={busy} title="Show what every finished lane would lose, then ask"
          onClick={() => void cleanAll()}>
          {busy && <Spinner />} Clean all finished lanes…
        </button>
        <button className="btn ghost small" onClick={() => { setRefresh((n) => n + 1); void guard.reload(); }}>Refresh</button>
      </TopBar>
      <div className="content">
        <div className="page storage-page">
          <p className="muted" style={{ marginTop: 0 }}>
            What lanes take on this computer. Lanes are copy-on-write clones, so blocks they share with the main checkout and
            each other are counted in full: those sizes say "up to". Only landed lanes nothing is using can be cleaned or
            removed here; Pons checks each again before anything goes.
          </p>
          {note && <div className="card card-body small-text selectable">{note}</div>}
          <ErrorBox error={error} />

          <div className="section-title">Free space</div>
          <ErrorBox error={guard.error} />
          {!guard.data && !guard.error && <Spinner />}
          {guard.data && (
            <div className="card">
              <table className="plain">
                <tbody>
                  {rows.map((v) => (
                    <tr key={v.key}>
                      <td style={{ whiteSpace: "nowrap" }}>
                        <span className={`chip ${v.level === "ok" ? "" : "acc"}`} title={v.level === "act" ? "Below the action line" : v.level === "warn" ? "Below the warning line" : "Above the warning line"}>
                          {v.level === "ok" ? "ok" : v.level === "warn" ? "low" : "critical"}
                        </span>{" "}
                        <b>{v.free}</b>
                      </td>
                      <td className="muted small-text">{v.lines}</td>
                      <td className="faint small-text ellipsis" style={{ maxWidth: 320 }} title={v.where}>{v.where}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {repos.error && <ErrorBox error={repos.error} />}
          {repos.data && local.length === 0 && <Empty title="No projects on this computer" />}
          {local.map((r) => <RepoStorage key={r.path} repo={r} refresh={refresh} />)}
          <ArchiveTotal repos={local} refresh={refresh} />
        </div>
      </div>
    </>
  );
}

/** One project's lanes, trash and archive. */
function RepoStorage({ repo, refresh }: { repo: RepoEntry; refresh: number }) {
  const storage = usePoll(() => api.storage(repo.path), [repo.path], 10_000);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState<string | null>(null);

  const remeasure = async () => {
    await api.storage(repo.path, true).catch(() => null);
    await storage.reload();
  };
  useEffect(() => {
    if (refresh) void remeasure();
  }, [refresh]); // eslint-disable-line react-hooks/exhaustive-deps

  const act = async (what: string, work: () => Promise<string | null>) => {
    setWorking(what);
    setError(null);
    setNote(null);
    try {
      const said = await work();
      if (said) setNote(said);
      await remeasure();
    } catch (err) {
      setError(errorText(err));
    }
    setWorking(null);
  };

  const report = storage.data;
  const clean = (lane: string | null) =>
    act(lane ?? "finished", async () => {
      const done = await cleanBuildOutput(repo.path, lane);
      return done && !done.quiet ? done.message : null;
    });
  const remove = (lane: LaneStorage) =>
    act(lane.lane, async () => {
      // Stage 1's dry run snapshots the lane: unlanded work, conflicts,
      // agents and previews show up here even if this page is behind. A
      // courtesy only: ponsd checks it all again under the lane's lock when
      // it removes, and refuses if anything changed while we asked.
      const refusal = removeRefusal(await api.laneClean(repo.path, lane.lane, true), lane.lane);
      if (refusal) return refusal;
      if (!(await confirmDialog(removeConfirm(lane, report?.archive_path ?? "~/.pons/private"), "Remove"))) return null;
      await api.laneRemoveFinished(repo.path, lane.lane);
      return null;
    });

  const measuring = measuringText(report);
  return (
    <div className="card storage-repo">
      <div className="card-head">
        <span className="grow ellipsis" title={repo.path}>{repo.name}</span>
        {report && report.measured_at !== undefined && (
          <span className="faint" style={{ fontWeight: 400 }} title={sizeDetail(report.total)}>
            lanes {sizeText(report.total)}
          </span>
        )}
        {measuring && <span className="faint small-text" style={{ fontWeight: 400 }}>{report?.measuring && <Spinner />} {measuring}</span>}
        <button className="btn ghost small" disabled={!!working || !report || (report.reclaimable.bytes === 0 && report.measured_at !== undefined)}
          title="Show what this project's finished lanes would lose, then ask"
          onClick={() => void clean(null)}>
          {working === "finished" && <Spinner />} Clean finished lanes…
        </button>
      </div>
      {(note || error || storage.error) && (
        <div className="card-body small-text selectable">
          {note}
          {error && <span className="exit-error">{error}</span>}
          {storage.error && <span className="exit-error">{storage.error}</span>}
        </div>
      )}
      {!report && !storage.error && <div className="card-body"><Spinner /></div>}
      {report && report.lanes.length === 0 && <div className="card-body faint small-text">No lanes.</div>}
      {report && report.lanes.length > 0 && (
        <table className="plain storage-lanes">
          <thead>
            <tr>
              <th>Lane</th>
              <th>Status</th>
              <th>Last activity</th>
              <th className="num">Source</th>
              <th className="num">Build output</th>
              <th className="num">Private notes</th>
              <th className="num">Cleaning frees</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {report.lanes.map((lane) => (
              <LaneRow key={lane.lane} lane={lane} working={working}
                clean={() => void clean(lane.lane)} remove={() => void remove(lane)}
                open={() => void api.reveal(repo.path, lane.path).catch((err) => setError(errorText(err)))} />
            ))}
          </tbody>
        </table>
      )}
      {report && (
        <div className="card-body faint small-text storage-foot">
          <span title={`${report.trash_path}\nBuild output cleanup moved here and hasn't deleted yet; the next sweep does.`}>
            Trash: {report.trash ? sizeText(report.trash) : "empty"}
          </span>
          {" · "}
          <span title={`${report.archive_path}\nPrivate notes of this project's removed lanes.`}>
            Private notes archive: {report.archive ? sizeText(report.archive) : "empty"}
          </span>
          {report.archive && (
            <button className="btn ghost small" onClick={() => void api.reveal(repo.path, report.archive_path).catch((err) => setError(errorText(err)))}>Open</button>
          )}
          {!report.auto_clean && <span> · Automatic cleanup is off in this project.</span>}
        </div>
      )}
    </div>
  );
}

function LaneRow({ lane, working, clean, remove, open }: {
  lane: LaneStorage;
  working: string | null;
  clean: () => void;
  remove: () => void;
  open: () => void;
}) {
  const state = laneState(lane);
  const actions = laneActions(lane);
  const s = lane.sizes;
  const cell = (size: Parameters<typeof sizeText>[0]) => (
    <td className="num" title={sizeDetail(size)}>{s ? sizeText(size) : <span className="faint">…</span>}</td>
  );
  return (
    <tr>
      <td className="ellipsis" style={{ maxWidth: 200 }} title={`${lane.intent}\n${lane.path}`}>
        <b>{lane.lane}</b>
        {s?.error && <div className="exit-error small-text">Can't measure: {s.error}</div>}
      </td>
      <td><span className={`chip ${state.state === "busy" ? "acc" : ""}`} title={state.title}>{state.state}</span></td>
      <td className="faint small-text">{agoText(lane.last_activity)}</td>
      {cell(s?.source)}
      {cell(s?.build)}
      {cell(s?.private)}
      <td className="num" title={lane.would_free ? sizeDetail(lane.would_free) : lane.blocked ? `Not from here: ${lane.blocked}` : ""}>
        {lane.would_free ? sizeText(lane.would_free) : <span className="faint">–</span>}
      </td>
      <td className="storage-actions">
        <button className="btn ghost small" disabled={!actions.clean || !!working} title={actions.why ?? "Show what would go, then ask"} onClick={clean}>
          {working === lane.lane && <Spinner />} Clean…
        </button>
        <button className="btn ghost small" disabled={!actions.remove || !!working}
          title={actions.remove ? "Check it again, say what goes, then ask" : actions.why ?? ""} onClick={remove}>Remove…</button>
        <button className="btn ghost small" title={lane.path} onClick={open}>Open</button>
      </td>
    </tr>
  );
}

/** Every project's archived private notes (~/.pons/private), from any
 * project's report: they all measure the same folder. */
function ArchiveTotal({ repos, refresh }: { repos: RepoEntry[]; refresh: number }) {
  const first = repos[0]?.path ?? "";
  const storage = usePoll<StorageReport | null>(() => (first ? api.storage(first) : Promise.resolve(null)), [first, refresh], 30_000);
  const r = storage.data;
  if (!r) return null;
  return (
    <p className="faint small-text" style={{ marginTop: 14 }} title={r.archive_all_path}>
      All projects' archived private notes: {r.archive_all ? sizeText(r.archive_all) : "none"} in {r.archive_all_path}
      {r.archive_all && (
        <>
          {" "}
          <button className="btn ghost small" onClick={() => void api.reveal(first, r.archive_all_path).catch(() => undefined)}>Open</button>
        </>
      )}
    </p>
  );
}
