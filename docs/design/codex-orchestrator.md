# Codex as the main chat orchestrator (L155)

Design only. Examined on 2026-12-14 against `/opt/homebrew/bin/codex`,
`codex-cli 0.159.2`. No model turn, server, login or logout was started.

**Yes, with an app-server adapter. It is not a CLI flag change.** The installed
protocol has live steering, durable threads, approval callbacks, questions,
transcript events and token usage. The main release gate is preserving Pons's
tool and filesystem restrictions. The inspected output does not establish an
app-server equivalent of Claude Code's `--strict-mcp-config`. Pons's own check
of every Pons tool call also needs work: outside its opt-in macOS sandbox,
most of the chat's tool policy is Claude Code's rules, which Codex does not
read.

Recommend a small, opt-in release for repo main chats. Use app-server, Ask
mode, and lane agents for edits. Keep Claude Code as the default. Do not enable
Codex until the isolation gates below are met. General, Auto/Full, direct lane
edits and background command controls follow separately. These are proposals,
not owner decisions already made.

## Evidence and limits

The raw output is in [the evidence directory](../../.pons-private/codex-cli/README.md).
It includes stdout, stderr, the default JSON schemas, schemas with
`--experimental`, generated TypeScript, and SHA-256 hashes. These are private
lane artifacts, retained with the lane archive, not files shipped in git.
The links below resolve in this lane. The filenames and type names also let a
reviewer regenerate the evidence with the installed version.

Only CLI help, version and generated schemas were used to assess Codex.
“Supported” means the interface exists, not that its runtime behavior was
tested. A schema cannot establish config merge rules, approval frequency,
sandbox enforcement, or crash delivery guarantees. Those limits matter here.

| Ref | Captured evidence |
|---|---|
| H1 | [Version](../../.pons-private/codex-cli/version.txt) and [top-level help](../../.pons-private/codex-cli/help.txt). |
| H2 | [`exec` help](../../.pons-private/codex-cli/exec-help.txt) and [`exec resume` help](../../.pons-private/codex-cli/exec-resume-help.txt). |
| H3 | [`app-server` help](../../.pons-private/codex-cli/app-server-help.txt), [schema generator help](../../.pons-private/codex-cli/generate-json-schema-help.txt), [TS generator help](../../.pons-private/codex-cli/generate-ts-help.txt). |
| H4 | [`mcp` help](../../.pons-private/codex-cli/mcp-help.txt) and [`mcp-server` output](../../.pons-private/codex-cli/mcp-server-help.txt). |
| S1 | Default [client requests](../../.pons-private/codex-cli/schema/ClientRequest.json), [server requests](../../.pons-private/codex-cli/schema/ServerRequest.json), and [notifications](../../.pons-private/codex-cli/schema/ServerNotification.json). These establish the method names. |
| S2 | [ThreadStartParams](../../.pons-private/codex-cli/ts/v2/ThreadStartParams.ts), [ThreadStartResponse](../../.pons-private/codex-cli/ts/v2/ThreadStartResponse.ts), [ThreadResumeParams](../../.pons-private/codex-cli/ts/v2/ThreadResumeParams.ts), [ThreadResumeResponse](../../.pons-private/codex-cli/ts/v2/ThreadResumeResponse.ts). |
| S3 | [TurnStartParams](../../.pons-private/codex-cli/ts/v2/TurnStartParams.ts), [TurnSteerParams](../../.pons-private/codex-cli/ts/v2/TurnSteerParams.ts), [TurnSteerResponse](../../.pons-private/codex-cli/ts/v2/TurnSteerResponse.ts), [TurnInterruptParams](../../.pons-private/codex-cli/ts/v2/TurnInterruptParams.ts). |
| S4 | [CommandExecutionRequestApprovalParams](../../.pons-private/codex-cli/ts/v2/CommandExecutionRequestApprovalParams.ts), [command decisions](../../.pons-private/codex-cli/ts/v2/CommandExecutionApprovalDecision.ts), [FileChangeRequestApprovalParams](../../.pons-private/codex-cli/ts/v2/FileChangeRequestApprovalParams.ts), [file decisions](../../.pons-private/codex-cli/ts/v2/FileChangeApprovalDecision.ts), [PermissionsRequestApprovalResponse](../../.pons-private/codex-cli/ts/v2/PermissionsRequestApprovalResponse.ts). |
| S5 | [ToolRequestUserInputParams](../../.pons-private/codex-cli/ts/v2/ToolRequestUserInputParams.ts), [question](../../.pons-private/codex-cli/ts/v2/ToolRequestUserInputQuestion.ts), [answer](../../.pons-private/codex-cli/ts/v2/ToolRequestUserInputResponse.ts), [MCP elicitation](../../.pons-private/codex-cli/ts/v2/McpServerElicitationRequestParams.ts). |
| S6 | [AskForApproval](../../.pons-private/codex-cli/ts/v2/AskForApproval.ts), [ApprovalsReviewer](../../.pons-private/codex-cli/ts/v2/ApprovalsReviewer.ts), [SandboxPolicy](../../.pons-private/codex-cli/ts/v2/SandboxPolicy.ts), [Config](../../.pons-private/codex-cli/ts/v2/Config.ts), [ConfigReadParams](../../.pons-private/codex-cli/ts/v2/ConfigReadParams.ts). |
| S7 | [ThreadTokenUsage](../../.pons-private/codex-cli/ts/v2/ThreadTokenUsage.ts), [TokenUsageBreakdown](../../.pons-private/codex-cli/ts/v2/TokenUsageBreakdown.ts), [usage notification](../../.pons-private/codex-cli/ts/v2/ThreadTokenUsageUpdatedNotification.ts), [RateLimitSnapshot](../../.pons-private/codex-cli/ts/v2/RateLimitSnapshot.ts), [RateLimitWindow](../../.pons-private/codex-cli/ts/v2/RateLimitWindow.ts). |
| S8 | [ThreadItem](../../.pons-private/codex-cli/ts/v2/ThreadItem.ts), [UserInput](../../.pons-private/codex-cli/ts/v2/UserInput.ts), [TurnSettingsUpdateParams](../../.pons-private/codex-cli/ts/v2/TurnSettingsUpdateParams.ts). |
| S9 | [Experimental requests](../../.pons-private/codex-cli/schema-experimental/ClientRequest.json), [ThreadBackgroundTerminal](../../.pons-private/codex-cli/ts/v2/ThreadBackgroundTerminal.ts), [list response](../../.pons-private/codex-cli/ts/v2/ThreadBackgroundTerminalsListResponse.ts), [terminate params](../../.pons-private/codex-cli/ts/v2/ThreadBackgroundTerminalsTerminateParams.ts), [terminate response](../../.pons-private/codex-cli/ts/v2/ThreadBackgroundTerminalsTerminateResponse.ts). |
| S10 | [InitializeParams](../../.pons-private/codex-cli/ts/InitializeParams.ts), [capabilities](../../.pons-private/codex-cli/ts/InitializeCapabilities.ts), [InitializeResponse](../../.pons-private/codex-cli/ts/InitializeResponse.ts). |
| S11 | [Account](../../.pons-private/codex-cli/ts/v2/Account.ts) (`apiKey`, `chatgpt` or `amazonBedrock`), [DynamicToolSpec](../../.pons-private/codex-cli/ts/v2/DynamicToolSpec.ts), [DynamicToolCallParams](../../.pons-private/codex-cli/ts/v2/DynamicToolCallParams.ts). |
| H5 | [`sandbox` help](../../.pons-private/codex-cli/sandbox-help.txt), added by the review: runs a command under Codex's sandbox with no model; `--allow-unix-socket` must be given to allow AF_UNIX connections. |

