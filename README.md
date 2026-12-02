# Pons

Agent-native source control. Pons gives every agent its own lane, captures
everything on disk, and records who changed what, why, and in which
conversation. Your history stays plain git, so GitHub, CI and deploys keep
working.

> Status: milestone 2 (daemon and MCP) is done. See [docs/SPEC.md](docs/SPEC.md)
> for the plan, including testing agents (M3) and remote access (M5).

## Quick start

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"
pons daemon install          # optional: run ponsd in the background (launchd / systemd)

cd ~/code/my-repo
pons init                    # existing git repo, or a fresh directory
pons lane new auth-fix -i "Fix token refresh race" --actor agent:claude@claude-opus-5-5
cd ~/.pons/lanes/<repo id>/auth-fix
```

Edit files in the lane. With `ponsd` running, edits are recorded automatically,
and there's no `git add` or commit either way. The lane is also a git worktree,
so `git status` and `git diff` work there.

```sh
pons status                  # what's changed in this lane
pons land                    # rebase onto main, stamp provenance, move main
pons sync --main             # bring the main checkout up to date
pons log                     # who landed what, and why
```

Every command accepts `--json`. Set `PONS_ACTOR` and `PONS_THREAD` once per
agent session instead of passing flags.

## Agents (MCP)

```sh
claude mcp add pons -- pons mcp
codex mcp add pons -- pons mcp
```

Agents get tools to create lanes, check status, sync and land, and read the
log. They use `ponsd` when it's running, so many agents can work on one repo
safely.

## Repository layout

| Path | What |
|---|---|
| `crates/pons-core` | Domain types, repo config, SQLite metadata store |
| `crates/pons-engine` | Repos, lanes, snapshots, landing (built on jj-lib) |
| `crates/pons-api` | Request type shared by the CLI, daemon and MCP; the client |
| `apps/cli` | The `pons` command and `pons mcp` |
| `apps/daemon` | `ponsd`, the background daemon |
| `apps/cloud` | Cloud tier (milestone 5) |
| `infra/terraform` | Infrastructure for the cloud tier (milestone 5) |
| `docs/` | [Spec](docs/SPEC.md) and design notes |

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
```

Tests create real git repositories in temp directories and run the real
`pons` and `ponsd` binaries on private sockets. They need `git` on your `PATH`.
