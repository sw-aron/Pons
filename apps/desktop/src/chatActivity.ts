// Project only entries already authorized and loaded for this conversation.
// A tool result may mention many projects. Never enumerate them, follow
// paths from tool text, or treat model output as permission to read a log.
import type { ChatEntry } from "./api";
import { callKey } from "./chatTurns.ts";

type Event = Extract<ChatEntry, { kind: "event" }>;
type Result = Extract<ChatEntry, { kind: "tool_result" }>;
type Source = { label: string; url?: string };
type Worker = {
  seq: number; lane: string; model?: string; state: "Running" | "Queued" | "Done" | "Failed" | "Started";
  duration?: number; log?: string;
};
type Info = Record<string, unknown>;
const object = (v: unknown): Info => v && typeof v === "object" && !Array.isArray(v) ? v as Info : {};
const text = (v: unknown) => typeof v === "string" && v.trim() ? v : undefined;

function parsed(result: Result): Info {
  if (!result.truncated && !result.is_error) {
    try { return object(JSON.parse(result.text)); } catch { /* plain text */ }
  }
  return {};
}

export function chatActivity(entries: ChatEntry[], unsentHere: ReadonlySet<number> = new Set()) {
  const updates = new Map<string, Event[]>();
  const workers = new Map<string, Worker>();
  const checks = new Map<string, string>();
  const sources = new Map<string, Source>();
  const results = new Map<string, Result>();
  const unsent = new Set(unsentHere);
  for (const e of entries) {
    if (e.kind === "tool_result") results.set(callKey(e), e);
    if (e.kind === "message_unsent") unsent.add(e.id);
  }
  for (const e of entries) {
    if (e.kind === "user") {
      if (unsent.has(e.seq)) continue;
      e.attachments?.forEach((a, i) => sources.set(`attachment:${e.seq}:${i}`, { label: a.name }));
    }
    if (e.kind === "assistant" || e.kind === "user" || e.kind === "tool_result") {
      for (const match of e.text.matchAll(/https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/(?:pull|issues)\/\d+\b/g)) {
        sources.set(match[0], { label: match[0].slice("https://github.com/".length), url: match[0] });
      }
    }
    if (e.kind === "event") {
      const lane = e.text.match(/^(?:(?:Agent|Fixer) (?:finished|failed) in|Landed|Checks failed in) ([\w.-]+)(?=:|$)/)?.[1];
      const key = lane ? `Lane · ${lane}` : e.source.replaceAll("_", " ").replaceAll(",", " · ");
      const group = updates.get(key) ?? [];
      group.push(e);
      updates.set(key, group);
    }
    if (e.kind !== "tool_call") continue;
    const input = object(e.input);
    const result = results.get(callKey(e));
    const tool = e.name.replace(/^mcp__pons__/, "");
    if (["Read", "Write", "Edit", "MultiEdit", "NotebookEdit", "pons_why"].includes(tool)) {
      const file = text(input.file_path) ?? text(input.path) ?? text(input.notebook_path);
      if (file && result && !result.is_error) sources.set("file:" + file, { label: file });
    }
    if (!result || !tool.startsWith("pons_")) continue;
    const out = parsed(result);
    const lane = text(input.lane);
    const label = text(input.repo) ? `${input.repo} · ${lane}` : lane;
    if (tool === "pons_test" && label) {
      checks.set(label, result.is_error || out.passed === false ? "Failed" : out.passed === true ? "Passed" : "Result recorded");
    }
    if (!lane || !label || result.is_error) continue;
    if (tool === "pons_agent_start") {
      const run = object(out.run ?? out.item ?? out);
      const id = text(run.id);
      const identity = id ? JSON.stringify([label, id]) : `call:${e.seq}`;
      workers.set(identity, {
        seq: e.seq, lane: label, model: text(run.model) ?? text(input.model) ?? text(run.agent) ?? text(input.agent),
        state: out.queued === true ? "Queued" : run.running === true ? "Running"
          : run.exit_code === 0 ? "Done" : typeof run.exit_code === "number" ? "Failed" : "Started",
        duration: typeof run.duration_ms === "number" ? run.duration_ms : undefined,
      });
    } else if (tool === "pons_agent_log") {
      const id = text(out.id);
      const worker = id && workers.get(JSON.stringify([label, id]));
      if (!worker || out.lane !== lane) continue;
      worker.log = text(out.output) ?? text(out.activity);
      if (typeof out.duration_ms === "number") worker.duration = out.duration_ms;
      if (typeof out.exit_code === "number") worker.state = out.exit_code === 0 ? "Done" : "Failed";
    }
  }
  return { updates, workers: [...workers.values()], checks, sources: [...sources.values()] };
}
