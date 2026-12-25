// One queue per mounted (client, chat). A slow read on the previous host
// must neither block the new host nor publish its result or error there.
export function chatPoll<T>(
  load: (full: boolean) => Promise<T>,
  publish: (value: T, full: boolean) => void,
  failed: (error: unknown) => void,
) {
  let active = true;
  let busy = false;
  let queued: boolean | null = null;

  async function refresh(full = false): Promise<void> {
    if (!active) return;
    if (busy) {
      queued = full || queued === true;
      return;
    }
    busy = true;
    try {
      const value = await load(full);
      if (active) publish(value, full);
    } catch (error) {
      if (active) failed(error);
    } finally {
      busy = false;
      if (queued !== null) {
        const next = queued;
        queued = null;
        void refresh(next);
      }
    }
  }

  return {
    refresh,
    dispose() {
      active = false;
      queued = null;
    },
  };
}
