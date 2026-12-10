//! Red trunk after a merge (#166): watch CI on trunk after `pons publish`
//! merges, tell every connected device when it goes red, and offer the
//! owner a revert (the model and state machine are `pons_core::trunk`).
//!
//! - **Watching.** `publish` calls [`watch_after_merge`] when it merges a
//!   pull request; ponsd then calls [`trunk_check`] for watched repos every
//!   minute until trunk is green again or the watch runs out
//!   (`pons_core::trunk::WATCH_SECS`). `pons trunk status --check` does one
//!   check by hand. Checks are GitHub's check runs and commit statuses on
//!   the remote trunk's tip, read with `gh api` as the repo's credentials.
//! - **Suspects.** When trunk goes red, the commits since the last green
//!   one (walking back from the tip, looking at up to [`MAX_PROBES`] older
//!   commits' checks) are the suspects; the oldest red one is the likely
//!   culprit.
//! - **Telling devices.** The alert goes into this machine's alert inbox
//!   (the app's and ponsd's notification watchers turn it into a
//!   `trunk_red` notification: OS notification, `/v1/events`, phone pushes,
//!   the main chat) and to every paired ponsd device over the tailnet
//!   (`POST /v1/device/alert`, see [`receive_alert`]), whose own watchers
//!   do the same for their app and phones.
//! - **Reverting.** Agents can only propose ([`propose_revert`]); a person
//!   reverts ([`revert`]): a new lane with the culprit's changes undone,
//!   tested and landed like any other, then published.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pons_core::trunk::{self, Health, Observed, RepoTrunk, RevertProposal, Suspect, TrunkAlert};
use pons_core::{Actor, ActorKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Request, dispatch};

/// How many commits older than the tip may have their checks looked up to
/// find the last green one.
pub const MAX_PROBES: usize = 8;
/// How long telling one device may take.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const PURPOSE: &str = "watching CI on trunk";

/// Where a repo's trunk lives on GitHub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrunkRemote {
    pub root: PathBuf,
    pub host: String,
    /// `owner/name`.
    pub full_name: String,
    pub trunk: String,
}

/// What `pons trunk status` shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrunkStatus {
    pub repo: String,
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub trunk: Option<String>,
    /// ponsd is checking it (after a merge).
    pub watching: bool,
    #[serde(flatten)]
    pub state: RepoTrunk,
    /// With `check`: whether this check raised a new alert.
    #[serde(default)]
    pub new_alert: bool,
    /// Who a new alert was sent to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent: Vec<DeviceSend>,
}

/// Telling one paired device about an alert.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSend {
    pub device: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn root_of(repo: &Path) -> PathBuf {
    pons_engine::find_root(repo).unwrap_or_else(|_| repo.to_owned())
}

/// The repo's GitHub remote and trunk branch.
pub async fn remote_of(repo: &Path) -> Result<TrunkRemote, String> {
    let status = crate::publish_status(repo).await?;
    let (_, url) = pons_engine::git_remote(&status.root)
        .ok_or("this repo has no git remote, so there's no CI on trunk to watch")?;
    let (host, owner, name) = pons_core::accounts::remote_repo(&url)
        .ok_or_else(|| format!("{url} isn't a GitHub repo, so Pons can't read its CI"))?;
    Ok(TrunkRemote {
        root: status.root,
        host,
        full_name: format!("{owner}/{name}"),
        trunk: status.trunk,
    })
}

/// `publish`'s hook: it merged a pull request, so watch trunk's CI. Best
/// effort; a failure here never fails publishing.
pub fn watch_after_merge(repo: &Path) {
    let _ = trunk::watch(&root_of(repo), trunk::watch_secs());
}

fn status_of(root: &Path, remote: Option<&TrunkRemote>, state: RepoTrunk) -> TrunkStatus {
    TrunkStatus {
        repo: root.display().to_string(),
        remote: remote.map(|r| r.full_name.clone()),
        trunk: remote.map(|r| r.trunk.clone()),
        watching: state.watching(trunk::now()),
        state,
        new_alert: false,
        sent: Vec::new(),
    }
}

