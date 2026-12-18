# Codex as the main chat orchestrator (L155)

The investigation below is the original design evidence. **Implementation
status:** step 2 (backend boundary) and the door-less tool-policy check in
`pons mcp` (decision 33) have landed. Step 3, the hidden app-server transport,
is implemented. Step 4 connects repo-chat selection and Pons policy cards; real-machine release gates remain.
L161 (#274) corrects the question capability claim: default-mode 0.159.2 has
no native question tool. Release 1 asks in prose or with `pons_decision_add`;
the request handler remains defensive, with no experimental opt-in.
Decision 36 below supersedes the original waiting/proposed-card text. No real
agent was run for the implementation tests; they use a scripted fake.

Examined on 2026-12-14 against `/opt/homebrew/bin/codex`,
`codex-cli 0.159.2`. The isolation follow-up attempted app-server startup and
read CLI configuration inventories. A second round (decision 35) started
app-server for real and ran the MCP isolation matrix. No model turn, login or
logout was run. The owner’s Codex config and credentials were not changed or
copied.

**Yes, with an app-server adapter. It is not a CLI flag change.** The installed
protocol has live steering, durable threads, approval callbacks, questions,
transcript events and token usage. The main release gate is preserving Pons's
tool and filesystem restrictions. Codex 0.159.2 has no app-server
equivalent of Claude Code's `--strict-mcp-config`. A start-time recipe did
start only Pons's server in every test, but it is enumerate-and-disable, it
cannot override managed config, and resume could not be tested without a
model turn. Pons's own check
of every Pons tool call also needs work: outside its opt-in macOS sandbox,
most of the chat's tool policy is Claude Code's rules, which Codex does not
read.

Owner decisions 29–34 approve a small, opt-in release for repo main chats.
Use app-server, Pons Ask mode, and lane agents for edits. Native execution is
read-only, has no network, and uses `approvalPolicy: "never"`. Pons tool cards
remain. Keep Claude Code as the default. Do not enable Codex until isolation
works with the existing home and sign-in. General, Auto/Full, direct lane
edits and background command controls follow separately.

## Evidence and limits

The raw output is in [the evidence directory](../../.pons-private/codex-cli/README.md).
It includes stdout, stderr, the default JSON schemas, schemas with
`--experimental`, generated TypeScript, and SHA-256 hashes. These are private
lane artifacts, retained with the lane archive, not files shipped in git.
Those original private artifacts belong to the earlier L155 lane. The
filenames and type names let a reviewer regenerate them with the installed
version. This follow-up’s evidence is in `.pons-private/isolation/`.

The original design used CLI help, version and generated schemas. The
isolation follow-up adds installed CLI inventories, attempted JSON-RPC probes,
and version-matched source. See [isolation results](#isolation-probe-results-2026-12-14).
Elsewhere, “Supported” still means the interface exists, not that its runtime
behavior was tested. A schema cannot establish config merge rules, approval
frequency, sandbox enforcement, or crash delivery guarantees. Those limits matter here.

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
| Approval for every MCP tool call | **Workaround through Pons; needs new code.** | The schema has `mcpServer/elicitation/request`, but no generic callback guaranteed before every ordinary MCP call. Elicitation supports forms, URLs and verification; it is not a replacement for Pons policy. Pons's `pons mcp` must apply the chat's whole policy to every call. Today that happens only through a door, which needs Pons's macOS sandbox, and Codex's own sandbox cannot run inside it. Decision 33 selects Codex’s read-only sandbox and a new door-less enforcement path in `pons mcp`. An experimental alternative is to serve Pons tools as `dynamicTools` answered by the adapter (`item/tool/call`), which puts the check in Pons's process; it does not remove inherited servers. S1, S5–S6, S11; `approvals.rs`, `mcp.rs`. |
| Only Pons MCP, no inherited servers | **Workaround for start only; no strict option in 0.159.2.** | Live app-server tests (round 2): with no map, 2 user servers, 1 plugin server and the built-in ChatGPT apps server (`codex_apps`, 248 tools) start. A `mcp_servers` table merges, it does not replace. Only Pons started with one nested `thread/start.config` map that disables each user server by name, sets `features.apps=false` and `features.plugins=false`, and marks the repo `untrusted`. That held in every run, by request map or `-c`. Limits: it lists names, so it races config edits; it cannot override managed layers; dotted keys in the map apply in an unstable order; resume could not be tested without a turn. `account/read` stayed `chatgpt`. See the results below. |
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
| Ask (first release, approved) | `sandboxPolicy: {type: "readOnly", networkAccess: false}`, `approvalPolicy: "never"`. No native approval cards; Pons tool calls get Pons's cards at `pons mcp`. | Native commands can read but not write or reach the network, so there is nothing native to approve; a refused write fails back to the model. Owner decision 34. Needs the H5 check that the policy holds. |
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
2. Resolve the missing app-server isolation contract. The tested whole-table
   override merges. The round-2 start recipe below works, but it lists names,
   so it can race a config change, and it cannot override managed layers.
   `disabledPluginIds` is insufficient: S2 says it does not yet filter plugin
   capabilities. A strict option (below) would close this before any
   server starts. Using the recipe in the meantime needs a new owner decision,
   since decision 30 ruled out enumerate-and-disable.
3. Keep the owner’s existing `CODEX_HOME` and ChatGPT sign-in. Decision 30
   rejects a separate home and copied credentials. Exec’s auth-preserving
   `--ignore-user-config` does not work as an app-server flag. Check
   `InitializeResponse.codexHome` is the existing home, and `account/read`
   reports `chatgpt`, before the first turn. Do not log in or out during startup.
   The existing API-billing guard strips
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
   `--settings` rules do most of the work, and Codex has no equivalent. Add
   door-less enforcement for Codex chats, as selected in decision 33. Preserve
   protected-path and secret approvals, owner-only tools, self-control refusals
   and General's watched-repo rules.
6. Audit inherited hooks, plugins, skills, apps, web search, browser and
   computer use, and native subagents as well as MCP config (`hooks/list`,
   `skills/list`, `plugin/installed`, `app/list` exist in the default schema).
   A prompt is not enforcement. Do not allow native subagents to bypass
   Pons's lane, task and depth rules. The generated config schema accepts
   extra keys; that is not evidence for an invented tool-disable key. If the
   restriction cannot be established, refuse startup. If Codex ever runs in
   Pons's sandbox, first extend its `CODEX_HOME` protection to skills,
   plugins and profile files.

   **F10 implementation (#274, 0.159.2):** `codex/isolation.rs` defines a
   shared nested launch/thread map. `notify = []` is independent of the hooks
   feature gate. Disable `features.hooks`, its `codex_hooks` alias, plugin
   hooks and plugins; `[hooks]` and `hooks.json` are additive and cannot be
   cleared with an empty table. Disable all OTEL exporters, analytics and
   feedback before process bootstrap as well as at thread open. Disable
   shared input-history persistence (retain native resumable rollouts), pin
   SQLite/log paths to the existing home, disable shell snapshots/login/profile
   loading, and disable the audited native export/host-execution capabilities.
   Pin the built-in OpenAI provider and standard ChatGPT route; strip inherited
   endpoint/proxy/telemetry/shell-startup environment overrides. Set the
   internal `CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED=1` marker: a
   persisted remote-control enrollment lives in the state DB, not config, and
   `features.remote_control` is a removed no-op in 0.159.2. Refuse settings
   that cannot safely be cleared by deep merge, including OpenAI provider
   definitions/command auth, shell `set`, model catalogs and custom realtime
   or retired remote-store endpoints.

   The implementation checks `config/read {includeLayers:true,cwd}` and
   `configRequirements/read` before and after every start/resume, plus the
   thread response's provider/sandbox/approval fields. Missing verification,
   unsafe effective values and active managed config fail before turn input
   with setting names only. 0.159.2 `config/read` does **not** read a thread's
   request overrides; applying the same controls via launch `-c` values is
   essential. Each CLI key is top-level, with nested TOML values, never a
   dotted path. Fake tests retain hostile user notify/hooks entries, flag
   execution unless disabled, model process-scoped exporters, and reject
   post-start/resume conflicts and managed requirements. This proves the
   adapter contract only. The owner's F10 re-check passed notify isolation
   but found F11: the disabled code-mode host blocked Pons calls. Release
   checks and the no-managed-config prerequisite remain in force.

   **F11 direct-tool path (#274, pinned 0.159.2 source audit):** the local
   host is spawned with ordinary `Command::spawn`, outside the native OS
   sandbox. Its bare V8 runtime has no OS APIs or imports; nested calls return
   through Codex's tool dispatcher and the MCP policy gate. This is not the
   required OS boundary, so do not enable it. Instead set
   `features.code_mode = { enabled = false, direct_only_tool_namespaces = ["mcp__pons"], excluded_tool_namespaces = [] }`.
   `core/src/tools/spec_plan.rs` keeps these tools `DirectModelOnly`, skips
   deferral and code-mode-only hiding, and excludes them from nested exec.
   Model metadata takes precedence over the code-mode boolean flags, but
   does not remove this direct namespace exception. Direct calls use the
   same MCP handler and Pons's `--enforce` on every call.

   Pin `non_prefixed_mcp_tool_names=false` and the host table to
   `{ enabled = false, disable_in_process_fallback = false }`. Surprisingly,
   `core/src/thread_manager.rs` selects the process host if **either** host
   field is true; the latter is not an OS sandbox switch. No remote-host CLI
   option is passed (transport is CLI-only, not a config/read attestation).
   Preserve all other F10 controls. Apply these leaves at launch and on
   start/resume, and verify them with `config/read` before and after each
   start/resume; the fake models code-mode-only tool failure with the host
   off unless Pons has the explicit direct route, plus hostile inherited
   namespace/host settings and post-open routing conflicts. Repeat real
   lane creation, cold resume/restart, provider settle and the F10 process
   watch before release. Native code-mode cells still fail closed: with a
   code-mode-only model, Codex's own shell and file tools are reachable only
   through `exec`, so such a chat works through Pons tools alone. Audit:
   `.pons-private/code-mode.md` in lane codex-code-mode-host; F10 evidence:
   its `.pons-private/f10/` (copied from lane codex-config-exec-isolation).

7. A repo's own project config layer (`config/read` with `cwd`) is input
   from whoever can commit to the repo. It must not add MCP servers, hooks or
   tools to the orchestrator. Round 2 showed a trusted repo's
   `.codex/config.toml` server starting next to every recipe that did not
   untrust it. The owner's config already trusts the Pons repo itself.
   Untrusting the repo in the request map stops its config layer, but Codex
   says project skills still load.

A fake CLI can test that Pons builds and rejects the right configuration. It
cannot prove that real Codex enforces it. The `codex sandbox` checks in gate
4 use the real binary but no model; they are a manual pre-release check (the
test guard rightly refuses the real CLI), recorded with the version checked.
Missing vendor semantics remain a release gate, even when every fake test
passes. This design does not propose
weakening the existing restrictions to get a green test.

### Isolation probe results (2026-12-14)

**No recipe is proven across start and resume in 0.159.2.** One recipe
started only Pons at `thread/start` in every run. Resume could not be tested
without a model turn. Codex has no strict option, so the recipe lists the
servers to turn off. Round 2 has the live results. Round 1 (CLI inventory,
blocked startup) follows it.

#### Round 2: live app-server matrix (decision 35)

Evidence is in [`.pons-private/isolation/round2/`](../../.pons-private/isolation/round2/README.md):
one folder per case with argv, cwd, redacted JSON-RPC journal, stderr and summary.

**Boundary.** Decision 35 allowed one extra permission: app-server may open
`~/.codex/installation_id` read-write. Each app-server ran under
`sandbox-exec`, which denied every other write under `~/.codex`. Before the
first probe, the runner recorded the installation_id mtime, size, mode and
SHA-256, and the SHA-256 of `config.toml` and `auth.json`. It re-checked them
after each of the 33 app-server processes. Nothing changed. Codex's other
home writes were denied and were not fatal at start: system skills install,
models cache, PATH aliases. Requests were limited to `initialize`,
`account/read {refreshToken:false}`, `config/read`, `thread/start`
(ephemeral, read-only, `approvalPolicy: "never"`), `mcpServerStatus/list
{threadId}`, `thread/loaded/list`, `thread/unsubscribe` and `thread/resume`.
No turn, login, config write, plugin or skills method was called.
`pons` is the same harmless fake stdio server as round 1 (`P` below).
"Started" means a `mcpServer/startupStatus/updated` event for the thread
reached `ready`.

`account/read` returned `chatgpt` in every case. Layers reported by
`config/read`: session flags, user, system (`/etc/codex/config.toml`, absent
here), plus project when a repo config exists.

| Case | Servers started |
|---|---|
| 1. No config map | `user-mcp`, `node_repl` (user), `cua_repl` (bundled plugin), `codex_apps` (built-in ChatGPT apps server: 248 tools, including GitHub write tools). `codex_app` listed, disabled. |
| 2. `config = {"mcp_servers":{"pons":P}}` | The four above plus `pons`. The table merges. |
| 3. 2 plus `enabled=false` for both user servers and the 11 plugin ids, as one nested map | `pons` and `codex_apps`. Round 1's snapshot missed `codex_apps`: it is neither a config entry nor a plugin. |
| 3 plus `features = {apps = false}` | `pons` only. |
| User servers off plus `features = {apps = false, plugins = false}` (no plugin ids) | `pons` only. The feature flag replaces the plugin id list. |
| 3 plus apps off, with dotted keys (`"mcp_servers.node_repl.enabled": false`) next to the `mcp_servers` key | Unstable over 5 runs: `pons` only twice; `user-mcp` came back 3 times, and `node_repl` once. The request map's key order is not stable, so the table key can overwrite the dotted keys. Use one nested map. |
| 4. Each of the above as `-c` on the app-server command line | Same servers as the request-map rows. `-c` keeps its order. |
| 5. `thread/resume` of the threads from 2 and 3, with and without the map | Not testable. Ephemeral threads return `no rollout found for thread id …`, whether unsubscribed or still subscribed. A persisted `thread/start` needs writes under `~/.codex/sessions`, which were denied. |
| 6. Trusted repo `.codex/config.toml` with a second fake server (trust set by `-c projects=…`, not by editing the owner's config) | It joined in 2, in 3, in 3 with apps off, and in the `-c` form. |
| 6, untrusted or unset trust | The project layer is skipped. Codex warns that project skills still load. |
| 6, trust set inside the request map | The project server started, but `mcpServerStatus/list` did not list it. The status list does not always show what a thread started. |
| Recipe below, with the repo trusted by an earlier `-c` | `pons` only, 3 of 3 by request map and 1 of 1 by `-c`. |

**Resume, from source.** Version-matched `thread_processor.rs` (saved in the
evidence folder, hashed) explains case 5. Resume reads the stored rollout
first, and "fresh threads have no rollout until their first turn". So a resume
test needs a turn, or `thread/archive`, which writes the rollout. Both are
outside this probe's limits. A loaded thread that still has subscribers keeps
its config and logs "config overrides were provided and ignored while
running". An idle, unsubscribed loaded thread is shut down and resumed from
disk. That cold resume rebuilds config from the files plus this resume's own
`config` map. The start map is not remembered. If Pons does not re-send the
recipe, every inherited server starts. A re-sent recipe should behave like
start, but that is inferred, not observed.

**Start recipe (0.159.2).** Build one nested map just before each
`thread/start`, `thread/resume` and `thread/fork`. Never use dotted keys:

```json
{
  "mcp_servers": {
    "pons": {"command": "<pons>", "args": ["mcp"]},
    "<each server name from config/read {cwd, includeLayers}>": {"enabled": false}
  },
  "features": {"apps": false, "plugins": false},
  "projects": {
    "<cwd>": {"trust_level": "untrusted"},
    "<git root>": {"trust_level": "untrusted"}
  }
}
```

Then require `ready` startup events for `pons` and for no other server before
the first `turn/start`. If any other server starts, end the process and refuse.
Do not rely on `mcpServerStatus/list` alone (case 6). Limits:

- It lists names. A server added between `config/read` and `thread/start`
  starts. A server added later joins on the next cold resume unless the map is
  rebuilt then.
- Managed config (cloud, MDM, legacy managed file) sits above session flags.
  The map cannot override it. The system file sits below and can be
  overridden, but only by name.
- A future Codex version can add another built-in server, as `codex_apps`
  shows. Pin the tested version and re-run this matrix on upgrade.
- Turning off `features.apps` and `features.plugins` also removes their
  non-MCP tools. That fits a Pons-only orchestrator.
- Trust only covers the path keys sent. Trust inherited from a parent
  directory was not tested.
- Resume and fork are unverified (case 5).
- A server that starts and is then refused has still run. The check after
  start limits harm; it does not prevent the start.

This is the enumerate-and-disable approach that decision 30 ruled out. It is
deterministic in these tests, but it is not a strict boundary. Shipping it
needs a new owner decision. The proposed card is under
[Owner decisions](#owner-decisions).

#### Round 1: CLI inventory and blocked startup

Whole-table replacement does not work. Explicit disables can produce a
Pons-only CLI inventory for the current config snapshot. They do not isolate
future user, project or plugin layers. Round 1 could not start app-server for
the reason below; round 2 superseded its blocked rows.

Evidence is in [`.pons-private/isolation/`](../../.pons-private/isolation/README.md).
Each probe has its exact argv, cwd, redacted JSON-RPC journal or CLI output,
stderr and result. The fixtures and runner are there too. The original L155
evidence links above belong to that earlier lane; this follow-up does not
recreate its private artifacts.

**Probe boundary.** Each case uses a throwaway git repo under the evidence
directory. `CODEX_HOME` remains `~/.codex`. `pons` is a fake stdio
MCP entry, never the real `pons mcp`. Its Python script answers `initialize`,
`tools/list`, resource lists and ping. It cannot execute tools. The planned
thread is ephemeral, `sandbox: "read-only"`, `approvalPolicy: "never"`.
The runner never sends `turn/start`. Its `initialize` sets
`explicitGatewayOauth: true`, which per the schema stops the server from
starting a browser sign-in on its own. After initialization it would read
`account/read` with `refreshToken: false`, then start the thread and use
`mcpServerStatus/list` with `threadId` to avoid a second global discovery.
It closes the child and its process group after each probe.

**Runtime limit.** The first process failed while opening the home’s SQLite
state. Moving `sqlite_home` and `log_dir` into the probe directory got past
that failure. Startup then failed with `Operation not permitted (os error 1)`.
The probe output shows only that error. The macOS sandbox log for the probe
window names the denied file: `file-write-data ~/.codex/installation_id`
(the review's tally is in `.pons-private/review-sandbox-log.txt`; the
non-fatal "PATH aliases" warning is a denied `~/.codex/tmp/arg0`). Version-matched
[`resolve_installation_id`](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/core/src/installation_id.rs)
opens that file read-write before reading it. The existing file is a valid
UUID with mode 0644. The source returns it without writing in that case.
A proposed exception for that open was rejected by automatic approval review:
write access could violate the owner’s no-edits instruction. The exception
was not run. The file remains protected. No separate home, credential copy,
login, logout or config edit was used.

Consequently, none of the round-1 app-server probes returned `initialize`.
None reached `account/read`, `thread/start`, the MCP status list, or startup
notifications. The round-1 thread config maps below were **not sent**. Round 2
(decision 35) allowed that one open and sent them; see its table above. Round 2
also confirmed sign-in: `account/read` returned `chatgpt` with
`refreshToken: false`, and `auth.json` did not change.

For the variants below, `P` is this exact fake-server shape. The saved argv
contains the resolved Python path and absolute script path:

```json
{
  "command": "<sys.executable>",
  "args": ["<lane>/.pons-private/isolation/fake_mcp.py"],
  "startup_timeout_sec": 3
}
```

| Candidate | Exact result on the installed CLI |
|---|---|
| `thread/start.config = {"mcp_servers":{"pons":P}}` | Prepared in `rpc-table-protected`. App-server exited 1 before initialization; the request was not sent. Source routes this map through the same config merge as CLI overrides. |
| The same map plus `"mcp_servers.user-mcp.enabled":false` and `"mcp_servers.node_repl.enabled":false` | Prepared in `rpc-disable-protected`. Same pre-handshake failure. Runtime disable behavior and startup events remain untested. |
| App-server `-c 'mcp_servers={pons=P}'` | `cli-table-protected` exited 1 at the protected installation-ID open. The separate installed `codex mcp list --json` inventory kept `user-mcp`, `node_repl`, `cua_repl` and fake `pons` enabled. `codex_app` was listed disabled. |
| App-server table plus `-c mcp_servers.user-mcp.enabled=false -c mcp_servers.node_repl.enabled=false` | `cli-disable-protected` had the same startup failure. CLI inventory marked those two disabled, but kept `cua_repl` and `pons` enabled. |
| `-c 'mcp_servers={}'` | CLI inventory still listed the four inherited entries above. Empty tables do not clear inherited servers. |
| Also disable effective inventory names through `mcp_servers.<name>.enabled=false` | Adding `cua_repl.enabled=false` failed configuration loading with `invalid transport` in `mcp_servers.cua_repl`. A plugin server name is not necessarily a global config entry. |
| Disable the two user servers and set `plugins={"<id>"={enabled=false}, …}` for the 11 plugin ids listed in the owner's user config (all `@openai-bundled` or `@openai-primary-runtime`) | CLI inventory exited 0 with just `pons` enabled and the two user servers disabled; `cua_repl` and `codex_app` no longer appear. This covers the current enumerated snapshot only. It is not an app-server startup or auth test. |
| `app-server --ignore-user-config`, or the flag before `app-server` | Both rejected the flag with exit 2. Exec advertises it; app-server does not accept it. |
| `app-server --ignore-project-config` / `--no-project-config` | Both rejected the flag with exit 2. |
| `app-server --strict-config` | Accepted, then exited 1 at the protected open. It does not select config layers. |
| `--strict-config -c ignore_user_config=true`, `ignore_project_config=true`, or `user_config_path="…"` | Each exited 1 with `unknown configuration field` naming that key. These are loader controls, not TOML keys. |
| `app-server -p NAME` | Rejected `-p` with exit 2. |
| `codex -p NAME app-server` | `--help` accepts parsing, but an actual launch exits 1: `--profile only applies to runtime commands and codex mcp`. App-server is excluded. |
| `-c profile="pons_probe"` with an inline `profiles` table | CLI inventory exits 1: legacy profile config is no longer supported. File profiles layer over base user config; they are not replacement files. |
| Trusted repo `.codex/config.toml` with a second fake server | `cli-trusted-project-corrected` uses `-c 'projects={"<repo>"={trust_level="trusted"}}'`. It still stops before initialization. Actual project-server startup remains untested. Source permits project MCP config; see below. |
| Project-layer parser check with `--strict-config` | A fake entry with `enabled="pons_probe_invalid_boolean"` failed at the project file’s line 4 when trusted. With `trust_level="untrusted"`, Codex warned that project config was disabled and continued to the protected-open failure. This proves layer selection, not MCP startup. |

A first project-trust probe used a quoted dotted key containing the repo path.
The CLI split the path at dots and warned that the setting was unknown. That
probe is not evidence about trusted projects. The corrected probe uses a
whole `projects` table. `codex mcp list` reads global config, so its omission
of the project fixture is also not evidence that app-server ignores projects.
No temp copy of the user config was needed. The second fake server lives only
in the throwaway repo’s project config.

**Source checks.** The matching 0.159.2 source agrees with the CLI inventory.
[`merge_toml_values`](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/config/src/merge.rs)
recursively merges tables. It has no MCP-table replacement rule.
App-server’s [`ConfigManager`](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/app-server/src/config_manager.rs)
appends request config entries to CLI overrides and runs the same builder.
The [`loader`](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/config/src/loader/mod.rs)
stacks packaged defaults, the system config file, enterprise/cloud managed
config, base user config, a selected profile, eligible project layers, the
session flags (CLI `-c` plus request config), thread-config layers by
precedence, and legacy managed config (file or MDM) on top. Any of these
layers can add MCP servers, and every load rebuilds from the files on disk,
so a server added to user or project config later appears in the next load.
Untrusted projects skip their config layers; setting trust does not remove
user or plugin servers.
The [official configuration reference](https://learn.chatgpt.com/docs/config-file/config-reference)
documents per-server `enabled` and project trust, but no strict MCP replacement.

[`LoaderOverrides`](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/config/src/state.rs)
has separate `ignore_user_config` and `ignore_project_config` fields.
The [`app-server CLI dispatch`](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/cli/src/main.rs)
passes defaults. Putting those names in `-c` or the request map cannot set
Rust loader fields. The alternate
`CODEX_APP_SERVER_TEST_USER_CONFIG_FILE` hook is compiled only with debug
assertions. It is not a release-CLI isolation contract. Its loader also loads
the base user file, so an alternate file alone would still be additive.

**Resume and fork.** `ThreadResumeParams` and `ThreadForkParams` each take
their own `config` map (default schema). Round 2 traced resume in the source
and found it rebuilds config from files plus the resume's own map. A
per-request recipe has to be sent again on every resume and fork. A
process-scoped input (below) would cover start, resume and fork alike; verify
all three.

**Upstream option.** Ask upstream for a process-scoped strict MCP input on
app-server. It must replace the effective external-server set before any
connection starts. That includes user, project, system, plugin and built-in
app servers, and it must hold for start, resume and fork. Auth stays in the
existing `CODEX_HOME`. A required managed server that conflicts with
Pons-only must refuse startup. This is narrower than moving credentials or
replacing the entire Codex home. Exposing the existing user/project loader
switches helps, but alone it does not exclude bundled, plugin or built-in
servers. Neither interface exists in 0.159.2. Decision 37 (2026-12-14): the
owner chose not to file this upstream, publicly or privately. Pons keeps the
fail-closed workaround (decision 36). The draft, updated with findings F1–F12,
is kept for reference in `codex-strict-config-request.md`.

When that interface exists, a fake-Codex regression should require it in the
spawn argv before `initialize`. Seed user, project and plugin server fixtures.
Verify only fake Pons starts, preserve the original home, read a fake
`chatgpt` account, and reject extra servers or a missing capability before
`turn/start`. Include start, resume and restart. Fake tests guard Pons’s
request construction; the versioned no-turn real-CLI probe must establish
actual exclusion and account reuse separately.

**L146 / decision 27.** A strict MCP input shared by app-server and `exec`
could also fix lane agents inheriting CLI servers. This snapshot-based
workaround does not. Exec’s `--ignore-user-config` skips the user layer only;
project layers and plugin/default sources still need review. No lane-agent
behavior changed, and the dismissed card stays dismissed.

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

## Implemented SPEC text

The first-release contract now lives in [Codex main chats](../SPEC.md#codex-main-chats-268-l155).
Step 4 connects selection, enforcement, recovery and presentation. Native
question cards are not available in release 1 (L161, #274).
The investigation below remains historical evidence; decision 36 supersedes
its earlier waiting requirement. Real-machine sandbox, managed-config and
resume-isolation checks remain required before release.

## Small first release

One vertical slice: a repo main chat can answer from the repo, create a lane,
start a worker, follow its results, review and land through Pons, and resume
the same conversation on its next turn. It runs on the existing Codex ChatGPT
subscription and home. Decision 30 keeps this release waiting for an isolated
config path; a separate home or copied credentials is not an alternative.
The round-2 start recipe could unblock it only with a new owner decision
(see the proposed card below).

Include backend selection and compatibility defaults; text input (attachments
by path); queued turns; Stop; session resume/end/reset; common transcript and
event attribution; prose questions and Pons decisions; Pons tool cards and grants with the chat's full
policy enforced in `pons mcp`; token usage and approximate context; the
detached worker. Decisions 33 and 34 require Codex’s read-only sandbox, no
native network access, `approvalPolicy: "never"`, and no native approval
cards. Every escalation request is declined. Pons enforces its full tool
policy without a door. Disable startup when the requested mode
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

1. Resolve config isolation under decision 30, then run the `codex sandbox`
   checks. Decisions 29 and 31–34 already settle the first-release scope,
   recovery, session switch, tool policy and native approval behavior.
2. Extract the backend boundary without changing Claude's behavior.
3. Add app-server transport, normalization and durable session/delivery state.
4. Connect policy (including door-less enforcement), questions,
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
  chat's `pons mcp` with no door (decision 33).
- No `turn/start` while a turn is active or unknown after reconnect.
- Startup refuses an `apiKey` account (unless API billing is allowed) and a
  `codexHome` other than the owner’s existing home.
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
  listing is useful evidence but cannot provide isolation by itself. Round 2
  also found `mcpServerStatus/list` missing a server the thread had started.
  Check startup events as well.
- The ChatGPT apps server (`codex_apps`) starts by default with the ChatGPT
  sign-in. It brings GitHub write tools. Any Codex process Pons starts (lane
  agents too, L146) inherits it unless `features.apps=false`.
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

The owner answered cards 29–34 via General on 2026-12-14. These answers are
recorded from the owner instructions for this lane. They supersede the six
unanswered proposals in the earlier design. No new cards were created here.

| Card | Owner’s answer | First-release consequence |
|---|---|---|
| 29 | **Repo chat first.** | Repo main chats only. General stays on Claude. Native edits, live steering and Auto/Full wait. |
| 30 | **Wait for an isolated config path. No separate home.** | Keep the existing ChatGPT sign-in and Codex home. Do not copy credentials. Do not ship inherited MCP servers as a workaround. |
| 31 | **Allow interruption with clear recovery.** | A runner restart may interrupt a turn. Resume the saved thread, show interruption and uncertain delivery, and never resend ambiguous input automatically. |
| 32 | **New session with briefing.** | A provider switch starts a new Pons session with the normal briefing. Offer settling the old session first. Do not import vendor transcripts. |
| 33 | **Read-only Codex sandbox plus a door-less check in `pons mcp`.** | Native commands cannot write. Pons checks every MCP call with the chat’s full policy even when Pons’s macOS sandbox is off. Verify native commands cannot reach `ponsd`’s socket. |
| 34 | **No native approval cards. Read-only, no network, `approvalPolicy: "never"`.** | Decline native escalation requests. Pons tool cards and owner questions remain. Delegate writes and network work to lane agents. |

Card 35 (2026-12-14): **Allow it for the tests.** A no-turn test start of
`codex app-server` may open `~/.codex/installation_id` read-write. No other
`~/.codex` write was allowed. Round 2 ran under that limit.

Decision 27 / L146 remains dismissed. It is not approval to preserve inherited
servers or to change lane-agent behavior as part of this docs-only lane.
The isolation result and remaining work are recorded above.

**Decision 36 (owner, 2026-12-14; implementation task): Build on it, fail
closed.** Use the nested enumerate-and-disable recipe before every start,
resume and future fork; check startup events and the full MCP inventory before
turn input, and shut down on any extra server. This supersedes the pending
proposal below and decision 30's waiting requirement for this recipe. It does
not authorize a separate home, inherited tools, or exposing the transport
before the remaining first-release gates. L155 step 3 adds the hidden adapter;
see SPEC's "Codex main chats" for the implemented scope.

**Original proposed card (superseded by decision 36).** "Codex 0.159.2 has no strict MCP option.
A start recipe (turn off each user server by name, turn off the apps and
plugins features, untrust the repo, then refuse to continue if anything but
Pons starts) started only Pons in every test. It lists names and cannot
override managed config. Resume is untested without a turn. Use it for the
first release?" Options: (a) keep waiting for upstream (decision 30 as is);
(b) use the recipe behind the post-start check, re-sent on every resume, and
file the upstream request; (c) as (b), but first allow one resume test. That
test must run one small turn or call `thread/archive`, and both write under
`~/.codex/sessions`. Recommended: (c), then file the request. The post-start
check refuses a chat before any model turn, and the slice is opt-in and
read-only. Resume is what every later turn uses, so it should be observed once.

## Door-less policy implementation (L155 follow-up)

Decision 33's Pons-side gate is implemented by `pons mcp --enforce
<SESSION_ID>` and `pons-api::chat::tool_policy`; see the
[SPEC](../SPEC.md#pons-tool-policy-without-a-door-268-l155). The future trusted
launcher must pass the Pons chat session id plus `PONS_CHAT`/`PONS_ACTOR` in
the server environment. No model-side argument or tool can turn this running
server's enforcement off. It requires ponsd even for reads, checks the session
on each call and approval poll, and uses the existing cards and grants.
Claude settings and callbacks share the policy; door behavior is retained.

This follow-up does not start Codex, wire its MCP config, or establish native
process isolation. The launcher must still prevent direct ponsd access and
replacement unrestricted servers. The first release remains Ask-only; the
generic enforcement path conservatively treats Auto as Ask and preserves
Full's exceptions for owner questions. General remains out of the first
Codex release even though its policy is covered by the shared settings table.

## 0.2.22 verification on macOS arm64, 2026-12-17

The implementation now covers General, project chats, steering, images and
file attachments. The historical release 1 constraints above describe
0.2.21. The current contract is in SPEC.md under Codex main chats.

Local checks used GPT-6 Sol, Codex CLI 0.159.2 and disposable Pons homes.

- A fresh project answered a single turn. A seeded project created an empty
  lane through Pons and listed it on a resumed turn.
- General ran outside Git, identified the color in an attached PNG and read
  a text attachment through the Pons approval flow.
- The stdio runner accepted a correction in the active turn. A second test
  sent an image while the model was answering, recorded one turn_input,
  and returned the image color before turn_end. Steering can take effect
  after the current generation step finishes.
- A scripted Claude session settled and archived, then a real GPT session
  answered with a fresh briefing. GPT then settled and returned control to the
  scripted Claude client. Neither switch used a live Claude subscription.
- A local Codex read-only sandbox denied both a file write and connection
  to a disposable Unix socket. The scripted transport suite also covers
  stale turns, lost replies and isolation on cold resume.

Native execution remains read-only without network. Pons policies control
tool approvals and lane agents. GPT does not have Claude's native question
tool, background command controls, or price estimates. The mobile client
was typechecked, without a device run. No release was published.

### Local 0.2.23 acceptance, December 17, 2026

Stable GPT-6 Sol created a lane, waited for a Pons question card, created a
file from the reply, then replaced the text. A resumed turn launched a timed
command, read its marker and requested Stop. General wrote its own file and
observed a second command exit successfully. Both chats recorded nonzero
API-equivalent estimates with no unknown turns. The seed checkout stayed
clean. The CLI drove the approvals and reply through a disposable daemon.
This exercises the Pons operations without enabling Codex experimental APIs.
See the main chat specification for limits and remaining device checks.

### 0.2.24 supersedes native resume, December 17, 2026

Persistent app-server sessions appeared in Recents with briefing titles.
Use an explicitly ephemeral thread for each turn, restore bounded history
from Pons after all isolation checks, and refuse persistence before input.
The stable 0.159.2 app-server accepted ephemeral start, idle read and
message injection in an isolated home with no account or model turn.
The offline contract suite checks the refusal path and successful follow-ups.
