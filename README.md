# Pons

Agent-native source control. Pons gives every agent its own lane, captures
everything on disk, and records who changed what, why, and in which
conversation. Your history stays plain git, so GitHub, CI and deploys keep
working.

> Status: milestone 2 (daemon and MCP) is done. See [docs/SPEC.md](docs/SPEC.md)
> for the plan, including testing agents (M3) and remote access (M5).

## Install

Download `Pons.app` from the [latest release](https://github.com/sw-aron/Pons/releases/latest),
move it to Applications and open it. Click **Install command line tools**
(after the tour, or any time in Settings): it links `pons` into your PATH
(`/usr/local/bin`, or `~/.local/bin` when that isn't writable, no password)
and runs `ponsd` in the background. Both live inside the app, so they update
when the app updates itself.

## Quick start

From source instead of the app:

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
pons log                     # who landed what, and why (and what agents cost)
pons checkpoints             # earlier states of this lane; `pons undo` goes back one
pons note auth-fix "Done: X. Next: Y."   # handoff note for whoever picks the lane up
pons queue add a b && pons queue run     # land lanes one at a time (sync, test, land)
```

Agents Pons starts, and what they cost:

```sh
pons agent start parser -t "Handle empty input in the parser"   # its own lane, in the background
pons land parser --test --fix   # failing checks start a fixer agent in the lane
pons cost --since 7             # tokens, USD and time per lane and per model
pons ask "why does the token refresh retry three times?"
```

Try a lane's change in the browser before landing it:

```sh
pons preview start parser       # its dev server on its own port; prints the URL
pons preview logs parser        # output so far; `pons preview stop parser` ends it
```

The command is `[preview] run` in `pons.toml` (the port is in `$PORT`), else
the `dev` script in `package.json`, or `--cmd`.

Landing scans the lines a change adds for likely secrets (`pons scan` runs it
on demand) and refuses until they're removed or waived with
`--allow-secret <file:line>`.

Every command accepts `--json`. Set `PONS_ACTOR` and `PONS_THREAD` once per
agent session instead of passing flags.

Limit what a lane may change, and keep sensitive paths behind a human:

```sh
pons lane new auth-fix -i "..." --scope 'src/auth/**' --exclusive   # a lock on src/auth
pons lane scope auth-fix --set 'src/auth/**' 'docs/*.md'            # change it later
pons approve auth-fix        # a person signs off on changes to [protect] paths in pons.toml
```

Protected `main` on GitHub (pull requests and CI required)? Land locally as
usual and publish through squash-merged pull requests:

```sh
pons authority --land-via pr  # landing stays local and instant
pons land                     # on local trunk; lanes can sync onto it
pons publish --wait           # one PR per landing, squash-merged when CI passes (needs `gh`)
pons publish --status         # what's waiting: no PR yet, waiting on CI, failed
```

One change across several repos (an API and its client)? Make it a change
set: a lane in each repo, one review, and one landing that lands every repo
or none:

```sh
pons set new rotate -i "Rotate tokens" --repo api --repo web   # a lane named rotate in each
pons set status rotate       # changes, checks, approvals, secrets, conflicts per repo
pons set land rotate         # check all, land all; roll back the rest if one fails
```

Issues live in the repo, work offline, and sync both ways with GitHub Issues:

```sh
pons issue sync                          # pull GitHub's issues, push local ones (needs `gh`)
pons issue new -t "Retry token refresh" -l "P1: high"   # L4 until synced, then #43
pons issue list --label "area: engine"
pons lane new retry --issue 43           # the issue's title is the intent
pons agent start parser --issue 42       # the agent gets the issue's body as its task
pons land retry                          # comments "Landed in <commit>" and closes #43
```

API keys stay in the OS keychain. Agents get the names, and Pons injects
the values only into the processes it starts:

```sh
pons secret set STRIPE_KEY < key.txt               # value on stdin (or --from-env VAR), never argv
pons secret import-env .env --replace              # move a .env into the keychain, leave references
pons secret grant STRIPE_KEY --to agent:claude     # or agent:codex, lane:<name>, all-agents
pons secret run -- npm run deploy                  # the only way to use a value; nothing prints one
pons secret revoke STRIPE_KEY --from agent:claude  # new runs stop getting it at once
```

Agent logs and stored check output show `[secret:STRIPE_KEY]` instead of the
value, and landing refuses a change that contains one.

Keep MCP servers, skills, agents and rules in one library and set up a new
repo for Claude Code and Codex in one command:

```sh
pons library add mcp github --from ~/code/api       # from its .mcp.json; tokens become pons-secret:NAME
pons library add skill deploy --from ~/code/api     # .claude/skills/deploy
pons library add rule style --from ~/code/api --entry "Style"   # one AGENTS.md section
pons library profile new rust -i mcp:github -i skill:deploy -i rule:style
pons assets apply --inherit profile:rust            # .mcp.json, .codex/config.toml, skills, AGENTS.md
pons assets drift                                   # repos whose files no longer match
```

## Agents (MCP)

```sh
claude mcp add pons -- pons mcp
codex mcp add pons -- pons mcp
```

Agents get tools to create lanes, check status, sync and land, and read the
log. They use `ponsd` when it's running, so many agents can work on one repo
safely.

## Remote access

`ponsd` can serve the same API over authenticated HTTP for the phone app and
other machines. It's off by default and meant to sit on localhost behind
Cloudflare Tunnel (`infra/cloudflare`).

```sh
pons daemon serve-remote --listen 127.0.0.1:7878   # saved in ~/.pons/remote.toml
pons remote token create --name phone --scope write # shown once; only a hash is stored
pons remote status
curl -H "Authorization: Bearer pons_..." -d '{"id":1,"repo":"/path/to/repo","method":"lanes"}' \
  http://127.0.0.1:7878/v1/rpc

# Per-user permissions (~/.pons/permissions.toml); the token scope still caps them.
pons remote user set phone --role contributor
pons remote user set email:alice@example.com --role maintainer   # a Cloudflare Access identity
pons remote user set '*' --role viewer --repo ~/src/app          # everyone else, in one repo
pons remote can phone land --repo ~/src/app                      # no: land needs maintainer
```

Scopes are `read`, `write` and `admin`; roles are `viewer`, `contributor`,
`maintainer` (land, checks, push/publish) and `owner` (approvals, settings,
secrets). With Cloudflare Access on, ponsd verifies the Access JWT's signature
against the team's keys. See "Remote access" in [docs/SPEC.md](docs/SPEC.md).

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
| `infra/cloudflare` | Cloudflare Tunnel + Access in front of `ponsd` (remote access) |
| `docs/` | [Spec](docs/SPEC.md) and design notes |

## Phone app

`apps/mobile` is a draft Expo (React Native) remote control for Pons: projects,
lanes, lane review (checks, diff, land, sync), running agents with live output,
and starting an agent from a task. It uses `packages/pons-client`: a mock
backend by default, or `remoteClient(url, token)` against `ponsd`'s HTTP
transport. Try it with
`cd apps/mobile && npm install && npx expo start`. See the "Phone app" section of
[docs/SPEC.md](docs/SPEC.md).

## Benchmarks

`scripts/bench.sh` times Pons on a big repo (the Linux kernel by default) and
compares the numbers to the scale targets in [docs/SPEC.md](docs/SPEC.md):
`init`, creating a lane (with copy-on-write clones and with `PONS_COW=off`),
a no-op snapshot, a one-file snapshot, landing a one-file change, and the real
disk used per lane. It prints a Markdown table and writes `bench.json` into the
work directory.

```sh
PONS=build scripts/bench.sh                  # builds a release pons, shallow-clones the kernel
REPO_URL=https://github.com/you/small.git DEPTH=0 scripts/bench.sh   # any repo, full history
```

Set `REPO_URL`, `DEPTH` (`0` is a full clone; default `1`), `WORK` (scratch dir;
default a new temp dir) and `PONS` (binary path; default `pons` on `PATH`).
The script uses a private `PONS_HOME`, runs without the daemon, and needs
`git`, `python3` and a filesystem with clone support to show the best numbers
(APFS, or a reflink-capable Linux filesystem such as btrfs or XFS). The
`bench` workflow runs it weekly on macOS and Linux.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
```

The app (`apps/desktop`): `npm ci`, then `npm run app:dev` or `npm run
app:build` to include the bundled `pons` and `ponsd` (built for your machine
by `scripts/build-sidecars.sh`); plain `npx tauri dev` works too and uses the
`pons` on your PATH.

Tests create real git repositories in temp directories and run the real
`pons` and `ponsd` binaries on private sockets. They need `git` on your `PATH`.
