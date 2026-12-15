# Draft: openai/codex strict-config request (not filed)

Status: **kept for reference only.** Decision 37 (2026-12-14): the owner
chose not to post this on openai/codex, publicly or privately. Pons carries on
with the fail-closed workaround in `codex-orchestrator.md` (decision 36). Do
not file it without a new decision from the owner.

This is the last draft, updated after the real-machine checks (F10–F12). Use
it as a summary of where `codex app-server` falls short of Claude Code's
`--strict-mcp-config` for Pons.

---

**Title:** app-server: a strict mode that inherits no MCP servers, hooks,
notify or other user/project config (like Claude Code's `--strict-mcp-config`)

## What we want

A way to start `codex app-server` so that a thread uses only what the client
passes in:

- **MCP servers:** only the ones the client lists. No servers from user,
  project or system config, no plugin servers, and no built-in app servers
  (`codex_apps`).
- **Programs and exports:** no `notify` program, no hooks (inline or
  `hooks.json`), no telemetry or OTEL exporters, no remote control, and no
  other setting from the user's config that runs a program or sends data out.
- **Kept as normal:** sign-in, history and model access stay in the usual
  `CODEX_HOME`, with the user's existing ChatGPT sign-in.

## Why

We build a tool that runs Codex as an orchestrator. It may only call our own
MCP server, which checks every tool call against our policy; anything else
bypasses that check. We can't use a separate `CODEX_HOME`: users want to keep
their sign-in, and we don't want to copy credentials.

## What we found (codex-cli 0.159.2, macOS)

- **MCP servers merge.** `thread/start.config = {"mcp_servers": {"ours":
  {...}}}` merges with inherited servers: user, plugin and `codex_apps`
  servers still start. The same happens with `-c mcp_servers={...}`.
  `-c 'mcp_servers={}'` leaves the inherited servers in place.
- **No way to ignore user config on app-server.** `app-server
  --ignore-user-config` and `--ignore-project-config` are rejected (exit 2),
  although `exec` has `--ignore-user-config`. `codex -p NAME app-server` gives
  "--profile only applies to runtime commands". `--strict-config` checks key
  names, not what's active.
- **`notify` runs inside the client's threads.** The user's `notify` program
  ran at the end of our thread's turn, as a child of our app-server, outside
  the sandbox the thread was given, and it received the turn's text.
- **Remote control can't be turned off in config.** It isn't a config key,
  and `features.remote_control = false` is ignored because the feature is
  marked Removed. The only off switch we found is an internal environment
  variable.
- **Code mode runs outside the native sandbox.** The code-mode host (Stable,
  on by default) runs model-written code in a separate process that isn't in
  the thread's read-only, no-network sandbox. Turning the host off makes every
  tool call fail for models whose metadata is code-mode-only. We had to put
  our server in `features.code_mode.direct_only_tool_namespaces` to make our
  tools reachable again.
- **MCP approval and timeout defaults clash with client-side approval.**
  - With `approvalPolicy: "never"`, every MCP tool call fails ("requires
    approval, but approval policy is never") unless the server entry sets
    `default_tools_approval_mode = "approve"`.
  - The default `tools/call` timeout of 300 s is shorter than a human
    approval step on the client side. After a timeout the model retries while
    the first call is still pending.
- **Request-map ordering.** In the `config` map, dotted keys
  (`"mcp_servers.x.enabled": false`) next to an `mcp_servers` table key apply
  in an unstable order, so a server we disabled sometimes started anyway. This
  looks like a bug in itself. A nested map works.
- **Status listing.** With project trust set in the request map, a project
  server started, but `mcpServerStatus/list` for that thread didn't list it.

## Our workaround, and why it isn't enough

Before every `thread/start` and `thread/resume` we read `config/read` and send
one nested map. It:

- switches off every reported server
- turns off apps, plugins, hooks, notify, telemetry and the code-mode host
- routes our server directly, with auto-approval and a long timeout
- marks the project untrusted
- sets the remote-control environment variable

Then we check the effective config and the MCP startup events, and refuse the
thread if anything else is active. It works in our tests, but:

1. It's an enumerate-and-disable list. A server or setting added between
   `config/read` and `thread/start`, or a new built-in in a later version,
   gets through. We only fail closed if we happen to check that exact
   setting.
2. Managed config (cloud, MDM) sits above session flags and can't be
   overridden.
3. A cold `thread/resume` rebuilds config from the files plus that resume's
   own map, so the whole map must be re-sent on every resume and fork.
4. Several of the controls depend on undocumented behaviour (the
   remote-control environment variable, the direct-only namespaces) that may
   change.

## Proposed interface

Either one, applied before any MCP connection, hook or notify program starts:

- **An app-server flag:** `codex app-server --strict-config-isolation` (or
  `--strict-mcp-config`) with `--mcp-config <file>` or `-c mcp_servers=...`.
  For every thread in the process, including resume and fork:
  - only those MCP servers start
  - no hooks, notify, telemetry exporters or remote control
  - no user, project or plugin layers beyond auth, history and model access
- **Or a field on `thread/start`, `thread/resume` and `thread/fork`:**
  `"strict": true` with `"mcpServers": {...}`, saved with the thread so a
  resume keeps it.

Expected behaviour:

- Nothing from user, project, system or plugin config runs or exports in
  strict threads.
- Auth, history and model settings still come from the normal `CODEX_HOME`.
- If managed config requires a server or hook, startup fails with a clear
  error instead of quietly adding it.
- `config/read` and `mcpServerStatus/list` show the strict set.
- In strict mode, tool calls work without the code-mode host, or the host
  runs inside the thread's sandbox.

A process-wide flag would also help clients that start `codex exec` for
sub-agents, which have the same problem.
