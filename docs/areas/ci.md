# CI, releases and runners

What runs where, when, and what happens when it fails. Read this before you
change anything in `.github/`. Checked end to end on 2026-12-04 (#175).

## Rules

- **No check that fails by design.** A check that can't pass yet is on demand
  only (Windows, until #150). Red must always mean something.
- **Testing is the agents' job, not GitHub's.** Agents test what they
  changed before they report; the orchestrator runs the full suite locally on
  the integrated batch before it pushes (AGENTS.md › Checks). GitHub runs the
  full suite only on releases and nightly.
- **Per-PR checks stay under a minute** and only catch obvious mistakes
  (formatting, mismatched versions, broken workflow files). No build, no
  tests. Anything slower doesn't go on PRs.
- **No duplicate runs.** Each commit is fully tested by GitHub at most once:
  in its release or in the nightly run.
- **Owner's code only on the owner's machines.** Fork PRs and anyone but
  `sw-aron` / `aronNormal` run on GitHub's hosted runners. Each self-hosted
  runner also refuses such jobs when they start (`pons-guard`).
- **Failures tell the owner.** A failed release or nightly opens (or
  comments on) a "Release failed" / "Nightly test failed" issue assigned to
  `sw-aron`.

## Workflows

| Workflow | Triggers | Jobs and machines | On failure |
| --- | --- | --- | --- |
| `ci.yml` | PRs to `main` | `quick checks` (ubuntu, under a minute): versions match, actionlint, `cargo fmt --check`. | The PR shows red. `quick checks` is the required check ("up to date" is off). |
| `test.yml` | Called by release and nightly; on demand | `pick macOS runner`, then `check (ubuntu-latest)` on GitHub and `check (macos-latest)` on the picked Mac: fmt, clippy, tests. | Reported by its caller. |
| `release.yml` | `v*` tag push; on demand (untick **publish** for a build-only test run) | `prepare` (ubuntu): versions, signing setup, draft release, pick Mac. In parallel: `test` (test.yml) and `macos` (picked Mac: universal build, signs, uploads app + `latest.json` to the draft). `publish` (ubuntu) waits for both, publishes, checks `latest.json`. | Nothing ships; `tell-owner` opens an issue. Re-run the failed run: it reuses the draft. |
| `nightly.yml` | 10:00 UTC (midnight Hawaii); on demand | `changed` skips the night if main is the last release tag or the commit the previous nightly saw; else `test` (test.yml). | `tell-owner` opens a "Nightly test failed" issue. |
| `windows.yml` | On demand only | `check (windows)` on the laptop (`pons-windows`). | Expected to fail until #150 makes ponsd build on Windows. Then it joins `test.yml` (releases and nightly), not PRs. |
| `bench.yml` | On demand only | `pick macOS runner`, then bench on the picked Mac and on hosted Linux. | Nothing automatic; it's run by hand. |

A tag push and a manual run of `release.yml` from `main` both publish to the
tag `v<version from tauri.conf.json>`. A manual run creates the tag if it
doesn't exist yet. A version that is already published is refused: bump it.

## Which Mac runs a macOS job

`.github/actions/pick-mac-runner` decides on a tiny ubuntu job (a few
seconds), in this order:

1. **Mac Studio**, label `pons-mac` (two runners), if one is idle.
2. **Mac mini**, label `pons-mac-mini`, if it is idle.
3. If every self-hosted Mac is busy, queue for the Studio (or the mini, if
   the Studio is offline).
4. **GitHub-hosted `macos-latest`** only when no self-hosted Mac is online,
   for fork PRs, and for anyone but the owner.

It reads runner status with the `PONS_RUNNERS_TOKEN` secret (fine-grained
token, repo `sw-aron/Pons`, **Administration: read-only**; `GITHUB_TOKEN`
can't list runners; set up 2026-12-04). Without it, every macOS job goes to
the Studio label.

## Machines

| Machine | Runners | Label | Runs as | Service |
| --- | --- | --- | --- | --- |
| Mac Studio (`ssh flowform-lab-server-agent`) | `studio-1`, `studio-2` in `~/actions-runner-1`, `-2` | `pons-mac` | user `claude` | LaunchDaemons `com.pons.runner.studio-N` (always on) |
| Mac mini (the owner's desk machine) | `mac-mini` in `~/actions-runner` | `pons-mac-mini` | user `aron` | `./svc.sh` LaunchAgent (runs while aron is logged in) |
| Windows laptop (`aronmiguel@laptop-nlfs6uil`) | `C:\actions-runner` | `pons-windows` | | service, never sleeps on AC |

Each runner has its own `_tools` (`CARGO_HOME`, `RUSTUP_HOME` set in the
runner's `.env`) and a job-start hook (`ACTIONS_RUNNER_HOOK_JOB_STARTED`)
pointing at `pons-guard.sh` / `pons-guard.ps1`. The guard allows only pushes,
PRs, manual runs and scheduled runs on `sw-aron/Pons` by `sw-aron`
(155916248) or `aronNormal` (158400812), and PRs only from branches of the
repo itself. Scheduled runs (the nightly) have no sender to check; they only
run code already on `main`. (The Windows guard doesn't allow scheduled runs;
nothing scheduled runs there.)

The `.dmg` built on a self-hosted Mac has no Finder window styling: that
step is an AppleScript that needs a desktop session, and the runners are
background services (`TAURI_BUNDLER_DMG_IGNORE_CI=false` there).

Self-hosted runners keep `target/` between runs, so they skip
`Swatinem/rust-cache` (its cleanup deleted rustup there, #148) and bootstrap
rustup if it's missing.

**Jobs must not touch the runner user's own settings.** The mini's runner is
the owner's own account. Workflows set `GIT_CONFIG_GLOBAL` to a file in
`$RUNNER_TEMP` before any `git config --global`. Before #175, CI overwrote
the owner's `~/.gitconfig` identity with `pons-ci`.

## When a release fails

1. The "Release failed" issue links the run. Open the failing step's log.
2. **`Create the draft release` fails with "Resource not accessible by
   integration"** (the 0.2.5 failure, which then happened only after the
   build): the workflow token can't write releases. The owner checks
   Settings › Actions › General › Workflow permissions ("Read and write"),
   and that no ruleset or tag protection covers `v*` tags. Then re-run.
3. Build failure on a self-hosted Mac: re-run. If the same Mac keeps failing,
   take it offline (stop its service) and the picker moves on to the next.
4. `publish` fails at `latest.json`: the release is published, but the
   updater file is missing or stale. Check the release's assets.

## Known flaky

- `continue_on_failure_and_unqueue` (`apps/cli/tests/agent_queue.rs`).
