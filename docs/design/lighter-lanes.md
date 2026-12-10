# Lighter lanes (lane storage, stage 5)

Status: stage A (measure) is built: `pons lane cost` / `pons_lane_cost`,
finer `PONS_TIMING` phases for `lane new`, and new `scripts/bench.sh` rows
(SPEC › What a lane costs). Results and what they mean for B and C are in
"Measurements (stage A)" at the end. Nothing from B or C is built.

**Decision (2026-12-10, owner): stop after stage A.** B (sparse lanes) and
C (the seed checkout) are not being built. On copy-on-write file systems a
lane's source files are already cheap, and build output is handled by
stages 1, 2 and 4. Revisit if Windows users with large repos show up,
since lanes there are full checkouts.

When a
stage lands, SPEC.md ("Copy-on-write lanes", "Storage", "Scale targets", the
decisions log) gets updated in that change, as AGENTS.md asks.

Related: SPEC › Copy-on-write lanes (M4), › Build output cleanup and private
notes (stage 1), › Watched snapshots, › Lane scopes, › Windows. Stage 2 (disk
guard) and stage 4 (shared build cache) are being designed in parallel; this
doc says where it touches them and doesn't decide them.

## Summary

- On a copy-on-write filesystem (APFS, btrfs, XFS), a lane's **source files
  are already cheap**: on a kernel-sized repo (about 97k files) a lane takes
  1.4 s to make and about 49 MB of real disk. The real cost per lane is
  **build output** (gigabytes to tens of gigabytes per lane on a Rust repo),
  and that belongs to stages 1, 2 and 4, not to how lanes check out files.
