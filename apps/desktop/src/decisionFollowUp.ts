import type { Decision } from "./api";
import { acknowledge, requestKey } from "./threadRules.ts";

export type DecisionResponse = { expected_rev: number } & (
  | { clarify: string; request_id: string; option?: never; text?: never }
  | { option: string; text?: never; clarify?: never }
  | { text: string; option?: never; clarify?: never }
);

export function draftKey(repo: string, d: Decision) {
  return "pons.decision.draft:" + JSON.stringify([repo, d.id, d.created_at]);
}

export function readQuestion(key: string) {
  try { return sessionStorage.getItem(key) ?? ""; } catch { return ""; }
}

export function saveQuestion(key: string, value: string) {
  try {
    if (value) sessionStorage.setItem(key, value);
    else sessionStorage.removeItem(key);
  } catch { /* the mounted field retains the draft */ }
}

export async function askDecision(
  repo: string, d: Decision, question: string,
  send: (repo: string, id: number, payload: DecisionResponse) => Promise<{ decision: Decision }>,
) {
  const expected_rev = d.rev ?? 0;
  const scope = `${draftKey(repo, d)}:${expected_rev}`;
  const clarify = question.trim();
  if (!clarify || d.state !== "open") throw new Error("Reopen the decision to ask a question.");
  const request_id = await requestKey(scope, clarify);
  // Deliberately omit option and text so older hosts cannot treat a question as an answer.
  const { decision } = await send(repo, d.id, { clarify, request_id, expected_rev });
  if (decision.id !== d.id || decision.created_at !== d.created_at || decision.state !== "open"
      || (decision.rev ?? 0) !== expected_rev) {
    throw new Error("This decision changed. Check the latest card before continuing.");
  }
  acknowledge(scope, request_id);
}

export function decisionNotice(text: string) {
  const m = /^Decision (\d+) · (You asked|Explanation): /.exec(text);
  return m && { id: Number(m[1]), heading: m[2], text: text.slice(m[0].length) };
}