/// `pons trunk status`: the recorded state, and with `check`, a fresh look
/// at GitHub first (see [`trunk_check`]).
pub async fn trunk_status(repo: &Path, check: bool) -> Result<TrunkStatus, String> {
    if check {
        return trunk_check(repo).await;
    }
    let root = root_of(repo);
    let remote = remote_of(repo).await.ok();
    Ok(status_of(&root, remote.as_ref(), trunk::read_state(&root)))
}

async fn gh_api(remote: &TrunkRemote, path: &str) -> Result<Value, String> {
    let mut args = vec!["api".to_owned()];
    if remote.host != "github.com" {
        args.extend(["--hostname".to_owned(), remote.host.clone()]);
    }
    args.push(path.to_owned());
    let out = crate::publish::gh_for(&remote.root, args, PURPOSE).await?;
    serde_json::from_str(&out).map_err(|e| format!("reading `gh api {path}`: {e}"))
}

async fn checks_on(remote: &TrunkRemote, sha: &str) -> Result<Vec<trunk::TrunkCheck>, String> {
    let base = format!("repos/{}/commits/{sha}", remote.full_name);
    let runs = gh_api(remote, &format!("{base}/check-runs?per_page=100")).await?;
    // Commit statuses are the older API; a repo may use either.
    let status = gh_api(remote, &format!("{base}/status"))
        .await
        .unwrap_or(Value::Null);
    Ok(trunk::parse_checks(&runs, &status))
}

/// The commits since the last green one, newest first, and whether a green
/// one was found.
async fn suspects(
    remote: &TrunkRemote,
    head: &str,
    head_health: Health,
    last_green: Option<&str>,
) -> Result<(Vec<Suspect>, bool), String> {
    let list = gh_api(
        remote,
        &format!(
            "repos/{}/commits?sha={head}&per_page={}",
            remote.full_name,
            MAX_PROBES + 2
        ),
    )
    .await?;
    let mut out = Vec::new();
    for (i, commit) in list.as_array().into_iter().flatten().enumerate() {
        let sha = commit["sha"].as_str().unwrap_or_default();
        if sha.is_empty() || Some(sha) == last_green {
            return Ok((out, !sha.is_empty()));
        }
        let health = if i == 0 {
            head_health
        } else if i <= MAX_PROBES {
            trunk::health(&checks_on(remote, sha).await?)
        } else {
            break;
        };
        if health == Health::Green {
            return Ok((out, true));
        }
        let message = commit["commit"]["message"].as_str().unwrap_or_default();
        out.push(Suspect::from_commit(sha, message, health));
    }
    Ok((out, false))
}

