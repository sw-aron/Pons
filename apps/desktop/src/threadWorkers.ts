type Route = { thread_id: string; legacy_route?: string | null; repo?: string | null; archived: boolean };
export function projectThread(project: string, catalog: Route[]) {
  const matches = catalog.filter(t => t.legacy_route === project);
  const thread = matches[0];
  return matches.length === 1 && !thread.archived && thread.repo === project ? thread.thread_id : undefined;
}

export type Worker = { worker_id: string; lane: string; running: boolean; exit_code: number | null };
export function readWorkers(thread: string, value: unknown): Worker[] {
  const data = value as { thread_id: string; workers: Worker[] };
  if (data?.thread_id !== thread || !Array.isArray(data.workers) ||
      !data.workers.every(w => typeof w?.worker_id === "string" && /^[a-f0-9]{64}$/.test(w.worker_id)
        && typeof w.lane === "string" && w.lane && typeof w.running === "boolean"
        && (w.exit_code === null || Number.isInteger(w.exit_code)))) {
    throw new Error("Worker status unavailable");
  }
  return data.workers;
}

export function confirmedStop(thread: string, worker: string, result: unknown) {
  const reply = result as { thread_id: string; worker_id: string; running: boolean };
  return reply?.thread_id === thread && reply.worker_id === worker && reply.running === false;
}
