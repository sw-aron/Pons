import type { Decision, DecisionChoice } from "@pons/client";

// No draft text enters navigation params or persistent storage. A retry
// targets one revision, while the text remains editable when a card changes.
interface Draft {
  text: string;
  pending?: { text: string; rev: number; request: string };
  busy?: boolean;
}
const drafts = new WeakMap<object, Map<string, Draft>>();
export function decisionDraft(client: object, repo: string, decision: Pick<Decision, "id" | "created_at">): Draft {
  let session = drafts.get(client);
  if (!session) drafts.set(client, session = new Map());
  const key = JSON.stringify([repo, decision.id, decision.created_at]);
  let draft = session.get(key);
  if (!draft) session.set(key, draft = { text: "" });
  return draft;
}

export async function clarify(
  draft: Draft, rev: number, shortcut: boolean, requestId: () => string,
  send: (choice: DecisionChoice) => Promise<void>,
) {
  const question = shortcut ? "ELI5" : draft.text.trim();
  if (draft.busy || !question) return;
  draft.busy = true;
  try {
    if (draft.pending?.text !== question || draft.pending.rev !== rev) {
      draft.pending = { text: question, rev, request: requestId() };
    }
    await send({ clarify: question, expected_rev: rev, request_id: draft.pending.request });
    delete draft.pending;
    if (!shortcut && draft.text.trim() === question) draft.text = "";
  } finally {
    draft.busy = false;
  }
}
