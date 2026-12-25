import type { ChatApproval } from "./api";

type Answer = {
  op: "answer";
  thread_id: string;
  id: number;
  receipt: string;
  allow: boolean;
  answers?: Record<string, string>;
};

export function boundRequest(threadId: string, card?: ChatApproval) {
  const binding = card?.thread_request;
  if (!threadId || card?.status !== "pending" || !binding || binding.thread_id !== threadId ||
      !/^[a-f0-9]{64}$/.test(binding.receipt) || !Number.isSafeInteger(card.id) || card.id < 1) return;
  return binding;
}

/** Only a single decision crosses the wire. Never serialize the transcript,
 * tool arguments, project route or an always-allow preference. */
export async function answerThread(
  send: (op: Answer) => Promise<{ thread_id: string; id: number; status: string }>,
  threadId: string, card: ChatApproval, allow: boolean, answers?: Record<string, string>,
): Promise<ChatApproval> {
  const binding = boundRequest(threadId, card);
  if (!binding || (allow && binding.can_allow !== true)) throw new Error("Refresh this request in its conversation.");
  if ((allow && card.category === "question") !== !!answers) throw new Error("Unexpected question response.");
  const result = await send({ op: "answer", thread_id: threadId, id: card.id,
    receipt: binding.receipt, allow, ...(answers && { answers }) });
  const status = allow ? "allowed" : "denied";
  if (result.thread_id !== threadId || result.id !== card.id || result.status !== status) {
    throw new Error("Unexpected response. Refresh the conversation.");
  }
  return { ...card, status, always: false, answers };
}