/// Look at trunk's CI on GitHub now and record it. When trunk just went
/// red, raise the alert: into this machine's inbox and to every paired
/// device ([`fan_out`]).
pub async fn trunk_check(repo: &Path) -> Result<TrunkStatus, String> {
    let root = root_of(repo);
    let remote = remote_of(repo).await?;
    let result = check_remote(&root, &remote).await;
    if let Err(e) = &result {
        let e = e.clone();
        let _ = trunk::update_state(&root, |s| {
            s.checked_at = Some(trunk::now());
            s.error = Some(e);
        });
    }
    let (state, alert) = result?;
    let mut status = status_of(&root, Some(&remote), state);
    if let Some(alert) = alert {
        status.new_alert = true;
        trunk::add_alert(alert.clone())?;
        status.sent = tokio::task::spawn_blocking(move || fan_out(&alert))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(status)
}

async fn check_remote(
    root: &Path,
    remote: &TrunkRemote,
) -> Result<(RepoTrunk, Option<TrunkAlert>), String> {
    let tip = gh_api(
        remote,
        &format!("repos/{}/commits/{}", remote.full_name, remote.trunk),
    )
    .await?;
    let head = tip["sha"]
        .as_str()
        .ok_or("GitHub didn't say which commit trunk is on")?
        .to_owned();
    let checks = checks_on(remote, &head).await?;
    let before = trunk::read_state(root);
    let health = trunk::health(&checks);
    let found = if before.needs_suspects(health) {
        Some(suspects(remote, &head, health, before.last_green.as_deref()).await?)
    } else {
        None
    };
    let repo_name = crate::notify::repo_display_name(root);
    let host = crate::devices::host_name();
    let root_s = root.display().to_string();
    trunk::update_state(root, |s| {
        let alert = trunk::record(
            s,
            Observed {
                head: &head,
                checks: &checks,
                suspects: found,
                repo: &root_s,
                repo_name: &repo_name,
                remote: &remote.full_name,
                trunk: &remote.trunk,
                host: &host,
            },
            trunk::now(),
        );
        (s.clone(), alert)
    })
}

/// Tell every paired ponsd device about `alert` (`POST /v1/device/alert`
/// over the tailnet, with the host's device token). SSH machines have no
/// ponsd to tell. Devices that don't answer are reported, not retried.
pub fn fan_out(alert: &TrunkAlert) -> Vec<DeviceSend> {
    let devices = pons_core::devices::devices().unwrap_or_default();
    devices
        .into_iter()
        .filter(|d| d.connection == pons_core::devices::Connection::Ponsd && !d.url.is_empty())
        .map(|d| {
            let result = send_alert(&d, alert);
            DeviceSend {
                device: d.name,
                ok: result.is_ok(),
                error: result.err(),
            }
        })
        .collect()
}

fn send_alert(device: &pons_core::devices::Device, alert: &TrunkAlert) -> Result<(), String> {
    let token = pons_core::devices::device_token(device).map_err(|e| e.to_string())?;
    send_alert_to(&device.url, &token.0, alert)
}

fn send_alert_to(url: &str, token: &str, alert: &TrunkAlert) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(SEND_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let body = serde_json::to_string(alert).map_err(|e| e.to_string())?;
    let mut response = agent
        .post(&format!("{url}/v1/device/alert"))
        .header("Content-Type", "application/json")
        .header("Authorization", &format!("Bearer {token}"))
        .send(body)
        .map_err(|e| format!("{url}: {e}").replace(token, "[redacted]"))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(());
    }
    let detail = response
        .body_mut()
        .read_to_string()
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_default();
    Err(format!("{url} answered {status} {detail}")
        .trim()
        // A device or proxy can echo the Authorization header in its error;
        // this message reaches both the CLI and ponsd's log.
        .replace(token, "[redacted]"))
}

/// A paired host told this device about a red trunk (`POST
/// /v1/device/alert`; `from` is the host's token name). `false` when it
/// was already in the inbox.
pub fn receive_alert(mut alert: TrunkAlert, from: &str) -> Result<bool, String> {
    if alert.id.trim().is_empty() || alert.head.trim().is_empty() {
        return Err("an alert needs an id and a trunk commit".into());
    }
    alert.from = Some(from.to_owned());
    trunk::add_alert(alert)
}

/// `pons trunk alerts`: the newest `limit` alerts raised here or received
/// from paired devices, newest first.
pub fn trunk_alerts(limit: usize) -> Vec<TrunkAlert> {
    let mut all = trunk::alerts();
    all.reverse();
    all.truncate(limit);
    all
}

