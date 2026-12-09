// Projects on the owner's other computers (L117). Everywhere in the app a
// project is one string: its path here, or, for one on another machine,
// `@machine:<id>:<path there>`. As the two never look alike, anything keyed
// by that string (routes, drafts, collapsed rows, polls) is keyed by machine
// and path. Only api.ts's `call` (and previews.ts) takes one apart, through
// routeCommand, which never lets a command about another machine's project
// run here, where the same path may be a different project.

const PREFIX = "@machine:";

/** The general chat, where a project's path goes; on another machine it's that machine's. */
export const GENERAL = "@general";

/** Whether it's a general chat, this computer's or another's. */
export const isGeneral = (repo: string) => parseRepo(repo).path === GENERAL;

/** A project on another machine. */
export function machineRepo(machine: string, path: string): string {
  return `${PREFIX}${encodeURIComponent(machine)}:${path}`;
}

export const isRemote = (repo: string) => repo.startsWith(PREFIX);

/** The machine (null: this one) and the path there. */
export function parseRepo(repo: string): { machine: string | null; path: string } {
  if (!isRemote(repo)) return { machine: null, path: repo };
  const at = repo.indexOf(":", PREFIX.length);
  const machine = at < 0 ? "" : decodeURIComponent(repo.slice(PREFIX.length, at));
  const path = at < 0 ? "" : repo.slice(at + 1);
  // Never guess: what's left could be taken for a path here.
  if (!machine || !path) throw new Error("Pons lost track of which computer this project is on. Open it again from the sidebar.");
  return { machine, path };
}

export const repoPath = (repo: string) => parseRepo(repo).path;

/** What's known of a computer, for {@link generalProject}. */
export interface KnownMachine {
  id: string;
  name: string;
  this?: boolean;
  repos: { path: string; name: string }[];
}

/**
 * The project a general chat's tool call names, keyed as the app keys
 * projects; undefined when there's nothing to link to. `general` is that
 * chat's key, on this computer or another (L117). The call ran on General's
 * computer, so a plain path or name is that computer's; a reference
 * (`@machine:<id or name>:<path or name there>`, General directing another
 * computer's project) is the computer it names, which may be this one.
 */
export function generalProject(general: string, name: string | undefined, machines: KnownMachine[] | null): string | undefined {
  if (!name || name === GENERAL) return undefined;
  const lower = (s: string) => s.toLowerCase();
  if (isRemote(name)) {
    let named: { machine: string | null; path: string };
    try {
      named = parseRepo(name);
    } catch {
      return undefined;
    }
    const byName = (machines ?? []).filter((m) => lower(m.name) === lower(named.machine!));
    const m = machines?.find((x) => x.id === named.machine) ?? (byName.length === 1 ? byName[0] : undefined);
    if (!m || named.path === GENERAL) return undefined;
    const there = m.repos.find((r) => r.path === named.path) ?? m.repos.find((r) => r.name === named.path);
    const path = there?.path ?? named.path;
    return m.this ? path : machineRepo(m.id, path);
  }
  const { machine } = parseRepo(general);
  if (!machine) return name;
  const there = machines?.find((m) => m.id === machine)?.repos.find((r) => r.path === name || r.name === name);
  return machineRepo(machine, there?.path ?? name);
}

/** The project's folder name (Windows paths too). */
export const repoFolder = (repo: string) => repoPath(repo).replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? "";

type Args = Record<string, unknown>;
export interface Routed {
  machine: string;
  command: "machine_pons" | "machine_op";
  args: Args;
}

const NOT_THERE = "That isn't available yet for a project on another computer.";

const list = (v: unknown) => (Array.isArray(v) ? v : []);

