interface Choice {
  id: number;
  state: string;
  recommended_option: number | null;
  selected_option: number | null;
  custom_answer: boolean;
}

export interface ThreadEvidence {
  thread_id: string;
  release_cursor?: string | null;
  current: {
    held: boolean;
    observed_ms: number;
    source_revision: string | null;
    decisions: Choice[];
    landing_receipts?: { outcome: { status: string; commit_id?: string } }[];
    landing_history_truncated?: boolean;
  };
  blockers: string[];
}

const reasons = new Map([
  ["interrupted_checkpoint", "Checkpoint write interrupted. Review recovery evidence."],
  ["evidence_changed", "Evidence changed since the saved checkpoint."],
  ["pending_approval", "Approval pending"],
  ["pending_decision", "Decision pending"],
  ["unverified_landing", "Check the landing before retrying."],
  ["unknown_source_revision", "Source revision unknown"],
  ["checks_unconfirmed", "Checks unconfirmed"],
  ["unknown_deployment_base", "Deployed revision unknown"],
]);

function revision(value?: string | null) {
  return value && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(value) ? value.slice(0, 12) : null;
}

function option(n: number | null) {
  return n && Number.isSafeInteger(n) && n > 0 ? n : null;
}

// Build display text only from known fields. Never turn a proposal into an
// answer, a local commit into a deployment, or an unknown outcome into success.
export function describeEvidence(id: string, evidence: ThreadEvidence) {
  const { current, thread_id, blockers } = evidence;
  if (thread_id !== id || typeof current?.held !== "boolean" || !Number.isSafeInteger(current.observed_ms))
    throw new Error("Could not verify this conversation’s checkpoint.");
  const lines: string[] = [];
  const source = revision(current.source_revision);
  if (source) lines.push("Checkout " + source);
  for (const d of current.decisions) {
    if (!option(d.id)) throw new Error("Invalid decision number.");
    const proposal = option(d.recommended_option);
    const selected = option(d.selected_option);
    let result = "Answer unavailable";
    if (d.state === "answered") {
      if (d.custom_answer) result = "Custom answer";
      else if (selected) result = "Selected option " + selected;
    } else if (d.state === "open") result = "Awaiting answer";
    else if (d.state === "dismissed") result = "Dismissed";
    else if (d.state === "withdrawn") result = "Withdrawn";
    lines.push("Decision " + d.id + " · " + result + (proposal ? " · Suggested option " + proposal : ""));
  }
  if (current.landing_history_truncated) lines.push("Earlier landings omitted");
  for (const { outcome } of current.landing_receipts ?? []) {
    const commit = revision(outcome.commit_id);
    lines.push(outcome.status === "recorded_locally" && commit
      ? "Landed locally · " + commit : "Landing unverified");
  }
  for (const b of blockers) {
    if (b !== "owner_hold") lines.push(reasons.get(b) ?? "Unrecognized blocker");
  }
  const cursor = evidence.release_cursor;
  const release = current.held && typeof cursor === "string" && /^[0-9a-f]{64}$/.test(cursor) ? cursor : null;
  return { held: current.held, at: current.observed_ms, lines, release };
}