/// The suspect `target` names among the open alert's suspects (default:
/// the culprit), or any commit on trunk by sha.
fn pick_target(root: &Path, state: &RepoTrunk, target: Option<&str>) -> Result<Suspect, String> {
    let alert = state.alert.as_ref();
    let target = target.map(str::trim).filter(|t| !t.is_empty());
    let Some(target) = target else {
        return alert
            .and_then(TrunkAlert::culprit_suspect)
            .cloned()
            .ok_or_else(|| {
                "trunk isn't red (no open alert); name the commit to revert (sha, change id, lane or #PR)"
                    .to_owned()
            });
    };
    if let Some(s) = alert.and_then(|a| a.suspects.iter().find(|s| s.matches(target))) {
        return Ok(s.clone());
    }
    let is_sha = target.len() >= 7 && target.chars().all(|c| c.is_ascii_hexdigit());
    if !is_sha {
        return Err(format!(
            "{target:?} isn't one of the red trunk's suspects; name a commit by its sha"
        ));
    }
    let out = git(root, &["log", "-1", "--format=%H%n%B", target])
        .map_err(|e| format!("{target} isn't a commit here (fetch first?): {e}"))?;
    let (sha, message) = out.split_once('\n').unwrap_or((out.trim(), ""));
    Ok(Suspect::from_commit(sha.trim(), message, Health::Red))
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = pons_platform::git::command()
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// `actor`, else `$PONS_ACTOR`.
fn actor_or_env(actor: Option<&str>) -> Option<String> {
    actor
        .map(str::to_owned)
        .or_else(|| std::env::var("PONS_ACTOR").ok())
        .filter(|a| !a.trim().is_empty())
}

/// `actor`, else `$PONS_ACTOR`, else `agent:unknown`.
fn actor_of(actor: Option<&str>) -> Result<Actor, String> {
    actor_or_env(actor)
        .unwrap_or_else(|| "agent:unknown".into())
        .parse::<Actor>()
        .map_err(|e| e.0)
}

/// `pons trunk propose-revert`: an agent (or anyone) proposes reverting a
/// red trunk's suspect. Nothing is reverted: the proposal shows in
/// `pons trunk status` for a person to act on with `pons trunk revert`.
pub fn propose_revert(
    repo: &Path,
    target: Option<&str>,
    reason: Option<&str>,
    actor: Option<&str>,
) -> Result<RevertProposal, String> {
    let root = root_of(repo);
    let actor = actor_of(actor)?;
    let state = trunk::read_state(&root);
    if state.alert.is_none() {
        return Err(
            "trunk isn't red (no open alert), so there's nothing to propose reverting".into(),
        );
    }
    let suspect = pick_target(&root, &state, target)?;
    let proposal = RevertProposal {
        sha: suspect.sha.clone(),
        label: suspect.label(),
        by: actor.to_string(),
        reason: reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_owned),
        at: trunk::now(),
    };
    let p = proposal.clone();
    trunk::update_state(&root, move |s| {
        s.proposals.retain(|x| !(x.sha == p.sha && x.by == p.by));
        s.proposals.push(p);
    })?;
    Ok(proposal)
}

/// How [`revert`] runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevertOptions {
    /// Sync, run the checks and land only if they pass (default). Without
    /// it the lane lands as is (refused when the repo requires checks).
    pub test: bool,
    /// After landing, publish (`pons publish`, without waiting).
    pub publish: bool,
}

impl Default for RevertOptions {
    fn default() -> Self {
        Self {
            test: true,
            publish: true,
        }
    }
}

/// What [`revert`] did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevertOutcome {
    /// The lane holding the revert.
    pub lane: String,
    pub reverted: Suspect,
    pub landed: bool,
    /// The checks, with `test`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<pons_engine::TestOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<crate::PublishOutcome>,
    /// What's left to do, when something stopped short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// `pons trunk revert`: the owner reverts a red trunk's culprit (or