- Lanes are heavy where there are **no reflinks**: ext4 (most Linux machines,
  the cloud host's volume), Windows (NTFS), network drives. There Pons falls
  back to a full checkout (14 s and 1.9 GB per lane on the kernel). Lanes
  are also heavy on **very large repos**, where per-file costs (inodes, the
  stat cache, the git index, scans) grow with every lane.
- Recommendation: **measure first, then sparse lanes for scoped lanes
  (opt-in), then a Pons-owned trunk "seed" checkout that lanes clone from**.
  Don't build a virtual filesystem (FUSE, FSKit, ProjFS) or a hardlinked
  object store. Keep git worktrees.
- Estimate: about **11 to 15 agent-days** for the recommended stages, review
  rounds included, plus 3 to 5 optional days (Windows block cloning,
  lanes without git worktrees).

## What a lane is today

`lane_new` in `crates/pons-engine/src/repo.rs`:

1. `adopt()` any plain git commits on trunk.
2. Create an empty folder `<lanes dir>/<lane>` and run `git worktree add`
   into it (through jj-lib's `git::create_worktree`): a `.git` file in the
   lane, and `.git/worktrees/<lane>/` in the main repo with `HEAD`, an
   index and a throwaway unborn branch.
3. Create a jj workspace on the same repo (`.jj/` in the lane with its own
   `working_copy/tree_state`), a new change on trunk, and point the
   workspace at it.
4. With copy-on-write on (`lane_clone`, `PONS_COW`): clone every top-level
   entry of the main checkout except `.git`, `.jj`, `.pons`,
   `.pons-private`, `lane_clone_skip` and the lanes folder
   (`crates/pons-engine/src/cow.rs`: one `clonefile(2)` per top-level entry
   on macOS, which clones whole trees; `FICLONE` per file on Linux). Copy
   the main checkout's `tree_state` so the lane believes it holds the main
   checkout's tree.
5. Check out the lane's change (jj rewrites only what differs from the main
   checkout), then a **verifying snapshot**: any file whose size or mtime
   doesn't match the copied stat cache is hashed, and trunk's version is
   written again. This step is what makes cloning a live, possibly dirty
   checkout safe.
6. Fill the lane's git index with stat data jj vouches for, so the first
   `git status` doesn't hash every file.
7. Ignore `.jj` for git, create `.pons-private/`, write the pointer back to
   the main checkout. With a scope, clear the write bits of tracked files
   outside it (`scope.rs`, one `chmod` per file).

Without reflinks, step 4 is skipped and step 5 is a full checkout.

After that, each lane has: a recursive watch in `ponsd` (FSEvents or
inotify), watched snapshots on every change, a full scan after daemon
start, after rescans and every 15 minutes, a git index that Pons rewrites
whenever the lane moves (land, sync), and, after landing, a build-output
cleanup (stage 1).

## The problem: costs per lane

Kernel-sized repo (about 97k files in about 5k folders), M-series Mac, APFS,
numbers from SPEC › Scale targets unless marked. "Grows with" says what
makes it worse.

| Cost | Copy-on-write lane | Full checkout (no reflinks) | Grows with |
|---|---|---|---|
| Time to create | 1.4 s (0.8 s cloning, 0.37 s verifying snapshot, 0.15 s jj and git bookkeeping) | 14.4 s | files |
| Real disk for source | about 49 MB (inode and extent records for 97k clones) | about 1.9 GB | files, then bytes |
| Inodes | about 100k | about 100k | files |
| jj stat cache (`tree_state`) | about 5 MB (about 48 bytes a file, measured on a small repo) | same | files |
| Git index | about 10 MB (about 100 bytes a file, measured on a small repo), rewritten on every land or sync | same | files |
| Watched snapshot, nothing changed | 24 ms through `ponsd` | same | changed paths only |
| Full scan (daemon start, rescan, every 15 min) | about 0.4 s a lane | same | files × lanes |
| Linux watcher | one inotify watch per folder: about 5k a lane | same | folders × lanes |
| Scope permissions | one `chmod` per tracked file outside the scope, again after each land or sync | same | files |
| Build output | not shared once built: rough local readings of 3 to 42 GB per Rust lane | same | builds |

What this means:

- **For a small or medium repo on APFS or btrfs, lanes are already light.**
  The source checkout costs well under a second and a few megabytes. The
  disk problem people notice is build output, which stage 1 deletes when a
  lane is finished, stage 2 guards and stage 4 is meant to share.
- **Per-file costs multiply with lanes.** Forty lanes of a kernel-sized repo
  are 4 million inodes, 400 MB of git indexes rewritten as lanes move, 16 s
  of full scans every 15 minutes, and 200k inotify watches on Linux. Tools
  that walk the home folder (Spotlight, backup tools that don't keep clones
  shared, antivirus) see every lane as a full copy.
- **Without reflinks a lane costs a full checkout**: ext4 on most Linux
  machines and on the cloud host's volume, NTFS on Windows, network drives.
- **Lanes inherit the main checkout's ignored files.** Cloning gives a warm
  build when the main checkout has one, but it also copies whatever else is
  ignored there into every lane: large local data, editor state, and files
  like `.env` that hold secrets an agent in the lane can then read.

## What we can learn from Scion

Anthropic's write-up on replacing git for its monorepo
(<https://www.anthropic.com/research/redesigning-source-control>) is about a
much bigger problem (a 25 GB working copy, millions of checkouts a day), but
some of its principles carry over:

- **"The working copy is optional, and sparse by design."** Many jobs
  (diffs, bisects, reviews, many writes) run with no checkout at all, and a
  checkout "only pays for what it actually reads".
- **Sparse and virtual checkouts need no special support** when the client
  only asks for the trees it wants. Content-addressed, immutable objects
  can be cached anywhere without invalidation.
- **Seeds drift.** Pre-built seed checkouts fell behind main between
  refreshes. A seed is only useful if something keeps it at the tip.
- **Agents push on every limit.** Much of the work was saying no to
  brute-force patterns, like scanning the whole log instead of asking an
  index.

What doesn't carry over: Scion relies on servers that are always reachable and
a per-machine daemon serving objects. Pons runs on one machine, works
offline, and keeps git as the format other tools read. Pons's object store
is already content-addressed (git objects through jj-lib); the question here
is only how lanes lay files out on disk.

## Options

### 1. Sparse lanes, limited to the lane's scope

A scoped lane only gets the files in its scope plus a base set the repo
names (top-level files, build manifests, shared config). jj-lib already
supports this: each workspace has sparse patterns (`set_sparse_patterns` on
the locked working copy), stored in its `tree_state`, and checkouts and
snapshots only look at paths inside them.

- **Patterns are path prefixes, not globs.** A scope glob becomes the
  literal folders before its first wildcard (`src/auth/**` → `src/auth`,
  `docs/*.md` → `docs`), the same rule the scope overlap test uses. Wider
  than the scope, never narrower.
- **Base set.** A per-repo setting, e.g. `lane_sparse_base = ["Cargo.toml",
  "Cargo.lock", "rust-toolchain.toml", "crates/*/Cargo.toml"]`, expanded
  against trunk's tree to prefixes when the lane is made (a prefix can name a
  single file). Without it most builds fail at once.
- **Snapshots don't see outside the patterns.** jj-lib intersects every
  snapshot with the sparse matcher, so a file an agent creates outside them
  is **never recorded**. Today "snapshots record everything, so
  out-of-scope work is never lost" is a promise. Sparse lanes need the
  watcher to notice writes outside the patterns and either widen the lane to
  include them (then snapshot) or report them in `review` as unrecorded.
  Widening is the safer default.
- **Widening.** `pons lane sparse <lane> --add <path>` / `--full` and an MCP
  tool (`pons_lane_sparse`; the parity rule applies). Widening checks out
  the new files from the lane's change. `--full` turns it back into an
  ordinary lane.
- **Git.** jj writes the lane's git index from the full tree. Without
  `skip-worktree` bits on the paths outside the patterns, `git status` in
  a sparse lane shows the whole rest of the repo as deleted. The index fill
  (`lane_index.rs`) must set them, and the lane's worktree needs git's
  sparse-checkout config so `git checkout` and `git stash` don't fill the
  tree back in.
- **What it saves.** Everything per file in the table, in proportion to how
  much of the repo the scope leaves out: creation time, inodes, stat cache,
  index size, scans, watches, `chmod`s. On a full-checkout filesystem it
  also saves the bytes. On a scoped lane in a large monorepo that is 10 to
  100 times fewer files.
- **What it costs.** Tools that expect the whole tree (below). Unscoped
  lanes, which are most lanes today, don't change.

### 2. Materialising files on demand (FUSE, FSKit, ProjFS)

The lane is a mount. Pons serves directory listings from trunk's tree and
writes a file's contents the first time something opens it, the way VFS for
Git, EdenFS and Scion's virtual checkouts work.

Why not, for now:

- **Agents read everything.** `rg`, `grep -r`, `find`, language servers and
  test runners walk the whole tree within seconds of starting. On-demand
  checkouts pay off when jobs read a small part of the repo. An agent lane
  ends up fully materialised, having paid for the mount on the way.
- **Platform cost.** macOS: macFUSE needs a kernel extension, which means
  lowering the Mac's security settings. FSKit (user-space file systems) is
  new, needs a signed app extension that the user enables in System
  Settings, and its performance under builds is unproven. Linux: FUSE is
  fine on desktops but often missing in containers (no `/dev/fuse`), which
  includes the cloud host. Windows: ProjFS is an optional Windows feature
  that an administrator has to turn on. Microsoft itself moved from VFS for
  Git to Scalar, which is sparse checkouts plus background maintenance.
- **It moves Pons into the file system's hot path.** Every `stat` of every
  build goes through `ponsd`. If `ponsd` crashes or hangs, every lane hangs,
  including editors and agents in the middle of a turn. Today a daemon
  restart costs one full scan.
- **Watchers and snapshots.** FSEvents on user-space mounts is unreliable.
  On the other hand, a VFS would know every write itself, so watched
  snapshots would come for free. That doesn't outweigh the rest.
- **Size.** A file system per platform plus hydration, eviction and crash
  recovery: 15 to 25 agent-days per platform before it's dependable, then
  ongoing maintenance against OS releases.

Revisit when Pons manages repos with millions of files, or a cloud host runs
hundreds of lanes per repo where most lanes read little (reviewers, CI-like
checks). Linux overlayfs (lower layer: a clean trunk checkout; upper layer:
the lane's changes) is the cheapest version of this idea and fits the cloud
host if it ever needs it, but it needs mount privileges or user namespaces,
and macOS has nothing like it.

### 3. A content-addressed store shared by lanes

Keep one copy of each file version (by its git blob id) in a per-repo store
and build each lane by linking or cloning files out of it.

- **Hardlinks: no.** A hardlinked file is the same inode in the store and in
  every lane. Any tool that writes into a file instead of replacing it
  (editors that save in place, `>>` appends, build tools that patch files)
  changes it everywhere at once and corrupts the store. Pons's own scope enforcement
  clears write bits per file, which on a hardlink changes it in every lane.
  jj replacing files on checkout doesn't make agents' tools do the same.
  Measured locally, hardlinking each file was also no faster than copying it
  (about 20 s for 50k small files under load) on APFS.
- **Per-file clones from a store: slower on macOS.** One `clonefile(2)` of a
  whole tree cost about 10 µs per file locally (0.2 s for 20k files);
  cloning the same files one at a time cost 10 to 40 times more. Today's
  per-top-level-entry clone is already the fast path. On Linux, per-file
  `FICLONE` is what Pons does now, so a store changes nothing about speed.
- **No help without reflinks.** On ext4 or NTFS the only ways to share a
  file between a store and a lane are hardlinks (above) or copies (no
  saving).
- **What is worth keeping: a seed checkout.** Instead of a file store, keep
  **one clean, Pons-owned checkout of trunk** per repo (the seed), and clone
  lanes from it instead of from the user's main checkout:
  - It holds only trunk's files plus what Pons puts there (no user junk, no
    `.env`, no editor state), so lanes stop inheriting the main checkout's
    ignored files. A repo can still list ignored files to copy, like today's
    clone, but by name.
  - It's never edited by people or agents (read-only, watched), and it's
    already at trunk, so the check-out after cloning has nothing to rewrite
    and the verifying snapshot finds nothing to hash. The verifying
    snapshot still runs (it's what makes cloning safe); the saving in time
    is small, since most of its 0.37 s on the kernel is statting cold
    cloned inodes.
  - It follows trunk: after every landing or adoption the seed checks out
    the new tip (jj writes only the difference). That avoids the drift
    Scion describes.
  - It's the natural place for stage 4 to keep a warm build, if stage 4
    decides to build trunk once and clone the output into new lanes.
  - Cost: one more checkout per repo (copy-on-write, so mostly metadata), a
    checkout per landing, and one more workspace for the daemon to watch.
    Without reflinks it doesn't help creation, but it still removes
    inherited junk.

### 4. jj workspaces without git worktrees

Drop the per-lane git worktree: no `git worktree add`, no
`.git/worktrees/<lane>`, no per-lane git index to keep in step.

- **Saves:** one `git` subprocess at creation, the index (about 100 bytes a
  file per lane, rewritten on every land or sync), the stat-filling step,
  `git worktree prune` bookkeeping and the unborn `jj-worktree-*` branches.
  Small next to the clone itself: together about 0.1 to 0.2 s per lane on
  the kernel.
- **Breaks:** `git status`, `git diff`, `git log`, editors' git integration,
  shell prompts and every agent that runs git to see what it changed. SPEC
  promises these work in a lane, and agents rely on them more than on any
  Pons tool.
- **Verdict:** keep worktrees. A per-repo or per-run option
  (`lane_git = worktree | none`) for headless runs that only use Pons
  tools is cheap to add later if the measurements say the index is a real
  cost.

### 5. Lanes with no working copy

The cheapest lane is one with no files. Reviewers, question-answering
agents and checks that only diff can work from the change itself
(`pons_review`, `pons_files`, `pons_why`, `pons_log`). This is Scion's
"working copy is optional" applied to Pons. It's out of scope here (it's a
change to how agents and tasks are started, not to storage), but it's worth
an issue: a reviewer queued after a coder doesn't need its own checkout.

## Interactions

**Agents' tools that expect a full tree.** The main risk of sparse lanes.
An agent that greps for a function's callers in a sparse lane gets a
silent, incomplete answer, and may write code that breaks a caller it never
saw. Mitigations, all needed:

- Sparse only for **scoped** lanes, only when the repo opts in, never for the
  main checkout or unscoped lanes.
- The agent's prompt says the lane is sparse, which folders it has, and how
  to read the rest: `pons files --trunk` to list, `git show HEAD:<path>` to
  read one file (the lane's git HEAD is its base commit, and the worktree
  has every object), `pons lane sparse --add` to widen.
- A generated `.pons-private/SPARSE.md` (or similar) in the lane listing
  what's missing, which `rg` and `ls` will turn up.
- Checks run on the full tree (they already run on landing against trunk's
  tree), so a broken caller outside the scope is caught before it lands,
  even if the agent missed it.

**Builds.** A Cargo workspace, a pnpm workspace or a monorepo build graph
fails when a member's manifest is missing, and often when a member's source
is missing. The base set handles manifests. For source, a repo can name
build dependencies of each area, or simply widen to `--full` for lanes that
build. Expect most Rust lanes in a workspace like Pons's own to need nearly
everything, so sparse lanes pay off in large monorepos with independent
areas, not in Pons itself.

**Watchers and snapshots.** Sparse lanes have fewer folders to watch and
fewer files to scan, and the periodic full scan gets proportionally
cheaper. Writes outside the patterns need handling (option 1). A widening
rewrites the working copy, which already forces the next snapshot to be a
full one ("a working copy whose tree isn't the one the daemon's last
snapshot left"); a sparse-pattern change must also count as such a rewrite.
The seed is one more watched workspace and must never be auto-snapshotted
into a change (it's not a lane; nothing should land from it).

**Stage 1 (build output cleanup).** Unchanged for sparse lanes. Cleanup
must never touch the seed (it isn't in the lanes list; it should live
outside the lanes folder, e.g. `<lanes dir>/../seeds/<repo id>/`, or be
listed as excluded). Lane removal and archive of `.pons-private` don't
change.

**Stage 2 (disk guard).** Stage 2 needs a per-lane cost figure; the
measurement stage below should produce it (files, folders, real blocks
where the filesystem can say, build output separately) so both stages use
one number.

**Stage 4 (shared build cache).** The seed gives stage 4 an option: build
trunk in the seed when the machine is idle and clone `target/` (or
`node_modules`) into new lanes, copy-on-write. A shared `CARGO_TARGET_DIR`
across lanes has to deal with Cargo's build lock and with lanes on
different commits; sccache-style caches avoid that. Which one is stage 4's
decision; this doc only asks that the seed not rule either out. If stage 4
picks a shared cache outside the lanes, sparse lanes and the seed don't
interact with it.

**Windows.** Lanes are full checkouts today (`clone_entry` returns
`Unsupported`), so sparse lanes help Windows most. Windows 11 Dev Drives use
ReFS, which has block cloning (`FSCTL_DUPLICATE_EXTENTS_TO_FILE`, per file,
like `FICLONE`); adding it to `cow.rs` would give Windows copy-on-write
lanes on a Dev Drive. Cleanup isn't supported on Windows yet (no `openat`),
so build output stays until the lane is removed; that's a stage 1 item.
Long paths and reserved names already limit lane names; sparse patterns
don't add new path rules.

**Linux.** Per-file `FICLONE` on btrfs, XFS and bcachefs; a full checkout
on ext4, which is most machines and the cloud host. Sparse lanes help ext4
most. inotify watches (one per folder) are the scaling limit with many lanes
of a big repo; sparse lanes cut them. overlayfs is the Linux-only
alternative if the cloud host ever needs many cheap lanes (option 2).

**Scopes.** A sparse lane's files outside the scope that it does have (the
base set, prefix widening) are still made read-only as today. Widening a
scope (`pons lane scope`) should widen the sparse patterns in the same step.
Narrowing a scope never narrows the patterns automatically: files the agent
already has stay, so nothing it's working on disappears.

**Exclusive scopes, landing, sync, undo.** Unaffected: they work on changes
and trees, not on the working copy. jj checks out only within the patterns
when a sparse lane lands or syncs.

## Recommendation

1. **Measure before building.** Add a per-lane cost report and run it on
   the kernel benchmark, on ext4 and on Windows. If large repos and
   full-checkout filesystems aren't where people use Pons, stop after this
   stage: today's lanes are fine and the money is in stages 1, 2 and 4.
2. **Sparse lanes for scoped lanes, opt-in per repo.** Biggest saving where
   lanes are heavy (large monorepos, ext4, Windows, the cloud host), built on
   jj-lib's existing sparse support. Off by default.
3. **A seed checkout that lanes clone from.** Stops lanes inheriting the
   main checkout's ignored files (including secrets), makes cloning
   predictable, and gives stage 4 a place for a warm build. Only after
   stage 4's design says whether it wants it, or if measurements show the
   verifying snapshot matters.
4. **Not now:** a virtual file system, a hardlinked store, dropping git
   worktrees. Each is written up above with what would make it worth
   revisiting.

### Migration

- Every new behaviour is a per-repo setting, off by default
  (`lane_sparse = off | scoped`, `lane_seed = off | on`), plus an
  environment override for one process like `PONS_COW`
  (`PONS_SPARSE=off`, `PONS_SEED=off`).
- Existing lanes don't change. A lane's sparseness lives in its own jj
  `tree_state` (jj persists the patterns), so no metadata migration is
  needed; `pons lanes --json` gains a `sparse` field (patterns, or absent
  for a full lane), added rather than renamed.
- The seed is created on first use and rebuilt if missing or damaged
  (verified like any working copy). Old lanes cloned from the main checkout
  and new lanes cloned from the seed coexist.
- Turning a setting on affects new lanes only. A tool or flag on `lane new`
  can override per lane.

### Rollback

- Sparse: `pons lane sparse <lane> --full` turns any lane into a full lane
  in place (jj checks out the rest). Turning the repo setting off stops
  making new sparse lanes; existing ones can be widened in one command for
  all lanes (`--all`).
- Seed: turning it off goes back to cloning the main checkout, the code path
  that exists today and stays (it's also the fallback when the seed is
  being updated). Deleting the seed folder is safe at any time.
- Nothing here changes the object store, the operation log, git history or
  metadata, so rolling back never needs a migration.

## Staged plan and estimate

Agent-days are one agent's working day including its own tests. "Review"
adds the reviewer rounds this project usually runs (stage 1 took four);
estimates are ranges because the review count varies.

| Stage | What | Build | With review | Depends on |
|---|---|---|---|---|
| A | **Measure.** Per-lane cost report (files, folders, real blocks where the filesystem reports them, `tree_state` and index sizes, build output separately) as `pons lane cost` + MCP tool; `PONS_TIMING` phases for the seed and sparse paths; extend `scripts/bench.sh` with a scoped-lane row and a no-reflink row; run on the kernel, ext4 and Windows. | 1–1.5 | 1.5–2 | — |
| B | **Sparse lanes.** Setting and base set; scope → prefix patterns; `set_sparse_patterns` in `lane_new`; widen and `--full` (CLI, MCP, parity test); scope changes widen patterns; watcher reports writes outside patterns and the engine widens or reports them; `skip-worktree` bits and worktree sparse config in the git index fill; agent prompt and missing-files note; tests for snapshot coverage, land/sync/undo in a sparse lane, git status, Windows paths; SPEC. | 5–6 | 6–8 | A |
| C | **Seed checkout.** Pons-owned clean trunk workspace outside the lanes folder; created on demand; updated after land, adoption and fetch under the existing lane-lock rules; lanes clone from it with the main-checkout path as fallback; named ignored files to copy; excluded from cleanup, snapshots-into-changes and lane lists; tests; SPEC. Coordinate with stage 4. | 2.5–3.5 | 3.5–5 | A, stage 4's design |
| D (optional) | **Windows block cloning** on ReFS / Dev Drive in `cow.rs` (`FSCTL_DUPLICATE_EXTENTS_TO_FILE`), tested on a Windows machine. | 1.5–2 | 2–3 | — |
| E (optional) | **Lanes without a git worktree** (`lane_git = none`) for headless runs, only if A shows the index matters. | 1–1.5 | 1.5–2 | A |

Recommended (A + B + C): **11 to 15 agent-days**. Optional (D, E): 3.5 to 5
more. Stopping after A, if measurements show lanes are fine where Pons is
used, costs 1.5 to 2.

## Risks

- **Silent partial views (B).** Agents grep a sparse tree and miss callers.
  Mitigated by opt-in, scoped lanes only, prompt and note, checks on the full
  tree at landing. Residual: wasted agent turns, not broken trunk.
- **Unrecorded work (B).** jj never snapshots outside the patterns, which
  breaks the "out-of-scope work is never lost" promise unless the watcher
  catches every write outside. Without the daemon (CLI in-process) there is
  no watcher: in-process snapshots of a sparse lane must do a cheap walk of
  the folders outside the patterns, or refuse to land while they can't
  vouch. This needs a test that fails without the fix.
- **Builds that need the whole repo (B).** Sparse lanes may simply not help
  Rust or JS workspaces of Pons's shape. Measurement (A) and a per-repo
  opt-in contain this.
- **Git disagreeing with jj (B).** Missing `skip-worktree` bits make every
  absent file look deleted to git and to agents that trust `git status`.
  The index is reset whenever a lane moves, so the bits must be reapplied
  on every reset, not only at creation.
- **Seed drift or damage (C).** A seed that's behind trunk or was edited
  gives lanes stale files. The verifying snapshot after cloning stays (never
  skipped, as today), so drift costs time, not correctness. The seed must
  follow the same lane-lock rules as every other working copy writer.
- **Seed and stage 4 pulling in different directions (C).** Build C after
  stage 4's design, not before.
- **Disk accounting is hard (A).** `du` counts cloned blocks in full.
  (Correction, found while building A: APFS does say per file how much no
  other file shares, `ATTR_CMNEXT_PRIVATESIZE`, and `pons lane cost` adds
  it up. btrfs and XFS would need extent maps, `FIEMAP`, which A doesn't
  read; there it reports files, folders and allocated blocks as an upper
  bound, and `scripts/bench.sh` the `df` delta around creation.)
- **jj-lib upgrades.** Sparse patterns are a stable jj feature, but the API
  around locked working copies changes between releases; the pinned version
  contains it.
- **Windows (D).** ReFS block cloning only exists on Dev Drives and server
  volumes; most Windows machines stay on full checkouts plus sparse lanes.

## Measurements (stage A)

Measured with `pons lane cost` and `scripts/bench.sh` on APFS (macOS),
ext4 (Linux) and NTFS (Windows), for a small repo (Pons's own) and large
ones (tens of thousands to about 100k files). Exact figures depend on the
machine and aren't recorded here; the conclusions:

- **On copy-on-write file systems a lane's source costs almost nothing.**
  A cloned lane holds next to no blocks of its own even at kernel size;
  what it costs is file system records for its entries, plus jj's stat
  cache and the lane's git index. On a repo of Pons's size every figure is
  negligible.
- **Without reflinks a lane is a full copy** (ext4, NTFS), the same as
  `PONS_COW=off` anywhere, in disk and in time. On ext4 `df` and `lane
  cost` agree closely, apart from the separately reported stat cache and
  git index.
- **On Windows time, not disk, is the problem.** A large repo's lane is
  a full checkout written one file at a time, several times slower than
  `git worktree add` or a multi-threaded copy of the same tree.
- **Scoped lanes pay one `chmod` per tracked file.** On APFS clones that
  was a large phase of a scoped lane of a big repo; whether chmod alone is
  slower there wasn't isolated.
- **Build output dominates.** In the agent lanes of Pons itself, build
  output (`target/`) held the great majority of the blocks lanes hold
  alone; the rest of a typical lane was small.
- `lane cost` itself takes seconds on a 100k-file lane: fine on demand,
  not for polling every lane.

What this means for the plan:

- **Stop after A for now.** Lanes' source checkouts are already light where
  Pons is used today (APFS, repos far below kernel size). The money is in
  build output: stages 1, 2 and 4.
- **B (sparse lanes) waits** for a real user of a large repo (tens of
  thousands of files) on a file system without reflinks (ext4, the cloud host,
  Windows), where it would save gigabytes and seconds per lane. Its risks
  (silent partial views, unrecorded writes) aren't worth taking before
  then. The scoped-lane `chmod` cost has cheaper fixes than B (skip files
  already in the right mode, do it in parallel, or rethink read-only bits on
  very large repos) and is worth its own issue.
- **C (seed checkout) waits for stage 4.** It saves little time (part of a
  sub-second verifying snapshot) and no meaningful disk; its value is not
  inheriting the main checkout's ignored files and a place for a warm build.
  If stage 4 doesn't want a trunk build to clone from, a default that skips
  ignored files except named ones solves the inheritance problem with far
  less code.
