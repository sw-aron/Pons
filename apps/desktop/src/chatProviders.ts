export const CODEX_SWITCH = "GPT runs through Codex in General and project chats. Switching settles the current session and starts a new one with a briefing in Ask mode. Native commands are read-only without network access. GPT edits files directly in General or its own project lanes. Auto asks when a tool needs review.";

export function chatModels(configured: string[] = [], detected: string[] = [], fallback?: string | null): string[] {
  return [...new Set(configured.length ? configured : [...detected, ...(fallback ? [fallback] : [])])];
}

export function chatCost(cost: number, unknown = 0, codex = false): string {
  if (!cost && (unknown || codex)) return "unknown";
  const amount = cost > 0 && cost < 0.01 ? "<$0.01" : `$${cost.toFixed(2)}`;
  return `est. ${amount}${unknown ? " + unknown" : ""}`;
}
export function chatEfforts(subscription: string, efforts = ["low", "medium", "high", "xhigh", "max"]): string[] {
  return subscription === "codex" ? efforts.filter((e) => e !== "max") : efforts;
}

export function codexPickerHint(mainChat: boolean, disabled?: string | null, empty = false): string {
  if (!mainChat) return "Lane follow-ups use Claude. Select GPT in General or a project’s main chat.";
  if (disabled) return disabled;
  if (empty) return "No GPT models found. Check Codex in Settings › Agents, then reopen this picker.";
  return "GPT via Codex · Send files, images or a correction during a turn.";
}
