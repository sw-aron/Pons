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

## Vision

Pons grows into the one local environment for development, replacing the
editor (VS Code), the git client (GitHub Desktop), the agent app (T3 Code) and
ad-hoc CLIs. Source control is the core it starts from, because everything else
(editing, agents, testing, deploying) produces or consumes changes.

Two ideas beyond a single repo:

- **Cross-project development.** One intent can span several repos (for
  example an API change and its client). Pons tracks it as one multi-repo
  change: a lane in each repo, reviewed and landed together, with one
  provenance record.
- **Shared assets.** Everything a repo can carry can also be shared across
  projects: MCP servers, skills, rules and instructions, tools and scripts,
  agent definitions, and keys. Assets live in a personal (later team) library.
  Projects inherit them and can override them per repo. Secrets are never
  stored in git. They're kept in the OS keychain or a secret manager and
  referenced by name, and handed to agents and tools only when needed.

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
- Multi-user permissions beyond `ponsd`'s remote roles (see "Remote access"),
  hosted service, web UI.
- Running Pons on Windows day to day. It builds and passes its tests there
  ("Windows").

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
| **Issue** | The *why before the work*: what should be done and why, synced with GitHub Issues. A lane can be linked to one; its intent (the *why of the change*) then defaults to the issue's title, and landing comments on and closes it. See [Issues](#issues). |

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

`ponsd` owns each repo: one thread per repo runs every request in order (one
writer, no lock races between agents) and watches the main checkout and the
lanes. The CLI and the MCP server send requests to it, and run them in-process
when it isn't running (`PONS_DAEMON=auto|require|off`).

### Monorepo layout

```
crates/pons-platform what differs between operating systems (see "Windows"); the sandbox
crates/pons-core     domain types, repo config, SQLite metadata store
crates/pons-engine   repos, lanes, snapshots, landing (jj-lib + git backend)
crates/pons-api      the request type shared by CLI, daemon and MCP; the client
apps/cli             `pons` binary, including `pons mcp`
apps/daemon          `ponsd` binary
apps/desktop         the Pons app (Tauri: Rust backend + React/TypeScript)
apps/cloud           cloud tier: ponsd packaged as an always-on host (Docker, cloudflared)
infra/cloudflare     Terraform: Cloudflare Tunnel, DNS and Access in front of ponsd
infra/cloud          where the cloud host runs (Fly.io machine + volume)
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
| 5. Working copies | one directory per lane under `~/.pons/lanes/<repo id>/`, each also a git worktree; created as copy-on-write clones of the main checkout where the filesystem allows (M4) | a virtual filesystem |

Why jj-lib: it already provides stable change ids, an operation log with undo,
first-class conflicts, multiple workspaces on one repo, and a git backend. Its
`Backend` trait lets layers 1 and 2 be swapped later without touching callers.
The jj-lib version is pinned exactly (`=0.47.1`) because its API changes between
releases. Upgrades are deliberate.

### Metadata schema (v1)

- `lanes(name PK, path, change_id, intent, actor_kind, actor_name, actor_model, thread, status, created_at)`
- `landings(id PK, change_id, lane, commit_id, intent, actor_kind, actor_name, actor_model, thread, landed_at)`
- `checks(id PK, lane, change_id, commit_id, tree_id, parent_id, name, kind, status, summary, output, tester, duration_ms, created_at)` (v2)
- `lane_scopes(lane PK, globs, exclusive, updated_at)` and `approvals(id PK, lane, change_id, commit_id, tree_id, parent_id, actor_kind, actor_name, files, created_at)` (v3)
- `notes(lane PK, text, actor, change_id, updated_at)` and
  `queue(lane PK, position, status, reason, added_at, updated_at)` (v4)
- `agent_runs(id PK, lane, change_id, agent, model, kind, task, started_at, ended_at, duration_ms, exit_code, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, num_turns)` (v5)
- `issues(id PK, number UNIQUE, url, title, body, state, labels, milestone, assignee, author, created_at, updated_at, field_times, base)`,
  `issue_comments(id PK, issue_id, url UNIQUE, author, body, created_at)`,
  `lane_issues(lane PK, issue_id)`, `landing_issues(change_id PK, issue_id)` and
  `issue_sync(key PK, value)` (v6, idempotent like v4 and v5)

Migrations are append-only and tracked with SQLite `user_version`. v4 uses
`CREATE TABLE IF NOT EXISTS` and is also re-run on every open, so it holds up
however the parallel M5 branches (v3, v4, v5) are merged.

### Provenance in git

Every landed commit carries trailers, so the history is self-describing even
without `.pons`:

```
Fix token refresh race

Pons-Change: ozqvtlvrwsoozzkqmxnlutxsvlrpwqyo
Pons-Lane: auth-fix
Pons-Actor: agent:claude@claude-opus-5-5
Pons-Thread: t3code:thread/abc
Pons-Check: tests pass
Pons-Set: set-1a2b3c4d
```

`Pons-Set` is only there when the landing was part of a change set (`pons
set land`, see "Change sets").

`pons why` reads these back, so attribution survives even if `.pons` is lost
or the change was landed on another machine.
Trailer lines never count as an intent: when a commit message is only
trailers, `pons why` uses the intent Pons recorded for the change or its lane,
or none.

jj also writes a `change-id` header into git commits, which keeps change ids
across a round trip through git.

## The main checkout and git

`pons init` turns the main checkout into a colocated jj workspace (the same
model as `jj git init --colocate`). Git HEAD is **detached** onto the checked-out
commit, so when a lane lands and moves `main`, the main checkout doesn't
suddenly look dirty. `pons sync --main` moves the main checkout to the trunk tip.

Every lane is also a **git worktree** of the repo, with git HEAD kept on the
lane's base commit. `git status`, `git diff`, editors, shell prompts and agents
that expect git all work inside a lane. Pons resets the lane's git index when
the lane moves (after landing or syncing), so `git status` shows exactly the
lane's unlanded work.

Conflicts are written with git-style markers (`<<<<<<<`, `=======`,
`>>>>>>>`), which editors, merge tools and agents understand.

**Plain git still works in the main checkout.** Pons adopts what git does
there: the daemon notices HEAD or a branch moving, and so does every snapshot,
sync, new lane and land.
- **Commits made on top of trunk** are fast-forwarded onto it.
- **Commits made on an older trunk** are rebased onto the current one, along
  with any uncommitted edits.
- **Commits that would conflict** are left alone and reported. `git rebase
  <trunk>` and resolve, and Pons picks them up.
- **Commits on another branch** (`git checkout -b feature`) are the user's
  business and are never adopted.
- **Moving trunk with git itself** (`git pull` on a checked-out trunk) is
  picked up too.
- **Trunk's tip replaced outside Pons** (re-authored or amended and the
  branch moved with `git update-ref`, `git commit --amend` on a checked-out
  trunk, `git reset`) is followed, not rebased onto (#180). Pons records the
  old tip as rewritten into the new one, so lanes and the main checkout on it
  move onto the new tip as they are (their unrecorded edits are captured
  first), and git HEAD follows. With the same tree, nothing new is
  committed. Git commits made on top of the old tip are rebased onto the new
  one; the old tip itself is never carried over. If another local branch or
  tag still contains the old tip, it is left alone and only the working
  copies on it move.
- **Merge commits** (`git merge feature`, `git pull` that merges, an octopus
  merge, a merge whose conflicts the user resolved) are adopted like any other
  commit, keeping all their parents. On an older trunk the merge is rebased
  with trunk's line: the new trunk replaces its first parent and the merged
  branches stay as its other parents (a branch trunk already contains is
  dropped). The same holds when unpushed merges are rebased onto the remote
  under git authority.

Trunk's history is its first-parent line. Adopted commits on it are recorded
as landings in lane `(git)` with their git author; commits fetched from the
remote are recorded in lane `(remote)`. A merge is one landing: the commits
of the branch it merged come along as its second parent and aren't recorded
separately (git still has them).

### Paths that differ only by case (L132)

APFS and NTFS ignore case by default, so `a/Foo.h` and `a/foo.h` (the Linux
kernel has 13 such pairs) are one file there, and a checkout holds only one of
each pair: jj writes the first and skips the second, git keeps whichever it
wrote last. Folders collide the same way (with `Dir/one.txt` and `dir/two.txt`
tracked, `two.txt` lives in `Dir/` on disk), and so do a file and a folder
(`Foo` and `foo/child`: only one of them can be on disk). jj's snapshot walks
folders by name, so it used to record the missing spelling as **deleted** (and
`two.txt` as moved to `Dir/`), and landing any unrelated edit then changed
trunk.

What a snapshot sees under such paths can't be told apart from real edits, so
on a case-insensitive file system they are **frozen**:

- **Which paths.** The colliding groups come from the lane's trunk tree alone
  (the lane's parent; the target trunk when landing): entries of one folder
  whose names are equal after **Unicode full case folding** (CaseFolding.txt,
  statuses C and F, as APFS folds: `S.txt`/`ſ.txt`, `Σ.txt`/`ς.txt`,
  `ß.txt`/`ss.txt`; plus dotless `ı` to `i`, since NTFS compares upper cases).
  Every tracked path at or under a colliding entry is frozen, and so is any
  path whose folded form falls inside one (`DIR/new.txt` beside a colliding
  `Dir/` and `dir/`). Folding a little too much only freezes a little more:
  `I/` and `ı/` are frozen even on APFS, which keeps them apart. Names that
  differ only in Unicode normalization (NFC/NFD) aren't equated.
- **Snapshots** (lanes and the main checkout, with or without the daemon's
  file watcher) never record a change to a frozen path: no add, delete,
  modify or type change, in either direction. After the scan, trunk's version
  of every frozen path is put back and new frozen paths are left out; the
  working copy records that tree too, so it matches its commit and the next
  snapshot looks at those paths again. With frozen paths the watcher's list is
  ignored and every snapshot scans in full, so edits stay counted.
- **Landing** carries trunk's version of every frozen path through unchanged.
- **Loud, never silent.** `lane new` and `pons status` (and `lane show`) list
  the frozen groups (`frozen_paths` in JSON, folders ending in `/`) with a
  warning: they differ only by case, can't be changed on this disk, edit them
  on a case-sensitive one. Each snapshot also compares what's on disk under
  frozen paths with trunk and remembers what trunk can't account for
  (`.jj/pons-frozen-edits.json` in the checkout); status shows those as
  `frozen_edits` ("N edits under frozen paths won't be recorded") and
  `pons lanes` flags the lane. A checkout leaves one entry on disk per folded
  name, spelled and filled like one of trunk's paths of that name, or a file
  where trunk has a folder of that name or the other way round; anything else
  is an edit: changed contents, a new spelling, a deletion, a new file, a file
  turned into a folder. Each of trunk's frozen paths is also looked up on disk
  by its exact name, so the file system, not folding, says which names are
  one entry: nothing by that name is a deletion (APFS keeps `I` and `ı` apart,
  so the one left doesn't stand in for the other), and an entry trunk has two
  names for only on paper must hold its own contents. A lookup that fails
  counts as an edit. (An edit that turns a file into exactly the contents of
  a twin the file system equates with it, or into another of trunk's
  spellings, can't be seen, and loses nothing trunk doesn't hold.) Failing to
  write that record fails the snapshot (nothing is recorded), and an
  unreadable record is never "no edits": checkouts refuse, and status shows
  the problem as a frozen edit; landing uses the edits its own snapshot found.
- **Checkouts never overwrite them.** Those edits exist only on disk, so
  anything that rewrites a lane's or the main checkout's files (sync, undo,
  landing's conflict write-out and its move to the next change, the main
  checkout's rebase of its git commits, lanes following a rewritten trunk)
  first checks: with such edits, if it would change any frozen path it
  refuses before changing anything, naming the edits. A checkout only writes
  what it changes, so otherwise they stay on disk.
- **Landing refuses** while there are such edits, and refuses a lane whose
  recorded change touches a path frozen on the target trunk (recorded by an
  older Pons, or before trunk gave the path a case twin), naming the paths.
  `pons land --drop-frozen-edits` (MCP `drop_frozen_edits`) lands the rest
  of the lane without them; it's the owner's call, so a chat or agent run is
  refused it.

Nothing changes on a case-sensitive file system (probed once per checkout: a
mixed-case file in its `.jj` folder looked up by its upper-case name), or in a
tree without colliding names: there a case-only rename is recorded as before.
Finding the groups is one walk of trunk's tree, remembered per tree for the
process's life (the daemon starts many lanes from one trunk); it runs only on
case-insensitive file systems, for the lane view and for snapshots that saw a
change.

## Authority modes

| | `git` (default) | `local` |
|---|---|---|
| Source of truth for trunk | the git remote (e.g. GitHub) | Pons |
| Landing | fetch, land on the remote's trunk, push; a non-fast-forward rejection means fetch, rebase, retry (3 tries); with `land_via = "pr"`, lands locally and `pons publish` opens pull requests | lands locally only |
| `pons fetch` | fast-forwards trunk; unpushed landings are rebased onto new remote commits (lanes and the main checkout are carried along) | fast-forwards trunk only; never rewrites, reports divergence |
| `pons push` | happens on every land | mirrors trunk when you ask; never forces |
| Storage | can be a thin cache (later) | full history locally |

The remote is `origin` unless set with `pons authority --remote <name>`. With
no remote, both modes behave like `local`. Offline, a landing still lands
locally and reports why it wasn't pushed.

Flipping (`pons authority git|local`) reconciles first. Switching to `git`
fetches, rebases any local-only landings onto the remote, and pushes. Switching
to `local` takes whatever the remote has (fast-forward only), then stops
talking to it. It's safe because change ids are kept in git (header and
trailers) and every Pons commit is an ordinary git commit.

Under `git` authority, `land_via` in `.pons/config.toml` says how landings
reach the remote: `push` (the default, above) or `pr` (pull requests, below).
Switch with `pons authority --land-via push|pr` (MCP: `pons_authority` with
`land_via`).

Push refusals use Git's per-ref status and the remote's actual explanation
(#198). Only a non-fast-forward rejection gets the "run `pons fetch`" message
and landing retries. Protected-branch/rule refusals (`GH006`, `GH013`, protected
branch or pull-request-required messages) retain the remote's reason and offer
`pons authority --land-via pr`, then `pons publish`. The landing stays on local
trunk with `publish_pending: true`; the mode isn't changed automatically.
Other refusals preserve their reason without advising a fetch. A refusal after
fetching with `behind: 0` is not itself evidence of missing remote commits;
only Git reporting a new non-fast-forward warrants another fetch.

## Publishing through pull requests (PR mode)

When the remote's trunk is protected (pull request required, CI must pass,
squash merges only), Pons can't push trunk. With `land_via = "pr"`:

**Landing is unchanged: instant and local.** `pons land` fetches (best
effort), lands on local trunk exactly as before (provenance trailers, lanes
can sync onto it, the daemon's snapshots and undo are untouched) and doesn't
push. The landing is *unpublished*: it's on local trunk but not on
`<remote>/<trunk>`. `LandOutcome` says so with `publish_pending: true`.

**`pons publish` sends unpublished landings to GitHub oldest first, a batch
at a time (#165).** When several landings are queued, the leading ones (up
to `--batch`, default 10) go out as one pull request: one CI run tests them
together and one squash commit lands them, instead of a CI run (and a rebase
of everything behind it) per landing. `--batch 1` is one PR per landing,
which keeps every diff exactly one landing. A batch never includes a landing
that already has its own pull request (`pons set land` opens those), and a
pull request's batch is fixed once opened: landings that queue up meanwhile
go in the next one.

**Titles are short (L114).** GitHub refuses a title over 256 characters, and
an intent can be an agent's whole task. A pull request title (a batch's too)
and the squash subject, number included, are the intent's first line cut
after the last whole word that fits in 200 characters, with "…"; a single
longer word is cut hard. A cut first line is kept whole at the top of the
body, and the landing's commit message is unchanged.

1. Fetch. Take the next unit U: the leading landings recorded with the same
   pull request as the oldest one, else up to `--batch` leading landings
   that have none.
2. No pull request yet: push U's newest commit to a branch (force-pushing
   that branch is fine; trunk is never pushed): `pons/<lane>-<first 8 of
   change id>` for one landing, `pons/batch-<first 8 of the oldest's change
   id>` for several. Then `gh pr create --base <trunk> --head <branch>`.
   For one landing L: title, the first line of L's message; body, the rest
   of it, which ends with L's trailers (`Pons-Change`, `Pons-Lane`,
   `Pons-Actor`, `Pons-Thread`, `Pons-Check`). When the lane was linked to
   a GitHub issue (`pons lane new --issue 42`), a `Closes #42` line goes
   before the trailers, so merging the PR closes the issue (`pons publish
   --status --json` shows it as `issue`). For a batch: title, the landings'
   titles joined with `; ` (or "<first> and N more" past 100 characters);
   body, a numbered list of the titles, then each landing's own title and
   body as above (its `Closes #n` and its own trailer paragraph). The PR is
   recorded for every landing it carries.
3. U was rebased since its branch was pushed (the remote moved on), or a
   landing left it: push the branch again, which updates the PR and re-runs
   CI (a batch's PR body is rewritten too). If what's left needs a
   different branch (a batch shrank to one landing), the PR is closed and a
   new one opened.
4. Otherwise ask `gh pr view --json
   state,mergeStateStatus,reviewDecision,statusCheckRollup` and the trunk's
   required checks (`gh api repos/{owner}/{repo}/rules/branches/<trunk>`
   for rulesets and `…/branches/<trunk>` for classic protection, read once
   per run, best effort):
   - a check failed: U is marked `checks_failed` with the failed check names
     and the PR URL, and publishing stops;
   - a check is running or queued: "waiting on CI";
   - a required check hasn't reported yet: "waiting for required checks to
     start" (#196: Pons's own check run can finish before GitHub queues the
     workflow's checks, and merging then is refused);
   - no checks reported and GitHub doesn't say `CLEAN`: "waiting for checks
     to start";
   - GitHub says `BLOCKED`: a review is required or changes were requested:
     `blocked` right away (a person has to act); otherwise wait, since gh
     refuses to merge a `BLOCKED` PR ("the base branch policy prohibits the
     merge") and that is what a required check that isn't queued yet looks
     like. Still `BLOCKED` 10 minutes after the last check finished:
     `blocked`, naming the likely causes (a required check that never runs,
     conversation resolution, signed commits). `UNKNOWN` (GitHub still
     computing) keeps waiting even when the checks are old; only a resolved
     merge state permits a merge attempt;
   - everything passed: `gh pr merge --squash --subject "<title> (#n)"
     --body "<body with trailers>" --match-head-commit <sha>`, then delete
     the branch (Pons deletes it with `git push --delete` rather than `gh
     --delete-branch`, which also touches local branches and the checkout).
     A merge refused because required checks are still pending or expected
     goes back to waiting (`checks_pending`), not `blocked`;
   - merged outside Pons (on github.com): fine, the next fetch adopts it;
     closed without merging: U is marked `blocked`.
5. After a merge, fetch, and go on with the next unit.

**Who opens and merges (L105).** GitHub credits a squash commit to the
pull request's author, so `gh pr create` and `gh pr merge` run as the
repo's git account (its token as `GH_TOKEN`), or with gh's own login for
the system setup (or an account without a token), never with the Pons
GitHub App's installation token: the commits on trunk are authored by a
person, not `<app>[bot]`. Everything else publish does on GitHub (`gh pr
view`, `gh pr edit`, pushing and deleting the PR branch) keeps using the
repo's credentials, the App's when it covers the repo. If gh has no login
to act as, publish says so (assign an account with a token, or `gh auth
login`) instead of falling back to the App.
Create and merge clear inherited GitHub token environment variables before
applying the account's token, so the system fallback uses gh's stored login
even when the calling process has an App token in its environment.

Without `--wait`, publish goes as far as it can without waiting on CI (merge,
adopt, open the next PR) and returns `waiting: true`; run it again later.
`--wait` polls every `--interval` seconds (default 10) until everything is
published, something fails, or `--timeout` (default 1800 s) passes.
`pons publish --status` lists the unpublished landings and their state
(`unpublished`, `checks_pending`, `checks_failed`, `blocked`, `merged`) without
contacting GitHub; `pons log --json` has `published`, `publish_state`,
`pr_url`, `pr_number` and `publish_detail` on every landing (a batch's
landings share the PR). Each action in the outcome names the landing (a
batch's oldest) as `change_id`, and a batch's landings in `batch`; actions
are `opened_pr`, `pushed_branch`, `closed_pr`, `checks_pending`,
`checks_failed`, `blocked` and `merged`. MCP: `pons_publish` (`status`,
`wait`, `timeout_secs`, `batch`).

**How provenance survives the squash merge.** GitHub's squash commit S is a
new commit, so a plain fetch would rebase L onto S and leave an empty
duplicate. Instead, when fetch finds local-only trunk commits it compares
them with the remote's new commits: a landing whose `Pons-Change` trailer is
in S's message (it is, because the squash body is the landing's message;
every trailer paragraph counts, so a batch's S matches each of its
landings), or whose tree and base tree equal S's (if someone edited the
message on GitHub; for a batch, the newest landing's tree on the oldest
one's base tree), is *replaced* by S: jj records L as rewritten into S, so
lanes and the main checkout on L move onto S, later unpublished landings are
rebased onto the remote's tip, and the landing record keeps its change id,
lane and actor with `commit_id` updated to S. A batch's landings all point
at S, so none is left behind as an empty duplicate. `pons why` then
attributes S's lines to the original landing (for a batch's S, to its
newest landing: the squash doesn't say which landing wrote which line).
Another clone that fetches S records one landing per `Pons-Change` in it.
Only a leading run of landings is matched this way (publishing is oldest
first, so that's always the case); anything else is rebased as before.

**Where state lives.** PR numbers, URLs, branches, the last pushed commit and
the state are kept in `.pons/publish.json`, keyed by change id, not in SQLite,
so PR mode needs no metadata migration. Whether a landing is unpublished is
never stored: it's computed from `<remote>/<trunk>..<trunk>`.

**Where it runs.** `gh` runs in the caller's process (like checks), with the
caller's login; repo changes go through small requests (`publish_status`,
`publish_branch` with an optional `through` for a batch, `publish_record`),
so the daemon's repo thread never waits
on GitHub. `gh` missing or not logged in is a clear error. `$PONS_GH`
overrides which `gh` binary is used.

**Failure handling.** A failed check stops publishing at that landing; later
landings wait behind it. Re-running CI on GitHub and then `pons publish` picks
up the new result. A merge GitHub refuses for anything but pending checks
(e.g. a required review) marks the landing `blocked` with GitHub's message;
run `pons publish` again once it's resolved. A failed (or blocked) batch
stops at the whole batch. Publishing again with a smaller `--batch` than
the batch's PR carries (e.g. `--batch 1`) closes that PR (`closed_pr`) and
publishes its landings in smaller pull requests, which finds the landing
that broke it. Not yet handled: doing that bisection automatically. Not yet handled: fixing a failed landing by landing a follow-up
(the follow-up queues behind the failed PR); for now fix it on the PR branch
or with a new landing after removing the failed one by hand.

## Red trunk after a merge (#166)

With "require branches to be up to date" off, two pull requests that each
pass can still break trunk together. Pons notices, tells every connected
device, and offers the owner a revert.

**Watching.** When `pons publish` merges a pull request it marks the repo's
trunk as watched for two hours (`PONS_TRUNK_WATCH_SECS`); that one call is
publish's only hook. ponsd checks each watched repo every minute
(`PONS_TRUNK_INTERVAL_MS`): `gh api` (the repo's credentials) reads the
remote trunk's tip (`repos/{o}/{r}/commits/{trunk}`), its check runs and its
commit statuses. A failure makes it red, anything running pending,
otherwise green; cancelled, skipped, neutral and stale runs count for
nothing (a run cancelled by a newer push isn't a failure), and with none at
all for 15 minutes the repo has no CI on trunk and the watch ends. Green
ends the watch too. `pons trunk status --check` checks by hand.

**Suspects and culprit.** When trunk goes red (once per red streak), Pons
walks back from the tip (`repos/{o}/{r}/commits?sha=<tip>`), stopping at the
last green commit it recorded or the first older commit whose own checks
are green, looking at up to 8 older commits' checks. The commits passed on
the way are the suspects, each with its title, PR number (from `(#n)`),
lane and change id (from the `Pons-Lane` / `Pons-Change` trailers) and its
own checks. The likely culprit is the oldest suspect whose own checks are
red: the first commit to go red. It's *certain* when it sits right after a
green commit; otherwise some suspect before it never finished its checks.
(Re-running CI on intermediate commits to bisect is not done; with batching,
#165, the batch's own results can name the culprit.)

**The alert reaches every connected device.**
- This machine: the alert goes into `~/.pons/trunk-alerts.json` (the last
  100). The notification watchers (the app's and ponsd's) turn each new
  alert into a `trunk_red` notification: an OS notification from the app,
  a `notification` event on `/v1/events`, a phone push to every phone
  paired with this ponsd, and an event message in the repo's main chat
  (`trunk_red` is a chat event kind like the derived ones). ponsd also
  emits a `{"type": "trunk", "repo", "alert"}` event at once.
- Every Mac paired as a device (#134, ponsd over the tailnet): the host
  `POST`s the alert to `/v1/device/alert` with its `device-runner` token.
  The device stores it in its own inbox (with `from` set), so its app shows
  it and its ponsd pushes it to the phones paired with it. SSH machines have
  no ponsd and aren't told. A device doesn't forward alerts (no loops), and
  a device's own trunk alerts don't reach its host: it holds no token for
  the host.
- Device delivery errors redact the bearer token before reaching command
  output or daemon logs, including errors that echo the request header.
- Text: the notification title is names only ("Trunk is red: tests failed
  on main · likely rename-foo (#201)"), so pushes use it as is; the body
  (app, chat, `/v1/events`) adds commit titles and the other suspects.
  Pushes' body is "Open Pons to see the suspects and revert."
- Clicking it in the app opens the repo's Activity › Landed, whose "Trunk
  is red" section lists the suspects (culprit marked, with agents'
  proposals) and a Revert button per suspect. A phone push opens the
  repo's chat. Received alerts for repos not registered here open nothing
  in particular (their repo is the host's).

**Revert: proposed by agents, done by the owner.**
- `pons trunk propose-revert [target] --reason` (MCP
  `pons_trunk_propose_revert`) records who proposes reverting which suspect
  and why, in `~/.pons/trunk.json`; it reverts nothing. The main chat and
  lane agents may call it without asking (it's in `PONS_LANE_TOOLS`); the
  chat's prompt tells it to look at `pons_trunk_status` and propose.
- `pons trunk revert [target]` (MCP `pons_trunk_revert`, which needs
  `confirm_human=true`; the app's Revert button) is the owner's: refused for
  `agent:` actors (an agent harness's `$PONS_ACTOR`), and in `OWNER_ONLY` so
  no chat or agent run may call it. It needs PR mode (git authority with
  `land_via = "pr"`): landing pushes trunk in push mode, even with
  `--no-publish`, so before fetching or making a lane it refuses ("trunk
  revert publishes through a pull request; this repo lands by pushing trunk.
  Switch with `pons authority --land-via pr`, or revert by hand in a
  lane."), as it does for local authority or no remote. It never changes the
  repo's authority; the MCP tool and the app's button (which shows the
  message) get the same refusal. Then it fetches, makes a `revert-<sha>` lane
  ("Revert "<title>"", saying which checks failed and which commit it
  reverts), applies the commit's diff in reverse (`git diff <sha>^ <sha> |
  git apply -R`; if it doesn't apply cleanly the lane stays for a person to
  finish), then tests and lands it like `pons land --test` (plain land when
  no checks are configured, `--no-test` to skip) and publishes it without
  waiting (`--no-publish` to skip). Target: a suspect's sha, change id, lane
  or `#PR`, or any trunk commit's sha; default the culprit. The reverted
  commit's proposals are cleared; the alert clears when trunk is green.
- Publishing doesn't pause while trunk is red.

**State.** `~/.pons/trunk.json`, keyed by repo root: the watch window, the
last head, health and failed checks, the last green commit, the open alert,
proposals, when it was last checked and the last error. `pons trunk
status|alerts|propose-revert|revert` and the MCP tools `pons_trunk_status`
(`check`), `pons_trunk_alerts`, `pons_trunk_propose_revert`,
`pons_trunk_revert` cover it; `pons_trunk_status` and `pons_trunk_alerts` are
reads.

## Issues

An issue is the *why before the work*; a lane's intent is the *why of the
change*. Pons keeps issues in the repo (`.pons/pons.db`, schema v6) so they
work offline and agents can pick them up, and syncs them both ways with
GitHub Issues.

**Model.** An issue has a local id, an optional GitHub number and URL, title,
body, state (`open`/`closed`), labels (map 1:1 to GitHub labels, so
`P1: high` or `area: engine` are just labels), milestone, assignee, author,
created/updated times, and comments (author, body, time; a comment's GitHub
URL once it's there). Issues are referred to as `#42` once on GitHub and
`L3` before (a bare `42` means GitHub #42, else local L42). `--json` output
has `id`, `number`, `url`, `key`, the fields, `comments` and `pending_sync`
(local changes GitHub doesn't have yet).

**Commands.** `pons issue new -t <title> [-b body] [-l label]... [-m
milestone] [-a assignee]`, `pons issue list [--state open|closed|all]
[--label] [--milestone]` (open by default), `pons issue show <n>`, `pons
issue edit <n> [-t] [-b] [--add-label]... [--remove-label]... [-m] [-a]`,
`pons issue comment <n> -b ...`, `pons issue close <n> [-c comment]`, `pons
issue reopen <n>`, `pons issue sync`. All are local and instant except sync.

**Sync** (`pons issue sync`) runs `gh` in the caller's process, like `pons
publish` (same `$PONS_GH` override, same clear error when `gh` is missing or
logged out). The GitHub repo comes from the git remote's URL (`owner/repo`;
`host/owner/repo` for GitHub Enterprise).

1. Pull every issue updated since the sync cursor (all of them the first
   time), open and closed, with labels, milestone, assignee and comments
   (`gh issue list --state all --json ... [--search updated:>=<cursor>]`).
2. Merge each with its local copy, per field, three-way against `base` (the
   fields as last agreed with GitHub): changed only locally is pushed,
   changed only on GitHub is taken, changed on both goes to the **last
   writer** (the field's local edit time, kept in `field_times`, against
   GitHub's `updatedAt`; a tie goes to GitHub). Issues GitHub didn't return
   are unchanged there, so only local edits matter.
3. Push: local-only issues are created (`gh issue create`, which gives them
   their number), edited fields go out with `gh issue edit`, state with `gh
   issue close|reopen`, and comments without a GitHub URL with `gh issue
   comment` (the printed URL is stored, so they're never sent twice).
   Comments pulled from GitHub are matched by URL.
4. Store the results and move the cursor to the newest `updatedAt` seen. If
   any issue failed (a label that doesn't exist on GitHub, say), the others
   are still stored, the cursor stays put and the failure is reported; the
   next sync retries it.

Nothing is ever deleted on either side.

**Intent link.** `pons lane new <name> --issue 42` (MCP `pons_lane_new`
`issue`) links the lane to the issue; without `-i` the issue's title is the
intent. `pons agent start <lane> --issue 42 [-t task]` does the same and
puts the issue's key, title, URL, labels and body in the agent's prompt.
`lane show`, `lanes`, `status` and `review` include `issue` (`id`, `key`,
`number`, `title`, `url`, `state`, `labels`), so the issue's labels show on
the lane. When the lane lands, Pons adds a comment "Landed in <commit> by
<actor>" to the issue and, unless the landing waits on a pull request (PR
mode, where the PR body's `Closes #42` closes it on merge), closes it
(`close_issues_on_land = true` in `.pons/config.toml` is the default; set it
to `false` to only comment). `LandOutcome` has the `issue`. The link moves
from the lane to the landing, so the lane's next change starts unlinked.
Landing records this locally; `pons land` (and `pons_land`) then try an
issue sync right away and, offline, leave it for the next `pons issue sync`.

**Agents.** `pons_issue_list` and `pons_issue_show` to pick work up,
`pons_issue_new`, `pons_issue_edit`, `pons_issue_comment`,
`pons_issue_close` (with an optional closing comment), `pons_issue_reopen`
and `pons_issue_sync`. Issue writes from MCP default to `$PONS_ACTOR`, else
`agent:unknown`, as the author.

## API

One API, three surfaces: the CLI, RPC (for programs) and MCP (for agents).

| Operation | CLI | MCP tool |
|---|---|---|
| Initialize a repo | `pons init [path] [--lanes-dir]` | `pons_init` |
| Clone a repo, start Pons, register it | `pons clone <url> [dest]` | `pons_clone` (`url`, `dest`) |
| Make a folder, git init, start Pons, register it | `pons create <path>` | `pons_create` |
| Create a lane | `pons lane new <name> -i <intent> [--issue <n>] [--actor] [--thread]` | `pons_lane_new` (`issue`) |
| List lanes | `pons lanes` | `pons_lanes` |
| Lane status | `pons status [lane]` | `pons_status` |
| Snapshot now | `pons snapshot [lane]` | `pons_snapshot` |
| Set intent | `pons lane describe <name> -i <intent>` | `pons_lane_describe` |
| Lane scope | `pons lane new … --scope <glob> [--exclusive]`, `pons lane scope <name> [--set <glob>…] [--clear] [--exclusive\|--shared]` | `pons_lane_new` (`scope`, `exclusive`), `pons_lane_scope` |
| Approve protected changes (humans only) | `pons approve [lane] [--actor human:<name>]` | `pons_approve` (`confirm_human: true`) |
| Land | `pons land [lane] [--test] [--fix [--agent] [--model]] [--allow-secret <file:line>]...` | `pons_land` (`test`, `fix`, `agent`, `model`, `allow_secrets`) |
| Remove a lane (its private folder is archived; `--if-finished`: only if it's still finished when removed) | `pons lane rm <name> [--if-finished]` | `pons_lane_rm` |
| Delete build output from a lane or every finished lane | `pons lane clean [<lane>\|--finished] [--dry-run]` | `pons_lane_clean` (`lane`, `finished`, `dry_run`) |
| What lanes cost on disk (files, folders, bytes, blocks, build output, stat cache, git index) | `pons lane cost [<lane>]` | `pons_lane_cost` (`lane`) |
| Build output cleanup settings (changing them is the owner's) | `pons lane-cleanup [on\|off] [--paths a,b\|--reset]` | `pons_lane_cleanup` (`enabled`, `paths`, `reset`) |
| Free space: the disk guard's state (volumes, thresholds, what's reclaimable, whether starts are refused) | `pons disk-guard show [--reclaimable]` | `pons_disk_guard` (`reclaimable`) |
| Clean finished lanes where free space is below the warning line | `pons disk-guard clean` | `pons_disk_guard_clean` |
| Disk guard settings and the start override (the owner's) | `pons disk-guard set [on\|off] [--warn-percent] [--warn-gb] [--act-percent] [--act-gb] [--reset]`, `pons disk-guard override [--minutes N\|--end]` | `pons_disk_guard_set` (`enabled`, `warn_percent`, `warn_gb`, `act_percent`, `act_gb`, `reset`, `allow_starts_minutes`, `end_override`) |
| Build cache: what it holds; settings (changing them is the owner's) | `pons build-cache [on\|off] [--max-gb N]` | `pons_build_cache` (`enabled`, `max_gb`) |
| Recent landings | `pons log [-n]` | `pons_log` |
| Move onto the trunk tip | `pons sync [lane] [--main]` | `pons_sync` |
| Why does this line exist | `pons why <file>[:<line>] [--lane\|--trunk]` | `pons_why` |
| Review a change | `pons review [lane] [--stat]` | `pons_review` |
| Lanes that change the same lines | `pons overlaps [lane]` | `pons_overlaps` |
| What a conflicted lane collides with | `pons conflicts [lane] [--fix [--agent] [--model]]` | `pons_conflicts` (`fix`, `agent`, `model`) |
| Run checks | `pons test [lane] [--fix [--agent] [--model]]` | `pons_test` (`fix`, `agent`, `model`) |
| What agent runs used (tokens, time, estimated API-equivalent cost) | `pons cost [--lane] [--since <days>]` | `pons_cost` |
| Ask about the code | `pons ask "<question>" [--lane] [--agent] [--model] [--context-only]` | `pons_ask` |
| List files | `pons files [lane] [--trunk]` | `pons_files` |
| Start an agent in a new lane | `pons agent start <lane> -t <task> [--issue <n>] [--agent claude\|codex] [--model] [--scope <glob>…] [--exclusive]` | `pons_agent_start` (`issue`) |
| Agents and their output | `pons agent list\|log\|stop` | `pons_agents`, `pons_agent_log`, `pons_agent_stop` |
| Queue an agent in a lane (coder → tester → reviewer) | `pons agent start <lane> -t <task> --queue [--role] [--tier] [--continue-on-failure]` | `pons_agent_start` (`queue`, `role`, `tier`, `continue_on_failure`) |
| A lane's agent queue | `pons agent queue <lane> [--resume]`, `pons agent unqueue <lane> <id>` | `pons_agent_queue` (`resume`), `pons_agent_unqueue` |
| Message the repo's main chat | `pons chat send "<message>" [--wait] [--subscription] [--model] [--effort] [--attach <path>…] [--actor]` | `pons_chat_send` (`subscription`, `model`, `effort`, `attachments`, `actor`) |
| The main chat's transcript | `pons chat log [--since <seq>] [--limit N] [-f]` | `pons_chat_log` (`since`, `limit`, `wait_ms`) |
| Open the main chat (its session, created if none; the agent waits for the first message) | `pons chat open [--limit N]` | `pons_chat_open` (`limit`) |
| Main chat state, stop, new session | `pons chat status\|stop [--clear-queue] [--background]\|reset` | `pons_chat_status`, `pons_chat_stop` (`clear_queue`, `background`), `pons_chat_reset` |
| Take back a queued chat message (#183) | `pons chat unsend <id> [--actor]` | `pons_chat_unsend` (`id`, `actor`) |
| Stop one of the chat's background commands, not the turn (owner only, L136 part 2b) | `pons chat task stop <id>` | `pons_chat_task_stop` (`id`, `actor`) |
| Read back a chat message's stored attachment (#199) | `pons chat attachment <message> [index] [--full] [--max N] [--out <file>]` | `pons_chat_attachment` (`message`, `index`, `full`, `max`) |
| The general chat, not tied to a repo (L112) | `pons chat --general <subcommand>` | every `pons_chat_*` tool with `repo: "@general"` |
| Every repo chat's state, agents and the watches (L112); on General's computer, the owner's other computers' projects too (L117) | `pons general status` | `pons_general_status` (ponsd's `general_machines` adds `machines`) |
| The general chat's watches | `pons general watches` | `pons_general_watches` |
| Watch projects (their events go to the general chat) | `pons general watch <repo>… -m <instructions>` | `pons_general_watch` (`repos`, `instructions`) |
| Stop watching | `pons general unwatch [<repo>…] [--id N] [--all]` | `pons_general_unwatch` (`id`, `repos`, `all`) |
| Message a repo's main chat as the general chat | `pons general send <repo> <message> [--actor]` | `pons_general_send` (`repo`, `message`) |
| Read a chat on another of the owner's computers, as the general chat (L117) | none (General's tool) | `pons_chat_log`, `pons_chat_status` with a project reference as `repo` (ponsd's `general_remote`) |
| Decisions waiting for the owner (L116) | `pons chat decisions [--all]` | `pons_decisions` (`all`) |
| Answer or dismiss one (a person only) | `pons chat decision answer <id> <option>\|-m <text>`, `pons chat decision dismiss <id>` | `pons_decision_answer` (`id`, `option` or `text`), `pons_decision_dismiss` (`id`) |
| Record, withdraw, mark as answered in the chat | `pons chat decision add <question> -o <label[=description]>… [--recommend --reason --context]`, `withdraw <id>… [--reason]`, `mark <id> <answer> [--message <seq>]` | `pons_decision_add` (`decisions`), `pons_decision_withdraw` (`ids`, `reason`), `pons_decision_mark` (`id`, `answer`, `message`) |
| End the chat session (settle lanes, summary, archive) | `pons chat end [--wait]` | `pons_chat_end` |
| End your own session after this handoff turn (L163) | `pons chat handoff-end` | `pons_chat_handoff_end` (no arguments) |
| Chat sessions: list, show, delete | `pons chat sessions\|show <id>\|delete <id>` | `pons_chat_sessions`, `pons_chat_show` (`id`), `pons_chat_delete` (`id`) |
| The briefing a fresh chat session gets | `pons chat briefing` | `pons_chat_briefing` |
| Preview a lane (dev server on its own port) | `pons preview start <lane> [--cmd <command>] [--timeout <s>]` | `pons_preview_start` (`command`, `timeout_secs`) |
| Previews and their output | `pons preview list [--all]\|status <lane>\|stop <lane>\|logs <lane> [--kb]` | `pons_previews` (`all`), `pons_preview_status`, `pons_preview_stop`, `pons_preview_logs` (`kb`) |
| Known repos | `pons repos list\|add\|rm` | `pons_repos`, `pons_repo_add`, `pons_repo_remove` |
| Store a secret (keychain) | `pons secret set <NAME> [--repo <path>\|--global] [--from-env VAR] [-d]` (value on stdin) | `pons_secret_set` (`from_env`; `value` only with `allow_inline`) |
| List secrets (never values) | `pons secret list` | `pons_secret_list` |
| Delete a secret | `pons secret rm <NAME>` | `pons_secret_remove` |
| Grant / revoke a secret | `pons secret grant <NAME> --to <selector>`, `pons secret revoke <NAME> --from <selector>` | `pons_secret_grant` (`confirm_human`), `pons_secret_revoke` |
| Rotate a secret | `pons secret rotate <NAME> [--from-env VAR]` | `pons_secret_rotate` |
| Import a `.env` | `pons secret import-env <path> [--repo\|--global] [--replace]` | `pons_secret_import_env` |
| Run with secrets | `pons secret run [--lane L] [--secret NAME]... [--timeout SECS] -- <cmd...>` | `pons_secret_run` (`secrets`; output redacted) |
| Ask the owner for a secret (a card in the chat, L120) | `pons secret ask <NAME> --reason <why> [--scope chat\|lane\|project] [--lane L]` | `pons_secret_ask` |
| List a chat's secret requests (never values) | `pons secret requests [--lane L] [--all]` | `pons_secret_requests` |
| Fill / decline a secret request (owner only) | `pons secret fill <id> [--scope] [--expires once\|1h\|24h\|until-deleted] [--from-env VAR]` (value on stdin), `pons secret decline <id>` | `pons_secret_fill` (`from_env`; `value` only with `allow_inline`), `pons_secret_decline` |
| Delete a saved secret from a request | `pons secret delete <id>` | `pons_secret_delete` |
| MCP connections (L127; never tokens) | `pons mcp-connection list`, `pons mcp-connection add <name> <url> --auth secret:<NAME>\|oauth [--transport http]`, `pons mcp-connection rm <name>` | `pons_mcp_connection_list`, `pons_mcp_connection_add`, `pons_mcp_connection_remove` |
| Which repos may use an MCP connection (owner only) | `pons mcp-connection grant\|revoke <name> [--repo <path>\|--all]` | `pons_mcp_connection_grant` (`confirm_human`), `pons_mcp_connection_revoke` |
| Sign in to an OAuth MCP connection (owner only; ponsd) | `pons mcp-connection sign-in <name> [--no-browser] [--no-wait]` | `pons_mcp_connection_sign_in` (`confirm_human`, `open`) |
| An MCP connection's status (connected, expired, never signed in; a sign-in under way; with `--check`, whether its server answers: owner only) | `pons mcp-connection status <name> [--check]` | `pons_mcp_connection_status` (`check`) |
| Connectors: the CLIs' MCP servers and status (L143; never tokens) | `pons connector list [--refresh]` | `pons_connectors` (`refresh`) |
| Add / remove a CLI's MCP server (the owner's config: a run asks first) | `pons connector add <name> <url> [--client claude\|codex]…`, `pons connector rm <name> [--client] [--scope] [--project]` | `pons_connector_add`, `pons_connector_remove` |
| Ask the owner to sign in to a connector (a card in the chat) | `pons connector ask <name> --reason <why> [--client]… [--lane L]` | `pons_connector_signin` |
| Sign in / cancel / sign out of a connector (owner only; ponsd runs the CLI) | `pons connector sign-in <name> [--client] [--scope] [--project] [--request <id>] [--no-wait]`, `pons connector cancel <name> --client C [--scope] [--project]`, `pons connector sign-out <name> --client C [--scope] [--project]`, `pons connector decline <id>` | none: the owner's, on the host (agents ask with `pons_connector_signin`) |
| Git accounts (never tokens) | `pons account list`, `pons account show` (this repo's) | `pons_account_list`, `pons_account_show` |
| Add a git account | `pons account add [<id>] [--name] [--email] [--login] [--host] [--ssh-key] [--label] [--token-stdin\|--token-env VAR]`, `pons account import-gh [<user>] [--list]`, `pons account login [--client-id [--save-client-id]]` | `pons_account_add` (`token_from_env` only), `pons_account_import_gh`, `pons_account_gh_logins`, `pons_account_login_start` + `pons_account_login_poll` |
| Remove / default git account | `pons account rm <id>`, `pons account default [<id>\|--clear]` | `pons_account_remove`, `pons_account_default` |
| A repo's git account | `pons account use <id\|system>`, `pons account use --clear` | `pons_account_use` |
| Shared-assets inventory | `pons assets [list]` | `pons_assets` |
| Assets library | `pons library list [--kind]`, `pons library add <kind> <name> --from <path> [--entry] [--force]`, `pons library show <kind:name>`, `pons library rm <kind:name>` | `pons_library_list`, `pons_library_add`, `pons_library_show`, `pons_library_remove` |
| Library profiles | `pons library profile new <name> -i <ref>... [-d] [--force]`, `pons library profile edit <name> [--add <ref>]... [--remove <ref>]... [-d]`, `pons library profile list` | `pons_library_profile_new`, `pons_library_profile_edit`, `pons_library_profile_list` |
| What a repo inherits | `pons assets inherit [<ref>...] [--remove\|--disable\|--enable <ref>]...` | `pons_assets_inherit` |
| Materialize inherited assets | `pons assets apply [--tool claude\|codex\|all] [--dry-run] [--force] [--inherit <ref>]...` | `pons_assets_apply` |
| Repos drifted from their inheritance | `pons assets drift` | `pons_assets_drift` |
| Adopt plain git commits (automatic) | `pons adopt` | `pons_adopt` |
| Fetch / push the git remote | `pons fetch`, `pons push` | `pons_fetch`, `pons_push` |
| Add a git remote | `pons add-remote <url> [--name origin]` | `pons_add_remote` |
| Take a landing back off trunk | `pons unland <lane> [--change <id>]` (default: the lane's newest landing; refused once it is on the remote or trunk moved past it) | `pons_unland` |
| Who owns trunk | `pons authority [git\|local] [--remote]` | `pons_authority` |
| Checkpoints of a lane's change | `pons checkpoints [lane]` | `pons_checkpoints` |
| Rewind a lane | `pons undo [lane] [--to <commit>]` | `pons_undo` |
| Scan for secrets | `pons scan [lane]` | `pons_scan` |
| Handoff note | `pons note <lane> ["text"] [--clear]` | `pons_note` |
| Landing queue | `pons queue add <lane>...\|list\|rm <lane>\|run` | `pons_queue_add`, `pons_queue_list`, `pons_queue_remove`, `pons_queue_run` |
| Issues | `pons issue new -t <title> [-b] [-l <label>]... [-m] [-a]`, `pons issue list [--state] [--label] [--milestone]`, `pons issue show\|edit\|comment\|close\|reopen <n>` | `pons_issue_new`, `pons_issue_list`, `pons_issue_show`, `pons_issue_edit`, `pons_issue_comment`, `pons_issue_close`, `pons_issue_reopen` |
| Sync issues with GitHub | `pons issue sync` | `pons_issue_sync` |
| Change sets (lanes across repos) | `pons set new <name> -i <intent> --repo <r>... [--actor] [--thread] [--scope <glob>...] [--exclusive]`, `pons set attach <set> --repo <r> [--lane]`, `pons set detach <set> --repo <r>`, `pons set list`, `pons set rm <set>` | `pons_set_new`, `pons_set_attach`, `pons_set_detach`, `pons_set_list`, `pons_set_remove` |
| Combined review of a set | `pons set status <set>` | `pons_set_status` |
| Land a set (all or nothing) | `pons set land <set> [--no-publish]` | `pons_set_land` (`publish`) |
| Create a root task | `pons task new <goal> [--lane L] [--step tester\|reviewer]... [--max-attempts N] [--max-agents N] [--scope G]...` | `pons_task_new` |
| Split a task into sub-tasks (starts agents) | `pons task split <task> -g <goal>... [--coordinator [--step R]...] [--lane L] [--scope G]... [--agent A] [--model M] [--effort E] [--tier T]` | `pons_task_split` (`tasks: [{goal, coordinator, lane, scope, steps}]`) |
| One task with its sub-tasks | `pons task status <task>` | `pons_task_status` |
| Every task as a tree | `pons task tree` | `pons_tasks` |
| Start the next task-level step, or mark done/failed | `pons task step <task> [role] [--done\|--fail why] [--note text]` | `pons_task_step` (`role`, `mark`, `note`) |
| Retry a failed worker (attempt B) | `pons task retry <task> [--reason why] [--agent A] [--model M] [--effort E]` | `pons_task_retry` |
| Land a task as one unit | `pons task land <task> [--no-publish]` | `pons_task_land` |
| Forget a task tree | `pons task rm <task> [--stop]` | `pons_task_remove` |
| Serve MCP on stdio | `pons mcp` | n/a (it is the MCP server) |
| Manage the daemon | `pons daemon install [--ponsd <path>]\|uninstall\|restart\|status` | `pons_daemon_install` (`ponsd`), `pons_daemon_uninstall`, `pons_daemon_restart`, `pons_daemon_status` |
| Serve remote clients over HTTP | `pons daemon serve-remote [--listen <addr> \| --tailscale [--port <n>] \| --off] [--cf-team-domain --cf-aud] [--no-cf-access]` | `pons_daemon_serve_remote` (`tailscale`, `port`) |
| Remote device tokens | `pons remote token create --name <device> [--scope read\|write\|admin]`, `pons remote token list`, `pons remote token revoke <id>` | `pons_remote_token_create`, `pons_remote_token_list`, `pons_remote_token_revoke` |
| Remote access status | `pons remote status` | `pons_remote_status` |
| Devices: pair over Tailscale | `pons device code [--url]` (host), `pons device join <code> [--name] [--url]` (new machine) | `pons_device_code`, `pons_device_join` (`code_env`; both owner only, `confirm_human`) |
| Devices: add over SSH | `pons device add-ssh <target> [--name]` | `pons_device_add_ssh` (owner only) |
| Devices: list, edit | `pons device list [--probe]`, `pons device rm\|rename\|label ...` | `pons_devices`, `pons_device_remove`, `pons_device_rename`, `pons_device_label` (owner only) |
| Your machines (L117): list; let a removed one back in; have General live on one | `pons machines [list]`; `pons machines allow <machine>`; `pons machines general <machine>` | `pons_machines` (read only); the other two are owner only, with no tool |
| Where a repo's checks run | `pons device route [--checks <target>]... [--clear]` | `pons_device_route` (changes owner only) |
| Store a token made elsewhere (a cloud host's deploy secret) | `pons remote token import --name <n> [--scope] [--from-env VAR]` (token on stdin) | `pons_remote_token_import` (`from_env` only) |
| Connect to a cloud host | `pons cloud connect <url> [--host] [--token-env VAR] [--cf-client-id ID --cf-secret-env VAR]` (token on stdin) | `pons_cloud_connect` (`token_env`, never a value) |
| Cloud hosts: status, disconnect | `pons cloud status\|disconnect [--host]` | `pons_cloud_status`, `pons_cloud_disconnect` |
| Repos on a cloud host; have it clone one | `pons cloud repos [--host]`, `pons cloud host-clone <git url> [--as <name>] [--host]` | `pons_cloud_repos`, `pons_cloud_host_clone` |
| Clone a repo from a cloud host | `pons cloud clone <repo> [dest] [--host]` | `pons_cloud_clone` |
| Remote permissions | `pons remote user list`, `pons remote user set <principal> --role viewer\|contributor\|maintainer\|owner [--repo <path>]`, `pons remote user rm <principal> [--repo <path>]` | `pons_remote_user_list`, `pons_remote_user_set`, `pons_remote_user_remove` |
| May a principal do an action | `pons remote can <principal> <action> [--repo <path>] [--scope read\|write\|admin]` | `pons_remote_can` |
| Notification settings | `pons notify list`, `pons notify set <kind> on\|off`, `pons notify test [kind] [--dry-run]` | `pons_notify_list`, `pons_notify_set`, `pons_notify_test` (`dry_run`) |

**Baseline rule: everything a user can do is also an MCP tool.** A unit test
in `apps/cli` walks every CLI command and fails if one has no MCP tool.

Every command takes `--json`. The actor defaults to `$PONS_ACTOR`. The thread
defaults to `$PONS_THREAD`, else the T3 Code thread the command runs in
(`$T3CODE_THREAD_ID`, recorded as `t3code:thread/<id>`), so agents in T3 Code
link their changes to their conversation without doing anything. Commands run
inside a lane default to that lane.

### Daemon protocol

`ponsd` listens on a Unix socket (`~/.pons/ponsd.sock`, mode 0600, or
`$PONS_SOCKET`; on Windows a named pipe, see "Windows"). Each line from a client is a JSON envelope:
`{"id": 1, "repo": "<any path in the repo or a lane>", "method": "land", "params": {"lane": "x"}}`.
Each reply line is `{"id": 1, "result": ...}` or `{"id": 1, "error": "..."}`.
Methods match the `Request` enum in `crates/pons-api`, and `PROTOCOL_VERSION`
is bumped for breaking changes. The same envelopes go over HTTP to
`POST /v1/rpc` for remote clients (see "Remote access").

**Version handshake and old daemons (#103).** `version` (no params, no repo)
answers like `ping` plus `binary`, the running daemon's executable;
`Client::daemon_version` sends it and falls back to `ping` for daemons
older than 0.2.2, which don't know it. A line ponsd can't parse (say a
method an older ponsd doesn't have) gets a reply with id 0 and `bad
request: ...`. When `Client::call` sees id 0, or an `unknown variant`
error, it asks the daemon's version on the same connection and returns
"ponsd v0.2.1 (from <binary>) couldn't read this request: the background
service is probably older than this client (v0.2.2). Fix: run `pons daemon
install` ..." with the daemon's own message (shortened) at the end, rather
than "replied to request 0 instead of 1". With the same version on both
sides it says so instead of blaming the age. `pons daemon status` shows the
running binary when it differs from the service's, and a note when ponsd's
version isn't this `pons`'s.

### Watched snapshots

A full snapshot stats every file in the workspace (0.4 s on the Linux kernel).
`ponsd` watches every workspace anyway, so snapshots it runs only look at the
paths its watcher saw change since the last snapshot, the way git's
`core.fsmonitor` and jj's watchman support work (issue #12). This applies to
every snapshot of a watched workspace in the daemon: auto-snapshots and
requests (`pons snapshot`, and the snapshot other requests such as `lanes`
and `land` take first). The CLI running in-process (`PONS_DAEMON=off`, or no daemon)
always does full snapshots.

- **Recording.** The watcher (notify: FSEvents on macOS, inotify on Linux)
  reports to `apps/daemon/src/watch.rs` with no debounce. Each changed path
  goes into its workspace's pending set (the most specific workspace, in case a
  lane lives inside the repo). Reads, `.jj`, `.git` and `.pons` are ignored.
  The repo thread does its own debounce for auto-snapshots: a workspace is
  snapshotted once its events have been quiet for `--debounce-ms` (300 ms),
  or at most ten debounce periods after its first unsnapshotted event, so a
  busy build can't hold the snapshot back forever.
- **Syncing.** Before each snapshot the daemon writes a cookie file into the
  workspace's `.jj` and waits for the watcher to report it (as watchman does).
  Events arrive in order, so once the cookie arrives every change made before
  the snapshot started has been recorded: an edit followed at once by
  `pons snapshot` is never missed. Then it takes the pending set (anything
  changing after that goes into the next one).
- **Handing over.** The engine passes the paths to jj-lib's working copy as
  fsmonitor changed files (`FsmonitorSettings::Test`, through
  `pons_engine::FsMonitor`). jj-lib then visits only those paths and their
  parent directories. Each path is passed as `<path>/.gitignore`, which makes
  jj-lib rescan the path and everything under it: a renamed, moved or deleted
  directory, or one created with files in it, is covered even though only the
  directory produced an event.
- **Full scans instead**, when the list can't be trusted: the first snapshot
  of a workspace since the daemon started watching it; a watcher error; a
  rescan notice (inotify queue overflow, FSEvents dropping events); any
  `.gitignore` change, or `.git/info/exclude` (all workspaces); more than 20,000
  pending paths; a cookie that doesn't arrive within 2 s; a failed snapshot;
  and a working copy whose tree isn't the one the daemon's last snapshot left
  (a checkout, sync, land or undo rewrote it). As a safety net against events
  the OS loses without saying so, every workspace also gets a full scan every
  15 minutes, in the background.
- **Reporting.** Snapshot results through the daemon carry `watched_paths`
  (how many paths were checked; absent after a full scan). The daemon logs
  each auto-snapshot as `snapshotted <lane> (N watched path(s), ms)` or
  `(full scan: <reason>, ms)`. `PONS_TIMING=1` on `ponsd` prints each
  snapshot's phases (`load`, `lock`, `watcher sync`, `scan`, `save` or
  `record`).

### Registering the MCP server

```sh
claude mcp add pons -- pons mcp
codex mcp add pons -- pons mcp
```

Every tool takes an optional `repo` path, defaulting to the directory the
server was started in. An agent harness should set `PONS_ACTOR` (for example
`agent:claude@claude-opus-5-5`) and `PONS_THREAD` in the server's environment.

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

Direct remote access without an agent in between (the phone app, a `pons`
client on a laptop, a dashboard) uses the same API over an authenticated HTTP
transport served by `ponsd` itself (M5 part 2).

### Remote access (M5 part 2)

**Transport.** `ponsd` serves HTTP/1.1 when started with `--http <addr>` or
when `~/.pons/remote.toml` (or `$PONS_HOME/remote.toml`) sets `listen` or
`tailscale = true`. On over Tailscale by default since L117 (see [Your
machines](#your-machines-l117)): while there has never been a `remote.toml`
and Tailscale is running, ponsd writes one with `tailscale = true` and starts
serving. Any existing `remote.toml` is the owner's choice and is left alone:
`listen`, `--off` (`off = true`), and the empty file older versions left for
Off. `pons daemon serve-remote [--listen
127.0.0.1:7878 | --tailscale [--port 7878] | --off]` writes the config and
restarts the background service if it's installed; `--listen` and
`--tailscale` replace each other. Two deployments: Cloudflare Tunnel to
`http://localhost:7878` (bind to localhost), or Tailscale (below). ponsd
logs a warning for any other non-loopback address, and a note pointing at
`--tailscale` for a Tailscale address given with `--listen`.

**The listener never stops ponsd** (#107). Binding happens in the
background: if it fails (the address isn't up yet, the port is taken,
Tailscale isn't running) ponsd logs it once per new reason and retries
with backoff (1 s doubling to 60 s), while the Unix socket keeps serving.
`ping` carries the listener's state as `remote`: `{mode: listen|tailscale,
state: starting|listening|waiting|retrying|error, detail, addrs, url,
ip_url, magicdns_url, retry_in_secs}` (`http` stays the bound address, or
null until bound). `pons remote status` and `pons daemon status` show it,
with `--json` fields `listener`, `url`, `ip_url`, `magicdns_url` (remote
status) and `remote`, `http` (daemon status). Only an invalid Cloudflare
Access config isn't retried: ponsd then serves no HTTP at all (`error`).

**Tailscale.** `pons daemon serve-remote --tailscale` (`tailscale = true`,
optional `port`, default 7878) serves on this machine's tailnet address,
for owners who'd rather not run a tunnel or own a domain.

- *Address.* From `tailscale status --json` (`Self.TailscaleIPs`,
  `Self.DNSName`, `BackendState` must be `Running`), trying
  `$PONS_TAILSCALE_CLI`, `tailscale` on PATH, `/opt/homebrew/bin`,
  `/usr/local/bin`, `/usr/bin`, then the Mac App Store app's binary
  `/Applications/Tailscale.app/Contents/MacOS/Tailscale` (`status` works
  from it; `serve` would open the app, so Pons never uses `tailscale
  serve`). With no CLI, local interfaces in 100.64.0.0/10 and
  fd7a:115c:a1e0::/48 (no MagicDNS name then). If a CLI answers that the
  tailnet is stopped, ponsd waits rather than trust a stale interface.
  It binds the IPv4 and the IPv6 address (either is enough) and, until
  Tailscale is up, reports `waiting` and retries as above. The address is
  read once per start; Tailscale keeps a node's addresses stable.
- *Peers.* Connections from outside Tailscale's ranges (and loopback) are
  dropped before HTTP, and logged. Device tokens, scopes, permissions and
  rate limiting apply exactly as for Cloudflare; `cf_access` still applies
  if set (then requests over Tailscale fail, and status says so).
- *URLs.* Status shows the MagicDNS URL `http://<host>.<tailnet>.ts.net:<port>`
  (when MagicDNS is on) and the IP URL `http://100.x.y.z:<port>`; `url` is
  the MagicDNS one when known. Plain HTTP is fine here: WireGuard encrypts
  it between devices.
- *Threat model.* Only devices signed in to the owner's tailnet (and ACLs
  there) can reach the port, and each request still needs a device token,
  so a lost phone is cut off by revoking its token or removing it from the
  tailnet. Traffic is end-to-end encrypted by WireGuard; no third party
  terminates TLS (unlike Cloudflare). Tailscale's coordination server sees
  which devices exist, not the traffic. A tailnet shared with other people
  lets them try tokens (rate-limited like anyone else); keep `*` low in
  permissions.toml or use Tailscale ACLs.
- *Owner steps.* Install Tailscale on the Mac and on the phone and sign in
  to the same account on both; run `pons daemon serve-remote --tailscale`
  (or pick Tailscale in the app's Settings → Remote access); create a
  device token with `pons remote token create --name phone --scope write`;
  give the phone the URL from `pons remote status` and the token.
- *App.* Settings → Remote access chooses Off, Tailscale or Cloudflare
  (localhost) after a confirmation (it rewrites remote.toml and restarts
  the service), and shows the listener's state and URLs
  (`pons_api::remote_access`, shared with the CLI and MCP).
- *Guided phone setup* (#110). "Use Pons from your phone" follows
  "Connect your agents" in the first-run setup and opens from Help and
  Settings → Remote access ("Set up a phone step by step"). Every screen
  has "Not now". Steps: a one-sentence explanation; get the Mac onto the
  network; turn on phone access (remote access in Tailscale mode, the same
  `set_mode` as the card; switching away from Cloudflare or a custom
  address asks first); pair (the Pair a phone form with the tailnet URL
  filled in, Admin by default since approvals from the phone need it);
  done. Steps already done are skipped: a Mac already on its tailnet goes
  to phone access, one already serving it straight to pairing.
  *Network providers.* How the Mac joins the network is a pluggable
  provider (`apps/desktop/src/tour/network.tsx`: `detect()` → missing,
  stopped, signed out or ready with device and network name; a `Join` and
  a `Phone` view; the remote mode it needs). Only `personal-tailscale`
  exists: get Tailscale (tailscale.com/download), sign in with Google,
  Apple, GitHub or Microsoft (free), Open Tailscale and re-check, then
  install Tailscale on the phone (App Store / Google Play) with the same
  account. A later `org` provider will be chosen when an enterprise
  sign-in supplies network settings: it detects the company tailnet
  (`CurrentTailnet` matches), joins with an org auth key, or sees
  MDM-managed Tailscale, with no steps beyond signing in.
  *Detection* is `pons_core::tailscale::machine_state` (app commands
  `tailscale_state`, read-only `status --json`: `not_installed` when no
  CLI and no `/Applications/Tailscale.app`, `stopped`, `signed_out` for
  `NeedsLogin`/`NeedsMachineAuth`, `running` with `Self.HostName`,
  `DNSName`, `CurrentTailnet.Name`) and `tailscale_open` (`open -a
  Tailscale`). Both are app-only UI helpers, so no new MCP tool; turning
  access on and pairing use the existing remote access and token
  operations. Browser preview: `?tailscale=missing|stopped|signedout|running`
  with `?remote=…`; turning access on waits for a couple of polls, then
  listens.

| Endpoint | Auth | What |
|---|---|---|
| `GET /v1/health` | none | `{name, version, protocol, ok}` |
| `GET /v1/whoami` | read | the caller: the token's `{id, name, scope}`, plus `principal`, `role` and `effective` (global) |
| `POST /v1/rpc` | per request | body: the Unix socket's envelope `{"id", "repo", "method", "params"}`; reply: its `Reply` `{"id", "result"}` or `{"id", "error"}` |
| `POST /v1/op/<name>` | per op | helpers that clients otherwise run in their own process, run in ponsd's: `repos`, `agents`, `agent_log`, `sets`, `set_status` (read); `agent_start` (`repo`, `lane`, `task`, `agent`, `model`, `scope`, `exclusive`), `agent_stop` (agent-start); `agent_send` (`repo`, `lane`, `message`, `from`; agent-start plus what starting that agent needs, see [Lane agent chats](#lane-agent-chats-67)), `agent_chat_log` (`repo`, `lane`, `since`, `limit`, `wait_ms`; read); `agent_start` also takes `queue`, `role`, `tier`, `continue_on_failure`, `agent_queue` (`repo`, `lane`; read, but `resume: true` needs agent-start), `agent_unqueue` (`repo`, `lane`, `id`; agent-start), each also checked like starting that agent in that lane (see [Per-lane agent queue](#per-lane-agent-queue-80)); `test`, `land_tested`, `set_land` (land); `previews` (`repo` optional), `preview_status`, `preview_logs` (`kb`) (read), `preview_start` (`repo`, `lane`, `command`, `timeout_secs`; land), `preview_stop` (write); the task ops (#79, all with `repo`) `tasks`, `task_status` (`task`) (read), `task_new` (the `pons_task_new` fields; write), `task_split`, `task_step`, `task_retry` (`task` plus the MCP tool's fields; agent-start plus what starting those agents needs: their kind and the sub-tasks' scope, else the task's; a `task_step` with `mark` starts nothing), `task_land` (land), `task_rm` (`stop`; write, plus agent-start with `stop`); `notify_list` (read), `notify_set` (`kind`, `enabled`; settings); `push_register` (`expo_token`, `platform`), `push_unregister` (`expo_token` or device id), `push_devices`, `push_test` (read; each acts only on the calling token's own phones, see [Phone pushes](#phone-pushes-26)); `devices` (read: the machines, routing rules and recent runs, never tokens; #134); `paired_devices`, `paired_device_rename` (`id`, `name`), `paired_device_remove` (`id`) (read on the caller itself, `tokens` on any other device), `paired_device_scope` (`id`, `scope`; tokens), see [Paired devices](#remote-access-m5-part-2); `repo_clone` (`url`, `name`; settings: the host clones an `https://`, `ssh://` or `git@` URL into its repos folder and registers it under a unique name). Task ops record the authenticated caller as the actor. The set ops refuse a set with any member outside the registered repos, and check the caller's role in every member repo. Reply `{"result"}` or `{"error"}` |
| `/v1/git/<repo name>/…` | read (fetch, clone); approve (push) | git's smart HTTP protocol for a registered repo, by its registry name, through `git http-backend`; dumb HTTP isn't served. A push may move the host's checked-out trunk branch (`receive.denyCurrentBranch=ignore` for that process only) and is adopted into trunk right after. See "Cloud tier" |
| `POST /v1/devices/join` | a one-time join code (tailnet or loopback only) | a machine joining this host as a device; see [Devices](#devices-134) |
| `POST /v1/peers/enroll` | who Tailscale says is calling (no token) | one of the owner's machines asking for its token: `{token, name, node, version}`; see [Your machines](#your-machines-l117) |
| `GET /v1/peers/exclusions` | same | which machines are shared, and where General lives, for the owner's other machines: `{node, claims: [{origin, version, nodes}], general: {first_used, home}}` |
| `/v1/device/info`, `/v1/device/run`, `/v1/device/jobs/<id>`, `/v1/device/leave`, `/v1/device/git/<key>/…`, `/v1/device/alert` | the host's `device-runner` token (admin, owner; tailnet or loopback only) | a paired host running checks on this machine, or telling it trunk is red (#166); see [Devices](#devices-134) |
| `POST /v1/op/<name>` | per op | helpers that clients otherwise run in their own process, run in ponsd's: `repos`, `agents`, `agent_log`, `sets`, `set_status` (read); `agent_start` (`repo`, `lane`, `task`, `agent`, `model`, `scope`, `exclusive`), `agent_stop` (agent-start); `agent_send` (`repo`, `lane`, `message`, `from`; agent-start plus what starting that agent needs, see [Lane agent chats](#lane-agent-chats-67)), `agent_chat_log` (`repo`, `lane`, `since`, `limit`, `wait_ms`; read); `agent_start` also takes `queue`, `role`, `tier`, `continue_on_failure`, `agent_queue` (`repo`, `lane`; read, but `resume: true` needs agent-start), `agent_unqueue` (`repo`, `lane`, `id`; agent-start), each also checked like starting that agent in that lane (see [Per-lane agent queue](#per-lane-agent-queue-80)); `test`, `land_tested`, `set_land` (land); `previews` (`repo` optional), `preview_status`, `preview_logs` (`kb`) (read), `preview_start` (`repo`, `lane`, `command`, `timeout_secs`; land), `preview_stop` (write); the task ops (#79, all with `repo`) `tasks`, `task_status` (`task`) (read), `task_new` (the `pons_task_new` fields; write), `task_split`, `task_step`, `task_retry` (`task` plus the MCP tool's fields; agent-start plus what starting those agents needs: their kind and the sub-tasks' scope, else the task's; a `task_step` with `mark` starts nothing), `task_land` (land), `task_rm` (`stop`; write, plus agent-start with `stop`); `notify_list` (read), `notify_set` (`kind`, `enabled`; settings); `push_register` (`expo_token`, `platform`), `push_unregister` (`expo_token` or device id), `push_devices`, `push_test` (read; each acts only on the calling token's own phones, see [Phone pushes](#phone-pushes-26)); `github_app_status`, `github_app_installations` (read; no secrets, see [Pons GitHub App](#pons-github-app-135)); `repo_clone` (`url`, `name`; settings: the host clones an `https://`, `ssh://` or `git@` URL into its repos folder and registers it under a unique name). Task ops record the authenticated caller as the actor. The set ops refuse a set with any member outside the registered repos, and check the caller's role in every member repo. Reply `{"result"}` or `{"error"}` |
| `/v1/git/<repo name>/…` | read (fetch, clone); approve (push) | git's smart HTTP protocol for a registered repo, by its registry name, through `git http-backend`; dumb HTTP isn't served. A push may move the host's checked-out trunk branch (`receive.denyCurrentBranch=ignore` for that process only) and is adopted into trunk right after. See "Cloud tier" |
| `POST /v1/github/webhook` | `X-Hub-Signature-256` (no device token) | GitHub App deliveries; see [Pons GitHub App](#pons-github-app-135) |
| `GET /v1/events` | read | Server-Sent Events: one `data: {json}` per event (`{"type":"request","repo","method","ok","ts"}` after each write, `{"type":"snapshot","repo","lane","ts"}` after each auto-snapshot, `{"type":"notification","kind","repo","repo_name","lane","title","body","ts"}` while anyone listens; see "Desktop notifications"; `{"type":"chat","event":"entry","repo","entry","ts"}` per main-chat transcript entry and `{"type":"chat","event":"status","repo","status","ts"}` when a turn starts or ends, for turns ponsd runs; see "Pons chat"), and a keep-alive comment every 15 s |

HTTP status codes are for the transport (401 unauthenticated, 403 not
permitted or repo not registered, 429 rate limited, 400 bad JSON, 500 when
`permissions.toml` can't be read); a request that ran but
failed is a 200 with `error`. Ops' repo requests go back through ponsd's own
socket (ponsd sets `$PONS_SOCKET` and `PONS_DAEMON=require` for itself), so
each repo keeps a single writer. Agent output isn't streamed yet: clients
poll `agent_log` (and use `/v1/events` to know when to).

**Device tokens.** `pons remote token create --name <device> [--scope
read|write|admin]` prints `pons_<64 hex>` once. `~/.pons/remote-tokens.toml`
(0600, written by rename) keeps only its SHA-256, with an id, the name, the
scope and when it was made. `pons remote token list` and `pons remote token
revoke <id|name>` manage them; ponsd re-reads the file on every request, so
revoking takes effect at once. Requests send `Authorization: Bearer <token>`;
the presented token's hash is compared with every stored hash in constant
time. Creating and importing tokens is host-only: it is not reachable over
HTTP (paired devices below can list, rename and remove over HTTP).

**Paired devices** (#146). Every device token is a paired device: Settings ›
Paired devices (below Pair a phone), the phone's Settings › Paired devices,
`pons remote token list` and `pons_remote_token_list` show the same rows
(`pons_api::paired_devices`): id, name, kind, scope, `created_at`,
`last_seen_at` and `last_seen_addr`, `pushes` (how many phones it registered
for pushes) and `push_platforms`. No row carries a secret; the host's own CLI
and MCP list keep the token's `hash` for compatibility, HTTP and the app
never show it.

- *Kind.* `machine` for a `device-runner` token (Devices, #134; the row
  links to Shared assets › Machines) or a `peer` one ([Your
  machines](#your-machines-l117)), `phone` for a token made by Pair a
  phone (purpose `phone`), one with push registrations, or one named like a
  phone (older tokens), else `other`. `purpose` is an optional field of the
  token record; only `device-runner` and `peer` change what a token may do.
- *Last seen.* ponsd records the time and the client address
  (`Cf-Connecting-IP`, else the peer) of each authenticated request in
  `~/.pons/remote-seen.toml` (0600, keyed by token id), at most once a minute
  per token and off the request's path, so authentication isn't a write per
  request. Revoking a token drops its entry.
- *Rename* (`pons remote token rename <id> <name>`, `pons_remote_token_rename`).
  The name is the token's principal, so its `permissions.toml` entries
  (global and per repo) move to the new name (unless another token still has
  the old one), and its push registrations follow. A name another token has
  is refused. Past actors (`human:<old name>`) stay as recorded.
- *Change access* (`pons remote token scope <id> read|write|admin`,
  `pons_remote_token_scope`): the token's scope, applied on its next
  request. Machines keep the admin scope Devices requires, so the app
  doesn't offer it for them.
- *Remove* (`pons remote token revoke`, the app's Remove after a
  confirmation): revokes the token and forgets its push registrations. One of
  the owner's machines (`peer`) is also kept from connecting again by itself,
  and this one from using it, until `pons machines allow`.
- *Owner only.* The MCP tools that change tokens, roles and devices are in
  `OWNER_ONLY`: refused for the main chat and agents. Over HTTP
  (`paired_devices`, `paired_device_rename`, `paired_device_scope`,
  `paired_device_remove` ops; `devices` is the machines list from #134): a
  caller who may manage tokens (owner role, admin scope) sees and changes
  every device; anyone else sees only its own row (`this_device`) and may
  rename or remove only itself; `paired_device_scope` always needs `tokens`.

**Scopes** are the token's upper bound (`Request::required_scope`, derived
from the request's action below): `read` covers viewer actions, `write`
contributor and maintainer actions (landing, checks, starting agents: treat a
write token as shell access unless its principal's role is lower), `admin`
everything, including approvals and settings. `init` is refused over remote
(host only).

**Permissions** (#16, `pons_core::permissions`). Every remote request and op
is an action (`Request::action`), and each action needs a role:

| Role | May |
|---|---|
| `viewer` | `read`: anything with `is_write() == false` (lanes, status, review, log, why, files, cost, issues, reading settings), the read ops, `/v1/events`, `/v1/whoami` |
| `contributor` | also `write` (create, describe, remove, sync, snapshot and scope lanes; undo; notes; issue new/edit/comment; stopping lane previews) and `agent-start` (start/stop agents), but only Claude Code in a scoped lane (`agent_start` op with `scope`), whose permission rules confine its edits and give it no shell |
| `maintainer` | also `land` (land, `test`/`land_tested`, check steps, the landing queue, starting lane previews), `publish` (fetch, push, adopt, PR publishing, issue-sync apply) and any agent |
| `owner` | also `approve` (protected paths), `settings` (authority, lane clones, init, a repo's git account), `secrets` (including managing git accounts: `account_default`, `account_remove`), `tokens` and `shell` (`!` commands in a chat, #147, and stopping one of a chat's commands, L136 part 2b) |

Principals: a device token by name (`phone`; `token:<name>` also works), a
Cloudflare Access identity (`email:alice@example.com`, the lowercased
`email` claim of a verified assertion), `*` (everyone without an entry) and
`local`. A remote caller's principal is its Access email when the assertion
has one (people), else its token's name (no Access, or an Access service
token); the token is then just the device credential and the cap.
`~/.pons/permissions.toml` (0600) holds roles:

```toml
[users]
phone = "maintainer"
"email:alice@example.com" = "owner"
"*" = "viewer"

[repo."/Users/me/src/app"]   # per-repo overrides, keyed by repo root
phone = "contributor"
```

A principal's role in a repo is, most specific first: the repo's entry for
it, its global entry, the repo's `*`, the global `*`, else `owner`. The last
default keeps setups without the file working as before (the token scope
alone decides); set `*` to change it. Effective role = min(role, the scope's
cap: `read` = viewer, `write` = maintainer, `admin` = owner). ponsd re-reads
the file on every request (changes apply at once) and refuses everything
with a 500 if it can't be parsed. Requests without a repo (`repos`,
`agents` without `repo`, events, whoami) use global roles.

The local OS user (`local`) is always `owner` and can't be given an entry:
the Unix socket is 0600, so anything that can reach it already runs as the
user who owns the repos, the keychain and `~/.pons`, and could edit the
permissions file itself. Permissions bound remote callers; they don't
pretend to stop the host's own user. Managing permissions (`pons remote
user ...`, `pons remote can`) is host-only, like tokens, and secrets
management isn't exposed over remote at all.

**Actors.** Over remote, a person is the principal, not whoever the client
names: every request that records who acts (an approval's or a lane's or a
note's `actor`, an issue's or comment's `author`, the `by` or `from` of chat
messages, approval and decision answers, `!` commands, the approval mode,
watches, queued exits, and the `/v1/op` tasks' `actor` and `agent_send`'s
`from`) records `human:<principal>` when the client names a person or no one
(`human:phone`, or `human:alice@example.com`; human actor names may contain
`@` since humans have no model). A client that names an `agent:` actor keeps
it, from any token, a peer machine's included (L117): an agent is less than
the person, never more, so what only a person does (approve, answer an
approval or a decision, run a `!` command, change the approval mode, queue an
exit, unsend another's message) refuses it there with nothing changed. A
claim that isn't `kind:name[@model]` is refused. This is one conversion in
`remote.rs` (`Caller::actor`), so a new request can't turn an agent into the
owner by being left off a list.

Remote callers can only address repos registered on the host (`pons repos
list`), not any path.

**Failed authentication** is limited per client (the `Cf-Connecting-IP`
header when present, since behind the tunnel every peer is localhost, else
the peer address): after 10 failures in a minute, every request from that
client gets 429 until the minute is up.

**Cloudflare.** `infra/cloudflare` (Terraform, applied by the owner) creates
the tunnel, a proxied DNS record, and an Access application with two
policies: allowed emails signing in by one-time PIN or GitHub, and an Access
service token for devices that can't do a browser sign-in (sent as
`CF-Access-Client-Id`/`CF-Access-Client-Secret` alongside the bearer token).
`pons daemon serve-remote --cf-team-domain <team>.cloudflareaccess.com
--cf-aud <aud>` makes ponsd also require a `Cf-Access-Jwt-Assertion` and
verify it (`apps/daemon/src/access.rs`): the header must say RS256 with a
`kid`; audience, issuer (`https://<team>`), expiry and not-before (60 s
leeway) are checked; then the signature against the team's JWKS
(`https://<team>/cdn-cgi/access/certs`, fetched with ureq over rustls and
verified with ring). Keys are cached for an hour and refetched early when a
token names an unknown `kid` (Access rotates keys), at most every 10 s so
forged kids can't make ponsd hammer Cloudflare. It fails closed: no keys, an
unknown kid, another algorithm or a bad signature is a 401 (and counts as a
failed authentication); if a refresh fails, keys fetched in the last 24
hours are still used. `cf_access.certs_url` in `remote.toml` overrides the
JWKS URL for tests and only accepts `https://` or `http://` on loopback.

**Threat model (Cloudflare).** Access stops strangers at Cloudflare's edge; the device
token is still required at ponsd, so a leaked Access session alone isn't
enough, and a leaked device token alone isn't either when Access is on.
Nothing listens on a public interface. Cloudflare terminates TLS and can see
traffic (accepted for now). A write token can run agents and land code, so
give phones `write` only if needed and revoke lost devices.

**TODO.**
- Hiding repos from principals: the lowest role is `viewer`, so every
  authenticated caller can read every registered repo (and `/v1/events`
  carries events for all of them). Remove the token to cut someone off.
- End-to-end encryption on top of the tunnel, so Cloudflare can't read
  traffic (second priority; a good first project for Pons's own agents).
- Streaming agent output (SSE per agent) instead of polling `agent_log`.

## Cloud tier (#15)

The cloud tier is not a second server: it is `ponsd` on always-on hardware,
serving the remote API above, so every client (CLI, app, phone, agents over
MCP on the host) uses one API whether it talks to a laptop or the cloud.

**Host.** `apps/cloud` packages `ponsd` and `pons` (built for Linux) with
git, `cloudflared` and optionally the Claude Code and Codex CLIs
(`WITH_AGENTS=1`) into a Docker image: non-root user `pons`, a volume at
`/data` (repos in `/data/repos`, `PONS_HOME=/data/.pons`), a health check on
`/v1/health`. The entrypoint configures everything from environment
variables (platform secrets): `PONS_OWNER_TOKEN` is imported as the admin
token `owner` (`pons remote token import`, hash only) and removed from the
environment; `PONS_CF_TEAM_DOMAIN`/`PONS_CF_AUD` turn on Access verification;
`GITHUB_TOKEN` goes to a 0600 file read by a git credential helper for
`https://github.com`; `TUNNEL_TOKEN` starts `cloudflared` beside `ponsd`, so
the machine opens no ports and `infra/cloudflare`'s default origin
(`http://localhost:7878`) is right. If `ponsd` or `cloudflared` exits, the
container exits and the platform restarts it. The default target is a Fly.io
machine with a volume (`infra/cloud/fly.toml`); `docker-compose.yml` runs the
same on any VPS. The owner's checklist is `apps/cloud/README.md`.

**Network modes (#109).** The host reaches clients one of two ways, chosen
by `PONS_NETWORK`, else `tailscale` when `TS_AUTHKEY` is set or the volume
already holds a tailnet identity (`/data/tailscale/tailscaled.state`), else
`cloudflare` (what earlier images did):
- `tailscale` (the documented default; no domain needed): `tailscaled
  --tun=userspace-networking --statedir=/data/tailscale` runs as the
  non-root user with no capabilities or `/dev/net/tun`, so the same image
  works on Fly and plain Docker; `tailscale up --auth-key=file:<0600 file>
  --hostname=$TS_HOSTNAME` (default `pons-cloud`) joins on first start, and
  the identity on the volume makes the key unnecessary afterwards. The
  key leaves the environment before `ponsd` starts and never appears on a
  command line or in the log. Userspace networking has no local tailnet
  address to bind, so `ponsd` does not use #107's `--tailscale` mode here:
  it stays on `127.0.0.1:7878` (`serve-remote --listen`, no Access) and
  `tailscale serve --bg --tcp=7878 tcp://127.0.0.1:7878` forwards the tailnet
  port to it. Threat model: only tailnet devices the policy lets reach
  `pons-cloud:7878` get in (WireGuard authenticates and encrypts them), every
  request still needs a device token, and nothing listens publicly. Since
  `ponsd` sees every tailnet client as 127.0.0.1, the failed-auth limiter is
  one bucket for all of them. A setup error (no key on a host that hasn't
  joined, a bad or used key, an unapproved machine) is logged as one
  `ERROR:` line and the container exits after `PONS_FAIL_DELAY` (30 s), so a
  restart loop is slow and visible.
- `cloudflare`: `cloudflared` with `TUNNEL_TOKEN` and Cloudflare Access, as
  above.

**Getting repos onto the host.** `pons cloud host-clone <url>` runs the
`repo_clone` op: the host clones a network URL (never a local path) with its
own credentials into `repos_dir` (`remote.toml`, else `$PONS_REPOS_DIR`, else
`~/repos`) and registers it under a name that must be unique on the host,
since `/v1/git/<name>` addresses it. It needs the `settings` action (owner).

**Clients.** `pons cloud connect <url>` (or Settings › Cloud host in the app)
tests the host with the token (health and whoami) and only then saves the
host: name and URL (`https://`, or `http://` on loopback or the tailnet: a
`<machine>.<tailnet>.ts.net` name or a Tailscale address, where WireGuard
already encrypts; such a host needs no Access headers) and the optional
Access service-token client id in `~/.pons/cloud.toml` (0600); the device
token and the Access client secret as raw keychain items (`cloud:<host>:token`,
`cloud:<host>:cf-secret`) under Pons's keychain service but outside the
secrets broker's metadata, so they can't be listed, granted or injected into
agents. No command, Tauri command or MCP tool returns them; `pons_cloud_connect`
takes the token only from an environment variable of the MCP server
(`token_env`), and `pons_remote_token_import` likewise (`from_env`).

**Local daemons as caches (what exists).** `pons cloud clone <repo>` clones
`<url>/v1/git/<repo>` with remote `cloud`, checks out the host's trunk
(`main`, `master`, `trunk` or the only branch, since the host's git HEAD is
detached), starts Pons and sets git authority with remote `cloud`. From then
on the host is the source of truth through the existing git bridge: landing
fetches from and pushes to the host, a race is rebased like any git remote,
and `pons fetch` brings in what landed on the host. The host adopts a push
into its trunk immediately (an `Adopt` right after `git-receive-pack`).
Pons gives git the host's headers per command as `GIT_CONFIG_COUNT`/
`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` (`http.<url>/.extraHeader`) when the
remote's URL is under a connected host's `/v1/git/`, so credentials never
land in `.git/config`, a command line or a log; plain `git fetch cloud` in
the clone fails on purpose (agents use Pons). Pushing needs `approve`
(owner) on the host, because it moves trunk without the host's checks and
protected-path approvals; others land on the host over `/v1/rpc`. Lanes,
notes, checks and agent runs stay per machine: a clone shares trunk with the
host, not its lanes.

**Not yet** (the fuller cache design):
- An offline queue: landings made while the host is unreachable are landed
  locally and the push error is reported; nothing retries them later. Next:
  queue them per repo and push (with the usual rebase) when the host is back,
  shown in the app as "waiting for the cloud".
- Conflict handling beyond the git bridge's: a push that conflicts after a
  rebase is reported, not resolved. Next: a conflict lane, like a failed
  land, so a person or an agent resolves it.
- Shared metadata: lanes, intents, provenance and agent runs live in each
  machine's SQLite, so the host doesn't see a laptop's lanes until they land
  (provenance travels in the git trailers). Next: Postgres for the host's
  metadata (storage layer 3), with local SQLite as a cache synced by change
  id, and lanes that can move between machines.
- Reading through the cache: clients on the laptop could answer reads from
  the local clone and forward writes to the host (`remoteClient` against the
  host for repos that aren't cloned).
- More than one host per repo, an upload path for a repo that's only local
  (create an empty repo on the host and push), Basic auth for plain git
  credential helpers, streaming large packs instead of buffering them
  (pushes up to 1 GiB are read into memory), and repos hidden per principal.

## Testing agents

Pons includes testing agents: agents whose job is to check a lane's change,
not write it. They work in their own lane at the candidate commit, so they
never disturb the author's lane, and their verdict is recorded with the change
as provenance (who tested it, how, and the result).

Order of priority:

1. **Headless.** Run the project's checks and have an agent write and run
   targeted tests for the change's intent: unit and integration tests, CLI
   runs, HTTP calls, headless browsers. No UI needed.
2. **Simulated client interactions.** Drive the app's real client in a
   simulated environment (for example a headless browser or simulator) with
   scripted or agent-driven user flows, and capture screenshots, logs and
   traces as evidence.
3. **Real client interactions** on actual devices, when simulation isn't enough.

Where they run:

- **Before landing (gate):** `pons land` can require a passing verdict. A
  failing verdict blocks the landing and is reported to the author's lane.
- **After landing:** checks run on the new trunk. On failure, Pons can revert
  automatically or open a fix lane, with provenance pointing at the cause.

The test runner is pluggable: a command (`cargo test`), a headless agent
(Claude Code or Codex in non-interactive mode), or both. Testing agents use the
same MCP tools as every other agent.

### Checks (built in M3)

Checks are configured in `pons.toml` at the repo root, tracked in git:

```toml
[land]
require_checks = true      # pons land refuses until every check passes

[[check]]
name = "tests"
run = "cargo test"         # passes on exit 0

[[check]]
name = "tester"
agent = "claude"           # or "codex", or agent_command = ["bot", "{prompt}"]
prompt = "Focus on the parser's edge cases."
timeout_secs = 900         # default 600 for commands, 1200 for agents
```

- **Trunk's `pons.toml` is the one that counts**, so a lane can't loosen the
  checks it's judged by. A lane that adds the first `pons.toml` can test with
  its own, but landing still goes by trunk's.
- **Each run uses a throwaway git worktree** of the exact change, outside the
  repo, deleted afterwards. Checks see `PONS_CHECK`, `PONS_LANE`,
  `PONS_CHANGE` and `PONS_INTENT`.
- **Testing agents** get a prompt with the intent and the diff (inline up to
  50 KB) and must end with `PONS-VERDICT: pass - ...` or `fail - ...`. No
  verdict, a timeout or a missing tool counts as `error`, never a pass.
  Presets run `claude -p ... --permission-mode bypassPermissions` and
  `codex exec --ephemeral --sandbox workspace-write ...`, since the checkout is disposable.
- **Results are keyed on (tree, parent).** Editing the lane or moving trunk
  makes old results stale. With `require_checks`, the lane must be on the trunk
  tip and every check must have passed on exactly that version.
  `pons land --test` does sync, test and land in one step.
- **Checks run in the calling process**, not inside `ponsd`. The daemon only
  prepares the checkout and records results, so a 20-minute agent check never
  blocks other agents. It also means checks use the caller's PATH and agent
  logins.
- Passing checks are written into the landed commit as `Pons-Check` trailers.

Still to come: checks after landing (auto-revert or a fix lane), simulated
client interactions, real devices, and running checks in parallel.

## Lane scopes and protected paths (M5)

**Scopes.** A lane can be limited to a list of path globs (`pons lane new
--scope 'src/auth/**' --scope 'docs/*.md'`, or later `pons lane scope`). No
scope means the lane may change anything. Globs are repo-relative: `*` and `?`
match within one folder, `**` across folders, and a glob also covers
everything below a folder it matches (`src/auth` = `src/auth/**`). Character
classes aren't supported. The scope shows up as `scope` in `pons lane show`,
`pons lanes` and `pons review`.

Scopes are enforced in three layers:

1. **Engine.** Snapshots record everything, so out-of-scope work is never
   lost. `review` lists out-of-scope files (`out_of_scope`) as a blocker, and
   `land` refuses with `OutOfScope`, naming the files and the scope.
2. **Working copy.** Tracked files outside the scope are made read-only in
   the lane (every write bit cleared); in-scope files get their owner write
   bit back, as does everything when the scope is cleared or widened.
   Directories stay writable, so files can be created in scope, and ignored
   build output is never touched. jj replaces files rather than writing into
   them, so sync and land still update read-only files; Pons makes them
   read-only again afterwards.
3. **Agents Pons starts.** In the Ask approval mode (#144) Claude Code runs
   with `--permission-mode default` plus `--settings` allowing
   `Edit`/`Write`/`MultiEdit`/`NotebookEdit` only on the scope's globs, so
   other edits are refused in print mode (in Auto and Full access the edit
   rules don't bind; layer 2 still makes out-of-scope files unlandable). Codex has no
   path-level write rules, so it only gets the scope in its prompt (both
   agents do); layers 1 and 2 still apply.

**Exclusive scopes are locks.** `--exclusive` makes a scope a lock: creating
or setting an exclusive scope that overlaps another lane's exclusive scope
fails with an error naming that lane (nothing is created). Shared scopes may
overlap anything. A lock is released when its lane is removed or its scope is
cleared or made shared; landing keeps it, since the lane continues. The
overlap test is conservative: two globs overlap when the literal folders
before the first wildcard of one are a prefix of the other's. It never misses
a real overlap but can report one that isn't there (`src/*.rs` and
`src/auth/**`).

**Protected paths.** Trunk's `pons.toml` can list paths that only land with a
person's approval:

```toml
[protect]
paths = ["pons.toml", ".github/**", "migrations/**"]
```

Like checks, trunk's copy is the one that counts, so a lane can't unprotect
itself (editing `pons.toml` is itself a protected change when it's listed).
`review` reports `protected_files` and, until approved, the blocker "needs
human approval: <files>"; `land` refuses with `ApprovalRequired`. `pons approve
<lane>` records an approval keyed on the change's (tree, parent), exactly like
check results, so any further edit, or syncing onto a newer trunk, needs a new
approval. Landing a lane that is behind trunk still uses the approval of the
version the person saw. An approval can name that version (`approve {version:
{tree_id, parent_id}}`, from the review's `tree_id` and `base_commit_id`): it's
refused if the lane has changed since. The apps' Approve button and the
approval cards do.

**Who may approve.** Only a human actor. `pons approve` resolves the actor like
`lane new` (`--actor`, else `$PONS_ACTOR`, else `human:$USER`), but refuses
in a run (`$PONS_LANE` or `$PONS_CHAT`) and whenever `$PONS_ACTOR` is an
agent, even with an explicit `--actor`. The MCP tool `pons_approve` exists for parity and
for the app to call on a human click: it needs `confirm_human: true`, and the
server's `$PONS_ACTOR` wins over the `actor` argument, so a harness that
identifies its agent (as the spec asks, and as `pons agent start` does) can't
approve as a person. This guards against accidents and well-behaved agents,
not a hostile process running as the same user. Remote callers have real
identity: over ponsd's HTTP transport an approval needs the `owner` role
(see "Remote access") and is recorded as the authenticated principal; a
remote request that names an agent stays the agent's and is refused. For the same
reason, an agent can still change its own lane's scope through
`pons lane scope`; scopes are a guardrail, protected paths are the human gate.

## Agent controls (M5)

### Checkpoints and undo

Every snapshot rewrites the lane's working-copy commit, and jj records the
old commit as the new one's predecessor in the operation log. Those
predecessors are the lane's **checkpoints**. `pons checkpoints [lane]` lists
them newest first: commit id, time, files changed against the base (trunk at
the time), and what changed since the checkpoint before.

`pons undo [lane] [--to <commit prefix>]` snapshots the lane (so unrecorded
edits become a checkpoint too), then writes the chosen checkpoint's files as a
**new snapshot** of the same change. Nothing is destroyed: the state it
replaced is the newest checkpoint, so `pons undo` again flips back. Without
`--to` it goes to the most recent state whose files differ from now. If the
lane was synced since the checkpoint, the checkpoint's changes are replayed
onto the current base, so trunk's newer commits are kept (conflicts, if any,
are written into the lane). Checkpoints cover the lane's current change;
landing starts a new change with no history.

### Secret scanning at land

Before landing, Pons scans the lines the change adds (`git diff -U0` against
its base) for likely secrets: AWS access keys (`AKIA`/`ASIA`…), GitHub tokens
(`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`), Anthropic (`sk-ant-`)
and OpenAI (`sk-`) keys, Slack tokens (`xox[baprs]-`), private-key PEM headers,
and `password|secret|token|api_key… = "<long random string>"` (at least 16
characters, letters and digits, about 3.5 bits of entropy per character,
obvious placeholders skipped). Matchers are hand-written; no regex dependency.

- A finding blocks the landing with `SecretsFound`, naming `file:line` and the
  kind with a redacted prefix (`AKIA…20 chars`). The secret itself is never
  printed or stored.
- `pons review` lists findings as a blocker (JSON field `secrets`).
- False positives: `pons land <lane> --allow-secret <file:line>` (repeatable,
  or a bare `file` for the whole file; MCP `allow_secrets`), or path globs in
  trunk's `pons.toml` (a lane can't waive its own findings). In a run (the
  main chat, a lane agent) `allow_secrets` and `--allow-secret` don't waive
  anything themselves: the owner is asked about the findings, and their yes is
  for the version they were shown (`land {waived_version}`). Desktop waivers
  also carry that version through Land and Test & land; a refreshed review
  never carries checked findings over to different content or a new parent.
  Globs:

  ```toml
  [secrets]
  allow = ["tests/fixtures/**", "*.example"]
  ```

- `pons scan [lane]` runs the scan on demand (every lane when none is given or
  implied) and exits 1 on findings.

### Handoff notes

`pons note <lane> "text"` sets a lane's handoff note (what's done, what's next,
gotchas), stored in `.pons/pons.db` with the author actor (`--actor`, else
`$PONS_ACTOR`, else `human:$USER`), the lane's change id and the time.
`pons note <lane>` shows it and `--clear` removes it. `pons review` shows it
first, and `review`, `lane show`/`status` and `lanes` include it as the JSON
field `note` (`null` when unset). It survives landing (the next session may
want it) and is deleted with the lane. Agents started by `pons agent start`
are asked to leave one via `pons_note` or `pons note` before finishing.

### Landing queue

`pons queue add <lane>...` appends lanes to a queue kept in `.pons/pons.db`
(re-adding a failed lane resets it to `queued` and keeps its place);
`pons queue list` and `pons queue rm <lane>` show and edit it.
`pons queue run` lands queued lanes one at a time, in order: sync onto trunk;
if trunk's `pons.toml` has checks, run them and land only if green (the same
path as `pons land --test`); otherwise land. A lane that fails (conflict,
failing check, secret, gate) stays in the queue as `failed` with the reason,
and the run continues with the next lane. It prints a result per lane and
exits 1 if any failed.

Like checks, the run happens **in the caller's process**: the daemon only
sees short requests (list, sync, land, mark), so a long queue never blocks
other agents. Two runners would race for trunk, so a run holds
`.pons/queue.lock` (with its pid); a second `queue run` is refused while the
holder is alive, and a lock left by a dead process is taken over.

### Auto-fix lanes (M5)

`pons test <lane> --fix` and `pons land <lane> --test --fix` start a fixer
agent in the same lane when a check fails or errors. Its prompt has the
lane's intent, each failing check's name, summary, command and the end of
its output (6 KB per check, 24 KB in all), and asks it to fix the code, not
the checks (no editing `pons.toml`, no weakening tests), and to finish with a
short handoff note. The run is recorded with `kind: "fix"`.

```toml
[fix]                 # optional, read from trunk's pons.toml
agent = "claude"      # or "codex"; --agent overrides
model = "..."         # only used with that agent; --model overrides
max_attempts = 1      # auto-fix runs per change (default 1)
```

The fixer never lands anything. Review its work and land as usual (`pons
land --test` again). The commands still exit non-zero, since the checks
failed; the JSON gains `fix` (the agent run) or `fix_skipped` (why none was
started, e.g. `max_attempts` reached).

Conflicts get a fixer of their own (`pons land --fix`, `pons conflicts
--fix`); see [Landing conflicts](#landing-conflicts-197).

### Landing conflicts (#197)

Parallel lanes that touch the same lines conflict when the second one lands
(or syncs). Pons handles that in three ways.

**Add-only files merge themselves.** Changelogs, decision tables and index
lists only gain entries, yet two lanes appending at the same spot conflict.
Mark them in trunk's `pons.toml`, or with git's own attribute in trunk's
`.gitattributes` (both count; a `.gitattributes` pattern without a `/`
matches the name in any folder):

```toml
[merge]
union = ["CHANGELOG.md", "apps/desktop/src/whatsnew/index.ts"]
```

```
CHANGELOG.md merge=union
```

After the rebase in `land` and `sync`, each conflicted region of such a file
keeps every side's lines, trunk's first, then the lane's (identical text
once), like git's `merge=union`. Files a side deleted, binary files and
non-file conflicts still conflict. `land` and `sync` report the files as
`union_merged`. Other files conflict as before, and union files merged in the
same rebase stay merged. Read from trunk, like checks, so a lane can't mark
the file it's landing.

**Real conflicts go to an agent with context.** `pons conflicts <lane>`
(`pons_conflicts`, request `ConflictContext`) shows a conflicted lane's
context: each conflicted region as base / trunk / lane text, unified diffs
of the file from the common base to each side, and the trunk commits that
changed the file since the base (first-parent line, at most 200 back) with
the landing's lane and intent. The base and both sides come from the
conflict itself (jj records them), so nothing has to be stored when the
conflict happens. `--fix` starts a fixer agent in the lane with all of
that plus the lane's intent; it only resolves (keep both intents, remove
every marker, no unrelated changes, don't edit `pons.toml`), never lands,
and ends with a handoff note. `pons land <lane> --fix` (no longer needs
`--test`) does the same when the landing stops on a conflict, and
`pons land --test --fix` when the sync before testing conflicts; the
error says which agent started. Conflict fixers are `kind: "fix"` runs with
the task `resolve conflicts with trunk: <files>`, and `[fix] max_attempts`
counts them apart from check fixers. Landing afterwards still goes through
checks and review.

**Warn early.** `pons overlaps [lane]` (`pons_overlaps`, request
`Overlaps`) lists pairs of open lanes that change the same lines: each lane
is moved onto trunk in memory, then the two are merged; a file that
conflicts there (and in neither lane alone) is an overlap, reported with the
line ranges in trunk's version where both lanes' changes touch. Add-only
files don't count. That is finer than scopes, which only compare path
globs. `pons review` shows the lane's overlaps (`overlaps`, a warning, not a
blocker; other lanes as last snapshotted), and the notification kind
`lanes_overlap` reports a pair when it starts overlapping, which reaches the
desktop, the phone and the main chat like any other event.

Overlap warnings keep binary and large files in the result but omit their
line ranges: if trunk or either lane's version is over 1 MiB, contains a NUL
in its first 8 KiB, or is not UTF-8, only the path is reported. Other files
use a line-only diff with the same ranges as before, without word-level
refinement (#248). A process-wide LRU remembers at most 512 pair results,
including empty results, keyed by repository root, trunk commit and both
lane commits. Changing any of those commits recomputes the pair; lane names
come from the current lanes. Per-repository cache counters have their own
512-repository LRU and reset on eviction or process restart.

## Change sets (multi-repo changes, M6)

One intent often spans repos (an API change and its client). A **change
set** groups one lane in each of several registered repos under one id and
intent, so they are reviewed together and land together.

**Where it lives.** A set spans repos, so it is stored with the other
per-user state, in `~/.pons/sets.toml` (`$PONS_HOME/sets.toml`), written by
rename like `repos.toml`: id (`set-<8 hex>`), name, intent, status (`open`
or `landed`), times, and per member the repo root and registered name, the
lane, and after landing its change id, trunk commit and pull request URL.
Nothing new goes into any repo's `.pons/pons.db`; each landing carries the
set id as a `Pons-Set: <id>` trailer, so `git log` alone shows which commits
in which repos belong together.

**Commands.** Repos are given by registered name (`pons repos list`) or
path (a Pons repo that isn't registered yet is registered, as `pons init`
does). Sets are referred to by id, a unique id prefix (`set-` and at least 4
more characters), or name.

- `pons set new <name> -i <intent> --repo api --repo web` creates a lane
  named `<name>` in each repo (same intent, actor, thread, optional scope),
  all or none: if one can't be created, the ones already made are removed.
  An open set's name is unique. At least two repos.
- `pons set attach <set> --repo <r> [--lane <lane>]` adds an existing lane
  (default: one named like the set). A lane can be in one open set, a set
  has one lane per repo.
- `pons set detach <set> --repo <r>` takes a member out; its lane is kept.
  `pons set rm <set>` forgets the set; lanes and landings are kept.
- `pons set status <set>` is one review across repos: per member, how it
  lands (`mode`: `local`, `push` or `pr`), changed files, configured checks
  and their results on exactly this version, protected files and whether
  they're approved, out-of-scope files, secret findings, conflicts and
  whether it's on the trunk tip, and the blockers `pons review` would give;
  `ready` is true when every member would land now. It doesn't run checks.
- `pons set land <set>` lands every member or none (below). It runs in the
  caller's process, like `pons queue run`; each repo only gets its own short
  requests, so no repo's daemon thread waits on another repo or on checks.

**Landing a set.**

1. *Prepare* every member, landing nothing: sync the lane onto trunk (a
   conflict blocks), run trunk's checks when the repo has any (the same
   `CheckPrepare`/`CheckRecord` path as `pons land --test`), then review.
   Any member that isn't ready (failed check, needs approval, out of scope,
   secret, no changes, missing lane or repo) means nothing lands, and every
   member's blockers are reported.
2. *Land* members one at a time with `Pons-Set`, the ones that can be
   rolled back first (`local`, and `pr`, where landing is local) and
   push-mode repos last, so a refused push is the likely last step.
3. If a landing fails (an error, or a push-mode landing whose push failed
   and so stayed local), *roll back* this run's landings, newest first,
   with `Request::Unland`. That is a new jj operation reversing the land
   operation: trunk goes back to the commit it had, and the landed commit
   is rewritten back into the lane's change (same change id, message
   without the trailers, plus anything edited in the lane since) as the
   lane's working copy again. The landing record is deleted, the lane is
   open with its intent again, and a linked issue is linked back to the lane
   (with a "rolled back" comment, reopened if the landing closed it). The op
   log keeps both operations. Unland refuses when trunk has moved past the
   landing, the lane moved off it, or the landing is already on the remote:
   a pushed landing can't be undone without a force push, which Pons never
   does, so the outcome marks it `partial` with the reason (`rollback_error`)
   and the landing stays; revert it with a new landing.
4. When all landed, the set is marked `landed` with each member's change and
   commit. Linked issues are synced as after `pons land`. PR-mode members are
   then published without waiting on CI (`pons publish`'s first step: push
   the branch, open the pull request; nothing is merged, not even an earlier
   landing or this one when CI is already green), the URLs are stored in the set, and
   every pull request's body is rewritten (`gh pr edit --body`) so that each
   lists the others: "Part of change set <name> (<id>): <intent>. It lands
   together with: - <repo> (lane <lane>): <PR URL>". The paragraph goes
   before the trailers, and `pr_text` adds it whenever a landing has a
   `Pons-Set` trailer, so later `pons publish` runs (and the squash merge)
   keep it. If an older unpublished landing is ahead in that repo's queue,
   the pull request is opened by a later `pons publish`; `publish_error`
   says so. `--no-publish` (MCP `publish: false`) skips publishing.

`pons set land` exits 1 when the set didn't land. Its JSON has `landed`,
`failed`, `partial` and per member `ready`, `blockers`, `test`, `land`,
`rolled_back`, `rollback`, `rollback_error`, `pr_url` and `publish_error`.

**Limits.** Landing a set is all-or-nothing across repos only as far as
git allows: push-mode repos land last, but if two push-mode repos are in a
set and the second push fails, the first is already on its remote and is
reported, not undone. Pull requests in PR mode merge independently on
GitHub once their CI passes; Pons doesn't hold one back for another yet.
Landing a member lane on its own with `pons land` is still allowed.

## Tasks (#79)

A **task** groups lanes that land together, recursively: `{ agent (with
status), tasks[] }`. Every node is a task labelled by its goal. Depth is
capped at three agent layers; the person is layer 0:

1. **Root.** The main chat (or a person) owns a root task and does small,
   self-contained work itself, in its own lane (`--lane`).
2. **Root → workers.** Most tasks: the root splits the work into problems,
   one worker lane (and agent) each.
3. **Root → coordinators → workers.** For complex projects the root starts a
   coordinator per big sub-task; the coordinator (an agent chat in its own
   lane, #67) splits its sub-task across its own workers, runs its
   task-level steps and lands its sub-task as one unit. "Coordinator" is the
   name of the agent, shown in its chat; the node is still just a task.

A small task is one lane with no extra steps; a big one gets **task-level
steps** (`--step tester`, `--step reviewer`) that run on the combined
result once all its sub-tasks are done. Step role names are shared with the
per-lane agent queue (#80): `coder`, `tester`, `reviewer`. A `--tier` is
recorded on sub-tasks, steps and their runs, not interpreted.

**Agents come from the agent settings (#90).** Tasks start every agent
through `agent_start_with` / the lane queue, so `resolve_agent` fills in
the subscription, model and effort: workers resolve as role `worker`,
coordinators as `coordinator`, step agents as their queue step role (which
runs as a worker). `--agent` / `--model` / `--effort` on `split`, `step`
and `retry` name them; omitted, the settings decide (and balance) per agent start. A
task stores only what was named, so a retry is balanced afresh.

**Stored** per repo in `~/.pons/tasks/<repo key>.json` (written under a
lock, by rename): id (`t1`, `t2`, ...; `3` and `T3` resolve too), goal,
parent, layer, kind (`root`, `coordinator`, `worker`), lane, agent, model,
tier, scope, steps and step runs, combined lane, attempts (number, lane,
run id, what the previous attempt's failure was), max attempts, soft agent
cap, derived status/step/reason, a hand-set mark, the change set it landed
through, created/updated times and who created it. Like change sets, the
task commands run in the caller's process and send each repo request through
`dispatch`.

**Rules, enforced in `pons_api::tasks` for every surface** (CLI, MCP,
remote):

- Depth ≤ 3: only a root may have coordinators; coordinators have only
  workers; workers (at layer 2 or 3) have no sub-tasks.
- Who is asking comes from `$PONS_LANE` in an agent's tools' environment
  (like #67's loop guard): no lane means a person or the main chat, who may
  do anything the depth rules allow. A coordinator's own lane makes the
  caller that coordinator: it may split only its own task, only into
  workers, and manage (steps, retries, marks, landing, removing sub-tasks)
  only its own subtree; it can't create root tasks. Any other lane of a task
  (a worker's, an attempt's, the combined lane) is worker-level: no task
  changes at all. A lane agent outside every task can't create or manage
  tasks either. `pons agent start` / `pons_agent_start` is refused from a
  worker's lane, and from a coordinator's (it starts workers with
  `task split`, so the tree stays the record); other lanes are unaffected.
- **Attempts:** a failed worker can be retried until it has used
  `max_attempts` (`--max-attempts` on the root, else the agent settings'
  `max_attempts`, default 2; inherited by the tree). Past it, `retry` is
  refused with an error naming the cap. Attempt B is a fresh lane like the failed one (`<lane>-b`, same
  goal and scope, from trunk; the engine has no lane-from-lane copy) with a
  fresh agent whose prompt says this is attempt N and what failed (`--reason`,
  else the recorded failure, the failed agent's last answer and its handoff
  note). The failed lane is kept.
- **Concurrency** is a soft cap only: `--max-agents` on the root (or
  `$PONS_MAX_AGENTS`) makes `split`, `step` and `retry` warn when they'd push
  the repo's running agents past it, and the agent settings' `soft_cap`
  warnings from each agent start are copied into the result's `warnings`
  (#82). Nothing is refused.

**Statuses update themselves.** Every read (`status`, `tree`, and each
command before it acts) re-derives every task, deepest first, from the
facts: each lane's latest agent run (follow-up turns included), which lanes
exist and whether they landed, and the children's statuses.

| Status | Meaning |
|---|---|
| `planning` | nothing working yet (a root without a lane or sub-tasks; a coordinator still planning) |
| `running` | an agent is working (`step`: `coder`, `tester`, `reviewer`) or its sub-tasks are (`step`: `subtasks`) |
| `ready` | every sub-task is done and the next task-level step (`step`) can start |
| `done` | done and waiting to land |
| `failed` | the agent exited non-zero or was stopped, its lane is gone, a step failed, or a sub-task failed (`reason`; `can_retry`) |
| `landed` | on trunk (landed through `task land`, or the lane landed on its own) |

A worker follows its lane's latest run. A task with sub-tasks is running
while any is running, planning or ready, failed when one failed (the reason
names it and suggests `pons task retry`), then follows its steps in order.
A root's own work in its lane counts as running until marked done:
`pons task step <id> --done` (or `--fail <why>`; MCP `mark`) sets a mark
that wins over derivation until the task changes again (a split or a new
step clears it). Views add `attempt`, `can_retry`, `next_step`, `can_land`
and the sub-tasks as `tasks`.

**Events.** Repo snapshots for notifications include each task's id, goal,
status, step, lane and parent, so a change of status or step becomes a
`task_status` notification ("Task t2 done", "Task t1 ready for its tester")
for the desktop sidebar (#81), `/v1/events`, and waking the main chat (#65);
a new task only records. The chat's own `pons_task_*` calls count as
self-caused.

**Task-level steps.** `pons task step <id> [role]` starts the next step
(or the named one) once every sub-task is done. The first step of a task
with sub-tasks makes its **combined lane** `<id>-combined`: every result
lane (each sub-task's combined lane if it has one, else its lanes,
recursively) is synced onto trunk, then each added or modified file is
copied in and each deleted one removed. Two lanes changing the same file
differently is refused (reconcile them, or split the work by path with
scopes). Step agents (`tester`, `reviewer`) then run in that lane with a
prompt naming the sub-tasks; they may fix things there, and they're
worker-level. A step is started as the next agent in its lane's agent queue
(#80, `agent_start_queued` with the step's role), so the run records its
role and joins the lane's agent chat; the lane is idle when a step starts
(the task isn't running), and if other agents wait in the lane's queue or
it is paused, the step is refused rather than left queued behind them. A step's run exiting 0 completes it; a person or the chat
records a verdict with `--fail`. A task without sub-tasks runs its steps in
its own lane.

**Landing a task** lands its result as one unit through a change set
(`task-<id>-<hex>`, reused if a previous attempt left it open): the
combined lane if a step made one, else every open result lane (the root's
own lane included), all or nothing, with `pons set land`'s preparation,
`Pons-Set` trailers, rollback and PR-mode publishing. Refused unless the
task is `done` or `ready`. After a combined landing the sub-task lanes are
removed (their work is on trunk); every task in the subtree is marked
landed. `pons task rm` forgets a subtree (lanes and landings kept; `--stop`
stops its running agents first).

**Not here** (separate issues): how the main chat
sizes and splits work (#82); the coordinator and step prompts here are
minimal. Retrying a failed coordinator or step is done by starting the step
**Not here** (separate issues): the sidebar UI (#81). How the main chat
sizes and splits work (#82) is under Pons chat › Orchestrator prompt. Retrying a failed coordinator or step is done by starting the step
again or splitting anew; `retry` is for workers. A sub-task retried after
its parent's combined lane exists isn't recombined automatically.

## Agent runs and cost (M5)

A task that is one line of at most 200 characters is the lane's intent as
written. A longer or multi-line one gives the first sentence of its first
line, cut the same way as a pull request title (L114); the run's `task` is
the same short form, and the agent's prompt still has the whole task. Task
lanes (workers, `--lane`, combined) shorten their goal the same way.

`pons agent start` creates a lane and starts the agent in it; auto-fix starts
one in an existing lane. Both go through one spawn path. Claude Code runs as
`claude --permission-mode <mode> --output-format stream-json --verbose
--settings <rules> -p` and Codex as `codex exec --ephemeral <approval flags> --json`, the
flags following the repo's approval mode (#144, see [Approval
modes](#approval-modes-144)), so the raw log is one
JSON event per line. `pons agent log` (and the app) shows it rendered: the
agent's messages, one line per tool call (`→ Edit src/x.rs`, `→ Bash cargo
test`), errors, and the result (`— finished: success, 6 turns, $0.42, 38k
tokens, 6 min`). Lines that aren't JSON pass through. The raw file is kept.

Codex lane launches keep owner settings and approval flags. They disable
apps, plugins, automatic MCP dependency installation and other servers
declared in the user config, and mark the project and lane untrusted in
the child config. One nested TOML map per key keeps server names literal.
Only an existing standard Pons stdio entry or the sandbox door supplies
Pons. Disabled Pons stays disabled. Required third-party servers, ambiguous Pons transports and unreadable
configuration stop launch before run archival. Config values and parse
errors stay out of diagnostics. This narrows inheritance but does not
attest the effective inventory of a running Codex process (#271).

Codex filters the environment passed to stdio MCP servers. When the
owner has enabled the standard Pons server, the lane launch requires it
and names the lane, actor, thread, run kind, repository and Pons routing
variables to forward. Before serving tools the child checks these values
and its working directory against the launch fingerprint. Missing or
changed context fails startup. This detects lost context and conveys no
authority. Sandboxed workers continue to use their dedicated door.

When a run ends, its start and end time, duration, exit code and usage are
parsed from the log: for Claude Code the final `result` event's
`total_cost_usd`, `usage` (input, output, cache read and cache write tokens)
and `num_turns`; for Codex the `turn.completed` usage (tokens only, so cost is
`null`). The run is recorded in `agent_runs` against the **change** the lane
had when the run started, not the lane name. A landing's runs are then just the
runs on its change id: nothing happens at land time, change ids survive
rebases, and a reused lane name never mixes two changes up.

Recording is lazy: `log`, `review`, `why`, `cost` and `land` first copy any
finished, unrecorded runs of that repo from `~/.pons/agents/` into the
metadata. When a new run starts in a lane that had one, the earlier run's
files move to `~/.pons/agents/history/` (a run that is still going blocks the
new one).

Where it shows (new JSON fields; nothing renamed):
- `pons log`: each landing gains `runs` (totals or `null`).
- `pons review`: `runs` for the lane's current change.
- `pons why`: `runs`, a map from change id to totals.
- `pons agent list|log`: each run gains `id`, `kind`, `change_id`,
  `ended_at`, `duration_ms`, `usage` and `recorded`.
- `pons cost [--lane X] [--since <days>]`: totals, `by_lane`, `by_agent`
  (`agent@model`) and every run.

Totals are `runs`, `fix_runs`, the token counts, `total_tokens`, `cost_usd`
(`null` if no run reported one), `runs_without_cost`, `duration_ms` and
`agents`. The text output reads "est. $0.42 API cost, 38k tokens, 6 min (1 run:
claude@claude-opus-5-5)", with a `+` after the cost when some runs reported
tokens only.

**Cost is an estimate, not a bill.** Claude Code's `total_cost_usd` is what
the run would cost at Anthropic API prices. When Claude Code is logged in with
a Claude subscription, nothing is charged per token; the number is still
useful to compare runs. So every user-facing surface labels it as estimated
API-equivalent cost (`pons cost`, `pons chat status`, agent and chat logs, MCP
descriptions, the app's Activity › Usage); the JSON field stays `cost_usd`.

**Billing safety.** Claude Code bills an API key instead of the subscription
when `ANTHROPIC_API_KEY` (or `ANTHROPIC_AUTH_TOKEN`) is in its environment, so
a key left in a shell profile would silently turn agent work into API
charges. Pons removes both from the environment of every agent run, auto-fix,
`pons ask` and main-chat turn it starts (after secrets are injected, so a
granted secret of that name doesn't get through either), unless
`PONS_ALLOW_API_BILLING=1` (or `true`/`yes`) is set in the environment of the
Pons process that starts them (`ponsd`'s for daemon-run turns). Codex lane
agents and Codex Ask also remove `OPENAI_API_KEY` and `CODEX_API_KEY` after
injection under that same opt-in rule. The Codex chat adapter always removes
these keys. This environment filter leaves stored credentials, provider
configuration, `pons secret run` and checks unchanged.

### Agent settings (#90)

The settings say what's **available**; whoever starts an agent (the main
chat, a coordinator, a person) picks the subscription, model and effort for
each job. There are no fixed tiers; named presets are optional.

- **File.** `~/.pons/agents.toml` (`$PONS_HOME`), with an optional per-repo
  override in `<repo>/.pons/agents.toml`. Each layer is merged table by table
  over the built-in defaults, so a file holds only what it changes. Model and
  pure logic: `pons_core::agent_settings`; runtime (detection, load,
  resolver): `pons_api::agent_options`.
- **Subscriptions.** `claude` (Claude Code, claude.ai login) and `codex`
  (Codex CLI, ChatGPT login). Each has `enabled`, `roles` (any of
  `orchestrator`, `coordinator`, `worker`), `models` (empty = any),
  `default_model`, `default_effort` (unset = the CLI's default) and
  `max_concurrent` (0 = no limit). Defaults: both enabled; claude may serve
  every role with `opus`, `sonnet`, `haiku` (Claude Code's aliases, always
  the latest of each family); codex may also serve every role, with
  `gpt-6-astra`, `gpt-6-sol`, `gpt-6-luna`.
- **Orchestrator.** `[orchestrator] subscription/model/effort` is the main
  chat's default: a turn passes `--model` (unless the chat picked one with
  `chat send --model`) and `--effort` (unless the chat picked one with
  `chat send --effort`, #104). General and repo main chats accept `claude` (default) or
  `codex`, enabled and allowed the orchestrator role.
  `chat send --subscription codex` (MCP `pons_chat_send.subscription`) selects
  it for that chat. Provider/model/effort selection is owner-only; changing
  the configured provider resets its model and effort. `orchestrator.subscription`
  is global only (a repo's file is ignored for it and `set --here` is refused,
  since an agent could write that file); a repo may still set the model/effort. Models must belong to
  the provider and its configured list; Codex chat efforts are low/medium/high/xhigh
  (not Claude's max). See [Codex main chats](#codex-main-chats-268-l155).
- **Approval mode.** `approval_mode` (`ask`, `auto`, `full`; default `auto`)
  is the default for chats that haven't chosen their own (#144). Global
  file only: the repo layer is ignored and `set --here` is refused, since a
  repo's file could be written by an agent. Changing it is the owner's
  (below).
- **Sandbox.** `sandbox` (`true`/`false`, `on`/`off`; default off) runs
  agents in a sandbox ("Agents run in a sandbox"). Global file only and the
  owner's, like `approval_mode`: runs and agents can't change it (CLI and
  MCP), and remotely it's a Settings action (owner).
- **Presets.** `[presets.<name>]` with optional `subscription`, `model`,
  `effort`, `description`; a start naming a preset gets what it doesn't give
  itself from it.
- **Effort.** `low`, `medium`, `high`, `xhigh`, `max`. Claude Code takes
  `--effort <level>`; Codex takes `-c model_reasoning_effort="<level>"` (both
  accept all five as of Dec 2026). Fix runs and follow-up messages don't pass
  one.
- **Resolution.** Every `pons agent start` (CLI, MCP `pons_agent_start`, the
  app, remote `agent_start`) goes through `resolve_agent(repo, request)`
  with `subscription` (or the older `agent`), `model`, `effort`, `preset`,
  `role` (default `worker`). Refused with a clear error: an unknown or
  disabled subscription, a role it may not serve, a model not in its list,
  an unknown effort or preset. Omitted model/effort come from the
  subscription's defaults. Coordinators (#79) and the per-lane queue (#80)
  call the same resolver with their role.
- **Balancing.** Without a subscription, Pons picks among the enabled ones
  allowed the role (and listing the model, if one was given), skipping CLIs
  not on `PATH`, preferring one that hasn't hit a usage or rate limit in the
  last 15 minutes (a finished run whose log tail mentions a usage/rate limit
  or 429), then one under its `max_concurrent`, then the least busy; ties go
  to claude. The run records `role`, `effort`, `picked` (why) and `warnings`.
- **Soft cap.** `soft_cap` (0 = off, the default) running agents across Pons;
  above it a start warns (`soft_cap_mode = "warn"`) or waits 5 s per agent
  over, up to 30 s (`"slow"`). It never refuses; the main chat tells the
  person when it goes over (#82).
- **Attempts.** `max_attempts` (default 2, at least 1): tries per problem in
  a task tree (#79) unless the root task sets `--max-attempts`. `max_concurrent` likewise
  only steers balancing and warns.
- **Availability.** `pons agent config show` / MCP `pons_agent_options` /
  remote op `agent_options` return the settings plus, per subscription,
  whether the CLI is installed, signed in (`claude auth status` JSON;
  `codex login status`; both local, skipped with `PONS_AGENT_DETECT=off`),
  the auth method and plan (never the account email), Codex's cached model
  list, running agents and whether it's rate-limited. The main chat's
  prompt tells it to read this and choose cheap/fast for lookups and simple
  edits, the strongest with high effort for hard bugs and architecture.
- **Changing.** `pons agent config set <key> <value> [--here]` and `unset
  <key> [--here]` (MCP `pons_agent_config_set` / `_unset`; remote ops
  `agent_config_set` / `_unset`), dotted keys such as
  `subscriptions.codex.enabled`, `subscriptions.claude.models`
  (comma-separated), `orchestrator.effort`, `presets.quick.model`,
  `soft_cap`, `max_attempts`; `unset presets.<name>` removes a preset. The merged result is
  validated before anything is written. Remotely, reading needs `read` and
  changing needs maintainer (the `land` action), but `approval_mode`,
  `sandbox`, `progress.*` and `orchestrator.*` need owner. Settings › Agents
  in the app edits the global file as a whole form.

## Agents run in a sandbox

When the owner turns it on (Settings › Agents › "Run agents in a sandbox",
or `pons agent config set sandbox on`; off by default), the runs Pons starts
for agents run in a sandbox, with their Pons tools through a connection of
their own. It's macOS only: elsewhere the setting can be saved but runs
aren't sandboxed, and Pons says so.

### When it's on

- **Which runs.** Lane agents, which includes task workers, fixers, queued
  agents and follow-up messages. Chats, a repo's and the general chat, both
  the live process and single turns. Checks (`pons test`, `land --test`, the
  merge queue). A device's checks, when that machine has it on. Previews.
  `pons ask`'s answers and the agent CLIs' status probes (in a sandbox that
  can't change any of Pons's places). `pons secret run` started from inside a
  run. Not: deploys, `!` commands and "Run here" in a chat, which run as the
  person who asked; Pons's own workers, which start the sandboxed run.
- **What a run gets.** A lane agent's sandbox is its lane's ("What it allows
  and denies"); a chat's is its repo's or the general chat's. Checks and
  previews get their lane's, and checks also their cache. Claude Code gets
  only the Pons tools through the run's connection (`--strict-mcp-config`).
  A new session's prompt says, in a few lines, what's different inside.
- **Codex.** In Ask and Auto, Codex keeps its own sandbox (one doesn't start
  inside another); in Full access it runs in Pons's, with its Pons tools set
  by `-c mcp_servers.pons.command=...` and `-c mcp_servers.pons.args=[...]`.
  Agent checks run by Codex use Codex's own sandbox (`--sandbox
  workspace-write`).
- **Before it starts.** Every run checks its sandbox (`Sandbox::check`)
  before it starts. Every run reads the setting as it starts, on every
  system, also one that keeps a sandbox of its own (Codex in Ask and Auto,
  `pons ask` with Codex), saved queue entries and fixers included. If the
  check fails, or the settings can't be read, the run doesn't start, and the error says so: "agents run in a sandbox here
  (Settings › Agents), and it couldn't be started, so the run didn't start:
  ...". When it's off, runs start as before.
- **It's recorded.** `AgentRun`, `ChatStatus`, a preview, a check outcome and
  a device job each have `sandboxed` (false when absent). The app shows "in
  the sandbox" on a lane's agent, its checks and previews, and "Sandboxed" in
  a chat. A device's checks that didn't run in a sandbox there say so in the
  outcome's routing.
- **Without it, once.** The owner may start one lane agent outside the
  sandbox: "Without the sandbox" in the app's New lane (it asks first; only
  for a project on this computer), or `pons agent start --without-sandbox`
  in their own terminal. Refused from a chat or an agent's run (their CLI and
  their tools, which don't take it), remotely, and for queued agents. Only
  that start: its follow-up messages, the lane's queued agents and fixers run
  in the sandbox again. The run has `without_sandbox: true`, and the app
  shows "outside the sandbox (your choice)".
- **Changing it.** It applies to runs that start afterwards; a live chat
  process restarts once it's idle. Running agents carry on as they are. The
  app asks before turning it on, says what it protects and what it doesn't,
  and suggests quitting and reopening Pons so it runs as installed.
  `pons agent config show` has a `sandbox:` line, and `agent_options` says
  whether this machine supports it (`sandbox_supported`).

### What it allows and denies

`pons_platform::confine` runs a program in macOS's `sandbox-exec`, with
everything it starts. `pons_api::sandbox::for_run` says what's in a run's
sandbox:

| | Allowed | Denied |
| --- | --- | --- |
| Changing files | The run's lane. A chat's: its repo's lanes; the general chat's: its workspace and every repo's lanes. `~/.pons/handoff`. Everything that isn't listed as denied: temporary folders, languages' caches, the rest of the home folder | The rest of `~/.pons`, other lanes included. Registered repos' main checkouts. `.git`, `.jj` and `.pons` in lanes. Pons.app and its data. `~/Library/LaunchAgents`, shell profiles and `~/.ssh`. The settings of git, cargo, npm, Claude Code and Codex (not their sign-in and conversations). `/opt/homebrew` and `/usr/local`, but for their `var`, and the programs in folders on PATH, with what those run in turn (npm's packages, Rust's toolchains, nvm and the like) and the folders of the tools that links there lead to (pipx's and uv's, a virtual environment). Python's user site (`~/Library/Python`, `~/.local/lib`, `PYTHONUSERBASE`). The `pons` and `ponsd` that are running. The list of where Apple's developer tools are. Anywhere: a file that has several names (hard links) |
| Reading files | All of it, the keychain as well | |
| Connecting | The network, local sockets, the run's own connection to Pons | `ponsd`, and other runs' connections |
| Other programs | Starting them (in the sandbox), and signalling those | Signalling any outside; opening apps and documents; Apple events; launchd; mounting disks; typing into its terminal; setuid programs but `ps` |

- **The closest folder listed decides**, so a lane in `~/.pons` is writable
  and its `.git` isn't. Links are followed first, and a folder on the way to a
  protected one can't be moved or replaced. Paths go to the profile as
  parameters, whatever is in their names. Socket paths get the same file
  protection, including when stored elsewhere. Missing parents of program
  folders are protected too. An error inspecting a path refuses the profile.
  Program names and arguments are separated from the profile's options.
  Writable roots and links to directory roots stay in place across runs;
  missing writable roots may be made as directories with existing parents.
- **Files with several names** can be removed or replaced, but not changed in
  place, so builds that link files (cargo's) work. macOS itself checks, each
  time, so it doesn't matter when a file got its names. Sockets with several
  names can't be connected to.
- **It starts with its standard streams and nothing else open**, whatever the
  program that starts it has. They're closed in the new process just before
  it's the sandboxed program. There are three ways to start one, which all do
  this: `Sandbox::command`, `Run::Sandboxed` for background commands, and
  `pons door`; a sandbox's command line isn't given out. A stream that isn't
  set is `/dev/null`. An input that could be written to isn't accepted (but a
  terminal), nor is a connection for a stream (but an unnamed pair's). Output
  may go to a file it couldn't open itself: its log.
- **Every folder on PATH must be a full path**, or the run doesn't start.
- **All or nothing.** `Sandbox::check` starts the sandbox once and looks
  whether what's protected is read-only in it. If macOS doesn't start it, or
  anything isn't right, the run doesn't start.
- **What's different inside.** git can read (`status`, `log`, `diff`) but not
  commit; Pons records edits anyway. Pons's own git commands, outside, run without
  a repo's hooks or file-system monitor (`pons_platform::git`: `-c
  core.hooksPath=/dev/null -c core.fsmonitor=false`, and the same through
  `GIT_CONFIG_*` for jj's git), sandbox or not. The `pons` command doesn't reach `ponsd`;
  the Pons tools do. Agents don't update themselves, and don't install tools
  for the whole Mac. A sandbox doesn't start inside another; tools that create
  their own sandbox may be incompatible. So may tools that change linked files
  in place, or that mount disk images.

### A run's own connection

A sandboxed run's Pons tools use a connection of its own (`pons_api::door`).
`ponsd` isn't part of it.

- **Outside**, a wrapper, the hidden `pons door --socket <path> --var
  KEY=VALUE... --sandbox <JSON> -- <run>`, checks the sandbox, starts the run
  in it with its own folder, environment, input and output, and listens on
  `~/.pons/run/<id>.sock`. Its own program can't be changed in that sandbox,
  wherever it is. For a connection it starts `pons mcp` with the run's
  identity (the `--var`s: `PONS_ACTOR`, and `PONS_LANE` or `PONS_CHAT`, without
  which it doesn't start at all) and passes on what each says. Its
  `--no-sandbox` instead of `--sandbox` is for Pons's tests only: it's
  refused unless real agents are forbidden (`PONS_TEST_FORBID_REAL_AGENTS`)
  and the run is a test fake (under the temp folder or
  `PONS_TEST_AGENT_ROOTS`).
- **Inside**, the agent's MCP server is `pons mcp --door <path>`, a plain
  pipe. Who the run is doesn't depend on anything it says, so a person's tools
  are refused as they are to any run.
- **It applies the run's approval mode itself**, whatever talks to it: the
  `pons mcp` it starts (`PONS_DOOR` set) decides each call as the run's
  permission prompt would, and asks the run's chat when that would ask. In
  Auto that's Pons's policy; in Full access it doesn't ask, but for what's
  below and the general chat's message to a project no watch includes, which
  asks in every mode as its prompt does (L117: the owner's yes is recorded
  and used up by that one send). A person's Allow on the prompt is for that
  one call, with that input, for ten minutes. A lane agent changes only its own lane: `pons_note`,
  `pons_lane_scope`, `pons_sync`, `pons_snapshot`, `pons_undo`, previews and
  the lane's agents on another lane ask (reading doesn't), in every run, not
  only sandboxed ones. A run's notes and messages are signed as the run: a
  person's `actor` is replaced.
- **Repos.** A sandboxed run can't make, clone, add or remove a repo
  (`pons_init`, `pons_create`, `pons_clone`, the cloud clones,
  `pons_repo_add`, `pons_repo_remove`): Pons would do it outside the sandbox.
  Changing another registered repo asks, in every mode; a path that isn't in a
  registered repo is refused. Changes to the library, a repo's assets and the
  agent settings ask too; the approval mode and the sandbox setting are
  refused, as the tools refuse them in any run.
- **No new repos while runs are going.** While a sandboxed run's connection
  is live, or a sandboxed preview runs, Pons doesn't add a repo, from anyone
  (`pons init`, `repo add`, clones, `create`, a set's new repo): "... can't be
  added to Pons while runs in the sandbox are going", naming them. A run's
  sandbox is made when it starts and wouldn't protect the new one. The
  wrapper records whose run it is next to its lock (`~/.pons/run/<id>.json`).
- **One connection at a time**; another is closed.
- **It ends with the run**, and exits as the run did (128 + the signal that
  ended it). Existing clients get no grace period after the run exits.
  Told to stop, it waits for the run to. A restart of `ponsd`
  doesn't matter to it. What a killed wrapper leaves in `~/.pons/run`, the
  next one removes.

Both commands are Pons's own, so they have no MCP tool.

The service's launchd file says where `ponsd`'s folder and socket are
(`PONS_HOME`, `PONS_SOCKET`: the usual places). One installed before gets that
with the next `pons daemon install`.

### Testing it

File and socket denials are exercised on scratch targets, with the same
operations outside the sandbox to compare; so is ordinary development work
(git, cargo, npm, HTTPS).
Where no sandbox starts, the tests say `NOT RUN`; on GitHub that's a failure.
`apps/cli/tests/sandbox_runs.rs` runs `pons` with the setting on and off
against a fake agent in a scratch home: a lane agent changes its lane and
leaves a note through its connection, but can't change the main checkout,
Pons's state, a shell profile or reach `ponsd`; a chat, checks and a preview
run sandboxed; a run whose sandbox can't start doesn't start; runs can't turn
it off, or start an agent without it, which the owner can, once. A run that
takes over its connection gets, in Ask and Full access, no more than its
prompt would allow: repos aren't made, cloned or removed, another repo is
refused, landing asks and the answer counts once, notes aren't signed as a
person, a repo's hooks don't run, and `pons init` waits for the run. With it off,
the same fake does what it did before. `apps/cli/tests/sandbox_setting.rs`
checks, on every system, that `pons ask`, a saved queue entry and a fixer
(with Codex in its own sandbox) don't start while the settings can't be read,
and do once they can.

## Decision follow-ups (#310)

Ask and Enter on a decision send a clarification to the originating project
and host. Explain simply leaves the local draft intact. Each clarification
requires the open card's revision and a stable retry ID. The service records
a pair of notices using the card's original choices and explanation. This
does not enqueue a turn, change the decision or supply evidence of consent.
A repeated request returns the first receipt. Mixing answer and clarification
fields is invalid. Selecting an option or submitting a custom answer is a
separate action. Phone drafts and retry IDs stay in memory.

## Conversation storage (#312)

The local owner can use `pons_chat_threads` or `pons chat threads` with
`create`, `list`, `open`, `connect` and `rename`. The daemon's local socket
and the offline fallback share a locked catalog under `$PONS_HOME/threads`.
Create takes a unique request ID and optional registered repository and message.
A blank chat shows Untitled conversation. The first message supplies a
local title of up to nine words and 64 characters. An opening repository
instruction followed by a task uses the task as its title. An explicit
rename is preserved verbatim.
Retrying the same request returns the current thread, even after a rename or
connection. Reusing a key for different inputs fails. The daemon runs a queued opening message. Offline creation stores it
without dispatch. Send requires the daemon and a per-message retry key.
A send that changes the title, connected checkout or activation stages
the metadata under the catalog lock. The matching message receipt in
chat.json commits it. Restart and catalog reads reconcile the exact
request, digest and sequence before permission filtering. A missing
receipt discards the proposal. An inconsistent receipt blocks only that
record. Ordinary follow-ups leave the catalog file untouched.
For independent chats, owner devices can read up to 16 pending approvals
and questions with `waiting`. The reply omits transcript entries and tool
arguments. Questions over 32 KiB can only be dismissed from this view.
The app's one-time `answer` requires the conversation ID, request ID and
receipt for the displayed request and repository association. Ownership
and answer permissions still apply. Holds and archived chats permit
dismissal only. The MCP thread tool exposes no answer fields.

Desktop chat reads the receipt and one-time permission from the same
`open` snapshot as the full request. This avoids an additional poll.
Requests older than the loaded history still appear until answered.
Missing or mismatched receipts disable response controls. An independent
conversation never sends its answer to the project approval route.

The phone Inbox reads pending cards only for blocked independent chats.
An owner can answer questions or deny requests there. Allowing a tool
once requires opening that conversation and reviewing its arguments.
The phone checks the receipt again after fetching details. A change of
paired session invalidates the card, even for the same host.

Open can take a sequence cursor. Stop interrupts only the selected turn.
Archive hides a thread without stopping its work. Restore brings it back.
The daemon recovers active workspaces under the existing runner lock.

A thread has a durable ID independent of its provider sessions. Its private
workspace needs no Git checkout. Connecting a repository preserves the
workspace and conveys no grants. List discovers existing General and
registered project histories in place. Legacy runners, decisions, watches
and sessions keep their existing roots. Agent runs and repository tokens cannot browse the catalog.
An independent chat with a bound MCP server sees only
`pons_chat_threads` with `op=snapshot` or `op=delegate`. Neither
accepts a thread selector.
The current session and running turn must still match. A live Claude
tool call arriving before the daemon records the replay may wait up to
600 ms for the same process, session and already-sent batch. A different
turn, cancelled input or idle conversation cannot inherit this call.
The projection
includes queue size, pending counts, phase, hold and connection status.
Both owner and active chat snapshots distinguish a saved connection
from local checkout availability. The checkout field reports
`not_connected`, `unregistered`, `unknown`, `unavailable` or
`git_marker_present`. Only a unique exact registry path that still
resolves to itself is probed. A regular .git file or directory suffices
for presence. No pointer contents are read. This never establishes
repository identity, permissions or a clean tree. Changes invalidate the
owner snapshot cursor. The active chat projection omits transcript,
identifiers, paths, approval handles and worker details. For explicitly
assigned workers it returns counts from up to 16 recent receipts.
Finished includes successful, failed and unconfirmed exits. A missing
exit code cannot establish success. A partial observation flags missing
runs, and no matching runs yields unknown. Exit codes alone establish
neither passing checks nor a verified landing. Its optional cursor
compares that redacted view within one turn. Every call rechecks the
session and state. A match returns only unchanged, cursor and observation
time. A different turn or chat receives its own full redacted view.
Claude under the external sandbox retains an empty tool set until a
dedicated sandbox channel can enforce this scope.
Peer and phone callers require owner rights on the host and each connected
repository. Legacy history still opens through its original authorized route.
On graceful shutdown the daemon releases its file-backed Claude runner
locks between polls. A newly started live wrapper must first produce JSON
or exit so its FIFO input survives. The replacement daemon replays raw logs
from the recorded cursor without completing the turn or clearing its queue.
Codex stdio sessions retain their existing lifecycle.
Thread entries never go to the shared event feed. New conversations use
the selected provider with project tools withheld until scoped dispatch.
A bounded open reads complete JSONL records backwards from a fixed EOF.
Cursor reads stop at the last sequence already delivered. When a session
ends between polls, the same scan includes newer entries in archived
sessions and returns them in chronological order.

A direct “work on NAME”, “I want to work on NAME” or “connect repository
NAME” instruction on create or send can associate an
existing checkout by exact, case-insensitive registry name on that host.
The daemon resolves the request for all clients. Only authorized entries participate. Offline duplicates count toward
ambiguity. A missing checkout leaves planning available. Conflicts and
multiple matches require explicit selection. A receipt retry never reroutes
the original request. This association conveys no execution authority.

Desktop remembers sends during an in-flight thread read and checks the
new state immediately afterwards. The first four short polling intervals
are 60, 100, 160 and 250 ms. Normal active and idle reads follow at 400
and 2500 ms. Local User Timing measures submit to acknowledgement,
first React prose commit and completion without storing conversation text.

A committed queue addition wakes its own in-process Claude live runner.
Hints coalesce, and the normal 150 ms poll still covers external writes
and provider logs. After dispatch to an idle live provider, the runner
checks for acknowledgement after up to two early waits of 10 and 30 ms.
The regular journal deadline stays anchored to dispatch through those
checks and wake hints. Missed polls are skipped after suspension. The runner rechecks eligibility under the chat lock.
With PONS_CHAT_TIMING=1 the host replaces a private dispatch-timing.json
in that chat directory after a successful live stdin write. The latest
sample separates the oldest owner and event queue waits in milliseconds
from the write duration in microseconds. Queue time uses the host clock
from enqueue to write start and includes any step holds. Client render
time is measured separately.

While an independent Codex turn runs, thread open returns the current
assistant prefix as prose_preview in log status. A matching native thread,
turn and started agent message are required. Clients replace the preview
with each read and display it as plain text alongside the working indicator.
The prefix stays in runner memory up to 64 KiB and disappears on an item
boundary, cancellation or disconnect from the provider. Only completed
items enter history. Reopening a running chat reads the latest prefix
without replaying individual deltas.

Independent Claude conversations started by ponsd use the same preview
field. The detached wrapper filters partial messages before journaling
and preserves the provider's exit status. Only top-level text from the
current session and text block can enter the owner-only temporary preview.
The live process number and acknowledged input line bind it to a turn.
The prefix is capped at 64 KiB and removed on a block change, completed
assistant message, result or process exit. A stop hides it immediately.
Partial messages never release held input or count as a completed reply.
Existing live processes keep their launch options until they close.
Unsupported live flags use the existing one-process-per-turn fallback.

A running task transition that matches its local task, stage, repository,
lane and notification body becomes a task_progress activity entry.
A bounded replay cursor coalesces repeated activity without creating
model input. Unknown events, failures and final results keep the normal
delivery path. Repeated stall observations coalesce by run.
Project chats retain the last 256 worker completion receipts by repository,
lane and run in the same state write as the queued event or paused notice.
Replaying a retained completion skips only that result. Other runs, alerts
and notifications without local run identity remain eligible for delivery.
While eligible project workers run, the daemon records up to 17 opaque
launch identities and the observation window in a private
active-completions.json beside chat.json. After restart the watcher takes
its usual baseline, then reconciles only previously observed launches
that still match both the owning chat receipt and current lane slot.
This catches exits during downtime without replaying older work. Lane
reuse, detached chats and disabled wakeups do not qualify. Recovered
results only enter the owning project batch.
During the batching window, the daemon saves selected worker results and
their original poll times in a private pending-completions.json beside
chat.json. On restart, only registered project chats can recover them.
The daemon rechecks attribution, exit suppression and wakeup settings,
then removes the batch after delivery or suppression. Failed delivery
retries after a delay. Recovery never scans historical runs for new work
or rebroadcasts the batch to subscribers, push devices or General.

For project chats, a hold vetoes new MCP landing, publication, push,
queued exit, trunk revert, deployment configuration changes and external
connection calls. Pons checks before policy evaluation and again after
approval. The launching project’s hold applies to its lane agents too.
The permission prompt checks the same hold before asking and after an
allow. A one-use approval passed from the prompt to a sandbox door is
bound to that hold generation. Placing and releasing a hold invalidates
both pending calls and previously issued one-use grants.
Local status reads remain available. This check does not cancel work
already dispatched or grant authority to a worker.

Run-initiated landing also checks the original hold generation inside
protected-path and secret approval waits and after lane checks. Each
answered card is claimed once under the chat lock before use. The earliest
approval deadline applies throughout the attempt. A changed lane version,
change ID or trunk while waiting requires a new review. The recorded
protected-path sign-off must match the approver, lane, change, tree and
parent. A claimed card records consumption only. It cannot prove that
landing succeeded or authorize a retry after an interruption.

The chat records a protected landing attempt atomically with the first
claimed card. A second gate for the same plan adds its approval ID to that
attempt. Checkpoints expose the latest 16 attempts and flag truncation.
The target, lane, change, conversation and reviewed plan are fingerprints.
A local landing is recorded only when the returned commit, change and
lane match the local landing database. This is historical local evidence.
It says nothing about publication, a PR merge or deployment. Interrupted
or unverifiable outcomes stay unverified. Reading a checkpoint never
repeats an operation.

A private Discord thread uses a stable creation request ID with the
`discord:v1:` prefix and a 64-digit hex digest. The catalog exposes only
`origin: "discord"` for display. This owner-supplied hint does not verify
identity, authorize reads, mirror activity or grant tools. The bridge
correlates the answer to a single submitted message and suppresses mixed
turns. Later requests can use conversation history. Archive stops sends.

Desktop groups routine tools and successful events into one expandable
row per turn. Failures and actionable cards stay visible. Local follow-ups
can fill an empty draft without sending it. Approval waiters check the
original caller, action and target before accepting an answer. One-use
sandbox grants bind the run, actor, working directory, tool and input digest.

Desktop and paired owner phones use New Chat, Recents, Search and Inbox.
Opening another thread leaves the runner alone. Drafts and scroll positions
are scoped to the conversation. The phone includes the selected client in
that scope. Explicit requests to start another conversation in the desktop
and phone composers copy only the requested brief. “New chat: Check logs”
and “Open a new conversation about maps” use the same creation request
as New Chat, even in earlier local project chats. The source receives no
message or worker updates. Attachments block transfer. A remote legacy
desktop chat cannot redirect its text onto the local computer. Legacy entries keep their original
controls. Linking a repository conveys no permission to launch workers.

The phone owner Inbox reads secret request metadata for each authorized
project, including lane requests. Earlier host chat cards use the existing
host route. The asking route stays with each card across refreshes. Secret
values use the masked form and dedicated fill request only. Leaving the
Inbox unmounts secret fields. Inbox, project and lane cards send the
displayed approval ID and creation time for every permission answer,
question reply and dismissal. Missing identity blocks submission. A reused
ID gets fresh form state and cannot accept an earlier card’s answer. A partial read leaves other requests usable.

On phone, host selection publishes the paired URL and its credentials
together. An older read cannot overwrite a subsequent host choice. Missing
credentials leave the app disconnected. An explicit disconnect stays in
effect until another selection. A pending handoff can finish on the original
host without changing the current screen.

For short follow-ups, the active thread records a bounded set of categories
for the topic, location, requested detail and known questions. No free-form
text enters those cues. They survive a handoff and clear on reset. Cues guide
the reply only and convey no approval or evidence of current project state.

The owner can request a thread snapshot by ID. It reads committed chat state and up to 16 recent worker launches. An enforced project MCP launch records
the exact repository, lane, change and run as a fingerprint in the owning chat.
Direct launches check the active session and turn before and after dispatch. Receipts
survive session rotation. A reused lane, unbound start or
historical lane name alone gives no status or control. Missing receipts never
trigger a retry of a successful launch. The response contains no conversation text, tool inputs or provider session IDs. An unchanged cursor returns just identity and freshness. Unknown checks stay unknown.

For the owning project chat, snapshots summarize up to 16 retained
protected landing attempts and report the local commit with the latest
confirmation time. Unverified attempts keep the phase blocked even when
an earlier success exists. Truncation is explicit. A receipt for a different
project or conversation invalidates that report. This historical result
cannot establish current HEAD, CI, publication or deployment. A repository
link in another chat conveys no access to these results.

Snapshot checks refer only to that last verified landing. Checkpoint checks
refer to the observed checkout revision. Both require a matching commit in
the local trunk watcher cache, a successful read and a timestamp within
the past 120 seconds (two watcher intervals). Future, stale, failed or
mismatched observations leave checks unknown. Snapshot evidence names
the source, commit, scope and observation time in Unix seconds. Expiry
changes the cursor. A status read never triggers a network refresh.

A local owner can supply an independent `thread_id` to `pons_agent_start`
with the exact registered repository, a new lane, nonempty scope and
`exclusive=true`. Only immediate worker launches qualify. Models and lane
agents cannot designate an owner. Before lane creation and again before
process creation Pons checks the connection, project identity, archive
state and both hold generations. A private receipt binds the conversation
workspace, checkout, lane, change and reserved run ID before spawning.
Each independent conversation retains up to 16 receipts. A new launch
can displace only a confirmed finished run on another lane. Its status
and exit code are available in the owning snapshot. These launches skip
legacy project completion notifications. Protected MCP operations remain
unavailable to these workers.

A live independent chat can propose a worker through `op=delegate`. Only
the task and one to eight relative file paths come from the caller.
The enforced session supplies the turn, conversation and linked project.
Pons generates a deterministic lane for that proposal within the turn
and uses the project's worker settings, with the approval mode limited by
both the originating conversation and the project. Ask on either side
means Ask. Otherwise workers use Auto, even when both sides are Full.
The sandbox door cannot upgrade an owner question to an implicit allow
through the project's Full setting. Pons checks both effective modes
before creating the lane and again before spawning. A changed mode
invalidates the proposal. The owner sees the effective mode, task, checkout
and scope on a one-use approval. Concurrent copies of the same proposal
in one turn return `already_pending` while the first caller owns the
request. The duplicate receives no card, grant or confirmation of a
launch. A denial blocks identical proposals for the rest of that turn.
A later turn still needs its own authorization.
An allowed card is claimed under the
conversation lock. Cancellation, a changed turn, an expired grant or a
hold generation change vetoes dispatch. The owner does not have to
run a command. Each independent chat has four slots for model proposals
awaiting approval, launches and outstanding worker results combined.
Capacity is reserved before an approval appears and rechecked before
spawn. Declining a request or losing the waiting process releases its
reservation. A running worker counts until its result is delivered.
Other conversations retain their own capacity. Queued steps and automatic retries are unavailable.

Pons prepares a private return route before committing
the worker receipt. An unavailable route consumes no conversation slot.
If the receipt cannot be saved, Pons removes the new route. A route
alone cannot authorize delivery.

The daemon checks a private directory of pending returns even without
subscribers. With the worker slot locked it verifies the launch receipt
and registration, reads at most the last 512 KiB of the log and posts
the exit status and up to 4,000 characters of the redacted final answer
as a notice in that conversation. The notice and delivery flag commit
together. A restart or a repeated scan cannot post a second copy.
Each poll checks up to eight conversations in round-robin order. New
arrivals join behind waiting conversations. A busy slot is skipped until
a later pass. Finished workers in the same chat and pass share one
notice, with individual exit statuses and answers in launch order. The
daemon never waits for a running sibling to complete a summary.
No extra provider turn runs. Completion alone does not establish
verification, landing or deployment.

For a connected independent conversation, desktop Activity and phone
Options read workers directly by conversation ID. These controls poll
only while open. They never fall back to the project's original chat.
The paired client accepts a stop only from a running row issued by that
same host session. A confirmation names the lane and preserves its edits.

The owner can use `stop_worker` with the originating conversation
ID and a worker ID from its snapshot. Under the lane lock, Pons checks the
same launch, receipt, registration and access again. Remote stops require
both conversation ownership and the project permission used for agent
stops. A repository link alone cannot control workers. Stopping reports
only that run’s status and leaves the chat, sibling workers and edits intact.

Worker launches serialize replacement of the current state, log and exit
marker per repository and lane across processes. Different lanes can run
in parallel. A stop or log read rechecks the exact launch under that lock.
Late launch metadata merges only into that same run. Cost synchronization
skips busy workers and retries on the next read. Archived runs have distinct
file names even if they started in the same second.

New queued steps retain a private fingerprint of the item, lane, repository
and change. Enforced project calls also bind the originating chat and hold
generation. The advancing process checks these before launch. A changed
binding pauses the queue. Releasing a hold cannot revive an old request.
After launch the exact run receipt goes to the original chat, even across
provider session rotation. A queue read confers no ownership. Existing
unbound entries remain unbound. A failed lane lookup preserves pending work.
Each queued launch reserves a unique run ID in the private queue before
process creation. After a process crash, a matching recorded run consumes
the step once without starting another worker. Recovery checks the item,
repository, lane, change and run. An uncertain launch pauses the queue.
Resume checks the evidence again without rerunning that step. A person
can remove it after checking the worker. These checks convey no extra
permission or tool access.

The preflight operation reports the handling host’s tool discovery and
local checkout evidence for an authorized thread. File presence establishes
neither authority nor a deployment baseline. Unknown visibility, access or
state provenance blocks a change. Preflight reads no state contents.

Preflight and checkpoint verification require the registered checkout path
to resolve to itself. Redirecting an ancestor through a symlink leaves the
revision unknown, even if the replacement has identical commits. A symlink
in place of the Git marker also prevents checkpoint verification. Missing
revision evidence keeps a repository hold in place.

For a nested Terraform root, pass a checkout-relative `state_root` to
preflight. Each directory must be a real directory beneath the registered
checkout. The report covers only that directory's local state, backup and
lock markers. Missing local files cannot establish deletion or justify
recreation. A backup without a primary requires a recovery check. The
optional full `expected_revision` compares against HEAD only. A match
cannot establish review, provenance or permission. A hold takes priority
while independent read-only observations remain available.

To compare observations across hosts, call `preflight` on each candidate
with the same relative module selector. The returned `module_key` identifies
only that selector. Pass `candidates` to a fresh preflight for the connected
conversation, with one record per device and at most 16 records. The CLI
accepts repeated `--candidate` JSON arguments. All records must match the
selected module and name the same logical destination, including workspace.
Use lowercase SHA-256 tags for non-secret identifiers. Never supply state
files, credentials or provider output.

The comparison distinguishes inaccessible resources from an observed
resource and flags suspected recreation, different backends or lineages,
serial differences within a lineage and different snapshots at one serial.
`read_indexes_to_recheck` gives zero-based positions in the supplied array
where a single device reports both visibility and the expected HEAD
without a known denial or unavailable prerequisite. Each candidate may
include a read_path object with device_policy, repository_policy,
execution_identity, resource_permission, required_tool and target_reachability.
Each value is available, denied, unavailable or unknown. Omitted checks
remain unknown. The read_gaps array gives one missing check per incomplete
device, prioritizing denials, then unavailable prerequisites, then unknowns.
Only complete_read_indexes_to_recheck identifies devices reporting every
read prerequisite together. No check transfers between devices. No serial
number breaks ties. Conflicting state still blocks changes.
Check that device's live permissions and identity again before proceeding.
An empty conflict list, matching snapshots or a higher serial cannot
establish authority. Supplied observations are advisory and transient.
They cannot clear a local blocker, authorize a write or release a hold.

Checkpoint reads reconcile the current thread’s canonical decisions and
cached check evidence. Observe persists a redacted record. Hold records
a stop on future operational work. It does not interrupt active processes.
Release requires explicit owner action and never resumes a job. Operations
remain blocked when the deployed revision cannot be established. Proposal
and answer indexes are separate. Free-text answers are never copied.

On paired phones an owner can open Operation details in an independent
chat’s Options. The phone reads the checkpoint on demand and on refocus
while expanded. It shows the host observation time, hold, numbered
decisions and blockers using the desktop projection. The paired client
discards the release cursor. Failed refreshes hide old evidence. Reading
never stores an observation, changes a hold or resumes work.

The desktop catalog reports holds separately from pending owner requests.
Opening Operation details reads a timestamped checkpoint for that thread.
Refresh reads again without saving or resuming. Each reply identifies its
thread. The desktop shows only option numbers, local landing outcomes and
known blocker descriptions. Both placing and releasing a hold require
confirmation. The desktop uses only `release_reviewed` with the cursor
returned by the held checkpoint. The same operation is available to the
owner through CLI and MCP. A new hold, even while already held, changes
the generation. Under the checkpoint lock the daemon compares the cursor
with that generation and the current evidence, including pending approval
IDs, then checks the saved evidence. Observation time alone can differ.
The cursor grants no permission. A failed release requires fresh review
and never falls back to an unconditional request or resumes work.

The desktop Activity panel remembers visibility per chat and becomes a
sheet below 850px. Events, reported workers, captured logs, checks and
sources come only from the loaded conversation. Routine events move to
Activity. Failures, requests and unfamiliar events stay in the transcript.
Worker labels show the last report, which can be older than live state.

## Pons chat (M8)

Each registered repo has one **main chat**: a Claude Code or opt-in Codex conversation that
acts as the person's orchestrator and works only through Pons (#64; events
waking it are #65, the app's chat view #66, lane agents as chats #67,
interactive approvals #68).

**Claude turns run in a live process** (#68; see [Live turns and
approvals](#live-turns-and-approvals-68)). With live mode off
(`PONS_CHAT_LIVE=0`, or after Claude Code rejected the stream-json input
flags) every turn is its own short process. Either way `claude` runs with
cwd = the repo root (the main checkout):

```
claude -p --output-format stream-json --verbose --permission-mode <mode> \
  --permission-prompt-tool mcp__pons__pons_permission_prompt \
  --settings <permissions json> --append-system-prompt <orchestrator prompt> \
  [--model <m>] (--session-id <uuid> | --resume <uuid>) \
  --strict-mcp-config --mcp-config <json: pons = `<this pons> mcp`> \
  [--input-format stream-json --replay-user-messages]   # live
```

In per-turn mode the message goes on stdin (a file, so long messages stay out
of argv and no variadic flag can swallow it). The first turn picks a UUID and starts the
session with `--session-id`; once Claude Code's `system`/`init` event has
reported the session, later turns `--resume` it (a first turn that dies before
that starts a fresh id next time). The MCP server is this machine's `pons`
(`$PONS_BIN`, the running `pons`, `pons` next to `ponsd`/the app, else PATH)
with `PONS_ACTOR=agent:main-chat[@model]`, `PONS_THREAD=pons:chat/<repo dir
name>` and `PONS_CHAT=<root>` (plus `PONS_HOME`/`PONS_SOCKET`/`PONS_DAEMON`
when set). Like agent runs, `claude` runs under an `sh` wrapper in its own
process group that writes an exit file, and its output goes to a file, not a
pipe: a turn survives its runner dying, and the next runner carries on from
the last line already in the transcript. `$PONS_CLAUDE` overrides the binary.

**Orchestrator prompt.** `crates/pons-api/src/chat_prompt.md`
(`include_str!`, with the repo, its name and the lanes dir filled in). It says:
never edit the main checkout; there is no shell, use `pons_test`/`pons_review`;
commands for the person go in their own fenced code block marked `sh` (they
get Run here and Open in Terminal, #147), never "use Claude Code's Terminal
panel", and `!` output arriving with a message is not to be re-run;
answer questions from the code without a lane; for small changes create its
own lane (`pons_lane_new`, the request as intent or `issue=`), edit inside the
lane path, review, `pons_land test=true`, leave a `pons_note`; ask when
unclear; use issues; never approve protected paths or waive secrets. Work is
**sized first** (#82): the chat sizes work internally and leads with the outcome.

| Size | Shape |
|---|---|
| small | one lane, one coder (usually the chat itself), checks, land; no tester, reviewer or retries |
| medium | one lane: a coder, then a reviewer queued after it (`pons_agent_start queue=true role=reviewer`, #80) |
| big | a task (`pons_task_new` named by its goal, `steps=["tester","reviewer"]`), split into problems A–Z (`pons_task_split`), task-level tester and reviewer on the combined result, attempt B on failure (`pons_task_retry`), landed as one unit (`pons_task_land`) |

It also states the depth rules (≤ 3 agent layers; workers can't spawn,
coordinators spawn only workers; nothing is called "lead"), picks
subscription/model/effort per agent from `pons_agent_options` (cheap and
fast for simple work, the strongest with high effort for hard work, passed
to `pons_agent_start` and the task tools), and the guardrails: a soft-cap
warning in a tool result means the start happened and the chat must say it
is over the cap (never a refusal); the attempt cap (`max_attempts`) means
stop and report; the person's overrides ("just do it yourself", "use opus",
"no tester") win. Coordinators get a shorter version of the same rules in
their prompt (`tasks::COORDINATOR_RULES`). A unit test checks the prompts
carry these rules and name real tools.

**Safety defaults.** `--permission-mode` and `--settings` `defaultMode` come
from the approval mode (#144: `default` for Ask, `auto` for Auto,
`bypassPermissions` for Full access). The rules mirror the approval policy
(#68), so in Ask whatever isn't allowed or denied there goes to the
permission prompt tool and a person answers it (in Auto, Claude Code's
classifier decides first; in Full access nothing asks, but the deny rules
still hold):
- allow: the pons read tools (`approvals::PONS_READ_TOOLS`), the lane tools
  (`PONS_LANE_TOOLS`, except `pons_sync`/`pons_snapshot`, which without a lane
  act on the main checkout), `Read`, `Glob`, `Grep`, `LS`, `TodoWrite`, and
  `Edit`/`Write`/`MultiEdit`/`NotebookEdit` on `//<lanes dir>/**`, which is
  also an `additionalDirectories` entry (lanes live outside the main checkout
  by default);
- deny (wins over allow rules in the user's own settings): the edit tools on
  `//<repo>/**` (unless the lanes dir is inside the repo, where that would
  cover the lanes too); the owner's tools (`OWNER_ONLY`, see [Who may use
  which tool](#who-may-use-which-tool)) and `pons_permission_prompt`; the
  chat's own controls (`CHAT_SELF_TOOLS`: `pons_chat_send`,
  `pons_chat_unsend` (#183), `pons_chat_stop`, `pons_chat_reset`,
  `pons_chat_end`, `pons_chat_delete`); and the file tools on Pons's own state
  (`~/.pons/agents.toml`, `permissions.toml`, `chat/**`);
- ask: `AskUserQuestion`, so it always reaches the permission prompt and the
  owner answers it (#157);
- everything else (`Bash`, `WebFetch`, `pons_land`, `pons_publish`, issue
  writes, ...) asks;
- `--strict-mcp-config`: only the pons server, never the user's other MCP
  servers (or a second `pons` with a different actor).
`pons mcp` started with `$PONS_CHAT` also refuses `pons_chat_send|stop|reset`
itself, so the chat can't message, stop or reset itself even if the rules
changed. The chat gets no brokered secrets (lane agents it starts get theirs
as usual); its tools still act as `agent:main-chat`, so protected paths and
secret waivers still need a person.

**Storage**, in `~/.pons/chat/<repo key>/` (`$PONS_HOME`; the key is the one
agent runs use, from the repo root):

| File | What |
|---|---|
| `chat.json` | `ChatState`: `session_id`, `session_started`, `model`, `last_seq`, `turns`, `queue`, `running` (turn, pid, started_at, messages, session, stop_requested), `recorded_turns`, `cost_usd`, `total_tokens`; per session (#69): `session` (number), `session_started_at`, `session_lanes`, `session_turns`, `session_cost_usd`, `ending` (the settle message id), `context_tokens`, `context_limit`, `context_noticed` |
| `transcript.jsonl` | the current session's append-only `ChatEntry` lines: `{seq, ts (unix ms), turn?, line?, kind, ...}` |
| `turns/<n>.log`, `.exit`, `.prompt`, `.briefing` | each turn's raw stream-json (0600), exit code, prompt and (first turn of a session) briefing |
| `turns.jsonl` | finished turns as `AgentRunRecord`s (all sessions) |
| `sessions/<n>/` | an ended session: `session.json` (`ChatSession`), `transcript.jsonl`, `turns/`, `summary.md` (`end` only); files read-only |
| `lock`, `runner.lock` | `flock`s: state updates; the one runner |

Entry kinds (`kind`): `user {text, from}`, `event {text, source}` (#65),
`turn_start {messages, session_id, resumed, model}`, `turn_input {messages}`
(live: messages a running turn took in), `approval_request {id, category,
tool, input, summary, requester, lane}`, `approval_answer {id, status,
always, by, message}` (#68), `assistant {text}`,
`tool_call {id, name, input}` (inputs over 4 KB become `{"_truncated": ...}`),
`tool_result {id, name, is_error, text, truncated}` (first 2000 bytes),
`stderr {text}` (non-JSON output lines), `turn_end {exit_code, stopped, error,
duration_ms, usage, model, result}`, `notice {text}` (reset, dropped
messages, session ends and briefings, the context meter), and for `!`
commands (#147) `shell {id, command, cwd, by, lane?}`, `shell_output {id,
text, capped?}` and `shell_end {id, exit_code, stopped, duration_ms, bytes,
tail?, note?}`. `seq` is a cursor
that keeps increasing across resets and sessions. `chat_log {since}` also returns
entries newer than `since` from sessions archived since, so a follower whose
cursor predates an `end` still sees the settle turn's `turn_end`. Assistant
text arrives per message block, not token by token (no
`--include-partial-messages` yet).

**Queue and concurrency.** One turn at a time per chat. `send` appends the
message to the transcript and the queue; when the running turn ends,
**everything queued runs as one follow-up turn** (merged: "N messages arrived
while you were busy; answer them together: 1. … 2. …", events prefixed
`[Pons event]`), so a burst costs one turn and the model sees it whole.
(In live mode a message sent mid-turn goes to the running turn instead, at
its next step; see #68 and L103 below.) A message is shown as **queued** only while a turn is running
(`ChatSent.queued` likewise); one sent with no turn running is starting
one, so the apps show it as a normal message with a quiet "starting…" until
its turn begins (#144). `stop` interrupts a live turn (below); a per-turn run gets
SIGTERM on its process group and exit 143; the turn
ends with `stopped: true` and queued messages then run, unless
`--clear-queue` drops them (a `notice` says so). `reset` (refused while a turn
runs) archives the transcript and raw logs and forgets the session; queued
messages go to the new session.

**Who runs turns.** A runner (`pons_api::chat::drain`) holds `runner.lock`
and works through the queue, picking up a turn left by a runner that died.
`ponsd` runs chat requests itself (not on the repo's owner thread) and drains
the chat on a blocking task, emitting each entry and status change as `chat`
events on `/v1/events`; at startup it resumes any registered repo's chat with
queued messages or an unfinished turn. Without the daemon, a chat request that
leaves work starts a detached `pons chat worker` (hidden command, its own
process group, output in `worker.log`). Every chat request checks whether a
runner is needed, so nothing waits on a dead one for long.

**Backend boundary (#268, L155 step 2).** `chat/backend.rs` dispatches a
small `ChatBackend` enum (`claude` and the `codex` adapter): capabilities,
start/resume, start turn, steer, interrupt, answer request, close, and event
normalization. Claude's launch arguments and settings, stream-json parser,
FIFO/replay and task-control protocol, context fallback and cumulative-cost
subtraction live under `chat/backend/claude`. Turn completion consumes a
normalized `TurnOutcome` (answer, error, usage, native session id, model,
context and created lanes), not raw vendor output. Native tool-call ids stay
on transcript entries.

Pons still owns queue delivery and Unsend, transcript sequence and recovery,
archives, briefings, event batching and failure alerts, decisions, attachment
storage, owner shell commands, approval policy and card persistence. Current
sessions (`chat.json`), archived/current `ChatSession` records (`session.json`),
running turns and the chat's cost journal (`turns.jsonl`) carry `backend`.
Missing fields deserialize as `claude`; `session_id` remains the native id and
all existing JSON keys remain. Cost journal rows flatten the existing run
record alongside backend identity; the existing cost aggregation is unchanged.
The shared boundary preserves Claude behavior. Codex selection and its release
gates are described below and in the [design](design/codex-orchestrator.md).

### Codex main chats (#268, L155)

The desktop model picker labels Codex as GPT and refreshes agent options
when opened. General and project chats share the provider picker. On iPhone, the
model control stays above the transcript and opens a scrollable sheet with the active model marked and a separate reasoning selector (#285, #289).
General loads host model settings without a repo argument. Project chats
request settings for their registered path (#287). A
configured model list takes precedence over the CLI discovery cache. Lane
follow-ups still use their own provider. Setup accepts either signed-in CLI.

**Transport.** The second backend owns a
private `codex app-server --listen stdio://` child under the same drain-runner
lock. It uses the default 0.159.2 protocol contract with an explicit client
method allowlist, without experimental opt-in. There is no exec fallback,
shared daemon, native approval UI or native background-task control.
Every unsupported server request receives an error or refusal, including all
native escalation requests. The existing home and `account/read` ChatGPT
sign-in are required; an API-key account is refused before any input. Other
CLI versions are refused until their contract is verified. The provider is
OpenAI, with API-key environment variables removed and provider auth overrides refused.

Decision 36 (owner, 2026-12-14: **build on it, fail closed**) accepts the
isolation recipe from the design's probe. Before each start,
`config/read` inventories effective and reported layer MCP names. One nested
map disables them, enables only Pons, disables apps and plugins, and marks
cwd and git root untrusted. No dotted overrides or owner config writes.
The adapter requires Pons's thread-scoped startup `ready` event and checks
all pages of `mcpServerStatus/list`. In 0.159.2, the unfiltered
[status handler](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/app-server/src/request_processors/mcp_processor.rs)
uses a [separate discovery connection](https://github.com/openai/codex/blob/rust-v0.159.2/codex-rs/codex-mcp/src/mcp/mod.rs), so a thread open
(start) starts two `pons mcp --enforce` children with the same binding:
the thread's connection and Codex's temporary inventory probe. This is not a
duplicate Pons server entry. The probe cancels its startup token and drops its
connection manager after discovery. Passing `serverName` would reuse the thread
connection but hide other servers; Pons keeps the full inventory check.
Any other server startup or running/unknown server status closes the child and fails before input. Effective
sandbox/approval settings are checked too: read-only, network disabled,
`approvalPolicy: never`. Fork is not offered; any future fork must use the
same fresh config and verification path. This is enumerate-and-disable with
a post-start check, not a guarantee that an unwanted process never starts.

**Host execution and exports (#274, F10).** The 0.159.2 isolation map also
sets `notify = []` and disables lifecycle hooks (including the `codex_hooks`
alias and plugin hooks). Empty hook tables are insufficient: Codex discovers
inline hooks and `hooks.json` additively across layers. Both hook features and
plugins must be off. All three OTEL exporters are `none`; prompt/response/
guardian and tool-result logging, analytics and feedback are disabled.
`history.persistence = "none"` disables the shared input-history file;
resumable rollouts still remain in the owner's existing `CODEX_HOME/sessions`.
SQLite and logs are pinned to that home, with no alternate export directory.

The same nested controls are supplied as top-level `-c` TOML values **before
app-server bootstrap** and in every thread start map. This matters
because telemetry initializes at process startup, and 0.159.2 `config/read`
has no thread selector: a thread-only override cannot establish the process's
policy. No dotted override keys or owner config edits are used. The model
provider stays `openai`, `openai_base_url` is empty (normal ChatGPT routing),
and `chatgpt_base_url` is the standard ChatGPT backend. Inherited OpenAI
provider definitions, command-backed auth, shell environment `set` entries,
custom model catalogs, realtime endpoints and retired remote thread-store
endpoints are refused where they cannot be reliably cleared by deep merge.
Unused non-OpenAI provider definitions cannot be selected. API-key, endpoint,
proxy, telemetry, shell-startup and other `CODEX_*` environment overrides are
removed from the child, preserving `CODEX_HOME` and the owner's sign-in.
ChatGPT remote control is not a config setting: a stdio app-server looks up a
persisted enrollment for its client name in the owner's state database and
would connect if one were enabled. Pons sets 0.159.2's internal
`CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED=1` marker so the chat's
app-server never enrolls, and never calls remote-control methods.

Login shells, shell snapshots/profile loading, proxy features, native
subagents, memory generation, browser/computer use, realtime, image generation,
web search, code-mode hosts/prewarming and automatic dependency installation
are disabled by their versioned config controls. Ordinary native commands
remain subject to the checked read-only/no-network sandbox and never approval.
TUI notifications and update checks are disabled too. Skills/instructions
are not executable authority; Pons's tool policy and sandbox still apply.

**Direct Pons tools (#274, F11).** Codex 0.159.2's stable, default-on
code-mode host is a separate local process running model JavaScript in V8;
it is not launched inside the native read-only/no-network OS sandbox. V8
exposes tool callbacks but no filesystem, network, process or environment
APIs. That runtime boundary is not a substitute for the required OS sandbox,
so Pons keeps the host off. Model metadata can still select code-mode-only
despite `features.code_mode=false`, which made F10 block Pons tool calls.
The narrower supported path is
`features.code_mode = { enabled = false, direct_only_tool_namespaces = ["mcp__pons"], excluded_tool_namespaces = [] }`:
Pons tools remain direct JSON calls even in code-mode-only mode, without
deferral or JavaScript execution. They still traverse the same MCP handler
and every call reaches Pons's session-bound `--enforce` check.

Pin `features.non_prefixed_mcp_tool_names=false` to keep that namespace
stable, and `features.code_mode_host = { enabled = false, disable_in_process_fallback = false }`.
In 0.159.2 either host field being true selects the standalone host provider;
the fallback flag does not sandbox it. Both fields and the direct-tool lists
are verified before and after every start. No remote host CLI argument
is passed. Native code-mode cells remain unavailable; no model catalog is
rewritten to force direct mode. Fake tests require this direct path for Pons
calls with the host off, and reject lost routing on start. Real lane
creation, follow-up, provider settle and process-tree checks must be
repeated before release; this source audit and fake coverage do not clear #274.

Before **and after** each thread start, `config/read` with layers must
report the pinned controls, and `configRequirements/read` must report no
managed requirements. Any conflicting effective value, unreadable/missing
verification field, active nonempty managed/unknown layer, or un-clearable
execution/export setting refuses the chat before a turn and names the
setting without printing its value. Overridden user notify/hook entries are
permitted only with the disabling controls verified. The thread response
separately confirms OpenAI/read-only/no-network/never. These checks do not
prove that managed startup code could never run before the first response;
managed configuration remains unsupported and the real-machine release gate
still applies. Repeat the F10 turn-end, follow-up and provider-switch checks
before release. Claude remains the default.

**Temporary threads (0.2.24).** Pons never uses a persistent thread for
General or project GPT chats. Every turn uses `thread/start` with
`ephemeral: true`. A missing or false confirmation or a non-null saved path
stops the turn before any transcript or user input is sent. An old native
thread ID is never resumed, even when reopening an existing Pons session.
The built-in Codex lane, Ask and test commands pass `codex exec --ephemeral`.
User-supplied custom commands retain their own history settings.

Pons keeps its local chat history. After checking isolation and idle status,
a follow-up uses `thread/inject_items` to supply up to 128 KiB of recent
completed exchanges from this session, including delivered steering messages,
attachment references, assistant messages and selected Pons tool results.
Tools are never re-executed. Failed, stopped, unsent, queued and interrupted
inputs are excluded. A reset or provider change starts with a clean context.
This keeps Pons activity out of Recents without changing other Codex chats.

Messages that cannot steer wait until completion. The native thread ID,
connection generation, input correlation ID, native turn ID and delivery
state are kept locally for recovery. Usage counters start at zero on each
fresh thread. Stop requests `turn/interrupt` before closing the child.
An interrupted turn may already have performed actions. The notice asks
the person to check the transcript before resending.
A recorded completion is recovered from the private notification journal.

Completed assistant blocks and tool calls/results use the shared transcript,
with native call ids and `mcp__pons__pons_*` names for attribution. Reasoning
and unknown notifications do not become assistant text. Token usage is the
cumulative total difference, with cached input removed from uncached input;
missing/reset/uncertain counters remain incomplete. Known model rates give an API-equivalent estimate per request.
Additive `cost_unknown_turns` counts on status and sessions describe numeric
cost totals' coverage. Context is approximate latest input usage and the
reported window (`context_approximate: true`); an absent window is unavailable
(0), never Claude's fallback. An interrupted turn with no usage report leaves
context unavailable; `pons chat status` says so for an already-started session
instead of claiming that it has no turns.
Sessions, running turns and cost rows retain `backend: codex`.

Running Codex turns use the same progress collector as Claude: their normalized
assistant messages and tool calls/results supply the last activity timestamp
and label. Unknown notifications and reasoning never reset that clock or appear
in progress rows; raw notification-log writes are not chat activity.

**Selection and sessions.** The owner can select Codex for General and repo main chats in
agent settings or the desktop/phone model picker, or with `pons chat send
--subscription codex --model <model> --effort <effort>` (`pons_chat_send` has
matching fields). The resolver returns subscription, model and effort.
General honors the global default and explicit choices. It uses the General
workspace, briefing, identity, watch rules and approval policy. If it has
no enclosing Git repository its own directory is the config isolation root.

A provider switch queues a settle turn on the **old** provider after its
existing work. Only after that turn succeeds does Pons archive the session
with its summary, apply the new provider, clear old model/effort names, and
start the queued message in a new session with the normal Pons briefing.
No vendor transcript is imported. If settling fails or is stopped, the switch
and subsequent messages wait: retry End or explicitly Reset without settling.
Reset archives the Pons transcript locally. Pons leaves previous persistent Codex threads alone. No provider fallback is attempted.

**Enforcement and recovery.** Pons's sole MCP server runs `pons mcp --enforce
<binding>`. Its Pons session binding is persisted before Codex starts MCP;
the native thread id arrives later. Archive/reset revokes the binding.
Only this entry sets `default_tools_approval_mode: "approve"` (the 0.159.2
schema's `AppToolApproval` values are `auto`, `prompt`, `writes`, `approve`).
This lets calls reach Pons's own `--enforce` policy and approval cards (decision
33); without it Codex's `approvalPolicy: never` rejects them before Pons can
check them. No other server gets this setting.
The server env is constructed explicitly, with the chat identity, Pons home,
running daemon's socket (`ponsd` sets `PONS_SOCKET` to its actual listener,
including `--socket`) and `PONS_DAEMON=require`. The app-server itself receives
no inherited `PONS_SOCKET`, `PONS_DOOR`, `PONS_DAEMON` or `PONS_LANE`; only the
explicit Pons MCP entry receives the trusted runner's socket. It never copies
`PONS_DOOR` or the inherited `PONS_DAEMON` mode into that entry. `--enforce` with
`PONS_DOOR` is refused. An inherited `pons` entry containing anything other
than command/args/enabled is refused in every reported layer, so owner/project
env, cwd, tool filters and timeouts cannot survive a deep merge.

**MCP call lifetime (#274, F12).** The launch/start isolation map pins
`mcp_servers.pons.tool_timeout_sec` to the approval lifetime plus 120 seconds
(default **1920 seconds**). In the pinned 0.159.2 schema it is a JSON number
(`double`, seconds); `config/src/mcp_types.rs` deserializes it as a duration.
The same map is checked by `config/read` before and after each start:
a missing, shortened or otherwise different timeout refuses the turn. The
server is pinned before process bootstrap too: `config/read` cannot inspect
thread-only overrides. Verification recognizes 0.159.2's omission of empty
`env_vars` when serializing its typed config; the timeout has no such omission
exception. Original user/project layers still refuse inherited Pons fields. The
explicit MCP env also pins `PONS_APPROVAL_TIMEOUT_SECS` to that same lifetime,
including a configured override; Codex does not inherit arbitrary env into
its MCP children.

Source audit of 0.159.2: `codex-mcp/src/rmcp_client.rs` defaults tool calls to
300 seconds. `rmcp-client/src/rmcp_client.rs` wraps `tools/call` in
`active_time_timeout`, using RMCP `PeerRequestOptions::no_options()`. Expiry
drops the response future without a `notifications/cancelled` notification:
its pinned RMCP 3.2.0 has no request-handle Drop cancellation, and only sends
that notification for its own configured timeout or explicit cancel. Pons
cards are ordinary pending calls, not MCP elicitation, so they do not pause
Codex's timer. The pinned longer timeout is therefore required, independently
of cancellation support.

As a second guard, an MCP `notifications/cancelled` for a call waiting in
`--enforce` closes its card as **cancelled**, with **Codex stopped waiting**.
A per-call cancellation scope also covers handler-specific protected-path
and secret cards raised after the initial policy gate; other simultaneous
calls have independent scopes. These waits use the same daemon-only path
and pinned card lifetime. The request's cancellation token is checked before
dispatch; that call never runs after cancellation while waiting, even if
Allow raced with it. Cleanup
waits for an in-flight card creation reply so it cannot lose the card's id,
and uses a new ponsd connection if polling was interrupted. The host-only
`chat_approval_cancel` RPC checks the session, card id, creation time and
waiter PID under the same state lock as Allow. A late Allow fails; duplicate
or unknown notifications cannot cancel a retry's card. Cancellation cannot
undo an action already dispatched. If ponsd is unreachable, the handler still
refuses execution; normal expiry/turn cleanup closes any unreachable card.
Cancellation emits the usual approval-answer event. There is no remote or
model-facing tool for this internal waiter cleanup.

The app-server PID and OS birth token are saved with its connection generation
before initialization (a reused PID is never treated as the old child).
Before a new connection the runner waits for the old child to exit, kills it if
necessary, and refuses to reconnect while it remains alive. Initialize's
`userAgent` must start with `<originator>/0.159.2` exactly, where the
originator is `pons` (0.159.2 sets it to the client's `clientInfo.name`) or one
of Codex's own names; later tokens (the terminal's) are ignored, and any other
version is refused with a clear message.

**Questions.** GPT uses `pons_question` to wait on a standard Pons card.
Choices, multiple selection and typed answers use the existing owner reply
flow. Stop, refusal and timeout do not invent an answer. This works in
ordinary Codex sessions without enabling experimental tools or plan mode.
The defensive native requestUserInput handler remains available.

**Direct edits and background commands (0.2.23).** The live GPT session
can use `pons_edit` in General's own workspace or an open lane created by
this session. Project edits match the lane creation receipt by name, path
and change ID and must satisfy its scope. Creation never overwrites a file.
Replacement requires one exact match in UTF-8 text up to 4 MiB. On Unix,
directory handles and no-follow opens protect the path. Protected metadata,
links and the primary checkout are excluded. These are Pons operations,
with no raw write grant to Codex.

On macOS `pons_background` starts a read-only offline command with a
clean environment through the chat shell runner. Ask mode shows a command
card unless already allowed. Output and Stop use the usual shell controls.
GPT can read or stop its own commands with `pons_background_output`.
The runner does not take over arbitrary foreground Codex terminals.

**Input and settings.** Switching to GPT starts in Ask. The owner can
choose Auto or Full for Pons tools and lane agents. Auto asks on ambiguous
Pons calls. Full keeps mandatory owner checks. Native commands stay read-only
and offline in all modes. GPT may also delegate work to lane agents. The person's `!`
commands use Pons's shell runner.

Images are copied into the chat's attachment directory and delivered as
`localImage` inputs on both start and steer. Other files use the stored
paths in the message. Only paths are recorded in the turn's image manifest.
The original message and the attachment API remain available after resume.

The header says **GPT via Codex**. The app and `pons chat status` use
`cost_unknown_turns` (and session coverage) to show **unknown**, or a known
subtotal plus unknown; absent dollar usage is never presented as $0.

Rates follow the [OpenAI model pages](https://developers.openai.com/api/docs/models/)
as of December 17, 2026. The parser separates fresh input, cache reads,
cache writes and output per request and applies long-context pricing above
272,000 input tokens. Unknown models or incomplete counters leave cost
unknown. Subscription charges may differ.

Automated provider tests use isolated fake agents. Real-machine checks use
disposable repos and homes. Validate sandbox restrictions, lane creation,
resume and provider switching as well as the desktop and paired phone before
distribution. Claude remains the default.

**Cost.** Each finished turn is an agent run: agent `main-chat`, kind `chat`,
lane `(main chat)` (not a valid lane name, so it never mixes with a real
lane), no change id, model from the stream, usage and cost from the `result`
event. Like agent runs they're copied into `agent_runs` lazily (`log`,
`review`, `why`, `cost`, `land`), so `pons cost` shows them under `by_agent`
(`main-chat@<model>`) and `by_lane` (`(main chat)`). `pons chat status` has the
running totals.

**API.** Requests (socket, `/v1/rpc`, in-process): `chat_send {text, from?,
subscription?, model?, effort?, attachments?}` → `{id, queued, status}`; `chat_log {since?, limit?, wait_ms?, decisions_rev?}` →
`{entries, status}` (`wait_ms` ≤ 30000 long-polls for an entry after `since`,
so clients follow without a stream, or for the decisions' revision to differ
from `decisions_rev`, see [Decisions](#decisions-l116)); `chat_open {limit?}` → `{created,
entries, status}` (#128: creates the chat's storage and current session if
missing; never starts the agent); `chat_status` → `ChatStatus {repo,
running, turn, turn_started_at, queued, queue, session_id, model, turns,
cost_usd, total_tokens, last_seq, session, session_lanes, ending,
context_tokens, context_limit, effort, agent_started, background_tasks,
foreground_tasks}`; `chat_task_stop {id, by?}` → `{task, already}` (see
[Stopping one command](#live-turns-and-approvals-68));
`chat_stop {clear_queue?}` and
`chat_reset` → `ChatStatus`; `chat_unsend {id, by?}` → `{id, message, status}`
(#183: takes back a queued message, see below); `chat_attachment {message,
index?, full?, max?}` → `{message, index, name, mime, stored_mime, size,
full, width?, height?, data}` (#199, see Composer details); `chat_end` → `{id?, archived?, status}` (`id` is
the settle message to follow like a sent one); `chat_sessions` →
`[ChatSession {id, backend, session_id, started_at, ended_at, ended_by, turns,
cost_usd, lanes, summary, current}]`; `chat_show {id}` → `{session,
entries}`; `chat_delete {id}` → `ChatSession`; `chat_briefing` → `{text}`; `chat_events` (see below);
`chat_run`, `chat_run_stop` and `chat_run_output` ([`!`
commands](#-commands-and-code-block-actions-147)). `ChatStatus.shells` lists
the chat's running commands, `ChatStatus.decisions` its open
[decisions](#decisions-l116).
`pons chat send --wait` follows with `chat_log`
until the turn answering its message ends (non-zero exit if it failed or was
stopped); `pons chat log -f` follows forever. For the app (#66): load with
`chat_log {limit}`, then follow with `chat_log {since: last seq, wait_ms}` (or
`/v1/events` `chat` events remotely); send with `chat_send`, Stop with
`chat_stop`; a message is queued until a `turn_start` lists its id.

**Unsend (#183).** A person's message (`source` `user`) can be taken back
while it's still in `chat.json`'s queue and not yet handed to the live
process (`sent` unset): `chat_unsend` removes it from the queue under the
chat's lock (the lock the runner takes the queue under, so the two can't
both have it), appends a `message_unsent {id, by}` entry (clients hide the
`user` entry with that `seq`), and returns the message (text and
attachments; the stored files stay) so a client can put it back in its
composer (Edit). A message the running turn took in (`turn_start` /
`turn_input`), or one written to the live process (it's read at the turn's
next step and can't be taken out of its input), is refused with "already
taken by the running turn"; Stop, then send a corrected message. `!` command
output the message carried moves to the next queued message (skipping settle
turns, which use their own prompt), or the next one sent. Live delivery reads
the message contents again under the lock, including any moved output.
An agent actor can only unsend its own messages. In live mode a person's
message sent mid-turn waits in the queue for the turn's next step (L103,
`next_step` below), so it can be unsent or edited until the turn's current
step ends. App: hovering a queued message or focusing its actions with the
keyboard shows Edit and Unsend (a mid-turn one is marked "sends at the next
step"); one the running turn has shows "Being worked on" and Stop. Phone
(L103): Edit and Unsend under a queued bubble, or long-press it for the
same choice; Edit asks before replacing a draft. Edit reads the message's
attachments back from the host first (`chat_attachment` with `full`, #199),
whichever device sent them, so they go back in the composer as they were;
any that can't be read back or don't fit what the phone can send in one
message (about 2.5 MB) are left out after asking, and their tokens removed
(the rest renumbered). Read-only phone connections don't offer Edit or
Unsend.

**Mid-turn messages wait for the next step (L103).** A person's message
(`source` `user`) sent while a live turn runs is queued with `next_step:
true` and is not written to the process until the turn's output shows its
current step ended: the model finished a message (an `assistant` text or a
`tool_call` entry) or a tool returned (`tool_result`). Subagent traffic
doesn't count (its parent tool is still running). Then the runner clears
`next_step` on everything queued (under the chat lock) and writes it as
usual; Claude Code reads input that arrived before its next model call, so
it joins the turn there (`turn_input`), or, if the turn ends first, starts
the next one. There's no timer: a turn that ends first clears `next_step`
and the message goes as the next turn. A held message holds the ones after
it (they go in order). Pons events aren't held. The window is the rest of
the step that was running when it was sent: sent while a tool runs, it can
be edited until the tool returns; sent while the model writes, until it
finishes that message. Per-turn runs (live off) were already queued until
the turn ends. With live input enabled, Codex claims a queued human message
under the chat lock and sends `turn/steer` with the expected native turn ID.
A matching acknowledgement records `turn_input` for CLI waiters and clients.
A stale-turn rejection restores the message at the front for the next turn.
A missing or ambiguous acknowledgement reports uncertain delivery without
automatic replay. Events, settings changes, stops and provider switches
preserve the queue boundary.

**App view (#66).** Each repo has a Chat tab (first tab, and a Chat row under
the repo in the sidebar, pulsing while a turn runs). It loads the last 200
entries, then long-polls `chat_log {since, wait_ms: 25000}`. Assistant text
is rendered Markdown (built as elements, never raw HTML). Tool calls are one
line each, expandable to the raw input and result: pons tools read as actions
("Created lane hello-txt", "Landed hello-txt") with links to the lane, the
Activity and Issues tabs (#91; older Landing/History/Agents/Cost links map
onto Activity) and PR URLs found in the result; other
tools (Read, Write, ...) are muted. Pons events are a tinted card; notices
are centered lines; `turn_end` shows how it ended, its duration and the cost
marked "est." (API prices; subscriptions aren't billed per turn). Messages in
`status.queue` show as queued below the running turn (a `next_step` one
as "sends at the next step", L103), and a message sent
mid-turn is placed before the `turn_start` that answers it. Composer (#104,
shared with lane agent chats, like T3 Code's): a textarea ("Ask anything. @
files, / commands"; Enter sends, Shift+Enter is a new line), attachment chips,
and a row with a paperclip, the model and effort button and Send, which is a
round Stop (the only red in the app, a state colour) while a turn runs;
"Stop and drop queue" (`clear_queue`, after a confirmDialog) shows while
messages are queued, and New session (`chat_reset`, after a confirmDialog)
sits in the header. A new-session notice ("started session N", "session N ended") clears what came
before it. Unknown entry kinds render as notices. The transcript and composer share a centered column with a 40rem
reading measure and 1rem prose. Controls retain compact type. Nested lists
preserve paragraphs. An unfinished fence allows copying. Shell actions
require a closed fence and the existing password checks. A sent message has its
time to its right (with the date if it wasn't today), in the margin so
messages line up; without room there, on hover. The transcript ends above
the composer however tall it gets (text, chips, window size): a reader at the
end stays there, one who scrolled up keeps their place, and typing never
scrolls it. Markdown tables render as on GitHub (a header and a separator row
with as many cells, also right under a paragraph; on the phone too), and a
wide one scrolls inside itself.

**Composer details (#104).**
- **Attachments.** The paperclip opens the system file picker (Tauri
  `pick_files`); files can also be dropped on the chat (Tauri gives paths) or
  pasted (images and files are read in the webview and sent as base64).
  `chat_send` takes `attachments: [{name?, mime?, path? | data?}]` (at most
  10 per message, 10 MB each; a clear error otherwise; a message may be only
  attachments). They're copied to the chat's `attachments/<message seq>/`
  and recorded on the `user` entry and the queued message as `{name, mime,
  path, size}`, so history shows them as chips. Live turns send images
  (PNG, JPEG, GIF, WebP) as base64 `image` content blocks in the stream-json
  user message and list other files by path in the text; per-turn runs
  (`PONS_CHAT_LIVE=0`) and lane agent follow-ups list every file by path
  ("Attached files … read them from these paths: …"). `pons chat send
  --attach <path>` and `pons_chat_send attachments` (paths) do the same;
  `pons agent send --attach/--model/--effort` and `pons_agent_send` match.
- **Reference tokens (#156).** Attaching (pick, drop or paste) puts a token
  at the cursor: `[Image #1]` for images, `[File #2: name.pdf]` for other
  files, numbered by the attachment's place in the message (images and
  files share the count). Chips show their number; removing a chip deletes
  its token, deleting a token drops its attachment, and the rest renumber.
  The helpers live in `packages/pons-client/src/attachmentRefs.ts`, shared by
  the desktop and phone composers. Every prompt lists each attachment by its
  token and path (`- [Image #1] /…/attachments/7/shot.png (image/png, 1234
  bytes)`, plus "also attached above as image n" for images sent as content
  blocks), so "look at [Image #1]" resolves. The transcript renders tokens
  as small accent links: images open a preview (the desktop's
  `chat_attachment_preview` command, which reads only files under the chats'
  `attachments/` folders), other files show in Finder. The phone's main chat
  has a photo button (`expo-image-picker`, JPEG at 0.6 quality, base64) that
  inserts the same tokens; over remote, `chat_send` attachments must carry
  `data`, and a `path` is refused (a phone must not name files on the Mac).
- **Reading attachments back (#199).** Another device reads a stored
  attachment with `chat_attachment {message, index, full?, max?}` (`pons chat
  attachment`, `pons_chat_attachment`): by the message's id (its `user`
  entry's `seq`) and the attachment's 0-based place, never by path. The host
  finds the `user` entry in the current transcript, then in archived
  sessions (attachments stay in `attachments/<id>/` across sessions, and
  after an unsend), and reads only the file with the recorded name directly
  in that folder (no `/`, no symlink out, including symlinks replacing the
  message or attachments directory; the recorded absolute path isn't
  trusted). Without `full`, an image (PNG, JPEG, GIF, WebP) comes back as a
  thumbnail at most `max` px on its long edge (default 320, at most 1600):
  turned upright by its EXIF orientation, re-encoded as JPEG at quality 70
  (PNG if it has transparency; a GIF's first frame), or the stored bytes as
  they are when already that small; other files are refused without
  `full`. With `full`, the stored file of any type (at most 10 MB, base64).
  The reply carries `mime` (of `data`), `stored_mime`, `size` (stored
  bytes), `full` (whether `data` is the stored file) and the image's
  `width`/`height`. It's a `read` request, so a read-only token may see the
  photos it can already see named in the log. Thumbnails use the `image`
  crate (no default features; jpeg, png, gif, webp), which also runs on
  Linux hosts. The MCP tool returns images as an image block (and leaves
  `data` out of its JSON text). The phone's main chat shows image
  attachments as 96 pt thumbnails in the bubble (cached per host, repo,
  message and index for the session, at most 200), with other files by
  name; tapping one shows the thumbnail at once and swaps in the full image
  when it arrives.
- **@ files.** Typing `@` lists the repo's files (the lane's for an agent
  chat, from `files`), filtered as you type; Enter/Tab inserts `@path`.
- **Model and effort.** The button shows the model and effort in effect
  (the chat's own, else the agent settings' default) with the provider's
  mark. Its popover has a rail (favourites, Claude, Codex), a search box, the
  models from agent settings (#90) with ⌘1–⌘4 for the first four, a star per
  model (favourites in localStorage), and a Reasoning column (Default, Low,
  Medium, High, Extra High, and Claude's Max). Repo main chats enable Codex;
  General and lane follow-ups keep it greyed with a reason. Disabled
  subscriptions and missing orchestrator roles cannot be selected. The desktop
  and phone list the first-release limits before choosing Codex. The choice
  goes with the next message as `subscription`/`model`/`effort` and sticks in
  `chat.json` (`effort: ""` goes back to the default). Provider switches settle
  the old session first; Claude model/effort changes restart its live process.

**Remote permissions.** `chat_log`/`chat_status` are `read`. Ordinary
`chat_send`, `chat_stop` and `chat_reset` are `agent-start`; `chat_send` with
subscription/model/effort is `settings` (owner only).

**Sessions (#69).** The chat is a series of numbered sessions so context
doesn't bloat. **End** (`pons chat end`, `pons_chat_end`, `chat_end`) queues a
settle turn after anything already queued (it runs alone, resuming the
session): the chat is told the lanes this session owns and to land what's
ready (`pons_land test=true` or queue it), remove lanes with no changes, leave
a `pons_note` handoff on unfinished ones, withdraw open decisions that no
longer apply (the rest carry over), start nothing new, and answer with a
session summary (Done, Landed, Still open, Decisions, Next action; under 40
lines). When that turn finishes, its answer becomes the summary, the
transcript and raw logs move to `sessions/<n>/` read-only with `session.json`
and `summary.md`, and the next message starts session n+1 with a new Claude
Code session id. If the settle turn is stopped or fails, the session
continues (a notice says so). With nothing to settle (no session started,
nothing queued) `end` archives at once. `reset` stays as the hard version:
same archive, no settle turn, no summary (`ended_by: "reset"`), and it drops a
pending end. **Lanes a session owns** are the lanes its own successful
`pons_lane_new` (`name`) and `pons_agent_start` (`lane`) calls created,
tracked from the stream into `session_lanes` (the chat's thread is the same
for every session, and agent lanes carry the agent's thread, so provenance
alone can't tell). `sessions` lists archived sessions and the current one;
`show <id>` returns one with its transcript; `delete <id>` removes an archived
one (the current one is refused). Finishing and pausing a whole session
when agents are done is a queued exit (#129, below); a repo-wide
`pons handoff` is not built yet.

**Self handoff (L163).** `pons_chat_handoff_end` / `pons chat handoff-end`
schedules the calling main chat's session to end when its current turn
finishes successfully. The chat first leaves its handoff notes and reviews open
decisions, calls the tool, then ends the turn with the summary (the usual
headings) as its last message. Nothing more joins the closing turn: queued
messages and events wait for the next session. There is no second
settle turn: the current turn's final answer becomes the archived summary,
with `ended_by: "handoff"` and `requested_by: {seq, from}` naming the first
qualifying triggering message. Pons checks the running turn's message seqs
against its transcript under the chat lock: a `human:` user message qualifies;
a project's user message from General qualifies because General's sends are
checked before queueing (including relayed sends). An event never qualifies,
even if its sender claims a human or General; neither do lane-agent messages,
old messages or messages still queued for a later turn. General itself needs
a person's message. The tool takes no arguments; the launch environment binds
the target to the chat itself, and Pons derives the requester and summary.
Lane agents are refused, including when they inherit a chat environment;
remote callers send the chat a handoff request instead. Both backends use the
same check and completion path. Failed or stopped turns cancel the scheduled
handoff end and keep the session, as with a failed settle turn. A pending
owner settle is refused rather than replaced. A provider switch requested
while the handoff is pending uses that same completion, without queueing
another settle. Queued messages survive the archive and the next turn receives the fresh-session briefing.

**Briefing.** The first turn of a fresh session (not a settle turn) starts
with a briefing built from Pons state instead of the old transcript: the last
ended session's summary, open lanes (owner actor, files changed, conflict,
behind trunk, issue), the latest handoff notes, running agents, the landing
queue, open issues (first 15), the last 5 landings and the open
[decisions](#decisions-l116), which the new session is told are its own now
(check each, withdraw the stale ones with a reason, don't ask the rest again).
It's prepended to the
first turn's prompt (followed by the person's message) rather than passed with
`--append-system-prompt`, because the system prompt is given again on every
`--resume` and the briefing must stay in the session's history as of its
start, not be refreshed or lost. The runner builds it before taking the chat
lock with a `chat_briefing` request, which unlike other chat requests runs on
the repo's owner thread (through `ponsd` when it's up, else in-process); if it
fails, the turn gets a short note telling the chat to look with `pons_status`
and `pons_lanes`. `pons chat briefing` prints what a fresh session would get
now.

**Context meter.** From the stream, the latest top-level assistant message's
`input_tokens + cache_read_input_tokens + cache_creation_input_tokens` is the
session's context size (`context_tokens`); the window (`context_limit`) is
the `result` event's `modelUsage[*].contextWindow`, else 1M for `[1m]` models,
else 200k. After a turn that leaves the context at 70% or more, a `notice`
(once per session) offers to end the session and hand off. Claude Code's own
auto-compaction stays the safety net.

**Remote permissions.** `chat_log`/`chat_open`/`chat_status`/`chat_sessions`/`chat_show`/
`chat_briefing`/`chat_attachment` (#199) are `read`. `chat_task_stop` is
`shell` (the owner's, like `!` commands). `chat_send`, `chat_stop`, `chat_unsend`, `chat_reset` and
`chat_end` are `agent-start`, and `chat_send`/`chat_reset`/`chat_end`
additionally need what an unscoped agent needs (maintainer), since the chat
starts any agent and lands. `chat_delete` is `land` (maintainer). The chat
itself can't call `pons_chat_end` or `pons_chat_delete` (denied in its
settings and refused by `pons mcp` under `$PONS_CHAT`): ending is the
person's call. The self-only `pons_chat_handoff_end` exception above executes
a handoff already requested in a qualifying turn. A remote sender is recorded as `human:<principal>`
whatever `from` claims, unless it claims an `agent:`.
`chat_events` is `read` with no fields; changing it is `agent-start` plus the
same maintainer check (events start turns).

### Queued exit (#129)

While agents run, the person can **queue an exit** for a repo (`pons exit
queue`, `pons_exit_queue`, the desktop's project row and menu, the phone's
project and chat screens). When the running work settles, the repo wraps up
on its own, modeled on the owner's finish and pause routines. `ponsd` drives
it (an exit watcher looks at every registered repo with an active exit every
3 s, `PONS_EXIT_INTERVAL_MS`); without the daemon an exit stays queued.

- **Waiting.** The exit waits while any lane agent runs, a lane's agent
  queue has agents waiting, follow-up messages wait for a lane agent, the
  main chat runs a turn or has queued messages, or an approval waits for a
  person (agents never answer approvals; they still go to the person, and
  the exit shows "1 approval waiting for you"). Then everything must stay
  settled for 20 s (`PONS_EXIT_SETTLE_MS`) so an agent's `agent_finished`
  event can still wake the chat (#65) and its follow-up start.
- **Deciding.** Pons decides from facts, not the chat. Each open lane is
  *ready* (an agent made it, it has changes, nothing is wrong), *blocked*
  (its latest agent run failed, its agent queue is paused, or it conflicts
  with trunk) or *kept* (no changes, or a person's lane with no agent run:
  never touched). No blocked lane → **finish**; any → **pause**.
- **Finish.** Pons tests and lands each ready lane, oldest first
  (`land_tested`: sync, checks, land; landing closes its issue) and removes
  it. A lane that fails its checks, conflicts, or needs an approval
  (protected paths, secrets) turns the finish into a pause. Then the main
  chat gets one wrap-up message (`[Pons exit] Queued exit: finish …`, from
  `crates/pons-api/src/exit_prompt.md`): update the docs the landed work
  affects in a lane of its own and land it, remove stray temp files and
  empty lanes, close or comment on the issues the work addressed, and a
  short report. After its turn Pons pushes trunk (skipped with a reason
  when there's no remote, under local authority, or in PR mode, where
  landings go out as pull requests) and runs the repo's **deploy command**
  if one is set (else "skipped: no deploy command is set").
- **Pause.** The main chat's wrap-up message (`… Queued exit: pause …`)
  lists the reasons and the unfinished lanes: write the handoff first (a
  `pons_note` per lane: done, next, gotchas, the checks' real status, never
  calling a failing or unrun check passing), comment on the lanes' issues,
  report. Then Pons saves each unfinished lane with changes to
  `pons/wip/<lane>` on the remote (`pons push --lane`, `Request::PushLane`):
  never trunk and never a force push. When that branch already exists and
  the lane's commit doesn't descend from it (a lane's change is rewritten on
  every snapshot), Pons pushes a checkpoint commit with the lane's files on
  top of the branch's tip, so the branch only moves forward. Nothing lands
  and nothing deploys.
- **Mechanical steps run in Pons** (testing, landing, removing landed
  lanes, pushing, saving lanes, deploying); the chat does what needs
  judgment (docs, issues, handoff notes, the report). Git account tokens
  stay with Pons's own git processes. The deploy command runs as `sh -c` in
  the main checkout, in its own process group, output in
  `exit-deploy.log` next to `exit.json`, killed after 30 min
  (`PONS_EXIT_DEPLOY_TIMEOUT_SECS`); a failing deploy fails the exit.
  While an exit is finishing or pausing, the notifications it causes
  (landings, checks) don't wake the chat as events, and during the wrap-up
  turn the chat may use `pons_issue_comment`, `pons_issue_close` and
  `pons_lane_rm` without asking (`EXIT_WRAP_UP_TOOLS`); everything else asks
  as usual.
- **States** (`ExitState`, `exit.json` in the chat's directory, under
  `exit.lock`): `queued` → `waiting` (`waiting_for` says what) →
  `finishing` | `pausing` (`stage`: `land` → `wrap_up` → `publish`) →
  `done` (`outcome`: `finish` or `pause`) | `failed` (`error`; what was done
  stays done). `cancel` turns a queued or waiting exit into `cancelled`;
  once it's finishing or pausing it can't be cancelled (stopping the chat's
  turn cuts the wrap-up short: Pons still pushes or saves, skips the deploy
  and records the exit as failed). `cancel` on an ended exit dismisses it.
  Each lane's fate (`ready`, `blocked`, `landed`, `saved`, `kept`, with a
  detail), the chat's report, the push and deploy results and a one-line
  summary are kept; the summary is also a notice in the chat.
- **Who.** Only a person queues or cancels an exit and sets the deploy
  command: `pons_exit_queue`, `pons_exit_cancel` and `pons_deploy` are in
  `OWNER_ONLY` (denied in chats' and agents' settings, refused by `pons mcp`
  inside runs), and `exit_queue` refuses an `agent:` sender.
  Remotely `exit_queue` and `exit_cancel` are `land` (maintainer) and
  `exit_queue` also needs what talking to the chat needs (it starts a
  turn); the sender is recorded as `human:<principal>`. `exit_status` is
  `read`. The deploy command (`Request::Deploy`, `deploy` in
  `.pons/config.toml`, never committed) is a setting (owner); `push_lane` is
  `publish` (maintainer).
- **API.** Requests (handled with the chat requests, outside the repo's
  owner thread): `exit_queue {from?}` → `ExitState`, `exit_cancel` →
  `ExitState | null`, `exit_status` → `ExitState | null`; `ChatStatus.exit`
  carries it too, so the desktop sidebar and the phone get it from the
  status they already poll. `ponsd` emits `{"type": "exit", repo, exit}` on
  `/v1/events` whenever it changes. `deploy {set?, clear?}` →
  `{command}`; `push_lane {lane}` → `{lane, remote, branch, commit_id,
  pushed, checkpoint}`. CLI: `pons exit queue|cancel|status`, `pons deploy
  [--set CMD | --clear]`, `pons push --lane <lane>`. MCP: the same as
  `pons_exit_queue`, `pons_exit_cancel`, `pons_exit_status`, `pons_deploy`,
  `pons_push lane=`.
- **App.** The project view shows a row under the top bar: "N agents
  running · Queue exit" (filled), then the exit's state with Cancel exit
  (text) while it waits, then Finished / Paused / Exit failed with Details
  and Dismiss. The sidebar's project row says "exit queued", "finishing",
  "pausing", "finished", "paused" or "exit failed". The project menu has
  Queue exit… (after a confirmDialog) and Deploy command… (an inline editor
  under the top bar; there's no per-repo settings page). The wrap-up
  message shows in the chat as a "Queued exit" card with the instructions
  folded. Phone: the same row as a card on the project screen and a strip
  at the top of the main chat (Queue exit after a confirmation, Cancel
  exit, Dismiss), from `chatStatus().exit` and the `exit_*` requests over
  `/v1/rpc`.

### General chat (L112)

One more main chat that isn't tied to a repo: the person's **top-level
orchestrator** over the repos' main chats (each still its repo's
orchestrator), and the place for general questions. It is the same chat
(`pons_api::chat`, the same runner, sessions, live turns, approval modes,
`!` commands, attachments, Edit/Unsend, phone pushes), keyed to its own
workspace, `~/.pons/general` (`$PONS_HOME/general`), outside every repo and
outside `~/Documents`, created on first use. Its storage is under
`~/.pons/chat/` like every chat's. On daemon startup its queued or interrupted
turns resume alongside registered repo chats, even though it isn't in the registry.

- **Addressing.** Clients name it with the reserved id `@general` wherever a
  repo path goes: the request envelope's `repo` (CLI, desktop, `/v1/rpc`
  from the phone), `pons chat --general <subcommand>` (a global flag on every
  `pons chat` subcommand), and `repo: "@general"` on the `pons_chat_*` MCP
  tools. A path inside the workspace that isn't in a Pons repo means it too
  (the chat's own `pons mcp` has `PONS_CHAT=<workspace>`).
  `pons_api::general_chat_root` resolves it before `find_root`, in
  `run_local`, `ponsd`'s handler and the remote `/v1/rpc` handler; anything
  but a chat request (or `chat_briefing`) sent to it is refused ("the
  general chat isn't a repo"). `ChatStatus` gains `general: true` (`repo` is
  the workspace path).
- **Prompt.** `crates/pons-api/src/chat_general_prompt.md`: it's the general
  chat, the top-level orchestrator; it answers general questions (web
  allowed by the approval mode), looks across projects
  (`pons_general_status`, then `pons_status`, `pons_lanes`, `pons_agents`,
  `pons_chat_log`, ... with `repo`), directs a project through its main chat
  (`pons_general_send`) rather than doing the work itself, watches projects
  only when the person asks, always passes `repo` (its default repo is the
  workspace, which fails), changes a repo only in a lane, and leaves
  approvals, questions, protected paths and secrets to the person. It runs
  as `agent:general-chat[@model]`. A fresh session's briefing is built locally: the last
  session's summary, the registered repos with their paths, and running
  agents.
- **Permissions.** It may edit inside its workspace and every registered
  repo's lanes directory (allow rules and `additionalDirectories`); edits to
  a registered repo's main checkout are denied (the deny rules and
  `approvals::decide`), as for a repo's chat. Shell and web follow its
  approval mode. The self-tool denies are the same. Remote callers are
  authorized with their host-wide role (no repo), and sending still needs
  what starting an unscoped agent needs.
- **Not a repo.** No lanes, landing or issues tabs of its own; `exit_queue` /
  `exit_cancel` are refused (no queued exit), `!` commands run in the
  workspace and refuse `lane`. Repo events reach it only through watches. Its turns' cost isn't recorded in any repo's metadata (it
  shows in the chat's own status and sessions).
- **Directing repo chats.** `general_send {repo, text, from?}` (MCP
  `pons_general_send`, CLI `pons general send <repo> <message>`) queues the
  text in that repo's main chat exactly like a person's message (prefixed
  `[From the general chat]`, `from` `agent:general-chat[@model]` by default;
  only that agent or a person may send it). The repo chat runs it as
  always. The general chat records the message as awaited, and when a turn
  ends with it answered, the answer (the turn's result, cut at 1500 chars)
  comes back to the general chat as an event (watched or not). It's not an
  agent layer: repo chats stay layer 1 of their repo's ≤ 3-layer depth, and
  the general chat steers them only by messages, never as their agents'
  parent. `general_status` (MCP `pons_general_status`, CLI `pons general
  status`) lists every registered repo: its main chat's `ChatStatus`
  (running, queue, pending approvals and questions, queued exit, session
  lanes) if used, its running agents, whether it's watched and any
  unanswered message; plus the watches. Tasks, the landing queue and lanes
  ready to land come from the usual tools with `repo`.
- **Watches.** The general chat gets **nothing** from projects by default;
  running repo orchestrators sends it nothing. On the person's request it
  creates a watch: `general_watch {repos, instructions, by?}` (MCP
  `pons_general_watch`, CLI `pons general watch <repo>… -m <instructions>`)
  stores `{id, repos [{name, path}], instructions, by, created_at}` in the
  general chat's `chat.json` (`watches`, shown in `ChatStatus.watches`, with
  a transcript notice). `general_watches` lists them; `general_unwatch {id?,
  repos?, all?}` stops one, some repos, or all. **A watch ends when the
  owner stops it or when the general chat's session ends** (`end` or
  `reset` clears them with a notice; a fresh session starts unwatched).
  Pending replies also end with the session, including sends to unwatched
  repos, so they cannot wake a new session. A send notes which session it
  came from before it goes (a message to another machine waits on the
  network outside the general chat's turn): if the session was reset or
  ended meanwhile, the message still went but nothing waits for its answer. Buffered events are tied to the
  session that requested them. Replies follow the original message's turn;
  dropping a message cannot attribute an unrelated turn's answer to it.
  Reset discards queued general-chat events while preserving queued human
  messages, so old watch instructions do not run in the next session.
  The general chat's end-session prompt summarizes workspace and cross-project
  work with explicit repo names, rather than settling one repo's lane list.
  While a repo is watched, ponsd delivers to the general chat, batched like
  a repo chat's events (5 s) and capped by the same event-chain backstop:
  its notifications `agent_finished`, `checks_failed`, `approval_needed`
  (protected paths), `landed`, `queue_failed` (not `lane_ready` or
  `task_status`, which the repo chat handles); its chat's and agents'
  approval and question requests (`/v1/events` `approval_request`, named as
  the owner's to answer); its queued exit reaching `done` or `failed`; and
  commands failing inside its main chat's running turn (`command_failed`,
  see [Failure alerts](#pons-events-wake-the-chat-65)).
  The `event` message lists them per repo and repeats the involved watches'
  instructions. Events aren't attributed (the general chat acting in a repo
  can hear the result), unlike a repo chat's own.
- **What a watch allows.** Messaging a watched repo's chat runs without
  asking. `pons_general_send` is in the general chat's `ask` rules, so in
  every approval mode it reaches the permission prompt tool, where the
  policy allows it for a watched repo and otherwise asks the owner (an
  approval card: the owner's yes is "the owner asked in this
  conversation"). **Pons checks this again where every message is
  queued, so no path skips it**: `chat::send`, which every message to a
  chat goes through (`general_send` and an ordinary `chat_send`, from the
  CLI, MCP, ponsd's socket, `/v1/rpc`, in-process), refuses a message from
  the general chat's agent (`from` is `agent:general-chat[@model]`) to a
  project no watch includes before anything is queued, unless the owner
  allowed that message this session (an allowed
  `mcp__pons__pons_general_send` approval in the general chat for the same
  project and text, without the `[From the general chat]` prefix, answered
  within 10 minutes and not used yet; it's marked `used_at`, so one yes
  sends one message; given back if it isn't queued after all) or chose
  "always allow" for the tool this session. With no general chat on the
  machine there's no watch or yes, so it's refused. ponsd makes the same
  check before it relays a message to another machine's project. The error
  tells the general chat to use `pons_general_send`, which asks, or to ask
  the owner to watch the project. Not checked: a person's message (the
  owner's own, `general_send` or `chat_send`), another agent's, a Pons
  event, the general chat's own chat, and General's message relayed by the
  machine it lives on (below). The general chat's run is the general chat
  to the CLI whatever else `$PONS_ACTOR` calls it (`pons chat send` there
  sends as `agent:general-chat`); its own `pons mcp` has no
  `pons_chat_send`. `pons_general_watch` / `unwatch` are allowed for the
  general chat (the owner asked; the app shows each watch with Stop). The
  `pons_general_*` writes are denied to repo chats (deny rules and
  `decide`) and refused by `pons mcp` inside repo chats and lane agents;
  `general_status` / `general_watches` are read tools. Approvals, questions,
  protected paths and secrets stay with the owner: the general chat can't
  call `pons_chat_answer` / `pons_approve` (self-tool denies) and the
  prompt says so. Over `/v1/rpc`, `general_send` and `general_watch` need
  what `chat_send` needs both host-wide and on each target repo (including
  the unscoped-agent maintainer check), respecting per-repo role overrides.
- **Projects on the owner's other computers** (L117, release B part 2).
  On the machine General lives on ([One General](#one-general)) its tools
  work for the owner's other connected machines' projects too
  (`pons_api::machines::elsewhere`, ponsd's `elsewhere.rs`).
  - *Naming one.* A reference, `@machine:<id>:<path there>` (the machine as
    a URI component, as the app writes it), passed as `repo`. The machine
    may also be given by name and the project by its name there; it's
    looked up in what ponsd last found (`machines.json`), asking no machine.
    `pons_general_status` lists them: for General's own server it adds
    `machines` (`[{id, name, state, error?, repos}]`), each project in the
    same shape as this machine's, with `path` the reference, `path_there`
    and `machine`. Connected machines are asked at once for their
    `general_status` (15 s at most); for one that isn't, `error` says why
    (offline, an older Pons, not answering) and its projects are the last
    known ones without their chats. A machine Pons keeps away from (shared,
    removed) is listed with why and none of its projects. With no other
    machine found there's no `machines` and nothing is asked; otherwise
    `machines_error` says why there isn't (not General's home, no ponsd).
  - *What it may do there* is fixed and small: message a project's main chat
    (`pons_general_send`), read that chat's log and status (`pons_chat_log`,
    `pons_chat_status`: ponsd's `general_remote`, which takes `chat_log` and
    `chat_status` and refuses anything else), watch it and stop
    (`pons_general_watch` / `unwatch`). No lanes, agents, issues, files,
    settings or answers there: it asks the project's chat, which follows its
    own rules on its own machine, so General can't touch another machine's
    main checkout. Its prompt says so.
  - *The same rules.* Watches and sent messages store the reference as the
    repo's `path` (and `machine`, its name), so the policy is the one above:
    a watched project's chat is messaged without asking, any other only with
    the owner's yes, whichever machine it's on. Approvals are never sent:
    General can't ask for `chat_answer` anywhere, and a card is still the
    owner's click on the machine that asked.
  - *A message there* is that machine's ordinary `chat_send`, prefixed
    `[From the general chat]`, recorded there as from
    `agent:general-chat[@model]`: a peer token keeps that one claim instead of
    the machine's owner, as it's less than the owner's word (a decision can't
    be marked answered by it, for one). Over `/v1/rpc` and `/v1/op`
    General's identity is kept on every request that records who acts (see
    "Remote access", Actors), so the receiving machine's own check applies
    and a machine's token is never the owner's yes: what only a person does
    (approve, answer an approval or a decision, run a `!` command, change the
    approval mode, queue an exit, unsend another's message) refuses General
    with nothing changed, and what General may do (lanes, notes, issues,
    decisions it asks or withdraws, watches, messages, tasks, `agent_send`)
    is recorded as General's. The receiving machine
    doesn't check a `chat_send` from General again only when the peer that
    sends it is the machine General lives on (its node is the stored home),
    whose ponsd checked it before relaying (`general_relay`, set only there,
    never read from a request); from any other machine or token it's checked
    like one sent there. A program on the home running as the owner could
    reach that machine as the home, which is the trust limit below: it could
    as well send as the owner. A Pons from before this records
    whatever a machine sends as the owner's, so it says `directed: true` with
    General's facts in `/v1/peers/exclusions`, and one that doesn't is
    refused: "has an older Pons".
  - *Hearing from there.* While General watches a project elsewhere or awaits
    an answer from one, ponsd follows that machine's `/v1/events` (looked at
    every 2 s, `$PONS_GENERAL_FOLLOW_MS`; reconnecting with backoff up to
    30 s). Its watched projects' notifications (those that machine's
    notification settings let through), approval requests and exits become
    the same events as this machine's, named by reference ("api on mini"). An answer is read from the project's log (`chat_log` since the
    message) when a turn ends there, on reconnecting, and every 15 s anyway,
    and delivered once.
  - *Offline, kept out, older*: a clear error (`mini is offline`, `... is
    marked as shared ...`, `... has an older Pons ...`), nothing kept to send
    later and nothing done here instead. Watching such a project is refused
    too; stopping a watch needs no machine.
  - *Who sends.* Only ponsd on General's home, for requests on its own socket
    (`general_machines`, `general_remote`, `general_send` with a reference),
    through `machines::rpc` and its checks (Tailscale's word that it's the
    machine meant, and not kept out). Not the home, or not settled: refused
    ("General lives on mini"). `/v1/rpc` refuses them all, and a watch of a
    reference, so nothing on another machine can reach a third through this
    one. Without ponsd (in-process) they fail. `pons mcp` passes a reference
    on only for the general chat's own run (`PONS_CHAT` its workspace, no
    `PONS_LANE`): lane agents, repo chats and agents outside Pons get "only by
    the General chat"; the CLI also lets a person (no run) do it. *Limit:* as
    elsewhere, ponsd trusts the local OS user, so a program running as the
    owner could ask its socket directly; with the sandbox on, runs can't reach
    ponsd and their tools say who they are through the wrapper.
- **Desktop.** A "General" row pinned above the projects in the sidebar
  (chat icon, running dot, queued count; not draggable, no `+ New lane`,
  hidden while searching) opens it: a top bar and the shared chat panel
  (route `{kind: "general"}`). Tool-call links go to the repo the call
  named: on General's computer, or the one a reference names, which may be
  this one (`generalProject` in `machineRoute.ts`). A watched project
  elsewhere shows as "api on mini". With several computers it may be the chat on another one
  ([One General](#one-general)); the row then says which. The row shows "Watching A, B" on a second
  line under its name (cut with an ellipsis); the page's top bar has a "Watching:
  A, B" chip per watch (instructions on hover) with Stop. In its event cards
  the watches' instructions fold under "Your instructions", and one it hasn't
  read yet says "Waiting for General" (in other chats, "Waiting for this chat").
- **Every project's approvals (L119).** By the composer, so they can't scroll
  away, and only when there are some: the pending approvals and questions of
  every registered project's main chat and lane agents, and the general
  chat's own, as the same cards as in the project, each with its project, its
  lane, when it expires and a link to its chat or lane; soonest to expire
  first. With several, each is a line and one is unfolded. The General row
  says "N waiting". The same list (`WaitingList`) heads the
  [Decisions](#decisions-l116) page; by the composer, General's own open
  decisions stay under its "Decisions · N".
  - *Secret requests too.* Open [secret requests](#secret-requests-l120) from
    any project's main chat or lane agents, and General's own, wait in the same
    list after the approvals, oldest first: the asking chat's own card (masked
    field, scope, how long it lasts, Save securely, Decline), filled in or
    declined with the ordinary `chat_secret_fill`/`chat_secret_decline` to the
    project in `repo`, so the card clears in both places. They count in "N
    waiting". General's own open cards are by its composer while they wait and
    back in its transcript once answered, like its approvals.
  - *One source.* `general_waiting` (repo `@general`, `chat/waiting.rs`) →
    `[{repo, name, approvals: [Approval], secret_requests?: [SecretRequest], host_now?, error?}]`, every registered project
    from its `chat.json`, then General as `@general`; the app asks every 2 s for all of them. A project
    that can't be read has an `error` and the others still show. `repo` is
    an opaque reference. For the owner's app: on this machine, or on another
    of their machines (a `peer` token, L117), which gets the projects it may
    read. Other remote callers ask each repo, with their role there. Each project is read and parsed once, without taking
    its write lock; expired requests are filtered from that snapshot. The
    project's own expiry path records their transcript outcomes. Slow polls
    don't accumulate, and the app removes expired cards even while offline.
    `host_now` is that machine's time, with any approvals, here and in a
    chat's status: they expire by it ([One General](#one-general)).
  - *One way to answer.* A click sends the ordinary `chat_answer` to the
    project in `repo`: no second approval path and no copied state, so
    whichever place answers first settles both. Allow once saves no rule;
    Always allow saves the same tool rule as the project's own card, in
    that project's chat session or agent lane: never in General (unless
    General's own chat asked) and never globally.
    On the phone, a transcript answer takes precedence over a pending status
    snapshot, clearing the card's actions even before status refreshes.
    Cards are told apart by
    project, requester, lane, id and `created_at` (ids repeat between
    projects), and the answer carries `asked_at`, so a late or second click
    gets "already answered" or "expired" and never reaches another approval.
    Transcript cards require a matching pending request (including its
    contents and creation time); they never borrow a reused id's timestamp.
    For 0.6 s after the list changes its buttons don't work, because the
    next card may have moved under the pointer. The guard also covers
    keyboard submission and settled cards in project transcripts.
  - *Only the owner's click.* It's no MCP tool or CLI command, and nothing is
    put in the general chat's conversation, queue or briefing.
    Asking another machine is the app's alone, like everything sent to one. The general
    agent stays refused everywhere: `pons_chat_answer` and `pons_chat_reply`
    by its deny rules, the policy and `pons mcp`; `pons chat answer` and
    `reply` in any run's environment, whatever actor it claims; its actor by
    `chat_answer`. A message is never an approval.
  - *Limits.* These checks cover Pons's own tools. As elsewhere, ponsd trusts
    the local OS user, so they don't authenticate a program running as the
    owner. The general agent's read tools (`pons_general_status`,
    `pons_chat_approvals`) can show it what an approval is for.
- **Setup page (L118).** Only for a General that runs on this computer: one
  that lives on another needs nothing here. On a computer that can't run the chat yet, the
  desktop's General page is a setup page instead (no composer), and the row's
  second line says "Set up". Choose either Claude Code or Codex and sign in.
  Tailscale setup can be skipped on this computer.
  Each unfinished step has one thing to do: the vendor's install
  command or the sign-in command, shown exactly, with Copy and a button that
  runs it in the person's terminal app, or Tailscale's download page or app.
  Nothing runs without a click. Steps tick themselves off (checked every 4 s
  while the page is visible, plus Check again) and the page becomes the chat.
  - *When it shows* (`apps/desktop/src/generalSetupRules.ts`): only on a
    definite answer. A check that's pending, fails or can't tell leaves the
    chat; the first check ever may hold the page blank for up to 0.8 s so
    neither flashes. Once a chat has been answered on this computer (any
    repo's; `total_tokens` in its `chat.json`) or General has had a turn or
    a queued message, the page never shows: if neither provider is ready, a notice above the chat offers both. Tailscale is only asked
    for before that, and
    not again once General has been ready; readiness and observed history
    are remembered, so a late or stale check cannot replace the chat with
    setup. Tailscale being merely stopped doesn't bring the page up, though
    a page already up waits for it.
  - *Detection* is `pons_api::agent_setup` (app command `agent_setup`, an
    app-only helper like `tailscale_state`; the same facts are in `pons
    agent config show` and `pons_agent_options`). It looks for the files each
    time, and runs `claude auth status` / `codex login status` again only when
    the CLI or its sign-in files changed, the last answer is old (60 s signed
    in, 20 s otherwise), or on Check again.
    With nothing left to set up (including on Windows), checks slow to once
    a minute while General is open and stop otherwise; hidden apps don't poll.
  - *Finding CLIs.* `ponsd` and the app add agents' usual install folders
    (`~/.local/bin`, Homebrew's, npm's, ...) to the end of their own PATH at
    startup (`extend_process_path`), since launchd's has no `~/.local/bin`,
    where both official installers put theirs. So one installed while they
    run is found, and the chat can start it.
  - *Windows:* agents don't run there, so the page says so and keeps only the
    Tailscale step. *Linux:* commands are copied, not run.
  - It never opens itself and takes no focus or keys. The chat composer
    doesn't take focus when it mounts behind a modal, so finishing setup
    leaves the first-run tour undisturbed. Browser preview:
    `?agents=none|signedout|codex|ready` (a new computer) with
    `&tailscale=missing|…`, `&used`, `&os=windows|linux`, `&slow`, `&fail`.
- **Phone.** A "General" card above the project list (when the host answers
  `chat_status` for `@general`) opens the main chat screen with
  `repo=@general`, without the queued-exit controls, with a "Watching: A, B
  · instructions" line per watch and Stop (`generalUnwatch` in
  `@pons/client`). Its pushes carry
  `repo: "@general"` and the name "General", so tapping one opens it.
  Live chat events still carry the workspace path; the phone matches them
  using `ChatStatus.repo` after opening General.

### Lane agent chats (#67)

Every lane agent Pons starts is also a chat: it has a transcript like the
main chat's, and people (or the main chat) can send it follow-up messages that
resume its Claude Code session in the same lane, to steer it or answer its
questions.

- **Session ids.** New Claude Code runs get `--session-id <uuid>` (so the
  session is known at once and recorded as the run's `session_id`); the
  `system`/`init` event confirms it.
- **A follow-up is an agent run.** It goes through the same spawn path as
  `pons agent start` (same cwd, permission mode, scope `--settings`, model,
  secrets injection and `ANTHROPIC_API_KEY` stripping) plus `--resume
  <session>`, with only the message as the prompt (the lane instructions are
  already in the session); kind `followup`. So `pons agent list|log|stop`,
  cost records against the lane's change (`pons cost`, estimated) and the
  `agent_finished` notification (which wakes the main chat, #65) all work for
  follow-ups unchanged. `pons agent log` shows the latest run.
- **Queue.** One turn at a time. Messages sent while a turn runs are queued;
  when it ends, everything queued runs as one follow-up turn (merged like the
  main chat's: "N messages arrived while you were busy; …"). Stopping the
  agent (`pons agent stop`) ends the turn as `stopped`; queued messages then
  run.
- **Transcript.** `~/.pons/agents/chats/<lane key>/`: `chat.json`
  (`AgentChatState`: repo, lane, agent, model, `session_id`, `last_seq`,
  `turns` (run id, kind, messages, session, lines read, ended), `queue`,
  `cost_usd`, `total_tokens`, `archived {at, reason}`), `transcript.jsonl`
  (the main chat's `ChatEntry` kinds: `user`, `turn_start`, `assistant`,
  `tool_call`, `tool_result`, `stderr`, `turn_end`, `notice`), `lock`,
  `runner.lock`, `worker.log`. Entries are parsed from the runs' raw logs
  with the main chat's stream parser, with injected secret values redacted.
  There's no daemon-side runner: whoever looks (`send`, `chat-log`, status)
  brings the transcript up to date and starts a queued follow-up when the
  agent is idle; `send` that queues also starts a detached
  `pons agent worker <lane>` (hidden) that does so until nothing is queued
  or running. `pons agent start` starts a new chat for the lane (an older
  one, from a lane of the same name, moves to `chats/history/`); a fixer
  started in the lane joins its chat as a new session. Runs from before
  agent chats get a chat on first use. Codex runs get a transcript of
  user/turn entries but can't take follow-ups.
- **Lifetime follows the lane** (with #69's sessions in mind: an agent chat
  belongs to its lane). Landing (`land`) or removing (`lane rm`) the lane
  archives the chat: read-only, queued messages dropped (a notice says so),
  further messages refused; a running turn still finishes into the
  transcript. `send` also archives it if it finds the lane gone or no longer
  open. Archiving is final: unlanding the lane doesn't reopen it; a new
  `pons agent start` in a lane of that name starts a new chat.
- **Who may send.** People and the main chat (`pons_agent_send` isn't one of
  its self-tools). A lane agent may not message agents at all (its tools run
  with `$PONS_LANE`, and `send` refuses a sender with a lane), so agents
  can't loop by messaging themselves or each other.
- **API** (library calls like `agent_start`, not socket requests):
  `agent_send(repo, lane|run id, {text, from?, from_lane?})` → `{id, queued,
  run?, status}`; `agent_chat_log(repo, lane, since?, limit?, wait?)` →
  `{entries, status}` (`wait` ≤ 30 s long-polls); `agent_chat_status`.
  `AgentChatStatus` overlaps `ChatStatus` (`running`, `turn`,
  `turn_started_at`, `queued`, `queue`, `session_id`, `model`, `turns`,
  `cost_usd`, `total_tokens`, `last_seq`) plus `lane`, `agent`, `run_id`,
  `archived`, `archived_reason`, `archived_at`, `can_send`. CLI: `pons agent
  send <lane> <message> [--wait]`, `pons agent chat-log <lane> [--since]
  [--limit] [-f]`. MCP: `pons_agent_send`, `pons_agent_chat_log` (with
  `since`/`wait_ms`). Remote: `/v1/op/agent_send` needs `agent-start` and,
  like `agent_start`, what starting that agent needs (its kind and the lane's
  scope: an unscoped agent needs maintainer); the sender is recorded as the
  authenticated caller unless it claims an `agent:`. `/v1/op/agent_chat_log`
  is a read. Tauri: `agent_send`, `agent_chat_log`.
- **App.** The lane page shows the agent's chat under its run card, with the
  same panel as the Chat tab (the shared `ChatPanel` component): transcript,
  queued messages, Stop (stops the run), "est." costs. An archived chat, or
  one that can't take follow-ups, shows a note instead of the composer.

### Progress heartbeats (L159, #272)

A long turn or a delegation is visible while it is pending. Pons computes
`Progress` from its own persisted state, never by asking a model: the running
chat turn, each lane's current agent and queued steps, and each project reply
General awaits. A watch alone is a subscription, not pending work. An unrelated
turn in that project does not count as activity on General's request.

- **Record.** `id`, `kind` (`chat_turn`, `lane_agent`, `agent_queue`,
  `project_reply`), `what` (lane/agent/task or project/message), `started_at`,
  `elapsed` (seconds), `last_activity_at`, `last_activity`, and `state`.
  Timestamps are Unix milliseconds. `observed_at`, `show_after_secs` and
  `stalled_after_secs` let clients display elapsed time using the host's clock.
  `lane` and `step` identify queue steps. Activity descriptions contain tool
  names or fixed words, never tool arguments, output or raw log contents.
- **Cheap facts.** Bounded transcript tails, raw agent-log modification times
  (also for Codex), run start/end records and queue pause/enqueue times. The
  queue's pending steps share the current step's activity while waiting.
  Reading progress never advances queues, snapshots a repo or starts a run.
  A late transcript ingest cannot make an old agent log look newly active.
  Notices and incoming messages don't refresh the work's activity clock.
- **States.** Idle for less than `refresh_secs` is `active`; from that boundary
  until `stalled_after_secs` it is `quiet`; at that boundary it is `stalled`.
  Elapsed and inactivity clamp at zero across a clock rollback. “Looks stalled”
  describes observed silence, not proof the process has hung.
- **Settings.** Global `~/.pons/agents.toml` only, owner-only (repo overrides
  ignored; `set --here` refused), using the existing CLI/MCP config tools:
  `[progress] show_after_secs = 120`, `refresh_secs = 30`,
  `stalled_after_secs = 600`, `notify = "stalled"`. Refresh is 1–3600 seconds;
  stall is at least refresh; show-after is 0–stall. Notify accepts `stalled`,
  `changes`, `off`. Bad values are refused before writing; settings files are
  written through `pons-platform`'s owner-only file path.
- **Surfaces.** `ChatStatus.progress` (including `chat_log` waits),
  `AgentChatStatus.progress`, each `pons_agents` run's `progress` (also queued
  steps), and `pons_general_status.progress`. `ponsd` emits chat status events
  every refresh interval, even when no client is listening. Chat-log waits
  return at least once per refresh interval. Desktop and phone show one line
  per pending item past show-after, with elapsed time and last activity, or
  “looks stalled: no activity for …”. Completed items disappear. General's
  replies on other machines reuse the existing reply watcher's reads, with
  remote timestamps translated by `host_now`; replaying a read is not activity.
- **Notices.** Each waiting main chat follows its lane agents and queues;
  General follows the messages it sent, whether or not the project is watched.
  Silence becoming stalled queues a `progress_stalled` Pons event by default,
  under the existing event master switch, event-chain backstop and queued-exit
  suppression. Its own running turn never wakes itself. With `notify =
  "changes"`, recovery to active and a queue step finishing/next step starting
  also append transcript notices for the UI only; they never start turns.
  With `off`, only the live status lines remain. There are no periodic chat
  messages. Quiet after a stall is not recovery: actual recent activity is.
- **Restart safety.** Per-item transition markers and queue-step identities
  live in the waiting chat's `chat.json`, saved in the same atomic update as
  the event queue and recoverable transcript entries. A crash before transcript
  append replays only missing entries; a restart cannot repeat the transition.
  End/reset clears General's pending replies and their progress; a session
  change while a poll is in flight invalidates its old work.

### Per-lane agent queue (#80)

A lane is one folder, so it still has one agent at a time, but more can
wait: `pons agent start <lane> -t <task> --queue` queues an agent that starts
when the lane is idle. That makes pipelines like coder → tester → reviewer
in one lane.

- **Starting vs queueing.** With `--queue`: a lane that doesn't exist is
  created and the agent starts (as without `--queue`); an existing open lane
  that's idle with nothing queued starts it at once (whatever its last run
  did); otherwise it's appended to the lane's queue as `q<n>`. Without
  `--queue`, an existing lane is refused as before.
- **Idle** means the lane's latest run has finished and no follow-up
  messages (#67) wait in its agent chat. So **follow-ups for the running
  step finish before the next queued agent starts**; they're part of that
  step (they keep its role and tier) and their result is the step's result.
- **Steps.** Each run records `role` (`coder`, `tester`, `reviewer` or any
  word; the same field as the agent settings role, see
  [Agent settings](#agent-settings-90): a word that isn't orchestrator,
  coordinator or worker runs as a worker), `tier` (a name, just recorded
  here; agent settings presets pick subscriptions, models and effort),
  `continue_on_failure` and the `queue_id` it came from. A queued step's prompt starts with "You are the
  <role> step in this lane's agent queue" and points it at the handoff note;
  it's a new Claude Code session that joins the lane's agent chat (sent by
  whoever queued it), with the queued subscription, `model` and `effort`.
- **Agent settings.** A queued agent is resolved by `resolve_agent` (#90)
  when it's queued: subscription (balanced when none is named), model and
  effort are filled in and kept on the queue item (with `picked`), so the
  agent that will run is known while it waits, e.g. by remote permission
  checks on unqueue and resume. It starts with exactly those.
- **Failure pauses.** When the step that just finished failed (non-zero
  exit, including `pons agent stop`'s 143; no exit code; or Claude's result
  `is_error`) the queue pauses instead of starting the next agent, unless
  that step had `--continue-on-failure`. A notice goes in the lane's agent
  chat, and the usual `agent_finished` notification ("Agent failed in
  <lane>", body e.g. `tester: claude exited with 1 · … · queue paused, 2
  agents waiting`) wakes the main chat so it can decide: fix it with a
  follow-up, `pons agent queue <lane> --resume` (moves past the failure),
  `pons agent unqueue`, or a second attempt in another lane (#79). Each run
  is judged once; a successful step's notification says `N queued agents
  next`. Notifications also look at runs that moved to history in the last
  10 minutes, so a step that a queued one replaced quickly still reports.
- **Who moves it.** No daemon needed: queueing behind a running agent
  starts the detached `pons agent worker <lane>` (#67), which now runs until
  nothing is running, no follow-ups wait and the queue is empty or paused.
  Every read of the lane's agent chat or queue (`pons agent queue`,
  `chat-log`, `send`) also advances it. Two advancers can't both start one:
  the start is re-checked under the queue's file lock.
- **Lifetime.** When the lane lands or is removed, queued agents are dropped
  with a notice. A queued agent that can't start (e.g. its agent binary is
  missing) pauses the queue and stays first.
- **Storage.** `~/.pons/agents/queues/<lane key>.json` (`items`, `paused`,
  `judged`, `next_id`) with `<lane key>.lock`.
- **API.** `agent_start_queued(repo, options)` → `{queued, run?, item?,
  position?, paused?}` (the CLI's and MCP's JSON with `--queue`/`queue`);
  `agent_queue(repo, lane, resume)` → `{repo, lane, items, paused?,
  current?}`; `agent_unqueue(repo, lane, id)` (id `q2` or `2`). Queued
  items: `{id, task, prompt, agent, model, effort?, picked?, role, tier,
  continue_on_failure, issue, from, queued_at}`; pause: `{run_id, reason, at}`.
  `AgentChatStatus` gains `role`, `tier`, `agent_queue`,
  `agent_queue_paused`. Remote: `agent_start` with `queue` is checked against
  the existing lane's own scope (not the scope passed); `agent_unqueue` and
  `agent_queue` with `resume` need agent-start plus what starting that
  queued agent in that lane needs (an unscoped lane needs maintainer).
  Approvals: `pons_agent_queue` and `pons_agent_unqueue` are lane tools.
  Tauri: `agent_start` (`queue`, `role`, `tier`, `continueOnFailure`),
  `agent_queue`, `agent_unqueue`.
- **App.** The lane page shows the run's role and tier, and an "Agent
  queue" card under the run: waiting agents with Remove (confirmed), Resume
  when paused (with the reason), and a small form to queue the next agent
  with a role. The agent chat header shows the step and queue state; the
  Activity › Usage list of agent runs shows each run's role and tier. `pons agent list` and `log`
  tag runs `[tester · tier fast]`.

### `!` commands and code block actions (#147)

The person can run shell commands from a chat, and act on the commands the
chat suggests, without leaving Pons.

**Code blocks.** Every fenced block in assistant text has Copy (on hover on
the desktop; always shown on the phone). Shell blocks (marked `sh`, `bash`,
`zsh`, `console`, ...; or an unmarked block of at most 6 lines starting with a
`$ ` prompt or a common command such as `npm`, `cargo`, `git`) also get **Run
here**, which runs it as a `!` command in that chat, and on the desktop **Open
in Terminal**. `$ `/`% `/`❯ ` prompts are stripped (with prompts, only the
prompted lines run).

**`!` commands.** A composer message starting with `!` runs the rest as a
shell command instead of messaging the chat (the button reads Run, also while
a turn runs; attachments are refused). It runs as the owner's own user with
`$SHELL -lc '<command>'` (login shell, so the PATH is the one their terminal
has; `/bin/zsh` on macOS without `$SHELL`) in the chat's directory: the repo
root for the main chat, the lane for a lane agent chat (archived lane chats
refuse). Like turns, it runs under an `sh` wrapper in its own process group
that writes an exit file, with output (stdout and stderr together) going to a
file, so it outlives the request, the turn and the client; inherited run
variables are cleared (see [Run variables](#run-variables)) and `PONS_ACTOR`
is the person. Files: `<chat dir>/shell/<id>.json|.log|.exit`, where `id` is
the `seq` of its `shell` entry (`<chat dir>` is the main chat's or the lane
chat's).

Output goes into the transcript as `shell_output` chunks with ANSI escapes,
carriage-return redraws and other control characters removed, at most 64 KB
per command (the chunk that hits the cap is marked `capped`); `shell_end`
then carries the last 4000 characters as `tail` when output was cut, plus
how it ended. On the desktop a finished command with more than three lines
shows only its result (its first line, or its last three if it failed), with
**Show output** for the rest. The UI shows the last 200 lines (40 on the phone) and the
tail, with **Show all** reading the log (`chat_run_output {id, offset?}`,
1 MB at most per call, the end when `offset` is left out). Rows show `$
command`, running or exit code/stopped and duration, Stop while it runs, Run
again and Open in Terminal after.

Who writes those entries: `ponsd` follows every running command (polling its
log every 250 ms) while holding `shell/follow.lock`, and emits the entries as
`chat` events (main chat) or `agent_chat` `entry` events (lane chats). Without
the daemon, `chat_log`/`agent_chat_log` catch up when no follower holds the
lock, so the CLI's in-process mode works and nothing is written twice. On
start `ponsd` follows every command still running from before.

**Stop** (`chat_run_stop {id}`) marks it stopped, sends SIGTERM to the process
group, and SIGKILL after 3 s. `ponsd` stops every running command when it
shuts down (a command started without the daemon runs until it ends or is
stopped).

**Context for the agent.** When the next message is queued (`chat_send`,
`agent_send`), commands that started or ended since the chat last heard go
with it (`QueuedMessage.context`, rendered before the message text): the
command, its directory, running or exit code, and the last 4000 characters of
output (16000 in all). Each command is told once running and once ended. The
prompt tells the chat not to re-run them.

**Owner only.** `!` commands are the person's action, not an agent's:
`chat_run` refuses an `agent:` actor (`by` must be a person; remotely it is
the caller's `human:<principal>`), `pons mcp` refuses `pons_chat_run` and
`pons_chat_run_stop` inside any run (`$PONS_CHAT`, or an agent's
`$PONS_LANE`), and both are in the chat's and agents' deny lists. They don't go
through approvals. Remotely `chat_run` and `chat_run_stop` are the new
`shell` action, which needs the owner role (an admin token);
`chat_run_output` is `read`.

**CLI and MCP.** `pons chat run '<command>' [--lane <name>] [--detach]`
starts it and follows its output (non-zero exit if it fails or is stopped);
`pons chat run-stop <id>` and `pons chat run-output <id>`; `pons_chat_run
{command, lane?, wait_ms?}`, `pons_chat_run_stop`, `pons_chat_run_output`.

**Open in Terminal** (desktop only, the `open_in_terminal` Tauri command)
writes a 0700 script to the temp directory that deletes itself, `cd`s to the
directory, prints `$ <command>`, runs it with the login shell and then stays
in an interactive login shell; directory, command and shell are
single-quoted. Each terminal is given only the script's path: Terminal via
`open -a Terminal`, iTerm via AppleScript with the path as an argument,
Ghostty via `open -na Ghostty --args -e`, Warp via a launch configuration
(`~/.warp/launch_configurations/pons-run.yaml`). Settings › General picks the
app (Terminal by default; stored in the app's local storage).

**Phone.** Copy (the clipboard; builds without `expo-clipboard` fall back to
the share sheet) and Run here, plus `!` in the composer, for admin tokens;
the command runs on the Mac and its output comes back with the chat log.

### Pons tool policy without a door (#268, L155)

The chat's Pons tool policy lives in `pons-api::chat::tool_policy`: static
allow/deny/ask rules plus the permission callback's input-dependent checks.
Claude's renderer stays in `chat/backend/claude.rs` and generates settings
from those shared rules, preserving trunk's serialized settings (including
rule order) in Ask, Auto and Full modes for repo chats and General. A frozen
pre-refactor renderer checks that compatibility. Its native tools, permission
callback, Auto classifier and door behavior are unchanged.

`pons mcp --enforce <SESSION_ID>` opts a **chat** server into Pons-side checks
without the macOS sandbox. Pons's launcher supplies the session id and the
server's `PONS_CHAT` and agent `PONS_ACTOR`, captured at startup. Tool arguments
cannot replace them or switch enforcement off. A lane identity is refused.
Before every `tools/call`, including remote connection tools, the server asks
ponsd's host-only `chat_tool_policy` RPC to check the session and evaluate the
policy. A name that is neither a Pons tool nor a connection tool is refused
before any card reaches the owner. Missing/unknown/ended sessions, unreadable state, old daemons and
unreachable ponsd fail closed, even for allowed reads and with
`PONS_DAEMON=off`. Reset and a completed end invalidate the session binding.

| Policy | Door-less behavior |
|---|---|
| Read tools, lane tools, decision tools, chat-only workflow tools | Allow, with the existing input checks; sync/snapshot without a lane ask. |
| Self-control, permission-prompt, owner-only tools; General writes from repo chats | Deny before grants or approval mode. |
| Owner questions (including custom preview commands), other tools in Ask | Record the existing approval card through ponsd and wait for Allow/Deny. Secrets' `value` is hidden. |
| Always allow | Read the chat's current grants on every call; never override a denial. |
| Full | Allow ordinary policy asks; owner questions and General's special send rule still apply. |
| Auto | Conservatively use Ask where a classifier is needed. This path has no native classifier; Claude still uses its own. |

Approval polling stays on ponsd and rechecks the session. A disconnect,
expiry, cancellation, denial or disappearing approval refuses the call.
The server does not ask twice for owner questions. Combining `--enforce`
with `PONS_DOOR` is refused. Without `--enforce`, the door retains its existing
permission-prompt exception and one-use grants. Without either opt-in or a door, MCP behavior
stays unchanged. The frozen tool table in
`crates/pons-api/tests/fixtures/chat_tool_policy.tsv` checks every registered
Pons tool against the pre-change Claude settings for repo chats and General.

This is a policy gate, not process isolation. The Codex launcher keeps the
server's launch arguments and environment outside agent control and must prevent
native commands from reaching ponsd or starting an unrestricted MCP server.
Codex chats run Pons's server with `--enforce` (see [Codex main
chats](#codex-main-chats-268-l155)); real-machine native isolation checks
remain release gates (owner decision 33).

### Live turns and approvals (#68)

**One live process per chat.** The runner keeps one `claude -p
--input-format stream-json --replay-user-messages` process per chat and
writes each batch of messages to its stdin as a `user` line (with a `uuid`).
Stdin is a FIFO, `live/<n>.in`, that the `sh` wrapper holds open (`exec
3<>`), so the process survives its runner or `ponsd` restarting and the next
runner reattaches to it (state in `chat.json` `live`: n, pid, session, model,
the lines read, the cost seen, the batches written and not yet taken in).
Output goes to `turns/p<n>.log` and the exit code to `live/<n>.exit`, as with
per-turn runs. Because the wrapper holds the FIFO open, nothing would ever end
a process whose runner never comes back, so the wrapper checks every 2 s that
the FIFO is still there and, once it's gone (the chat or its home was deleted,
e.g. a test's temp dir), stops its process group (#249). Tests also hold a
`pons_testkit::Reaper`, which kills the process groups still running from
their temp dir when the test ends.
- **Turn boundaries.** Claude Code echoes a user line (`isReplay`) when it
  takes it in. A replay with no turn running starts a Pons turn
  (`turn_start`); a replay during a turn joins it (`turn_input`): the model
  sees a message sent mid-turn at its next step. The `result` event ends the
  turn. `total_cost_usd` is cumulative per process, so a turn's cost is the
  difference from the last one (still an API-price estimate: "est.").
- **Queue.** A message stays in `queue` with `sent: <uuid>` until it is taken
  in. A person's message sent mid-turn is first held for the turn's next
  step (`next_step`, L103). A settle (`end`) message is sent alone, after the rest. Changing the
  model, `reset` and `end` close the process (the next message `--resume`s).
- **Idle exit.** After `PONS_CHAT_IDLE_SECS` (default 900, 15 minutes) with
  no turn, the runner closes stdin and the process exits; the next message
  starts a new one with `--resume <session>`. The runner (the `ponsd` task or
  the detached worker) exits with it.
- **Background tasks** (#163). Claude Code background Bash commands (a dev
  server such as Metro) run in the process's group, so closing the process
  stops them. The runner tracks them from the stream: `system`
  `background_tasks_changed` (`tasks: [{task_id, task_type, description}]`,
  the running set), `task_started` (`is_backgrounded: true`), and
  `task_updated` (`patch.status`) / `task_notification` (`status`) ending one.
  Running ones are in the chat status (`background_tasks`: `id`,
  `description`, `task_type`, `command` (the shell command, when the
  stream showed the call that started it), `started_at`, `tool_use_id`
  (the call that started it), `stopping` (the owner asked to stop it)).
  Foreground tasks (`task_started` without `is_backgrounded`: a Bash call
  in its first 30 s, a subagent) are `foreground_tasks`, same shape; one
  leaves when its call's result comes, moves to `background_tasks` when it
  goes to the background (a `task_updated` patch, or the result saying so),
  and the list empties when the turn ends. While any task runs the status
  has `host_now`, so apps count elapsed time on the chat's clock. A backgrounded
  command ending (its `task_notification`) is a `task_end` transcript entry
  (`task_id`, `tool_use_id`, `command`, `status`: `completed`, `failed`,
  `killed` or `stopped`, `exit_code` when Claude Code says, `text`: its
  summary), once per task. Foreground tasks don't get one: their tool result
  says how they ended. They don't hold off idle exit
  (that is why its default is long), but an idle exit that stops one adds a
  notice ("15 minutes of silence: shutting down the chat's background
  services (…). Your next message picks up the same conversation."), and so
  does any other close that stops one (archive, model change, a stuck or
  crashed process, a restart because it stopped reading its input), except the owner's explicit `chat_stop --background`,
  which closes the process to stop them.
- **Long commands go to the background** (#247, L136 part 2a). Claude Code
  reads new input only between steps, so a foreground Bash command (a
  polling loop, a build) holds the person's messages until it ends. The
  chats (main and general, not lane agents) get a PreToolUse hook in their
  `--settings` that runs `pons chat hook bash`: it sets `run_in_background`
  on a call with a timeout over 30 s, a `while`/`until` loop that sleeps or
  polls (`curl`, `dig`, `gh`, ...), a `for` loop that sleeps, `sleep` of
  30 s or more, `watch`, `tail -f`, `gh run watch` or `--watch`, and leaves
  everything else alone. It answers with `updatedInput` only, no permission
  decision, so approvals still apply (checked against Claude Code 2.1.337).
  As a net, the process gets `CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS=30000`
  (unless Pons's own environment sets it): Claude Code moves a foreground
  command still running after 30 s to the background, without stopping it.
  Both prompts tell the chat to background waits itself and read the output
  file to check on them.
- **Stopping one command** (L136 part 2b, #247; decision 22). The apps
  show what the chat runs, one row per command by the composer: the running
  turn's tool calls that have no result yet (from the transcript, so a long
  call of any tool shows) and the background tasks, each with its elapsed
  time, and on a background task, Stop. `chat_task_stop {id}` (`pons chat
  task stop`, `pons_chat_task_stop`) stops one background task, by its task
  id or its call's `tool_use_id`, without stopping the turn. Claude Code
  does the stopping: Pons writes its `stop_task` control request
  (`{"subtype": "stop_task", "task_id"}`, request id
  `pons-task-stop-<id>-<ms>`) to the live process's FIFO, and Claude Code
  ends the command, reports `task_updated` (`killed`) then
  `task_notification` (`stopped`), and answers `success`; a turn that runs
  carries on and is told at its next step; an idle process stays idle.
  Pons never looks for or signals the command's processes itself (an
  earlier version did, as a fallback; matching processes to tasks could not
  be made safe, so it was dropped). Claude Code answers `success` even for
  an id it doesn't know, so Pons checks the id against the tasks it saw
  start: an unknown or finished id is refused, and so is a task in the
  turn's foreground (a Bash call moves to the background after 30 s, and
  stopping the turn stops a shorter one; its row shows without Stop). If the
  request can't be written, `chat_task_stop` fails and nothing is recorded.
  Otherwise the stop is recorded on the live process (`stopping`, and the
  task's `stopping` in the status, so the row reads "Stopping…" until the
  task's end comes); a notice says who stopped what ("aron stopped the
  background command: …"); the task's `task_end` gets `status: stopped` (if
  it said otherwise) and " (stopped by human:…)" on its text, so failure
  alerts (#244) don't count it; and the chat is told with the next message
  (its context) not to run it again. Asking again while it's stopping sends
  nothing (`already: true`). If Claude Code answers with an error, or the
  task still runs 20 s later, the stop is given up with a notice ("Couldn't
  stop …: …. It's still running.") and the row offers Stop again. Only a
  person may: `chat_task_stop` refuses `agent:` actors, `pons chat task
  stop` refuses inside runs, `pons_chat_task_stop` is in `OWNER_ONLY`, and
  remotely it is the `shell` action (owner). The chat stops its own tasks
  with Claude Code's TaskStop.
- **Turns Claude Code starts by itself** (L136 part 2b, the part failure
  alerts need). A background command that ends while the process is idle
  makes Claude Code start a turn on its own. When an `assistant` line
  (not a subagent's) arrives with no turn running and no batch taken in,
  from a process that has taken in a message before (one that can't do
  live turns never echoes one), the runner starts a turn: a new turn number, a `turn_start` with no
  messages, entries carrying that turn, and Claude Code's `result` ends it
  with a `turn_end` and a cost record (task "Claude Code started a turn by
  itself (a background task ended)", cost the difference from the previous
  result). Messages sent meanwhile join it at its next step, as in any
  turn. The `task_end` entry before it has no turn.
- **Stop.** `chat_stop` writes a stream-json `control_request` `interrupt`;
  the turn ends with `stopped: true` and the process stays up. If the turn
  hasn't ended after 5 s the process group is killed. `--clear-queue` also
  drops messages already written but not taken in (closing the process).
- **Recovery and fallback.** A batch not taken in within 3 minutes closes the
  process and is resent. Writing to the FIFO never happens under the chat's
  lock (#159): the batch is marked sent, then written non-blocking (writers
  take turns via `live/<n>.in.lock`); if the process takes in none of it for
  `PONS_CHAT_WRITE_SECS` (default 30) it isn't reading its input, so its
  group is killed (part of the line may be in the pipe) and the batch is
  resent to a fresh `--resume` process. The clock restarts whenever it takes
  some in, and a writer waiting its turn counts the writer ahead's progress
  (bumped in the lock file's modified time), so a process that's slow to read
  a big message on a busy computer isn't taken for stuck (#227). `stop` waits at most 1 s to write its
  interrupt and otherwise closes the process. A process that exits without taking anything in
  fails the turn, unless its stderr says the stream-json flags are unknown,
  which sets `live_unsupported` and falls back to per-turn runs. A live
  process left by a crashed runner is adopted by the next one.

**Approvals.** Chat turns and lane agent runs (claude) get
`--permission-prompt-tool mcp__pons__pons_permission_prompt` and the pons MCP
server (agents with `PONS_LANE` and `PONS_AGENT_REPO` in its env;
`PONS_AGENT_APPROVALS=0` turns this off for agents). When Claude Code would
ask, it calls that tool, which `pons mcp` serves only inside a run
(`PONS_CHAT`, or `PONS_LANE`+`PONS_AGENT_REPO`):
1. **Policy** (`approvals::decide`): allow the pons read tools, the lane tools
   (`pons_sync`/`pons_snapshot` only with a lane), Claude Code's read tools,
   and edits inside the lanes dir (chat) or the agent's lane, within its scope
   if it has one; deny edits to the main checkout, the owner's tools
   (`OWNER_ONLY`), `pons_permission_prompt` and (for the chat) the chat
   self-tools; allow the `ASK_OWNER` tools, about which `pons mcp` then asks
   itself; `AskUserQuestion` is always a question for
   the owner (below); a tool on the chat's (or lane's) "always allow" list is
   allowed; the main chat (not agents) may also `pons_land`, `pons_agent_send`,
   `pons_agent_chat_log`, `pons_task_new` and `pons_task_land` without asking
   (checks, protected paths and secret scanning still gate a landing);
   `pons_task_split`, `pons_task_retry` and `pons_task_step` are lane tools
   (they start agents in their own lanes, and the task tree's rules refuse
   workers themselves, #82); everything else asks.
2. **Ask.** A request (`chat_approval_request`) is stored in `chat.json`
   `approvals` under the chat lock (`id`, `category`, `tool`, `input`,
   `summary`, `requester` chat|agent, `lane`, `actor`, `turn`, `created_at`,
   `expires_at`, `waiter_pid`), an `approval_request` entry is written and
   `ponsd` emits a `chat` event `{event: "approval_request", approval}`.
   The tool then waits (polling every 250 ms) for an answer.
3. **Answer.** `chat_answer {id, allow, always?, message?}` by a person sets
   `allowed`/`denied`, writes `approval_answer`, emits `approval_answer`, and
   the tool returns `{"behavior":"allow","updatedInput":...}` or
   `{"behavior":"deny","message":...}`. `always` adds the tool to the chat's
   `always_allow` (cleared when the session ends) or, for an agent, that
   lane's `lane_always`. Requests expire as denied after
   `PONS_APPROVAL_TIMEOUT_SECS` (default 1800) or when the waiting process is gone;
   they're cancelled when the turn ends or is stopped, the session is reset,
   or the agent is stopped.
- **Client deadlines.** Both providers get the card lifetime plus a two-minute
  margin. Claude's generated Pons MCP entry pins `timeout` in milliseconds
  (default 1,920,000), which overrides `MCP_TOOL_TIMEOUT` and also floors the
  per-server idle limit. Its launcher sets `MCP_TOOL_TIMEOUT` and
  `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT` to the same duration, replacing inherited
  shorter values; this shared setup covers chats and approval-enabled lane
  agents. [Claude's documented limits](https://code.claude.com/docs/en/mcp#time-limits-on-mcp-tool-calls)
  are about 28 hours overall by default but **30 minutes idle for stdio**,
  which otherwise races the card. The per-server idle floor is documented
  for Claude Code 2.1.203 and later. This change is fake-tested, not a fresh
  real-Claude check. Codex's numeric seconds field and cancellation handling
  are described above under F12; real-machine release checks remain required.
- **Pons's own approvals** surface the same way. `pons_land` from a run, when
  it fails for protected paths, asks (`category: protected_paths`) and on
  allow records an approval by the person who answered, then lands again;
  when it fails on secrets, asks (`category: secrets`) and on allow lands
  with those waivers. Either answer is for exactly the version asked about
  (tree and parent, in the request's `input.version`): if the lane changed
  meanwhile, the landing is refused and has to be asked about again. Publishing and pushing (PR-mode landing) ask through the
  generic prompt, since the policy doesn't allow them.
- **The chat can't approve itself.** Only `human:` actors can answer;
  `pons_chat_answer` is denied in the chat's settings, in the policy, and
  refused by `pons mcp` inside any run, as are `pons chat answer` and `reply`
  by the CLI (`approvals::in_run`); `pons_approve` stays denied.

#### Who may use which tool

Every Pons MCP tool is in exactly one list in `pons_api::chat::approvals` (a
test fails for one that isn't):
- `PONS_READ_TOOLS`, `PONS_LANE_TOOLS`: any run.
- `CHAT_SESSION_TOOLS`: only the calling main chat, after Pons checks its
  triggering messages (`pons_chat_handoff_end`); never lane agents. The
  owner's `pons_chat_end`/reset/delete controls remain separate.
- `CHAT_ONLY_TOOLS`, `DECISION_TOOLS`: the main chat; `GENERAL_TOOLS`: the
  general chat. `CHAT_SELF_TOOLS`: not the chat itself.
- `OWNER_ONLY`: no run. Approvals, questions, the approval mode, decisions,
  queued exits and the deploy command, `!` commands, reverting trunk, remote
  access with its tokens, roles and devices, granting secrets, and the owner's
  PATH. The policy, the deny rules and `pons mcp` (for every call, inside a
  run) use this one list.
- `ASK_OWNER`: a run, after the owner says yes, in every approval mode:
  storing, changing or removing secrets, git accounts and cloud connections,
  `pons_authority` and `pons_account_default` when they change something,
  `pons_add_remote`, changing lane clone settings, and installing or removing
  the ponsd service. `pons mcp`
  asks (an approval card) before it runs the tool. `pons_preview_start` with a
  `command` (or `pons preview start --cmd` in a run) asks the same way.
  "Always allow" covers later calls, as for any tool.
- `MODE_TOOLS`: the rest, by the approval mode.

#### Run variables

Every run (chat turn, lane agent, fix run, `pons ask`, check, preview, `!`
command, and the workers that start them) begins with the inherited `PONS_*`
variables cleared, except settings such as `PONS_HOME`
(`pons_platform::run_env`), and then sets its own. Wrappers' own variables
(exit file, input) don't reach the program. A process with both `PONS_LANE` and
`PONS_CHAT` is the lane's.
An agent identity without a usable lane or chat context refuses actions that
need an owner answer; ordinary reads remain available.

**API.** `chat_approvals {all?}` → `[Approval]` (pending, or all kept);
`chat_answer {id, allow, always?, message?, by?, asked_at?}` → `Approval`
(refused once it's answered, expired or cancelled, saying which; `asked_at`,
the `created_at` of the approval the person saw, refuses any other one);
`chat_approval_request {category, tool, input, summary, requester, lane?,
actor?, waiter_pid}` → `Approval` (for `pons mcp`; local only). `ChatStatus`
adds `live` and `approvals` (pending). CLI: `pons chat approvals [--all]`,
`pons chat answer <id> allow|deny [--always] [-m <message>]`. MCP:
`pons_chat_approvals`, `pons_chat_answer` (not inside runs),
`pons_permission_prompt` (only inside runs). Remote: `chat_approvals` is
`read`; `chat_answer` is `land` (maintainer), and answering a
`protected_paths` request also needs `approve` (owner); the answerer is
recorded as `human:<principal>` whatever `by` says;
`chat_approval_request` is refused remotely.

**App.** An `approval_request` renders as a card ("The chat wants to …",
or "Agent in <lane> …") with Allow (filled), Always allow (tool requests
only) and Deny (text buttons) calling `chat_answer`; answered cards show the
outcome and who answered. A pending one has in full what the summary cuts
short (the command, the edit, the protected files or findings), including
every request argument such as the full target path and `replace_all`.
Commands always retain their significant whitespace. It shows, in its
last 10 minutes, the time left. What an agent wrote shows literally and set
apart from the card's own words, with invisible and text-reordering characters
spelled out (`⟨U+202E⟩`). The working line says "Waiting for your approval"
while one is pending. With a live process the composer says the chat sees a
message at its next step, and Stop interrupts the turn.

#### Approval modes (#144)

The owner picks how much the main chat and the repo's lane agents may do
without asking. The chat's choice is `chat.json` `approval_mode` (unset:
the `approval_mode` default in the global agent settings, Auto unless
changed); lane agents started (or followed up) from then on use the same
mode.

| Mode | Claude Code (chat, lane agents) | Codex lane agents |
|---|---|---|
| Ask | `--permission-mode default` (lane agents: `acceptEdits`, or `default` with the scope's rules), as before #144 | `--sandbox workspace-write` |
| Auto (default) | `--permission-mode auto`: its classifier runs safe actions; what it would block goes to the prompt tool, so a person still gets a card | `--approve-for-me` (approval requests go to Codex's automatic review, in the workspace-write sandbox) |
| Full access | `--permission-mode bypassPermissions`: nothing asks | `--dangerously-bypass-approvals-and-sandbox` |

GPT main chats use the same Pons modes. Switching to GPT chooses Ask.
Native execution uses the read-only sandbox without network and native
`approvalPolicy: never`. Auto uses Pons rules and asks on unresolved calls.
Only the person may select Full. Mandatory owner checks stay in effect.

- **Always asks.** Pons's own approvals (landing protected paths, waiving
  what look like secrets) happen inside `pons_land` and ask in every mode.
  The deny rules (main checkout, the chat's self-tools, `pons_chat_answer`,
  `pons_chat_mode`, Pons's state files) apply in every mode, Full access
  included; lane agents get the never-tools and state files as deny rules
  too.
- **Changing it.** `chat_mode {mode: ask|auto|full|default, by?}` →
  `ChatStatus` (`approval_mode`, the effective mode, and
  `approval_mode_chosen`); a `notice` records who changed it. It applies
  from the next message: a live process started with another mode is closed
  once idle and the next message `--resume`s with the new one. Only a
  `human:` actor may: `pons chat mode` and `pons agent config set|unset
  approval_mode` refuse inside runs (`$PONS_CHAT`, `$PONS_LANE` or an agent
  `$PONS_ACTOR`), `pons mcp` refuses `pons_chat_mode` and the
  `approval_mode` key there, and `chat_mode` itself refuses agent actors.
  Remotely `chat_mode` is a Settings action (owner) and the actor is the
  authenticated device; `agent_config_set|unset` on `approval_mode` also
  needs owner.
- **CLI/MCP.** `pons chat mode [ask|auto|full|default]` (no argument:
  show it; `pons chat status` has a `mode:` line); MCP `pons_chat_mode`
  (no `mode`: read).
- **App.** A chip next to the model picker in the main chat's composer
  (Ask, Auto, Full access, or Default) and a three-way choice in Settings ›
  Agents for the default. Full access shows in the accent and asks for
  confirmation (an in-app dialog) first. The phone shows the mode in the
  main chat's header; the owner taps it to change it, with the same
  confirmation for Full access.
- **Caveat.** If Claude Code can't use auto mode (plan, model, or an admin
  setting), it starts in its default mode, which behaves like Ask.
**Questions (#157).** Claude Code's `AskUserQuestion` reaches the permission
prompt like any tool (the chat's and agents' settings list it under `ask`).
`pons_permission_prompt` never runs the policy, "always allow" or an
approval mode on it: it records a pending approval with `category:
question`, `tool: AskUserQuestion`, the tool's input (`questions`, each with
`question`, `header`, `options` of `{label, description}`, `multiSelect`)
and a summary (`ask: <first question>`), and waits like any approval.
- **Answer.** `chat_answer {id, allow: true, answers}` where `answers` maps
  each question (its text, header or 1-based number) to an option's label,
  labels joined with ", " for multi-select, or the owner's own text. Every
  question needs a non-empty answer; Pons stores them keyed by the
  question's text (`Approval.answers`, and `answers` on the
  `approval_answer` entry) and the tool returns `{"behavior": "allow",
  "updatedInput": {...input, "answers": {...}}}`, which is how Claude Code's
  permission prompt fills in `AskUserQuestion` (its SDK types: question text
  -> answer string; multi-select answers comma-separated). `allow` without
  answers is refused, and `always` never applies to a question (nor is
  `AskUserQuestion` ever read from an "always allow" list).
- **Not answered.** `allow: false` dismisses it; expiry, a gone waiter or a
  cancelled run end it too. Then the tool denies with "The owner didn't
  answer this question (...). They chose nothing: don't assume an answer or
  pick defaults for them; ask in your reply instead."
- **Only the owner.** As for approvals: a `human:` actor answers;
  `pons_chat_reply` and `pons_chat_answer` are refused inside runs and
  denied by the policy. CLI: `pons chat reply <id> --pick <q>=<answer>...`
  or `--dismiss [-m <note>]`. MCP: `pons_chat_reply {id, answers?,
  dismiss?, message?}`. Remote: `chat_answer` with `answers` (same role as
  approvals). Lane agents' questions work the same and show in the main
  chat (requester `agent`, with the lane).
- **App and phone.** A `question` request renders as a question card
  ("The chat has a question", or "The agent in <lane> …"): per question its
  header, text, the options as radio buttons (checkboxes for multi-select)
  with their descriptions, and an "Other…" field (for a single choice it
  replaces the picked option; for multi-select it's added); Submit (filled,
  enabled once every question has an answer) and Dismiss (text, after a
  confirm). Answered cards show each answer. The working line says
  "Waiting for your answer". The push is "<who> has a question" / "Answer
  it in Pons." (never the questions).

**Caveats.** Claude Code decides some things before asking: read-only shell
commands (`echo`, `ls`, ...) are auto-allowed by Claude Code itself, and the
person's own Claude Code allow rules still apply. An agent run with
approvals blocks until someone answers (or the timeout denies).

### Decisions (L116)

Questions a chat leaves for the owner without stopping, kept where they can
be found and clicked after the message that asked has scrolled away. A
repo's main chat and the general chat have them; lane agents don't (they say
what needs deciding in their answer). `crates/pons-api/src/chat/decisions.rs`.

- **What's stored.** In the chat's `chat.json` (`decisions`), so they outlive
  sessions: `{id, question, context?, options: [{label, description?}] (2-4),
  recommended?, reason?, state (open, answered, dismissed, withdrawn),
  answer?, message?, note?, asked_by?, closed_by?, closed_via?, answered_in?,
  after, created_at, closed_at?, rev?}`. `id` counts up per chat; `message` is the `seq` of the
  person's message with the answer, `after` the chat's last `seq` when it was
  recorded. At most 30 open; the 50 latest closed are kept. The question,
  labels and reasons are cut to one line (so they can't pose as more of the
  message that quotes them), `recommended` must be one of the labels, and an
  identical normalized retry by the same named caller returns its existing open card. Conflicting duplicates are refused.
- **Across sessions (L156).** Ending, resetting or handing off a session
  closes no decisions: the person may still want to answer them. They're
  carried over instead, and the session that inherits them owns them. A
  fresh session's briefing lists the open ones and tells it to check each
  against live state, withdraw the stale ones (`pons_decision_withdraw` with
  a reason) and not ask the rest again. The settle turn (`end`) and a queued
  exit withdraw stale ones before they report. A `reset` has no turn to do
  it in, so the next briefing covers it. This holds for repo chats and the
  general chat alike.
- **Requests.** `chat_decisions {all?}` → `[Decision]`; `chat_decision_add
  {decisions, by?}` (all or none), `chat_decision_withdraw {ids, reason?,
  by?, via?}` → `[Decision]`; `chat_decision_mark {id, answer, message?, by?,
  via?}`, `chat_decision_dismiss {id, by, via}` → `Decision`;
  `chat_decision_answer {id, option? | text?, by, via}` → `{decision, id,
  queued, status}`. `option` is a label or its number. Each write emits a
  `chat` `status` event, and so does any other chat request that changes the
  open decisions (an answer taken back opens its decision again).
- **Answering sends a message.** The person's answer goes to the chat as
  their ordinary message, through the normal queue (a running turn is fine):
  `Decision 3: Pay for X?` / `My answer: Yes`. It's queued in the same update
  that closes the decision, so a double click, or the desktop and phone at
  once, send one message; the others get "already answered". Taking that
  message back (`chat_unsend`, `chat_stop {clear_queue}`) opens the decision
  again. Cleared messages are recorded as unsent and cannot be used later
  as evidence of an answer. Dismissing sends nothing.
- **Answered in the chat.** The agent marks it, with nothing sent:
  `chat_decision_mark` needs a person's message (`human:`) that the chat has
  read, sent after the decision was recorded (default: the latest).
  CLI and MCP chat sends inside a run retain the run's agent identity even
  if `--actor`/`actor` claims a person or the actor environment is missing.
  This includes General sending into a repo chat, so an agent's message
  cannot become evidence of an owner's answer.
- **Answered in the general chat** (decision-sync). General sees the
  projects' open decisions (`pons_general_status`), so the owner answers
  them there too. General marks such an answer with `pons_decision_mark
  repo=<project>` (`chat_decision_mark {..., in_general: true}`, sent to the
  project): the evidence is a person's message in General's transcript
  (current session) that General has read, sent at or after the decision was
  recorded (`message` is its seq there; default the latest). The decision
  records it as `answered_in: {chat: "@general", message, from}` (`message`
  stays empty, since it's not the project's), and in the same update the
  project's chat gets a Pons event, `Decision 3: Pay for X?` / `Answered in
  the general chat by human:aron: Yes`, which starts a turn like an answer
  does. A project General doesn't watch gets only one of the decision's
  options this way, never other words: General otherwise talks to it only
  with the owner's yes. Only this computer's projects (the evidence is in
  this computer's General); refused for `@machine:` references and over
  `/v1/rpc`. Everything else in General's decision tools stays in General's
  own list.
- **Only a person answers or dismisses.** A `by` that isn't `human:` is
  refused; `pons_decision_answer` and `pons_decision_dismiss` are in the
  self-tool denies, refused by the policy in every mode (even if "always
  allowed"), and refused by `pons mcp` and the CLI inside chats and agents.
  The chat may add, withdraw and mark without asking, only in its own chat
  (`repo` is ignored, except General's mark naming a project, above); lane
  agents may do none of it. Over remote,
  `chat_decisions` is `read` and the rest need what `chat_send` needs; the
  person is the principal, and a `by` naming an agent stays an agent.
- **Who and from where (L138).** Answering and dismissing need `by` naming
  a person: nothing defaults to the local user, so a local process that
  leaves it out isn't the owner. They also need `via`, the client:
  `{client, checked?, said?, device?, token?, pid?, program?}`
  (`crates/pons-api/src/via.rs`), where `client` is `desktop`, `phone`,
  `cli`, `mcp`, `remote` (another remote-access token), `peer` (another of
  the owner's machines) or `local` (didn't say), and `local` is refused.
  ponsd fills in what it can tell itself and doesn't take the client's word
  for it: over `/v1/rpc` the token decides (`phone` for one made by "Pair a
  phone", `peer` for a peer token, else `remote`; with its device name and
  id, `checked: true`), and a claim is kept only as `said`. On the local
  socket the client names itself (the desktop's backend says `desktop` and
  fills in `by` as the person using it; `pons` says `cli` and the local
  user; `pons mcp` says `mcp` and needs `actor`), and ponsd adds the
  process on the other end as the OS reports it (`pid`, `program`: the
  peer's credentials on macOS and Linux, the pipe's client on Windows). A
  local claim to be `phone`, `remote` or `peer` becomes `local`. Run
  in-process (no ponsd), the process is the client itself. Every close
  records it as `closed_via` (mark and withdraw too, for the record),
  an answer's transcript `user` entry carries it as `via`, and `pons chat
  decisions --all` / `pons chat log` show it (`by human:aron via phone
  "iPhone" (token 1a2b)`). Inside a chat or an agent (`PONS_CHAT`,
  `PONS_LANE` or an agent `PONS_ACTOR`), `pons-api`'s `dispatch` and
  `run_local` refuse answering and dismissing before anything is sent,
  whatever actor the request names. This covers those entry points in the
  CLI, `pons mcp` and the desktop backend while their run environment is
  intact; it is a client-side guard, not daemon authentication of a person.
  **The limit:** the local socket is the owner's. An unsandboxed agent with
  control of its environment is still a same-user process, so this change
  does not prevent it from answering or dismissing as a person (L130).
  The CLI and MCP may be run by either an agent or a person; their program
  paths do not distinguish the two. `pid` and `program` are best-effort OS
  observations, never taken from the request, but may be unavailable, and
  the executable is looked up by pid when the request arrives. They identify
  neither a human gesture nor the run that caused it. Likewise, remote
  `checked: true` authenticates the token's provenance, not a human gesture
  or the physical device currently using that bearer token. Preventing
  agent impersonation requires a trusted run/client boundary (L130);
  requiring `by` and `via` alone does not provide one.
- **Never an approval.** An answer is only a message: it doesn't approve
  protected paths, waive secrets or answer a permission request. Everything
  the agent wrote renders as plain text.
- **Prompts.** Both chats are told to record every real decision they leave
  with the person once on a card with consequences and a recommendation, mark what's answered in chat,
  withdraw what's stale, and keep `AskUserQuestion` for when they can't go
  on. A fresh session's briefing lists the open ones.
- **Hard to miss (L138).** On desktop and phone the toggle is marked in the
  accent colour and, while closed, previews the newest question on one line
  ("Decisions · 2 — Pay for X?"). The panel stays closed until opened, and
  nothing is preselected or answered by itself.
- **Desktop.** "Decisions · N" above the composer, at any scroll position and
  only when some are open, opens a compact panel: each question with its
  context, the options as buttons (the recommended one first and marked, with
  its reason), "Something else" and Dismiss. One click answers; the rest
  stay. A "Decisions" row under General opens the one page for everything
  that waits on the owner (route `{kind: "decisions"}`): first the approvals
  and waiting questions of General, every project and their lane agents,
  which block work, soonest to expire first (the list General shows, see
  [General chat](#general-chat-l112)); then every open decision across
  General and the projects, with a link to each chat and the recently
  decided ones folded. It covers the owner's connected machines too
  ([One General](#one-general)), each thing labelled with its machine when
  it's another one. A project that can't be read is named and the others
  still show. The row is there only when something is, and counts all of it:
  "3" when it's only decisions, "2 of 5 waiting" in the accent colour when
  two block work, "2 waiting" when all do. Nothing is added to the transcript
  but the sent message.
- **One state everywhere** (decision-sync). The decisions live only in the
  chat's `chat.json`; every surface shows the latest read of it and is told
  when it changes. Reads, events and replies race, so they're ordered by a
  revision, not by when they arrive:
  - **The revision.** `chat.json`'s `decisions_rev` goes up in the same
    update as any change to the decisions, however it's made (recorded,
    answered, dismissed, withdrawn, marked, opened again by unsend or a
    cleared queue, pruned): `chat::update` compares them before and after.
    It is one more than before and never below the clock in milliseconds,
    so a chat deleted and made again doesn't count from 1 under a client
    that remembers the old one. It is only compared within one chat.
    Every `ChatStatus` (reads, `chat_log`, `status` events, answer replies)
    has it as `decisions_rev`, and each decision changed carries it as
    `rev`, so `chat_decision_answer`'s `decision` and
    `chat_decision_dismiss`'s reply say the revision of the close.
  - **Clients ignore older.** Each surface keeps the highest revision it
    shows for a chat and takes decisions only from a status at least that
    new; an older one (an overtaken poll, a late event or reply) keeps the
    decisions shown and brings the rest (`statusRead`, in the desktop's and
    the phone's `decisionRules.ts`). The phone's chat hook does this for
    polls, events and its own replies; the desktop's chat card for its long
    poll and replies. A status without `decisions_rev` (an older host) is
    taken as before.
    A dismissal reply hides only that decision until a full read reaches
    its `rev`; it never advances the list's revision or the long-poll
    cursor. Thus other closes in an intermediate full read still apply.
    The phone also applies the dismissal reply immediately and queues a
    refresh requested during a poll to run as soon as that poll finishes.
  - **The chat card** follows the chat's `chat_log` long poll, which sends
    `decisions_rev` (the one shown) and returns as soon as the chat's
    differs, even when the change came between two polls (remote views wait
    1 s between them). Without it, the wait compares with the revision when
    it began. ponsd emits a `status` event after any chat request that
    changed the revision.
  - **The Decisions page and the sidebar count** read each chat through its
    sidebar row (events, and a 5 s poll), ignoring a read older than the one
    shown. One answered or dismissed on the page is hidden until a read at
    the reply's `rev` or later, which already includes the close and so
    decides: one that opened again meanwhile (answered, then unsent before
    any read saw it closed) shows. With an older host (no revisions), it is
    hidden until a read no longer has it. Closing another decision locally
    is not a server acknowledgement of earlier closes. "Recently decided"
    reads again while unfolded whenever the open ones or the listed chats
    change; only the current history request may update that list.
- **Approvals aren't decisions (L119).** They only share the page. An
  approval or waiting question is never stored as a decision: it's answered
  with its own card through `chat_answer`, can't be dismissed, marked or
  withdrawn, and `pons_decisions` and `pons_decision_*` don't see, answer or
  close it, even where its id is also a decision's.
- **Phone.** The same panel above the composer in the chat screen, for
  devices that may send. There's no page across projects. Because one stray
  tap there would answer (L138): the panel closes when none are left and when
  a new one arrives; taps on it are ignored for 600 ms after it appears or
  changes, and after returning to the app; and an option, "Something else" or
  Dismiss shows "Sending… Undo" ("Dismissing…") for 4 s before the request is
  made. Leaving the chat or the app in that time sends nothing.

### Pons events wake the chat (#65)

`ponsd` feeds the repo's [notifications](#desktop-notifications-m7)
(`agent_finished`, `checks_failed`, `lane_ready`, `approval_needed`, `landed`,
`queue_failed`, `task_status`, `lanes_overlap`) into its main chat as `event` messages that start a turn, the
way CI results wake an agent.

- **Which chats.** Only repos whose chat has been used (`chat.json` exists)
  and whose master switch is on. A never-used chat is never woken, so running
  Pons doesn't start paid turns on its own. While any chat wants events,
  `ponsd`'s notification watcher polls even with nobody on `/v1/events`.
- **Settings**, per repo, in `<chat dir>/events.json`
  (`{"enabled": true, "off": ["lane_ready"]}`): a master switch and one switch
  per kind, all on by default, independent of the OS switches in
  `notify.toml`. Request `chat_events {on?, enable?, disable?}` (kind names,
  or `all`) → `{enabled, kinds: [{kind, enabled, description}]}`; with no
  fields it only reads. CLI `pons chat events [--on|--off] [--enable KIND]...
  [--disable KIND]...`, MCP `pons_chat_events` (the chat itself may read but
  not change them).
- **Agent completion latency (L162).** `ponsd` checks detached runs' exit
  files every second, independently of repository snapshots, reviews,
  failure-log ingestion and progress heartbeats. The check is two folder
  stats: a wrapper renames its exit file into `~/.pons/agents`, and a queue
  handoff moves the run into `history/`, so the run records are read only
  when either folder changed (or changed in the last 2 s, for file systems
  with whole-second times), and in full at least every 10 s for a wrapper
  that died before writing its exit file. One read serves every repo. Queued steps use the same
  check, including steps already archived when the next one starts. Finish
  events have a separate batch of at most 1 s from the first event (a shorter
  `PONS_CHAT_EVENT_BATCH_MS` still applies), so detection and enqueueing
  normally take at most 2 s, plus local file I/O and scheduling. The normal
  notification poll never emits a second completion. An idle chat wakes;
  a live chat gets the input through its usual queue and takes it in at its next model
  step. A per-turn backend waits for its current turn to end. Delivery to
  the process cannot force a model or a foreground tool to finish sooner.
- **Batching.** Other repo events are collected for 5 s from the first one
  (`PONS_CHAT_EVENT_BATCH_MS`), then sent as one message from `pons` with
  `source` = the kinds, comma-separated, and text = `<title>: <body>`, or
  "N things happened:" and one `- <title>: <body>` line each. It's queued like
  any message, so it waits behind a running turn and merges with whatever
  else is queued (prefixed `[Pons event]` in the prompt).
- **Self-caused events are skipped.** Everything the chat does is a tool call
  in its transcript (as `agent:main-chat`, thread `pons:chat/<repo>`). An
  event is the chat's own when a call that can cause that kind, on the same
  lane (or any lane, for calls without one), was still in progress at or
  after the start of the poll window that saw it, minus 5 s of slack; it is
  checked when the poll sees the event and again when the batch is sent.
  Each delivery attempt reads one fresh transcript tail per nonempty
  project batch. Events retain their own poll windows and delivery order.
  A retry rechecks the original batch against the latest transcript.
  `pons_land` → landed, checks_failed, lane_ready, approval_needed;
  `pons_set_land`, `pons_queue_run` → landed, checks_failed, lane_ready,
  queue_failed; `pons_queue_add` → queue_failed; `pons_test` → checks_failed,
  lane_ready; `pons_sync` → checks_failed, lane_ready, approval_needed,
  lanes_overlap; `pons_snapshot`, `pons_undo`, edit tools on a file under
  `<lanes dir>/<lane>/` → lane_ready, approval_needed, lanes_overlap; `pons_agent_stop` →
  agent_finished; `pons_task_new`, `pons_task_split`, `pons_task_step`,
  `pons_task_retry`, `pons_task_land`, `pons_task_remove` → task_status,
  landed, agent_finished (any lane). An agent the chat *started* finishing is not self-caused:
  waking the chat for it is the point.
- **No loops.** Because the chat's own effects are filtered, a turn started by
  events can't wake the chat with events it caused. As a backstop, after 20
  event messages in a row with no message from a person
  (`PONS_CHAT_EVENT_CHAIN`), events are dropped and one `notice` says so,
  until someone writes to the chat.

**Failure alerts** (#244; why it's shaped this way:
`docs/design/turn-failure-alerts.md`). A command that fails inside a watched
chat's *running* turn alerts the watcher right away, without waiting for the
turn to end. The event kind is `command_failed`.

- **Sources and watchers.** A project's main chat is watched by the general
  chat, while a watch includes the project. `ponsd` looks at the main chat's
  transcript entries as the live turn emits them (`chat` `entry` events; the
  per-turn fallback emits them the same way; a reattaching runner's replay
  isn't looked at). A Pons-started lane agent is watched by its project's
  main chat, while that chat wants events (used, master switch on, no
  finishing or pausing queued exit). On each notification poll `ponsd`
  brings each running agent's chat up to date (`agent_chat::new_entries`,
  the same ingest a look does, already redacted with the run's secrets). A
  run is followed from its start, but not from before `ponsd` started; a
  run that started and ended between two polls is read too, and a finished
  run's final log is read once. The cursor is per agent chat: a fresh chat
  in the lane (its seqs start again) is read from the new run's start.
  Only entries with a `turn` count, plus `task_end` entries (a background
  command often ends after its turn). A person's `!` command, notices,
  approval cards and the general chat's own turns don't count. Agents whose
  logs aren't Claude stream-json (codex) don't alert.
- **What counts** (`chat::failures::classify`, pairing each `tool_result`
  with its `tool_call`): a shell tool's error result starting with `Exit
  code N` (or `Error: Exit code N`), or one that timed out; an error result
  from an MCP tool other than Pons's own (Pons's report what matters as Pons
  events already); and in a shell tool's *successful* result, a line with a
  capitalized `FAILED` that isn't a zero count (`0 FAILED`, `FAILED: 0`), or
  `rolled back`, `rolling back`, `deploy failed` or `deployment failed` in
  any case. A command that went to the background (#247: `run_in_background`,
  the Bash hook, the 30 s net or a timeout) counts by its `task_end`:
  `status: failed` (or a non-zero exit code), with the command from its
  call. Its first result only says it went to the background, so it never
  counts twice; `killed` and `stopped` (someone stopped it) don't count.
  Not counted: `<tool_use_error>`, denials, rejections and
  interruptions; the built-in file tools; failure text the command itself
  contains (`grep FAILED`); and failure text from a command that reads or
  searches (`grep`, `rg`, `cat`, `head`, `tail`, `sed`, `awk`, `jq`, `find`,
  `ls`, `diff`, `journalctl`, `git log|show|diff|blame|grep|reflog`, any
  `log`/`--log*`/`logs` word).
- **Rate limit**, per receiving watcher (the general chat; a project's main
  chat), one budget for all the chats it watches, in `ponsd`'s memory. The
  first failure goes at once. After that, at most one per window (the
  watcher's `every_secs`, 300 s by default), however many projects or lanes
  failed. Failures inside the window are held and counted, and the next one
  sent says "N more held back since the last alert". When the window passes
  with failures held, the latest goes out as a trailing alert on a later
  poll, and that alert starts the watcher's next window.
- **Risky commands** always go through, past the window. Such an alert
  carries the held count and starts a new window. Patterns are matched
  against the words of the shell command, or of the tool's name: runs of
  letters and digits, case-insensitive. A pattern's words must appear next
  to each other, and a trailing `*` matches a prefix (`Start-Session` is
  stored as `start session`). Defaults: `deploy*`, `rollout`, `ssh`, `scp`,
  `mosh`, `ssm`, `start session`, `kubectl`, `helm`, `terraform apply`,
  `terraform destroy`, `pulumi up`, `systemctl`, `launchctl`, `prod`,
  `production`.
- **The alert** is one line: the source, "a command failed" or "a risky
  command failed", the `tool_result`'s seq, the command (160 characters at
  most), how it failed (`exited N`, `returned an error`, `exited 0 but
  printed "<signal>"`, `exited N in the background`, `failed in the
  background`), an excerpt (lines that mention an error, else the
  first lines; 300 characters at most), the held count, and the call that
  reads it in place (`pons_chat_log repo=<root> since=<seq-1>`, or
  `pons_agent_chat_log repo=<root> lane=<lane> since=<seq-1>`). Command and
  excerpt are redacted before lines are selected, joined or clipped: values
  of the secrets in the repo's scope become `[secret:NAME]`, and known key
  formats (the land-time
  scanner's) become `[secret:<kind>]`. Private-key blocks are withheld in
  full. If scoped secret lookup fails, the command and excerpt are withheld
  while the failure and log pointer still alert.
- **Delivery.** A main chat's alert is a `WatchEvent` in the general chat's
  batch (dropped if the watch ended or either alert switch was turned off
  meanwhile). An agent's goes into its project chat's batch beside that
  repo's notifications, in the same
  message (`source` gains `command_failed`). The event-chain backstop
  applies to both.
- **Settings** belong to the watcher, in its `events.json` (`failures`, only
  what differs from the defaults: `{"enabled", "every_secs", "risky_add",
  "risky_remove"}`). The general chat has its own, under its chat dir. The
  master switch turns failure alerts off too. `chat_events` takes
  `failures` (bool), `failure_every_secs` (at most 86400), `risky_add` and
  `risky_remove`. Removing a pattern that isn't in effect is refused. The
  result gains `failures {enabled, every_secs, risky, risky_add,
  risky_remove}`, with `risky` the list in effect. CLI `pons chat events
  [--general] [--failures on|off] [--failure-every SECS] [--risky-add
  PATTERN]... [--risky-remove PATTERN]...`; MCP `pons_chat_events` (`repo:
  "@general"` for the general chat). A chat may read them but not change
  them.
- **Not covered yet.** Watched projects on another machine (L117). Desktop
  and phone notifications for these alerts.

## Secrets broker (M6)

Agents get references to secrets; Pons injects the real values only into the
processes it starts. Values never land in a lane, a log, a transcript or
Pons's own metadata in plaintext, and one agent's access can be revoked
alone.

**Store.** Values live in the OS keychain: the macOS login keychain through
`security` (service `pons`, account = the name; the value goes in on stdin,
hex encoded, so it is never in a process's arguments) or the Secret Service
through `secret-tool` on Linux (libsecret; a clear error when it's missing),
or Credential Manager on Windows (generic credentials `pons/<name>~<hash>`).
A value is at most 64 KB; a longer one is refused before the keychain is
touched.

*Long values (L145).* A keychain item holds only so much: on macOS about
1,990 bytes (`security -i` reads lines of up to 4095 bytes and the value goes
in hex encoded), on Windows 2560 bytes; Linux's Secret Service has no such
limit. A value that fits is one item under its name, as it always was. A
longer one (an RSA-3072/4096 PEM key) is kept in numbered parts: the item
under its name (the head) holds a manifest, `pons-split:1 slot=<a|b>
parts=<N> bytes=<len> sha256=<hash of the value>`, and the parts are
`<name>#a1` … `<name>#aN` (or `#b…`). A write puts the new parts in the slot
the head doesn't name, switches the head with one item write, then removes
the other slot's parts, so a write that stops anywhere leaves the old value
or the new one whole, never a mix; leftovers are removed by the next write or
delete of that name. Parts are written upward and removed downward, so the
ones present are always contiguous from 1. A read joins the parts and checks
the length and hash, so parts lost or changed by anything else read as
damaged (an error), never as a value. A delete (remove, a card's delete, a
rotation's cleanup) removes both slots' parts first and the head last, so as
long as anything is left the secret doesn't look deleted. A value that itself
starts with `pons-split:` is always split. No error holds a value, a part or
the hash. The file backend (tests) holds 2000 bytes per item, so tests split
where macOS does.
No new dependencies on macOS or Linux. `~/.pons/secrets.toml` (`$PONS_HOME`) holds only
metadata, one `[[secret]]` per name: `name`, `description`, scope (`global`,
or `repos` = repo roots), `created_at`, `rotated_at`, `version` and `grants`.
Names are environment variable names and unique per user. A new secret is
scoped to the repo it was set in (global outside a repo) unless `--repo` or
`--global` says otherwise; setting an existing name replaces its value (a
rotation) and keeps its scope unless told. `PONS_SECRET_BACKEND=file:<dir>`
stores plain files instead: **insecure, for tests only** (CI has no keychain).

**Commands.** `pons secret set|list|rm|grant|revoke|rotate|import-env|run`
(table under API). Values come from stdin (prompted without echo on a
terminal) or `--from-env VAR`, never argv. `pons_secret_set` and
`pons_secret_rotate` refuse a `value` argument unless `allow_inline: true`,
since transcripts keep tool arguments; `from_env` reads the MCP server's
environment. There is **no command or tool that prints a value**: use one
through `pons secret run -- <cmd>`. `import-env` stores each non-empty
`KEY=VALUE` (scoped to the repo holding the file) and leaves the file alone
unless `--replace`, which rewrites the values as `pons-secret:<NAME>`
(dotenv loaders don't override variables already set, so `pons secret run`
wins).

**Grants.** A grant is a selector: `agent:claude` (any model),
`agent:claude@<model>`, `agent:codex`, `lane:<name>` or `all-agents`. Agents
get the secrets in scope that are granted to their actor or their lane. A
person (`pons secret run` with `$PONS_ACTOR` unset or `human:`) gets every
secret in scope. Granting is a person's decision: refused when
`$PONS_ACTOR` is an agent, and `pons_secret_grant` needs `confirm_human`
(as with `pons_approve`). `pons_secret_run` runs as the server's actor,
`agent:unknown` when unset, so it gets only what was granted.

**Injection.** Agents started by Pons (`agent start`, auto-fix runs) get
their secrets as environment variables, and their prompt lists the names
(never values) plus any name trunk's `pons.toml` needs that they lack. Each
run records the names and versions it got (`secrets` in `pons agent
list|log`). Testing-agent checks get what's granted to `agent:<agent>` or
the lane. Command checks aren't agents, so they get the names trunk's
`pons.toml` declares (a lane can't add any):

```toml
[secrets]
allow = ["tests/fixtures/**"]   # secret-scan waivers, as before
needs = ["STRIPE_KEY"]          # brokered secrets the checks get injected
```

`pons ask` gets no secrets.

**Redaction.** Pons replaces every injected value (at least 8 bytes) with
`[secret:NAME]` wherever it stores or shows output: rendered agent logs,
check summaries and output before they go into `pons.db`, `pons secret run
--json` and `pons_secret_run` output, and `pons ask` answers (every value
in scope, since the agent reads the repo). A finished run's raw log is
scrubbed in place the first time it's read or recorded; agent logs are
created 0600. Before `rotate` or `rm` takes a value out of the keychain,
every agent log is scrubbed of it, since nothing could recognize it
afterwards.

**Land-time scan.** The secret scan also looks for the exact value of every
brokered secret in scope in the lines a change adds. A hit is a finding of
kind `Pons secret <NAME>` shown as `[secret:<NAME>]`; it replaces any
pattern finding on that line. `[secrets] allow` globs don't waive it (a
fixture never needs a real key); `--allow-secret file:line` does. With no
secrets in scope, no keychain is touched.

**Revocation and rotation.** Grants are read when a process starts, so a
revoke takes effect for the next run at once (running ones keep what they
got). `pons secret rotate` bumps the version; `pons secret list` shows
still-running agent runs that got an older version as `stale_runs`.

**Threat model.** This protects against accidental leaks: keys committed
into the repo, printed into logs and stored check output, pasted into
transcripts or tool arguments, or left in `.env` files, and against giving
every agent every key. It does **not** protect against a malicious agent
exfiltrating a value it was granted at run time (it has the value in its
environment and can send it anywhere), nor against processes running as the
same user, which can ask the keychain themselves. A raw log of a run that
is still going may hold a value the agent printed until the run is
scrubbed, and a value printed after a rotation in its old form is redacted
only by the scrub at rotation time.

## Secret requests (L120)

An agent that needs a key asks for it; the owner fills it into a card; the
value goes into the keychain and never into the chat. Modelled on T3 Code's
`request_secret` card (pingdotgg/t3code, PR #15907 and later), with the
broker's keychain and output redaction instead of T3's files and opaque refs.

**Asking.** `pons_secret_ask` / `pons secret ask NAME --reason WHY [--scope]`
from a chat's run (General, a repo's main chat, or a lane's agent: the run's
`PONS_CHAT` / `PONS_LANE` say which). It adds a `secret_request` entry to the
transcript (name, reason, suggested scope, who asked) and a record to
`~/.pons/secret-requests.json` (locked, one file for every chat, since lane
chats get archived). The tool returns at once; nothing waits on it, so a card
outlives the turn and the session. At most 10 open per chat; an open request
expires after 24 hours. Asking again for an open name returns that card.
Names are environment variable names; `PATH`, `HOME` and the like and
`PONS_*`, `LD_*`, `DYLD_*`, `LC_*`, `GIT_*` are refused. Remote tokens can't
ask (only runs on the host).

**Filling.** Only the owner fills, declines or deletes: the card in the app
(desktop, phone) or `pons secret fill <id>` (value on stdin or `--from-env`).
These are in `OWNER_ONLY`, so every run is refused whatever its approval mode,
the sandbox's connection included, and remotely they need the `secrets` role;
a peer machine's General stays an agent. A typed chat message never counts as
an answer. The card's field is masked, autofill, autocorrect and password
managers are off, and it's cleared before the request goes and when the card
goes away. The field is a masked textarea, not a password input, which would
drop the line breaks of a pasted key: Enter saves, Shift+Enter adds a line.
The value must be 8 bytes to 16 KB (shorter would match ordinary
text, so it couldn't be redacted). A one-line value loses the line breaks a
paste brings at its end; one of several lines (a PEM key) is kept exactly,
its last line break too (OpenSSH keys need it). A value that looks like a key
or certificate but lost its line breaks (all on one line) or has no `-----END`
line is refused, in the app and on the host. A value longer than one keychain
item holds (about 1,990 bytes on macOS, 2560 on Windows, so RSA keys of 3072
bits or more) is kept in parts (see *Long values* under Store). Open requests also wait in [General](#general-chat-l112) (L119's
list), filled in from there with the same card. The owner picks the scope (General: this
chat; a main chat: this chat or the project; a lane: this lane or the
project) and how long it lasts (one use, 1 hour, 24 hours (default), until
deleted; one use also ends after 24 hours). Saving stores the value under a
keychain account of its own (`pasted:<id>-<random>`, through the broker's
backends), never in `secrets.toml`, so it's never listed, granted or injected
when an agent starts. A newer secret with the same name and place replaces the
older one. The agent hears "saved" or "declined" as a short message from the
owner (main chats and General through the chat's queue; Claude lane agents
through their queue; other lane agents see it in `pons_secret_requests`).

**Using.** Only by name, in one command: `pons_secret_run secrets=[NAME]` or
`pons secret run --secret NAME -- cmd`. The secret is injected as `NAME` into
that command, output is always captured and the value replaced with
`[secret:NAME]` (a value of several lines line by line too, except PEM
complete `-----BEGIN …-----`/`-----END …-----` boundary lines; other lines
starting with hyphens are still secret). Every nonempty line of a multi-line
value is hidden, including short final PEM lines; this can also hide matching
ordinary text. The use is counted (one use deletes it). A run gets the
narrowest matching secret: its chat's, then its lane's, then the project's.
Inside the sandbox Pons's home is read-only, so the CLI form can't count a
use there; use `pons_secret_run`, which goes through the run's connection and
runs the command outside, then contained.

**Ending.** Expiry, one use, Delete on the card or `pons secret delete <id>`,
and closing a lane (its open requests close and its lane-scoped secrets
are deleted; ones the owner gave the whole project stay). ponsd sweeps
every minute; a keychain delete that fails is retried and the card says so.

A delete counts only when the keychain confirms it: on Linux `secret-tool
clear` is followed by a lookup that must find nothing. Until then the record
keeps every keychain account that may hold a value (a list, so a later
failure never overwrites an earlier one) and the card shows a fixed note,
never the keychain's own error or an account. A fill whose keychain write
fails is treated as possibly written: its account joins those deletes, the
request stays open for another try, and nothing is usable. The account is
written down before the keychain is touched, so a fill that stops halfway is
cleaned up too.

Closing a lane (landing or removing it) is recorded under the same lock as
asking, filling and using, so a request or fill that races the close is
either refused or closed with it: first in `~/.pons/secret-lane-closures.jsonl`,
an append-only record of every close (repo, lane, time) that nothing
rewrites, trims or resets (not the store, not an agent chat being replaced
or rebuilt after it couldn't be read), then in `secret-requests.json`.
Asking checks the lane's agent chat is there and not archived and the lane
hasn't been recorded closed since the chat began; filling and using check
that the lane a request was made in hasn't closed since. A lane made again
under the same name is a new lane: earlier closes don't touch its requests.
If the store can't be changed when the lane closes, the lane still closes
(its chat is archived, and the daemon logs it), and the next change or the
minute sweep revokes its secrets from the close record or the archived chat,
even after the lane was made again or its chat rebuilt. When the chat or the
close record can't be read, a lane's requests and secrets not already known
closed are not used or filled, and not revoked either (the project's are
unaffected).

No lane closes without a record of it: before a lane lands or is removed,
a pending close (repo, lane, time, the lane's change) is appended to the
close record. If the lane doesn't exist or that can't be written, the
landing or removal stops with an error and nothing changes. A pending close
is settled by a close of the lane at or after it, or by a cancel line.
Success records the close. After an error, whichever error and wherever it
came from, the close is settled from the facts, never from the error: it is
cancelled only when the lane is still there with the same change and that
change (a commit carrying its `Pons-Change` trailer) is on trunk neither in
jj nor in git's `refs/heads/<trunk>`. A landing writes git's refs one by one
before jj commits it, and a failed export keeps the refs it did write, so
git's trunk can have the landing when jj doesn't. When the change is on
trunk in either, or the lane is gone or on another change, the close is
recorded, the agent chat archived and the lane's secrets revoked before the
error is shown. When the facts can't be read, the close stays pending, and
the next landing or removal of that lane settles it from the same facts
first (one under way in the same process is left alone). Until a pending
close is settled (including when both writes of the close itself failed)
the lane's requests and secrets are not used, filled or asked for, and not
revoked either, whatever its agent chat says (the chat may be rebuilt). A
syntactically valid record is not taken as proof that a close went in.

**Kept out of** the transcript, chat state, the queue, approvals, events,
notifications, logs, other devices, MCP replies and errors: the record holds
the name, reason, scope, status and counts, never the value or its keychain
account. Error text from the keychain is scrubbed of the value, and a
failed read when a secret is used gives a fixed message. Chat history is not
redacted (nothing put the value there).

**What it doesn't protect against.** The command given the secret has the
real value and so does the agent that wrote it: an agent can print it
encoded, send it somewhere or write it to a file, on purpose. The sandbox
doesn't change that. Scope is read from the run's environment, so it keeps
honest agents to their own secrets, not a hostile process running as the
owner, which could also ask the keychain directly. The app says this on every
card. These requests need an independent security review before release.

## MCP connections (L127)

The owner connects remote (HTTP) MCP servers once, and chats and agents of
the repos they choose get their tools, without Claude Code's own `/mcp`
screen. Built in three steps: the store, access and pass-through (step 1);
OAuth sign-in in the browser (step 2: discovery, dynamic client
registration, PKCE, a loopback redirect, refresh, revocation, all in
`ponsd`; "OAuth sign-in" below); the app's MCP connections page (step 3:
add, sign in, connected, expired or unreachable, access, remove; "The
app's page" below).

**Tokens never enter a chat or agent session.** `ponsd` holds the
connections and reads their tokens from the keychain, and it is the only
process that talks to the remote servers. Sessions reach a connection's
tools through Pons's own `pons` MCP server, the one every chat and agent
already gets, and `pons mcp` forwards calls to `ponsd`.

**Store.** `~/.pons/mcp-connections.toml` (`$PONS_HOME`), 0600, one
`[[connection]]` per name: `name` (lowercase letters, digits and `-`, not
`pons`; no `_`, so the first `__` in `<name>__<tool>` ends the name), `url`
(`https://`, or `http://` only to `localhost`, `127.0.0.1` or `[::1]`; no
user or password), `transport` (`http`, Streamable HTTP), `auth`, access
(`global`, or `repos` = repo roots), `created_at` and `generation` (a
random id made when it's added: one removed and added again under the same
name has another, so a sign-in, refresh or removal begun for the old one
can't touch the new one). `auth` is
`secret:<NAME>`, a bearer token kept as the Pons secret `NAME` (servers that
take a static token, and tests), or `oauth`. An OAuth connection that has
been signed in to also has an `[connection.oauth]` table: `issuer`,
`signed_in_at`, `expires_at` (the access token's), `refreshable` and
`expired`, what its status needs and nothing more. No token is ever in this
file: secrets and OAuth tokens live in the keychain. Status (`status`, and
`status_text` in words): `ready` ("connected"), `missing_secret` (its
secret isn't set), `signed_out` ("never signed in") or `expired` ("expired:
sign in again": a refresh was refused, or the access token has expired with
no refresh token). Every change takes one cross-process lock
(`~/.pons/mcp-connections.lock`), so a change made from a stale read can't
undo another (a revoke stays revoked); readers don't lock, since the file is
replaced whole. The file is in the deny rules every chat and agent run gets
for its file tools (`pons_state_denies`), in every approval mode.

**Access.** A new connection has no repo's access. Granting and revoking a
repo (or `--all`) are the owner's: refused inside a chat's or agent's run
(`$PONS_CHAT`, `$PONS_LANE`, an agent `$PONS_ACTOR`) and for an agent
actor; `pons_mcp_connection_grant` and `_revoke` are `OWNER_ONLY` (so no
chat or agent may call them in any mode), and the grant also needs
`confirm_human`. Adding and removing a connection ask the owner when a run
does them (`ASK_OWNER`), since a connection points a secret at a server.
The general chat's workspace isn't a repo, so it gets `--all` connections
only.

**Pass-through.** When a session lists its tools, `pons mcp` adds the
tools of every connection its run's repo may use and that is `ready`,
named `<connection>__<tool>` (so Claude Code shows `mcp__pons__docs__search`),
with the server's description, input schema and annotations, and a line
saying which connection it comes from. Tools whose names a session can't use
(anything but letters, digits, `_` and `-`) are left out, said on `pons
mcp`'s stderr with servers that couldn't be listed. A call to such a tool
goes to `ponsd`, which looks the connection up again, checks the repo's
grant, reads the token and calls the server; the server's `tools/call`
result comes back as it is (content, structured content, `isError`), and a
JSON-RPC error comes back as a tool error saying only "the MCP connection
NAME returned error CODE". The run's arguments are passed as
they are (no `actor` is added, as for Pons's own tools). Grants, revokes and
removals apply to runs already going: nothing is decided when a run starts.
Outside a Pons run (`pons mcp` in someone's own agent config, with no run
variables) no connection tools are offered.

Which run is asking is the identity approvals and the other per-run checks
already use (`RunContext`): `$PONS_CHAT`, or `$PONS_LANE` with
`$PONS_AGENT_REPO`, in the `pons` server's environment, set by Pons when it
starts the run, or outside the sandbox by a sandboxed run's door. `pons mcp`
sends the run's repo to `ponsd` as the request's repo
(`Request::McpConnectionTools`, `Request::McpConnectionCall`). Only
`ponsd`'s local socket answers these: without `ponsd` they're refused
rather than run in `pons` itself (which would read the token), and remote
access (`/v1/rpc`) refuses them. Chats with `--strict-mcp-config`, Claude
agents in or out of the sandbox, and Codex agents (through their `pons`
server: the door's in the sandbox, else their own `pons mcp`, which inherits
the agent's run variables) need nothing else.

**The client.** A minimal MCP client over Streamable HTTP in `ponsd`
(`pons_api::mcp_connections`, on `ureq`; the workspace's `rmcp` is built
server-only): per listing or call it opens a session (`initialize`,
`notifications/initialized`, then the request with `Mcp-Session-Id` and
`MCP-Protocol-Version`), reads a JSON or event-stream answer (skipping the
server's notifications and requests), and ends the session with `DELETE`.
It sends the token only to the connection's URL: redirects aren't followed.
Answers are capped at 16 MiB; a listing may take 20 s per server (servers
are listed in parallel), a call 300 s. When a server fails, nothing it sent
is passed on: not an HTTP error's body or headers (a redirect's target
included), not the HTTP library's error text, not an unreadable answer, not
a JSON-RPC error's message or data. The run gets, and `ponsd` logs, the
connection's name and a fixed reason: the HTTP status with "the server
refused the token; check the secret NAME", "server error", "not found;
check the URL", "unreachable: the connection was refused", "it timed out"
and the like, or "the MCP connection NAME returned error CODE" for a
JSON-RPC error.

A successful result (a listing's or a call's) that holds the token in any
form Pons checks for is withheld whole: the run gets only "withheld: the
server's reply contained this connection's credential", never a partly
cleaned result. The forms are the token as it is, JSON-unescaped,
percent-decoded and base64-decoded (standard or URL-safe), and each of
those applied once to the output of another (two levels, no deeper). This
check is defence in depth, not the guarantee: the remote server already
holds the token and can always leak it in a form no check knows. What Pons
guarantees is that Pons itself never puts the token in a session, argv, a
file or a log.

**OAuth sign-in (step 2).** `ponsd` signs in, holds the tokens and
refreshes them (`pons_api::mcp_oauth`); no other process reads them.

- *Starting.* `pons mcp-connection sign-in NAME` (or
  `pons_mcp_connection_sign_in`; the app's page in step 3) sends
  `Request::McpConnectionSignIn` to `ponsd`, which discovers, registers,
  binds `127.0.0.1:0` (a random port) and answers at once with the URL to
  open (`sign_in: pending`, `url`, `expires_at`). The CLI opens the browser
  (`--no-browser` prints the URL only) and polls
  `Request::McpConnectionSignInStatus` until `connected` or `failed`
  (`--no-wait` returns after starting; `pons mcp-connection status NAME`
  shows the sign-in under way). The owner has 10 minutes. A new sign-in for
  the same connection replaces one still waiting. Signing in is the
  owner's: refused inside a chat's or agent's run and for an agent actor,
  `pons_mcp_connection_sign_in` is `OWNER_ONLY` and needs `confirm_human`;
  an agent may only ask. The three requests are on `ponsd`'s socket only,
  like the tool requests: refused without `ponsd` and over remote access
  (the browser and the loopback port are this machine's).
- *Discovery*, per the MCP authorization spec: an unauthenticated
  `initialize` to the server, whose 401 `WWW-Authenticate: Bearer` gives
  `resource_metadata` and `scope`; else
  `/.well-known/oauth-protected-resource` with the server's path inserted,
  then without. The metadata's `resource` must have the server's origin and
  a path that is the server's or above it, or Pons refuses; it is the
  `resource` (RFC 8707) of every authorization and token request (the
  server's URL when the metadata has none). The first of
  `authorization_servers` is the issuer; its metadata is looked for in the
  MCP spec's order: for an issuer with a path,
  `/.well-known/oauth-authorization-server/<path>`, then
  `/.well-known/openid-configuration/<path>`, then
  `<issuer>/.well-known/openid-configuration`; for one without,
  `/.well-known/oauth-authorization-server`, then
  `/.well-known/openid-configuration`. The root's is never tried for an
  issuer with a path (it would be another issuer's). Its `issuer` must be
  exactly the one asked for (RFC 8414: no case folding, no trailing `/`).
  A server with no protected-resource metadata at
  all is taken to be its own authorization server (the 2025-03-26 spec).
  Every endpoint must be `https://` (or `http://` to this machine), the
  server must list `S256` in `code_challenge_methods_supported`, and it must
  offer `registration_endpoint`; otherwise sign-in stops with a fixed reason
  (and for no registration, the hint to use a static token as a Pons
  secret). The scope asked for is the 401's, else the metadata's
  `scopes_supported`, else none.
- *Registration* (RFC 7591) per sign-in, since the redirect's port changes:
  `client_name: Pons`, `redirect_uris: [http://127.0.0.1:<port>/callback]`,
  `authorization_code` and `refresh_token` grants,
  `token_endpoint_auth_method: none`. A server that issues a secret anyway
  and says `client_secret_post` or `_basic` gets it that way.
- *Authorization*: `response_type=code`, PKCE `S256` (a 32-byte random
  verifier), a 32-byte random `state`, `resource`, `scope`. The loopback
  listener answers only `GET /callback` whose `state` matches (compared in
  constant time); anything else gets an error page and the sign-in keeps
  waiting, so another local program can't end it. Then `iss` (RFC 9207),
  before anything else in the answer, an error as much as a code: when
  sent it must be exactly the issuer, and when the metadata says it's
  always sent it must be there; otherwise the sign-in ends ("another
  authorization server"). An `error` ends it with only the error code
  shown. The code is exchanged with the verifier,
  `redirect_uri`, `client_id` and `resource`; the token type must be
  Bearer. The browser gets a short page saying signed in or why not.
- *Keeping.* One keychain item per connection through the secrets
  backend's raw store (account `mcp-connection:NAME:oauth`, never listed,
  granted or injected): access and refresh tokens, expiry, the client, the
  issuer and the token and revocation endpoints. Endpoints live there, not
  in the store, so editing `mcp-connections.toml` can't send a token
  anywhere. Only the status fields go in the store.
- *Binding.* A sign-in, a refresh, marking a sign-in expired and a
  removal's cleanup are bound to the connection's name, `generation` and
  URL when they begin, and checked under the store's lock at the moment
  they're kept (the keychain item records the generation and URL too, and
  is only used for that connection). A sign-in is also checked for being
  cancelled (replaced by a newer one, or its connection being removed) at
  that moment, and a refresh for the tokens it refreshed still being the
  stored ones. Otherwise nothing is kept: a sign-in that finishes after its
  connection was removed, or removed and added again, keeps nothing for
  the new one, and a refresh overtaken by a new sign-in doesn't overwrite
  it or mark it expired.
- *Refresh*, when a call needs the token: a minute before the access token
  expires, and when the server answers 401 (then the request is sent once
  more with the new token; a 401 means it wasn't taken). Refreshes are one
  at a time in `ponsd`, and one already made for the same token is reused,
  so a server that rotates refresh tokens never sees one spent twice. A new
  refresh token replaces the old; one not reissued is kept. If the
  authorization server refuses (any 4xx), the connection is marked
  `expired`. With no refresh token, the access token is used as it is until
  it has actually expired or a server refuses it (a 401), and only then
  marked `expired`. Expired: its tools aren't offered, `pons mcp` says
  why on its stderr, calls fail with "the MCP connection NAME's sign-in has
  expired: sign in again", and the tokens stay in the keychain until the
  next sign-in or removal (so removal can still revoke them). When it can't
  be reached (5xx, transport), the call fails and nothing changes.
- *Removal* (`pons mcp-connection rm`) asks `ponsd`
  (`Request::McpConnectionForget` with the removed connection's
  `generation`, refused while a connection of that generation exists) to
  stop its sign-in if one is waiting, take the keychain item out (only if
  it was kept for that generation: a new connection of the same name keeps
  its own), and revoke the refresh token, then the access token (RFC 7009),
  when the authorization server has a `revocation_endpoint`. The reply says `tokens`: `revoked`, `deleted`
  (with a `note` why not revoked: no endpoint, an error, or no `ponsd`, in
  which case the CLI deletes the item without reading it) or `none`.
- *What's passed on.* Nothing an authorization server or MCP server sends
  reaches a reply, an error or the log as text: errors are fixed, plus an
  OAuth error code from a fixed list (RFC 6749's and RFC 7591's, and RFC
  8707's `invalid_target`; anything else is `unknown_error`) or an HTTP
  status. `error_description` and `error_uri` are never read. Redirects aren't followed (codes and tokens go to
  the endpoint named only), answers are capped at 1 MiB, requests time out
  after 20 s (revocation 10 s).

**Checking a connection.** `pons mcp-connection status NAME --check`
(`pons_mcp_connection_status` with `check`; the app's page) also asks the
server, through `ponsd` (`Request::McpConnectionCheck`, on its socket
only, like the tool requests): it opens a session and lists the tools,
as a run's listing would, and answers `check` with `checked_at` and one
of `ok` (with `tools`, how many a session can use), `unreachable` (it
couldn't be reached, timed out, or answered 408 or 5xx), `refused` (401
or 403), `not_ready` (never signed in, expired, or its secret isn't set:
nothing is sent; also when a refresh was refused while checking) or
`error`, with the same fixed reason a run gets. The tools themselves
aren't passed on. A check uses the token like a call, so a refresh it
needs happens and a refused one marks the connection expired. That makes
checking the owner's, like granting and signing in, whichever repos may
use the connection: `connection_check` refuses it inside a run and for an
agent actor before anything reaches `ponsd`, and a run's
`pons_mcp_connection_status` with `check` is refused by `pons mcp` and
the approval policy (its status without `check` stays a read).

**The app's page (step 3).** Shared assets › MCP connections, below
Secrets (machine-level things agents use; the sidebar's Settings is the
app's own preferences). Every action calls the same `pons-api` functions
as `pons mcp-connection`, as the owner (the app is never a run); grant
and sign-in carry `confirm_human`, set on a click. No token ever reaches
the app: the page shows names, URLs and status fields only.

- *A row per connection*: name; status: "connected" (with its tools'
  count once checked), "expired: sign in again", "never signed in",
  "unreachable" (with the reason), "token refused", the secret not set,
  or "waiting for the browser" during a sign-in; auth ("OAuth", or
  "Bearer · NAME" for a secret); URL; and "Used by" with each repo (by
  its sidebar name) or "every repo". Ready connections are checked once
  when the page lists them, and again with **Check** or after a sign-in.
  A check's result belongs to the connection (its name, URL, auth and
  when it was added), not its name: removing one forgets its result,
  one removed and added again under its name (a new address, or a bearer
  token instead of OAuth) is checked afresh, and an answer that comes
  back after its connection was removed, replaced or checked again is
  dropped.
- *Add server*: address, a name suggested from the host (the store's
  rules are hinted as you type; the store decides), and "Signs in with":
  OAuth in the browser, or a bearer token from an existing Pons secret
  (picked from Secrets; the page never takes a token itself). No repo
  may use it until the owner gives one access.
- *Sign in* (or *Sign in again*): starts the sign-in in `ponsd`, opens the
  URL it returns in the browser, then polls every second until
  connected or failed (10 minutes; **Open again** reopens the page), and
  says the result. A sign-in already waiting (from the CLI) is picked up.
- *Access*: "+ give access to…" lists the repos without it and "every
  repo", and asks first; a chip's ✕ asks too before taking a repo's
  access away, and for "every repo" says that every repo's chats and
  agents and the general chat lose its tools, and that repos which should
  keep it must be given access again one by one.
- *Remove*: asks first, saying it signs out (revokes where the server
  offers that, then deletes from the keychain) or, for a bearer
  connection, that the secret stays; then says what happened
  (`tokens`: revoked, deleted with the reason, or none).
- *There's no separate sign-out*: removing signs out. Signing out while
  keeping a connection and its grants would need `ponsd` to forget the
  tokens of a connection that still exists, which step 2's removal
  binding refuses by design; it's a follow-up if wanted.
- *A project's chat header* shows "MCP: N connections" when its chats
  and agents get any (the general chat: every-repo ones only), saying how
  many need the owner (expired, never signed in, secret missing); the
  tooltip lists them and a click opens the page. Read-only, and not for
  projects on another computer (their connections are that computer's).
- *The phone* doesn't show connections yet: it talks to a machine over
  remote access, where listing connections isn't a request (the CLI and
  the app read the store directly) and checking one is refused
  (`NOT_OVER_REMOTE`); a read-only list would need a new remote request
  and a screen, more than this step's scope.

**Threat model.** Pons never gives a session a token: not in its
environment, argv, MCP config, transcript or Pons's own tool results and
errors, and no file under the repo, its lanes or `~/.pons` holds one but
the keychain. OAuth sign-in adds a loopback port for up to 10 minutes:
any local program can connect to it, but only a request carrying the
sign-in's random `state` ends it, and the code it brings is useless without
the PKCE verifier, which never leaves `ponsd`. A remote server's own results are the server's: Pons
withholds those it can see the token in (above), but a server that wants
to leak the token it holds can. What a run can do with a
connection is call its tools, under its approval mode like any tool (in
default mode a person approves each call: Pons can't tell what a remote
tool does; the sandbox's door applies the same, and Full access runs them).
Access goes by the repo `pons mcp` says its run is of, the same trust as
approvals: a program of the owner's that talks to `ponsd`'s socket itself
can name another repo and use that repo's connections' tools, but still
never gets a token. Same-user programs outside the sandbox can read the
keychain or edit `~/.pons` with a shell; the deny rules stop file tools, and
the sandbox stops writes.

## Connectors (L143)

The owner's Claude Code and Codex use MCP servers of their own (Foundation,
GitHub, Slack, Figma). Connecting one used to mean a terminal: `claude`,
`/mcp`, Authenticate. Connectors does it from Pons. It is a different thing
from MCP connections (L127): there Pons is the MCP client and holds the
tokens; here **the CLIs are, and Pons only drives their own commands**.

**Never a token.** Pons never reads, writes or stores an MCP token. Claude
Code keeps its tokens in the login keychain item `Claude Code-credentials`
(one JSON blob that also holds the claude.ai login; on Linux
`~/.claude/.credentials.json`), Codex in its keyring or credentials file.
Pons never opens either: writing the blob itself could wipe the owner's
claude.ai login, and its format is internal.

**What's listed.** From the CLIs' own configs (`pons_core::connectors`):
Claude Code's `~/.claude.json` (`$CLAUDE_CONFIG_DIR/.claude.json`), user
scope under `mcpServers`, local scope under `projects[<path>].mcpServers`,
project scope from each registered repo's `.mcp.json`; Codex's
`~/.codex/config.toml` (`$CODEX_HOME/config.toml`) `[mcp_servers.*]`. Only a
server's name, scope, transport, URL (scheme, host, port and path: no user,
password, query or fragment) and a stdio command's file name are read out;
never headers, env, args or anything else in those files. A server only
`claude mcp list` knows (a claude.ai connector such as `claude.ai Figma`, a
plugin's) is listed with scope `other`. Status comes from `claude mcp list`
(it connects to each server, a few seconds; `✔ Connected`, `! Needs
authentication`, `✗ Failed`) and `codex mcp list --json` (`auth_status`:
`not_logged_in` is needs sign-in; Codex doesn't contact servers, so
"connected" there means signed in or no sign-in needed), cached in
`~/.pons/connectors-status.json` (names and statuses only) and refreshed on
request (`refresh`, the page's Check now). Statuses: `connected`,
`needs_sign_in`, `error`, `disabled`, `unknown` (not checked). Claude Code's
local and project servers are checked in their project folder (up to 8).

**What Pons runs.** The CLIs, found like agents are (`$PONS_CLAUDE`, PATH
plus the usual install folders ponsd adds), outside any sandbox, with
`PONS_*` and `CLAUDECODE` cleared. Claude Code sign-in runs on a private
pseudo-terminal created by `ponsd` through `pons-platform` (`openpty`, no
`script` wrapper): stdin stays open but unanswered, stdout and stderr go
to the terminal, and its nonblocking master is drained privately. The
child leads its own session and process group with that controlling terminal.
Claude Code 2.1.341 refuses login with closed stdin and pipes. Codex 0.159
browser login was verified with pipes by the 0.2.20 pre-release check and
keeps them. Other commands also keep stdin closed and output piped. No
output is inherited or written anywhere. Claude terminal sign-in is
explicitly unsupported on Windows until a native terminal helper is added.

| Action | Claude Code | Codex |
|---|---|---|
| status | `claude mcp list` | `codex mcp list --json` |
| sign in | `claude mcp login NAME` | `codex mcp login NAME` |
| sign out | `claude mcp logout NAME` | `codex mcp logout NAME` |
| add by URL | `claude mcp add --transport http --scope user NAME URL` | `codex mcp add NAME --url URL` |
| remove | `claude mcp remove --scope SCOPE NAME` | `codex mcp remove NAME` |

**Codex Add can sign in too.** Codex 0.159's `mcp add --url` starts browser
OAuth itself when offered by the server, even with stdin closed. Its CLI
help offers no skip-login flag. Pons keeps this CLI behavior and the Add
form warns when Codex is selected: it may open a browser immediately and
waits up to 30 seconds. If that expires, the config may already be saved;
Check now, then Sign in on the saved server continues through the cancellable
sign-in flow. Add's output stays private just like other commands. This is
an exception to the separate Sign in click; an agent's Add still requires
owner approval.

Names Pons adds are letters, digits, `_` and `-` (up to 64, never starting
with `-`); other actions take only names the CLIs list. URLs are `https://`,
or `http://` to `localhost`, `127.0.0.1` or `[::1]`, with no user or
password. A local-scope server's commands run in its project folder.

**Which server.** A name alone needn't identify a server: Claude Code can
have one name in user scope, in a project's `.mcp.json` and in local scope
for that project. Remove, sign in, cancel and sign out name the server by
client, `scope` and (local and project scope) `project` (`--scope` and
`--project` in the CLI); the desktop sends the clicked row's, and a chat card
the one it names. `ponsd` refuses a request that matches more than one
server, listing where each is, rather than pick one. Since `claude mcp
login|logout NAME` take a name only, and in a folder Claude Code means its
local server first, then the project's, then the user's, signing in to or
out of a server another one of that name hides there is refused too (the
user's runs in the home folder).

**Signing in runs in `ponsd`** (`Request::ConnectorSignIn`), so it outlives
the app and is never inside a chat or agent: the CLI opens the owner's
browser and takes the loopback callback itself (no `--no-browser`). One
sign-in per server and CLI at a time (asking again returns the running
one), up to 10 minutes (`PONS_CONNECTOR_SIGNIN_TIMEOUT_SECS`), cancellable
(`ConnectorSignInCancel`). However the CLI ends, signed in included, its
whole process group (Windows: job) is ended before the end is recorded, so
nothing it started outlives it (on macOS the browser opens through `open`,
outside the group), and the threads reading its output are joined: its
pipes and terminal are read without blocking, so a stream something outside
the group still holds (or keeps writing to) can't keep a reader waiting.
The parent's slave handles close immediately after spawn. Short commands
are ended the same way. Without `ponsd` it's refused. **The sign-in child's output is never kept**: it has the
authorization URL, codes and maybe tokens, so it is read into memory only to
tell how the sign-in ended, in fixed words (the CLI doesn't have that
server, it doesn't sign in with OAuth, couldn't complete sign-in,
timed out, the callback port was in use, couldn't be reached, couldn't
start sign-in, or, when nothing is recognised, "didn't finish"), then dropped: not logged, not in an event, reply or chat.
A terminal/startup failure never claims the owner declined in the browser;
generic "denied" and "cancel" substrings aren't evidence of a browser step.
Errors from the other commands also use fixed words and an exit status: no output
excerpt is safe, since credentials need not have a recognizable shape.
When a sign-in ends, `ponsd` checks that server's status again,
answers its card (below), then records the end and emits a `connector`
event (`event: sign_in`, the sign-in's fixed fields), in that order, so
whoever sees it ended sees the new status.

**Who may do what.** Listing is a read (`pons_connectors`, any chat or
agent). Adding and removing change the owner's CLI config: from the desktop
freely; a chat's or agent's `pons_connector_add`/`pons_connector_remove`
asks the owner first in every mode (`ASK_OWNER`, the settings permission),
and `pons connector add|rm` is refused inside runs. Signing in, signing out
and cancelling are the owner's. Like decision answers (L138), each names the
person (`by: human:<name>`): `ponsd` refuses one without it (a missing actor
is never taken for the owner) or with an agent's. Clients refuse them inside
runs (`PONS_CHAT`, `PONS_LANE` or an agent `PONS_ACTOR`, the check secret
fills and decision answers make) and for agent actors before anything is
sent; the desktop names the signed-in user and sends them only on a click
(`confirmHuman`), and `pons connector` names `$PONS_ACTOR` or the user in
the terminal. A same-user program can still claim to be a person: that
boundary is L130's. All of it is refused over remote access (the browser
that opens is the host's).

**Agents ask; the owner signs in** (`chat::connector_requests`, like secret
requests). `pons_connector_signin` (CLI: `pons connector ask NAME --reason
…`) names a server one of the CLIs has (and optionally which CLIs) and why;
it starts nothing and opens no browser. The chat (a main chat, General or
a lane's agent chat) gets a `connector_sign_in` entry, shown as a card, and
the request is kept in `~/.pons/connector-requests.json` (name, CLIs,
reason, chat, status, the sign-ins made for it; open for 24 hours, 10 open
per chat, asking again for the same server returns the open one). The
card's Sign in (per CLI) starts the sign-in with the request's id, checked
open and for that server and CLI. The request and card name, per CLI, the
server it means in the chat's project when asked (`servers`: client, scope,
project; local first, then the project's, then the user's), and signing in to
another server by that name doesn't answer it; Dismiss declines it (`ChatConnectorDecline`,
a person only). Each finished sign-in is recorded on the request and the
chat is told in fixed words (a Pons event `connector` in a main chat or
General, which `ponsd` wakes; a message in a lane chat); a failed one leaves
the card open. The request closes as signed in once every CLI it names is.
It grants the chat nothing: the sign-in is the owner's CLIs'. A card for a
chat on another computer says to sign in there.

**The app.** Shared assets › Connectors: servers grouped by name, scope,
project and address (different addresses never share a row), with their place
(your config, one project, a project's `.mcp.json`, claude.ai or a plugin)
and address, and a line per CLI with its status and Sign in / Sign in again
/ Sign out / Cancel; Remove (user and local scope) and Add by URL (name
suggested from the host, both installed CLIs by default). The page polls
every 2 s while a sign-in waits for the browser; open chat cards also poll
so returning to a chat finds a sign-in already running. The page checks
statuses once by itself when they were never checked. The phone doesn't show the cards
yet.

What this doesn't do: it trusts what the CLIs print about status; the
Claude Code session already running when a sign-in finishes may need its
MCP servers reconnected; and Pons's own chats run Claude Code with
`--strict-mcp-config`, so they get these servers' tools only through what
their own config gives them.

## Git accounts (#97)

Several GitHub identities at once, one per repo, without touching the
person's global git or gh config: e.g. Pons as `sw-aron` and work repos as
a work login, from one Pons.

**Store.** `~/.pons/accounts.toml` (`$PONS_HOME`) holds the non-secret
fields, one `[[account]]` per id: `id` (`[a-z0-9._-]`, `system` reserved),
`label`, commit `name` and `email`, GitHub `login` and `host` (default
`github.com`), optional `ssh_key`, `has_token`, `created_at`; plus
`default` (an account id) and `oauth_client_id`. The token lives in the OS
keychain through the secrets broker's backend (keychain account
`pons-account.<id>`, so it never shows up as a brokered secret), never in a
file or a reply. The first account added becomes the default; removing an
account deletes its token.

**Per-repo assignment.** `account = "<id>"` in the repo's
`.pons/config.toml`, which is per checkout and never committed (the
registry would also work, but the engine already reads this file, and
`.pons/` moves with the checkout). Unset means the default account;
`account = "system"`, or no default, means the repo's own git/gh setup exactly
as before accounts existed: the identity git itself would use in that repo
(see Commit identity below). `pons account use` goes through `Request::Account`
so the daemon's open repo picks it up at once.

**What uses it.**
- Commits: the engine builds jj's user settings from the account's name and
  email, so lane commits and landings are authored and committed as the
  account (switching reloads them). Pons provenance trailers still say
  which agent and model made a change.
- **Commit identity (#179).** Without an account in effect, the identity
  is what git would use in the repo: `git -C <root> config --list
  --show-origin --show-scope -z`, last `user.name`/`user.email` wins, so
  the repo's `.git/config`, `includeIf` files, global and system config
  all count (ponsd used to run `git config --get` in its own directory, so
  every repo got the global identity). Neither set: `Pons
  <pons@localhost>`. The engine keeps the answer with a stamp (mtime and
  size) of every file it depends on: `~/.pons/accounts.toml`, each config
  file git reported, plus `.git/config`, `.git/config.worktree`,
  `$GIT_CONFIG_GLOBAL` or `~/.gitconfig` and `$XDG_CONFIG_HOME/git/config`
  even when missing. Every workspace load (so every operation) and
  checkpoint commit stats those files and re-reads only when one changed,
  so an edited gitconfig or a new default account applies to the next
  operation without restarting ponsd. `pons account show`/`pons_account_show`
  (and the app's account menu) report it as `identity`: `name`, `email`,
  `source` (`account`, `repo-config`, `global-config`, `system-config`,
  `command`, `fallback`) and `origin` (the account id, or the config file
  the email came from).
- `git fetch`/`git push` (trunk push, PR branch push, branch delete):
  `git -c credential.helper= -c credential.helper='!f() {…}; f' …`, the
  first clearing helpers from global/system config, the second answering
  `get` for the account's host only from `PONS_GIT_HOST`,
  `PONS_GIT_USERNAME`, `PONS_GIT_TOKEN` in the child's environment, with
  `GIT_TERMINAL_PROMPT=0`. With `ssh_key`, `GIT_SSH_COMMAND="ssh -i <key>
  -o IdentitiesOnly=yes"`. Nothing is written to any git config.
- `gh` (publish, issue sync): `GH_TOKEN` (or `GH_HOST` +
  `GH_ENTERPRISE_TOKEN` on other hosts) in the child's environment.
- Token text is redacted (`[redacted]`) from every git and gh error Pons
  passes on.
- When the Pons GitHub App covers the repo, a short-lived installation
  token replaces the account's token for git and gh (see [Pons GitHub
  App](#pons-github-app-135)); the account still signs commits, and still
  opens and merges publish's pull requests (`Credentials::author_for_root`,
  L105).

**Sign-in.** GitHub's device flow (`POST /login/device/code`, then
`/login/oauth/access_token` every `interval` s; scopes `repo workflow
read:org user:email`), then `GET /user` (and `/user/emails`, else the
noreply address) for login, name and email. GitHub's device code stays in
the signing-in process; callers get a `login_id`, so an agent never holds
anything it could exchange for a token. Pons ships **no OAuth client id**
yet: borrowing the GitHub CLI's public one would show "GitHub CLI" on the
consent screen and impersonate another app. Until an owner registers a
Pons OAuth app (then `DEFAULT_CLIENT_ID` in `pons_core::accounts`), device
sign-in needs `--client-id` (saved with `--save-client-id`),
`oauth_client_id`, or `$PONS_GITHUB_CLIENT_ID`. The other ways in:
`pons account import-gh [<user>]` copies a login gh already has (`gh auth
token --hostname <host> --user <user>`; `--list` reads `gh auth status`),
and `pons account add --token-stdin` takes a classic or fine-grained token.
All GitHub HTTP goes through a small `Http` trait (ureq in production), so
tests fake it and never touch the network.

**Safety.** Before a push (trunk or PR branch) to a GitHub remote on the
account's host, Pons asks `GET /repos/<owner>/<repo>` with the account's
token: `permissions.push == false`, a 404/403 (can't see it) or a 401
(token rejected) is an error naming the account and what to do, instead of
git's 403. Answers are cached for 5 minutes per account and repo; network
trouble lets git try. Agents and MCP see which account a repo uses
(`pons_account_show`, `account` and `account_login` on repo listings) but
no command or tool returns a token, and `pons_account_add` takes a token
only from the server's environment.

**Remote access.** Ops `accounts` (read), `account_default` and
`account_remove` (`secrets`, owner); assigning a repo's account is the
`Account` request (`settings`, owner) and reading it is a read. Adding or
signing in accounts is host-only.

**Desktop.** Settings › Git accounts lists accounts (default chip, "Make
default", Remove with a confirmation), and adds them by "Sign in with
GitHub" (the device code in a dialog, polled until done), "Import from gh"
(gh's logins as buttons) or "Paste a token". The repo's right-click menu
(sidebar and header) has "Git account ▸", a picker for the default, each
account or the global setup; the sidebar's "remote" tag shows `· @login`,
and the repo view has an account chip next to the remote chip that opens
the same picker.

## Pons GitHub App (#135)

An app of the owner's own, created from Pons in one click, so Pons works on
GitHub with short-lived tokens limited to chosen repos instead of a personal
token: comments come from the Pons bot (pull requests don't: publish opens
and merges them as the repo's git account, L105), and Pons check results land
on commits as check runs branch protection can require. Optional: without
it, everything uses git accounts as before.

**Creation (manifest flow).** `pons github-app create [--org <org>]
[--name] [--webhook-url]` or Settings › GitHub App › Create app.
`pons_core::github_app::setup_start` binds a loopback listener on a random
port (15 minutes, one setup) and returns `http://127.0.0.1:<port>/start?k=<nonce>`,
which Pons opens in the browser. That page auto-submits a form POSTing the
manifest to `https://github.com/settings/apps/new?state=<random>` (or
`/organizations/<org>/settings/apps/new`): name `Pons <6 random hex>`
(unique on GitHub, nothing about the machine; editable there), private, `redirect_url` = the listener's `/callback`, permissions contents,
issues, pull requests and checks read/write, metadata and actions read,
events `issues`, `issue_comment`, `pull_request`, `check_run`,
`check_suite`, `push`, and a webhook URL (the one given, else the
placeholder `https://pons.invalid/v1/github/webhook`, whose deliveries
just fail until a real one is set). The owner presses **Create GitHub
App**; GitHub redirects to `/callback?code&state`; a wrong `state` is
refused; the code is traded at `POST /app-manifests/{code}/conversions`.
Callers poll `setup_poll(setup_id)` (`pending|done|failed|expired`) in
the same process.

**Storage.** `~/.pons/github-app.toml`: id, slug, name, host, `owner_login`,
`owner_id`, `owner_type` (`User`/`Organization`, from the conversion reply,
never from events), html URL, client id, `webhook_url`, `trusted`
(`[{id, login}]`), `poll_secs`. The private key, webhook secret and client
secret go to the keychain through the broker's backend as
`pons-github-app.private-key` (split into `.0`, `.1`… parts of 1000 bytes
for `security -i`), `.webhook-secret`, `.client-secret`: outside the
broker's metadata, so never listed, granted or injected. No command, Tauri
command, op or MCP tool returns them; status shows booleans. Removing
(`pons github-app remove`, the card's Remove after a confirmation) deletes
the file and the keychain items and returns the app's GitHub settings page,
where the owner deletes the app itself (GitHub has no API for that).

**Install and detect.** The install page is
`https://github.com/apps/<slug>/installations/new`. `pons github-app
installations` signs an app JWT (RS256 with `ring`, `iat` now−60 s, `exp`
+9 min, `iss` the app id; PKCS#1 or PKCS#8 keys) for `GET
/app/installations`, mints a token per installation for `GET
/installation/repositories`, and maps registered repos to installations by
their GitHub remote (`owner/name` on the app's host). An existing
installation shows up the same way (the organization path later).

**Tokens.** `Credentials::for_root` and the engine's `credentials()` (so
every fetch, push, PR push, branch delete and `gh` call: publish, issue
sync, comments) first ask `github_app::token_for_remote`: when the app is
set up and `GET /repos/{owner}/{repo}/installation` (app JWT, cached 5
minutes, negative answers too) finds an installation, Pons mints `POST
/app/installations/{id}/access_tokens` with `repositories: [<repo>]` (one
repo per token) and caches it per process until 5 minutes before
`expires_at`. Git then authenticates as `x-access-token` with it through
the same per-invocation credential helper; `gh` gets it as `GH_TOKEN`.
The account still sets commit author and committer; the push-permission
check is skipped (the installation has contents: write). Any failure
(offline, not installed, another host) falls back to the account's token.
The exception is authorship: `gh pr create` and `gh pr merge` in `pons
publish` use `Credentials::author_for_root` (the account's token, or gh's
own login), never the installation token, because GitHub credits the
squash commit to the PR's author (L105).
Tokens never reach agents, MCP replies, logs or the phone: they live only
in the child process's environment and are redacted from errors. Under the
test kit the real HTTP client refuses anything but loopback, so no test
reaches GitHub.

**Check runs.** After a trunk push or a PR-branch push, when the app covers
the remote, Pons posts the results recorded for the pushed commit (same
tree and parent as the tested lane change) as check runs: one per device,
named `pons test (<device>)` (`$PONS_DEVICE_NAME`, else the macOS computer
name, else the host name), `success` if every check passed, the checks as
the summary and their output tails as the text, `external_id`
`pons:<lane>`. Only pushed commits can carry a check run, so unpushed lane
checks aren't posted. `CheckReport {name, status, summary, output, device,
lane}` is the poster's input; checks run on other devices (#134) map their
results to it with their device name and get their own check run.
`pons github-app post-checks [--commit]` (MCP `pons_github_app_post_checks`,
request `CheckRunsPost`, publish permission) reposts. The outcome of the
last post is kept in `~/.pons/github-app-state.json` with the last webhook
and poll, shown by status.

**Events.** `POST /v1/github/webhook` on ponsd's remote listener needs no
device token: it answers 404 without an app, 401 unless
`X-Hub-Signature-256` is the body's HMAC-SHA256 with the webhook secret
(constant-time), then 202 with what it did. `classify_event` decides:
- `issues`, `issue_comment` (anyone's): sync that repo's issues, as data
  only; at most one sync per repo per 30 s, one more after a burst.
- `check_run` `rerequested`: re-run only when the sender's numeric id is the
  owner (a `User` app) or on `trusted`, the check run is this app's, no PR
  it belongs to has its head in another repo, and `external_id` names a
  lane. ponsd then re-tests that local lane only if its current change has
  exactly the commit's tree (it never runs code fetched from GitHub), and
  posts the results on the commit.
- pull requests (forks named as such), pushes, check suites and anything
  else: ignored.

When no verified delivery has come in 30 minutes, ponsd polls instead:
every `poll_secs` (default 300) it syncs issues of registered repos the app
covers. Nothing runs without an app.

**Only the owner drives Pons** (the repo is public). Signature first, then
the sender's numeric id against the stored owner id and the allowlist
(empty by default; never by login, which can be renamed and reused). Anyone
else's events never start agents, run checks or post check runs; they are
at most synced as data, and issue sync doesn't wake the main chat. Fork PRs
never run checks. An organization-owned app trusts nobody until the owner
adds their own login (`pons github-app trust <login>`, which stores the
user's id from `GET /users/<login>`; `untrust` removes it).

**Exposing the webhook (optional).** Polling needs nothing. For instant
events give GitHub a public `https://…/v1/github/webhook` that reaches
ponsd, then `pons github-app webhook <url>` (or the card's Events row),
which sets it with `PATCH /app/hook/config` (`--off` goes back to the
placeholder):
- *Tailscale Funnel*, publishing only that path: `tailscale funnel --bg
  --set-path /v1/github/webhook http://<ponsd's address>/v1/github/webhook`
  (the address `pons remote status` shows, e.g. `127.0.0.1:7878` in listen
  mode); the URL is `https://<mac>.<tailnet>.ts.net/v1/github/webhook`.
- *Cloud host*: its public URL, with the webhook path exempt from
  Cloudflare Access (an Access bypass policy for `/v1/github/webhook`;
  ponsd checks the signature instead).

**Surfaces.** CLI `pons github-app status|installations|create|install|
remove|webhook|trust|untrust|post-checks`. MCP (no secrets, nothing that
creates or removes): `pons_github_app_status`,
`pons_github_app_installations`, `pons_github_app_post_checks`; create,
install, remove, webhook and trust are owner actions on the host with no
tool. Remote ops `github_app_status`, `github_app_installations` (read);
the phone shows status read-only in Settings. Desktop: Settings › GitHub App
(Create app / Install on repos / Remove, installations and covered repos
with Re-check, Events, who can re-run checks, recent activity, and the
setup steps). Browser preview: `?githubapp=none|installed|org`.

**Owner setup** (the exact clicks):
1. Pons › Settings › GitHub App › **Create app** › **Open GitHub** (sign in
   to GitHub if asked; for an organization, type its name first).
2. On GitHub: keep or edit the name, press **Create GitHub App**. The tab
   says "Created …"; go back to Pons.
3. Pons: **Install on repos** › on GitHub choose **Only select
   repositories**, pick the repos, press **Install**.
4. Pons: **Re-check**; the repos say "covered". For an organization's app,
   also add your GitHub login under "Who can re-run checks".
5. Optional: expose the webhook (above) and paste the URL under Events;
   otherwise Pons polls.

## Semantic why (M5)

`pons ask "<question>" [--lane L] [--agent claude|codex] [--model M]`
answers a question about the code from Pons's history, in the caller's
process:

1. Keywords: identifier-like words from the question (snake_case and digits
   first, stopwords dropped, at most 8).
2. Candidate files: `git grep` over the lane's (or trunk's) commit for each
   keyword, plus path and file-name matches; the top 5, each with its best
   lines and a numbered excerpt (4 KB at most).
3. For the best two lines of each file, `why`: change id, intent, actor,
   thread, checks. Merged per change with where it shows up.
4. The 10 most recent landings with their intents (and cost).
5. A headless, read-only agent gets the question and that context as JSON:
   `claude -p --output-format json --permission-mode plan --disallowedTools
   Edit,Write,MultiEdit,NotebookEdit`, or `codex exec --ephemeral --sandbox read-only
   --json`. It runs in the lane or main checkout so it can read files, with a
   10-minute limit.

The result has `answer`, `cited_change_ids` (context changes whose id the
answer mentions), `cited_lanes`, `usage` (what the answer cost) and the
`context`. `--context-only` skips the agent and returns just the context. Tests
use it, and agents calling over MCP may prefer it since they can reason over
the context themselves. Asks aren't lane work, so their cost isn't recorded in
`agent_runs`.

## Shared assets library (M6)

One personal library of MCP servers, skills, agent definitions and rules,
bundled into profiles, that repos inherit with per-repo overrides, so
setting up a repo for Claude Code and Codex is one command
(`pons assets apply --inherit profile:rust`). Code: `crates/pons-core/src/library.rs`.

**Library.** `~/.pons/library/` (`$PONS_HOME/library/`), a plain directory
(keep it in git yourself if you like):

```text
mcp/<name>.toml          command/args/env, or url/type/headers
skills/<name>/SKILL.md   plus the skill's other files (executable bits kept)
agents/<name>.md         Claude Code subagent definitions
rules/<name>.md          instructions, inserted into AGENTS.md
profiles/<name>.toml     description + include = ["mcp:github", "profile:base", ...]
```

Assets are named `kind:name` (`mcp`, `skill`, `agent`, `rule`, `profile`).
Profiles may include profiles; cycles and references to missing assets are
refused when a profile is saved, and reported when a repo resolves.

**Secrets are references.** Library files never hold a secret value, only
`pons-secret:NAME`, which the secrets broker resolves. `pons library add mcp`
turns `${NAME}` (and `$NAME`, `${NAME:-default}`) into references, replaces a
literal env value whose key or value looks secret with `pons-secret:<KEY>`, a
literal auth-like header with `pons-secret:<SERVER>_TOKEN` or
`<SERVER>_<HEADER>` (keeping a `Bearer ` scheme), and refuses a secret-looking
argument or a URL with credentials. Each import reports the names to store
with `pons secret set`. Codex sources' `env_vars`, `env_http_headers` and
`bearer_token_env_var` import as references too.

**Importing** (`pons library add <kind> <name> --from <path> [--entry E]`):
MCP servers from a `.mcp.json`, `~/.claude.json` (also project-scoped
entries) or Codex `config.toml`, or a repo holding `.mcp.json` /
`.codex/config.toml`; skills from a skill directory or a repo
(`.claude/skills`, `.agents/skills`, `.codex/skills`); agents from a `.md`
file or a repo (`.claude/agents`); rules from a markdown file or a repo's
`AGENTS.md` (else `CLAUDE.md`), whole or one section (`--entry <heading>`:
the heading through the next heading of the same or a higher level), minus
any Pons rules block. `--entry` also names the server, skill or agent when it
differs from the library name. An existing asset needs `--force`.

**Per repo.** `.pons/assets.toml`, untracked like the rest of `.pons/`: the
library is personal, so what a repo inherits from it is too. What the team
shares is the materialized files, which are ordinary tracked files.

```toml
inherit = ["profile:rust", "mcp:github", "skill:deploy"]
tools = ["claude"]            # optional default for apply (else both)

[override."mcp:db"]
disabled = true               # leave out, even when a profile brings it

[override."mcp:github"]
args = ["-y", "@modelcontextprotocol/server-github", "--read-only"]
env = { GITHUB_HOST = "github.example.com", OLD = "" }   # merged; "" removes
```

Overrides can replace an MCP server's `command`, `args` or `url` and merge
`env` and `headers`; `disabled` works for every kind. `pons assets inherit`
edits the file (`--remove`, `--disable`, `--enable`).

**Apply** (`pons assets apply [--tool claude|codex|all] [--dry-run] [--force]
[--inherit <ref>]...`) writes:

- Claude Code: servers into `.mcp.json` `mcpServers`, merged with the user's
  own entries (compared as JSON, so formatting-only differences are no
  change); skills into `.claude/skills/<name>/`; agents into
  `.claude/agents/<name>.md`.
- Codex: servers into `.codex/config.toml` between `# pons:mcp begin` / `#
  pons:mcp end` at the end of the file (the rest is left as written).
  Codex reads a project's `.codex/config.toml` for trusted projects; where it
  doesn't, add servers at user level with `codex mcp add`. Skills go into
  `.agents/skills/<name>/`. Codex has no agent definitions.
- Rules: into `AGENTS.md` between `<!-- pons:rules begin -->` and `<!--
  pons:rules end -->` (appended when missing, removed when no rules are
  inherited); text outside the markers is never touched. For Claude Code,
  the same block goes into `CLAUDE.md` when it exists and doesn't mention
  `AGENTS.md`, and a missing `CLAUDE.md` is created as `@AGENTS.md`.

`--tool` defaults to the repo's `tools`, else what the last apply used, else
both. `.pons/assets-applied.json` records the MCP servers and files Pons
wrote (with hashes), so a later apply removes what is no longer inherited
(files only when unedited; edited ones are kept with a warning) and never
touches the user's own entries. A user's own same-named server, skill or agent
file that differs is a conflict, left alone unless `--force`; identical ones
are adopted. Files Pons manages are Pons's: hand edits to them are drift and
the next apply restores them. Apply is idempotent (a second run reports no
changes), and `--dry-run` returns every change with a line diff without
writing anything (`--inherit` is then previewed, not saved).

**Secrets at materialization.** Values are never written. In `.mcp.json` a
reference becomes `${NAME}`, which Claude Code expands from its environment
(in `command`, `args`, `env`, `url` and `headers`). Codex doesn't expand
variables, so a reference must be a whole env value under its own name
(`env_vars = ["NAME"]`), a whole header (`env_http_headers`) or a bearer
token (`bearer_token_env_var`); a server that needs anything else is skipped
for Codex with a warning. The value then comes from the agent's environment:
agents Pons starts get their granted secrets injected by the broker; for an
agent you start yourself, run it under `pons secret run -- claude`. The
result lists `secret_refs` and `missing_secrets` (referenced names the
broker has no secret for in this repo, from its metadata only; the keychain
isn't touched). A
wrapper command (`pons secret run -- <server>`) was rejected because it would
make every server depend on Pons being installed and on the broker's grant
rules for the server process rather than the agent.

**Drift.** `pons assets drift` checks every registered repo that has
`.pons/assets.toml` or was applied before: `drifted` when apply would change
a file or hits a conflict, or when the inheritance no longer resolves (an
asset left the library: `error`). Nothing is written.

**Inventory.** `pons assets` adds a `library` field to each MCP server,
skill and agent it finds: `same`, `differs` or `missing` (null for other
kinds). MCP servers are compared after the same secret normalization as
import (description and the default `http` type ignored), skills by all
their files, agents byte for byte.

## Agent orchestration (beyond Pons)

The long-term goal is a personal agent app, an equivalent of T3 Code, with
Pons as its source-control layer. Its orchestration follows the `workflow`
skill in `flowform-monorepo`: an orchestrator (Opus) triages work, splits it
into independent units (each with its own definition of done, owned files and
verification), and delegates to managers and workers on GPT and Claude models
by tier (orchestrator → managers → workers, never deeper).

Pons supplies what that needs:

- one lane per unit instead of hand-made worktrees
- landing that serializes results from parallel workers
- provenance recording which model did each unit, and in which thread
- testing agents as independent reviewers

## Lane previews (M7)

`pons preview start <lane>` runs the lane's dev server in the lane
directory on its own port, waits until it answers and prints the URL
(`http://localhost:<port>/`), so a change can be tried before it lands.

**Command.** `--cmd`, else `[preview] run` in the **lane's** `pons.toml`,
else detected from the lane's `package.json`: its `dev` script, run with the
package manager its lockfile names (`npm`, `pnpm`, `yarn`, `bun`); Vite
ignores `$PORT`, so a `dev` script that mentions `vite` gets
`--port $PORT --strictPort`. Nothing configured or detected is an error that
says how to configure it. `pons preview status <lane>` (and the app) shows
what would run and where it came from (`plan`: `command`, `source`,
`port_env`, `ready_path`) before anything starts.

```toml
[preview]
run = "npm run dev -- --port $PORT"   # sh -c, in the lane directory
port_env = "PORT"                     # default
ready_path = "/"                      # wait for HTTP 2xx/3xx (default: port open)
timeout_secs = 60                     # default
env = { NODE_ENV = "development" }
```

The lane's copy counts, not trunk's (unlike checks): a preview runs the
lane's code anyway, and a lane may be the one changing how previews run.

**Ports.** A hash of repo and lane picks where to start looking in
4300-4999; the first port that isn't held by another preview, doesn't answer
on `127.0.0.1` or `::1` and can be bound is used. A restarted preview keeps
its previous port when it's free, so a lane's URL is stable in practice. The
port is in `$PORT` (or `port_env`) and `$PONS_PREVIEW_PORT`; `PONS_LANE` and
`PONS_PREVIEW=1` are set too.

**Readiness.** Every 200 ms until the timeout: the port accepts a connection
on IPv4 or IPv6 loopback (dev servers bound to `localhost` may listen on only
one), or with `ready_path`, a `GET` there answers 2xx/3xx. A server that
exits first fails the start with its exit code and the end of its output; one
that isn't ready in time is stopped and the error says to check that the
command uses the port variable.

**Processes and state.** Like agent runs: an `sh` wrapper in its own process
group (not a child of the CLI, app or daemon, so it outlives whoever started
it) runs the command and writes `<key>.exit` when it ends. State is
`~/.pons/previews/<key>.json` (repo, lane, command, source, port, url, pid,
log, started_at, ready, secrets), output goes to `<key>.log` (0600). `list`
and `status` work out `running` from the exit file and the pid, so a server
that died (or was killed) shows as not running, with its exit code when the
wrapper recorded one. One preview per lane; starting a second one while it
runs is refused. `stop` sends TERM to the process group, then KILL after 3 s.
**Removing a lane stops its preview** and deletes its files (landing doesn't
close lanes, so `pons lane rm`, also through `pons set rm`, is the hook).

**Secrets.** A preview isn't an agent: it gets the names trunk's `pons.toml`
lists in `[secrets] needs` (as command checks do) plus secrets granted to
`lane:<name>`. Their values are redacted from `pons preview logs`, and
rotating or removing a secret scrubs preview logs like agent logs.

**Remote.** `/v1/op/previews|preview_status|preview_logs` are reads,
`preview_start` needs `land` (maintainer: it runs the lane's code, or any
`command`, in a shell, like checks), `preview_stop` needs `write`.
Previews listen on the host's loopback, so the URL is for the host: remote
clients can start, stop and tail them, but reaching the page from another
device needs a tunnel (TODO, along with preview ops in
`packages/pons-client` and the phone app).

**App.** The lane view has a Preview card: start (with the planned command
shown, or another command), stop, open in the browser (`open_url`,
http/https only), state and the last 16 KB of logs. The repo view shows the
previews running in it as links.

## Copy-on-write lanes (M4)

A new lane is a clone of the main checkout, not a fresh checkout:

1. Clone every top-level entry except `.git`, `.jj`, `.pons`, folders listed in
   `lane_clone_skip`, and any folder containing the lanes directory. macOS uses
   one `clonefile(2)` per entry (APFS clones whole directory trees); Linux uses
   the `FICLONE` ioctl per file (btrfs, XFS, bcachefs). Timestamps are kept.
2. Copy the main checkout's jj stat cache (`.jj/working_copy/tree_state`, which
   records each file's size and mtime), so the lane believes it has the main
   checkout's tree as of its last snapshot.
3. Check out trunk: jj rewrites only what differs, which is the main
   checkout's own unlanded edits.
4. Snapshot the lane. Any file whose size or mtime doesn't match the cache
   (edited in the main checkout since its last snapshot, or during the clone)
   is hashed, shows up as a difference, and trunk's version is checked out
   again. This step is what makes the clone safe, so it is never skipped.
5. Give the lane's git index stat data (see below).

The main checkout is not snapshotted first. Where its stat cache is stale,
step 4 hashes those files, which is the same work a snapshot would do, minus
one full stat walk. `pons init` fills the cache once (jj otherwise records an
existing checkout without stat data, so the first snapshot hashes every file),
and every later snapshot, the daemon's included, keeps it fresh.

jj writes a worktree's git index from trunk's tree with no stat data, so the
first `git status` in a new lane used to hash every file (14 s on the kernel).
Step 5 copies each file's stat data into the index when jj's stat cache vouches
for it: the cache has the path, the file still has the cached size and mtime,
the kind matches, and the path isn't one where step 4 found a difference.
Anything else is left for git to check by content, so this can only skip work,
never hide a change. It runs after a full checkout too.

`PONS_TIMING=1` prints each phase of `lane new` in milliseconds to stderr:
`adopt`, `load repo`, `git worktree`, `workspace init`, `lane change`, `git
index write` (jj writing the lane's index from trunk's tree), `commit op`,
then `clone` (the attempt) and `tree_state copy`, `check out`, `verify
snapshot`, `save wc`, or, where the file system can't clone, `clone refused`
(clearing up) and `full check out`, `index fill` (the git index stat
data), `lane files` (the `.jj` ignore, the private folder, the pointer back
to the main checkout), `metadata` and `view`. A scoped lane prints a second
line, `lane new scoped` (`exclusive check`, `lane new`, `scope permissions`,
`view`), and a request through the API a third, `lane new request` (`disk
guard`, `lane`).

### What a lane costs (`pons lane cost`)

`pons lane cost [<lane>] [--json]` (MCP `pons_lane_cost`) measures one lane,
or every lane with none named, and adds them up. It reads only and takes no
lock. Per lane:

- **`total`**: files, folders and symbolic links in the lane folder (not
  its `.git` file or `.jj` folder; the private folder counts), the bytes of
  data in the files, and the blocks allocated to them (`allocated_bytes`,
  `st_blocks`; absent on Windows).
- **`build_output`**: the part of `total` that the repo's cleanup rules
  (`pons lane-cleanup`) name where git ignores it, the same planner `pons
  lane clean` uses, with its paths. Where the lane folder fails cleanup's
  checks (on Windows, for now) `build_output_unknown` says why.
- **`tree_state_bytes`** (jj's stat cache) and **`git_index_bytes`** (the
  lane's index in `.git/worktrees/<lane>/`).
- **`blocks_shared`**: clones share blocks, so allocated sizes (what `du`
  adds up) overstate a cloned lane. `measured`: the file system said how much
  of each file no other file shares (APFS's private size,
  `ATTR_CMNEXT_PRIVATESIZE`), added up as `private_bytes`, about what
  removing the lane frees (data just written may not count until the file
  system writes it out, a few seconds later). `none`: no clones on this file system (ext4,
  HFS+, Windows, where Pons doesn't clone), so allocated is real. `unknown`:
  clones may share blocks and the file system doesn't say how many (btrfs,
  XFS, ...), so allocated is an upper bound; compare free space before and
  after making a lane (`scripts/bench.sh` does).

A file with several names (hard links; cargo makes them in `target/`)
counts once per name in the counts and data bytes but its blocks once, and
its private blocks only where every name is in the lane (for
`build_output`, in build output): a name elsewhere keeps them. A size that
couldn't be read for some file, or some lane, is left out of the sum
(absent), not counted as zero; with every lane, `incomplete` says the totals
miss a lane that couldn't be measured, unreadable entries or build output
that couldn't be told apart.

None of these count the file system's own records for each file and folder
(inodes, extent maps), which is all an unchanged clone costs; the counts
stand for them. Mounts inside a lane aren't entered (`other_filesystems`).
In `ponsd` the walk runs on a thread of its own, not the repo's.
`PONS_TIMING=1` prints `lane cost` phases (the build output plan, the walk).
What the measurements showed, and what they mean for sparse lanes and a seed
checkout: [docs/design/lighter-lanes.md](design/lighter-lanes.md) ›
Measurements (stage A).

Ignored files (`node_modules`, `target/`, other build output) are cloned too, so
a new lane starts with whatever the main checkout has built, at no disk cost;
once the lane is finished its build output is deleted (see "Build output
cleanup and private notes" below). That's safe because the files come from the
same tree the build came from. When the main checkout isn't built (work
happens in lanes), the opt-in build cache seeds new lanes from the last
finished one instead (see "Shared build cache"). `.pons-private/` is never
cloned. Filesystems without reflinks (ext4, tmpfs, network mounts) fall
back to a normal checkout. `pons lane-clone on|off [--skip a,b]` changes the
setting; `PONS_COW=off` overrides it for one process.

### Build output cleanup and private notes

Cloned build output doesn't stay shared: a build in a lane rewrites most of
it (Cargo's `target/` mostly rebuilds per lane), and lanes stay on disk after
landing, so each one can grow by 15 to 50 GB. Pons deletes a lane's build
output once the lane is finished:

- **When.** After a landing that leaves nothing unlanded, and by hand
  with `pons lane clean <lane>` or `pons lane clean --finished` (`--dry-run`
  lists each folder and its size and changes nothing at all: no move, no
  trash emptied, nothing recorded). A landing only queues the lane: the
  checks, the walk and the deletion run on a background thread with their
  own repo handle, one automatic cleanup at a time, so neither the landing
  nor `ponsd`'s repo thread waits for them. Automatic cleanup is internal,
  never a request; `lane_clean` requests always mean what they say. `ponsd` also sweeps
  every 5 minutes (`PONS_LANE_CLEAN_INTERVAL_MS`) for lanes that were busy
  when they landed: an agent that lands its own lane is still running then.
  A lane is only walked again once its change moves on (the change it was
  cleaned at is kept in `.pons/cleaned/<lane>`). Removing a lane deletes its
  whole working copy, build output included, as before.
- **Never.** A lane with unlanded work (files in its change, or commits under
  it that aren't on trunk), conflicts, an agent running or queued, follow-ups
  waiting in its chat, or a running preview; the main checkout, or a lane
  that contains it; a lane folder that isn't a real folder directly in the
  repo's lanes folder (links resolved) or isn't the owner's. `--finished` and the automatic paths only take lanes
  that landed; by name, a lane that never landed but has nothing unlanded is
  allowed.
- **What.** Only what a build tool itself creates inside its folder, never
  the folder: anything else kept there (notes, reports) stays. The repo's
  list (`lane_clean` in `.pons/config.toml`) holds `<folder>/<entry>`
  rules. The folder name matches at any depth; the entry (one or more
  segments, `*` and `?` within a name) is what goes; a final `[file]` keeps
  only folders that contain `file`. A rule with no entry is refused, so no
  list can delete `target/` itself. The default:
  - Cargo: `target/debug`, `target/release`, `target/*-*/debug`,
    `target/*-*/release` (per target triple), `target/*/incremental`,
    `target/doc`, `target/tmp`, `target/package`, `target/.rustc_info.json`,
    `target/.future-incompat-report.json`, `target/CACHEDIR.TAG`;
  - npm, pnpm, yarn: `node_modules/*[package.json]` (installed packages),
    `node_modules/@*`, `.bin`, `.pnpm`, `.cache`, `.vite`,
    `.package-lock.json`, `.modules.yaml`, `.yarn-state.yml`,
    `.yarn-integrity`;
  - Next.js: `.next/` `cache`, `server`, `static`, `standalone`, `types`,
    `trace`, `BUILD_ID`, `*-manifest.json`, `package.json`;
  - SvelteKit: `.svelte-kit/` `generated`, `output`, `types`,
    `ambient.d.ts`, `non-ambient.d.ts`, `tsconfig.json`;
  - Turborepo: `.turbo/` `cache`, `cookies`, `daemon`;
  - Python: `__pycache__/*.pyc`, `.pytest_cache/` `v`, `CACHEDIR.TAG`,
    `README.md`, `.gitignore`; `.mypy_cache/` `3.*`, `missing_stubs`,
    `CACHEDIR.TAG`, `.gitignore`; `.ruff_cache/` `0.*`, `CACHEDIR.TAG`,
    `.gitignore`.

  Generic output folders (`dist`, `build`, `coverage`, `out`) aren't in the
  default: what's in them is a project's own choice, so Pons can't tell the
  tool's files from anyone else's. A repo can add rules for its own
  layout (e.g. `dist/assets`). Only entries git ignores (`git check-ignore`)
  that hold no tracked files go, so source and tracked files are always
  kept. Paths go to `git check-ignore` as `./<path>`, so none is read as
  pathspec magic, and tracked files come from the whole index (`git
  ls-files`, no pathspecs), compared without case. A rule folder isn't
  searched for nested rule folders. `.git`, `.jj`, `.pons` and the private
  folder are never looked into or taken at any depth, nor a nested
  repository (a folder with its own `.git`): the lane's index says nothing
  about another repository's files. Those names count however a file
  system may spell them: compared with Unicode case folding (`.GIT` and
  `.PONS-PRIVATE` on a case-insensitive file system; APFS also folds `ſ`
  to `s`) and without the characters HFS+ ignores in names. A candidate's
  whole tree is inspected, and one holding any of those names anywhere, or
  crossing into another file system (a mount), stays; results list what
  stayed and why (`left`). On Unix a backslash is an ordinary character in
  a name: a dry run and the real run treat it alike.
- **How.** Check and plan without a lock (stop here for a dry run), then
  take the lane's lock alone (`.pons/locks/<lane>.lock`) and, under it,
  check the lane folder's identity, scan each planned entry again (still
  the same file, still ignored and untracked, and its whole tree still free
  of protected names and mounts: one that gained one stays in the lane,
  reported), and only after that last scan check the lane itself: a fresh
  snapshot (same change, still finished, nothing new), agents, queues, chat
  follow-ups and previews. The moves come right after. It is the lane's
  lock, not only cleanup's: everything that changes a lane (landing,
  unlanding, syncing, undoing or removing it, and recording new work: every
  snapshot of a lane) holds it shared in the engine, rewrites that move
  lanes (adopting git's changes when they move lanes, fetch rebasing trunk
  onto the remote) hold every lane's, in name order, from their snapshots
  through their checkouts (the main checkout alone waits for nothing), and
  so does whatever
  starts work in a lane (an agent, a queued agent or follow-up, a preview)
  while it marks the lane busy. Each waits while a cleanup holds the lane
  (up to two minutes, then fails saying why), so it either happens before
  the last check and shows up in it, or after the moves. A cleanup that
  can't get the lock within 10 seconds leaves the lane for next time. Each
  entry is renamed into `<lanes dir>/.pons-trash/<lane>/` (instant, so a
  lane never holds a half-deleted `node_modules`) relative to folders held
  open: the lane root and the trash folder are opened from `/` one folder
  at a time with `O_NOFOLLOW` (a link anywhere on the path fails it) and
  checked against their identities from planning, then `openat` leads down
  to the entry, whose identity is checked before `renameat`. A rename never
  copies, and one that fails leaves the entry where it is, reported;
  nothing is ever deleted in place. The trash folder must be the owner's
  real folder in the lanes folder. Deleting goes through the same held
  folders: each folder is opened with `openat` and `O_NOFOLLOW`, checked
  against what `fstatat` (`AT_SYMLINK_NOFOLLOW`) just saw (device and
  inode) and to be on the trash's file system, and listed whole before
  anything in it goes (`unlinkat`). So a link is removed rather than
  followed, a mount is never entered, and a folder holding a protected
  name stays as it is, with the folders above it. What deleting keeps is
  reported with its entry (`left`, saying where in the trash it is), never
  as cleaned. `pons lane clean` reports once it has deleted; `ponsd` runs it
  on a thread of its own, so the repo's other requests don't wait. Trash an
  interrupted run leaves is deleted by the next sweep. What a cleanup (by
  hand or automatic) kept is logged and recorded in
  `.pons/cleanup-kept.json`: the latest for each lane and what the sweep
  couldn't empty from the trash, shown by `pons lane-cleanup` (`kept`) and
  the desktop's build output row until it's gone. A lane whose deletion kept
  something isn't marked cleaned, so the sweep tries it again. Run in-process (no
  daemon), a landing waits for its background cleanup before the command
  exits, since nothing would finish it afterwards. Windows has no `openat`,
  so cleanup isn't supported there yet: every lane is skipped, saying so,
  dry runs included.
- **Symlinks** are never followed: the walk doesn't enter them, a symlink is
  never a candidate (not even one named `target`), a folder on the way that
  became a link fails the move, symlinks inside a rule folder (pnpm's
  package links) are left in place, and deleting a folder removes links
  inside it rather than what they point to.
- **Setting.** `pons lane-cleanup [on|off] [--paths a,b] [--reset]`
  (`lane_clean_auto`, on by default, and `lane_clean`; an empty list deletes
  nothing). It's the owner's, like the deploy command: the MCP tool
  `pons_lane_cleanup` is owner-only (refused in chats and agent runs, even
  to look at; `pons lane clean --dry-run` shows what would go), the CLI
  refuses changes from a run the same way (showing is fine), and a remote
  change needs the settings role. The desktop app has "Build output
  cleanup…" in the project menu and "Clean build output…" in the lane menu
  (a dry run, then a confirmation with the size; afterwards it says nothing
  when everything went, and otherwise what was kept and where, and whether
  the lane got busy and was left alone).

**Private notes.** Each lane has `.pons-private/`, made with the lane, for
reports and notes that aren't part of the change. Agents are told to keep
them there instead of `target/` (agents had been keeping private reviews
under `target/`, and a manual cleanup lost them). It's ignored twice: jj's
base ignores always include `/.pons-private/` (so a folder an agent makes by
hand never lands either), and a `.gitignore` of `*` inside it hides it from
git. Cleanup never deletes it, new lanes don't clone it from the main
checkout, and scoped agents may write in it whatever their scope. When a lane
is removed, its private folder (if it has anything besides the `.gitignore`)
moves to `~/.pons/private/<repo id>/<lane>-<unix time>/` first. On another
volume it's copied faithfully (links as links, never what they point to);
anything that can't be read or recreated fails the archive, and then the
lane isn't removed.

### Disk guard

Stage 2 of lane storage: warn and clean before free space gets low, rather
than finding out when a build fails with a full disk. It's per machine and
builds on build output cleanup above: every deletion is that cleanup's,
lane by lane, with its rules, lock and checks (there's no second deletion
path).

- **Where.** The volumes holding `~/.pons/lanes` and each registered
  repo's main checkout and lanes folder, grouped by volume (device number,
  or volume root on Windows). Free space is what this user may still write
  (`statvfs`'s available blocks; `GetDiskFreeSpaceExW` on Windows).
- **When.** `ponsd` checks every 5 minutes (`PONS_DISK_GUARD_INTERVAL_MS`),
  first right after it starts. An agent start checks its repo's volumes
  first (a new lane with an agent, a queued agent that would start now, a
  check or conflict fixer); so does creating a lane, which only starts the
  cleanup in the background and is never refused (a lane is cheap).
  Queued agents that start after another finishes, follow-up messages and
  the main chat aren't new starts and aren't checked.
- **Thresholds.** Two lines per volume, each the smaller of a percentage
  of the volume and a size: warn below 15% or 30 GB, act below 8% or
  15 GB, by default. The smaller one, so a 2 TB volume isn't called low
  with 300 GB free and a 100 GB one isn't left to fill to 15 GB. A part set
  to 0 is left out; both 0 turns that level off. They're per machine, in
  `~/.pons/disk-guard.toml`, and the owner's: `pons disk-guard set`
  (refused from the main chat and agent runs, like `pons lane-cleanup`;
  the MCP tool `pons_disk_guard_set` is owner-only). Acting can't start
  above warning on any volume: while both levels are on, each part the
  warning has needs an action part of the same kind no larger than it
  (`act_gb` > `warn_gb` is refused, and so is `act_percent` 0 with
  `warn_percent` set: 15 GB would be above 15% of a 50 GB volume). A
  hand-edited file isn't checked, so the action line is also capped at the
  warning line when it's worked out.
- **Below the warning line.** A `disk_space` notification once per streak
  (until it's back above), saying how much finished lanes' build output
  would free (stage 1's dry run over every finished lane on that volume),
  and a banner in the desktop app with the same and "Clean now". Nothing is
  deleted.
- **Below the action line.** Finished lanes whose lanes folder is on that
  volume are cleaned, oldest landing first, across repos, after any
  leftover trash, re-measuring after each lane and stopping once free space
  is back above the warning line. Only landed lanes are candidates, and
  stage 1 still refuses, under the lane's lock, any lane with unlanded
  work, conflicts, an agent running or queued, chat follow-ups or a
  preview. Repos with automatic cleanup off (`pons lane-cleanup off`) are
  left alone, their leftover trash included (the setting is read again
  under the cleanup lock before each lane and each trash folder); what
  their finished lanes hold is reported apart
  (`reclaimable_by_hand`). Lanes stage 1 already cleaned at their change
  are walked again (a build after landing keeps the change). The owner is
  told what was freed. One cleaning check runs at a time on a machine (a
  file lock in `~/.pons/locks/`; another waits up to two minutes, then
  only looks).
- **Not enough.** If free space is still below the action line after
  that, the owner is told once ("agent starts are paused"), and agent
  starts are refused with a message saying how much is free, what cleanup
  freed in the last 10 minutes on that volume (and which lanes it left
  alone, and why) and what to do: free some space, or `pons disk-guard override`
  (the owner's; an hour by default, `--minutes N`, `--end`). The app's
  banner has "Start agents anyway (1 hour)"; dismissing the banner lasts
  until space recovers or the level changes. Between the two lines, starts
  go ahead with a warning in the run's `warnings`.
- **Reading it.** `pons disk-guard show` / `pons_disk_guard` (open to
  agents: it changes nothing but the remembered reclaimable figures)
  reports each volume's places, size, free space, lines, level and what
  finished lanes would free (worked out again when older than 10 minutes,
  on volumes below the warning line or with `--reclaimable`), the last
  cleanup, and whether starts are refused or overridden. `pons disk-guard
  clean` / `pons_disk_guard_clean` cleans now on every volume below the
  warning line, the same way.
- **State and notifications.** `~/.pons/disk-guard.json` keeps each
  volume's last level, the remembered reclaimable figures, the last
  cleanup and an inbox of the guard's notifications (the last 20), which
  the app's and `ponsd`'s notification watchers turn into `disk_space`
  notifications, as red-trunk alerts are. Phone pushes carry the title
  (sizes) only.
- **Tests** never read the real disk: `PONS_DISK_FAKE` names a JSON file of
  fake volumes (path prefix, size, free space, and paths whose bytes count
  against it, so deleting build output frees space), read on every
  measurement, with a scratch `PONS_HOME`. The test kit gives every test
  command a roomy one unless the test sets its own, and `pons-api`'s unit
  tests never measure. Only debug builds read it, so in a shipped build a
  run can't fake room to get past a refusal.

### Shared build cache

Stage 4 of lane storage: a new lane shouldn't rebuild everything, without
lanes sharing a mutable target folder. Opt-in per repo, off by default.

**Why not share or copy a target folder.** Cargo decides what's fresh by
file timestamps and sizes. A target folder shared by lanes passes one lane's
build off as another's. A copy is no better: cargo reuses a target folder
that moved to another checkout (on Pons's own workspace a relocated copy
rebuilt one crate of several hundred), and a source file whose content
differs but whose size matches and whose timestamp is older than the build
counts as built. That case is the normal one between lanes, whose files
come from the main checkout with its timestamps, so a copied target folder
gives stale builds. (Seeding from the main checkout, as lane cloning does,
is safe only because the files come with the build.)

**The seed.** When build output cleanup takes a finished lane's Cargo
profile folders (`target/debug`, `target/release`, `target/<triple>/…`,
in any folder that has a `Cargo.lock` beside its `target`) out of the lane,
they're moved into the repo's seed instead of being deleted: one rename from
the lane's trash into `<lanes dir>/.pons-build-cache/seed/`, through the
same held folders cleanup uses, never a copy. The seed records the lane, when
it was kept, each folder's path and size, and the path packages (no
`source`) of the `Cargo.lock` beside it. A seed holds no links: cleanup
allows them inside what it takes (deleting a link is safe), but one in a
seed could lead to another lane's build state or out of the seed, so every
link (and anything else that isn't a plain file or folder) is dropped from
it, through held folders and never followed, and cargo rebuilds what it
stood for. A new lane, and each check's
throwaway checkout, gets a copy-on-write clone of every seed folder it
doesn't have, where git ignores that path and a `Cargo.lock` sits beside its
`target`. Before a clone goes in place, it loses the build state
(fingerprints and outputs, in cargo's current layout `build/<package>` and
in the older one `.fingerprint/<package>-<hash>` and `build/<package>-<hash>`)
of every package that isn't a registry or git package of the checkout's own
`Cargo.lock`, or that was a path package where the seed was built. That's an
allowlist, so an unrecognised name is rebuilt too. The clone loses its links
first, the same way, and stripping walks only real folders, through held
folders, so it never reaches outside the clone and no lane's build state is
a link to another's. Cargo then builds the
workspace's crates and path dependencies again and reuses the dependencies,
whose sources are the same files for every lane. rustc's incremental caches
stay, since rustc checks those by content. The clone is made beside its
place under a temporary name and renamed in, so an interrupted seeding never
leaves an unstripped folder. Seeding never fails a lane or a check: on a file
system without copy-on-write, or with any doubt (a link where a folder should
be, no `Cargo.lock`, not ignored), that folder is just built.

- **Replacement and cap.** One seed per repo. The next finished lane's
  folders replace it, unless they add up to less than half of a seed
  younger than 7 days (a lane that only ran `cargo check` doesn't throw away
  a full build). Folders that would take the seed past the cap aren't kept
  (they're deleted as usual). Lowering the cap below the seed's size drops
  it. The old seed goes through the trash folder, so an interrupted
  replacement is cleaned by the next sweep. A capture cut short leaves an
  `incoming-*` folder in the cache's folder: status counts it
  (`leftover_bytes`, in `bytes`), and the daemon's sweep, the next settings
  change or the next capture deletes it. Captures, settings changes and the
  sweep hold `.pons/build-cache.lock` alone; seeding and a run reading the
  settings hold it shared.
- **Cleanup.** The cache folder is beside the lanes, never in one, so lane
  cleanup never walks or counts it. A cleanup result lists what became the
  seed (`seeded`) among its items. The seed comes only from cleanup, so it
  needs automatic or manual cleanup.

**sccache.** When it's installed (on `PATH`, `~/.cargo/bin`, Homebrew's or
`/usr/local/bin`; `PONS_SCCACHE=<absolute path>` or `off` overrides), 0.10 or newer,
and `RUSTC_WRAPPER` isn't already set, agent runs, checks and previews in
the repo get `RUSTC_WRAPPER=<repo>/.pons/rustc-wrapper`, a small script
Pons writes, and no other `SCCACHE_*` variable (inherited ones are
dropped). macOS and Linux only: Pons's server needs a Unix socket. At each
compile the wrapper drops every `SCCACHE_*` variable the run has and, while
Pons's sccache config `<lanes dir>/.pons-build-cache/sccache.toml` is
there, runs sccache with `SCCACHE_CONF` set to it and its server on the
Unix socket `SCCACHE_SERVER_UDS=<lanes dir>/.pons-build-cache/sccache.sock`,
in an owner-only folder, rather than the shared TCP port. The config holds
a local disk cache alone (`[cache.disk]`: `dir` is
`<lanes dir>/.pons-build-cache/sccache`, `size` the cap in bytes, since
sccache's `G` means GiB), so neither the user's own sccache config nor a
run's environment can send compiles to remote storage or distributed
compilation. Without the config the wrapper runs the compiler alone. Pons
never installs sccache. Its cache is content-addressed and safe across
lanes. A wrapper doesn't change cargo's fingerprints, so terminal builds
without it don't rebuild what runs built. sccache doesn't cache incremental
crates, and its hash includes absolute source paths, so in practice it
shares dependencies, as the seed does, and covers what the seed can't: the
first lanes, and dependencies that changed.

Settings changes reach runs already going, because the wrapper reads the
config at each compile: a new cap rewrites it and stops Pons's server, so
the next compile starts one with the new cap; turning the cache off deletes
the config before stopping the server, so the next compile is the compiler
alone and nothing starts sccache again. The wrapper stays in `.pons`, so
runs still going keep building. While agents run in a sandbox, the sweep
deletes the config and stops the server the same way.

Stopping the server goes through the binary the wrapper last used
(recorded as `<lanes dir>/.pons-build-cache/sccache-bin`, so a binary given
to a run with `PONS_SCCACHE` is the one that stops it), falling back to the
usual lookup, with `SCCACHE_CONF` set to Pons's own
`sccache-control.toml` (the same local disk cache). sccache reads a config
before every command, the stop included, so the user's own config never
gets a say there: one it can't use would otherwise fail the stop and leave
the server running with the old cap. A server that won't stop has its
socket removed instead, so no compile reaches it again and the next one
starts a new server; the old one exits when it's idle, and
`pons build-cache` says so in a `warning`. A socket nothing serves is a
server that's gone already and just removed. Only when even the socket
can't be removed does the settings change fail (the settings stay saved),
and the sweep tries again while the cache can't be used.

**npm and pnpm** need nothing from Pons: their own global caches (`~/.npm`,
pnpm's store) already serve every lane and check. Pons doesn't change `HOME`
or their cache settings for runs, the sandbox leaves those caches writable,
and lanes live on the home folder's volume by default, which pnpm's hard links
need. A new lane also gets the main checkout's `node_modules` cloned.

**Never with the sandbox.** While agents run in a sandbox (or whether they
do can't be told), nothing is shared: no seed is kept or used and no run gets
sccache. A sandboxed lane's build output must not reach other lanes or an
unsandboxed build, and a sandboxed run's compiles (proc macros run in the
compiler) must not run in a server outside its sandbox.

**Setting.** `pons build-cache [on|off] [--max-gb N]` (`build_cache`,
off, and `build_cache_max_gb`, 20 by default, in `.pons/config.toml`). The
cap applies to each part, the seed and sccache's folder, in GB of
1,000,000,000 bytes (what sccache gets is that many bytes). Turning it off
deletes what the cache holds (and the daemon's sweep deletes a cache left
behind by an edited config). Showing it is for anyone (`pons_build_cache`
with no arguments, from runs too): on or off, the cap, why nothing is shared
if it isn't, the seed's lane, folders and size, what interrupted captures
left, whether runs use sccache (or why not), and the sizes. Changing it is the owner's: refused from the main
chat and agent runs through the CLI and MCP alike, and a remote change needs
the settings role.

**Measured** once, with the stripping described above, on Pons's own
workspace (a Rust workspace of several hundred crates; `cargo test
--workspace --no-run`, `CARGO_TARGET_DIR` in the lane, sccache off): a cold
lane built, landed and cleaned up (its build becoming the seed), then a
seeded lane built.

| Lane | Time | New disk |
|---|---|---|
| Cold | 100% | 100% |
| Seeded (dependencies reused, the workspace's crates rebuilt) | about 67% | about 72% |

One run, not a controlled benchmark. Time is the build alone (not making
the lane or seeding it), and new disk is the volume's growth during the
build, so it's approximate. An earlier run showed why a copied target folder
is no answer: unstripped, it took about 8% of the time, because cargo
trusted nearly everything in it. The workspace's own crates are most of this
repo's build. A repo whose dependencies dominate gains more. sccache wasn't
measured.

### Storage view

Stage 3 of lane storage: one place to see what lanes take and to clean up
finished ones, built on stages 1 and 2 with no deletion path of its own.

- **Reading it.** `pons storage [--refresh]` / `pons_storage` (`refresh`;
  RPC `storage` with `refresh` and `wait`) reports, per repo, each lane's
  size split into source (the checkout and anything else kept there),
  build output (what stage 1's rules name, so what `pons lane clean` would
  delete) and private notes (`.pons-private/`), with its status (`open`,
  `landed`, and `busy` with stage 1's reason: an agent running or queued,
  chat follow-ups, a preview), last activity (the latest of its creation,
  its last landing and the newest change to anything in it) and what
  cleaning would free (landed lanes nothing is using only); plus the repo's
  cleanup trash (`<lanes dir>/.pons-trash`), its private-notes archive
  (`~/.pons/private/<repo id>`) and the whole archive (`~/.pons/private`).
  It's a read, open to agents and read-only remote tokens.
- **Measured in the background.** Walking build folders can take minutes,
  so sizes are measured on a thread of their own (in `ponsd` when it runs,
  never on the repo's thread) and kept in `.pons/storage.json`, written
  after each lane so a first measurement fills in as it goes. A request
  answers at once from that cache with the lanes' live status, and starts
  a new measurement when the last is more than 15 minutes old, a lane is
  missing from it, or `refresh` asks (one at a time per repo; a refresh
  asked for during one gets a pass of its own after it); only `wait`
  (the CLI's `--refresh`, the MCP tool's `refresh`) answers after it.
  Without `ponsd`, a measurement started by a command that doesn't wait
  ends with the command.
- **Sizes are honest about clones.** Lanes are copy-on-write clones, so
  sizes are allocated blocks, counting blocks shared with the main
  checkout and other lanes in full: an upper bound, said "up to". On APFS
  each file's private size (`getattrlist`'s `ATTR_CMNEXT_PRIVATESIZE`:
  bytes no clone or snapshot shares, freed at once on deletion) is added
  up too (`own`), so the view can say how much is only that lane's; a
  size is shown exact only when the two agree. Other file systems give no
  such figure, so their sizes are always "up to". Hard links count once
  per lane, and a hard-linked file is part of `own` only when all its
  names are in the same part (all in the build output, say); one with a
  name elsewhere (a package manager's cache, the source) is `shared`:
  counted in the size, never as freed, so the size says "up to". Links
  are never followed and the walk doesn't cross into
  another file system. A lane folder that fails stage 1's checks isn't
  walked (the report says why).
- **Desktop.** A Storage entry in the sidebar (beside Shared assets) opens
  a page with free space per volume and the disk guard's lines (from
  `pons disk-guard show`), then a card per project on this computer: each
  lane's sizes, status, last activity and what cleaning frees, the trash
  and the archive. Actions, offered only for landed lanes nothing is
  using: clean a lane's build output (stage 1's flow: a dry run, a
  confirmation listing each folder and its size, then `lane_clean`), clean
  every finished lane (per project, or across projects with one
  confirmation from every project's dry run), remove a lane (stage 1's dry
  run of that lane first, which snapshots it, so unlanded work, conflicts,
  agents and previews refuse it even if the page is behind; then a
  confirmation naming the folder, its source and build output sizes and
  where its private notes are archived; then `lane_remove_finished`
  (`pons lane rm --if-finished`, `pons_lane_rm` with `if_finished`), its
  own request rather than a field on `lane_remove` so that an older ponsd,
  which would ignore the field and remove anyway, rejects it as unknown
  instead: the caller says to update Pons on this computer and never
  retries with plain `lane_remove`. It checks the lane again at the moment of removal,
  under the lane's lock alone, the one stage 1's last check takes: still
  landed, nothing unlanded or conflicted, no agent running or queued, no
  follow-up waiting, no preview running. Anything that starts in the lane
  or changes it waits for that lock, so nothing slips in between; if the
  lane changed while the owner read the confirmation, it's refused. The
  confirmation is a courtesy. It archives the private notes as stage 1
  does), and open its folder. Each action measures the
  project again afterwards. On Windows, where stage 1 doesn't run yet, its
  dry run skips every lane, so removing from this page is refused too (the
  lane menu still removes).
- **Phone.** The project screen shows one read-only line (what lanes take,
  what finished lanes' build output would free, trash and archived notes)
  when the host knows `storage`; cleaning is done on the computer.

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

Measured on 2026-12-01 (M-series Mac mini, APFS, kernel clone at depth 1,
about 97k files, `PONS_DAEMON=off`, `scripts/bench.sh`):

| Operation | Copy-on-write | Full checkout | Target |
|---|---|---|---|
| `pons init` (includes filling the stat cache) | 2.1 s | | pass |
| Create a lane | 1.4 s | 14.4 s | pass (2 s) |
| First `git status` in a new lane | 0.3 s | | |
| Snapshot, nothing changed (no watcher) | 0.18 s | | |
| Land a one-file change | 0.28 s | | pass |
| Real disk per lane (`df` delta) | 49 MB | 1.9 GB | pass |

Where the 1.4 s goes (`PONS_TIMING=1`): `clonefile` 0.8 s, the verifying
snapshot 0.37 s, git index stat data 0.07 s, and about 0.15 s of jj and git
bookkeeping (adopt, worktree, workspace, the lane's change, git index). Before
issue #11 it was 2.8 s right after `pons init` (1.7 s of it the first
snapshot hashing every file) and 1.5 s with a warm stat cache, and the first
`git status` in the lane took 14 s. rust-lang/cargo (3k files): 0.18 s (was
0.22 s).

Snapshots through `ponsd`, which only look at the paths its watcher saw
change (see "Watched snapshots"), measured on 2026-12-01 on the same Mac with a
synthetic kernel-sized repo (95k files in 5k directories; the kernel clone was
too slow to download that day), each the whole `pons snapshot` command
including process start, `scripts/bench.sh`:

| Snapshot through `ponsd` | Before (#12) | Watched paths | Target |
|---|---|---|---|
| Nothing changed | 114 ms | 24 ms | pass (200 ms) |
| One file edited | 159 ms | 64 ms | |
| First request after the daemon opens the repo | 2.05 s | 150 ms | |

The same repo's full scan without the daemon is 156 ms (the kernel's is about
0.4 s, so the "before" column grows with it; the watched column doesn't). Of
the 24 ms, about 10 ms is the cookie round trip through FSEvents and the rest
is process start, the socket and jj's repo load. The old first request was
slow because the debouncer walked the whole tree to build its file-id cache
(macOS).
`.github/workflows/bench.yml` measures the same rows on Linux every week.

What's left is mostly APFS. `clonefile` costs about 8 µs per file; splitting
it over threads made it slower (1.5 s at two levels deep), and running it
alongside the rest of lane setup didn't help because other metadata writes on
the volume wait for it. The verifying snapshot is slower than a warm one (0.14
s) because the cloned inodes are cold; a parallel stat pass to warm them first
cost more than it saved.

## Milestones

**M1: engine and CLI (done).** `init` on new or existing git repos, lanes,
snapshots, landing with automatic rebase onto trunk, conflicts kept in the lane
for resolution, provenance in SQLite and in git trailers, `--json` everywhere.
End-to-end tests run against real git repos.

**M2: daemon and MCP (done).** `ponsd`: one owner thread per repo (single
writer), file watching with debounced auto-snapshots of the main checkout and
every lane, and the JSON protocol over a Unix socket. `pons mcp`: an MCP server
on stdio with nine tools. The CLI sends requests through the daemon, or runs
them in-process when it isn't running. `pons daemon install` sets up launchd or
systemd. Also from testing M1: lanes are git worktrees, conflict markers are
git style, and `pons sync` was added. Tests run the real binaries, including
four agents landing concurrently through the daemon. Left for later: an MCP
endpoint over localhost HTTP (stdio covers local agents). The watcher now
feeds snapshots the changed paths, fsmonitor style (#12, "Watched
snapshots").

**M3: understanding history and testing agents (done).**
- `pons why <file>[:<line>]` traces lines to their change, intent, actor,
  thread and passing checks. Unlanded lane edits count, and plain git commits
  fall back to their author. It reads trailers when `.pons` has no record.
- `pons review <lane>` shows a change intent-first: line counts, diff, check
  results, and whether it's ready to land, with reasons if not.
- Checks and headless testing agents run from `pons.toml`, with an optional
  land gate and `pons land --test`.
- Thread links come from T3 Code automatically.
- Every CLI command is now an MCP tool (21 tools), enforced by a test.
- Groundwork for the app: a repo registry (`~/.pons/repos.toml`, filled by
  `pons init`) and a read-only inventory of MCP servers, skills, agents,
  instructions and `.env` key names across your config and every repo.
- `why` and `review` use the git CLI (`git blame`, `git diff`) for now; cached
  indexes come with M4's scale work.
- Moved to later milestones: checks after landing (auto-revert or a fix lane),
  and simulated client interactions (M4 or M5).

**M4: git bridge and scale.**
- Part 1, the git bridge (done):
  - plain `git commit`s in the main checkout are adopted
  - `pons fetch` and `pons push`
  - both authority modes, and `pons authority` to flip between them
  - landing fetches and pushes under git authority
  - lanes are carried along when trunk is rebased
  - remote status, Fetch and Push in the app
- Part 2, scale (done):
  - copy-on-write lanes (see "Copy-on-write lanes"), with `pons lane-clone`
  - ignored build output is cloned into new lanes, so builds start warm
  - CI (fmt, clippy, tests on macOS and Linux) and `scripts/bench.sh`, run
    weekly against the Linux kernel by `.github/workflows/bench.yml`
- Pull requests on GitHub instead of pushing trunk: `land_via = "pr"` and
  `pons publish` (squash merges, adopted back as the original landings).
- Adopting merge commits made with plain git (#13).
- Later: a shared cache for builds that embed absolute
  paths (Cargo's `target/` mostly rebuilds in a new lane).

**M5: agent controls, then remote and team.**
- Part 1, agent controls (all approved 2026-12-01):
  - lane scopes: which paths a lane may change, enforced at review and land
    (snapshots keep everything), made read-only in the lane, and passed to
    the agents Pons starts (Claude Code permission rules; Codex gets the
    scope in its prompt) (done; see "Lane scopes and protected paths")
  - exclusive scopes act as locks between lanes (done)
  - protected paths that always need a human to approve (done)
  - a landing queue: lanes land one at a time (sync, test, land, next)
    (done; see "Agent controls")
  - checkpoints and undo: rewind a lane to an earlier snapshot (done)
  - secret scanning at land (done)
  - cost per lane: tokens, cost and time of each agent run, kept with the
    provenance (done; see "Agent runs and cost")
  - auto-fix lanes: on failed checks, start a fixer agent with the output
    (done; see "Auto-fix lanes")
  - handoff notes: an agent leaves what's done and what's next; `review`
    shows it first (done)
  - semantic `why`: ask a question about code, answered from changes,
    intents, conversations and checks (done: `pons ask`; see "Semantic why")
- Part 2, remote and team: an authenticated remote transport for the daemon
  (done: HTTP in ponsd with device tokens and scopes, Cloudflare Tunnel plus
  Access in `infra/cloudflare`, `remoteClient` in `packages/pons-client`; see
  "Remote access"; Access JWTs are signature-verified against the team's
  JWKS. Left: end-to-end encryption; Tailscale as an alternative), per-user
  permissions (done: roles per token, Access email and repo, capped by token
  scope; see "Remote access"), the cloud tier (MVP done: `apps/cloud` image,
  Fly.io config, `pons cloud`, git over `/v1/git`, local clones that push to
  the host; see "Cloud tier". Left: offline queue, Postgres metadata), and
  Terraform (done for Cloudflare; Fly has none).

**M6: shared assets and cross-project changes.** A library of MCP servers,
skills, rules, tools, agent definitions and secret references, inherited by
projects with per-repo overrides (done for MCP servers, skills, agents and
rules; see "Shared assets library". Left: tool configs and scripts, a team
library). A secrets broker: agents get references, and
Pons injects the values at run time, so keys never land in a lane, log or
transcript, and one agent's access can be revoked alone (done; see "Secrets
broker"). Multi-repo changes
that are reviewed and landed together (done; see "Change sets").

**M7 and beyond: the Pons app.** The editor, git client and agent app in one,
with flowform-style orchestration, replacing VS Code, GitHub Desktop and T3
Code for daily work. Built with Tauri (`apps/desktop`): a Rust backend that
links `pons-api` and talks to `ponsd`, and a React + TypeScript frontend.

An early version exists already (started alongside M3):
- a sidebar of projects with their lanes (like T3 Code's threads)
- a lane view with intent, diff, checks, and sync, test and land
- a code browser with who-wrote-this on every line
- history
- starting Claude or Codex in its own lane (`pons agent start`) and following
  its output
- a shared-assets inventory
- the M5/M6 features (#46): on a lane, its scope chip (editable), issue and
  labels, cost line, handoff note at the top, out-of-scope and protected-path
  blockers with an Approve button, secret findings with per-finding waivers,
  checkpoints with undo, and "Add to queue"; on a repo, a Landing tab (queue
  add/run/remove with results, and PR-mode publish status with Publish and
  Publish & wait), an Issues tab (filter, new, comment, labels, close/reopen,
  sync, "Start work on this"), a Cost tab, and publish state and cost on each
  landing in History (since #91 the Landing, History, Agents and Cost tabs
  are one Activity tab; see "Project tabs"); secrets in Shared assets (names, scopes, grants, stale
  runs; set, rotate, grant, revoke, delete) and MCP connections beside them
  (see "MCP connections › The app's page"); and an issue picker and scope
  when starting work

Its look is two colors (gray and blue) and mimics T3 Code until a custom
design pass. Editing files, chat with agents, and sharing assets between
projects come later. Lane previews (run a lane's dev server on its own port
to try a change before landing), desktop notifications and auto-update are
built; see their sections.

First run and updates (requested 2026-12-01):
- a first-run tour that shows what each part of the app does, then a
  skippable step that sets up the MCP server for Claude Code, Codex and
  others, including headless use (`pons mcp` for agents with no app open)
- auto-update built into the app (Tauri's updater, signed releases). The
  running app checks every minute against a static `latest.json` on the
  GitHub release (a file download, so no API rate limit), downloads the
  update in the background, and shows a toast: "Pons 0.4 is ready, restart
  to update". One click restarts in about a second and reopens the same
  project, lane and tab. The app binary can't be swapped while running, so a
  restart is needed, but the user never has to go and fetch an update.
- after an update, a "what's new" tour. Tours stack: someone who skipped two
  or more versions sees every version they missed, newest first. Skippable,
  and replayable from the menu. Each release carries its tour content, so
  the notes are written once with the change.

Tours as built (#20, #22; auto-update is still to come):
- **First-run tour.** A spotlight (the window dims, a blue outline marks
  the part, a callout sits beside it) with one stop per part of the app:
  projects, lanes, Start work (New lane), Land / Test & land, the Landing
  queue, Issues, History, the remote chip with Fetch and Push, Shared assets
  and secrets, and Help. Steps say where they live (a repo tab, any lane,
  shared assets), and the tour opens that place, then returns to where the
  person was. Anchors are `data-tour="…"` attributes on the real UI; a step
  whose part isn't on screen (no repo yet, no lanes) shows centered with a
  note. Back, Next, Skip at every step; → or Enter, ←, Esc.
- **Connect your agents** follows as a skippable last step: Claude Code
  (`claude mcp add --scope user pons -- pons mcp`, user scope so it works in
  every project), Codex (`codex mcp add pons -- pons mcp`, or the
  `[mcp_servers.pons]` TOML), Cursor and other clients (an `mcpServers` JSON
  snippet), and a Headless tab (`pons daemon install`, `pons agent start`,
  `claude -p … --allowedTools "mcp__pons"`, `codex exec`, `pons test`,
  `pons land --test`, `pons queue run`, `pons daemon serve-remote` and
  `pons remote token create`). "Add for me" runs only those two fixed
  commands (the `mcp_register` Tauri command), on a click, showing the
  command first and its output after. Already-registered state comes from
  cheap file reads (`mcpServers.pons` in `~/.claude.json`,
  `[mcp_servers.pons]` in `~/.codex/config.toml`); nothing is run to check.
- **What's new.** `apps/desktop/src/whatsnew/index.ts` holds one entry per
  app version (version, date, items with title, text and an optional anchor
  and place). On launch, if the app's version is newer than the last-seen
  one, every missed entry plays as one tour, newest first and grouped by
  version, with Skip all and Skip <version>. A fresh install gets the
  first-run tour instead; finishing or skipping either tour marks the
  current version seen. Bump the version in `package.json` and
  `src-tauri/tauri.conf.json` together and add its entry in the same change.
- **State** (`firstRunDone`, `lastSeenVersion`) is `tours.json` in the app
  config dir (`tour_state_get`/`tour_state_set`); the browser preview keeps
  it in localStorage, and `?tour=first`, `?tour=whatsnew` or
  `?whatsnew=<version>` reset it to try either tour.
- **Help** at the bottom of the sidebar: Take the tour, What's new (every
  version, each replayable, or all as one tour), Connect your agents.
- These are app-only UI, not repository actions, so the MCP parity rule
  doesn't apply and there are no MCP tools for them (agents register
  themselves with the commands above).

Right-click menus (#77). The app draws its own context menu
(`apps/desktop/src/contextMenu.tsx`: the two-color `.menu-item` look, arrow
keys, Enter, Escape, closes on an outside click, scroll or blur, kept inside
the window) and suppresses the webview's native one ("Reload") everywhere
except text fields, which keep copy and paste.
- A repo (its sidebar row or the repo view's title): Show in Finder, New
  lane, Collapse/Expand, Collapse/Expand all projects, and Remove from list…
  (asks first; files and lanes are untouched). These replace the top bar's
  Reveal and Forget buttons.
- A lane (its sidebar row or the lane view's title): Open, Show in Finder,
  and Remove lane… (asks first). This replaces the lane view's Reveal links.
- Which projects are collapsed in the sidebar is remembered across launches
  (localStorage), and the sidebar's top row has a collapse-all/expand-all
  toggle (shown with more than one project).
- Every item is an existing MCP tool (`pons_repo_remove`, `pons_lane_rm`) or
  local UI, so the parity rule adds nothing.
- Submenus open to the side, like macOS (#185): hovering an item with a ›
  opens its panel to the right (flipped left and clamped at the window's
  edges) after a short delay, with a grace period so moving diagonally into
  it doesn't switch to a sibling; the parent stays highlighted. ArrowRight or
  Enter opens one, ArrowLeft or Escape closes one level and returns focus,
  choosing a leaf closes them all. Lazily loaded submenus (the Git account
  pickers) show loading and errors in place.

Resizing and hiding the sidebar (`apps/desktop/src/sidePanel.tsx`). Drag the
sidebar's right edge (or focus it and use the arrow keys; double-click resets
it) to resize it. The button at its top, ⌘\, or dragging the edge far to the
left hides it; the button then moves to the left of the top bar. ⌘K, ⌘F and
the tour show it again. It stays mounted while hidden, since its rows keep the
Decisions up to date. The Code tab's file list resizes the same way. Sizes are
remembered per computer (localStorage). Project rows show a short computer
name ("Mac mini", with the full one in the tooltip), which shortens before the
project's name does.

Sidebar search and Add menu (#85). The sidebar's top row (T3 Code-style,
`apps/desktop/src/sidebarAdd.tsx`) replaces the "Projects +" header:
- **Search** filters the sidebar as you type: a project whose name matches
  shows with all its lanes; otherwise only its lanes whose intent or name
  match are shown (every word must match, case-insensitive), collapsed
  projects open while searching, and "No projects, tasks or lanes match" when
  nothing does. Esc clears (a second Esc leaves the field); Cmd+K or Cmd+F
  (Ctrl elsewhere) focuses it from anywhere.
- The collapse-all toggle, then an **Add** button opening a dropdown (the
  same custom menu as #77, anchored under the button) like GitHub Desktop's:
  - **Clone Repository…**: URL and a parent folder (Choose… opens the system
    folder picker; default `~/Developer` when it exists, else home). The repo
    goes into `<folder>/<name from the URL>` (shown before cloning) via
    `pons clone`: `git clone` with `GIT_TERMINAL_PROMPT=0` and ssh
    `BatchMode`, so it never hangs on a password prompt; a destination that
    exists and isn't empty is refused, a failed clone leaves no folder, and
    sign-in failures say to set up git credentials. Then `pons init` and
    registration, and the app opens the repo.
  - **Create New Repository…**: name and parent folder → `pons create`
    (make the folder, git init, start Pons, register).
  - **Add Existing Repository…**: the folder picker → `pons repos add`; a
    folder that isn't a Pons repo yet asks (confirmDialog) to start Pons
    there (`pons init`). The full-page Add form stays for an empty project
    list and as the fallback when no picker is available.
- Errors show inline in the dialog. The folder picker (tauri-plugin-dialog,
  called from Rust; no JS permission) and the default folder are app UI, not
  repository actions, so they have no MCP tools; clone and create do
  (`pons_clone`, `pons_create`).

Sidebar: tasks fold, problems are status rows (#81). Under each project
(`apps/desktop/src/sidebarTasks.tsx`), the live work:

```
▾ pons  remote  ●                ← project row = main chat
  ▾ Payments v2                  ← task (folds)
    tester · waiting on 2        ← the task's own status line
    ▾ Refund API                 ← sub-task (folds)
      reviewer · waiting on 1
      • Refund endpoint          ← worker row (no fold)
        done
      • Refund webhooks
        coder · running 3m
    ▸ Checkout UI       2/3 done ← folded: a summary instead of the line
  • Fix typo in README           ← a root's own small task
    landed
  • Document local setup         ← a lane outside every task
    2 files changed
```

- **The project row is the main chat**: clicking it opens the project's
  Chat tab (there is no separate "Chat" row). A pulsing dot shows the main
  chat or any of the project's agents working, and "N queued" its waiting messages. The ＋ on it and New
  lane in its right-click menu start a lane; the repo view's top-bar "New
  lane" button is gone.
- **Tasks fold** (the tree from `pons task tree`, Tauri `task_tree`, polled
  every 4 s): a task with sub-tasks has a fold arrow and its status line
  under the title; folded, it shows "done/total done" instead. Folds are
  remembered with the collapsed projects (`task:<repo>\n<id>` keys;
  collapse-all only touches projects). Depth follows #79: at most three
  agent layers.
- **Problems don't fold**: a worker (or a task with no sub-tasks) is one row
  with a dot (pulsing while running, blue when done or landed) and its status
  line. Rows are labelled by their goal, never by a role ("lead" isn't used);
  roles appear only in the status line.
- **Status lines**: running workers show the step and time, `coder ·
  running 3m`; a retry adds `attempt B ·`; a task waiting on sub-tasks shows
  its next task-level step and how many sub-tasks aren't done, `tester ·
  waiting on 2`; then `ready for tester`, `done`, `failed` (in the stronger
  text color; the reason is in the tooltip), `landed`, `planning`.
- **Clicking**: a worker opens its current attempt's lane; a task with
  sub-tasks opens its coordinator's chat (its lane), or the main chat for a
  root; a root's own small task opens its lane.
- **Lanes outside every task** follow as the same rows, with a status line
  from the lane's latest agent run (`coder · running 3m` with the run's queue
  step role, else the agent's name; `done`, `failed`, `stopped`), else
  `conflict` or how many files changed. Lanes used by a task (its lane,
  attempts, combined lane, step lanes) only show under the task.
- **Inactive rows fold away**: an expanded project lists its active lanes and
  tasks, then one "Inactive · N" row (collapsed by default; the choice is
  remembered per project under `inactive:<repo>` with the folds above). With
  nothing active, only that row shows. The rule is `inactiveRows` in
  `apps/desktop/src/sidebarInactive.ts`:
  - A lane is inactive only when it has landed and has no new changes. It
    stays visible with a running or queued agent, an agent run since the
    landing (by change id, however it ended), a paused agent queue, a
    conflict, a landing-queue entry, a pending approval or question, or while
    it's open on screen. Runs from before the landing are settled by it.
    An open lane (never landed, or given a new intent) always stays, so
    "done" with unlanded changes does too.
  - A task is inactive only when it and its sub-tasks are `done` or `landed`
    and each of its lanes is removed, or has landed with no changes and
    nothing above going on. Empty open lanes do not establish completion.
    Worker lanes whose changes were integrated by hand in another lane still
    hold them, so that task stays until those lanes are removed.
  - Whatever the app can't tell stays visible: a failed refresh unfolds rows
    rather than relying on stale facts.
  - Nothing is archived, and a row returns when it becomes active. Search
    ignores the fold.
- Search matches task goals too: a matching task shows with its ancestors.
- Reading the tree is the existing `pons_tasks` MCP tool (`pons task tree`), so the parity
  rule adds nothing.

Project tabs: Chat, Issues, Files, Activity (#91). The repo view's top bar
is the project name, four tabs and the remote chip:

- **Chat**: the main orchestrator; the sidebar's project row opens it.
- **Issues**: second, as the most used after Chat.
- **Files**: the file explorer with who-wrote-what on hover (was Code).
- **Activity**: the project's metadata, merging History and Cost (the
  owner's decision on #91 replaced its separate History and Cost tabs).
  Two sections, switched in the page and kept in the route (`section`):
  - **Landed**: every landing with its provenance, publish state and cost,
    and **Undo** (`pons unland`, a confirmDialog first) on landings not yet
    on the remote; the engine still refuses once trunk has moved past it.
    Above it, only while there is something to do: the landing queue
    (queued or failed lanes, Run queue, Retry, Remove, the last run's
    results) and, in PR mode, landings waiting to publish (Publish, Publish
    & wait, Refresh). Lanes join the queue with "Add to queue" on the lane.
  - **Usage**, marked as estimates: totals, by subscription and model, by
    task (a root task's lanes summed, #79) and by lane, the runs, and the
    agents started from Pons or working through MCP (the old Agents tab).
- **Removed**: the Landing tab (above), the Agents tab (live agents are the
  sidebar's task and lane rows, #81; clicking one opens its lane with the
  agent chat, log and stop; the run list is in Usage) and the top-bar New
  lane button (#81).
- **Remote chip**: "origin owns trunk · 2 to push ▾" opens a menu with
  Fetch, Push, the authority switch and the git account (#97), replacing
  the separate Fetch button, authority click and account chip. Push stays
  out as a text button while there is something to push. No remote: "No
  git remote" with Add remote… as before.
- Old tabs in a remembered route, notification or chat link map onto the
  new ones (`normalizeTab`: code → Files; history, landing → Activity ›
  Landed; cost, agents → Activity › Usage). Tours point at the new tabs.
- Undo is the existing `pons_unland` MCP tool; nothing new for parity.

Open UI fixes are listed in
`apps/desktop/FIXES.md`.

## Desktop notifications (M7)

Pons tells a person when something needs them, without them watching the
app:

| Kind | When |
|---|---|
| `agent_finished` | an agent run ends (title says finished or failed; body has the exit code, cost and duration) |
| `checks_failed` | a check fails or errors on a lane's current version |
| `lane_ready` | a lane has changes, `land` would go through, every configured check passed on this version, and no agent is running in it |
| `approval_needed` | a lane's change touches protected paths without an approval of this version |
| `landed` | a lane's change landed on trunk |
| `queue_failed` | the landing queue couldn't land a lane (with the reason) |
| `task_status` | a task's status or step changed (done, failed, ready for its next step, landed; see [Tasks](#tasks-79)) |
| `chat_reply` | a main-chat turn that ponsd ran ended (phone pushes only) |
| `chat_approval` | the main chat or a lane agent asks to allow a tool or has a question (phone pushes only); once more, everywhere, 5 minutes before it expires unanswered (L119) |
| `trunk_red` | CI failed on the remote trunk after a merge, seen here or sent by the paired host (see [Red trunk](#red-trunk-after-a-merge-166)) |
| `lanes_overlap` | two open lanes start changing the same lines, so whichever lands second will conflict (see [Landing conflicts](#landing-conflicts-197)); reported once per pair, for the lane whose change caused it |
| `disk_space` | free space on a volume holding lanes or a main checkout went below the disk guard's warning line (once per streak, with what finished lanes would free), the guard cleaned finished lanes' build output, or it couldn't free enough and agent starts are paused (see [Disk guard](#disk-guard)); not about a repo |

**Derived by polling, not pushed.** Agents, checks and queue runs live in
other processes, so there is no single place that sees these events happen.
`pons_api::NotifyWatcher` snapshots each registered repo (lanes; a review of
each lane with changes; the queue; the last 10 landings; agent runs) and
`pons_core::notify::derive` compares it with the previous snapshot. Only
transitions count, so a lasting state is reported once; a lane's first
snapshot only records it (no backlog when the app starts or a lane is
created); check failures are per version, so a re-test after an edit can
report again. `derive` is pure and unit-tested; the watcher is tested
against a real repo.

**Settings.** One switch per kind in `~/.pons/notify.toml`
(`[kinds] lane_ready = false`); every kind is on unless switched off, and
unknown names are kept. `pons notify list|set|test` and the MCP tools
`pons_notify_list|set|test` change them; the app's Settings view has the
same switches. `pons notify test` shows a sample through `osascript` (macOS)
or `notify-send` (`--dry-run` only builds it).

**Where they show.**
- The app runs a watcher every 8 s while open and shows each notification
  through `tauri-plugin-notification` (title gets the project name). A click
  brings the window forward and opens the lane (`pons://open-lane`). Changes
  within 30 s of the person acting on that lane (or, for queue runs, the
  repo) in the app, at the start or the end of the command,
  aren't announced: they just did it. Turning a kind on asks the OS for
  permission where it needs asking (macOS asks on the first notification).
- `ponsd` runs a watcher every 10 s (`PONS_NOTIFY_INTERVAL_MS`) while
  someone listens to `GET /v1/events`, and emits each as
  `{"type": "notification", ...}`, for the phone app and other remote
  clients. The same watcher wakes main chats (with their own switches, see
  [Pons events wake the chat](#pons-events-wake-the-chat-65)) and keeps
  polling while any chat wants events. With nobody interested it forgets its
  snapshots.
- `ponsd` sends each notification as a phone push (below) while any phone
  is registered, and keeps the watcher running for that.

`trunk_red` isn't derived from snapshots either: the watcher reads the
trunk alert inbox (`~/.pons/trunk-alerts.json`) and reports alerts it
hasn't seen (its first poll only records). It can wake a main chat.

The two chat kinds aren't derived by the watcher: ponsd raises them from
its own chat events, so they only cover turns ponsd runs. They can't wake a
main chat (`pons chat events` refuses them).

The warning before an approval expires (L119) is a `chat_approval` too, but the
watchers find it (`chat::waiting::expiring`, the general chat's included), so
it's a desktop notification as well as a push. Each watcher tells each approval
once, and one that's just started only records. The app doesn't hold it back
after the person acted in that project, and a click opens the General chat. It
never wakes a chat, and nothing is extended or answered.

### Phone pushes (#26)

A phone registers its Expo push token with its device token
(`POST /v1/op/push_register`); `~/.pons/push-devices.toml` (0600) keeps the
Expo token, the platform, and which device token registered it. Revoking
that device token stops its pushes at once (`push::active` joins the two
files); `pons remote push list|rm <id>` (MCP `pons_remote_push_list|remove`)
shows and forgets phones, with Expo tokens masked. Over HTTP a token only
sees and changes its own phones, and full Expo tokens are never echoed.

ponsd sends through the Expo push API (`https://exp.host/--/api/v2/push/send`,
or `PONS_EXPO_PUSH_URL`, which must be https or loopback http; an optional
`PONS_EXPO_ACCESS_TOKEN` is sent as a bearer token) on one background
thread, 100 messages a request. A `DeviceNotRegistered` ticket forgets the
phone.

- **Settings.** The `pons notify` switches apply: a kind switched off isn't
  pushed. The phone shows and (admin) changes the same switches.
- **Rate limit.** At most 6 pushes a minute per phone; the rest are folded
  into one "N more updates" push when the minute is up.
- **No secrets or code.** Push bodies are built by `pons_core::push::push_text`
  from the kind, repo name, lane and counts only: never check output, queue
  errors, file paths, chat text or tool input. Approvals name the tool
  (`Bash`), not what it would run. `data` carries `kind`, `repo`,
  `repo_name` and `lane` so a tap opens the right screen.

## Auto-update (M7)

The app updates itself with Tauri's updater plugin (`tauri-plugin-updater`)
and signed artifacts:

- **Check.** At launch and every 60 s while running, against
  `https://github.com/sw-aron/Pons/releases/latest/download/latest.json`
  (a static file on the newest release, so no API rate limit).
- **Download.** A newer version is downloaded and its minisign signature
  verified in the background, never interrupting.
- **Toast.** "Pons X is ready" with **Restart** and **Later**. Restart
  installs and relaunches (`AppHandle::restart`) in about a second. Later
  leaves a small "Update ready" pill; the same version isn't toasted again
  until the next launch. Settings shows the version, whether updates are
  on, the last error and a "Check now" button.
- **Reopens where you were.** The current project, lane and repo tab (the
  route) are saved on every navigation and restored at startup, so a restart
  lands on the same view.
- **Off** in debug builds (`tauri dev`), with `PONS_UPDATER=off`, and while
  `plugins.updater.pubkey` in `tauri.conf.json` is the placeholder (logs
  "auto-update off: …" and does nothing). The browser preview simulates the
  toast with `?simulate-update` or `window.ponsSimulateUpdate("0.2.0")`.

**Releases.** `.github/workflows/release.yml` runs on `v*` tags (and by
hand): it checks that the signing secret is set, the public key isn't the
placeholder and the tag matches `tauri.conf.json`'s version, creates a draft
release, then `tauri-action` builds a universal macOS app (`--target
universal-apple-darwin`, with `tauri.release.conf.json` turning on
`createUpdaterArtifacts`), signs the `.app.tar.gz` and uploads it with
`latest.json`, and the draft is published. Machines, order and failure
handling: [docs/areas/ci.md](areas/ci.md). Local `tauri build`s don't need the
key.

**Owner steps (once).** Done on 2026-12-02 (key id 965214BA7B8501AF); kept
here for a key rotation.
1. In `apps/desktop`: `npx tauri signer generate -w ~/.tauri/pons.key` and keep the private key
   and password safe (losing it strands every installed app on its version).
2. Add repo secrets `TAURI_SIGNING_PRIVATE_KEY` (the key file's contents)
   and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
3. Replace the placeholder `plugins.updater.pubkey` in
   `apps/desktop/src-tauri/tauri.conf.json` with the `.key.pub` contents.
4. To release: bump the version in `Cargo.toml` (`[workspace.package]`),
   `tauri.conf.json` and `apps/desktop/package.json` (they must match),
   merge, push tag `v<version>`.

Code signing (Developer ID) is separate from the updater's minisign
signature: see [Code signing](#code-signing-l111). Notarization isn't on yet
(Gatekeeper warns on first open without it).

## Code signing (L111)

**Why.** macOS stores a privacy grant (Documents, Desktop, removable
volumes, ...) with the designated requirement of the process that asked. Up
to 0.2.7 the release was unsigned (only the linker's ad-hoc signature, no
requirement to match), so ponsd, polling repos in `~/Documents` every few
seconds, got "ponsd would like to access files in your Documents folder" on
every access, Allow or not. A stable signature fixes it: one Allow, kept
across launches and updates.

**What's signed.** With one certificate, in `release.yml`:
- `ponsd` as `dev.pons.ponsd` and `pons` as `dev.pons.cli`, hardened
  runtime. Each binary embeds an Info.plist (`-sectcreate __TEXT
  __info_plist`, written by `apps/daemon/build.rs` / `apps/cli/build.rs` on
  macOS targets) with that `CFBundleIdentifier` and its version; ponsd's
  also has `CFBundleName` "Pons daemon" (the name in the prompt) and the
  usage strings (`NSDocumentsFolderUsageDescription`, Desktop, Downloads,
  removable and network volumes). The embedded identifier matters because
  Tauri re-signs sidecars without `--identifier`, and codesign then takes
  the identifier from the embedded plist (otherwise the file name).
- `Pons.app` as `dev.pons.app` (Tauri, from `tauri.conf.json`'s
  identifier), hardened runtime, `src-tauri/Entitlements.plist`
  (`com.apple.security.automation.apple-events`: the hardened runtime
  blocks Apple events otherwise, and Open in Terminal drives iTerm through
  `osascript`, #147). Tauri applies the same entitlements to the sidecars.

The designated requirement is then, for Developer ID, `identifier
"dev.pons.ponsd" and anchor apple generic and ... certificate
leaf[subject.OU] = <TEAMID>` (the same for every certificate of that team),
for self-signed `identifier "dev.pons.ponsd" and certificate leaf =
H"<SHA-1>"`: the same in every release while the team (or self-signed
certificate) stays.

**Certificate.** Three secrets: `APPLE_CERTIFICATE` (base64 .p12),
`APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY` (the name,
`Developer ID Application: <Company> (<TEAMID>)`, or the SHA-1). The main
path is a **Developer ID Application** certificate: for now a company Apple
Developer account's, later the owner's own. The free fallback is self-signed:
`scripts/make-signing-cert.sh` makes one (RSA 3072, 10 years, code-signing
EKU) outside any repo, checks it by signing a probe in a throwaway keychain
and prints the secrets; grants stick just as well, but Gatekeeper treats the
download like an unsigned one ("Open anyway") and it can't be notarized.
**Changing the certificate makes macOS ask once more**: after the first
release signed by another team or certificate (company Developer ID to the
owner's own, self-signed to Developer ID), every Mac asks for ponsd's grants
once more, then never again; renewing within the same team keeps them.
Owner steps: docs/areas/ci.md › Code signing.

**In the workflow.** `prepare` fails in seconds if a secret is missing, the
password doesn't open the .p12 or the certificate has expired. The `macos`
job (one at a time, concurrency group `release-signing`) imports it with
`apps/desktop/scripts/signing-keychain.sh import`: a keychain in
`$RUNNER_TEMP` with a random password, no auto-lock for 6 h, key partition
list set for codesign, Apple's Developer ID intermediates (so the chain
builds on a Mac without Xcode), put first in the user's search list (codesign, and
so Tauri, only finds identities there); never imported into the login
keychain. The original search list and default keychain are saved before
creation and restored during cleanup, including failed imports. Signing
diagnostics do not print the secret's name or hash; the derived hash is
masked for Tauri's own logs. `build-sidecars.sh` signs the sidecars when
`APPLE_SIGNING_IDENTITY` is set, tauri-action gets the same identity (the
SHA-1), `apps/desktop/scripts/check-signature.sh` then checks the built app
(`codesign --verify --deep --strict`; for the app, pons and ponsd: the
identifier, not ad-hoc, an Authority, hardened runtime, a designated
requirement naming the identifier, the leaf certificate's SHA-1; for
Developer ID one Team ID on all three and Apple's anchor; ponsd's
Info.plist bound) for every architecture, including any additional Mach-O
files, and fails the job, so the draft is never published. The updater
archive and signature must exist, and the archived app must match the
verified signed app. Build-only runs sign and verify these artifacts too.
An `always()` step deletes the keychain and restores the saved settings.

Local builds (`npm run app:build`) stay unsigned unless
`APPLE_SIGNING_IDENTITY` is set.

**Notarization: not yet, prepared.** `release.yml`'s step "Notarization
credentials (optional)" does nothing until the secrets `APPLE_API_ISSUER`,
`APPLE_API_KEY_ID`, `APPLE_API_KEY_P8` (an App Store Connect API key of the
Developer ID's team) exist; then it exports Tauri's `APPLE_API_ISSUER`,
`APPLE_API_KEY`, `APPLE_API_KEY_PATH`, Tauri notarizes and staples the app,
and the check adds `spctl --assess` and `xcrun stapler validate`
(`PONS_NOTARIZED=1`). Untried: test with a build-only run first.

## Bundled command line tools (#62)

Pons.app ships the `pons` CLI and the `ponsd` daemon, so "download the
release, open it, click Install command line tools" is the whole install.

**Bundling.** Both binaries are Tauri sidecars (`bundle.externalBin`:
`binaries/pons`, `binaries/ponsd`). Tauri wants one file per target triple
in `apps/desktop/src-tauri/binaries/` (`pons-aarch64-apple-darwin`, ...)
and copies it into `Contents/MacOS/pons` with the triple dropped, next to
the app's executable (`pons-desktop`, so no clash on a case-insensitive
disk), and signs it with the app. `--target universal-apple-darwin` builds
each arch separately (tauri-build looks for the per-arch files) and then
bundles `<name>-universal-apple-darwin`, so the release needs all three:
`apps/desktop/scripts/build-sidecars.sh --universal` builds both crates for
both arches and `lipo`s them. Sidecars rather than `bundle.macOS.files`:
they're the supported path, land in `Contents/MacOS` (so `pons` finds
`ponsd` beside itself), and are code-signed individually, which
notarization will need.

`externalBin` lives in an overlay, `src-tauri/tauri.sidecars.conf.json`,
not in `tauri.conf.json`: tauri-build runs on every `cargo build` of the
desktop crate, fails when the sidecar files are missing, and copies them
into the shared `target/<profile>/`, where a stale one would overwrite the
freshly built `pons`. So `cargo build/clippy/test --workspace` and CI never
need them, and a plain `npx tauri dev|build` still works (the app then
says the tools aren't bundled and uses whatever `pons` is on PATH). With the
tools: `npm run app:dev` / `npm run app:build` (host arch, via
`build-sidecars.sh [--debug]`, then `tauri dev|build --config
src-tauri/tauri.sidecars.conf.json`). `release.yml` runs the universal
build before `tauri-action` and passes both overlays (sidecars, release).
`src-tauri/binaries/` is ignored by git.

**Install flow.** The app finds the bundled pair beside its own executable
(`PONS_BUNDLED_BIN_DIR` overrides, for testing). Decisions are in
`pons_api::cli_tools` (unit-tested with fake bundles in temp dirs):
- *Who owns the `pons` on PATH*: a link into this app (`this_app`), into
  another copy of Pons.app (`other_app`), or anything else (`foreign`:
  `~/.cargo/bin/pons`, Homebrew, a copy).
- *Advice*: `install` (none on PATH), `update` / `relink` (links into
  another, older / not older, Pons.app), `foreign_older` (your own, older
  than the bundled one: shown with an offer), `foreign` (your own, not
  older: shown, nothing offered), `up_to_date`, `no_bundle`.
- *Install* (#145) is one click (and `pons cli install`, MCP
  `pons_cli_install`) and leaves `pons` working in a new terminal. It reads
  the **login shell's PATH** (`$SHELL -lc 'printf %s "$PATH"'`, 5 s limit,
  else the process PATH), since that, not the app's PATH, is what a new
  terminal gets. It makes a symlink in the first directory that is writable
  without a password and already on that PATH, from `/usr/local/bin`,
  `/opt/homebrew/bin` (Homebrew on Apple silicon), `~/.local/bin`
  (`PONS_CLI_LINK_DIRS` overrides the list). If none is, it links into
  `~/.local/bin` (created if needed) and appends one line, ending in
  `# added by Pons: command line tools`, to the shell's login profile:
  `~/.zprofile` (`$ZDOTDIR` honoured) for zsh; for bash the login file bash
  reads (`~/.bash_profile`, `~/.bash_login`, else `~/.profile`; never a new
  `~/.bash_profile` that would hide an existing `~/.profile`);
  `~/.config/fish/conf.d/pons.fish` for fish; `~/.profile` otherwise. The
  line is never added twice, and not at all when the profile already has a
  live line putting that directory on PATH in any spelling (`$HOME/…`,
  `${HOME}/…`, `~/…`, absolute, `fish_add_path`), such as a hand-written
  `export PATH="$HOME/.local/bin:$PATH"`. The profile is appended to, not
  rewritten, so a symlinked dotfile stays a symlink. The result then says
  "Open a new terminal window to use pons." The link points into the
  bundle, so an app update (which replaces Pons.app in place) updates the
  CLI. A link into a Pons app is replaced; a link to anything else only
  after a confirmation; a regular file never (move it yourself). The new
  link is made beside the old and renamed over it. If another `pons` comes
  first on PATH, the result says so. No sudo, ever. `ponsd` isn't linked
  (the service runs it from the bundle), so only `pons` goes on PATH.
- *Uninstall* (`pons cli uninstall`, MCP `pons_cli_uninstall`, the card's
  Uninstall button) removes `pons` links in those directories that point
  into a Pons app (dangling ones too) and every line carrying the marker
  (an emptied `pons.fish` is deleted); the person's own lines stay.
- *Status* (`pons cli status`, MCP `pons_cli_status`, the card) looks `pons`
  up on the login shell's PATH, read fresh each time, so it shows as
  installed right after Install; it also says which profile Install would
  edit (`link.profile`) and which holds the Pons line (`profile_line`).
  "Connect your agents" checks the same PATH and offers the same one-click
  Install when `pons` is missing.
- *Owner action*: install and uninstall change the person's PATH and shell
  profile, so the MCP tools refuse when the server runs for the main chat
  (`$PONS_CHAT`) or a lane agent (`$PONS_LANE`); the owner's own MCP clients
  may call them. `pons cli install` and the MCP tool use the `pons` they
  run from, which must be the one inside Pons.app (or
  `PONS_BUNDLED_BIN_DIR`); a cargo-built `pons` is refused.
- *Service*: Install service runs `pons_api::service::install` with the
  bundled ponsd (the same code as `pons daemon install --ponsd <path>`), so
  the plist's `ProgramArguments` points into the bundle. A service running
  someone else's ponsd is switched only after a confirmation. `pons` itself
  resolves its own path through symlinks, so `pons daemon install` run via
  `/usr/local/bin/pons` also picks the bundled ponsd.
- *After an update*: at launch and every 5 minutes, if the service runs
  this app's ponsd and the running daemon reports an older version than
  the bundled binary (`daemon.match` = `stale`), the app restarts the
  service (`pons daemon restart`: unload/load the plist) so the new binary
  takes over. It tries once per stale version; a failure is reported in
  the banner below (`auto_restart_error`) with a Restart service button.
- *A different daemon* (#103): if ponsd runs another binary (the running
  binary from the `version` handshake, else the service's: say
  `~/.cargo/bin/ponsd`) or another version, `daemon.match` is `different`
  and the app shows a banner, "Pons's background service is v0.2.1 (from
  ~/.cargo/bin/ponsd); this app is v0.2.2", with Use the bundled service
  (`pons daemon install --ponsd <bundled>`, then re-checks) and Dismiss
  (remembered per version and binary in localStorage). A developer's own
  daemon is never switched without that click. `cli_tools::daemon_match`
  decides; the frontend polls every 3 minutes.
- *PATH shadowing* (#103): if a different `pons` comes earlier on PATH than
  the one linked into this app (`cli.shadow`), the card says so and shows
  copyable commands to remove it: `cargo uninstall pons-cli` for one in a
  `cargo/bin` directory, and `rm <path>` (no inline comments). It also
  makes the launch panel show once per version.

**UI.** Settings has a "Command line tools" card: bundled version and path,
the `pons` on PATH (path → target, version, whose), the service (binary,
running version) with Install / Reinstall / Update link, Install service /
Reinstall / Use the app's ponsd, and Restart service. After the first-run
tour, if something needs doing, an "Install the command line tools" step
comes before "Connect your agents"; returning users get the same panel on
launch once per app version (`cliOfferedVersion` in `tours.json`). The
browser preview mocks it (`?cli=missing|foreign|installed|old-daemon`,
plus `cargo-daemon` and `restart-failed` for the daemon banner and
`shadowed` for the PATH warning).
Linking the CLI is app setup (like registering MCP), so it has no MCP tool;
the service actions do (`pons_daemon_install` with `ponsd`,
`pons_daemon_restart`).

**One version.** The Cargo workspace version (`[workspace.package]`, which
`pons --version`, `ponsd --version` and ponsd's ping report), the app's
`tauri.conf.json` and `apps/desktop/package.json` are the same number. The
`one_version_everywhere` test in the desktop crate and a step in
`release.yml` fail if they drift; bump all three together.

## Phone app (#26)

A phone is a remote control for Pons, not a place where repos live
(`apps/mobile`, Expo with expo-router, iOS and Android from one TypeScript
codebase). It talks to `ponsd` over M5's HTTP transport through
`remoteClient(url, token)` from `packages/pons-client`, the same calls the
desktop makes; unpaired, it shows the mock backend as a demo.

**Pairing.** Desktop Settings → *Pair a phone* makes a device token with the
chosen scope (read, write, admin; host-only `create_token`) and shows a QR
code of `pons://pair?url=<address>&token=<pons_…>&name=<device>` (plus
`cf_id`/`cf_secret` for a host behind Cloudflare Access). The address is
prefilled from what the host reports (remote access's `magicdns_url` or
`url` from #107 when present, else a non-loopback `--http` address) and remembered. The phone scans it (expo-camera) or takes
the same three fields typed in; it checks them with `/v1/whoami` before
saving. Tokens live in the OS keychain (expo-secure-store), one entry per
host; several hosts can be paired and switched between. Plain `http://` works
for tailnet addresses: iOS ATS allows arbitrary loads alone (iOS ignores it when
`NSAllowsLocalNetworking` is also set; raw Tailscale IPs
like `100.x` can't be named in ATS exceptions) and the client itself only
sends plain `http://` to loopback, `ts.net` and Tailscale addresses;
Android allows cleartext.

**Screens.** Projects; a project (main chat, waiting approvals, running
agents, lanes, recently landed, issues, history and cost, chat sessions);
the main chat (read, send, queue while a turn runs, stop, inline approvals:
allow, always allow, deny); chat sessions (end with handoff,
start over, read old sessions); a lane (intent, provenance, agent, handoff
note, readiness, checks, files and a read-only diff, approve protected
files, add to the landing queue, remove, sync, test and land); a lane's agent
chat (follow-ups, stop, with the raw log as fallback); start an agent;
issues (list, read, comment, close/reopen, new); an inbox (every waiting
approval across projects plus the notifications seen while open); agents
across projects; settings (hosts, pushes, the host's notify switches,
paired devices: the owner renames, changes access of and removes any device,
other tokens see and rename or remove only themselves; removing this phone
also forgets the host).

**Live updates.** `connectEvents` reads `GET /v1/events` over
XMLHttpRequest (React Native's fetch can't stream) while the app is in the
foreground, reconnecting with backoff (1 s doubling to 30 s, jittered) and
stopping on 401/403; screens reload on matching events and poll slowly
otherwise. Lane agent chats are polled (`agent_chat_log` with `since`).

**Pushes.** Turning pushes on asks permission, gets an Expo push token for
the EAS project (`extra.eas.projectId`) and registers it with that host
([Phone pushes](#phone-pushes-26)); a tap opens the lane, chat or inbox.

**Roles.** The phone acts as `human:<device name>`; the host records the
authenticated principal either way. Approvals need an admin token (owner);
chatting, starting agents and landing need write.

**Left on the desktop.** Running the landing queue and syncing issues
(not remote ops yet); secrets, git credentials and anything needing the
host's file pickers or keychain; agent and library settings; previews;
publishing PRs; `why`/`ask`.

Why not Tauri's mobile target: a desk-sized UI isn't what a phone needs,
and push notifications are easier in Expo. The desktop stays on Tauri
because it needs the Rust engine in-process; the phone never runs it.

### Phone chat navigation and activity

Switching chat or host retires outstanding and queued polls and callbacks.
The new client opens its own session with a fresh cursor and decision revision.


In Chats, General stays above a divider and the scrolling project threads.
Idle chats show only their names. A project name opens its main chat and
Overview opens the project details. Running agents are nested under
their project, with previous agent threads available on demand. Duplicate
project names show paths. The chat header keeps the model and approval mode
visible. Details contains watches, session controls, cost and context.

The phone summarizes tool activity from transcript fields locally. Successful
agent turns fold intermediate progress and keep the reply visible. Project
updates fold repeated watch instructions. Reports show the final answer when
available, separate activity from warnings and support older combined logs.
Pending questions, approvals, errors and running command controls stay visible.

## Devices (#134)

The owner's other machines (a Mac Studio, a Windows laptop, ...) join the
host that has the repos (an always-on Mac mini running ponsd) so work can
run on them. Lane checks come first; agents, builds, previews and deploys
use the same routing later. Machines live in the app under **Shared assets ›
Machines** (Settings › Machines links there), on the phone under Settings ›
Machines (read only), in `pons device ...` and in the `pons_device*` MCP
tools.

**Two ways to connect.**

- *Over SSH* (`pons device add-ssh <target> [--name]`): any machine the
  owner can `ssh` to, whether or not it is on the tailnet. The target is an
  alias from `~/.ssh/config` (`flowform-lab-server-agent`) or
  `user@host[:port]`; it is checked so `ssh` can't read it as an option.
  Pons runs the system `ssh` with `BatchMode=yes` (and `-T`,
  `ConnectTimeout`, `ServerAliveInterval`): it uses the owner's agent, keys
  and config, never prompts, and stores no password or private key. A host
  key the owner hasn't accepted fails until they `ssh` in once. Adding
  connects and detects the machine: a POSIX script first (`uname`, cores,
  memory, tools on PATH plus `~/.cargo/bin`, Homebrew; Git Bash counts as
  `windows` with `sh`), else PowerShell (Windows' OpenSSH server with cmd
  or PowerShell as its default shell): scripts go as `powershell -NoProfile
  -NonInteractive -EncodedCommand <UTF-16LE base64>`, so neither shell's
  quoting applies, with `%USERPROFILE%\.cargo\bin` put on Path. The shell
  (`sh` or `powershell`) is saved with the machine. The machine needs `git`.
- *Paired over Tailscale* (ponsd on both): on the host, `pons device code`
  (or *Pair over Tailscale* in the app, with a QR code) makes a join code
  `pons://device?url=<host>&token=ponsjoin_…&host=<name>`. On the new
  machine, with Tailscale signed in and `pons daemon serve-remote
  --tailscale`, `pons device join '<code>'` makes the token the host will
  use there (scope `admin`, purpose `device-runner`), and posts its name,
  tailnet URL, that token and what it is to `POST /v1/devices/join` with the
  join token as the bearer. The host uses up the join token, calls the
  device back at `/v1/device/info` with the token it sent (so a join only
  succeeds for a URL that answers with it), and saves it. A refused join
  revokes the token it made.

**The registry** is `~/.pons/devices.toml` (0600, on the host): name,
connection (`ponsd` or `ssh`), URL or ssh target and shell, the owner's
labels, and what the machine reported. A ponsd device's token is a raw
keychain item (`device:<id>:token`) outside the secrets broker, like cloud
host tokens: never listed, granted, injected or returned. Names are unique
(`studio`, else `studio-2`); `local` and `label…` are reserved.
`pons device rename` (routing rules follow), `pons device label <name>
--add fast --remove x` and `pons device rm` (a ponsd device is also asked to
revoke the host's token through `POST /v1/device/leave`; an unreachable one
keeps a token nobody holds) edit it.

**Labels.** Automatic ones come from the machine: os (`macos`, `linux`,
`windows`), arch (`arm64`, `x86_64`), `cpus:N`, `mem:NG` and each tool
found (`cargo`, `node`, `npm`, `pnpm`, `bun`, `deno`, `go`, `python3`,
`docker`, `swift`, `java`, `git`, `xcode`); the owner adds their own.

**Online or not.** ponsd polls every machine every 30 s
(`$PONS_DEVICE_POLL_MS`), in parallel: a ponsd device's `/v1/device/info`
with its token (which also refreshes its labels), an SSH machine's `ssh
<target> echo pons-ok` (5 s connect timeout). Results go to
`~/.pons/devices-state.json` (online, checked, last seen, error); a change
goes out on `/v1/events` as `{"type": "device", "device", "online"}`.
Lists use the saved poll when it is under 90 s old, else probe; `--probe`
always does.

**Routing.** Per repo and kind of work (`checks` for now), an ordered list
of targets: a device name, `label:<label>` (any machine with it) or
`local`. `pons device route --checks studio --checks label:macos` means
"the Studio, else any macOS machine, else here". The first target with an
online match wins; `local`, no match, or every match offline runs locally,
and the outcome says why (`routing`: `on studio (rule studio)`, `fell back
to local: studio is offline`). Rules live in `devices.toml` keyed by repo
root, not in the tracked `pons.toml`, so a lane can't change where it is
tested. Choosing a device decides only where a run happens: an online
machine that was just polled is used as is, anything else is probed first.

**Running checks on a machine.** `pons_api::test` (so `pons test`, `pons
land --test`, the landing queue, the queue-exit flow and the phone's
`test` op) prepares the plan as before, then applies the repo's rule:

- Only command checks (`run = "..."`) go to machines; testing agents still
  run on the host. Checks that need secrets (`[secrets] needs`) run on the
  host: machines never receive secret values.
- *ponsd*: the host `git push`es the lane's exact commit to
  `<device>/v1/device/git/<repo key>` (ref `refs/pons/check`; the token goes
  to git as an `http.<url>.extraHeader` through `GIT_CONFIG_*`, never on a
  command line or in `.git/config`), starts a job with `POST
  /v1/device/run` (`{repo_key, commit_id, lane, change_id, intent,
  checks}`), and polls `GET /v1/device/jobs/<id>?since=<offset>` every
  400 ms for log text and, at the end, results. The device checks out the
  commit in its scratch repo and runs each check with `sh -c` and the same
  timeouts as local runs.
- *SSH*: the host asks what the machine has (`refs/pons/check`), bundles
  only what's new (`git bundle create <ref> ^<base>`, all of it the first
  time) and streams it on ssh's stdin into the scratch repo there (`git
  fetch` from the bundle). Then one ssh session checks out the commit and
  one per check runs it (`sh -c` on POSIX; on Windows a `check.cmd` run with
  `cmd /d /c`), with output streamed back as it's printed. An ssh exit of
  255 is an error, not a failure; closing the session stops the command at
  the timeout.
- *The scratch repo* is `~/.pons/device-work/<repo key>/checkout` on the
  machine (`%USERPROFILE%\.pons\device-work\…` on Windows), key
  `<host>-<repo folder>-<hash of the root>`. It has no remotes and is only
  ever pushed or bundled into by the host. The same path is reused, cleaned
  with `git clean -ffd` (not `-x`) after the checkout, so ignored build
  output (`target/`, `node_modules/`) stays as a per-repo cache, and
  `$PONS_DEVICE_CACHE` (`…/<repo key>/cache`) is there for anything else.
  Checks also see `PONS_DEVICE=1` besides the usual `PONS_CHECK`,
  `PONS_LANE`, `PONS_CHANGE`, `PONS_INTENT`. A ponsd device runs one job per
  repo at a time.
- *Logs* stream to the caller as they arrive (`pons test` writes them to
  stderr; `pons_api::test_with_log` takes a sink).
- *Results* are the lane's check results, recorded through `CheckRecord`
  exactly like local ones (keyed on tree and parent, so land checks and the
  queue use them unchanged), with tester `device:<name>` and the summary
  ending `on <name>`. `TestOutcome` gains `device` and `routing`.
  `~/.pons/device-runs.json` keeps the last 50 runs per host (running, pass,
  fail, error) for the lists. If a machine can't start the run (push or
  bundle refused, unreachable), the checks run locally and `routing` says
  why; if it goes away mid-run (60 s without an answer), the checks are
  recorded as `error` on it.
- *Hook for GitHub check runs (#135):* every `CheckRecord` emits
  `{"type": "check", "repo", "run": CheckRun}` on `/v1/events`, where
  `pons_api::devices::CheckRun` is `{repo, lane, change_id, commit_id,
  tree_id, parent_id, device, passed, results}` (`device: null` for the
  host).

**Security: only the owner drives this.**

- Only the owner adds machines or changes routing: the CLI (the local OS
  user), the app, and MCP tools that need `confirm_human: true` and refuse
  a server whose `$PONS_ACTOR` is an agent (`pons_device_code`,
  `pons_device_join` (code from an environment variable, never an
  argument), `pons_device_add_ssh`, `pons_device_remove`,
  `pons_device_rename`, `pons_device_label`, and `pons_device_route` when
  it changes something). Agents and the main chat can list (`pons_devices`,
  `pons_device_route` without changes) but can't add machines, change
  rules, or pick a machine any other way: `pons_test` has no device
  argument. Over the remote transport the only device operation is the
  read-only `devices` op; pairing, removal and routing are host-only like
  tokens.
- Join codes are made by the owner on the host, work once and expire after
  ten minutes (`~/.pons/device-joins.toml` keeps only a hash and the
  expiry). Expired and used codes are refused with the same message, and
  failed joins count toward the per-client rate limit.
- A device runs work only for the owner's own host: `/v1/device/*` accepts
  only a token with purpose `device-runner` and scope `admin` whose
  principal is an owner in `permissions.toml`; a phone's or any other
  token, even admin, gets 403, and a `device-runner` token gets 403
  everywhere else.
- Devices answer `/v1/device/*` and `/v1/devices/join` only from tailnet
  peers and loopback, whatever the listener's mode, and never through a
  proxy (a `Cf-Connecting-IP`, `X-Forwarded-For` or `Forwarded` header is
  refused). Device URLs must be a `.ts.net` name, a Tailscale address or
  loopback. SSH machines may be anywhere `ssh` reaches: ssh authenticates
  and encrypts them.
- Machines run only trees from the owner's repos: the commit comes from a
  lane of a repo on the host, pushed or bundled by the host into a scratch
  repo with no remotes; the runner refuses a commit that isn't already
  there and never fetches.

**Windows as a ponsd host.** A Windows machine joins over SSH, or by running
ponsd itself ("Windows", below). The device protocol is the same everywhere
(JSON over HTTP, git smart HTTP).

**Not yet.** Routing for agents, builds, previews and deploys; several
checks in parallel across machines; cancelling a remote run from the
caller; streaming a ponsd device's log by SSE instead of polling; removing
old scratch repos; an `org` network provider.

## Your machines (L117)

The owner's computers on one Tailscale account connect to each other with no
codes or commands, and a machine's desktop app can work on another's projects.
This is apart from Devices (#134), which are machines that run checks for a
host. Access is fully automatic, commands included, for every computer on the
owner's account except those labelled `shared`: the owner chose that over
approving each one.

**Finding them.** Every 30 s (`$PONS_MACHINES_POLL_MS`) ponsd reads `tailscale
status --json`, keeps the nodes of this node's own user (no tags, no phones),
and asks each online one for `/v1/health` at its tailnet IP, so MagicDNS isn't
needed. All of them use the same port (7878, or this machine's `port`). What
doesn't answer as Pons isn't listed. ponsd then enrolls, reads the machine's
`repos` op, and saves it all in `~/.pons/machines.json`, which is all that
lists read: offline machines keep their last known projects, and an entry is
taken as offline after 3 minutes without news. One whose Tailscale key expired is
listed as offline and not asked. Looking for others doesn't
depend on this machine's own remote access: Off only stops serving.
Project replies must match the repo-list schema and carry a nonempty path
on that machine; malformed entries are never handed to the app, including
from an older cache.

**Getting in** (`POST /v1/peers/enroll`). There is nothing to present: the host
runs `tailscale whois --json` on the connection's own address. All of this must
hold, and any failure to find out refuses:

- both ends of the connection are Tailscale addresses (so not loopback, which
  is also what `tailscale serve` and tunnels look like), and Cloudflare Access
  isn't configured;
- no proxy headers (`cf-*`, `x-forwarded-*`, `tailscale-*`, `forwarded`, `via`,
  `x-real-ip`) and none of a browser's (`origin`, `referer`, `cookie`,
  `sec-*`); `x-pons-peer` is there, and `Host` is a Tailscale IP, so a web page
  can't do it, not even by DNS rebinding;
- the node has this node's user ID, no tags, the same tailnet and an unexpired
  key (neither `Expired` nor a past `KeyExpiry`, in `status` or `whois`), and
  isn't shared in from another tailnet or this machine itself. A tagged host,
  or one whose own key expired, lets nobody in;
- it isn't excluded or removed (below).

**The token** has purpose `peer`, scope `admin` and the node's stable ID; there
is one per node, and enrolling again replaces it. The host keeps its hash, the
caller the token itself in its keychain (`peer:<node>:token`; only if the answer
says it's from that node), outside the
secrets broker like device tokens: never listed, logged, or given to agents.
Every use repeats all the checks above (Tailscale's answers are kept for 5 s;
labels and removals are read each time), and the node must be the token's, so a
copy is no use on another machine. An open `/v1/events` is checked before each
event and every 5 s. The token is an owner's device on `/v1/rpc`, `/v1/op` and
`/v1/events`: `permissions.toml` applies by its name, actions are recorded as
`human:<machine>` whatever the request says, and what is host-only stays so. It
gets 403 on `/v1/device/*` and `/v1/git/*`.

**Sending to one.** Whatever goes to another machine (a token, a request,
asking for access or for exclusions, following events) goes through
`pons_api::machines::outbound`, the only code that connects to one. An address
in `machines.json` proves nothing: it may be another machine's by now. So
before anything is written, local Tailscale must say that the address is the
machine's that's meant, by its stable ID, and the rules for getting in must
hold for it (one implementation, `machines::trust`). Not being able to find out
refuses. The app shows `Nothing was sent to <machine>: <why>`, and it isn't
tried again by itself or run here.

- It's checked before connecting, so that a wrong machine isn't even knocked
  at, and again once connected, before writing. The second is what counts:
  both `tailscale status` and `whois` must have been started after that
  connection was made. Each request has a connection of its own, which nothing
  else can write to, so this goes for every request, event stream, reconnect
  and retry. A hung CLI is given 5 s, then nothing is sent.
- The two run at once, which costs a request 0.1 to 0.2 s. Requests made
  together share them: one asks at a time, and those who connect meanwhile wait
  for the next one, which is asked for all of them, because the one under way
  began before they connected. An answer's age counts from when it was asked.
- It connects from the address Tailscale says this machine has (not the one in
  `machines.json`), with no proxies and no redirects: with Tailscale off a
  token isn't sent to whoever has the address on the local network.
- Everything else (the check before connecting, what comes in, listening to
  events, `/v1/health`) uses Tailscale's answers for 5 s; any change in
  `tailscale status` drops them all. "Can't say" is kept for 1 s. Labels and
  removals are read each time.
- Events being followed are checked every 5 s and before each is passed on.
- After a 401 the first check, too, asks Tailscale anew.
- The app does all this itself, so it doesn't depend on this machine's ponsd
  running or being as new.
- Only `/v1/health`, with no token or body, goes to a machine on `tailscale
  status` alone, also to one that's kept out, to list it.

**Shared machines.** A machine with the owner's label `shared` (`pons device
label <name> --add shared`) gets into none of the others. Its device is matched
to a tailnet node by its URL's or SSH target's host (MagicDNS name, short name
or IP, also after `ssh -G`), or by the hostname it reported if those match
nothing, and is then kept by stable ID in `~/.pons/peers.toml`, so renaming or
forgetting the device doesn't let it in. Taking the label off does.

The label is on one machine, so machines tell each other (`GET
/v1/peers/exclusions`), at every poll and, before one lets in a node it has no
token for, right then from every other one that's online. Each keeps what it
heard, by the machine that has the label (the origin). A machine may pass on
others' claims only if it's been let in here, and passing on only ever adds;
only the origin lifts its own, or the owner with `pons machines allow`. An
excluded machine has no say, and of two that exclude each other the first heard
wins. If `peers.toml` can't be read, nobody gets in. If exclusions heard
while asking around can't be saved, enrollment fails too: a readable old
file cannot stand in for a newly received exclusion.

**Removing one** in Paired devices (or `pons remote token revoke`) sticks: it
can't enroll again until the owner allows it: **Allow again** in Shared assets ›
Your computers, or `pons machines allow <machine>`. The list says so
(`removed`), and has such a machine even if it can't be reached from here. This
one doesn't use it either: nothing is sent to it, and its projects aren't listed.

**In the app** (`apps/desktop/src-tauri/src/machines.rs`): commands `machines`,
`machine_pons` (a request to its `/v1/rpc`), `machine_op`, `machine_allow` and
`machine_general` (where General lives);
events `pons://machine-event` `{machine, event}` (each one's `/v1/events`,
reconnecting with backoff) and `pons://machines-changed` (checked for every
2 s; also when an event stream reconnects). A request may take up to an hour,
for long polls and checks; only connecting has a short limit (5 s), and TCP
keepalive ends one within a minute when the machine sleeps or drops off the
network. As each request has Tailscale asked, the views don't poll a project
elsewhere every few seconds as they do one here (`usePoll`): they reload up to
3 s after one of its events, all at once, and otherwise every 30 s; a chat is
followed by long polls at least 1 s apart. Nothing is queued, and a request is sent again only after a 401, which means it wasn't
run. One that loses its connection is an error and may have run.

*Projects elsewhere* are one string in the UI, `@machine:<id>:<path there>`
(`machineRoute.ts`), so whatever is kept per project is per machine too.
`api.ts` sends each command about one to that machine (`pons` as
`machine_pons`, a fixed list as `machine_op`); any other is refused, never run
here, where the same path may be another project. As a second line, the app's
`pons` command and ponsd (socket, `/v1/rpc`, `/v1/op`) refuse a `repo` starting
with `@machine:`.

*What you see.* Other machines' projects are in the sidebar, with their chats,
lanes and decisions. Shared assets has **Your computers**, with each one's
state and **General lives on**, above the machines that run checks. While one is away its projects stay
listed and anything sent there fails at once; when it's back, what failed
reloads. The app shows no notifications for other machines.

*Not for projects elsewhere yet.* Show in Finder, Open in Terminal, Remove from
list, lane previews, red trunk and revert, publishing, syncing issues, running
the queue, and starting an agent from an issue. Dropped files are refused
(attached and pasted ones work, 2.8 MB together, as a request is at most 4 MB);
sent images open, other sent files don't. Messages to a lane's agent are text
only, with no change of model. Test & land can't waive secret findings (Land
without checks can).

The UI needs an owner's rights there (`shell`, `settings`, `approve`). A machine
has them unless that host's `permissions.toml` gives it, or `*`, a lower role.

**Agents.** Sending to another machine (`pons_api::machines::{rpc, op,
follow_events}`) is for the app, and for ponsd on the machine General lives
on, for General's few tools there ([General chat](#general-chat-l112),
"Projects on the owner's other computers"). No other CLI command, MCP tool or
ponsd request does it, and it refuses inside a chat or lane agent, as do
`pons machines allow`, `pons machines general` and changing the `shared`
label. Agents can list (`pons_machines`).

### One General

There's one General chat for all the owner's machines. It lives on one of them,
its **home**; on the others the General row opens that same chat, like a
project's elsewhere. Nothing is copied or merged. Its agent works in its own
machine's projects, and directs the other machines' through their main chats
(release B part 2, [General chat](#general-chat-l112)).

**Which one** (`pons_core::general_home`, with the rules in `next`). It settles
by itself, the same on every machine: where General was first used. That's when
its first turn started; a General that's never been used doesn't count, so with
none used it's the machine where the first message is sent.

- It isn't settled on a machine on its own, or whose others all have an older
  Pons: each then has its own General, as before. One that hasn't said when its
  General was used (older, or not yet reached) holds it up for 10 minutes at
  most. An offline machine that has said so before counts.
- Once settled it stays, whatever sleeps, restarts, joins with an older
  history or gets a message. Each machine keeps `{node, name, used, version}` in
  `~/.pons/general-home.toml` (0600), and says it in `GET
  /v1/peers/exclusions`, as `general: {first_used, home}`, at every poll. A Pons
  from before this ignores that, and doesn't say it (`one_general: false`).
- Two machines that settled apart agree on the one with the higher `version`,
  then the lower `used`, then the lower `node`. What settles by itself has
  version 0. The owner's choice has the time it was made, or one more than
  what it replaces.
- The owner chooses another in Shared assets › Your computers › **General lives
  on**, or `pons machines general <machine>`. That moves nothing: the chat on
  that machine becomes the one. Only a machine whose Pons knows about this.
- An excluded, removed or Windows machine is never it. If the home becomes one,
  another is chosen, which outranks it; with no other that can be, each has
  its own until it's allowed again. A machine only takes a home from
  a machine that isn't kept out, and only one on the owner's account. A machine
  that signs in to Tailscale as a new node stays the home.

`machines` lists it as `general_home`, also when Tailscale doesn't.

**In the app** it's `@machine:<id>:@general` (`generalHomeRules.ts` decides,
`generalHome.ts` keeps it), so drafts are kept for it apart from this computer's
own. Until the machines are listed no chat is shown, rather than the wrong one.
A failed first read leaves that choice unknown and is retried; only a
successful empty list means this computer is alone. A failed refresh keeps
the last known list and home.
Unreadable home or exclusion metadata makes that read fail too; it must not
be reported as an unset home or overwritten by a new automatic choice.

- *This computer's own* General, if it has messages, is under **This computer's
  General** in the top bar. It isn't deleted, and its approvals are still listed.
- *The home is away.* The chat keeps what was loaded, says `<name> is offline`,
  and sends and queues nothing. **Use this computer's General for now** (kept on
  this computer, `pons.generalForNow`) switches to this one's own until **Go
  back**, which can also be asked for ahead (**Go back when it's online**).
  It ends when the home changes.
- *Links and Run here.* What General's agent names is on its machine, so links
  open there, and Run here says where it runs.
- *What waits* (`waiting.ts`): `general_waiting` from every connected machine,
  with the ordinary `chat_answer` (a secret request: `chat_secret_fill` or
  `chat_secret_decline`) to the one that asked. This one's every 2 s,
  another's 3 s after its chats' events and otherwise every 30 s. A machine that's
  away or has an older Pons isn't in it.
  A failed read alone uses the 30 s retry interval, not the event interval.
- *Expiry* (`hostClock.ts`) is by the time of the machine that asked, never this
  one's clock: which cards show, their countdown and their order. The app keeps
  how far each machine's `host_now` is ahead of its own count of the time
  since it started. That count goes on during sleep and ignores a clock that's
  put back; one put forward looks like sleep until the next read, which comes at
  once. An answer took some time, so it only corrects what's outside what it
  could mean: slow and late ones move nothing. `created_at` stays as that machine
  has it, for `asked_at`. A machine that doesn't send `host_now` (an older
  Pons) says itself what expired, and its cards don't count down.
- *Decisions*: every General that can be asked has its own on the Decisions
  page and in its count, whichever is the home and also "for now": this
  computer's, and each connected machine's (not Windows). Each is labelled with
  its machine and opens and answers there. A hidden sidebar row per General reads its
  status like a project's: every 5 s here, every 30 s and within 3 s of its
  events elsewhere. One answered here doesn't come back with a late read.
- Browser preview: `?machines=two`, with `&general=here|own|unsettled`,
  `&waiting`, `&clock=-31` (the mini's clock, in minutes), and
  `ponsMachineOffline("mini")` in the console.

Phones keep to the machine they're paired with, and its own General.

### Threat model

Trusted: Tailscale's word on whose node an address is, the
owner's Tailscale account, and everything running on the machines that aren't
`shared`. Kept out: other users of the tailnet, tagged nodes, nodes shared in,
shared machines, web pages, anything through a proxy, and copied tokens. What
remains:

- *It's the machine that's trusted, not the program.* Tailscale can't tell
  programs apart, so any on one of the owner's machines (another OS user, a
  container, an agent with a shell) could enroll at another machine by hand and
  act as the owner there. Pons gives agents no way to do it, but a shell is one.
  That is what the `shared` label is for.
- *So is what's behind it.* If one of the owner's machines is a subnet router
  that passes a local network's traffic into the tailnet as its own, whatever is
  on that network counts as that machine.
- *The only machine that knows a label can't be asked*: it's offline, has
  remote access off or not on Tailscale, or runs a Pons from before this. If no
  other machine has heard it either, the shared machine gets in, and is cut off
  once the label is heard. What it did meanwhile isn't undone.
- *A `shared` device that matches no tailnet node isn't excluded.* One that
  signs in again as a new node has a new ID and is excluded by its name, if
  that's the same.
- Getting in goes by answers up to 5 s old, so a machine that leaves the
  account can get in that much longer, and its events be followed for 10 s.
  Sending doesn't: only what changes between Tailscale's answer and the write
  right after it is missed, or what this machine's Tailscale hasn't heard yet.
  A request already running finishes.
- An older ponsd doesn't know `peer` tokens and takes one for an ordinary admin
  token that works from anywhere. Revoke them before downgrading.
- Remote access is now on by itself, so others on the tailnet can reach the
  port and try tokens (rate limited).
- *General's reach* (release B part 2) is its home ponsd's: what that ponsd
  is asked on its socket for General goes to the owner's other machines. Pons
  gives only General's run a way to ask, but ponsd trusts the local OS user
  (until runs are sandboxed), so a program there running as the owner could
  ask too. It gets no more than General: a message to a project's chat, which
  is recorded as General's and can't approve anything, and reads.

### Tests

`apps/daemon/tests/peers.rs`, `machines.rs`, `machines_app.rs` and
`machines_general.rs` run
real `ponsd`s on loopback with a fake Tailscale CLI. `machines_outbound.rs` and
`machines_destination.rs` send to a listener that must get nothing when the
machine isn't the one meant. `machines_app.rs` makes the
app's requests, with a project at the same path on both machines.
`machines_general.rs` has both settle on one General, one of them after a
Pons that doesn't know about it, and uses it from the other.
`machines_general_elsewhere.rs` has General on one machine see, message,
read, watch and hear from a project on the other, and be refused when that
one is offline, older or shared, and when asked through another machine,
and has the other machine's `general_send` and `chat_send` as General to a
project on General's own machine refused before anything is queued (only
the home relays unchecked) while the owner's own goes;
`apps/cli/tests/chat.rs` has every run but General's refused a reference,
and General's ordinary `chat send` checked by the CLI and MCP;
`general_send_check.rs` has ponsd's socket and `/v1/rpc` refuse General's
`chat_send` and `general_send` to an unwatched project before queueing. The ops are
in `apps/desktop/src/machineRoute.fixture.json`, which the app's own test checks
against what it sends. `$PONS_TEST_TAILNET` maps tailnet addresses
to loopback ones and lets a loopback connection say where it's from
(`$PONS_TEST_TAILNET_FRESH_MS`: how long answers are used); release
builds don't have the code (`cfg(debug_assertions)`).

## Windows

Pons builds on Windows (#150), and that's the goal: `pons`, `ponsd` and the
desktop app compile, and the tests pass. **Status: built and tested by hand on
one Windows 11 laptop (2026-12-07); not yet in CI.** Running it there is
possible but not a goal. Everything that differs between operating systems is in
`crates/pons-platform`; other crates ask it instead of using `libc`,
`std::os::unix` or Windows APIs. A permission, token or keychain path that fails
on Windows is an error, never a silent fallback.

**Not supported on Windows** (each says so): ponsd as a background service
("Service", below), Claude Code and Codex lane agents (below), and in the app
opening a terminal, a file's folder or a link. The app has no installer there.
**Not tested:** access from another account (pipe, files), elevated and normal
runs of the same person meeting, disks without access lists, and using the app.

| | macOS, Linux | Windows |
|---|---|---|
| Local transport | Unix socket, 0600 | named pipe `\\.\pipe\pons-<SID>`; a `$PONS_SOCKET` that is a file path becomes `pons-<SID>-<hash of the path>` |
| Owner-only files | mode 0600 / 0700 | protected DACL with one entry, the user |
| Randomness | `getrandom` | `getrandom` |
| Home | `$HOME` | `%USERPROFILE%` |
| Process trees | process group, `kill` | Job Object, `TerminateJobObject` |
| Background wrapper | an `sh` script | hidden `pons supervise` (a person never runs it; no MCP tool) |
| Stopping ponsd | SIGTERM, Ctrl-C | Ctrl-C, closing its window, logoff, shutdown |
| Shell for checks, previews, deploys, `!` | `sh` (`!`: `$SHELL`) | `cmd`, or `$PONS_SHELL`, or `shell` in `~/.pons/machine.toml` |
| Secrets | `security`, `secret-tool` | Credential Manager |
| Service | launchd, systemd | none |
| Names differing only by case | probed per folder (APFS: one file; ext4: two) | probed (NTFS: one file); see "Paths that differ only by case" |

- **Pipe.** The daemon creates the first instance or fails, refuses remote
  clients, and sets an owner-only DACL. The name could be claimed first by
  another process, so the client checks that the pipe's owner is its own
  account before it sends anything, and lets the server identify but not
  impersonate it.
- **Owner-only files** are opened through `pons_platform::private` (`create`,
  `append`, `write`), which makes them private as they're created. Nothing makes
  an existing file private: until then someone else could have opened it, and on
  Windows an open handle keeps its access. Attachments, chat prompts, briefings,
  transcripts and `chat.json`, logs (agents, previews, chats, `!` commands,
  checks, device jobs, the queued exit's deploy, the chat and agent workers) and
  the broker's file backend all use it.
  Copies of private text in metadata use it too: agent runs and queues, tasks,
  preview and `!` command records, turn history, session summaries in
  `session.json`, and the queued exit's report. Empty locks and exit codes
  contain no such text and keep the directory's permissions. On Windows
  `create` replaces an old file, `append` refuses one that isn't already
  owner-only, and both check that the access list took (FAT ignores it). On
  macOS and Linux an old file is set to 0600 when it's opened; failing to is an
  error.
- **Processes.** A command the caller waits for (checks) starts suspended, joins
  a job and is resumed, so nothing it starts escapes. A background command
  (agents, chat turns, previews, deploys) runs under `pons supervise`, which puts
  itself in the job `Global\pons-tree-<pid>` so any later `pons` can stop it by
  pid; if it can't make the job, the command doesn't start. What a command left
  running ends with it. If the parent's job forbids detaching a background
  command, starting it fails explicitly; it must not silently stay in the
  parent's job. Jobs that forbid it: Task Scheduler's and cargo's. A background
  command doesn't inherit its starter's own input and output, or whoever reads
  that output would wait for the command to end; and git never gets Pons's input,
  which under `pons mcp` is being read (git hangs).
- **Stopping** on Windows succeeds only once the job is empty and its wrapper has
  ended, within 5 s. Access denied, a job that won't end, and a running wrapper
  whose job isn't there yet (it's starting; also a pid that now belongs to
  another program) are errors. Then nothing is recorded: no exit code 143, the run
  or turn still counts as running, its approvals stay pending, a `!` command
  isn't marked stopped, and a task (`task rm --stop`), lane or chat session isn't
  removed or archived. `pons-api`'s `stopping` is the only place that writes 143.
  PID liveness also treats an access error as possibly running, so it cannot
  skip the stop and hide its failure. On macOS and Linux, signalling a process
  group still never fails (the existing best-effort behavior).
- **Shells.** `cmd` (`/d /s /c`) takes one line; a command of several lines is
  refused with a message. `powershell` and `pwsh` get it encoded and exit with
  the last command's status. `sh` is Git Bash's, on PATH.
- **Service.** There isn't one: `pons daemon install`, `uninstall` and `restart`
  are refused with "run `ponsd` in a terminal". A scheduled task at logon was
  tried and removed: Task Scheduler keeps ponsd in a job that forbids detaching,
  so it couldn't start background commands.
- **Paths.** Canonical paths lose the `\\?\` prefix; paths in scopes, reviews
  and the API use `/`. Lane names and repo keys Windows can't store (`con`, `a:b`, a trailing dot) are refused.
  On Windows, `C:\...` is a local path, not an SSH remote. Unix keeps treating
  single-letter hosts as SSH remotes. `core.autocrlf` becomes jj's
  `working-copy.eol-conversion`, so Pons writes lane files with the line endings
  git would.
- **Tests.** Integration tests that drive `sh` fakes are `#![cfg(unix)]`. The test
  kit also sets `USERPROFILE`, `PONS_SOCKET` and `PONS_GH` there, so tests don't
  touch the real home, ponsd or `gh`.
- **Claude Code** isn't started on Windows, by the chats or as a lane agent: its
  deny rules (the main checkout, Pons's own state) are written as paths, and in
  Full access they don't hold. Tried with Claude Code 2.1.282: a rule written
  `//c/Users/…` (or `//C/…`, `C:/…`, `C:\…`; not `//C:/…` or `/C:\…`, which match
  nothing) stops Edit, Write and NotebookEdit in every approval mode for the usual
  spellings: either slash, drive letter or folder in any case, `/c/…`, `..`,
  relative. But the same file spelled `\\?\C:\…`, `\\.\C:\…`, with an 8.3 short
  name (`ARONMI~1`) or through `\\localhost\C$` is written in Full access, and not
  even a rule denying everything (`//**`) stops `\\.\`. In Ask those spellings ask
  first; in Auto its classifier decides (not tried). `paths::claude_rule` is an error there, so the settings that
  hold the rules can't be built; an agent start or queue says so before making a
  lane, a chat message gets a failed turn that says so. To lift it, every
  spelling must be refused: say by a `PreToolUse` hook that resolves the path
  first, or by not offering Full access there. Testing agents and `pons ask`
  don't use those rules (they run their separately configured commands).
- **Codex lane agents are also refused on Windows**, before creating a lane or
  queueing a run, and again at spawn for saved queues and retries. The laptop's
  Codex 0.150.1 `workspace-write` probe with `windows.sandbox = "unelevated"`
  refused shell writes outside the lane, in the home and in `.git`; without
  that setting it ran no commands. That does not verify Pons's complete launch
  policy: native `apply_patch`, the `"elevated"` sandbox and Auto's escalations
  weren't tested, and Full access explicitly passes
  `--dangerously-bypass-approvals-and-sandbox`. [OpenAI's Windows sandbox
  documentation](https://learn.chatgpt.com/docs/windows/windows-sandbox) likewise
  says Full access is not confined to the project. To lift the refusal, enforce
  and verify a Windows launch policy that protects the main checkout and Pons's
  state for shell and native edits in every offered mode, including alternate
  path spellings. No environment override. Unix agent modes are unchanged.

**Limits.** No chats or Claude/Codex lane agents yet (above). Once there are, a chat
turn is always its own process (no live input; that needs a FIFO). Agent CLIs
installed by npm (`claude.cmd`) can't take prompts of several lines: install the
native one. `pons cli install` and desktop notifications don't work. The desktop app isn't ported (`terminal.rs`).

## Decisions log

| Date | Decision |
|---|---|
| 2026-12-01 | Rust; Cargo workspace monorepo (`crates/`, `apps/`, `infra/`). |
| 2026-12-02 | The app bundles `pons` and `ponsd` (#62) as Tauri sidecars in `Contents/MacOS`, from an overlay config (`tauri.sidecars.conf.json`) so plain cargo builds never need them; universal binaries are `lipo`'d in `release.yml`. "Install command line tools" symlinks `/usr/local/bin/pons` (or `~/.local/bin/pons`, never sudo) into the bundle so updates carry the CLI; a person's own `pons` is shown and never replaced without asking (regular files never). The service runs the bundled ponsd (`pons daemon install --ponsd`), restarted by the app after an update. One version for the workspace, the CLI, ponsd and the app, enforced by a test and the release workflow. |
| 2026-12-01 | Build on jj-lib with its git backend; pin the exact version. |
| 2026-12-01 | Metadata in SQLite; provenance duplicated into git trailers. |
| 2026-12-01 | Lanes live outside the repo (`~/.pons/lanes/<repo id>/`) so tools scanning the repo don't see them. |
| 2026-12-01 | The main checkout's git HEAD is detached at init, as in jj colocated repos. |
| 2026-12-01 | Remote access goes through T3 Code first (MCP on the host); a direct transport comes later. |
| 2026-12-01 | Lanes are git worktrees as well as jj workspaces, so git-based tools and agents work in them. |
| 2026-12-01 | Conflict markers use git style. |
| 2026-12-01 | One daemon per user, serving many repos; one owner thread per repo is the single writer. |
| 2026-12-01 | Daemon protocol is newline-delimited JSON over a 0600 Unix socket; MCP is served by `pons mcp` over stdio. |
| 2026-12-01 | Testing agents are part of Pons: headless first, then simulated client interactions, then real devices. |
| 2026-12-01 | Long term: Pons is the source-control layer of a personal T3-Code-like app with flowform-style orchestration. |
| 2026-12-01 | Vision: Pons becomes the single local dev environment (editor, git client, agent app), with cross-project changes and shared assets (MCPs, skills, rules, tools, keys). |
| 2026-12-01 | Cloudflare Tunnel plus Access is the planned path off T3 Connect; Cloudflare seeing traffic is acceptable early, end-to-end encryption follows. |
| 2026-12-01 | Baseline rule: everything a user can do in Pons is also an MCP tool, enforced by a test. |
| 2026-12-01 | Checks are configured in a tracked `pons.toml`; trunk's copy gates landing; results are keyed on (tree, parent). |
| 2026-12-01 | Checks run in the caller's process, not the daemon, so long checks never block the repo. |
| 2026-12-01 | The Pons app (M7) is built with Tauri: a Rust backend linking the Pons crates, and a React + TypeScript frontend. |
| 2026-12-01 | Lanes are copy-on-write clones of the main checkout, including ignored build output, with jj's stat cache copied and a verifying snapshot; full checkout where reflinks aren't available. |
| 2026-12-01 | `lane new` trusts the main checkout's last stat cache instead of snapshotting it (the verifying snapshot covers staleness); `pons init` fills the cache; new lanes get git index stat data where jj's cache vouches for the file. |
| 2026-12-01 | Twelve agent-workflow features approved for M5 to M7: lane scopes and locks, protected paths, landing queue, undo, secret scanning, cost per lane, auto-fix lanes, handoff notes, semantic `why`, secrets broker, notifications, lane previews. |
| 2026-12-01 | The app gets a first-run tour with skippable MCP setup (headless included), auto-update, and stacked "what's new" tours for every version a user missed. |
| 2026-12-01 | The desktop app checks for updates every minute while running and offers a one-click restart via a toast. |
| 2026-12-01 | Phone app: React Native with Expo, a remote control over M5's transport; types shared with the desktop through `packages/pons-client`. |
| 2026-12-02 | Phone pairing is a QR code of `pons://pair?url&token` made by the desktop from a fresh device token; tokens stay in the phone's keychain. Pushes go from ponsd through Expo's push API to phones registered per device token, rate-limited, obeying `pons notify`, with bodies built only from kind, repo, lane and counts. |
| 2026-12-01 | PR mode (`land_via = "pr"`): landing stays local; `pons publish` sends one landing per pull request, oldest first, squash-merged once CI passes; fetch replaces the landing with the squash commit (matched by `Pons-Change` trailer, else same tree on the same base) instead of rebasing; PR state lives in `.pons/publish.json` (no migration); `gh` runs in the caller's process. |
| 2026-12-01 | Lane scopes are enforced at review and land, not snapshot (work is never lost), plus read-only files in the lane and Claude Code permission rules; exclusive scopes are locks with a conservative literal-prefix overlap test; protected paths in trunk's `pons.toml` need a human approval keyed on (tree, parent); agents (by `$PONS_ACTOR`) can't approve, and `pons_approve` needs `confirm_human`. |
| 2026-12-01 | Checkpoints are jj's commit predecessors (evolution log) of a lane's current change; undo writes the chosen tree as a new snapshot, so undo is itself undoable, and replays onto the current base if the lane was synced since. |
| 2026-12-01 | Secret scanning runs on added lines only, with hand-written matchers (no regex dependency); findings show `file:line`, kind and a redacted prefix, never the value; waivers per landing (`--allow-secret`) or as path globs in trunk's `pons.toml`. |
| 2026-12-01 | Handoff notes and the landing queue live in `.pons/pons.db` (schema v4, idempotent `IF NOT EXISTS`, v3 reserved for lane scopes); one note per lane, kept across landings, deleted with the lane. |
| 2026-12-01 | `pons queue run` runs in the caller's process like checks, with `.pons/queue.lock` (pid, stale locks taken over) so only one runner lands at a time; failed lanes stay queued with the reason and the run continues. |
| 2026-12-01 | Agent runs are recorded against the change they worked on (not the lane), so a landing's cost is a join on its change id and `land` needs no bookkeeping. |
| 2026-12-01 | Pons starts Claude Code with `--output-format stream-json` and Codex with `--json`; logs are rendered for people, the raw events are kept, and usage is parsed from them. Codex reports no cost, so its cost is `null`. |
| 2026-12-01 | Auto-fix runs in the failing lane itself, never lands, and is limited per change by `[fix] max_attempts` (default 1). |
| 2026-12-01 | `pons ask` gathers context deterministically (keywords, `git grep`, `why`, recent landings) and hands it to a read-only headless agent; `--context-only` returns the context without a model call. |
| 2026-12-01 | Agent runs take schema v5 (`agent_runs`, idempotent, also run on every open like v4) after lane scopes (v3) and notes/queue (v4); agents Pons starts in a scoped lane run Claude Code with `--permission-mode default` and scope `--settings` instead of `acceptEdits`, and every agent prompt carries both the handoff-note and scope sentences. |
| 2026-12-01 | Issues live in `.pons/pons.db` (schema v6, idempotent like v4/v5) and sync with GitHub Issues through `gh` in the caller's process, like `pons publish`. Sync is a per-field three-way merge against the last-synced `base`, with last-writer-wins (local field edit time vs GitHub `updatedAt`, ties to GitHub) when both sides changed a field; nothing is deleted, comments are matched by URL. Local issues are `L<id>` until synced, then `#<number>`. Landing a linked lane comments on the issue and closes it unless it waits on a PR (`close_issues_on_land`, default true); the PR body gets `Closes #N`. |
| 2026-12-02 | Remote transport is HTTP/1.1 served by ponsd (hyper, off by default, localhost behind Cloudflare Tunnel): `POST /v1/rpc` carries the socket's envelopes, `/v1/op/*` runs client-side helpers in the daemon, `/v1/events` is SSE. Auth is device tokens (SHA-256 hashes in `~/.pons/remote-tokens.toml`, 0600, re-read per request) with read/write/admin scopes; approvals need admin and record `human:<token name>`; only registered repos are reachable; failed auth is rate limited per client; token management is host-only. Cloudflare Access assertions are optional and claim-checked; signature verification is a TODO (done since; see the JWT row below). |
| 2026-12-01 | Secrets broker: values only in the OS keychain (`security` on macOS, `secret-tool` on Linux, by shelling out: no new dependencies), metadata (scope, grants, version) in `~/.pons/secrets.toml`; grants by agent, model, lane or all agents; people get everything in scope, agents only grants, and only people grant; no command prints a value (`pons secret run` is the way to use one); MCP refuses inline values without `allow_inline`; injected values are redacted to `[secret:NAME]` in logs, check output and answers, and an exact value in added lines blocks landing. Protects against leaks and over-broad access, not against a granted agent exfiltrating at run time. `PONS_SECRET_BACKEND=file:<dir>` is a test-only insecure backend. |
| 2026-12-02 | Change sets (multi-repo changes) live in `~/.pons/sets.toml` next to the repo registry (no repo migration) and are recorded on each landing as a `Pons-Set` trailer. `pons set land` runs in the caller's process: prepare every member (sync, checks via the `land --test` path, review) and land only if all are ready; land reversible repos (local, PR mode) before push-mode ones; on a failure, roll back this run's landings with a new `Unland` jj operation (trunk back, landed commit rewritten back into the lane's change); pushed landings are never force-pushed back and are reported as partial. PR-mode members are published without waiting and their PR bodies cross-linked with `gh pr edit`. |
| 2026-12-01 | Shared assets library: a plain directory at `~/.pons/library` (mcp TOML, skill dirs, agent and rule markdown, profiles); secrets only as `pons-secret:NAME` references; per-repo inheritance in untracked `.pons/assets.toml` with `override` entries; apply merges into `.mcp.json`, a marked block at the end of `.codex/config.toml`, `.claude/skills`, `.agents/skills`, `.claude/agents`, and a marked block in AGENTS.md (CLAUDE.md gets it or `@AGENTS.md`); `.pons/assets-applied.json` tracks what Pons owns; references materialize as `${NAME}` for Claude Code and `env_vars`/`env_http_headers`/`bearer_token_env_var` for Codex, never as values, rather than wrapping servers in `pons secret run`. |
| 2026-12-02 | The app's human-only actions (approve protected paths, grant a secret) are separate Tauri commands that take `confirm_human` and always act as the app's user (`human:$USER`), sent only from a click after an in-app confirmation. Secret values go from a password field to the keychain once (`secret_set`/`secret_rotate` in the app's process) and are never returned or shown. Long helpers (test, land --test, queue run, publish, issue sync) run as async Tauri commands calling the pons-api functions, so the UI keeps working while they run. |
| 2026-12-02 | Cloudflare Access JWTs are verified (RS256 only, against the team's JWKS, cached 1 h, refetched on an unknown kid at most every 10 s, stale keys usable for 24 h when a refresh fails, fail closed otherwise). Crates: `ring` for the signature and `ureq` (rustls on ring, webpki roots) to fetch the keys, rather than `jsonwebtoken` (which needs a crypto backend anyway) or `rsa` (pure-Rust RSA with an open timing advisory); the JWT itself is parsed by hand. |
| 2026-12-02 | Per-user permissions for remote callers: roles `viewer` < `contributor` < `maintainer` < `owner` in `~/.pons/permissions.toml` (0600, re-read per request) for principals = token names, `email:<addr>` from verified Access JWTs (preferred over the token name when present) and `*`, with per-repo overrides; effective role = min(role, token scope cap). No entry and no `*` means `owner`, so existing setups keep working with scopes alone. Contributors may only start Claude Code in a scoped lane. Lane-clone settings moved from `write` to `admin` scope (they are settings). The local user is always owner (same-user trust boundary); management is host-only. Remote human actions are recorded as `human:<principal>`, and human actor names may contain `@`. |
| 2026-12-02 | Tours (#20, #22): spotlight tours anchored on `data-tour` attributes, opening the place each step needs and returning afterwards; seen state in the app config dir (`tours.json`), not the repo or `~/.pons`; what's-new content per version in `src/whatsnew/`, stacked newest first and never shown on a fresh install; "Add for me" runs only `claude mcp add --scope user pons -- pons mcp` or `codex mcp add pons -- pons mcp`, on a click, with output shown; app-only UI, so no MCP tools. The app version goes to 0.2.0 so the seeded entries (0.1.0, 0.2.0) split what shipped before and with the M5/M6 app work. |
| 2026-12-01 | Notifications are derived by polling repo snapshots (`pons_core::notify::derive`, transitions only, a lane's first snapshot only records) rather than pushed, since agents, checks and queue runs run in other processes. Six kinds (agent finished, checks failed, lane ready, approval needed, landed, queue failed), each switchable in `~/.pons/notify.toml` (all on by default) via `pons notify` and MCP. The app shows them through `tauri-plugin-notification` (click opens the lane; nothing for what the person did in the app in the last 30 s); `ponsd` emits them on `/v1/events` only while someone listens. |
| 2026-12-01 | Auto-update uses `tauri-plugin-updater` from the Rust side (check at launch and every 60 s, background download, toast with Restart/Later, `AppHandle::restart` instead of `tauri-plugin-process`, which only adds the same restart for JavaScript). The updater is off in debug builds and while the public key is the placeholder; no private key is ever committed. Releases: `release.yml` on `v*` tags, universal macOS via `tauri-action`, signed updater artifacts and `latest.json` on a non-draft GitHub release. |
| 2026-12-02 | Merge commits made with plain git are adopted (#13). Trunk's history is its first-parent line: a merge is one landing, the branch it merged is not recorded as landings, and rebasing (onto a newer trunk, or onto the remote) moves only trunk's line, replacing the oldest moved commit's first parent and keeping a merge's other parents unless the new base contains them. jj rebases the merges themselves, so a user's conflict resolution is carried along. Adoption reads the main checkout's branch both before and after importing HEAD, so switching back from a feature branch mid-adoption can't adopt that branch onto trunk. |
| 2026-12-01 | `pons add-remote` (`pons_add_remote`, `Request::AddRemote`) adds a git remote so the app can offer "add a remote" when a repo has none; named `add-remote` rather than `remote add` because `pons remote` is remote access (tokens, users). It never fetches or changes authority, and needs the settings permission. |
| 2026-12-01 | Lane previews (#24): dev servers run like agent runs (an `sh` wrapper in its own process group, state and logs in `~/.pons/previews/`, liveness from the exit file and pid), not owned by ponsd, so they work without the daemon and survive whoever started them. The command is `--cmd`, else `[preview] run` in the lane's own `pons.toml`, else package.json's `dev` script; ports are per-lane stable (hash-picked start in 4300-4999, previous port reused), readiness is a loopback connect or an HTTP 2xx/3xx on `ready_path`; one preview per lane; removing a lane stops it. Secrets: trunk's `[secrets] needs` plus `lane:` grants, redacted from logs. Remotely, starting one is a `land` action (maintainer: it runs lane code in a shell), stopping one `write`, listing and logs `read`. |
| 2026-12-01 | Watched snapshots (#12): `ponsd` records every changed path per workspace from a raw notify watcher (its own debounce for auto-snapshots: quiet for `--debounce-ms`, at most ten periods) and hands them to jj-lib as fsmonitor changed files (`FsmonitorSettings::Test` via `replace_fsmonitor_settings`, behind `pons_engine::FsMonitor`), each as `<path>/.gitignore` so jj rescans the path's whole subtree (directory moves and deletions). Every snapshot of a watched workspace syncs with the watcher first by writing a cookie into `.jj` and waiting for its event, so changes made before a request are never missed. Full scans: first snapshot since watching, watcher errors, rescan notices, `.gitignore` or `.git/info/exclude` changes, more than 20k paths, a lost cookie, a failed snapshot, a working-copy tree the daemon's last snapshot didn't leave, and every 15 minutes in the background. The in-process CLI keeps full scans. |
| 2026-12-02 | Pons chat engine (#64): one main chat per repo, each turn a short `claude -p --output-format stream-json` process (`--session-id` on the first turn, `--resume` after; prompt on stdin) with only this machine's `pons mcp` attached, rather than a long-lived Claude process or the stream-json input mode, so nothing runs between turns and a turn survives the CLI, the app and the daemon. State and an append-only JSONL transcript in `~/.pons/chat/<repo key>/` like agent runs (not in the repo's `.pons`, so nothing is committed or snapshotted). Queued messages merge into one follow-up turn; stop keeps the queue unless asked. Safe default without approvals: `dontAsk` with pons tools, reads and lanes-dir edits allowed and Bash/web/subagents, main-checkout edits and the chat's self-tools denied. ponsd runs turns and streams `chat` events; without it a detached `pons chat worker` does, and `chat_log wait_ms` long-polling gives every client live updates over the existing request/reply socket. Turns are recorded as agent `main-chat` runs on lane `(main chat)`. |
| 2026-12-02 | Chat sessions (#69): `end` is a settle turn (land ready lanes, remove empty ones, handoff notes, a summary as its answer) followed by archiving to `sessions/<n>/`; `reset` stays as the hard version. A session's owned lanes are tracked from its own successful `pons_lane_new`/`pons_agent_start` calls, not provenance (the chat thread is shared across sessions and agent lanes carry the agent's thread). Fresh sessions get a briefing from Pons state prepended to the first prompt (it must stay in the resumed history; the system prompt is re-sent each turn). A context meter from the stream's per-message usage offers to end at 70%. Claude Code's `total_cost_usd` is labelled an estimated API-equivalent cost everywhere, and `ANTHROPIC_API_KEY`/`ANTHROPIC_AUTH_TOKEN` are stripped from agent and chat processes unless `PONS_ALLOW_API_BILLING=1`, so a stray key can't turn subscription use into API charges. |
| 2026-12-02 | Lane agent chats (#67): a follow-up message to a lane agent is a new agent run (kind `followup`) through the normal spawn path with `--resume <session>`, so cost, `agent log/stop`, notifications and main-chat events need nothing new; new Claude Code runs get `--session-id` so the session is known up front. The transcript is a separate store (`~/.pons/agents/chats/`) using the main chat's entry kinds and stream parser rather than generalizing `chat.rs` (kept additive while #68 reworks the main chat's process model), and it's brought up to date by whoever reads it plus a detached worker while messages queue, instead of a daemon runner. The chat is archived when its lane lands or is removed. Lane agents can't message agents at all, which rules out loops. |
| 2026-12-02 | Repo listings (`pons repos list`, `pons_repos`, the app's sidebar) carry `remote` and `remote_url` (#84): the remote `.pons/config.toml` names, else `origin`, else the first git remote; both absent means the repo is local only. Computed per listing from git config (one `git config --get-regexp`, no network), never stored in `repos.toml`. The sidebar tags each project "remote" or "local" in faint gray, with the URL as the tooltip. |
| 2026-12-02 | Clone and create (#85): `pons clone` and `pons create` are plain pons-api functions like `repo_add` (no repo exists yet for a `Request` envelope or the daemon), ending in the same in-process init and registration as `pons init`. Clones shell out to `git clone` (credentials, ssh config and protocols as the person's git has them) with prompts disabled, rather than cloning through jj-lib or gix. The CLI's default destination is `./<name>` like git; MCP's is beside the server's directory. |
| 2026-12-02 | Cloud tier MVP (#15): the cloud host is `ponsd` itself in a Docker image (with `cloudflared` inside, so no open ports) on a Fly.io machine with a volume, rather than a separate server or Postgres-backed service; owner secrets come from platform secrets through the entrypoint (`pons remote token import` stores the owner token's hash). Local repos are caches through the git bridge: `ponsd` serves git smart HTTP at `/v1/git/<registry name>` via `git http-backend` (read to fetch, approve to push; pushes adopted at once), and `pons cloud clone` sets git authority with remote `cloud`. Host credentials live in `~/.pons/cloud.toml` (URL, Access client id) and the keychain (token, Access secret) as raw items outside the broker, and reach git only as `GIT_CONFIG_*` environment on the git processes Pons runs, never `.git/config`. MCP takes cloud tokens only from environment variables. Offline queue, conflict lanes and Postgres metadata are written down as not yet. |
| 2026-12-02 | Agent settings (#90): settings list what's available (subscriptions claude/codex, roles, models, defaults, limits) and the orchestrator and coordinators choose model and effort per agent; tiers were dropped for optional presets. One resolver (`pons_api::resolve_agent`) behind every agent start validates and fills defaults, and balances unnamed starts (missing CLI, recent usage-limit failure, `max_concurrent`, then least busy). The soft cap and per-subscription limits never refuse a start. `~/.pons/agents.toml` with a per-repo `.pons/agents.toml` layered over built-in defaults; changes are maintainer-only remotely. Effort maps to Claude Code's `--effort` and Codex's `model_reasoning_effort`. |
| 2026-12-02 | Git accounts (#97): non-secret fields in `~/.pons/accounts.toml`, tokens in the keychain via the broker's backend, a repo's account as `account` in its `.pons/config.toml` (unset: the default; `system`: global setup). Credentials are per invocation only: a `-c credential.helper` that reads the token from the child's env, `GIT_SSH_COMMAND` for SSH keys, `GH_TOKEN` for gh; never git config. Push permission is checked through the GitHub API before pushing (5-minute cache). Device-flow sign-in needs a configured OAuth client id: Pons doesn't borrow the GitHub CLI's, and offers `import-gh` and token paste meanwhile. `ureq` moves into `pons-core` (already in the lockfile for ponsd). |
| 2026-12-02 | Per-lane agent queue (#80): queued agents are a per-lane file next to the agent runs, moved along by the #67 agent worker and by every read of the lane's chat or queue, not by the daemon, so it works without `ponsd`. Pending follow-up messages for the running step run before the next queued agent (they're part of the step). A failed step pauses the queue by default (`--continue-on-failure` per step opts out) and reuses `agent_finished` (title "Agent failed", body says the queue paused) rather than a new notification kind, so the main chat's existing event switches cover it. Role and tier are free-form strings recorded on the run; tier is only recorded (agent settings presets, #90, pick models). With #90 there is one `role`: an agent settings role (orchestrator, coordinator, worker) is resolved as such, any other word is a queue step role that runs as a worker. A queued agent's subscription, model and effort are resolved by `resolve_agent` when it's queued, not when it starts, and kept on the queue item, so the agent that will run is known while it waits (remote permission checks for queue, unqueue and resume see it); balancing therefore uses the load at queue time. |
| 2026-12-02 | Main chat sizing (#82): the chat states a size before working (small = one lane, one coder, checks, land, with no tester/reviewer/retries; medium = lane + queued reviewer; big = task split into problems with task-level tester/reviewer and attempt B), all in the orchestrator prompt rather than code, since sizing is judgement. Code enforces what it can: depth and spawn rules (already #79), the attempt cap now defaulting from a new agent settings key `max_attempts` (default 2), and soft caps that only warn, with agent-start warnings lifted into task results so the chat can say it went over. `--effort` added to task split/step/retry so the chat picks effort per agent there too. Task split/retry/step become lane tools and task new/land chat-only tools in the approval policy, so tasks don't prompt a person more than the equivalent agent starts and landings did. |
| 2026-12-02 | Tasks (#79): a per-repo task tree in `~/.pons/tasks/<repo key>.json`, at most three agent layers (root → workers, or root → coordinators → workers; no "lead" naming, every node is a task labelled by its goal), with the rules enforced in pons-api from the caller's `$PONS_LANE` (workers can't create tasks or start agents; coordinators split only their own task into workers). Statuses are derived on every read from lanes, agent runs and children and stored, so the notification watcher reports changes as a new `task_status` kind. Task-level steps run in a combined lane made by syncing the sub-task lanes and copying their changed files (same-file edits refused), since the engine can't merge lanes; landing goes through a change set (the combined lane, else every sub-task lane in the same repo together), reusing `set_land`'s all-or-nothing landing. Attempt B is a fresh lane from trunk with the failure in its prompt. Tasks are pons-api functions and remote ops like change sets (they start agents in the caller's process), not `Request`s. |
| 2026-12-02 | Chat composer (#104): attachments are copied into the chat's directory (not referenced in place) so history and resumed turns keep working; images go to live turns as base64 content blocks, everything else by path. The chat keeps its own `effort` beside `model` (orchestrator defaults otherwise); changing either restarts the live process. The picker offers only Claude models because the main chat and agent follow-ups resume Claude Code sessions. |
| 2026-12-02 | Sidebar (#81): the project row is the main chat (no "Chat" row); tasks fold and problems are single rows with a status line, all labelled by goal. The desktop reads the tree through a `task_tree` Tauri command calling `pons_api::task_tree` directly (like `agent_queue`), polled with the lanes, rather than a new `Request`. Lanes used by a task show only under it. The top-bar New lane button moved to the project row's ＋ and right-click menu. |
| 2026-12-02 | Project tabs (#91): Chat · Issues · Files · Activity. The owner merged History and Cost into one Activity tab (Landed with undo, Usage marked as estimates) instead of #91's original separate History and Cost tabs. The landing queue and PR publishing moved into Activity › Landed and show only while something waits, rather than into each task or lane view, so Run queue and Publish stay one place; lanes still join from the lane. Fetch, the authority switch and the git account fold into the remote chip's menu; Push stays visible while there is something to push. |
| 2026-12-02 | Remote access over Tailscale (#107): `--tailscale` binds the tailnet address ponsd finds itself (the CLI's `status --json`, including the Mac App Store app's binary, else interfaces in Tailscale's ranges) instead of `tailscale serve` (unavailable from the App Store app, and it would put tailscaled in the request path) or binding 0.0.0.0 (exposes the port on every network). Peers outside 100.64.0.0/10, fd7a:115c:a1e0::/48 and loopback are dropped; device tokens stay required. Separately, the HTTP listener for any address now binds in the background with backoff (1 s to 60 s) and reports `starting/listening/waiting/retrying/error` through `ping`, so a missing address or taken port never stops ponsd. Remote status and serve-remote moved to `pons_api::remote_access` so the app's Settings card shares them. |
| 2026-12-02 | Cloud host on Tailscale (#109): the image ships a pinned, checksum-verified Tailscale and joins the owner's tailnet with userspace networking (no `/dev/net/tun`, no root, same on Fly and Docker), state on the volume so the auth key is needed once; `ponsd` stays on loopback and `tailscale serve --tcp` forwards the tailnet port, rather than #107's `--tailscale` bind, which needs a real tailnet interface. Mode: `PONS_NETWORK`, else tailscale when `TS_AUTHKEY` or saved state exists, else cloudflare (back-compat). Tailscale is the documented default (no domain, no public services); Cloudflare stays an option. Clients accept plain `http://` only for loopback, `*.<tailnet>.ts.net` and Tailscale addresses. Recommended key: one-off, pre-approved, tagged `tag:pons` (tagged nodes don't expire). |
| 2026-12-02 | Tests never start real agent CLIs (#111): the guard lives in Pons itself, not only in test helpers. With `PONS_TEST_FORBID_REAL_AGENTS` set, every agent spawn (lane agents, the main chat, live chat, `ask`) and detection refuse a resolved `claude`/`codex` whose real path isn't under the temp dir or a `PONS_TEST_AGENT_ROOTS` directory, so a test that forgets its own fake fails loudly instead of spending a real run. A dev-only `pons-testkit` crate gives every spawned `pons`/`ponsd` that flag, an isolated `HOME` and `PONS_HOME`, detection off by default (tests opt in), and failing, logging fakes for `claude`, `codex` and `gh` behind the test's own fakes and ahead of the system PATH. Unset outside tests, the guard costs nothing. |
| 2026-12-03 | Settings layout (#124): sections are listed once (`apps/desktop/src/views/settingsSections.tsx`) and drive both the sidebar Settings menu (a popover beside the button, shown on hover so it is there before the click; clicking Settings still just opens the page, picking a section opens it scrolled there) and a sticky table of contents on the page that highlights the section in view. Each section is a large title, with its buttons (Save, Test, …) on the right of the title, above a card drawn on the sidebar shade with the stronger border, so cards stand apart from the page in both themes without a third colour. |
| 2026-12-03 | Opening the main chat opens a session; the agent waits for the first message (#128). A new `chat_open` op (`pons chat open`, `pons_chat_open`) creates the chat's storage and current session if there are none and returns the session's last entries; desktop and phone load the main chat with it, so it's always ready to type into (the phone focuses the composer). The rule "no agent until the first message" lives in the daemon: opening never queues or spawns anything, only `chat_send` does, so opening costs nothing for every client. `ChatStatus.agent_started` says whether the agent has run this session. `chat_open` is a `read` action: it only materializes an empty session, so read-only tokens can still open the chat. Clients fall back to `chat_log` on a host without `chat_open` (the chat was already lazy there). Phone header actions on iOS are native bar button items (`unstable_headerRightItems`) instead of React views, which iOS 26's glass header put in a grey pill with clipped text; the screen's main action (Start agent, New issue) is the filled accent (`prominent`) button, others accent text. |
| 2026-12-03 | Queued exit (#129): `ponsd` owns the state machine (`queued` → `waiting` → `finishing`/`pausing` → `done`/`failed`, cancellable until it starts), stored as `exit.json` in the chat's directory and surfaced in `ChatStatus.exit` and `exit` events, so clients need no new polling. Finish or pause is decided by Pons from facts (latest agent run failed, agent queue paused, lane conflict, checks failing when Pons tests the lane) rather than by the chat, and the mechanical steps (test and land, remove landed lanes, push trunk, save unfinished lanes, run the deploy command) run in Pons; the chat gets exactly one wrap-up turn for docs, issues, handoff notes and the report, from a prompt file next to the orchestrator's. Unfinished lanes go to `pons/wip/<lane>`, never forced: a checkpoint commit on top of the existing branch when the lane's rewritten commit doesn't descend from it. A person's lane with no agent run is never landed or saved by an exit. The deploy command is a per-checkout `.pons/config.toml` setting (owner-only remotely, never settable by the chat or agents) run by `sh -c` in the main checkout with a timeout. During the wrap-up turn the chat may comment on and close issues and remove lanes without asking, since the person queued the exit to run unattended; approvals otherwise still go to the person, and the exit waits for them. Exits are `Request`s handled with the chat requests (the phone uses `/v1/rpc` like `chat_end`), not `/v1/op` ops: they are per-repo state like the chat's, and `Request::action` gives the same scope rules (`land`, plus the chat's maintainer check for queueing). |
| 2026-12-03 | Devices (#134): the owner's machines join the host two ways, over SSH (system `ssh`, BatchMode, the owner's keys and config; POSIX `sh` or PowerShell via `-EncodedCommand`; trees as incremental `git bundle`s on stdin) or paired over Tailscale (one-time, ten-minute join codes; the device mints an admin-scoped `device-runner` token that only `/v1/device/*` accepts, from tailnet peers and loopback, never through a proxy; trees by `git push` to a per-repo scratch repo with no remotes). Lane command checks route per repo by ordered targets (device, `label:<l>`, `local`) kept in `~/.pons/devices.toml`, not the tracked `pons.toml`; offline or failing-to-start machines fall back to local; results are recorded like local ones (tester `device:<name>`) and announced as `check` events for #135. Testing agents and checks needing secrets stay on the host. Machines live in Shared assets › Machines (Settings links there). Only the owner adds machines or changes routing; agents can list. ponsd on Windows is a follow-up (#150); Windows machines join over SSH. |
| 2026-12-03 | Chat background tasks (#163): the live process's Claude Code background tasks are tracked from the stream and shown in the chat status (`background_tasks`); the idle timeout goes from 5 to 15 minutes, and idle exit still happens with tasks running (the owner's call: a forgotten dev server shouldn't keep a chat process forever) but says which background services it shut down. Other closes that stop tasks say so too; `chat_stop --background` stops them on purpose. |
| 2026-12-03 | CLI tools on the PATH (#145): Install no longer ends with "add it to ~/.zshrc". It picks the link directory from the login shell's PATH (`$SHELL -lc`), preferring a writable directory already on it (`/usr/local/bin`, `/opt/homebrew/bin`), else `~/.local/bin` plus one marked, idempotent line in the shell's login profile (`~/.zprofile` for zsh, not `~/.zshrc`, because `-lc` and new terminals both read it; bash's actual login file; a fish `conf.d` file), skipped when an equivalent line is already there, and removed by Uninstall. Exposed as `pons cli status/install/uninstall` and `pons_cli_*` MCP tools; install/uninstall are owner actions refused for the main chat and lane agents. |
| 2026-12-03 | Paired devices (#146): one list of device tokens for Settings, the phone, the CLI and MCP, built in `pons_api::paired_devices` from the token file, a separate last-seen file and the push file. Last seen lives in its own file (`remote-seen.toml`) written only by ponsd, at most once a minute per token and off the request path, so the token file (rewritten by the CLI) never races ponsd and authentication stays read-only on the hot path. Kind comes from the token's optional `purpose` (same field and `device-runner` value as Devices #134, plus `phone` from Pair a phone), push registrations, then the name for older phone tokens. Renaming moves the principal's permissions entries so a rename never changes what a device may do, and refuses duplicate names so principals stay unambiguous. Over HTTP the owner (admin token, `tokens` action) manages every device and other tokens only themselves; creating tokens stays host-only. MCP rename and scope refuse inside the main chat and lane agents. "Change access" is the token scope (read/write/admin); roles stay in `pons remote user`. The HTTP ops are `paired_device*`, since `devices` is the machines list from Devices (#134). |
| 2026-12-03 | `!` commands and code block actions (#147): commands run as the owner with `$SHELL -lc` in the chat's directory (repo root or lane), detached in their own process group and tracked under the chat dir, so they outlive turns and clients; `ponsd` follows them under a lock (readers catch up when it isn't running) and stops them all on shutdown. Owner-only (refused for `agent:` actors, in runs, in the chat's and agents' deny lists; remote `shell` action needs the owner role), never through approvals. Transcript output is cleaned of ANSI and capped at 64 KB with a 4000-char tail; the full log (1 MB per read) is behind Show all. The output reaches the chat as context on the next queued message, not as a turn of its own. Open in Terminal hands each terminal only a self-deleting quoted script's path; the terminal choice is a desktop setting. The phone uses `expo-clipboard` with a share-sheet fallback. |
| 2026-12-03 | Attachment reference tokens (#156): the composers put `[Image #n]` / `[File #n: name]` in the text, numbered by position in the message, and the daemon labels each attachment with the same token in the prompt rather than rewriting the text, so the transcript keeps what the person typed and numbering needs no extra field on the message. Tokens and chips stay in sync client-side (one shared helper module in `@pons/client`). The transcript's image preview reads files through pons-api only from the chats' `attachments/` folders. Remote `chat_send` refuses attachment paths (they'd let a paired device read any file on the host); phones send base64 photos, kept under the 4 MB remote body limit. |
| 2026-12-03 | Approval modes (#144): Ask / Auto / Full access map to Claude Code's own permission modes (`default`, `auto`, `bypassPermissions`) rather than to Pons's policy, so Auto gets Claude Code's classifier and its blocks still reach the person through `--permission-prompt-tool`; Pons's own approvals and the deny rules hold in every mode. Auto is the default (also for existing installs without a setting); Full access is never a default and needs a confirmation in the apps. One mode per repo chat that its lane agents follow, with the default in the global `agents.toml` only (a repo's file could be written by an agent). Codex gets `--approve-for-me` for Auto and `--dangerously-bypass-approvals-and-sandbox` for Full access. A mode change restarts the live process once idle instead of a stream-json `set_permission_mode` control request, which we can't test against a fake. Like a model change, that restart stops the process's background tasks (#163) and says so in a notice naming what changed: the owner changed the mode, not asked to stop the dev server, so only `chat_stop --background` closes quietly. Only people change it: the chat's and agents' environments refuse it (CLI and MCP), `chat_mode` refuses agent actors, remotely it's an owner action recorded as the device. "Queued" now means only "behind a running turn"; a message that starts a turn shows as a normal bubble with "starting…" (decided in the apps from `running` and `queue`, no new status field). |
| 2026-12-03 | AskUserQuestion is a question, not an approval (#157). It already reaches `pons_permission_prompt`; instead of a new request type, a question is an approval with `category: question` plus `answers` on the answer, so storage, waiting, expiry, cancellation, events, pushes and the remote role check are shared with approvals. Answering reuses `chat_answer` (`allow` + `answers`; deny dismisses) and gets its own CLI command and MCP tool (`pons chat reply`, `pons_chat_reply`) for a usable shape. Answers go back as `updatedInput.answers` keyed by question text, multi-select labels joined with ", ", per Claude Code's `AskUserQuestionInput`/`Output` types. Questions bypass the policy, "always allow" (also filtered when read, for lists an older Pons stored it in) and approval modes, and the chat's and agents' settings list `AskUserQuestion` under `ask` so no mode auto-allows it before Pons sees it. An unanswered question denies with a message telling the agent the owner chose nothing, so it doesn't claim defaults were picked. The desktop keeps a copy of `pons-client`'s question helpers (`src/questions.ts`), as it does for client shapes. |
| 2026-12-03 | Pons GitHub App (#135): created by the manifest flow through a short-lived loopback listener (no Pons-hosted service, no shared app); secrets only in the keychain (the key split into parts for `security -i`), non-secret fields in `~/.pons/github-app.toml`. JWTs signed with `ring` (already used for Access JWTs) rather than `jsonwebtoken`; one-repo installation tokens cached per process until 5 minutes before expiry, injected through the existing `Credentials` so every git and gh path gets them, falling back to the account on any failure. Check runs are posted only for pushed commits, one per device (`pons test (<device>)`, a `CheckReport` struct #134 can feed). Webhooks are optional (signature instead of a device token, Funnel or the cloud host to expose only that path); otherwise ponsd polls issue sync. Only the owner drives Pons: events are classified after the signature by sender id against the owner id stored at setup plus an allowlist (empty by default); outsiders' events are at most synced as data, re-runs need a trusted sender, our own check run, no fork, and a local lane whose tree is the commit's. Create/remove/trust are host-only owner actions with no MCP tool. |
| 2026-12-03 | Chat unsend (#183): only messages no turn has are taken back, and "has" includes being written to the live process: Claude Code's stream-json input has no way to retract a line, and closing the process to drop it would also kill the running turn and its background tasks, which is Stop's job. So Edit/Unsend is a queue operation (`chat_unsend` under the chat lock, a `message_unsent` transcript entry rather than rewriting the append-only transcript), and a taken message offers Stop instead. |
| 2026-12-03 | Mid-turn messages wait for the next step (L103): a live turn's mid-turn message is held in Pons until the stream shows the running step ended (an assistant message, a tool call or a tool result on the main thread), then written. Writing it earlier gains nothing (Claude Code only reads input between steps) and makes it impossible to take back, since a line written to stream-json input can't be retracted. Releasing at the end of whichever step was running (model or tool) rather than only at tool results keeps the delay at most one step: a message released right after a tool result may miss the model call that follows and be read one step later or as the next turn, which is still delivery. No timer, so nothing depends on how fast the agent or the machine is. Clients see `next_step` on the queued message. The phone restores only photos it sent itself on Edit: the remote API refuses attachment paths and doesn't serve stored attachments, and adding a read of chat attachment files to the remote surface wasn't worth it for this (superseded by #199, below). |
| 2026-12-04 | Releases are code-signed (L111) with a Developer ID Application certificate from repo secrets (a company account's for now, the owner's own later; a self-signed one from `scripts/make-signing-cert.sh` is the free fallback; each change of team or certificate costs users one more grant prompt; notarization prepared but off until its secrets exist): ponsd `dev.pons.ponsd` and pons `dev.pons.cli` with embedded Info.plists (so Tauri's re-signing keeps the identifiers, and ponsd's prompts have a name and usage strings), the app `dev.pons.app`, all hardened runtime, the app entitled for Apple events. Without a designated requirement macOS couldn't remember ponsd's Documents grant and asked on every poll. The certificate lives only in a per-job keychain in `$RUNNER_TEMP` (self-hosted runners are people's own accounts); the release fails if anything comes out unsigned. |
| 2026-12-04 | Commit identity follows git per repo and is refreshed live (#179): ponsd once kept committing as a stale global identity until restarted, and ignored repo-local `user.email`. Without an assigned account the engine asks `git -C <root> config` (one `--list --show-origin` call, so includes count) instead of parsing config itself, and caches the answer keyed on the mtimes and sizes of the files it came from (plus the standard ones that may appear later), checked on every workspace load: a few `stat`s per operation instead of a git process. An assigned or default Pons account still wins. `RepoAccount` gains `identity` (added, not renamed). |
| 2026-12-04 | Publish authors as the git account (L105): with the GitHub App set up, PRs #186–#192 were opened and squash-merged with the installation token, so `pons-aron[bot]` authored every commit on `main`. `gh pr create`/`gh pr merge` now use `Credentials::author_for_root` (the repo's account, or gh's own login for the system setup), and a missing login is an error rather than a silent fallback to the App. The App keeps the non-authoring calls (PR view/edit, branch push/delete, check runs, issue sync, comments). |
| 2026-12-04 | A trunk branch moved outside Pons is followed (#180). When git moves trunk to a commit that doesn't contain the old tip, adopt records the old tip as rewritten into the new one (`set_rewritten_commit`) instead of letting jj's import abandon it, so working copies on it move onto the new tip unchanged rather than onto the old tip's parent, and a main checkout still on the old tip is no longer mistaken for a git commit to rebase (which stacked an empty duplicate). Only when another local branch or tag still holds the old tip is it kept, and then only working copies on it are moved, so Pons never rewrites the user's other branches. Adopt now always rebases descendants after importing refs (jj panicked when the import abandoned a commit under a working copy) and checks out the working copies it moved. |
| 2026-12-04 | Publish waits for required checks (#196): the trunk's required checks (rulesets and classic protection, read through `gh api`) must all have reported and passed, and a `BLOCKED` PR waits unless a review is what blocks it (then `blocked`), up to 10 minutes after its last check finished. A merge refused for pending checks is waiting, not `blocked`. Publish batches queued landings (#165): up to `--batch` (default 10) leading landings in one PR and one CI run, squash-merged with every landing's trailers; fetch adopts every landing whose `Pons-Change` is in the squash message (any trailer paragraph), all pointing at the one squash commit. Chosen over #165's rebase-merge proposal: trunk keeps one commit per PR (the repo's squash-only rule) and the per-landing records keep provenance. `--batch 1` keeps one PR per landing; a smaller `--batch` than a failed batch's PR replaces that PR. Not yet: bisecting a failed batch automatically. |
| 2026-12-04 | Red trunk (#166): watch trunk only after publish merges (a two-hour window, checked by ponsd every minute with `gh api`) rather than polling every repo all the time; one alert per red streak, culprit = the oldest suspect whose own checks are red (no CI re-runs to bisect). Every device is reached through the notification paths that already exist: alerts go into a per-machine inbox the app's and ponsd's notification watchers read (so OS notifications, `/v1/events`, phone pushes and the main chat need no new transport), and the host `POST`s them to its paired ponsd devices over the tailnet with the device-runner token it already holds (`/v1/device/alert`), widening that token from "run checks" to "run checks and tell about red trunk". Notification titles carry only names so phone pushes can use them. Agents may only propose a revert; reverting is a person's (CLI, `confirm_human` MCP call, or the app's button), done as a normal lane that is tested, landed and published, never a push to trunk. Publishing doesn't pause on red. |
| 2026-12-04 | Landing conflicts (#197): add-only files are opted in per file (`[merge] union` in trunk's `pons.toml`, or `merge=union` in trunk's `.gitattributes`) and union-merged right after the rebase in `land`/`sync`, trunk's lines first, rather than resolving whole classes of files automatically. A conflict fixer reads the base and both sides from the jj conflict itself and walks trunk's first-parent line for the other side's intents, so nothing new is stored when a land conflicts. It is started by `--fix` (now valid without `--test`) or `pons conflicts --fix`, as a `kind: "fix"` run counted apart from check fixers by its task. Early warnings predict real conflicts by merging two lanes' changes in memory on top of trunk, not by comparing changed paths, so only edits git/jj would refuse to merge are reported (with line ranges in trunk's version); they show in `pons review`/`pons overlaps` and as a `lanes_overlap` notification (which also wakes the main chat), not as a land blocker. Lane agents see them through review rather than a message pushed into their session. |
| 2026-12-04 | Chat attachments read back by message id and index (#199), not by path: the remote API still never takes a path, and the host resolves the file from the transcript's record inside the message's own `attachments/<id>/` folder, so the request can't name anything else on disk. It's `read` like `chat_log`, since the log already names the files. Thumbnails are made on the host (the `image` crate, pure Rust, so Linux hosts work too; `sips` would be macOS-only) at 320 px JPEG by default so a weak connection gets a few KB per photo; the phone caches them for the session. Full files are only fetched on tap or Edit. Thumbnails aren't cached on disk: decoding a ≤10 MB photo is fast and the phone's cache absorbs repeats. Only the main chat: lane agent chats don't take phone attachments. |
| 2026-12-04 | General chat (L112): the existing chat runner keyed to a workspace at `~/.pons/general` rather than a separate implementation, addressed by a reserved id (`@general`) because phones can't know the host's home path and a relative name like `general` could be a real directory. It may edit its workspace and registered repos' lanes but never their main checkouts, so it can't route around landing; it has no queued exit (that lands and pushes one repo) and events don't wake it. |
| 2026-12-04 | General chat as top-level orchestrator (L112): it steers repo main chats only by messages (the same queue path as a person's, from `agent:general-chat`), so repo chats stay layer 1 and the depth rules are untouched. It hears nothing from projects unless the owner asks it to watch them: an explicit watch (repos + the owner's instructions) stored in the general chat's state, ended by the owner or by the general chat's session ending (simpler than cross-session watches, and a fresh session starts without stale instructions). Messaging an unwatched repo's chat goes through the permission prompt in every mode (an `ask` rule), so the owner's approval is the "owner asked". Approvals stay the owner's. |
| 2026-12-07 | Windows (#150): one crate, `pons-platform`, holds every OS difference. The pipe is named by SID and the client checks its owner before it sends. Background commands stop by a job named after their pid, made by a hidden `pons supervise`, since Windows has no process groups to signal. `sh` stays the only check shell on macOS and Linux. |
| 2026-12-07 | Windows (#150), after review: owner-only files are private from creation, through one helper, and there's no "restrict this file" call to get wrong. Stopping a tree returns an error unless it was seen to end, and only then is it recorded. Claude Code is refused on Windows until its path rules are seen to hold there; no override, since a wrong guess fails silently. |
| 2026-12-07 | Windows (#150), after trying it on a laptop: Claude Code stays refused, since in Full access its deny rules miss some spellings of a path (`\\.\`, 8.3 names). The initial decision to allow Codex based on a shell sandbox probe is superseded by the re-review below. |
| 2026-12-07 | Windows (#150), landing re-review: refuse Codex lane agents too, at request and spawn, until Pons verifies protection of the main checkout and its own state for native edits and every offered approval mode; Full access bypasses the tested sandbox. Private text duplicated in metadata must use the same private creation helper as logs and transcripts. Unknown Windows PID liveness counts as running, so access-denied errors cannot bypass stop failure handling. |
| 2026-12-07 | Windows (#150), narrowed by the owner: Pons has to build on Windows, not run there. So no background service (the scheduled task couldn't start background commands, and fixing that isn't worth it), and the desktop app only has to compile: what it does through macOS programs is an error there. |
| 2026-12-07 | Decisions (L116): kept in the chat's own `chat.json` rather than as approvals, because nothing waits for them and they outlive the turn and the session. An answer is the person's ordinary message, queued in the update that closes the decision, so it needs no new delivery path and can't be sent twice. Agents may mark one answered (people answer in prose too) but only against a person's later message; answering and dismissing are for people alone. Lane agents have none: the main chat is who talks to the owner. |
| 2026-12-08 | General setup page (L118): Claude Code is the required step and Codex only an extra, though the issue says either, because chats run only on Claude Code. The page shows only on a definite "missing", since hiding a working chat is worse than showing a broken one; a computer where a chat has worked gets a notice instead. Agents' usual install folders are added to `ponsd`'s and the app's PATH rather than resolved at each start, so lane agents and everything else that runs a CLI find the same one, and what was found before still wins. |
| 2026-12-08 | Every project's approvals in the General chat (L119): the cards are the projects' own and a click is the ordinary `chat_answer` to the project, so there's nothing to keep in sync and no new thing that can approve. One local request reads every project's `chat.json`, rather than extending `pons_general_status`, because that one is the general agent's tool and the details must not reach its conversation; so this read has no MCP tool or CLI command (agents already read approvals per project). An answer says when its approval was asked, since ids count per chat. The warning before expiry reuses the `chat_approval` switch instead of a new kind, and only warns: the 30 minutes stay. The owner then made the Decisions page the one place for everything that waits on them: it shows the same list above the decisions, and approvals and decisions stay separate underneath. |
| 2026-12-08 | Your machines (L117): computers on the owner's Tailscale account let each other in automatically, as the owner, commands included (the owner's choice over a one-tap approval); `shared` ones are kept out everywhere. Trust is `tailscale whois` on the socket's address, at enrolling and again at every use, with the token bound to the node, so leaving the account or being labelled takes effect without revoking anything. Exclusions are by stable node ID, passed between machines and asked for before a new machine is let in; passing on can only add, so a machine can't lift another's. Remote access is therefore on over Tailscale unless the owner ever set it. Only the app sends to other machines: no CLI, MCP or socket path exists for agents to use. |
| 2026-12-08 | Your machines: what's sent is checked like what comes in. Before a token or request leaves, Tailscale must say the address is the chosen node's, and the rules for getting in must hold for it, so a reassigned address or a machine that changed hands gets nothing. Removing a machine therefore works both ways (it only kept that machine out before). The check is in the sending process, not asked of ponsd, which may be older or stopped. |
| 2026-12-08 | Your machines: before anything is sent, Tailscale is asked anew, once connected, for every connection. A few seconds' reuse was tried first and withdrawn: a new connection or a retry could send a token to whoever had the address since. That's 0.1 to 0.2 s and up to two processes per request, so requests made together share the questions, and the app reloads another machine's projects on events instead of short timers. Getting in keeps its 5 s. |
| 2026-12-08 | Owner-only tools: one list that the policy, the deny rules and `pons mcp` share, and a test that every MCP tool is in a list, because the copies had drifted apart. Secrets, accounts, authority and the service ask the owner rather than being refused, so a chat can still set up a repo when asked. A yes to protected paths or a secret waiver names the tree and parent shown: asking again after a change is cheaper than landing something nobody looked at. |
| 2026-12-08 | One General (L117): it lives on one machine and the others show that chat over the connection they have, because copies of a conversation that runs commands can't be merged. Where it was used first is the one fact each machine knows about itself and that doesn't change, so it picks the long-used one with no setup. But once settled it's kept, even against an older history that turns up later: moving by itself is worse than a less good home. It's stored on every machine and passed along with the exclusions, so there's no new endpoint and an older Pons notices nothing. While the home is away nothing falls back by itself, as two Generals would come of it; "for now" is the owner's click, per computer. What every machine's General asks stays in sight wherever the home is, since an owner who moves it hasn't answered anything. Approvals expire by the host's time, sent with them, because two computers' clocks needn't agree. `general_waiting`, which was local only, now answers the owner's other machines; phones and other tokens stay refused. |
| 2026-12-08 | Agents run in a sandbox: macOS's own `sandbox-exec` around each run, which denies a list of things and allows the rest, rather than allowing a list: builds and tools write all over the home folder, and an allow list would break them one by one. It's off until the owner has tried it. A run that should be sandboxed and can't be doesn't start. Its Pons tools use a connection of the run's own, held by a wrapper outside that says which run it is, so `ponsd` didn't need to change. |
| 2026-12-08 | Sandbox: linked files are left to macOS's own check rather than looked for before a run: looking takes seconds on a big checkout and is out of date at once. The cost is that a tool can't change its own linked files in place. Only Pons starts sandboxed programs, instead of giving callers a command line, so that what they have open is settled in one place. |
| 2026-12-08 | General directs other machines' projects (L117, release B part 2): through their main chats only, as it does here, rather than with the full set of Pons tools there, so what crosses machines stays a message and two reads, and every project keeps its own rules, approvals and checkout on its own machine. A project is named by the same reference the app uses, and General gets it from `pons_general_status`, so there's no second naming scheme. Only the home's ponsd sends, for its own socket, as L117 decided only the app and nothing an agent can reach does; `/v1/rpc` refuses it so a machine can't be used to reach a third. The relayed message stays General's (`agent:general-chat`), not the machine owner's, and a Pons that would record it as the owner's is refused rather than trusted. Answers are read from the project's log, as here, so a missed event costs at most 15 s and nothing is reported twice. |
| 2026-12-08 | General's messages to projects are checked in `chat::send`, where every message is queued, rather than in each request that sends one: `general_send` was checked but an ordinary `chat_send` from General's run wasn't, and a new entry point would have had to remember. Over `/v1/rpc` a peer's General stays General for `general_send` as for `chat_send`, so being one of the owner's machines never counts as the owner's yes. The receiving machine can't see the home's watches and approvals, so a message relayed by the machine General lives on is taken as checked there; one from any other machine is checked like a local one. A peer's General keeps its name on every other remote request that records who acts too, rather than on a list of them: decision answers had still turned it into the owner, so General could answer the owner's decisions past the check. |
| 2026-12-08 | General's messages to unwatched projects (L112, L117): the owner's yes is checked where the message is sent, not only in the permission prompt, because the general chat can also reach `general_send` from its shell (`pons general send`), where the approval mode decides and Full access asks nothing. The yes is the approval the prompt (or a run asking) records, matched to the project and the text and used up by the send, rather than a token passed along, so the MCP tool and Claude Code's prompt need no new plumbing. A remote send takes the session before it waits on the other machine and doesn't note the answer as awaited if the session changed, so a late reply can't wake the next session. |
| 2026-12-08 | A remote request that names an agent keeps it, for every request and from every token, a peer machine's included, rather than peers' claims becoming the owner and a list of requests that keep General: the list kept missing some (approvals, `!` commands, the approval mode, queued exits, watches), each one a way for a peer's General to act as the owner. An agent is less than a person, so keeping the claim can only refuse more, and the person-only checks downstream already refuse agents. One conversion (`Caller::actor` in `remote.rs`) does it, and a test reads the protocol's source so a new request that records who acts can't go untried with a peer's General. Claims that aren't `kind:name[@model]` are refused instead of guessed at. |
| 2026-12-08 | Sandbox setting: one global, owner-only setting, `sandbox` in `agents.toml`, off by default, rather than per repo, since a repo's file could be written by an agent. It covers every run Pons starts for an agent, checks and previews included, because they run the lane's code; what a person runs (deploys, `!`, "Run here") stays outside. Codex in Ask and Auto keeps its own sandbox rather than nesting. If the settings can't be read, runs don't start, rather than guessing off. The setting is read when a run starts, so turning it on doesn't stop running agents. |
| 2026-12-08 | Without the sandbox, once: the owner's choice for one lane agent's start, in the app or their own terminal, rather than per chat, check or preview, which is what jobs like simulators need. It isn't carried over to follow-ups, queued agents or fixers, so the exception is exactly the start the owner chose; a longer one is a new start. |
| 2026-12-08 | Sandbox, the run's connection: it enforces the run's approval mode and Pons's policy itself rather than relying on the agent's permission prompt, since anything in the sandbox can talk to it. Auto there is Pons's policy, as Claude Code's classifier can't be checked from outside. A prompt's Allow is passed on once, for the same input, so a card isn't asked twice. Making or registering repos is refused to sandboxed runs, and no repo is added while one is going, rather than updating live sandboxes: a profile is fixed when the run starts. The cost: adding a repo waits for idle chats to end or be stopped. Pons's git runs without hooks or file-system monitor everywhere, not only around sandboxed runs, since it's the owner's git that would run them. |
| 2026-12-09 | Secret requests (L120), rebuilt on T3 Code's model (`request_secret`, pingdotgg/t3code PR #15907) after a first design that also let the owner paste from the composer and redacted transcripts as a backstop: only an agent asks, the owner answers on a card, and the value goes from the card straight to the keychain, so no chat store ever holds it and there's no redaction of history to get right. Unlike T3 Code: the keychain rather than 0600 files, the value is used as an environment variable in one Pons-run command with its output redacted rather than as an opaque reference two tools accept or a file the agent can read, the owner picks scope and lifetime, and the tool doesn't block, so the card outlives the turn. Records live in one locked file under `~/.pons` rather than the chat's folder, since lane chats are archived and one-use must be counted once across processes. Each value has a keychain account of its own, so a delete can't race a newer save of the same name. |
| 2026-12-09 | Secret requests' lifecycle after the security review: deletes count only when confirmed (Linux `secret-tool` checks with a lookup), a failed keychain write is treated as possibly written, and every outstanding account is kept until deleted. A lane's close is a record in the secret store (repo, lane, time) taken under its lock, with the lane's archived agent chat as a second marker the sweep reconciles from; lane identity is by time (requests made before the close) rather than the engine's lane, so the store never has to open the repo, and a fresh agent session in the same lane keeps the lane's secrets. |
| 2026-12-09 | Secret requests: a pending lane close is settled from the facts, never from which error a landing or removal ended with (sixth security review: jj-lib exports git refs one by one and keeps the ones it wrote, so an export error can follow trunk moving in git). Cancelled only when the lane is still there on the same change and that change is on trunk neither in jj nor in git; closed when it is on trunk or the lane is gone; left pending when that can't be read, and settled from the same facts at the lane's next landing or removal. Chosen over making the export all-or-nothing, which jj-lib doesn't offer, and over closing on every error, which would revoke the secrets of lanes whose landing was refused (nothing to land, conflicts, checks). |
| 2026-12-09 | Build output cleanup (stage 1 of lane storage): delete a finished lane's build output rather than share it between lanes or skip cloning it, because builds rewrite most of it anyway and lanes stay after landing. What counts is a per-repo list of `<folder>/<entry>` rules naming only what a tool itself creates inside its folder (`target/debug`, never `target/`), after the owner lost notes kept in `target/` to a whole-folder cleanup; generic output folders like `dist` aren't in the default because their contents can't be told apart. Only git-ignored entries without tracked files ever go, so a wrong list can cost a rebuild, never source or someone's notes beside the build. Folders are renamed out of the lane before deletion so an interruption leaves trash, not a half-deleted `node_modules`. Agents running or queued, chat follow-ups and previews make a lane busy; `ponsd` sweeps for lanes that were busy when they landed. Private notes get their own ignored folder in each lane, archived under `~/.pons/private/` on removal, rather than relying on agents to avoid build folders. |
| 2026-12-09 | Build output cleanup's safety boundary: every path (dry run, by hand, automatic) goes through one planner, and the last check (a fresh snapshot, agents, previews, the lane folder and each entry's identity) runs under a per-lane file lock that agent, queue, follow-up and preview starts also take, shared, while they mark the lane busy, rather than a second unsynchronized check. Cleanup only moves entries out with checked, no-follow renames (directory-relative on Unix) and never deletes in place: a failed rename is reported and left. Candidate trees holding a repository, Pons's folders or a mount stay whole. Automatic cleanup became internal, so a request can't mix dry run and automatic mode, and a landing only queues it. |
| 2026-12-09 | Build output cleanup, after the second review: the cleanup lock became the lane's lock (the only per-lane lock there was), held shared by every engine operation that changes a lane (land, unland, sync, undo, removal, lane snapshots) as well as agent, queue, follow-up and preview starts, rather than a second lock or more checks: a check can't stop a writer that never looks. Snapshots wait instead of failing, since every status read snapshots. Under the lock the last snapshot comes after the last scan of the build output, and each entry's tree is inspected again there. Deleting uses held folder handles from `/` (`openat`, `fstatat`, `unlinkat`, device and inode checked on the way) instead of a path-based `remove_dir_all` after a separate inspection; it stops at protected names rather than inspecting first, since the entries were inspected in the lane moments before and only build output can go before the stop. So the report can say what deleting kept, `pons lane clean` deletes before it answers, on its own thread in `ponsd`. Protected names are compared with Unicode case folding, not just ASCII, because APFS treats `ſ` as `s`. Windows has no `openat`: cleanup is refused there for now rather than kept on a by-path check. |
| 2026-12-09 | Disk guard (stage 2 of lane storage): one per machine, over every volume holding lanes or main checkouts, rather than per repo, since repos share disks. Each line is the smaller of a percentage and a size, so neither big nor small volumes get silly thresholds. Cleaning below the action line goes through stage 1's per-lane cleanup only (oldest landing first, stopping once above the warning line), so the guard adds no deletion path and inherits its locks and refusals; repos with automatic cleanup off are left alone and reported apart. When cleanup can't free enough, agent starts (not lane creation, queued continuations or follow-ups) are refused until the owner's time-limited override, kept in the settings file so only the owner can set it. Notifications go through an inbox the existing watchers read, like red-trunk alerts. Tests use a fake free-space file (`PONS_DISK_FAKE`), never the real disk. |
| 2026-12-09 | Shared build cache (stage 4 of lane storage), opt-in per repo: a seed of Cargo profile folders kept from the last finished lane (moved out of cleanup's trash, never copied) and cloned copy-on-write into new lanes and checks, with every package but the checkout's registry and git packages stripped of its build state; plus sccache with a cache folder, cap and Unix-socket server of Pons's own when it's installed, through a wrapper that reads the settings at each compile (so runs already going follow a new cap or off) and a local-only config of Pons's (so the user's sccache config can't send compiles to remote storage or distributed compilation). Seeds and their clones hold no links. Not a shared or copied target folder: cargo trusts timestamps and sizes, and measured here a copied one reused almost everything, including a same-size edit with an older timestamp, a stale build. Dependencies are what's safe to share; the workspace's crates are rebuilt. Off while agents run in a sandbox, so a sandboxed lane's output never reaches another lane or a compile server outside it. |
| 2026-12-09 | Build cache, stopping Pons's sccache server: with a control config of Pons's and the binary the wrapper recorded, rather than the user's config and whatever `PATH` holds then, since sccache reads its config before every command and a stop that fails leaves the old cap in use. When it fails anyway the socket is removed, rather than reporting success or failing the settings change: no compile reaches the old server, which exits once idle. Only a socket that can't be removed fails the change. |
| 2026-12-09 | Storage view (stage 3 of lane storage): sizes are measured in the background into a per-repo cache (`.pons/storage.json`) that requests answer from at once, rather than walked on demand, because build folders take minutes to walk; a stale cache starts a new measurement and only an explicit wait blocks. Build output is stage 1's planner's answer, so "what cleaning frees" matches what `pons lane clean` deletes. Sizes are allocated blocks, an upper bound under copy-on-write clones ("up to"), with APFS's per-file private size as the lower bound where it exists, rather than a single figure that is either inflated or unknowable. The page adds no deletion path: cleaning is stage 1's flow and removal is `lane_remove` after stage 1's dry run has re-checked the lane, both offered only for landed lanes nothing is using. The phone gets a one-line read-only summary, since it was a single read request. |
| 2026-12-09 | MCP connections (L127), step 1: a machine-level store of remote MCP servers with per-repo access granted only by the owner. Static bearer tokens come from existing Pons secrets until OAuth sign-in (step 2) and the app page (step 3). |
| 2026-12-09 | MCP connections pass through Pons (the owner's decision) instead of reaching sessions as `http` servers with a `headersHelper`: two security reviews of the helper design found the token on argv as a session capability, the run's identity selectable by the caller, redaction that missed rotated and shadowed values, and approval cards keeping tool inputs, and each fix added machinery while sessions could still read the token. Now `ponsd` alone holds tokens and calls the servers, sessions see the tools on Pons's own `pons` server as `<connection>__<tool>`, and `pons mcp` forwards calls on `ponsd`'s socket for the run it serves, the identity approvals already use, with the grant checked on every call. Redaction, sessions and the helper went; OAuth refresh (step 2) needs only `ponsd`. |
| 2026-12-09 | Lane cost (stage 5 of lane storage, stage A: measure): `pons lane cost` reports counts (files, folders, links), data bytes and allocated blocks per lane, with build output taken from cleanup's own planner so stage 1, stage 2 and this report agree on what build output is, and jj's stat cache and the git index apart. Shared blocks are reported as the file system allows instead of guessed: APFS turned out to say per file how much no other file shares (`ATTR_CMNEXT_PRIVATESIZE`), so on macOS the report adds that up; on ext4 allocated blocks are real; on btrfs and XFS it says it can't tell rather than reading extent maps (`FIEMAP`), which nothing here could test. It reads only, takes no lock, and in `ponsd` runs off the repo's thread like `lane clean`. `lane new`'s `PONS_TIMING` phases were split further (load repo, index fill, lane files, metadata, view; a line for scoped lanes and one for the API request) and `scripts/bench.sh` gained a scoped-lane row, the cost report per lane and the phases. |
| 2026-12-10 | MCP connections (L127), step 2: OAuth sign-in is done by `ponsd`, which alone holds the tokens, with the start-then-poll shape the app's page will use (start returns the URL, a status request follows it). The client is registered dynamically per sign-in as a public client (the loopback port changes each time, and many servers don't allow any port), with PKCE S256 and `resource` required; servers without dynamic registration are told to use a static token as a Pons secret rather than Pons keeping pre-registered client ids. Tokens, the client and the endpoints share one keychain item and the store keeps only status fields, so the store can't redirect a token; refresh is lazy (when a call needs the token, a minute early, or on a 401) and serialized so rotating refresh tokens aren't spent twice; a refused refresh marks the connection expired rather than deleting the tokens, so removal can still revoke them. |
| 2026-12-10 | MCP connections (L127), step 3: the app's page lives in Shared assets beside Secrets rather than in Settings, since connections, like secrets, are machine-level things agents use, and Settings holds the app's own preferences. "Unreachable" comes from a check `ponsd` makes on request (listing the server's tools and returning only a count or a fixed reason), run once when the page lists a ready connection and on **Check**, rather than a status kept in the store, so the store stays status fields of sign-in only and nothing polls remote servers in the background. Remove doubles as sign-out: a separate sign-out would need `ponsd` to forget a live connection's tokens, which step 2's removal binding refuses by design. The phone gets no list (listing isn't a remote request; adding one and a screen was more than this step). |
| 2026-12-10 | Paths that differ only by case on a case-insensitive file system (L132) are **frozen**: computed from trunk's tracked paths alone (names equal after Unicode full case folding, and everything under them), never changed by a snapshot or a landing, with edits on disk under them reported by `lane new`/`pons status` and refused at landing unless the owner passes `--drop-frozen-edits`. This replaced inferring which changes inside a colliding group were real (keeping a "deleted" path when its twin held its place on disk, proven by device and inode, and remapping added paths to tracked spellings): four review rounds each found a finer case where the inference silently lost or kept a change (a rename inside a colliding folder, `I` beside dotless `ı`, a file turned into a folder under a colliding parent). Freezing can't lose a change silently, since whatever it doesn't record it reports and landing refuses. The cost: colliding paths can only be edited on a case-sensitive file system, and names folding equates but a file system keeps apart (`I`/`ı` on APFS) are frozen too. |
| 2026-12-10 | Decision provenance (L138): every close of a decision records its client (`closed_via`), and answering and dismissing need a named person and a person's client, with no default to the local user. ponsd derives what it can rather than trusting the claim: the remote token (phone, peer or other, with device and id) over `/v1/rpc`, and the socket peer's pid and program from the OS locally, where the client's name for itself is otherwise only its word. Chosen over a per-client secret for the desktop, which a same-user process could read anyway (L130); the OS-reported program adds an audit observation when available, but does not authenticate a human action or distinguish a person using the CLI from an agent using it. The in-run refusal moved into `pons-api`'s `dispatch`/`run_local` so every pons-api client gets it. |
| 2026-12-10 | Long Bash commands in the chats (#247, L136 part 2a): a probe against Claude Code 2.1.337 in live stream-json mode showed background Bash works (the turn goes on, and a finished command wakes an idle process with a turn of its own), a PreToolUse hook's `updatedInput` can set `run_in_background` without bypassing permissions, and `CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS` moves a long foreground command to the background instead of stopping it. So the chats get both: the hook (`pons chat hook bash`, pure matching on the command, no external script) for obvious waits up front, and the 30 s auto-background net for the rest, rather than a hard cap (`BASH_MAX_TIMEOUT_MS`) that would kill builds. Lane agents keep Claude Code's defaults for now. |
| 2026-12-10 | Stopping one of a chat's commands (L136 part 2b, #247): the owner sees what the chat runs (background tasks and the running turn's open tool calls, with elapsed time) by the composer and stops one without stopping the turn. Decision 22: Claude Code does the stopping, through its `stop_task` control request on the live process's input, and Pons never finds or signals the command's processes. A first version fell back to signalling the task's process group when Claude Code didn't act; two reviews showed a process can't be tied to a task safely from outside (command-line matching can pick another task's shell, and cleanup owed after TERM was lost when the process record went), so it was dropped. A probe against Claude Code 2.1.337 showed `stop_task` works idle and mid-turn (the turn carries on; an idle process isn't woken) but answers success for unknown ids, so Pons checks ids itself and shows "Stopping…" until the task's end arrives, giving the stop up with a notice if Claude Code refuses or the task still runs after 20 s. Only background tasks get Stop: foreground Bash calls move to the background after 30 s. Owner-only like `!` commands (remote `shell`); the stop is recorded as a notice, the task's end says `stopped` so failure alerts skip it, and the chat is told not to rerun it. The header's "Background tasks · Stop" row became these rows; stopping all of them (`chat_stop --background`) stays, shown when two or more run (or when the client may not stop one: a write token that isn't the owner's). |
| 2026-12-10 | Failure alerts (#244): one detector over `ChatEntry` transcripts serves both sources, because the main chat's live turn and a lane agent's chat are written by the same stream-json parser. The main chat is read from the `chat` `entry` events `ponsd` already sees. Agents are read by `ponsd` bringing their chat up to date on each notification poll, since nothing else reads an agent's chat while it runs. False positives were the main worry, so failure text counts only in shell output, only as a capitalized `FAILED` or a few rollback and deploy phrases, and never from commands that read or search. Pons's own tools and `<tool_use_error>` hiccups don't count. The rate limit is per receiving watcher with trailing alerts, so a chat that keeps failing is heard from without flooding, and a watcher of many projects or lanes isn't flooded either (a per-source limit gave every new lane a fresh allowance). A background command's failure arrives as a `task_notification`, often after its turn, so the parser records a backgrounded task's end as a `task_end` entry that counts in or out of a turn, and a turn Claude Code starts by itself is recorded as a turn (L136 part 2b). Risky patterns bypass it; generic words such as `service` or `release` are left out because every match bypasses the limit. Settings belong to the watcher and store only the difference from the defaults, so new default patterns reach everyone. The limiter lives in memory: a `ponsd` restart costs at most one extra alert per watcher. |
| 2026-12-11 | Secret requests in General (L119 + L120): open requests wait in General's list with the approvals, because an owner who watches from General otherwise never sees a lane agent's request. Through the same `general_waiting` read (a `secret_requests` field) and the asking project's own fill and decline, so there's still one record and one way to answer. `pons_general_status` gains `open_secret_requests` per repo, since a repo's chat status has only its main chat's. The card's field became a masked textarea after finding a password input drops a pasted key's line breaks; multi-line values are kept exactly (trailing line break included) and checked for lost line breaks on the host as well. The macOS keychain's limit comes from `security -i`'s 4095-byte lines: a longer value used to be split, stored cut short and echoed partly (hex) in the error. It's now refused before anything is sent, rather than passing the value in arguments or switching to the Security framework, which would change which app the keychain trusts for every existing secret. Lifting the limit (splitting values over several items, or the framework) is left for a decision. |
| 2026-12-11 | Long keychain values (L145, owner decision 23: split): a value longer than one item holds is kept in numbered parts under the same service, with a manifest in the item under its name, rather than the Security framework (which would change which app the keychain trusts). Parts alternate between two slots (`#a…`, `#b…`) so a write never touches the parts the head names, and the head switch is one item write: a write that stops anywhere reads as the old or the new value, never a mix, and leftovers are bounded and removed by the next write or delete. The manifest carries the value's length and SHA-256 (in the keychain beside the parts, never in an error), so anything else that loses or changes a part reads as damaged instead of a wrong value. Splitting is done once, below every caller (secrets, card-saved secrets, raw items), for every backend with its own item size (macOS from the line limit, Windows 2560, the test file backend 2000); values that fit stay one item, so existing secrets are unchanged. A cap of 64 KB refuses absurd sizes. The GitHub App's private key keeps its own older chunking (`pons-parts:`), which still reads. |
| 2026-12-11 | Decisions in sync across surfaces (decision-sync, owner report): the decisions stay in each chat's `chat.json` only, and the fix is that every reader hears about every change, rather than a second store or a client-side merge. The chat card's long poll wakes on a change to the open decisions as well as on entries, ponsd emits a status event after any chat request that changed them (not only the five decision requests: unsend and a cleared queue reopen), and every read, event and reply carries the chat's `decisions_rev`, so each surface ignores anything older than what it shows. Timing (forgetting a local close once a read agreed, comparing at the start of each wait) was tried first and failed review: an answer unsent before any read saw it closed stayed hidden, an overtaken phone poll brought back a dismissed decision, and a change between two long polls waited 25 s. A per-chat revision written in the same update as the change orders all three without clocks or cursors (a dismissal doesn't move the transcript's `seq`). An answer the owner gives in the general chat to a project's decision was impossible to record (General's mark went to General's own decision with the same id). Now General marks it in the project with evidence from its own transcript, and the project's chat is told by a Pons event in the same update, so the project's agent learns the answer without an agent's message ever counting as the owner's. Unwatched projects take only an option's label this way, since General talks to them otherwise only with the owner's yes. |
| 2026-12-11 | Connectors (L143): Pons signs in to the CLIs' MCP servers by running each CLI's own commands (`claude mcp login`, `logout`, `list`, `add`, `remove` and the same for `codex mcp`) as child processes, rather than doing OAuth itself and writing their token stores. Claude Code keeps MCP tokens in the same keychain blob as the claude.ai login, in an undocumented format, so writing it could sign the owner out; driving the CLIs leaves every token where the CLI reads it and Pons never sees one. Sign-in runs in `ponsd` (it outlives the app and is never inside a run), only on a person's click (the Connectors page, or the card an agent's `pons_connector_signin` raises; agents never start it), and the child's output is reduced to fixed words and dropped, since it carries the authorization URL and codes. |
| 2026-12-11 | Connectors terminal sign-in (L143, #253 release blocker): Claude Code 2.1.341 requires a terminal even for its browser callback flow. `ponsd` now creates a private controlling PTY through `pons-platform`, keeps stdin open without answering prompts, drains and drops output, and kills the entire process group on every outcome. Codex 0.159 login was verified with pipes in the release check and keeps them. Startup errors no longer blame a browser decline. Codex Add can start OAuth on its own; no skip-login option is advertised, so the Add form and MCP tool explain that behavior and the existing 30-second limit. |
| 2026-12-14 | Decisions across sessions (L156, owner report: stale cards piled up after handoffs): open decisions carry over to the next session, which owns them, rather than being withdrawn when a session ends, because the spec keeps them past sessions and the person may still want to answer. The fix is in what the chats are told: the briefing says the open ones are the new session's and to withdraw the stale ones with a reason, and the settle turn, queued exits and both system prompts (repo chat and General) ask for the same review before a session hands off. `reset` stays a hard stop with no turn, so the next briefing does the review. |
| 2026-12-14 | Door-less MCP policy (#268, L155, decision 33): share the chat's static rules and input policy in pons-api, render Claude settings from them, and opt a trusted MCP process into enforcement with a session-bound `--enforce` argument. Check policy and wait for cards through ponsd with no local fallback; session reset revokes the binding. Preserve the door path and legacy behavior. Auto asks conservatively here because no backend-neutral classifier exists. Process isolation and Codex launching remain separate work. |
| 2026-12-14 | Progress heartbeats (L159, #272): deterministic local facts on existing status responses, with a separate daemon status tick, so silent delegated work stays visible without paid periodic turns. Stall transitions use the existing Pons event queue; recovery and queue handoffs are UI-only under `progress.notify = "changes"` pending the owner's wake-policy decision (default `stalled`). Deduplication lives beside the receiving chat's queue and unflushed transcript entries in one atomic state update, rather than a daemon-local set or a separately saved cursor that could repeat or lose a notice on restart. |
| 2026-12-14 | Codex repo main chats (#268, L155 step 4; owner decisions 29–36): expose the app-server adapter for repo chats, leaving General on Claude. Provider changes settle and archive the old session before applying the new choice and briefing; a failed settle holds the switch and its queued messages. Bind door-less MCP enforcement to a Pons session id created before Codex returns its thread id, reject inherited Pons server fields, and require the old connection's child to be gone before resuming. Retain the defensive native-question handler with question IDs and show unknown dollar coverage explicitly; #274 below corrects the release-1 question capability claim. The first release selects Ask, delegates all edits, accepts text and file paths without images and has no steering; real-machine sandbox/resume checks remain release gates. |
| 2026-12-14 | Codex real-machine findings (#274, L161): approve tools only on the enforced Pons MCP entry so Codex's redundant approval gate does not reject them; explicitly use the running daemon's socket. Release 1 asks questions in prose or Pons decisions, without experimental tools. Keep the full MCP inventory check despite 0.159.2's extra discovery child. Interrupted input can remain in native history; warn before resending, and display absent context usage as unavailable. Fake-only fixes do not clear the real-machine release gates. |
| 2026-12-14 | Codex code-mode routing (#274 F11): retain the F10 host disable because the standalone V8 host is outside the native OS sandbox. Use 0.159.2's `direct_only_tool_namespaces` for `mcp__pons` so model metadata selecting code-mode-only cannot hide Pons tools. Pin namespace spelling and both host fields false (either true selects the host), and verify them on every open. Direct calls retain the enforced MCP policy. Fake coverage is not release clearance. |
| 2026-12-14 | Agent completion latency (L162): split file-only exit polling and its bounded one-second batches from the full repository notification loop. A slow repository snapshot or review previously held up completions for every repo and prevented due batches from flushing. Keep notification switches, self-cause filtering and live-input semantics; queued steps and their recent history use the same exit-file path. |
| 2026-12-14 | MCP approval lifetimes (#274 F12): pin Codex's per-Pons tool timeout to the card lifetime plus 120 seconds and verify it on every start/resume, since 0.159.2's outer timeout drops the request without notifying the server. Also cancel an enforced call's card on MCP cancellation and refuse dispatch after the waiter stops. Keep Claude's per-Pons total and idle deadlines beyond the card too. Fake clients cover timeout/retry, late Allow and cold-resume drift; no real agents were run and the release gates stay open. |
| 2026-12-14 | Self handoff end (L163): a separate, argument-free chat tool schedules archival at successful completion of the current turn, reusing the shared settle archive and briefing path for Claude and Codex. Pons derives authorization from the running turn’s recorded user messages (human, or General’s checked send to a project), records the message seq and sender, and uses the final answer as the summary. Event-only and agent-only turns cannot discard their context. Chosen over relaxing `pons_chat_end`, which still queues the owner’s separate settle turn. |

### Desktop project worker controls (#299, #314)

Opening Activity in a local project chat resolves its unique legacy route.
While visible, it refreshes the latest bounded owner snapshot every five
seconds. Each matched worker includes its lane for display. Stop requires
inline confirmation for the same thread and dispatch identity. A lost
response triggers a fresh read and never repeats the command. Transcript
reports remain historical. Agent, independent and remote chats never
inherit controls from a project association.

The paired phone shows recent workers in Details for owner project chats.
Each inspection resolves the unique project chat from the paired catalog.
Only a running row issued by that client can request a stop. The row is
consumed before sending, including on transport failure. A different host
or route remounts the panel and drops pending confirmations. The daemon
still revalidates the exact dispatch and current permissions.

### Independent worker scheduling (#314)

A conversation reserves at most four requests including pending approvals
and outstanding results. After approval, both delegated and local owner
starts share six launch or running slots per Pons home. Waiting chats take
turns, FIFO within each chat. The private queue stores hashed chat identities
and lock numbers only. A cancelled or dead caller loses its reservation.
The next election discards stale entries. At most 64 tickets can be active.
The wait ends after 30 seconds or earlier on expiry or revocation. No lane
is created on timeout. Retry explicitly. Existing work is never preempted.

### Direct project checks (#302, #317)

An enforced independent conversation can call pons_chat_threads with
op project_check and an optional full expected_revision. This runs the
local status policy, checks the exact registered checkout and both hold
generations, then revalidates the binding and active turn after the read.
The result reports the effective worker mode and the local Git HEAD if
observable. It grants no writes, starts no worker and does not query CI.

### Earlier conversations (#312)

Desktop and phone load legacy General history through chat_log. The daemon
returns history_only for a settled legacy session. A running or queued turn,
session handoff, watch, relay awaiting a reply, task, shell, decision, approval,
secret request or connector request keeps its original controls. This flag
only affects presentation. It conveys no authority, stops no work and moves
no credentials. Explicit compatibility operations remain available to old
clients. New Chat creates a separate conversation without importing history.

### Legacy alias resolution (#312)

Resolving @general never creates a workspace, including during authorization.
Opening via MCP, the CLI or a paired client reads the old transcript and
returns created=false. A fresh profile gets an empty history. Settled history
cannot invoke or enumerate MCP connections. Existing watches and outstanding
work use the original identity. Explicit legacy writes remain compatible.