/// `target`) as a new landing: a `revert-<sha>` lane with the commit's
/// changes undone, landed (tested by default) and published. Only a person
/// may: refused for agent actors.
pub async fn revert(
    repo: &Path,
    target: Option<&str>,
    actor: Option<&str>,
    options: &RevertOptions,
) -> Result<RevertOutcome, String> {
    // Default: the person at the keyboard. An agent harness sets
    // $PONS_ACTOR, so its runs are refused below.
    let default = Actor::human(pons_platform::user_name()).to_string();
    let actor = actor_of(Some(actor_or_env(actor).as_deref().unwrap_or(&default)))?;
    if actor.kind != ActorKind::Human {
        return Err(format!(
            "reverting trunk is the owner's decision; {actor} can propose it with `pons trunk propose-revert`"
        ));
    }
    // Before anything moves (fetching in push mode can push trunk): a
    // revert reaches the remote only through a pull request.
    require_pr_mode(&crate::publish_status(repo).await?)?;
    let root = root_of(repo);
    // Best effort: the squash commit must be here to undo it.
    let _ = dispatch(repo, Request::Fetch).await;
    let state = trunk::read_state(&root);
    let suspect = pick_target(&root, &state, target)?;
    let sha = suspect.sha.clone();
    let short = &sha[..sha.len().min(8)];
    let patch = git(&root, &["diff", "--binary", &format!("{sha}^"), &sha])
        .map_err(|e| format!("reading {short}'s changes (fetch first?): {e}"))?;
    if patch.trim().is_empty() {
        return Err(format!(
            "{short} changes nothing; there's nothing to revert"
        ));
    }

    let lanes: Value = dispatch(repo, Request::Lanes).await?;
    let taken = |name: &str| {
        lanes
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| l["name"] == name)
    };
    let mut lane = format!("revert-{short}");
    let mut n = 2;
    while taken(&lane) {
        lane = format!("revert-{short}-{n}");
        n += 1;
    }
    let checks = state
        .alert
        .as_ref()
        .filter(|a| a.suspects.iter().any(|s| s.sha == sha))
        .map(|a| a.failed_checks.join(", "))
        .filter(|c| !c.is_empty());
    let title = if suspect.title.is_empty() {
        short.to_owned()
    } else {
        suspect.title.clone()
    };
    let intent = match checks {
        Some(checks) => format!(
            "Revert \"{title}\"\n\nTrunk went red after it merged ({checks} failed). This reverts commit {sha}."
        ),
        None => format!("Revert \"{title}\"\n\nThis reverts commit {sha}."),
    };
    let view: Value = dispatch(
        repo,
        Request::LaneNew {
            name: lane.clone(),
            intent,
            actor: actor.to_string(),
            thread: None,
            scope: Vec::new(),
            exclusive: false,
            issue: None,
        },
    )
    .await?;
    let lane_path = PathBuf::from(view["path"].as_str().unwrap_or_default());
    if let Err(e) = apply_reverse(&lane_path, &patch) {
        return Ok(RevertOutcome {
            lane: lane.clone(),
            reverted: suspect,
            landed: false,
            test: None,
            publish: None,
            next: Some(format!(
                "{short} doesn't revert cleanly onto today's trunk ({e}); undo its changes in lane {lane} by hand, then land it"
            )),
        });
    }
    dispatch(
        repo,
        Request::Snapshot {
            lane: Some(lane.clone()),
        },
    )
    .await?;

    let (landed, test, mut next) = if options.test {
        match crate::land_tested(repo, &lane).await {
            Ok(tested) => {
                let landed = tested.land.is_some();
                let next = (!landed).then(|| {
                    format!("the revert's checks failed; see `pons review {lane}`, fix it in the lane and land it")
                });
                (landed, Some(tested.test), next)
            }
            // Nothing to run: land it as is.
            Err(e) if e.contains("no checks configured") => land_plain(repo, &lane).await,
            Err(e) => (
                false,
                None,
                Some(format!("testing and landing {lane} failed: {e}")),
            ),
        }
    } else {
        land_plain(repo, &lane).await
    };
    let mut publish = None;
    if landed && options.publish {
        match crate::publish(repo, &crate::PublishOptions::default()).await {
            Ok(outcome) => {
                if let Some(why) = &outcome.failed {
                    next = Some(format!("publishing stopped: {why}"));
                } else if outcome.waiting {
                    next = Some("the revert's pull request waits on CI; run `pons publish` again (or `--wait`)".into());
                }
                publish = Some(outcome);
            }
            Err(e) => {
                next = Some(format!(
                    "landed, but publishing failed: {e}; run `pons publish`"
                ))
            }
        }
    }
    let _ = trunk::update_state(&root, |s| s.proposals.retain(|p| p.sha != sha));
    Ok(RevertOutcome {
        lane,
        reverted: suspect,
        landed,
        test,
        publish,
        next,
    })
}

