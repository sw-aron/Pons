import { useEffect, useState } from "react";
import { api } from "../api";
import { confirmedStop, projectThread, readWorkers, type Worker } from "../threadWorkers";

type Source = { project: string; threadId?: never } | { threadId: string; project?: never };

export function ProjectWorkers({ project, threadId }: Source) {
  const [view, setView] = useState<{ thread: string; workers: Worker[] }>();
  const [confirm, setConfirm] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [uncertain, setUncertain] = useState(false);

  useEffect(() => {
    if (busy) return;
    let disposed = false;
    let timer: number;
    let thread = threadId;
    async function refresh() {
      if (document.hidden) return;
      try {
        if (!thread && project) thread = projectThread(project, await api.threads());
        if (disposed || !thread) return;
        const workers = readWorkers(thread, await api.workerSnapshot(thread));
        if (disposed) return;
        setView({ thread, workers });
        setFailed(false);
        setConfirm(id => workers.some(w => w.running && w.worker_id === id) ? id : undefined);
      } catch {
        if (disposed) return;
        setConfirm(undefined);
        setView(undefined);
        setFailed(true);
      }
    }
    async function poll() {
      await refresh();
      if (!disposed) timer = window.setTimeout(poll, 5000);
    }
    void poll();
    return () => { disposed = true; window.clearTimeout(timer); };
  }, [project, threadId, busy]);

  async function stop(id: string) {
    if (busy || !view || confirm !== id) return;
    setBusy(true);
    setConfirm(undefined);
    setView(undefined);
    try {
      const reply = await api.stopThreadWorker(view.thread, id);
      setUncertain(!confirmedStop(view.thread, id, reply));
    } catch {
      setUncertain(true);
    } finally {
      setBusy(false);
    }
  }

  if (!failed && !busy && !uncertain && !view?.workers.length) return null;
  return (
    <section>
      <h4>Recent workers</h4>
      {busy && <p role="status">Stopping worker…</p>}
      {failed && <p role="status">Worker status unavailable. Retrying…</p>}
      {uncertain && <p role="alert">Stop unconfirmed. Check the latest status before retrying.</p>}
      {view?.workers.map(({ worker_id: id, lane, running, exit_code }) => (
        <div key={id}>
          <b>{lane}</b> · {running ? "Running" : exit_code === 0 ? "Completed" : "Ended"}
          {running && (confirm === id ? (
            <div>
              Stop this worker? Its lane will remain.
              <div className="row">
                <button type="button" className="btn small" onClick={() => setConfirm(undefined)}>Cancel</button>
                <button type="button" className="btn small" onClick={() => void stop(id)}>Confirm stop</button>
              </div>
            </div>
          ) : (
            <button type="button" className="btn small ghost" aria-label={`Stop worker ${lane}`}
              onClick={() => setConfirm(id)}>Stop</button>
          ))}
        </div>
      ))}
    </section>
  );
}
