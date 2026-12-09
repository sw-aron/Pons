// Turn the chat's tool calls into sentences ("Created lane hello-txt") with
// links into the app. Pons tools reply with pretty JSON, cut at 2000 bytes,
// so results are parsed when they're whole and searched when they're not.

import type { Route } from "../App";
import { machineStore } from "../api";
import { GENERAL, isGeneral, isRemote, machineRepo, parseRepo } from "../machineRoute";
import { normalizeTab } from "./RepoView";

export interface ActionLink {
  label: string;
  /** In-app place, or an external URL. */
  route?: Route;
  url?: string;
}

export interface ToolAction {
  /** Short sentence, past tense once done ("Created lane"), present while running. */
  verb: string;
  /** What it acted on, shown after the verb (a lane name, a path). */
  object?: string;
  links: ActionLink[];
  /** A Pons tool (as opposed to Read, Edit, ...). */
  pons: boolean;
}

type Obj = Record<string, unknown>;

const str = (v: unknown): string | undefined => (typeof v === "string" && v ? v : typeof v === "number" ? String(v) : undefined);

function parse(text: string | undefined): Obj | Obj[] | null {
  if (!text) return null;
  try {
    const v = JSON.parse(text) as unknown;
    return v && typeof v === "object" ? (v as Obj | Obj[]) : null;
  } catch {
    return null;
  }
}

/** First `"key": "value"` in (possibly cut-off) JSON text. */
function field(text: string | undefined, key: string): string | undefined {
  const m = text?.match(new RegExp(`"${key}"\\s*:\\s*(?:"((?:[^"\\\\]|\\\\.)*)"|(\\d+))`));
  return m ? (m[1] ?? m[2]) : undefined;
}