The TS files are the experimental superset. Comparison with the default
schemas matters: `turn/settings/update`, `thread/backgroundTerminals/*`,
`runtimeWorkspaceRoots` and named `permissions` overrides need experimental
support. Start/resume, start/steer/interrupt, developer instructions, approval
callbacks and usage exist in the default output. Question types still say
“EXPERIMENTAL” in their comments even though the default output includes them.
The app-server command itself is labelled experimental. Pin the supported
protocol contract; do not infer compatibility from the command name alone.

## What Pons does today

Read alongside [Pons chat](../SPEC.md#pons-chat-m8),
[live turns and approvals](../SPEC.md#live-turns-and-approvals-68),
[approval modes](../SPEC.md#approval-modes-144), and
[agent settings](../SPEC.md#agent-settings-90).

| Code | Dependency on Claude Code |
|---|---|
| [chat.rs](../../crates/pons-api/src/chat.rs): `claude_args`, `claude_settings`, `spawn_turn` | Builds permission rules, appends the prompt, sets the session UUID, supplies only Pons MCP, and starts the CLI. |
| [chat/live.rs](../../crates/pons-api/src/chat/live.rs) | Keeps stdin open through a FIFO. Replayed user UUIDs acknowledge input. `result` ends a turn. Control requests interrupt turns and stop background tasks. Raw logs and the live process survive the runner. |
| `chat.rs`: `StreamParser`, `finish_in`, `context_limit` | Reads Claude `system`, `assistant`, `user` and `result` events. Tracks tools, successful lane creation, context and costs. The fallback context window is Claude-specific. |
| [chat/approvals.rs](../../crates/pons-api/src/chat/approvals.rs) | Policy and cards are reusable. `pons_permission_prompt`, tool names and question replies use Claude shapes. `door_check` enforces the run's full Pons policy, but only when `pons mcp` serves a door ([`door::served`](../../crates/pons-api/src/door.rs), checked in [`apps/cli/src/mcp.rs`](../../apps/cli/src/mcp.rs)). Without a door, `pons mcp` applies only `owner_only_refusal` and `ask_owner_first`; the rest of the chat's tool policy (self-control, prompt and General tools denied, Ask cards) is Claude Code's `--settings` rules plus its permission-prompt tool. Codex has neither. |
| [sandbox.rs](../../crates/pons-api/src/sandbox.rs), [door.rs](../../crates/pons-api/src/door.rs) | Pons's outer sandbox is macOS-only (`confine::SUPPORTED`) and off unless the owner turns it on. A door exists only inside it. It is a deny list, not a lane-only allow list: a chat can also change files that are not Pons's, a main checkout, settings or installed programs. In `CODEX_HOME` it protects only `config.toml`, `AGENTS.md`, `AGENTS.override.md`, `hooks.json`, `prompts` and `rules`, not skills, plugins or `-p` profile files. |
| [chat/events.rs](../../crates/pons-api/src/chat/events.rs) | Queue and loop limits are reusable. Self-event suppression depends on normalized tool names, paths and call lifetimes. |
| [chat/shell.rs](../../crates/pons-api/src/chat/shell.rs) | `!` commands belong to the person. They use Pons processes and append output to the next message. They are independent of the model backend. |
| [agents.rs](../../crates/pons-api/src/agents.rs): `approval_flags`, `codex_mcp_args`, `parse_usage`, `render_lines` | Lane Codex runs use `exec --json`. Ask uses `--sandbox workspace-write`; Auto uses `--approve-for-me`; Full bypasses approvals and Codex's sandbox. Codex goes inside Pons's sandbox only in Full, because one sandbox does not start inside the other (`agent_start_with`). So Ask/Auto Codex lanes have no door and get no Pons MCP arguments at all. In Full, MCP overrides replace only `pons.command` and `pons.args`, not other servers. The API-billing guard strips only `ANTHROPIC_*` variables. Usage is tokens only. Follow-ups are explicitly Claude-only. |

Lane rendering handles Codex `item.started`, `item.completed` and
`turn.completed` JSONL. App-server uses slash-separated JSON-RPC methods and
camelCase fields. Reuse the usage conventions and transcript model, not the
lane parser as an app-server parser. Cached input is already part of Codex
input; the lane parser subtracts it before recording uncached input.

## Findings

| Need | Verdict | Interface, evidence, and cost |
|---|---|---|
| Live input during a turn | **Supported by app-server.** | Launch `codex app-server --listen stdio://`. Initialize the connection, then use `thread/start`, `turn/start`, `turn/steer` and `turn/interrupt`. Steering needs `threadId`, `input`, and `expectedTurnId`; it returns `turnId`. A stale turn precondition fails. H3, S1–S3, S10. |
| Pons's “next step” and Unsend | **Workaround.** | Hold messages in Pons until a top-level `item/completed` boundary. Correlate delivery with `clientUserMessageId` and the user item's `clientId`. Stop offering Unsend once delivery starts. There is no Claude replay event. The schemas do not promise exactly-once delivery after a lost reply. S3, S8. |
| Queued input must not steer | **Constraint.** | `turn/start` is not only "start": its `turnTrigger` and `serviceTierForTurn` comments describe a request that "steers an already-active turn". A queued message sent with `turn/start` while a turn is active, or after a reconnect while one may be, can be injected into it. Send `turn/start` only when Pons knows no turn is active (its own completion record, or `thread/read`/`thread/status/changed` after reconnect). S3, S1. |
| One `exec` per turn | **Workaround, not recommended.** | `codex exec --json -`, then `codex exec resume --json <UUID> -`. Stdin supplies a prompt, not a documented live JSON-RPC input stream. Messages wait for the next process. There is no advertised permission-prompt callback flag. H2. |
| Codex as an MCP server | **Not available in 0.159.2.** | `mcp-server` is not in the top-level command list. `codex mcp-server --help` printed top-level help (the word was taken as the prompt argument). `codex mcp` manages external servers. Do not build against a remembered older interface. H1, H4. |
| Start with a known session id | **Workaround.** | `thread/start` has no caller-selected thread id. The response has `thread.id`; `thread/started` also reports the thread. Persist it before sending the first turn. Pons keeps its own session number independently. `exec` help also has no new-session-id option. S1–S2, H2. |
| Resume after restart | **Supported for saved threads; recovery needs work.** | `thread/resume {threadId}` loads from disk, or rejoins an already-running thread in that server. Keep `ephemeral` false. Keep the same Codex home and access to its stored history. Use `thread/read`, `thread/turns/list` and `thread/items/list` to reconcile. A dead server's in-flight turn is not promised to continue. S1–S2. |
| End, reset and archive | **Supported with Pons orchestration.** | Pons still sends its settle prompt, stores the summary, archives local files, and starts a new numbered session. `thread/archive {threadId}` archives Codex's thread; `thread/unarchive` exists. Reset omits settling. `thread/delete` is a separate destructive action, not the reset operation. S1. |
| Exec and patch approvals | **Supported, with different coverage.** | Server requests are `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, and `item/permissions/requestApproval`. Answer their JSON-RPC request ids. Exec and file decisions include `accept`, `acceptForSession`, `decline`, `cancel`. Not every sandboxed command or edit is promised to ask. Requests can carry `additionalPermissions`, `networkApprovalContext`, execpolicy/network amendments or a file `grantRoot`; `item/permissions/requestApproval` asks for a wider permission profile. Accepting those widens what the model can do, so they are escalations, not ordinary Ask cards. The schema does not say whether an accepted ordinary command runs inside or outside the sandbox. The default schema also has legacy `execCommandApproval` and `applyPatchApproval` requests. S1, S4, S6. |
| Unexpected server requests | **Constraint.** | Default server requests also include `item/tool/call`, `account/chatgptAuthTokens/refresh` and the legacy approvals above (`attestation/generate` and `currentTime/read` are experimental-only). Answer every request Pons does not support with a JSON-RPC error or `decline`; never leave it waiting and never accept by default. Pons calls only an allowlist of client methods; never `config/value/write`, `config/batchWrite`, plugin, marketplace, skills, login or logout methods, which change the owner's Codex setup. S1. |
| “Always allow” | **Workaround.** | Keep Pons's session-scoped tool grants at the Pons door. For native commands, expose only a scope Pons can explain. `acceptForSession` and execpolicy/network amendments exist, but are not equivalent to Pons's tool-name list. Do not write global Codex rules to implement this button. File `grantRoot` explicitly says its behavior is unclear. S4; `approvals::close`. |
| AskUserQuestion-style cards | **Supported interface, partial parity.** | `item/tool/requestUserInput` carries question ids, options, `isOther`, `isSecret` and `isBlocking`. Respond with `answers` keyed by question id, each containing an answer array. No Claude `updatedInput` wrapper. No `multiSelect` field. Handle nonblocking requests and `serverRequest/resolved`; do not invent an answer on expiry. Availability in every model/mode is not established. S1, S5. |
| Approval for every MCP tool call | **Workaround through Pons; needs new code.** | The schema has `mcpServer/elicitation/request`, but no generic callback guaranteed before every ordinary MCP call. Elicitation supports forms, URLs and verification; it is not a replacement for Pons policy. Pons's `pons mcp` must apply the chat's whole policy to every call. Today that happens only through a door, which needs Pons's macOS sandbox, and Codex's own sandbox cannot run inside it. So either Codex runs inside Pons's sandbox with Codex's sandbox off, or `pons mcp` gets a door-less enforcement path for Codex chats. Owner decision 5. An experimental alternative is to serve Pons tools as `dynamicTools` answered by the adapter (`item/tool/call`), which puts the check in Pons's process; it does not remove inherited servers. S1, S5–S6, S11; `approvals.rs`, `mcp.rs`. |
| Only Pons MCP, no inherited servers | **Blocker to claiming parity today.** | `-c` overrides config values. It does not document whole-table replacement. `thread/start` and `thread/resume` also take a `config` map (default schema); its merge semantics are equally undocumented. `--strict-config` rejects unknown fields, not extra servers. `exec --ignore-user-config` preserves auth in `CODEX_HOME`, but app-server help does not advertise it. The lane's `mcp_servers.pons.*` overrides are insufficient. `mcpServer/startupStatus/updated` shows servers start with the thread. H2–H3, S2, S6. See isolation below. |
| Main checkout read-only; lane writes only | **Workaround, release gate.** | `SandboxPolicy.workspaceWrite` has `writableRoots`, `networkAccess`, `excludeTmpdirEnvVar`, `excludeSlashTmp`; it is in the default schema only as `turn/start.sandboxPolicy` (thread start/resume take only a `SandboxMode` name). CLI `--add-dir` adds writes alongside the primary workspace, so repo-root cwd plus `--add-dir <lanes>` is not enough. Experimental runtime roots and permission profiles may help, but schemas do not prove deny precedence or enforcement. Pons's outer sandbox does not give lane-only writes either (see `sandbox.rs` above). The first release avoids the problem with Codex's `readOnly` policy: no native writes anywhere. `codex sandbox` (H5) can check that policy and AF_UNIX blocking (no `pons` CLI to `ponsd`) without a model turn. `externalSandbox` (default schema) is the policy for running inside Pons's sandbox. H1–H2, H5, S2–S3, S6. |
| Orchestrator prompt | **Supported.** | Render the common prompt into `thread/start.developerInstructions` and supply it again on resume. `baseInstructions` also exists, but replacing Codex's base instructions is unnecessary. Replace Claude-specific Bash, TaskStop and tool-name paragraphs with backend capabilities. Preserve repo instructions; the start response names `instructionSources`. S2. |
| Transcript and status | **Supported.** | Normalize `turn/started`, `turn/completed`, `item/started`, `item/completed` and assistant/output deltas. `ThreadItem` includes tool arguments, results, errors, file changes and commands. Store native ids with Pons ids. Unknown events remain in private raw logs. S1, S8. |
| Tokens per turn | **Supported counters; aggregation needed.** | `thread/tokenUsage/updated` has `threadId`, `turnId`, and `tokenUsage {total,last,modelContextWindow}`. Breakdown includes input, cached input, cache-write input, output, reasoning output and total. Difference cumulative totals across a turn; do not sum repeated snapshots. Do not count cached input or reasoning output twice. S7. |
| Context meter | **Workaround.** | Use the reported nullable window and latest input usage as an explicitly approximate fill. `last` and cumulative `total` are not documented as an exact current-context gauge. Never use lifetime tokens as fill or Claude's default window. Missing window means “unavailable”. Refresh after compaction. S7, `thread/compacted` in S1. |
| Dollar cost with ChatGPT login | **Supported as tokens only.** | There is no per-turn dollar-cost field in this usage contract. Show “ChatGPT subscription · N tokens”, not `$0` or a fabricated API estimate. Store cost as unknown; make aggregate coverage explicit. Rate-limit credits are not a turn's dollar price. S7; existing Codex lane usage. |
| Rate limits | **Supported.** | `account/rateLimits/read` and `account/rateLimits/updated`; snapshots have primary/secondary windows, used percentage, reset time, plan and optional credits. Show unavailable when null. Keep account quota separate from a thread's context meter. S1, S7. |
| Background tasks and Stop | **Workaround with experimental support.** | `thread/backgroundTerminals/list` is paginated; entries have item/process ids and command/cwd. `terminate {threadId,processId}` returns `terminated`; `clean` is also available. These methods are absent from the default schema. No advertised equivalent of Claude's 30 s auto-background hook or exact task-notification/wake semantics. S9. |
| Images and attachments | **Supported for images; workaround for files.** | `UserInput` supports `localImage {path}` and `image {url}` or `{fileId}`. H2 also has `--image` on start and resume. Keep Pons's copied attachment storage. Pass other file paths in text with read access; no generic arbitrary-file turn-input variant is shown. S8. |
| Change model or effort mid-chat | **Supported between turns.** | `turn/start.model` and `.effort` override subsequent turns too. `model/list` supplies choices. Mid-active-turn `turn/settings/update` is experimental, applies only to that turn, and leaves captured steps unchanged. Defer it; apply picker changes to the next turn. S1, S3, S8–S9. |
| Briefing | **Supported by Pons.** | Keep `next_turn_briefing`, `briefing`, session summaries and settle prompts. Deliver a fresh session's briefing before its first user input. Resume does not repeat the first-session briefing. No transcript conversion between vendors is required. S3; `chat.rs`. |
| Detached `pons chat worker` | **Workaround.** | The worker can own app-server stdin/stdout and respond to RPC. Reuse `runner.lock` to prevent two owners. A plain pipe cannot be reattached after its owning process dies. A surviving worker or explicit interrupted-turn recovery is required; `exec` is not an equivalent fallback. H3, S2; `ensure_local_runner`. |
| Windows | **Protocol support; Pons runtime deferred.** | Initialize reports Windows; schemas expose `windowsSandbox/readiness` and `windowsSandbox/setupStart`. This does not validate Pons spawning, auth, sandbox or recovery there. Use `pons-platform` for processes, private files and transport. Keep the current explicit runtime refusal in the first release; build/test portability remains required. S1, S10; SPEC Windows. |

### Approval modes

Do not copy the lane flags blindly. Lane Ask currently means sandbox failures,
not a person answering a live callback. App-server can have a real Ask path.

| Pons mode | Proposed app-server mapping | Limit |
|---|---|---|
| Ask (first release, recommended) | `sandboxPolicy: {type: "readOnly", networkAccess: false}`, `approvalPolicy: "never"`. No native approval cards; Pons tool calls get Pons's cards at `pons mcp`. | Native commands can read but not write or reach the network, so there is nothing native to approve; a refused write fails back to the model. Owner decision 6. Needs the H5 check that the policy holds. |
| Ask (with native cards) | `approvalPolicy: "untrusted"` (or `granular` with `sandbox_approval` and `request_permissions` false), `approvalsReviewer: "user"`; the same read-only sandbox. | The enum exists in S6 even though top-level CLI help lists only `on-request` and `never`. Verify accepted policy against `configRequirements/read`. Trusted commands can still run without a callback. Pons must decline every escalation (additional permissions, network, amendments, `grantRoot`, permission requests) whatever the owner clicks, because accepting one lifts the hard restriction. |
| Auto | Candidate: `approvalPolicy: "on-request"`, `approvalsReviewer: "auto_review"`; keep the same sandbox and Pons enforcement. | S6 describes automatic review, not guaranteed escalation to a human on rejection. Pons MCP calls that need a card still ask at `pons mcp`. Do not label this Claude-equivalent Auto. Defer initially. |
| Full | Candidate: Codex inside Pons's sandbox (door enforced) with `sandboxPolicy: {type: "externalSandbox"}` and `approvalPolicy: "never"`, as lane Full does today. | `never` is not “allow all”: denied execution may just fail. `dangerFullAccess` and the lane bypass flag remove Codex confinement and must never run outside Pons's sandbox. Pons's sandbox protects Pons state and main checkouts but not the owner's other files. macOS-only. Defer initially. |

Native approval requests need correlation by connection generation, JSON-RPC
id, thread, turn and item. Exec `approvalId` can distinguish several requests
for one item. Store a Pons card id separately. Never hold the chat lock while
waiting for an answer. Late answers, resolved requests, stop, reset and a dead
connection must close the waiter without granting a later request.

Questions always belong to the owner. No mode or “always” rule answers them.
Keep question ids internally, even if the existing UI displays question text.
Do not expose `isSecret` answers in ordinary transcript or raw logs; use the
existing secrets flow or refuse that question form until supported. Ordinary
decision cards through Pons remain the fallback for durable owner choices.

### Isolation is the gating work

“Pons tools only” means only Pons as the external MCP server. It does not mean
that Codex has no built-in tools. Claude currently also has read/edit tools
and can ask about Bash. Each native Codex tool needs a deliberate policy.

Decision 27 / L146, named in the issue, is a dependency. The project's saved
card asks whether lane agents should stop inheriting all CLI MCP servers. It
is **dismissed**, with no selected answer. This is not a decision to preserve
inheritance or a settled isolation implementation. See the private
[decision snapshot](../../.pons-private/project-decisions.json). The present
lane override in `agents.rs` does not exclude other MCP servers.

Before enabling the adapter, establish all of these:

1. Build an effective config with only the Pons MCP connection. Do not mutate
   `~/.codex/config.toml`. `config/read {includeLayers:true,cwd}` and
   `mcpServerStatus/list` can audit config and tools, but detecting an unwanted
   server after it starts is too late. Config isolation must precede startup.
2. Resolve the missing app-server ignore-user-config contract. A whole
   `mcp_servers` override is only a candidate until replacement semantics are
   established. Enumerating and disabling known names can miss project or
   plugin servers. `disabledPluginIds` is especially insufficient: S2 says
   it does not yet filter plugin capabilities.
3. If a separate Pons-managed `CODEX_HOME` is chosen, establish a supported
   authentication path. It may require the owner's separate sign-in. Do not
   copy token stores or change the user's home as an implicit workaround.
   Exec's auth-preserving `--ignore-user-config` cannot be assumed to work on
   app-server. No sign-in is part of this design pass. Check
   `InitializeResponse.codexHome` is the home Pons chose, and `account/read`
   is `chatgpt`, before the first turn. The existing API-billing guard strips
   only `ANTHROPIC_*` variables; Codex needs its own (refuse an `apiKey`
   account unless API billing is allowed). S10, S11.
4. Keep main checkouts and Pons state read-only to model tools. The first
   release uses Codex's `readOnly` sandbox with no network and delegates all
   edits to lane agents. Verify with `codex sandbox` (H5, no model) that a
   command can neither write the repo, the lanes or `~/.pons` nor connect to
   `ponsd`'s socket. Later direct edits need lane-only roots, symlink/path
   handling, temp-write policy and protection for Pons's control files. An
   approval must not let the model lift these hard restrictions: Pons
   declines escalation requests itself, whatever the mode.
5. Enforce the chat's whole Pons policy in `pons mcp`, with `PONS_ACTOR`,
   `PONS_THREAD` and `PONS_CHAT` set by Pons. MCP tools run outside the
   model's shell sandbox, so this check is the only one before side effects.
   Today `door_check` runs only behind a door, i.e. only in Pons's macOS
   sandbox, which Codex's own sandbox cannot run in; without it Claude's
   `--settings` rules do most of the work, and Codex has no equivalent. Either
   run Codex inside Pons's sandbox or add door-less enforcement for Codex
   chats (owner decision 5). Preserve protected-path and secret approvals,
   owner-only tools, self-control refusals and General's watched-repo rules.
6. Audit inherited hooks, plugins, skills, apps, web search, browser and
   computer use, and native subagents as well as MCP config (`hooks/list`,
   `skills/list`, `plugin/installed`, `app/list` exist in the default schema).
   A prompt is not enforcement. Do not allow native subagents to bypass
   Pons's lane, task and depth rules. The generated config schema accepts
   extra keys; that is not evidence for an invented tool-disable key. If the
   restriction cannot be established, refuse startup. If Codex ever runs in
   Pons's sandbox, first extend its `CODEX_HOME` protection to skills,
   plugins and profile files.
7. A repo's own project config layer (`config/read` with `cwd`) is input
   from whoever can commit to the repo. It must not add MCP servers, hooks or
   tools to the orchestrator.

A fake CLI can test that Pons builds and rejects the right configuration. It
cannot prove that real Codex enforces it. The `codex sandbox` checks in gate
4 use the real binary but no model; they are a manual pre-release check (the
test guard rightly refuses the real CLI), recorded with the version checked.
Missing vendor semantics remain a release gate, even when every fake test
passes. This design does not propose
weakening the existing restrictions to get a green test.

## Recommended architecture

Introduce a `ChatBackend` enum with Claude and Codex implementations. Keep the
interface small: capabilities, start/resume, start turn, steer, interrupt,
answer request, close, and normalize an event. Return a `TurnOutcome` with
answer, error, usage and native ids. Optional capabilities include background
stop and active-turn settings. Avoid a general provider framework for two
backends.

Keep the queue, transcript sequence, Unsend policy, session archive, briefing,
event batching, failure alerts, decisions, attachment storage and owner shell
commands in Pons. Keep approval policy and card persistence shared. Separate
the policy decision from the provider's wire response.

Move Claude launch arguments, settings, stream parser, FIFO/replay protocol,
task controls and cumulative-cost subtraction behind its adapter. Leave its
working recovery path intact. Codex gets a separate JSON-RPC client and event
normalizer. Do not feed app-server JSON into `StreamParser` or `parse_usage`.
`finish_in` should consume the normalized outcome rather than parse raw vendor
output or manufacture Claude error messages.

Add backend identity to current and archived sessions, running turns and cost
records. Default missing backend fields to Claude for existing data. Keep
`session_id` as the native id and add fields rather than rename JSON keys.
Persist the Codex thread id, active turn id, connection generation, input
delivery state and usage baseline. Do not infer the backend from a model name.
The resolver must return subscription as well as model and effort; today
`orchestrator_default` returns only the latter two. Update validation, picker,
status and CLI/MCP parity together in the implementation release.

Normalize MCP names to Pons's existing tool names before attribution. Record
successful lane creation in `session_lanes`. Retain native call ids for debug
and recovery. Normalize command failures for `chat/failures.rs`; file-change
events need path-aware attribution if direct editing is added. Otherwise
Codex's own work can wake the chat repeatedly. Keep raw reasoning out of the
public transcript. Assistant deltas may be buffered to completed message
blocks for the first release.

### Transport and recovery

Use a private app-server child over stdio, not the owner's shared Codex daemon
or a public websocket. Send `initialize` with Pons client info and capabilities,
then `initialized`. Keep protocol stdout separate from stderr. Never issue
account login/logout methods as part of chat startup. Verify the existing
subscription and add a Codex API-billing guard (isolation gate 3). Do not set
`experimentalApi` in the first release: everything it needs is in the default
schema, and opting in widens what the server may send.

For the small release, the existing drain runner owns this child. It can be
inside `ponsd` or the detached `pons chat worker`. Persist the protocol journal
and Pons delivery records in private files. A live owner can handle callbacks;
a dead owner cannot. On planned shutdown interrupt and close. On restart,
resume the saved thread, reconcile available history, and report any unfinished
turn as interrupted. Do not promise that a live turn survives a daemon restart.
This is an explicit owner choice below. A dedicated surviving worker with
reattachment can restore that guarantee later.

Delivery needs at least `queued`, `sending`, `accepted`, and `uncertain` states.
Persist the attempt before writing. A known stale `expectedTurnId` leaves the
message available for the next turn. A lost reply is uncertain, not permission
to send again. Match `clientUserMessageId` against recovered user items. Neither
that field nor an RPC request id is documented as an idempotency key. If history
cannot establish acceptance, show a delivery notice and let the owner choose
whether to resend. Never replay tool calls to reconstruct history.

In the first release, queue mid-turn messages until completion. This keeps
Unsend and restart reconciliation small. Because `turn/start` can steer an
active turn, the queue sends only when Pons has recorded `turn/completed`, or
has confirmed after a reconnect that no turn is active. Add steering at completed-item
boundaries later, using the same delivery states. There is no silent switch to
`exec` when app-server fails. `PONS_CHAT_LIVE=0` can select this queued-input
behavior for Codex; it must not select a transport that loses approval cards.

### Usage rules

At a turn's start, retain the last cumulative token snapshot. At completion,
record its delta once. If counters reset, are missing, or arrive after a
reconnect, reconcile from the journal and native turn id; otherwise mark usage
incomplete. `last` is not a substitute for an entire turn with many model steps.
Keep provider totals as raw evidence alongside normalized counters.

The existing `Usage.cost_usd` can be absent, but chat totals are numeric. Add
cost availability/coverage metadata so old clients retain their fields while
new clients avoid implying Codex was free. Do not silently convert missing
Codex cost to a complete zero-dollar total. No price table is needed for the
ChatGPT subscription release.

## Proposed SPEC text

The following is proposed text for the first release, ready to place under
Pons chat. It is conditional on the owner choices and isolation gates above.
Do not treat this design document as an implemented contract.

### Codex main chats (L155)

The repo's main chat may use Claude Code or Codex. Its subscription is
`orchestrator.subscription` and must allow the `orchestrator` role. Claude Code
is the default. Codex is opt-in and requires a supported app-server version
and an isolated Pons configuration. A failed prerequisite refuses startup and
says why; Pons does not silently change providers. General remains on Claude
Code in this first release.

**Backend and sessions.** Each session records its backend and native session
id. Older sessions are Claude Code sessions. Codex starts a persistent thread
with `thread/start`, records the returned id, and resumes it with
`thread/resume`. A backend change starts a new Pons session with the normal
briefing. It does not import the old vendor's transcript. End settles the
session and stores its summary; reset archives it without settling. Codex's
thread is archived after Pons has saved its own archive.

**Turns.** Codex runs as a private `codex app-server` child over stdio. Pons
starts and interrupts turns through JSON-RPC and records their messages and
tool results in the common transcript. In the first release, messages sent
while a turn runs wait for the next turn and may be unsent until delivery
starts. Model and effort changes apply to the next turn. The detached
`pons chat worker` uses the same adapter when `ponsd` is absent.

If the runner dies, the next runner resumes the saved thread. An unfinished
turn is reported as interrupted. Input whose delivery cannot be recovered is
shown as uncertain and is not sent again automatically. An ordinary restart
does not repeat tools or claim a turn succeeded without its completion.

**Tools and approvals.** Codex starts only with the Pons MCP connection and
the chat's identity. Pons checks its effective configuration before any turn.
Its own commands run read-only with no network, so the main checkout, the
lanes and Pons's control files cannot be changed from its shell. This first
release uses Ask mode and delegates file changes to lane agents. An Auto or
Full setting is refused for Codex with an explanation, never silently
downgraded. Codex requests for more access are declined. Questions appear in
Pons's cards. Pons applies the chat's full tool policy to every Pons tool
call. Owner-only tools, self-control refusals, protected-path approvals and
secret approvals still apply. Questions
are answered only by the owner. “Always allow” for Pons tools lasts until the
Pons session ends; it does not edit the user's Codex rules.

**Status.** Codex reports token usage. For a ChatGPT login the chat shows
tokens and “ChatGPT subscription”, with no dollar cost. Unknown cost is not
zero cost. Context fill is an estimate from the latest reported input and
window; an absent window shows unavailable. Attachments remain in Pons storage
and are passed by path. Image input, rate limits, background terminal controls
and Windows runtime support are deferred.
The person's `!` commands keep using Pons's shell runner.

When adopting this text, also replace the Claude-only clauses in Agent
settings, the Pons chat introduction, next-step input, composer/picker, General
setup and the approval-mode table. Keep the existing detailed Claude behavior
under an explicit Claude heading. Update the decisions log with the owner's
actual choices. This lane intentionally does not edit SPEC.

## Small first release

One vertical slice: a repo main chat can answer from the repo, create a lane,
start a worker, follow its results, review and land through Pons, and resume
the same conversation on its next turn. It runs on the existing Codex ChatGPT
subscription, subject to the chosen isolation/auth solution.

Include backend selection and compatibility defaults; text input (attachments
by path); queued turns; Stop; session resume/end/reset; common transcript and
event attribution; questions; Pons tool cards and grants with the chat's full
policy enforced in `pons mcp`; token usage and approximate context; the
detached worker. Native execution is read-only with no network and, if owner
decision 6 goes as recommended, there are no native approval cards at all;
every escalation request is declined. Disable startup when the requested mode
or isolation requirements cannot be honored. The prompt must delegate even
small edits in this slice. Use only default-schema methods.

Leave out General, direct native edits, native approval cards, live steering,
Auto/Full, native “always allow”, image input, rate-limit display,
mid-active-turn settings changes, native background command management, dynamic tools,
transcript import between providers, API-price estimates and Windows runtime.
Images and rate limits are cheap follow-ups, but each adds wire shapes and
tests to the first slice without helping it orchestrate. Disable unsupported
controls with a reason. These omissions must be visible before selecting
Codex, not discovered after work starts.

Review note on size: even trimmed, this is a backend extraction, a new
JSON-RPC transport, durable delivery state and a policy-enforcement change in
`pons mcp`. Land it as the four steps below, each with its own fake-Codex
tests, rather than as one change.

Implementation order:

1. Resolve L146/config isolation, owner decisions 5 and 6, and the approved
   first-release behavior; run the `codex sandbox` checks.
2. Extract the backend boundary without changing Claude's behavior.
3. Add app-server transport, normalization and durable session/delivery state.
4. Connect policy (including door-less enforcement if chosen), questions,
   usage and the worker; expose the picker last.

### Tests: fake Codex only

Use `pons-testkit`, isolated homes, `PONS_TEST_FORBID_REAL_AGENTS=1`, and a
temporary fake `codex` binary ahead of the real CLI on PATH. Apply the
agent guard to every new spawn, including workers and any future bridge.
Do not allow a symlink to the real binary to bypass the guard (the guard
canonicalizes today). There is no `PONS_CODEX` override; if one is added, it
must join `agent_guard` and the sandbox's `RUN_INSTEAD` list. No test signs in,
launches a real turn, or falls through to the installed CLI.

The fake should speak the captured JSON-RPC shapes and assert requests. Test:

- Initialize/start/first input ordering; save the returned thread id before
  input. Resume uses the same backend/id and reapplies prompt and policy.
- Multi-turn messages and file references; queue merge, Unsend,
  Stop, settle, archive/reset and model/effort changes between turns.
- Every escalation-type request (permissions, additional permissions,
  network, amendments, `grantRoot`, legacy `execCommandApproval` and
  `applyPatchApproval`) is declined; unknown server requests get an error, not
  silence. The thread starts with `readOnly`, no network and `never`. If native
  cards are chosen later: Allow/Deny, expiry, cancellation, late replies,
  duplicate ids across process generations, multiple callbacks for one item.
  Questions retain ids and cannot be auto-answered. Pons policy still refuses
  self-approval.
- Pons tool policy without Claude's settings: self-control, prompt and General
  tools are refused, Ask-mode cards appear, and grants apply, for a Codex
  chat's `pons mcp` with no door (or through the door, per decision 5).
- No `turn/start` while a turn is active or unknown after reconnect.
- Startup refuses an `apiKey` account (unless API billing is allowed) and a
  `codexHome` other than the one Pons chose.
- Extra inherited MCP servers, project layers, plugins and unsafe writable
  roots cause refusal before a turn. Missing isolation capability fails closed.
  Pons door tests use a fake client to verify authorization before side effects.
- Repeated/reordered items do not duplicate transcript or cost records. MCP
  names suppress self-events. Worker completion still wakes the chat. Unknown
  events and malformed lines do not become assistant text.
- Multiple usage snapshots, cache fields, null windows, compaction, reset
  counters, rate-limit nulls and absent cost. No double-counting on resume.
- Crash before/after input write, after acknowledgement, and after completion
  but before persistence. Recover known input; leave ambiguous input uncertain.
  A killed daemon and detached worker follow the documented interruption rule.
- Unsupported CLI versions, requested Auto/Full, expired auth and Windows
  runtime return clear errors without a real-agent fallback.

For later steering, add stale-turn races and item-boundary delivery. For later
background controls, use process ids from the protocol, never OS PID searches.
Keep owner-only Stop authorization and verify termination before declaring it
stopped. `command/exec/terminate` controls client-issued commands; it is not a
substitute for the model's background-terminal API.

Run formatting, clippy and tests for touched crates during implementation, plus
the desktop build when the picker changes. Test CLI/MCP parity for any new
public operation. This design-only change needs document/evidence checks, not
a Rust build. Fake tests validate Pons's behavior; they do not settle the
unverified vendor contracts listed above.

## Risks

- App-server is experimental. Keep a supported version/capability contract and
  fail clearly when it changes. Do not discover incompatibility after a tool ran.
- Inherited config can start processes before a model turn. Post-start tool
  listing is useful evidence but cannot provide isolation by itself.
- Native approvals are selective. They cannot enforce a policy that depends
  on seeing every call. Hard restrictions belong in the sandbox and in Pons's
  own check of every Pons tool call.
- A door exists only in Pons's macOS sandbox, which is off by default. A
  design that assumes `door_check` would leave a Codex chat with only
  `owner_only_refusal` and `ask_owner_first` on most machines.
- With the owner's own `CODEX_HOME`, Pons's threads are visible to their other
  Codex clients (`codex resume`, `codex queue`, the shared daemon). A second
  client resuming or queuing on a Pons thread is not coordinated with Pons's
  runner. Pons should label its threads and treat history it did not write as
  untrusted on reconcile.
- RPC disconnects can lose delivery acknowledgements. Retrying blindly can
  duplicate instructions and side effects. Persistent ids are correlation,
  not proof of idempotency.
- Native history and Pons history have separate retention. Archive them in a
  recoverable order and do not delete Codex history during a Pons reset.
- The first release differs from Claude in mode, restart and input behavior.
  Capability labels must remain visible. Do not imply subscription cost is free.
- General adds several repo roots, watches and cross-repo approval rules.
  Enable it only after the repo-chat boundary is tested.

## Owner decisions

These are card-ready choices. None has been answered by this design pass.
Pons refused publication from this lane: “decisions are the chat's; say what
needs deciding in your answer”. The main chat must publish the six prepared
[card payloads](../../.pons-private/owner-decision-cards.json) (5 and 6 were
added by the review). The refusal is saved in
`.pons-private/decision-publication.json`; no card was created.

1. **First release: narrow repo chat or full parity?** Options: **Repo chat
   first**; Include General and direct edits; Wait for full parity.
   Recommend **Repo chat first**. It gives GPT useful orchestration through
   lane agents while deferring the least certain controls. It means Ask only,
   read-only native commands, queued mid-turn input, and General staying on
   Claude for now.
2. **Isolation and authentication: how should Pons proceed?** Options:
   **Wait for an auth-preserving isolated config path**; Use a separate
   Pons-managed Codex home and owner sign-in. Recommend **Wait for an
   auth-preserving isolated config path**, coordinated with L146/decision 27.
   It preserves the existing subscription setup without copying credentials.
   The separate home may unblock development but adds account setup and needs
   a verified app-server config boundary too. Inheriting arbitrary MCP servers
   is not a proposed option.
3. **May an active Codex turn stop when its runner restarts?** Options:
   **Allow interruption with explicit recovery**; Require a surviving worker
   before release. Recommend **Allow interruption with explicit recovery**
   for the opt-in slice. Saved threads resume, but in-flight work may stop and
   ambiguous input needs an owner resend. This makes the first transport much
   smaller. Requiring Claude's survival guarantee needs a persistent bridge.
4. **How should changing provider handle the conversation?** Options:
   **New session with briefing**; Build transcript import first. Recommend
   **New session with briefing**. It preserves Pons provenance and the prior
   summary without pretending a Claude session id belongs to Codex. The UI
   should let the owner end and settle the old session before switching.
5. **Where does Pons enforce its tool policy for a Codex chat?** Options:
   **Codex's read-only sandbox plus a door-less check in `pons mcp`**; Run
   Codex inside Pons's macOS sandbox through a door. Recommend **read-only
   sandbox plus door-less check**. Today the chat's tool policy is mostly
   Claude Code's own rules; the full check in `pons mcp` (`door_check`) runs
   only behind a door, which exists only when the owner has turned Pons's
   sandbox on, on macOS, and Codex's sandbox cannot run inside it. The
   recommended path works with the sandbox setting off, keeps native commands
   from writing anywhere (stricter than Pons's sandbox, which still lets a
   chat change the owner's other files), and leaves Linux open. It costs new
   enforcement code in `pons mcp`, plus a `codex sandbox` check that commands
   cannot reach `ponsd`'s socket. The door path reuses audited code but makes
   Codex chats macOS-only and opt-in, and runs Codex with its own sandbox off.
   This decides whether a Codex chat can bypass Pons's tool rules at all.
6. **Native approval cards in the first release?** Options: **None:
   read-only, no network, `never`**; Native Ask cards (`untrusted`). Recommend
   **None**. With nothing native able to write, a card only matters for
   escalations, and accepting an escalation lifts the read-only restriction,
   so Pons would have to decline them anyway. Dropping the native card path
   removes a correlation/expiry/late-reply subsystem from the first slice.
   Pons tool calls still get Pons's cards. The cost: the orchestrator cannot
   run a command that writes or uses the network even with the owner's OK; it
   asks a lane agent instead. This decides how small and how safe the first
   release is.

No decision card is needed to choose whether Codex has a dollar price here:
the inspected usage contract does not provide one. Show tokens and unknown
cost. Likewise, a fake test cannot authorize weakening isolation.
