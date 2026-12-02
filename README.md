# Pons

Agent-native source control. Pons gives every agent its own lane, captures
everything on disk, and records who changed what, why, and in which
conversation. Your history stays plain git, so GitHub, CI and deploys keep
working.

> Status: milestone 1 (engine and CLI). The daemon, MCP server and cloud tier
> are planned. See [docs/SPEC.md](docs/SPEC.md).

## Quick start

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"

cd ~/code/my-repo
pons init                                    # existing git repo, or a fresh dir
pons lane new auth-fix -i "Fix token refresh race" \
  --actor agent:claude@claude-opus-5-5 --thread t3://thread/abc
cd ~/.pons/lanes/<repo id>/auth-fix          # printed by the command above
# ...edit files; no `git add` or `commit` needed...
pons status
pons land                                    # rebase onto main, stamp provenance, move main
pons log
```

Every command accepts `--json` for agents. Set `PONS_ACTOR` and `PONS_THREAD`
once per agent session instead of passing flags.

## Repository layout

| Path | What |
|---|---|
| `crates/pons-core` | Domain types, repo config, SQLite metadata store |
| `crates/pons-engine` | Repos, lanes, snapshots, landing (built on jj-lib) |
| `apps/cli` | The `pons` command |
| `apps/daemon` | `ponsd`, the always-on daemon (milestone 2) |
| `apps/cloud` | Cloud tier (milestone 5) |
| `infra/terraform` | Infrastructure for the cloud tier (milestone 5) |
| `docs/` | [Spec](docs/SPEC.md) and design notes |

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
```

Tests create real git repositories in temp directories and need `git` on your
`PATH`.
