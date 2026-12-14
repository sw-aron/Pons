// Copied from packages/pons-client/src/questions.ts (the desktop keeps its own
// copies of client shapes, like api.ts). Keep the two in step.
//
// Questions the chat or a lane agent asks with Claude Code's AskUserQuestion
// (#157). The approval's input carries the questions; the owner's answers go
// back keyed by each question's text: a single choice is the option's label,
// a multi-select is the labels joined with ", ", and "Other" is their text.

export interface AskOption {
  label: string;
  description?: string;
}

export interface AskQuestion {
  id?: string;
  isSecret?: boolean;
  isOther?: boolean;
  question: string;
  header?: string;
  options: AskOption[];
  multiSelect?: boolean;
}

/** What the owner picked for one question: option labels and "Other" text. */
export interface QuestionPick {
  labels: string[];
  other: string;
}

export const emptyPick = (): QuestionPick => ({ labels: [], other: "" });

/** The questions in an AskUserQuestion input (malformed ones skipped). */
export function askQuestions(input: unknown): AskQuestion[] {
  const qs = (input as { questions?: unknown } | null)?.questions;
  if (!Array.isArray(qs)) return [];
  return qs.flatMap((q) => {
    if (!q || typeof q.question !== "string") return [];
    const options: AskOption[] = Array.isArray(q.options)
      ? q.options.flatMap((o: unknown) => {
          const opt = o as { label?: unknown; description?: unknown } | null;
          return opt && typeof opt.label === "string"
            ? [{ label: opt.label, description: typeof opt.description === "string" ? opt.description : undefined }]
            : [];
        })
      : [];
    return [{ id: typeof q.id === "string" ? q.id : undefined, isSecret: !!q.isSecret, isOther: q.isOther, question: q.question, header: typeof q.header === "string" ? q.header : undefined, options, multiSelect: !!q.multiSelect }];
  });
}

/** Toggle an option. A single choice replaces the pick (and clears Other). */
export function togglePick(q: AskQuestion, pick: QuestionPick, label: string): QuestionPick {
  if (q.multiSelect) {
    const has = pick.labels.includes(label);
    return { ...pick, labels: has ? pick.labels.filter((l) => l !== label) : [...pick.labels, label] };
  }
  return { labels: pick.labels[0] === label ? [] : [label], other: "" };
}

/** Type "Other". For a single choice it replaces the chosen option. */
export function typeOther(q: AskQuestion, pick: QuestionPick, other: string): QuestionPick {
  return q.multiSelect ? { ...pick, other } : { labels: other.trim() ? [] : pick.labels, other };
}

/** One question's answer, or "" when nothing is picked. */
export function questionAnswer(q: AskQuestion, pick: QuestionPick | undefined): string {
  if (!pick) return "";
  const other = pick.other.trim();
  // Options in the order they were offered.
  const labels = q.options.map((o) => o.label).filter((l) => pick.labels.includes(l));
  if (!q.multiSelect) return other || labels[0] || "";
  return [...labels, ...(other ? [other] : [])].join(", ");
}

/** The answers to send (question text -> answer), or null while any question is unanswered. */
export function questionAnswers(qs: AskQuestion[], picks: QuestionPick[]): Record<string, string> | null {
  if (!qs.length) return null;
  const out: Record<string, string> = {};
  for (let i = 0; i < qs.length; i++) {
    const a = questionAnswer(qs[i], picks[i]);
    if (!a) return null;
    out[qs[i].id ?? qs[i].question] = a;
  }
  return out;
}
