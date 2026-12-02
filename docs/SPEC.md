# Pons v1 specification

Pons is agent-native source control. It's built for one person and many coding
agents working on the same repos at once, and later for a small team and their
agents. It keeps git as the format at the edges (GitHub, Gitea, CI and deploys
keep working) and adds what git lacks: isolated lanes for parallel agents,
nothing ever lost, and a record of who made each change, why, and in which
conversation.

The name: the pons is the part of the brain stem that relays signals between
regions (Latin for *bridge*). Pons relays work between agents, trunk and git
remotes.

## Goals

1. **Many agents in parallel, safely.** Each agent works in its own lane. Lanes
   don't see each other's half-done work, and landing one never breaks another.
2. **Nothing is lost.** What's on disk is captured without `git add` or
   `commit`. Every operation can be undone.
3. **Provenance on every change.** Actor (human or agent, plus model), the
   conversation (for example a T3 Code thread), and the intent are recorded,
   and travel with the commit into git.
4. **Review by intent.** A change is a unit of intent ("fix token refresh
   race"). Reviews start from the intent, then the diff.
5. **Switchable source of truth.** Per repo, either a git remote (GitHub) or
   Pons is authoritative, and you can flip between them.
6. **Large repos.** Comfortable at 5M+ lines of code (about 50k files), with
   the architecture still working at Linux-kernel size (about 90k files, 5 GB
   of history).
7. **API first.** Everything the CLI does is available to agents as typed tools
   (MCP), so agents never scrape `git` output.

## Non-goals for v1

- Replacing git's on-disk format (v1 stores git objects; see Storage).
- Multi-user permissions, hosted service, web UI.
- Windows support (macOS and Linux first).

## Concepts

| Concept | What it is |
|---|---|
| **Repo** | A git repository managed by Pons. State lives in `.git` (objects), `.jj` (operation log, working-copy state) and `.pons` (config and metadata). |
| **Trunk** | The branch changes land on (normally `main`). |
| **Lane** | An isolated workspace (its own directory) where one actor works on one change at a time. Starts from trunk. |
| **Change** | A unit of intent with a stable id that survives rebases and rewrites. Its content at any moment is a commit. |
| **Snapshot** | Recording what's on disk in a lane into its change. Automatic once the daemon exists. |
| **Land** | Rebase a lane's change onto the trunk tip, stamp provenance, move trunk, export to git. The lane continues with a new empty change. |
| **Provenance** | Actor, model, thread, intent. Stored in `.pons/pons.db` and as git commit trailers. |
| **Authority** | Per-repo setting: `git` (a remote is the source of truth) or `local` (Pons is). |

## Architecture

```
 agents (Claude Code, Codex, T3 Code threads) ──┐
 pons CLI / editor / future dashboard ──────────┼──► RPC + MCP (local socket / localhost)
                                                │
                                       ┌────────▼─────────┐
                                       │ ponsd (daemon)   │  file watching → auto-snapshots
                                       │                  │  lane manager, landing, rebase loop
                                       │  pons-engine     │  post-land checks
                                       │  pons-core       │
                                       └───┬─────────┬────┘
                          .git + .jj + .pons      git remotes (GitHub / Gitea)
```

In v1 milestone 1 the CLI links the engine directly. From milestone 2 the
daemon owns the repo, and the CLI and agents are clients of its API.

### Monorepo layout

```
crates/pons-core     domain types, repo config, SQLite metadata store
crates/pons-engine   repos, lanes, snapshots, landing (jj-lib + git backend)
apps/cli             `pons` binary
apps/daemon          `ponsd` binary (milestone 2)
apps/cloud           cloud tier, same API as ponsd (milestone 5)
infra/terraform      infrastructure for the cloud tier (milestone 5)
docs/                this spec and design notes
```

Shared logic goes in `crates/`; anything that ships as a binary or service goes
in `apps/`.

## Storage

Five layers, each with one job:

| Layer | v1 implementation | Later |
|---|---|---|
| 1. Object store (file contents by hash) | git objects in `.git`, via jj-lib's git backend | own content-addressed store (BLAKE3 + zstd) |
| 2. Trees (snapshots of the repo) | git trees | own trees behind the same jj-lib `Backend` trait |
| 3. Metadata (lanes, intent, provenance, landings) | SQLite at `.pons/pons.db` | Postgres for the cloud tier |
| 4. Derived data (blame, history, "why") | computed on demand | cached, incremental indexes (milestone 3) |
| 5. Working copies | one directory per lane under `~/.pons/lanes/<repo id>/` | copy-on-write clones, then a virtual filesystem |

Why jj-lib: it already provides stable change ids, an operation log with undo,
first-class conflicts, multiple workspaces on one repo, and a git backend. Its
`Backend` trait lets layers 1 and 2 be swapped later without touching callers.
The jj-lib version is pinned exactly (`=0.47.1`) because its API changes between
releases. Upgrades are deliberate.

### Metadata schema (v1)

- `lanes(name PK, path, change_id, intent, actor_kind, actor_name, actor_model, thread, status, created_at)`
- `landings(id PK, change_id, lane, commit_id, intent, actor_kind, actor_name, actor_model, thread, landed_at)`

Migrations are append-only and tracked with SQLite `user_version`.

### Provenance in git

Every landed commit carries trailers, so the history is self-describing even
without `.pons`:

```
Fix token refresh race

Pons-Change: ozqvtlvrwsoozzkqmxnlutxsvlrpwqyo
Pons-Lane: auth-fix
Pons-Actor: agent:claude@claude-opus-5-5
Pons-Thread: t3://thread/abc
```

jj also writes a `change-id` header into git commits, which keeps change ids
across a round trip through git.

## The main checkout and git

`pons init` turns the main checkout into a colocated jj workspace (the same
model as `jj git init --colocate`). Git HEAD is **detached** onto the checked-out
commit, so when a lane lands and moves `main`, the main checkout doesn't
suddenly look dirty. Read-only git commands work normally. Note that `git log`
shows HEAD, so use `git log main` to see trunk.

## Authority modes

| | `git` (default) | `local` |
|---|---|---|
| Source of truth for trunk | the git remote (e.g. GitHub) | Pons |
| Landing | lands locally, then pushes trunk; a rejected push means fetch, rebase, retry | lands locally; remotes get trunk pushed as a mirror |
| Fetching | fetch the remote before landing | remotes are never authoritative |
| Storage | can be a thin cache (milestone 4+) | full history locally |

Flipping (`pons authority set local|git`, milestone 4) is a short handoff:
freeze landings, sync both sides, switch direction, unfreeze. It's safe because
change ids are kept in git (header and trailers) and every Pons commit is an
ordinary git commit.

## API

One API, three surfaces: the CLI, RPC (for programs) and MCP (for agents).

| Operation | CLI | MCP tool |
|---|---|---|
| Initialize a repo | `pons init [path] [--lanes-dir]` | (CLI only) |
| Create a lane | `pons lane new <name> -i <intent> [--actor] [--thread]` | `pons_lane_new` |
| List lanes | `pons lanes` | `pons_lanes` |
| Lane status | `pons status [lane]` | `pons_status` |
| Snapshot now | `pons snapshot [lane]` | `pons_snapshot` |
| Set intent | `pons lane describe <name> -i <intent>` | `pons_lane_describe` |
| Land | `pons land [lane]` | `pons_land` |
| Remove a lane | `pons lane rm <name>` | `pons_lane_rm` |
| Recent landings | `pons log [-n]` | `pons_log` |
| Why does this line exist | `pons why <file>:<line>` (M3) | `pons_why` |

Every command takes `--json`. The actor defaults to `$PONS_ACTOR`, and the
thread to `$PONS_THREAD`, so an agent harness can set them once per session.
Commands run inside a lane default to that lane.

## Remote access and T3 Code

T3 Connect tunnels a T3 Code environment (its server and `/mcp` endpoint), not
other services. Pons uses that as follows:

1. `ponsd` exposes an **MCP server** on the host: stdio for local agents, and
   streamable HTTP bound to localhost.
2. You register it once with the agents T3 Code runs (for example
   `claude mcp add pons …`, `codex mcp add pons …`).
3. Any device connected to that host through T3 Connect (phone, browser, other
   desktop) drives threads whose agents call Pons tools locally. Pons never
   needs its own public endpoint for this.
4. T3 Code sets the thread link, which Pons records as provenance, so every
   landed change links back to the conversation that wrote it.

Direct remote access without an agent in between (a `pons` CLI on a laptop or a
dashboard on a phone, talking to the home daemon) is milestone 5. It uses the
same RPC over an authenticated transport (Tailscale HTTPS first).

## Scale targets

The benchmark repo is the Linux kernel (about 90k files, about 1.3M commits).
Targets on an M-series Mac with an SSD:

| Operation | Target |
|---|---|
| `pons init` on an existing clone | < 60 s (one-time history import) |
| Create a lane | < 2 s with copy-on-write clones (M4); a full checkout is acceptable in M1 |
| Snapshot with nothing changed | < 200 ms with the daemon's watcher (M2) |
| Land a small change | < 1 s |
| Disk per extra lane | about 0 until files are written (M4) |

## Milestones

**M1: engine and CLI (done).** `init` on new or existing git repos, lanes,
snapshots, landing with automatic rebase onto trunk, conflicts kept in the lane
for resolution, provenance in SQLite and in git trailers, `--json` everywhere.
End-to-end tests run against real git repos.

**M2: daemon and MCP.** `ponsd` owns each repo: file watching with debounced
auto-snapshots, one writer per repo (no lock races between agents), RPC over a
Unix socket, an MCP server (stdio and localhost HTTP), and launchd and systemd
units. The CLI becomes a client. A guide for registering with Claude Code,
Codex and T3 Code.

**M3: understanding history.** `pons why <file>:<line>` (blame through to
lane, actor and thread), history import that reads trailers back, intent-first
review (`pons review <lane>`), `pons sync` to bring lanes and the main checkout
up to the trunk tip, and post-land checks (run tests; on failure, auto-revert
or open a fix lane).

**M4: git bridge and scale.** Fetch and push for remotes, both authority modes
and the flip command, copy-on-write lanes (APFS `clonefile`, Linux reflinks),
shared build caches across lanes, and the Linux-kernel benchmark in CI.

**M5: remote and team.** An authenticated remote transport for the daemon, the
cloud tier (`apps/cloud`, same API, local daemons act as caches), Terraform,
and per-user and per-agent permissions.

## Decisions log

| Date | Decision |
|---|---|
| 2026-12-01 | Rust; Cargo workspace monorepo (`crates/`, `apps/`, `infra/`). |
| 2026-12-01 | Build on jj-lib with its git backend; pin the exact version. |
| 2026-12-01 | Metadata in SQLite; provenance duplicated into git trailers. |
| 2026-12-01 | Lanes live outside the repo (`~/.pons/lanes/<repo id>/`) so tools scanning the repo don't see them. |
| 2026-12-01 | The main checkout's git HEAD is detached at init, as in jj colocated repos. |
| 2026-12-01 | Remote access goes through T3 Code first (MCP on the host); a direct transport comes later. |
