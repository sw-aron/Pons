import type { PonsClient } from "./client";

/**
 * A client for a user's daemon or the cloud tier over M5's remote transport.
 * The transport and auth arrive in M5 part 2; until then every call throws,
 * so apps can wire the shape now and use `mockClient` meanwhile.
 */
export function remoteClient(baseUrl: string, token: string): PonsClient {
  void baseUrl;
  void token;
  const unavailable = (): Promise<never> => Promise.reject(new Error("remote transport arrives in M5 part 2"));
  return {
    repos: unavailable,
    remote: unavailable,
    lanes: unavailable,
    review: unavailable,
    laneNew: unavailable,
    sync: unavailable,
    test: unavailable,
    land: unavailable,
    landTested: unavailable,
    log: unavailable,
    agents: unavailable,
    agentLog: unavailable,
    agentStop: unavailable,
    agentStart: unavailable,
  };
}
