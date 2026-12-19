# Working on Pons

Read [docs/SPEC.md](docs/SPEC.md) first. It defines the concepts (lanes,
changes, landing, provenance), the milestones, and the decisions log. Update the
spec in the same change when you change behavior or make a design decision.

## Layout

- `crates/` holds shared libraries: `pons-core` (types, config, SQLite
  metadata), `pons-engine` (all VCS operations, built on jj-lib) and
  `pons-platform` (everything that differs between macOS, Linux and Windows:
  local transport, owner-only files, processes, shells. Use it instead of
  `std::os::unix`, `libc` or `sh`; see SPEC › Windows).
- `apps/` holds things that ship: `cli` (`pons`), `daemon` (`ponsd`),
  `desktop` (the Tauri app; its backend may only call `pons-api`), `cloud`.
- `infra/` holds infrastructure code.

Callers outside `pons-engine` must not use jj-lib directly. Go through
`PonsRepo`, so the storage underneath can be swapped later.

## Workflow

Work is tracked in GitHub Issues (https://github.com/sw-aron/Pons/issues).

- **Issues for real work.** Features, bugs and anything worth tracking or
  discussing get an issue, and the lane links to it. Small, self-explanatory
  fixes (copy, spacing, a quick UI tweak) can go straight to a lane; the
  lane's intent says why. Labels say priority
  (`P0: critical` to `P3: low`), type (`type: feature|bug|perf|ux|chore`) and
  area (`area: engine|cli-mcp|daemon|desktop|mobile|cloud|agents`); milestones
  group them. Add `status: in progress` when you start, `status: blocked` when
  stuck, `needs: owner` for anything that needs the repo owner (settings,
  accounts, signing keys, secrets).
- **One branch per issue**, named `<issue number>-<short-slug>`, e.g.
  `10-pr-mode`. Never commit to `main` directly.
- **Pull request** titled like the change, body starting with `Closes #<n>`
  for each issue it finishes.
  The PR's quick checks (under a minute) must pass. Tests are yours to run
  before you push; see Checks.
- **Squash merge** only, so `main` has one commit per issue. The squash
  message is the PR title and body; keep them clean. Head branches are
  deleted after merging.
- UI polish ideas go in as `type: ux` + `area: desktop` issues (they used to
  live in `apps/desktop/FIXES.md`).

### Sizing and parallel work

Start with the outcome and its acceptance checks. Explain the lane choice in
one sentence. Follow the [task model](docs/SPEC.md#tasks-79) and the
repository's review rules.

- **Small:** one bounded fix with a clear check. Use one lane.
- **Medium:** several coupled edits that make sense only together. Keep one
  lane and queue review after implementation. A change spanning the CLI,
  MCP and their parity test can still be medium.
- **Big:** several outcomes that can each be checked independently and
  need an integration pass. Track them under a parent issue. Give each
  child a check, owned paths, shared contracts and prerequisites. When
  the split is unclear, investigate in one lane first.

Choose concurrency from the ready work. A shared schema must settle before
its consumers can diverge. Once it does, independent clients can proceed
together. One, four or ten lanes may be appropriate. Avoid a fixed target
and respect the user's resource limits. Check scopes and overlaps before
starting workers and again before landing. Separate paths can still share
a migration sequence, generated file or test environment.

Use the parent issue branch for integration. Optional child PRs target
that branch. Keep dependent children blocked if a prerequisite fails.
Test and review the combined result against the parent's checks, then
open **one final PR to main** with the closing references for the issues
it finishes. Squash that PR as usual.

## Rules

- **Everything a user can do in Pons must also be an MCP tool** (baseline rule).
  When you add a CLI command, add its tool in `apps/cli/src/mcp.rs` and its row
  in the parity test in `apps/cli/src/main.rs` in the same change. More rules
  like this will be added over time.
- `jj-lib` is pinned to an exact version. Its API changes every release, so
  upgrade deliberately, in its own change, with the tests passing.
- Metadata migrations in `crates/pons-core/src/meta.rs` are append-only. Never
  edit a migration that has shipped.
- After any jj-lib rewrite (`rewrite_commit`, `rebase_commit`, `edit`,
  `remove_workspace`), call `rebase_descendants()` before committing the
  transaction. jj-lib panics otherwise.
- Every CLI command supports `--json`, and the JSON shape is an API that agents
  depend on, so add fields rather than renaming them.

## Checks

GitHub doesn't test pull requests (only formatting and other one-minute
checks); it runs the full suite on releases and nightly. Testing is part of
the work:

- **Agents** run, before they report, the checks for what they changed:
  `cargo fmt --all`, `cargo clippy` and `cargo test` for the crates they
  touched (`-p <crate>`), and the desktop build if they touched
  `apps/desktop`. Say in the report what you ran and what passed.
- **The orchestrator** runs the full suite locally on the integrated batch
  before it pushes the batch's PR.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The engine tests create real git repos in temp directories, so they need `git`.

## Git from agents

- Push with `git -C <absolute path> push …`, never `cd <dir> && git push …`.
  The `cd … &&` form asks for approval that nobody is there to give, and the
  thread sits stuck.
- CI, release and the self-hosted runners are described in
  [docs/areas/ci.md](docs/areas/ci.md). Read it before you change a workflow.
