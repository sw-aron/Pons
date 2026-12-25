// Keep unsent text and request receipts in this paired session only.
// Never store chat text in navigation URLs or the device's public storage.
export interface ThreadMemory {
  text: string;
  title?: string;
  offset?: number;
  seen?: number;
  sending?: { text: string; request: string };
}

const clientIds = new WeakMap<object, number>();
let nextId = 1;
export function sessionKey(client: object): number {
  if (!clientIds.has(client)) clientIds.set(client, nextId++);
  return clientIds.get(client)!;
}

const sessions = new WeakMap<object, Map<string, ThreadMemory>>();
export function threadMemory(client: object, id: string): ThreadMemory {
  let chats = sessions.get(client);
  if (!chats) sessions.set(client, chats = new Map());
  let memory = chats.get(id);
  if (!memory) chats.set(id, memory = { text: "" });
  return memory;
}

// Uniqueness for deduplication only. Authorization comes from the paired client.
export function requestId() {
  return `phone-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}-${Math.random().toString(36).slice(2)}`;
}

export async function sendOnce(memory: ThreadMemory, text: string, send: (id: string) => Promise<{ message_id: number }>) {
  if (memory.sending?.text !== text) memory.sending = { text, request: requestId() };
  const attempt = memory.sending;
  const sent = await send(attempt.request);
  if (memory.sending === attempt) {
    delete memory.sending;
    if (memory.text.trim() === text) memory.text = "";
  }
  return sent.message_id;
}
