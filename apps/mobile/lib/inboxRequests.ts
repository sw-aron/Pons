import type { ChatApproval, ChatThread, ThreadApproval, PonsClient, SecretRequest } from "@pons/client";

type RequestReader = Pick<PonsClient, "chatStatus" | "chatApprovals" | "chatSecrets">;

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

type ThreadRow = {
  thread: ChatThread;
  card: ThreadApproval;
  offset: number;
};

// Reuse the catalog read for earlier history. Limit simultaneous requests
// even if a host has many blocked conversations.
export async function conversationInbox(client: Pick<PonsClient, "threads">, legacy: string) {
  const api = client.threads;
  const rows: ThreadRow[] = [];
  if (!api) return { rows, earlier: true, incomplete: false };
  const catalog = await api.list().catch(() => null);
  if (!catalog) return { rows, earlier: true, incomplete: true };
  const earlier = catalog.some(t => t.legacy_route === legacy);
  const blocked = catalog.filter(t => !t.legacy_route && t.blocked);
  let incomplete = false;
  for (let i = 0; i < blocked.length; i += 4) {
    const batch = await Promise.all(blocked.slice(i, i + 4).map(async thread => {
      try {
        const result = await api.waiting(thread.thread_id);
        if (result.truncated) incomplete = true;
        const offset = result.host_now - Date.now();
        return result.approvals.map(card => ({ thread, card, offset }));
      } catch {
        incomplete = true;
        return [];
      }
    }));
    rows.push(...batch.flat());
  }
  return { rows, earlier, incomplete };
}
