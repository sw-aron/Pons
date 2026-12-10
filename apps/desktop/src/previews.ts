// Lane previews: a lane's dev server on its own port (`pons preview`).
// Kept in its own module, with its own browser-preview mock, so the lane and
// repo views only need a one-line hook each.

import { invoke } from "@tauri-apps/api/core";
import { inTauri } from "./api";
import { routeCommand } from "./machineRoute";

export interface Preview {
  repo: string;
  lane: string;
  lane_path: string;
  command: string;
  /** "cmd", "pons.toml" or "package.json". */
  source: string;
  port: number;
  port_env: string;
  url: string;
  pid: number;
  log: string;
  started_at: number;
  running: boolean;
  ready: boolean;
  exit_code: number | null;
  ended_at: number | null;
  secrets: { name: string; version: number }[];
  /** Whether it runs in the sandbox (Settings › Agents). */
  sandboxed?: boolean;
}
export interface PreviewPlan {
  command: string;
  source: string;
  port_env: string;
  ready_path: string | null;
}
export interface PreviewStatus {
  lane: string;
  preview: Preview | null;
  plan: PreviewPlan | null;
  plan_error: string | null;
}
export interface PreviewLog extends Preview {
  output: string;
  truncated: boolean;
}

async function call<T>(command: string, args: Record<string, unknown>): Promise<T> {
  // Previews are this computer's: routeCommand refuses another machine's project.
  if (routeCommand(command, args)) throw new Error("Previews only run on this computer.");
  if (!inTauri) return previewMock(command, args) as Promise<T>;
  return invoke<T>(command, args);
}

export const previewApi = {
  list: (repo: string | null) => call<Preview[]>("previews", { repo }),
  status: (repo: string, lane: string) => call<PreviewStatus>("preview_status", { repo, lane }),
  start: (repo: string, lane: string, command: string | null) => call<Preview>("preview_start", { repo, lane, command }),
  stop: (repo: string, lane: string) => call<Preview>("preview_stop", { repo, lane }),
  logs: (repo: string, lane: string) => call<PreviewLog>("preview_logs", { repo, lane }),
};

/** Only web links go to the browser (open_url refuses anything else too). */
export function isWebUrl(url: string): boolean {
  return /^https?:\/\//.test(url);
}

// ---------- browser preview mock ----------

const now = Math.floor(Date.now() / 1000);
const mockPreviews: Preview[] = [
  {
    repo: "/Users/you/code/demo", lane: "auth-refresh", lane_path: "/Users/you/.pons/lanes/demo/auth-refresh",
    command: "npm run dev -- --port $PORT --strictPort", source: "package.json", port: 4512, port_env: "PORT",
    url: "http://localhost:4512/", pid: 51234, log: "", started_at: now - 840, running: true, ready: true,
    exit_code: null, ended_at: null, secrets: [],
  },
];
const mockLog = (p: Preview) =>
  `> demo@0.1.0 dev\n> vite --port ${p.port} --strictPort\n\n  VITE v5.4.0  ready in 412 ms\n\n  ➜  Local:   http://localhost:${p.port}/\n` +
  `12:01:07 [vite] page reload src/auth/refresh.ts\n`;

async function previewMock(command: string, args: Record<string, unknown>): Promise<unknown> {
  await new Promise((r) => setTimeout(r, command === "preview_start" ? 600 : 80));
  const lane = args.lane as string;
  const find = () => mockPreviews.find((p) => p.lane === lane) ?? null;
  switch (command) {
    case "previews":
      return mockPreviews.filter((p) => !args.repo || p.repo === args.repo);
    case "preview_status":
      return {
        lane,
        preview: find(),
        plan: { command: "npm run dev -- --port $PORT --strictPort", source: "package.json", port_env: "PORT", ready_path: null },
        plan_error: null,
      } satisfies PreviewStatus;
    case "preview_start": {
      const existing = find();
      if (existing?.running) throw new Error(`a preview is already running in lane "${lane}" at ${existing.url}`);
      const port = existing?.port ?? 4300 + Math.floor(Math.random() * 700);
      const p: Preview = {
        ...mockPreviews[0], lane, port, url: `http://localhost:${port}/`, started_at: Math.floor(Date.now() / 1000),
        command: (args.command as string | null) || mockPreviews[0].command, source: args.command ? "cmd" : "package.json",
        running: true, ready: true, exit_code: null, ended_at: null, pid: 50000 + port,
      };
      const i = mockPreviews.findIndex((x) => x.lane === lane);
      if (i >= 0) mockPreviews[i] = p;
      else mockPreviews.unshift(p);
      return p;
    }
    case "preview_stop": {
      const p = find();
      if (!p) throw new Error(`no preview was started in lane "${lane}"`);
      Object.assign(p, { running: false, exit_code: 143, ended_at: Math.floor(Date.now() / 1000) });
      return p;
    }
    case "preview_logs": {
      const p = find();
      if (!p) throw new Error(`no preview was started in lane "${lane}"`);
      return { ...p, output: mockLog(p), truncated: false } satisfies PreviewLog;
    }
    default:
      throw new Error(`mock: unknown preview command ${command}`);
  }
}
