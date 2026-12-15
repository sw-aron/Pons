export const CODEX_RELEASE_ONE = "Experimental: Codex as orchestrator is opt-in per repo chat and may change; Claude stays the default. Codex release 1: Ask only; no native writes or network; no steering; no images; no native question cards. Ask questions in chat or use Pons decisions. General stays on Claude. All edits go to lane agents. Switching settles the old session, then starts a new one with a briefing.";
export function chatCost(cost: number, unknown = 0, codex = false): string {
  return unknown > 0 || (codex && cost === 0) ? (cost > 0 ? `est. $${cost.toFixed(2)} + unknown` : "unknown") : `est. $${cost.toFixed(2)}`;
}
export function chatEfforts(subscription: string, efforts = ["low", "medium", "high", "xhigh", "max"]): string[] {
  return subscription === "codex" ? efforts.filter((e) => e !== "max") : efforts;
}