/// `pons trunk revert` lands through ordinary Land, which in push mode
/// pushes remote trunk directly. Reverts must go through a pull request, so
/// refuse unless the repo is git authority with `land_via = "pr"`. Never
/// changes the repo's authority.
pub fn require_pr_mode(status: &pons_engine::PublishStatus) -> Result<(), String> {
    use pons_core::config::{Authority, LandVia};
    match (status.authority, &status.remote, status.land_via) {
        (Authority::Git, Some(_), LandVia::Pr) => Ok(()),
        (Authority::Git, Some(_), LandVia::Push) => Err(
            "trunk revert publishes through a pull request; this repo lands by pushing trunk. Switch with `pons authority --land-via pr`, or revert by hand in a lane.".into(),
        ),
        _ => Err(
            "trunk revert publishes through a pull request; this repo has no git remote it publishes to. Switch with `pons authority git --land-via pr`, or revert by hand in a lane.".into(),
        ),
    }
}

/// Land `lane` without running checks: (landed, no test, what's next).
async fn land_plain(
    repo: &Path,
    lane: &str,
) -> (bool, Option<pons_engine::TestOutcome>, Option<String>) {
    let request = Request::Land {
        lane: lane.to_owned(),
        allow_secrets: Vec::new(),
        drop_frozen_edits: false,
        waived_version: None,
        set: None,
    };
    match dispatch(repo, request).await {
        Ok(_) => (true, None, None),
        Err(e) => (false, None, Some(format!("landing {lane} failed: {e}"))),
    }
}

/// Undo `patch` (a commit's diff) in `dir`'s working copy.
fn apply_reverse(dir: &Path, patch: &str) -> Result<(), String> {
    use std::io::Write as _;
    let mut child = pons_platform::git::command()
        .args(["apply", "-R", "--whitespace=nowarn", "-"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("running git apply: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("git apply has no stdin")?
        .write_all(patch.as_bytes())
        .map_err(|e| format!("writing to git apply: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("running git apply: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_errors_do_not_expose_the_bearer_token() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut authorization = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("authorization") {
                        authorization = value.trim().to_owned();
                    } else if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let body = serde_json::json!({"error": format!("refused {authorization}")}).to_string();
            write!(stream, "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let alert: TrunkAlert = serde_json::from_value(serde_json::json!({
            "id": "o/r@abc", "repo": "/repo", "repo_name": "r", "remote": "o/r",
            "trunk": "main", "head": "abc", "failed_checks": ["tests"],
            "suspects": [], "host": "host", "at": 1
        }))
        .unwrap();
        let error = send_alert_to(&url, "test-device-secret", &alert).unwrap_err();
        server.join().unwrap();
        assert!(error.contains("403 refused Bearer [redacted]"), "{error}");
        assert!(!error.contains("test-device-secret"), "{error}");
    }

    #[test]
    fn agents_cannot_revert() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(revert(
                Path::new("/nonexistent"),
                None,
                Some("agent:claude@claude-opus-5-5"),
                &RevertOptions::default(),
            ))
            .unwrap_err();
        assert!(err.contains("owner's decision"), "{err}");
        assert!(err.contains("propose-revert"), "{err}");
    }

    #[test]
    fn apply_reverse_undoes_a_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", out);
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "first"]);
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        std::fs::write(root.join("b.txt"), "new\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Break it (#7)\n\nPons-Lane: breaker"]);
        let head = run(&["rev-parse", "HEAD"]).trim().to_owned();

        let state = RepoTrunk::default();
        let s = pick_target(root, &state, Some(&head[..10])).unwrap();
        assert_eq!(s.sha, head);
        assert_eq!(s.lane.as_deref(), Some("breaker"));
        assert_eq!(s.pr, Some(7));
        assert!(pick_target(root, &state, None).is_err());
        assert!(pick_target(root, &state, Some("breaker")).is_err());

        let patch = git(root, &["diff", "--binary", &format!("{head}^"), &head]).unwrap();
        apply_reverse(root, &patch).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(!root.join("b.txt").exists());
        // Applying it again doesn't fit any more.
        assert!(apply_reverse(root, &patch).is_err());
    }
}
