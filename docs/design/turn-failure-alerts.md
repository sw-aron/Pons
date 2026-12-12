# Failures inside a running turn alert the watching chat (#244)

Status: built in the same change as this note. SPEC › Pons events wake the
chat (#65) › Failure alerts has the behavior as built; this note says why it's
shaped this way.

## The problem

A chat that watches another chat hears from it only at milestones:

- the general chat watching a project's main chat (L112) gets that project's
  notable notifications, its approval questions, its queued exit ending and
  answers to its own messages;
- a project's main chat watching its lane agents gets `agent_finished`,
  `checks_failed` and the rest of the Pons events (#65).

A command that fails partway through a running turn sends nothing. If it was
risky (a deploy that fails and rolls itself back, a remote session that
breaks), nobody higher up hears about it until the turn ends or someone
asks. The watcher should hear about it as it happens, without being flooded
by a chat that is working through ordinary test failures.

## Where failures are seen

Both sources are transcripts of [`ChatEntry`] lines, written by the same
stream-json parser (`StreamParser` in `crates/pons-api/src/chat.rs`). So one
detector serves both.

1. **A project's main chat.** The live turn (`chat/live.rs`, `follow` →
   `line_in`) records each `tool_call` and `tool_result` as it streams from
   Claude Code, and hands every new entry to `emit_entries`. In `ponsd` those
   become `{"type": "chat", "event": "entry"}` events, and
   `chat_events::observe` already looks at each one for the general chat. The
   failure detector hooks in there. This also covers the one-process-per-turn
   fallback (Windows, `PONS_CHAT_LIVE=0`), which emits its entries the same
   way. A runner that reattaches after a `ponsd` restart replays the log
   without recording anything, so old failures are not alerted twice.
2. **A Pons-started agent's run.** An agent's chat transcript (#67) is built
   from its run's raw log "by whoever looks", so nothing reads it while the
   run is going. `ponsd` now looks: on each notification poll (every 10 s),
   for each running agent in a repo whose chat wants failure alerts, it
   brings the agent's chat up to date (`agent_chat::new_entries`, the same
   `ingest` a `pons agent chat log` does, already redacted with the run's
   injected secrets) and passes the new entries to the detector. A run seen
   for the first time is primed from its start, but only back to when the
   follower started, so restarting `ponsd` doesn't alert failures it already
   missed. Agents whose logs aren't Claude stream-json (codex, for example)
   produce no tool results, so they get no alerts. That is a known gap.

   Two details of following matter. First, a short run can start and end
   between two polls, so finished runs are looked at too: a run that
   started after the follower did and isn't marked consumed is read from its
   start, and once a finished run's final log is read its id is kept as
   consumed (per lane), so it's read exactly once. Second, the cursor is a
   seq *of one chat*: a fresh agent chat in the lane (the old one moves to
   history) starts its seqs again, and a bare seq would wait until the new
   chat passed the old one. The follower keeps the chat's identity (its
   `created_at`) with the seq; when it changes, the whole new chat is read,
   filtered to the run's start.

Only entries inside a turn count (`turn` is set), plus a background
command's end (below), which often comes after its turn. A person's `!`
command is the person's own and doesn't count. Neither do notices, approval
cards, or the general chat's own turns.

## Background commands (#247)

Since #247 the chats move long Bash commands to the background (the
PreToolUse hook, or Claude Code's 30 s net), and Claude Code moves a
command there when its timeout runs out. Long deploys are exactly these
commands. Their `tool_result` only says the command went to the
background; the outcome arrives later as a `system` `task_notification`
(`status`, a summary like `Background command "Deploy" failed with exit
code 1`), often after the turn that started it has ended.

The stream parser therefore remembers each Bash call's command by
`tool_use` id and which tasks went to the background (`task_started` with
`is_backgrounded`, a `task_updated` patch setting it, or a result saying
"running in background with ID: X" / "moved to the background (ID: X)").
When such a task's `task_notification` arrives with a final status, it
records one `task_end` entry with the task id, the command from the call,
the status, the exit code from the summary and the summary itself. Only
the notification makes one (Claude Code sends `task_updated` with the same
status first), and only once per task, so replays and both events don't
duplicate. Foreground tasks get none: their own `tool_result` carries the
exit code, and alerting the notification too would duplicate it.

The detector counts a `task_end` with `status: failed` (or a non-zero exit
code) whether or not a turn is running. `killed` and `stopped` mean someone
stopped it (the owner's `chat_stop --background` or `chat_task_stop`, a
close), not a failure. A task the owner stopped with `chat_task_stop` has
its `task_end` set to `stopped` whatever Claude Code said (SPEC › Live
turns › Stopping one command).

