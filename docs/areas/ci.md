# CI, releases and runners

What runs where, when, and what happens when it fails. Read this before you
change anything in `.github/`. Checked end to end on 2026-12-04 (#175).

## Rules

- **No check that fails by design.** A check that can't pass yet is on demand
  only (Windows, until it has passed there once, #150). Red must always mean something.
- **Testing is the agents' job, not GitHub's.** Agents test what they
  changed before they report; the orchestrator runs the full suite locally on
  the integrated batch before it pushes (AGENTS.md › Checks). GitHub runs the
  full suite only on releases and nightly.
- **Per-PR checks stay under a minute** and only catch obvious mistakes
  (formatting, mismatched versions, broken workflow files). No build, no
  tests. Anything slower doesn't go on PRs.
- **No duplicate runs.** Each commit is fully tested by GitHub at most once:
  in its release or in the nightly run.
- **The sandbox is always tested** (SPEC › Agents run in a sandbox). On a Mac
  where no sandbox starts, its tests fail on GitHub instead of being skipped.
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
| `release.yml` | `v*` tag push; on demand (untick **publish** for a build-only test run; tick **skip_tests** to leave `test` out) | `prepare` (ubuntu): versions, updater key, code-signing certificate, draft release, pick Mac. In parallel: `test` (test.yml) and `macos` (picked Mac, one at a time: temporary keychain, universal build, code-signs, uploads app + `latest.json` to the draft, checks the signatures, removes the keychain). `publish` (ubuntu) waits for both, publishes, checks `latest.json`. With **skip_tests**, `test` doesn't run and `publish` needs only `prepare` and `macos`. | Nothing ships; `tell-owner` opens an issue. Re-run the failed run: it reuses the draft. |
| `nightly.yml` | 10:00 UTC (midnight Hawaii); on demand | `changed` skips the night if main is the last release tag or the commit the previous nightly saw; else `test` (test.yml). | `tell-owner` opens a "Nightly test failed" issue. |
| `windows.yml` | On demand only | `check (windows)` on the laptop (`pons-windows`). | Nothing automatic. Everything, the desktop app included, builds and passes its tests there when run by hand (#150), but this workflow hasn't run since: it needs Rust 1.97.1 or newer, and the laptop's `stable` is 1.95 (`rustup update stable`). The app isn't packaged. Once it passes it joins `test.yml` (releases and nightly), not PRs. |
| `bench.yml` | On demand only | `pick macOS runner`, then bench on the picked Mac and on hosted Linux. | Nothing automatic; it's run by hand. |

A tag push and a manual run of `release.yml` from `main` both publish to the
tag `v<version from tauri.conf.json>`. A manual run creates the tag if it
doesn't exist yet. A version that is already published is refused: bump it.

**skip_tests** (manual runs only, off by default) is for re-publishing code
whose tests already passed, saving the test run. Tag pushes always test, and
without it `publish` needs `test` to succeed. The run summary says tests were
skipped and links a run (release, nightly or Test) in which both checks passed
for the same commit, or says none was found. It doesn't refuse to publish
then: whoever ticks the box decides. A new commit, even a workflow-only fix,
has no tests of its own.

Publishing always requires `prepare` and `macos` to succeed and the workflow
not to be cancelled. With those conditions met:

| Trigger | `skip_tests` | `publish` | Test result required to publish |
| --- | --- | --- | --- |
| Tag push | Not available | Always on | `success` |
| Manual | Off (default) | On | `success` |
| Manual | On | On | `skipped` (or `success`) |
| Manual | Either | Off | Never publishes; no draft is created. |

Failed or cancelled tests always block publishing, even with `skip_tests`
on. Skipped tests block it unless a manual run requested the skip. The
`publish` job may still run with **publish** off, but its publishing step is
skipped. `tell-owner` still runs if any of `prepare`, `test`, `macos` or
`publish` fails, including when another dependency was skipped. Cancellation
or skipping alone doesn't send a failure notification.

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

**Signed builds skip the Studio** (`signing: "true"`, used by the release's
`macos` job). The Studio's runners are LaunchDaemons with no login session,
and there macOS treats no code-signing identity as valid ("1 found, 0 valid",
then `codesign`: "no identity found"), even with the full chain installed.
Signed builds go to the **Mac mini** (its runner runs in the owner's login
session) if it's online, idle or busy, else to **GitHub-hosted**
`macos-latest`. Tests still prefer the Studio.

## Machines

| Machine | Runners | Label | Runs as | Service |
| --- | --- | --- | --- | --- |
| Mac Studio (`ssh flowform-lab-server-agent`) | `studio-1`, `studio-2` in `~/actions-runner-1`, `-2` | `pons-mac` | user `claude` | LaunchDaemons `com.pons.runner.studio-N` (always on) |
| Mac mini (the owner's desk machine) | `mac-mini` in `~/actions-runner` | `pons-mac-mini` | user `aron` | `./svc.sh` LaunchAgent (runs while aron is logged in) |
| Windows laptop (`owner@laptop-abcd1234`) | `C:\actions-runner` | `pons-windows` | | service, never sleeps on AC |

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

## Code signing

Releases sign Pons.app (`dev.pons.app`), `pons` (`dev.pons.cli`) and
`ponsd` (`dev.pons.ponsd`) with one certificate and the hardened runtime, so
macOS remembers ponsd's privacy grants (Documents, ...) across launches and
updates (L111; details in docs/SPEC.md › Code signing).

**Secrets** (the same three whichever certificate):

| Secret | What |
| --- | --- |
| `APPLE_CERTIFICATE` | The certificate and its private key as a .p12, base64 (`base64 -i cert.p12 \| pbcopy`). |
| `APPLE_CERTIFICATE_PASSWORD` | The .p12's export password. |
| `APPLE_SIGNING_IDENTITY` | The certificate's name, e.g. `Developer ID Application: <Company> (<TEAMID>)`, or its SHA-1. |

`prepare` checks all three in seconds (set, password opens the .p12, not
expired, the name or SHA-1 matches the certificate).

**Main path: a Developer ID Application certificate.** For now the
company's Apple Developer account's; the owner's own will replace it later.
On a Mac signed in to that account: Xcode › Settings › Accounts › Manage
Certificates › + › Developer ID Application (or developer.apple.com ›
Certificates, from a CSR), then Keychain Access › My Certificates › the
"Developer ID Application: ..." entry (with its private key) › Export as
.p12 with a password. Add the three secrets above. The workflow imports
Apple's Developer ID intermediates itself, so the runners need nothing
installed. A Developer ID signature also lets notarization be added (below).

**Free fallback: self-signed.** `scripts/make-signing-cert.sh` on a Mac makes
a 10-year self-signed certificate outside the repo and prints the `gh secret
set` lines (`APPLE_SIGNING_IDENTITY` is then its SHA-1). Grants stick just
as well; Gatekeeper treats the download like an unsigned one ("Open
anyway"), and it can't be notarized.

**Changing the certificate makes macOS ask once more.** A grant is stored
against the signature's designated requirement (Developer ID: `anchor apple
generic` plus the Team ID; self-signed: the certificate's hash). After the
first release with a different team or certificate (company Developer ID to
the owner's own, self-signed to Developer ID, a new self-signed one), every
Mac asks for ponsd's Documents access once more, then never again. Renewing
a Developer ID certificate of the **same** team keeps the grants. So switch
rarely, and say so in that release's notes. Back the .p12 and its password
up.

**Keychain.** `apps/desktop/scripts/signing-keychain.sh import` creates
`$RUNNER_TEMP/pons-signing.keychain-db` (plus Apple's intermediates) and
puts it first in the runner user's keychain search list after saving the
original list and default keychain. Failed imports roll back immediately;
the `always()` cleanup step deletes it and restores both saved settings. It
never imports into or unlocks the login keychain (the mini's runner is the
owner's own account). Logs omit the certificate name and hash (the derived
hash is also masked for Tauri's logs). A keychain left by a killed run is
removed by the next import, or by hand: `security delete-keychain <path>`.
The `macos` job runs one at a
time (concurrency group `release-signing`).

**Check.** `apps/desktop/scripts/check-signature.sh <Pons.app> [SHA-1]`
(also handy on an installed app) fails the job when anything is unsigned,
ad-hoc, has another identifier or certificate, or lacks the hardened
runtime; for Developer ID also a missing or mismatched Team ID. It inspects
every architecture and any additional Mach-O files, since deep verification
alone accepts ad-hoc signatures. The workflow also requires the updater
`.app.tar.gz` and `.sig` and compares the archived app with the verified
bundle. These checks run with **publish** unticked too.

**Notarization (not set up yet).** Ready in `release.yml` as the step
"Notarization credentials (optional)", which does nothing until three more
secrets exist: `APPLE_API_ISSUER`, `APPLE_API_KEY_ID` and `APPLE_API_KEY_P8`
(an App Store Connect API key of the same team as the Developer ID:
App Store Connect › Users and Access › Integrations › Keys; the .p8 file's
contents). With them, Tauri notarizes and staples the app after signing it,
and the check also runs `spctl --assess` and `xcrun stapler validate`.
Expect a few extra minutes per release, and test it first with a
build-only run (untick **publish**).

## When a release fails

1. The "Release failed" issue links the run. Open the failing step's log.
2. **`Create the draft release` fails with "Resource not accessible by
   integration"** (the 0.2.5 failure, which then happened only after the
   build): the workflow token can't write releases. The owner checks
   Settings › Actions › General › Workflow permissions ("Read and write"),
   and that no ruleset or tag protection covers `v*` tags. Then re-run.
3. Build failure on a self-hosted Mac: re-run. If the same Mac keeps failing,
   take it offline (stop its service) and the picker moves on to the next.
4. **`Check the code-signing certificate` fails in `prepare`**: a secret is
   missing, the password doesn't open the .p12, it expired, or
   `APPLE_SIGNING_IDENTITY` isn't the certificate's name or SHA-1. See Code
   signing. **`Check the app, pons and ponsd are signed` fails**: the log
   says which file and what's wrong; the draft has the bad build but is never
   published, and a re-run replaces it.
5. `publish` fails at `latest.json`: the release is published, but the
   updater file is missing or stale. Check the release's assets.

## Known flaky

- `continue_on_failure_and_unqueue` (`apps/cli/tests/agent_queue.rs`).
