import type { ChatApproval, PonsClient, SecretRequest } from "@pons/client";

type RequestReader = Pick<PonsClient, "chatStatus" | "chatApprovals" | "chatSecrets">;

// Older hosts predate the catalog. On current hosts only address a real
// legacy chat, since looking up the legacy alias can create its workspace.
export async function hasEarlierChat(client: Pick<PonsClient, "threads">, legacy: string) {
  const threads = await client.threads?.list().catch(() => undefined);
  return threads === undefined || threads.some(t => t.legacy_route === legacy);
}

// Keep the authenticated route with the result. A request's repo field can
// be a host-local workspace path, which is never a phone routing key.
export async function inboxRequests(client: RequestReader, route: string, owner: boolean, legacy: boolean) {
  const [status, all] = await Promise.all([
    client.chatStatus(route).catch(() => null),
    owner && !legacy ? client.chatSecrets(route).catch(() => null) : undefined,
  ]);
  const offset = status?.host_now == null ? 0 : status.host_now - Date.now();
  const approvals = status?.approvals ?? await client.chatApprovals(route).catch(() => null);
  const secrets = owner ? all ?? status?.secret_requests ?? [] : [];
  return {
    decisions: status?.decisions ?? [],
    approvals: (approvals ?? []).filter(a => a.status === "pending"),
    secrets: secrets.filter(r => r.status === "open"),
    incomplete: !status || !approvals || all === null,
    offset,
  };
}

export function requestKey(route: string, item: ChatApproval | SecretRequest) {
  return JSON.stringify([route, item.lane, item.id, item.created_at]);
}

export function requestExpiry(expires: number | null | undefined, now: number) {
  if (expires == null || expires <= 0) return { expired: false, label: "" };
  const ms = expires - now;
  return {
    expired: ms <= 0,
    label: ms <= 0 ? "Expired" : ms <= 300_000 ? `Expires in ${Math.ceil(ms / 60_000)} min` : "",
  };
}