Turns Claude Code starts by itself (L136 part 2b) are recorded now too:
when an `assistant` line arrives with no turn running and no batch taken
in, from a process that has taken in a message before (a `claude` that
can't do live turns prints its answer without echoing the batch, and the
fallback handles that), `live.rs` starts a turn (no messages, task "Claude Code started a turn
by itself …"), and the existing `result` branch ends it with a `turn_end`
and its cost. The `task_end` that woke it comes before the turn's start and
has no turn, which is why the detector doesn't require one for it. The
`system` `init` that precedes every turn can't be the signal: it also comes
before a sent batch's echo, and at process start before a `result` with no
turns. The chat status's `background_tasks` gained each task's `command`,
for the UI to show later.

## What counts as a failure

The detector pairs each `tool_result` with its `tool_call` by id. It keeps a
small per-source map that is cleared when the turn ends. A result counts as
a failure when any of these holds:

1. **A non-zero exit.** A shell tool's error result that starts with
   `Exit code N` (Claude Code's Bash, or `Error: Exit code N`). The code goes
   in the alert. A shell error that says it timed out counts too.
2. **An error result** (`is_error: true`) from an MCP tool other than Pons's
   own. Pons's tools report what matters as Pons events already (checks
   failing, the queue failing), and the built-in file tools' errors are the
   model's bookkeeping.
3. **Failure text** in a shell tool's *successful* result, for commands that
   exit 0 after failing: a line with the word `FAILED` in capitals, or
   `rolled back`, `rolling back`, `deploy failed` or `deployment failed` in any
   case.

False positives were the main design worry, so these are excluded:

- **Routine tool hiccups.** `<tool_use_error>` results (an `Edit` whose old
  string isn't there, a file not read yet, a malformed call), permission
  denials and the person rejecting or interrupting a call. The approval flow
  already tells the person about those, and they are the model's own
  bookkeeping.
- **Failure text the command went looking for.** The text rule applies only
  to shell results. It is skipped when the command itself contains the
  signal (`grep FAILED`, `echo "rolled back"`), and when the command reads or
  searches rather than runs (`grep`, `rg`, `cat`, `head`, `tail`, `less`,
  `sed`, `awk`, `jq`, `find`, `ls`, `diff`, `journalctl`,
  `git log|show|diff|blame|grep|reflog`), or reads a log (a `log`,
  `--log...` or `logs` word).
- **Zero counts.** `0 FAILED`, `FAILED: 0` and `FAILED=0` are summaries of
  success.
- **Lower-case `failed`.** Test runners print `0 failed` on success, so only
  the capitalized word counts. When tests do fail, the run exits non-zero,
  and rule 1 catches it.

A false positive costs at most one rate-limited alert, while a false negative
loses one. For that reason the text rule is short and only runs on shell
output.

## Rate limit

The limit is kept per receiving watcher, one budget for all the chats it
watches: the general chat (for every project's main chat it watches) and
each project's main chat (for all its lane agents). A per-source limit
gave every project and every new lane its own immediate allowance, so a
watcher of twenty failing lanes heard twenty alerts in one window.

- The first failure is sent at once.
- After that, at most one alert per window (5 minutes by default, set with
  `every_secs`). Failures inside the window are held back and counted. The
  next one after the window is sent with "N more held back since the last
  alert".
- If the window passes with failures held and no new one arrives, the latest
  held failure is sent as a trailing alert with the count. The watcher learns
  that its chats kept failing even if they then went quiet. A trailing
  alert uses the budget like any other: it starts the next window.
- The count covers every chat the watcher watches; the alert names the one
  whose failure it carries.
- The limiter lives in `ponsd`'s memory. A restart forgets it, so the worst
  case is one extra alert per watcher.

## Risky commands

A command is risky when it matches one of the watcher's risky patterns. Its
failure is **always sent**, past the window. It carries the held count,
resets the count and starts a new window, so the ordinary failures right
after it are still held.

Patterns are matched against the words of the shell command, or of the
tool's name for other tools. Words are runs of letters and digits, compared
case-insensitively. A pattern is one or more words that must appear next to
each other, and a trailing `*` matches a word prefix. `start-session` is the
two words `start session`. The default list is generic:

| Kind | Patterns |
|---|---|
| deploys | `deploy*` (deploy, deploys, deployment, `deploy.sh`), `rollout` |
| remote shells, session managers | `ssh`, `scp`, `mosh`, `ssm`, `start-session` |
| clusters and infrastructure | `kubectl`, `helm`, `terraform apply`, `terraform destroy`, `pulumi up` |
| service control | `systemctl`, `launchctl` |
| production targets | `prod`, `production` |

Generic words like `service` or `release` are left out on purpose: they show
up in file paths and build flags (`src/service.rs`, `--release`), and every
match bypasses the limit.

The setting adds and removes patterns (`risky_add`, `risky_remove`). The
watcher's `events.json` stores only the difference from the defaults, so new
default patterns reach people who have changed the list.

## The event

An alert is one line in a Pons `event` message (`source` includes
`command_failed`). It names the source, the command, how it failed, a short
excerpt and the `seq` of the `tool_result` entry, with the exact call that
opens the log there:

```
- <project>: a command failed in its main chat (seq 345): `<command>` exited 1: <excerpt> (2 more held back since the last alert). Read it there: pons_chat_log repo=<root> since=344
```

```
The agent in lane <lane>: a command failed (seq 88 of its chat): `<command>` exited 1: <excerpt>. Read it there: pons_agent_chat_log repo=<root> lane=<lane> since=87
```

A risky failure says "a risky command failed". The excerpt is built like
this:

- the command, clipped to 160 characters;
- the result's first non-empty lines, up to 300 characters, preferring lines
  that mention an error;
- **redaction**: values of the secrets in the repo's scope are replaced with
  `[secret:NAME]`, the same replacement agent logs and `pons secret run`
  output get (agent entries are already redacted with the run's own
  secrets), and anything that looks like a known key format is replaced with
  `[secret:<kind>]` (`pons_engine::secrets::detect`, the land-time scanner).

Redaction runs on the complete result before lines are selected or joined,
so multiline secret values stay intact for matching. Private-key blocks are
withheld in full. If scoped secret lookup fails, the command and excerpt
are withheld; the failure and log pointer still alert.

## Batching and delivery

Alerts go through the existing batching in `apps/daemon/src/chat_events.rs`:

- **Main chat → general chat.** An alert is only made while a general watch
  includes the project (`pons_general_watches`), and it becomes a
  `WatchEvent` (`kind: "command_failed"`) in the general chat's batch. It is
  sent after the usual 5 s window with whatever else is pending, as one
  message along with the watch's instructions. `general::deliver` drops it
  if the watch ended in the meantime, the same as other watch events.
  Delivery also rechecks the watcher's master and failure switches, so a
  pending failure alert is dropped if either was switched off.
- **Agent run → project chat.** An alert is only made while the project's
  chat wants events (it has been used and its master switch is on). It goes
  into that repo's batch next to its notifications (`agent_finished` and the
  rest, from `NotifyWatcher`), and one message carries both. A finishing or
  pausing queued exit suppresses it, as it does other events. The project
  chat's event-chain backstop (20 event messages in a row with no person)
  applies too.

Failures in a project's lane agents don't go to the general chat directly.
The project chat hears about them and decides. The general chat sees the
outcome through its own watch.

## The off switch and settings

The setting belongs to the **watcher**, in its `events.json` (the general
chat has one too, under its own chat dir):

```json
{"enabled": true, "off": [], "failures": {"enabled": true, "every_secs": 300, "risky_add": [], "risky_remove": []}}
```

- `pons chat events --failures off` turns failure alerts off for this
  watcher, risky ones included. The master `--off` turns them off as well.
  Use `--general` (MCP `repo: "@general"`) for the general chat.
- `--failure-every SECS` sets the window. `--risky-add PATTERN` and
  `--risky-remove PATTERN` change the list.
- MCP `pons_chat_events` takes the same as `failures`, `failure_every_secs`,
  `risky_add` and `risky_remove`. The JSON result gains a `failures` object
  holding the effective `risky` list.
- As with the other event switches, a chat may read these but not change
  them.

## Not covered

- Projects on another machine that the general chat watches (L117). Their
  ponsd would need to make the alerts and pass them over the machine
  stream. That is a follow-up.
- The rest of L136 part 2b: showing background tasks and self-started
  turns in the apps (the data is there: `background_tasks[].command`,
  `task_end` entries, turns without messages).
- A background command's output in the excerpt. The alert carries Claude
  Code's summary only; the output file isn't read, because it hasn't been
  through the run's secret redaction. The log pointer leads to it.
- Non-Claude agents (see above).
- Desktop and phone notifications for these alerts. They are chat events
  only.
