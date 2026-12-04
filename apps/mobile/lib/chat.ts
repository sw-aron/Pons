// Following a chat transcript: the first page, then only what's new, from
// `/v1/events` (main chat) and a since-cursor poll (both chats; the poll is
// slower while the stream is up).
import { errorText, GENERAL_CHAT, type ChatEntry, type ChatStatus } from "@pons/client";
import { useFocusEffect } from "expo-router";
import { useCallback, useEffect, useRef, useState } from "react";
import { useSession } from "./session";

export interface Followed<S extends ChatStatus> {
  entries: ChatEntry[];
  status: S | null;
  error: string | null;
  loading: boolean;
  refresh(): Promise<void>;
  setStatus(s: S): void;
}

/** Merge new entries in by seq (ignoring ones already seen). */
export function mergeEntries(have: ChatEntry[], incoming: ChatEntry[]): ChatEntry[] {
  if (incoming.length === 0) return have;
  const last = have.length ? have[have.length - 1].seq : -1;
  const fresh = incoming.filter((e) => e.seq > last);
  // A reset or a new session starts seq over only if the host says so; seq keeps increasing otherwise.
  return fresh.length ? [...have, ...fresh] : have;
}

export function useFollowChat<S extends ChatStatus>(
  key: string,
  load: (since: number | undefined) => Promise<{ entries: ChatEntry[]; status: S }>,
  repoForEvents: string | null,
  pollMs = 2500,
): Followed<S> {
  const { subscribe, events, client } = useSession();
  const [entries, setEntries] = useState<ChatEntry[]>([]);
  const [status, setStatus] = useState<S | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const lastSeq = useRef<number | undefined>(undefined);
  const loadRef = useRef(load);
  loadRef.current = load;
  const busy = useRef(false);

  const fetchNew = useCallback(async (full = false) => {
    if (busy.current) return;
    busy.current = true;
    try {
      const since = full ? undefined : lastSeq.current;
      const log = await loadRef.current(since);
      setStatus(log.status);
      setEntries((have) => {
        const next = full ? log.entries : mergeEntries(have, log.entries);
        lastSeq.current = next.length ? next[next.length - 1].seq : lastSeq.current;
        return next;
      });
      setError(null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      busy.current = false;
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    setEntries([]);
    setStatus(null);
    setLoading(true);
    lastSeq.current = undefined;
    void fetchNew(true);
  }, [key, client, fetchNew]);

  // General is addressed by an id, but chat events keep the host's
  // workspace path, as returned in status (the same shape as repo chats).
  const eventRepo = repoForEvents === GENERAL_CHAT ? status?.repo : repoForEvents;
  const live = events.state === "open" && !!eventRepo;
  useFocusEffect(
    useCallback(() => {
      const id = setInterval(() => void fetchNew(), live ? pollMs * 4 : pollMs);
      return () => clearInterval(id);
    }, [fetchNew, live, pollMs]),
  );

  useEffect(() => {
    if (!eventRepo) return;
    return subscribe((e) => {
      if (e.type !== "chat" || (e as { repo?: string }).repo !== eventRepo) return;
      const ev = e as { event: string; entry?: ChatEntry; status?: S };
      if (ev.event === "entry" && ev.entry) {
        const entry = ev.entry;
        setEntries((have) => {
          const next = mergeEntries(have, [entry]);
          lastSeq.current = next.length ? next[next.length - 1].seq : lastSeq.current;
          return next;
        });
      } else if (ev.event === "status" && ev.status) {
        setStatus(ev.status);
      } else {
        void fetchNew();
      }
    });
  }, [eventRepo, subscribe, fetchNew]);

  return { entries, status, error, loading, refresh: () => fetchNew(), setStatus };
}