/** The app's commands another machine answers, as its /v1/op names and arguments. */
export const OPS: Record<string, (a: Args) => { name: string; args: Args }> = {
  account_list: () => ({ name: "accounts", args: {} }),
  agent_chat_log: (a) => ({
    name: "agent_chat_log",
    args: { lane: a.lane, since: a.since ?? null, limit: a.limit ?? null, wait_ms: a.waitMs ?? null },
  }),
  agent_log: (a) => ({ name: "agent_log", args: { lane: a.lane } }),
  agent_options: () => ({ name: "agent_options", args: {} }),
  agent_queue: (a) => ({ name: "agent_queue", args: { lane: a.lane, resume: a.resume ?? false } }),
  // The op takes only the text. Dropping the rest silently would be worse than refusing.
  agent_send: (a) => {
    if (list(a.attachments).length) throw new Error("Files can't go to a lane's agent on another computer yet.");
    if (a.model || a.effort) throw new Error("The model can't be changed for a lane's agent on another computer yet.");
    return { name: "agent_send", args: { lane: a.lane, message: a.text } };
  },
  agent_start: (a) => {
    if (a.issue) throw new Error("An agent can't be started from an issue on another computer yet. Ask its chat instead.");
    if (a.withoutSandbox) throw new Error("An agent on another computer can't be started without the sandbox from here.");
    return {
      name: "agent_start",
      args: {
        lane: a.lane, task: a.task, agent: a.agent ?? null, model: a.model ?? null, effort: a.effort ?? null, preset: a.preset ?? null,
        role: a.role ?? null, tier: a.tier ?? null, scope: list(a.scope), exclusive: a.exclusive ?? false,
        queue: a.queue ?? false, continue_on_failure: a.continueOnFailure ?? false,
      },
    };
  },
  agent_stop: (a) => ({ name: "agent_stop", args: { lane: a.lane } }),
  agent_unqueue: (a) => ({ name: "agent_unqueue", args: { lane: a.lane, id: a.id } }),
  land_tested: (a) => {
    if (list(a.allow_secrets).length) throw new Error("Waived findings can't go with checks on another computer yet. Land without checks, or land it there.");
    return { name: "land_tested", args: { lane: a.lane } };
  },
  task_tree: () => ({ name: "tasks", args: {} }),
  test: (a) => ({ name: "test", args: { lane: a.lane } }),
};

/** What a machine answers about itself, so also when asked for its General. */
const OF_THE_MACHINE = new Set(["account_list", "agent_options"]);

/** Whether any string in `value` names another machine's project. */
function mentionsRemote(value: unknown): boolean {
  if (typeof value === "string") return isRemote(value);
  return !!value && typeof value === "object" && Object.values(value).some(mentionsRemote);
}

/** How to run a command about another machine's project; null when it's
 * about this machine. Throws when that machine can't do it: there is no
 * fallback to this one. */
export function routeCommand(command: string, args: Args): Routed | null {
  if (typeof args.repo !== "string" || !isRemote(args.repo)) {
    if (mentionsRemote(args)) throw new Error(NOT_THERE);
    return null;
  }
  const { machine: id, path } = parseRepo(args.repo);
  const machine = id!;
  const { repo: _, ...rest } = args;
  if (mentionsRemote(rest)) throw new Error(NOT_THERE);
  const pons = (request: unknown): Routed => ({ machine, command: "machine_pons", args: { machine, repo: path, request } });
  if (command === "pons") return pons(args.request);
  // That machine records who approved: the signed-in person, whatever is sent.
  if (command === "approve" && args.confirm_human === true) {
    return pons({ method: "approve", params: { lane: args.lane, actor: "human:remote" } });
  }
  const op = Object.hasOwn(OPS, command) ? OPS[command](rest) : null;
  // Its General isn't a project: those ops would be refused there anyway.
  if (!op || (path === GENERAL && !OF_THE_MACHINE.has(command))) throw new Error(NOT_THERE);
  return { machine, command: "machine_op", args: { machine, name: op.name, args: path === GENERAL ? op.args : { repo: path, ...op.args } } };
}
