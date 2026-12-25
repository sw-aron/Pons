// The app's connection: which host is active, a client for it, who this
// device is there, and the live event stream (`/v1/events`). With no host
// paired, the app runs on the sample backend ("demo"), so it can be tried
// (and reviewed) without a Mac.
import {
  accessHeaders,
  connectEvents,
  createMockClient,
  errorText,
  remoteClient,
  type EventsState,
  type NotificationEvent,
  type PonsClient,
  type PonsEvent,
  type WhoAmI,
} from "@pons/client";
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AppState } from "react-native";
import * as hosts from "./hosts";
import type { Host } from "./hosts";
import { hostSelection, type HostSelection } from "./hostSelection";

export interface FeedItem extends NotificationEvent {
  id: string;
  /** Unix seconds when the phone got it. */
  received: number;
  read: boolean;
}

interface Session {
  ready: boolean;
  demo: boolean;
  host: Host | null;
  hosts: Host[];
  client: PonsClient;
  me: WhoAmI | null;
  meError: string | null;
  events: EventsState;
  /** Notifications received while the app was open (newest first). */
  feed: FeedItem[];
  markFeedRead(): void;
  /** Get every event; returns the unsubscribe. */
  subscribe(fn: (e: PonsEvent) => void): () => void;
  switchHost(id: string | null): Promise<void>;
  reloadHosts(): Promise<void>;
}

const demoClient = createMockClient();
const SessionContext = createContext<Session | null>(null);

export function SessionProvider({ children }: { children: ReactNode }) {
  const [selection, setSelection] = useState<HostSelection | null>(null);
  const ready = selection !== null;
  const { list, host, secrets } = selection ?? { list: [], host: null, secrets: null };
  const [me, setMe] = useState<WhoAmI | null>(null);
  const [meError, setMeError] = useState<string | null>(null);
  const [events, setEvents] = useState<EventsState>({ state: "closed" });
  const [feed, setFeed] = useState<FeedItem[]>([]);
  const listeners = useRef(new Set<(e: PonsEvent) => void>());
  const [foreground, setForeground] = useState(AppState.currentState !== "background");

  const select = useMemo(() => hostSelection(hosts, setSelection), []);
  const reloadHosts = useCallback(() => select(), [select]);
  const switchHost = useCallback((id: string | null) => select(id), [select]);

  useEffect(() => {
    void reloadHosts();
  }, [reloadHosts]);

  useEffect(() => {
    const sub = AppState.addEventListener("change", (s) => setForeground(s === "active"));
    return () => sub.remove();
  }, []);

  const demo = ready && (!host || !secrets);

  const client = useMemo<PonsClient>(() => {
    if (!host || !secrets) return demoClient;
    return remoteClient(host.url, secrets.token, {
      actor: `human:${host.deviceName ?? "phone"}`,
      headers: accessHeaders({ cfId: host.cfId, cfSecret: secrets.cfSecret }),
    });
  }, [host, secrets]);

  useLayoutEffect(() => { setFeed([]); }, [host?.id]);

  useLayoutEffect(() => {
    setMe(null);
    setMeError(null);
    let cancelled = false;
    client
      .whoami()
      .then((w) => !cancelled && setMe(w))
      .catch((e) => !cancelled && setMeError(errorText(e)));
    return () => {
      cancelled = true;
    };
  }, [client]);

  // The live stream, while the app is in the foreground (pushes cover the rest).
  useLayoutEffect(() => {
    if (!host || !secrets || !foreground) {
      setEvents({ state: "closed" });
      return;
    }
    const conn = connectEvents(host.url, secrets.token, {
      headers: accessHeaders({ cfId: host.cfId, cfSecret: secrets.cfSecret }),
      onState: setEvents,
      onEvent: (e) => {
        if (e.type === "notification") {
          const n = e as NotificationEvent;
          setFeed((f) =>
            [{ ...n, id: `${n.ts}-${n.kind}-${n.lane ?? ""}-${f.length}`, received: Math.floor(Date.now() / 1000), read: false }, ...f].slice(0, 200),
          );
        }
        for (const fn of listeners.current) fn(e);
      },
    });
    return () => conn.close();
  }, [host, secrets, foreground]);

  const subscribe = useCallback((fn: (e: PonsEvent) => void) => {
    listeners.current.add(fn);
    return () => {
      listeners.current.delete(fn);
    };
  }, []);

  const value: Session = {
    ready,
    demo,
    host: demo ? null : host,
    hosts: list,
    client,
    me,
    meError: selection?.error ?? meError,
    events: demo ? { state: "closed" } : events,
    feed,
    markFeedRead: () => setFeed((f) => (f.some((x) => !x.read) ? f.map((x) => ({ ...x, read: true })) : f)),
    subscribe,
    switchHost,
    reloadHosts,
  };
  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}

export function useSession(): Session {
  const s = useContext(SessionContext);
  if (!s) throw new Error("useSession outside SessionProvider");
  return s;
}

export function useClient(): PonsClient {
  return useSession().client;
}

/** Whether this device may answer approvals and change settings (an admin token / owner). */
export function canAdmin(me: WhoAmI | null, demo: boolean): boolean {
  return demo || me?.effective === "owner";
}

/** Whether this device may chat, start agents and land (write token, maintainer). */
export function canWrite(me: WhoAmI | null, demo: boolean): boolean {
  return demo || me?.effective === "owner" || me?.effective === "maintainer";
}