const PR_URL = /https:\/\/[^\s"]+\/pull\/(\d+)/g;

function prLinks(text: string | undefined): ActionLink[] {
  const seen = new Set<string>();
  const links: ActionLink[] = [];
  for (const m of (text ?? "").matchAll(PR_URL)) {
    if (seen.has(m[0])) continue;
    seen.add(m[0]);
    links.push({ label: `PR #${m[1]}`, url: m[0] });
  }
  return links;
}

/** `mcp__pons__pons_lane_new` → `pons_lane_new`. */
export function toolName(name: string): string {
  return name.replace(/^mcp__.+?__/, "");
}

function humanize(tool: string): string {
  const words = tool.replace(/^pons_/, "").replace(/_/g, " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/**
 * Describe a call. `done`: it has a result (else it's still running).
 * `result` is the result text when there is one.
 */
export function describeTool(repo: string, rawName: string, input: unknown, result: string | undefined, isError: boolean): ToolAction {
  if (!isGeneral(repo)) return describe(repo, rawName, input, result, isError);
  // The general chat (L112) names the repo on each Pons call; without one
  // there's nothing in the app to link to.
  const named = namedProject(repo, input && typeof input === "object" ? str((input as Obj).repo) : undefined);
  const action = describe(named ?? GENERAL, rawName, input, result, isError);
  return named ? action : { ...action, links: action.links.filter((l) => !l.route) };
}

/** The project a general chat's call names. It's on that chat's computer (L117), whatever the name looks like. */
function namedProject(general: string, name: string | undefined): string | undefined {
  if (!name || name === GENERAL || isRemote(name)) return undefined;
  const { machine } = parseRepo(general);
  if (!machine) return name;
  const there = machineStore.get()?.find((m) => m.id === machine)?.repos.find((r) => r.path === name || r.name === name);
  return machineRepo(machine, there?.path ?? name);
}

function describe(repo: string, rawName: string, input: unknown, result: string | undefined, isError: boolean): ToolAction {
  const tool = toolName(rawName);
  const inp = (input && typeof input === "object" ? input : {}) as Obj;
  const out = isError ? null : parse(result);
  const o = (out && !Array.isArray(out) ? out : {}) as Obj;
  const laneName = str(inp.lane) ?? str(inp.name) ?? str(o.lane) ?? str(o.name) ?? field(result, "lane") ?? field(result, "name");
  const laneLink = (name = laneName): ActionLink[] =>
    name ? [{ label: name, route: { kind: "lane", repo, lane: name } }] : [];
  // Links name the pre-#91 tabs; normalizeTab maps them (cost → Activity › Usage, ...).
  const tab = (t: "landing" | "history" | "issues" | "agents" | "cost", label: string): ActionLink =>
    ({ label, route: { kind: "repo", repo, ...normalizeTab(t) } });
  const a = (verb: string, object?: string, links: ActionLink[] = []): ToolAction => ({ verb, object, links, pons: true });

  if (!tool.startsWith("pons_")) {
    const path = str(inp.file_path) ?? str(inp.notebook_path) ?? str(inp.path);
    switch (tool) {
      case "Read": return { verb: "Read", object: path, links: [], pons: false };
      case "Edit": case "MultiEdit": return { verb: "Edited", object: path, links: [], pons: false };
      case "Write": return { verb: "Wrote", object: path, links: [], pons: false };
      case "NotebookEdit": return { verb: "Edited notebook", object: path, links: [], pons: false };
      case "Glob": return { verb: "Listed files", object: str(inp.pattern), links: [], pons: false };
      case "Grep": return { verb: "Searched for", object: str(inp.pattern), links: [], pons: false };
      case "LS": return { verb: "Listed", object: path, links: [], pons: false };
      case "TodoWrite": return { verb: "Updated the to-do list", links: [], pons: false };
      default: return { verb: tool, links: [], pons: false };
    }
  }

  switch (tool) {
    case "pons_lane_new": {
      const name = str(o.name) ?? field(result, "name") ?? str(inp.name);
      return a("Created lane", undefined, laneLink(name));
    }
    case "pons_lane_rm": return a("Removed lane", str(inp.lane));
    case "pons_lane_describe": return a("Renamed the intent of", undefined, laneLink());
    case "pons_lane_scope": return a("Set the scope of", undefined, laneLink());
    case "pons_lane_clone": return a("Changed lane cloning");
    case "pons_land": {
      const lane = str(inp.lane);
      const landed = !isError && (out ? !("land" in o) || o.land !== null : true);
      const links = [...laneLink(lane), tab("history", "history"), ...prLinks(result)];
      return a(landed ? "Landed" : "Tried to land", undefined, links);
    }
    case "pons_unland": return a("Unlanded", str(inp.lane) ?? str(inp.change), [tab("history", "history")]);
    case "pons_review": return a("Reviewed", undefined, laneLink());
    case "pons_overlaps": return laneName ? a("Checked which lanes overlap", undefined, laneLink()) : a("Checked which lanes overlap");
    case "pons_conflicts": return a(inp.fix === true ? "Started a conflict fixer in" : "Looked at the conflicts in", undefined, laneLink());
    case "pons_test": {
      const passed = o.passed === true ? " (passed)" : o.passed === false ? " (failed)" : "";
      return a(`Ran checks${passed} on`, undefined, laneLink());
    }
    case "pons_sync": return laneName ? a("Synced", undefined, laneLink()) : a("Synced all lanes with trunk");
    case "pons_note": return a(str(inp.text) ? "Left a handoff note on" : "Read the note on", undefined, laneLink());
    case "pons_undo": return a("Undid a step on", undefined, laneLink());
    case "pons_checkpoints": return a("Listed checkpoints of", undefined, laneLink());
    case "pons_status": return laneName ? a("Checked the status of", undefined, laneLink()) : a("Checked the repo's status");
    case "pons_lanes": return a("Listed lanes");
    case "pons_log": return a("Read the landing history", undefined, [tab("history", "history")]);
    case "pons_why": return a("Asked who wrote", str(inp.path));
    case "pons_ask": return a("Asked the history", str(inp.question));
    case "pons_files": return a("Listed files");
    case "pons_scan": return a("Scanned for secrets in", undefined, laneLink());
    case "pons_agent_start": {
      const agent = str(inp.agent) ?? "an agent";
      return a(`Started ${agent} on`, undefined, [...laneLink(), tab("agents", "agents")]);
    }
    case "pons_agent_stop": return a("Stopped the agent on", undefined, laneLink());
    case "pons_agent_log": return a("Read the agent log of", undefined, laneLink());
    case "pons_agents": return a("Listed agents", undefined, [tab("agents", "agents")]);
    case "pons_decision_add": {
      const n = Array.isArray(inp.decisions) ? inp.decisions.length : 1;
      return a(n === 1 ? "Left you a decision" : `Left you ${n} decisions`);
    }
    case "pons_decision_mark": return a("Marked a decision as answered", str(inp.answer));
    case "pons_decision_withdraw": return a("Withdrew a decision");
    case "pons_decisions": return a("Checked the open decisions");
    case "pons_publish": return a("Published landings", undefined, [tab("landing", "landing"), ...prLinks(result)]);
    case "pons_queue_add": return a("Queued for landing", undefined, [...laneLink(str((inp.lanes as unknown[] | undefined)?.[0])), tab("landing", "queue")]);
    case "pons_queue_remove": return a("Took off the queue", undefined, laneLink());
    case "pons_queue_run": return a("Ran the landing queue", undefined, [tab("landing", "landing"), ...prLinks(result)]);
    case "pons_queue_list": return a("Read the landing queue", undefined, [tab("landing", "landing")]);
    case "pons_push": return a("Pushed trunk");
    case "pons_fetch": return a("Fetched from the remote");
    case "pons_cost": return a("Read the cost report", undefined, [tab("cost", "cost")]);
    case "pons_issue_new": {
      const key = str(o.key) ?? field(result, "key");
      const url = str(o.url) ?? field(result, "url");
      return a("Opened issue", key ?? str(inp.title), [tab("issues", "issues"), ...(url ? [{ label: "on GitHub", url }] : [])]);
    }
    case "pons_issue_list": return a("Listed issues", undefined, [tab("issues", "issues")]);
    case "pons_issue_show": return a("Read issue", str(inp.issue), [tab("issues", "issues")]);
    case "pons_issue_comment": return a("Commented on issue", str(inp.issue), [tab("issues", "issues")]);
    case "pons_issue_edit": return a("Edited issue", str(inp.issue), [tab("issues", "issues")]);
    case "pons_issue_close": return a("Closed issue", str(inp.issue), [tab("issues", "issues")]);
    case "pons_issue_reopen": return a("Reopened issue", str(inp.issue), [tab("issues", "issues")]);
    case "pons_issue_sync": return a("Synced issues with GitHub", undefined, [tab("issues", "issues")]);
    default: {
      return a(humanize(tool), undefined, inp.lane ? laneLink(str(inp.lane)) : []);
    }
  }
}
