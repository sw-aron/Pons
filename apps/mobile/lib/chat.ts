// Following a chat transcript: the first page, then only what's new, from
// `/v1/events` (main chat) and a since-cursor poll (both chats; the poll is
// slower while the stream is up).
import { errorText, GENERAL_CHAT, type ChatEntry, type ChatStatus, type Decision } from "@pons/client";
import { useFocusEffect } from "expo-router";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { closeDecisionStatus, readDecisionStatus, type DecisionStatus } from "./decisionRules";
import { chatPoll } from "./chatPoll";
import { useSession } from "./session";

export interface Followed<S extends ChatStatus> {
  entries: ChatEntry[];
  status: S | null;
  error: string | null;
  loading: boolean;
  refresh(): Promise<void>;
  setStatus(s: S): void;
  closeDecision(d: Decision): void;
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
  const [decisionStatus, setShown] = useState<DecisionStatus<S>>({ status: null, closed: new Map() });
  const { status } = decisionStatus;
  // Polls, events and replies to what's done here race; decisions come only
  // from a status at least as new as the one shown (`decisions_rev`,
  // decision-sync), so an overtaken poll can't bring back a dismissed one.
  // A new identity even across A -> B -> A. Replies to actions on the
  // previous screen (e.g. a dismissal with the same local id) expire too.
  const scope = useMemo(() => Symbol(key), [key, client]);
  const active = useRef<symbol | null>(null);
  const lastSeq = useRef<number | undefined>(undefined);
  useLayoutEffect(() => { lastSeq.current = entries.at(-1)?.seq; }, [entries]);
  const setStatus = useCallback((next: S) => {
    if (active.current === scope) setShown((shown) => readDecisionStatus(shown, next));
  }, [scope]);
  const closeDecision = useCallback((done: Decision) => {
    if (active.current === scope) setShown((shown) => closeDecisionStatus(shown, done));
  }, [scope]);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const loadRef = useRef(load);
  useLayoutEffect(() => { loadRef.current = load; }, [load]);
  const poll = useRef<{ refresh(full?: boolean): Promise<void> } | null>(null);
  const fetchNew = useCallback(async () => {
    if (active.current === scope) await poll.current?.refresh();
  }, [scope]);

  useLayoutEffect(() => {
    active.current = scope;
    lastSeq.current = undefined;
    setEntries([]);
    setShown({ status: null, closed: new Map() });
    setError(null);
    setLoading(true);
    const current = chatPoll(
      (full) => loadRef.current(full ? undefined : lastSeq.current),
      (log, full) => {
        setStatus(log.status);
        setEntries((have) => full ? log.entries : mergeEntries(have, log.entries));
        setError(null);
        setLoading(false);
      },
      (e) => {
        setError(errorText(e));
        setLoading(false);
      },
    );
    poll.current = current;
    void current.refresh(true);
    return () => {
      active.current = null;
      current.dispose();
    };
  }, [scope, setStatus]);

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
      if (active.current !== scope || e.type !== "chat" || (e as { repo?: string }).repo !== eventRepo) return;
      const ev = e as { event: string; entry?: ChatEntry; status?: S };
      if (ev.event === "entry" && ev.entry) {
        const entry = ev.entry;
        setEntries((have) => mergeEntries(have, [entry]));
      } else if (ev.event === "status" && ev.status) {
        setStatus(ev.status);
      } else {
        void fetchNew();
      }
    });
  }, [eventRepo, subscribe, fetchNew, setStatus, scope]);

  return { entries, status, error, loading, refresh: () => fetchNew(), setStatus, closeDecision };
}
