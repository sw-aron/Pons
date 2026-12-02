# Working on Pons

Read [docs/SPEC.md](docs/SPEC.md) first. It defines the concepts (lanes,
changes, landing, provenance), the milestones, and the decisions log. Update the
spec in the same change when you change behavior or make a design decision.

## Layout

- `crates/` holds shared libraries: `pons-core` (types, config, SQLite
  metadata) and `pons-engine` (all VCS operations, built on jj-lib).
- `apps/` holds things that ship: `cli` (`pons`), `daemon` (`ponsd`),
  `desktop` (the Tauri app; its backend may only call `pons-api`), `cloud`.
- `infra/` holds infrastructure code.

Callers outside `pons-engine` must not use jj-lib directly. Go through
`PonsRepo`, so the storage underneath can be swapped later.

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

```sh
cargo fmt --all
cargo clippy --workspace --all-targets
cargo test --workspace
```

The engine tests create real git repos in temp directories, so they need `git`.
