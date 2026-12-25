import type { ChatThreads } from "@pons/client";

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

function receipt(memory: ThreadMemory, text: string) {
  if (memory.sending?.text !== text) memory.sending = { text, request: requestId() };
  return memory.sending;
}

function acknowledge(memory: ThreadMemory, attempt: NonNullable<ThreadMemory["sending"]>) {
  if (memory.sending !== attempt) return false;
  delete memory.sending;
  if (memory.text.trim() === attempt.text) memory.text = "";
  return true;
}

export async function sendOnce(memory: ThreadMemory, text: string, send: (id: string) => Promise<{ message_id: number }>) {
  const attempt = receipt(memory, text);
  const sent = await send(attempt.request);
  acknowledge(memory, attempt);
  return sent.message_id;
}

// Match desktop threadRules.newBrief. A mention or a question stays here.
export function newBrief(text: string): string | undefined {
  return text.match(/^(?:please\s+)?(?:start|open|create) (?:a |a new |another |new )(?:thread|chat|conversation) (?:to|for) (\S[\s\S]*)$/i)?.[1];
}

/** A false result means the current chat should handle the message.
 * Never fall back to sending a failed handoff to the original conversation. */
export async function handoff(
  memory: ThreadMemory, text: string, attachmentCount: number, api: Pick<ChatThreads, "create"> | undefined,
  active: () => boolean, open: (id: string) => void,
): Promise<boolean> {
  const message = newBrief(text);
  if (!message) return false;
  if (attachmentCount) throw new Error("Remove attachments to start a new chat. Only the written brief will be sent.");
  if (!api) throw new Error("Starting a new chat needs a paired owner device.");
  const attempt = receipt(memory, text);
  const child = await api.create(attempt.request, { message });
  if (!child.thread_id) throw new Error("The host did not return a conversation ID. Retry to recover this chat.");
  if (acknowledge(memory, attempt) && active()) open(child.thread_id);
  return true;
}
