//! `pons publish`: send local landings to GitHub through pull requests.
//!
//! Runs in the caller's process, like checks: the GitHub CLI (`gh`) is called
//! here with the caller's login, and repo changes go through [`dispatch`] as
//! small requests (`PublishStatus`, `PublishBranch`, `PublishRecord`), so the
//! daemon's repo thread never waits on GitHub.
//!
//! One landing at a time, oldest first, so every pull request's diff is
//! exactly one landing: push its branch, open the PR, wait for checks,
//! squash-merge, fetch (which swaps the squash commit in for the local
//! landing), then the next one.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use pons_engine::{BranchPush, PrRecord, PublishState, PublishStatus, UnpublishedLanding};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Request, decode, dispatch};

/// How `publish` runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishOptions {
    /// Keep going (polling CI) until everything is published, something
    /// fails, or `timeout_secs` passes. Without it, publish advances as far
    /// as it can without waiting and returns.
    pub wait: bool,
    pub timeout_secs: u64,
    /// Seconds between polls while waiting on CI.
    pub interval_secs: u64,
}

impl Default for PublishOptions {
    fn default() -> Self {
        Self {
            wait: false,
            timeout_secs: 30 * 60,
            interval_secs: 10,
        }
    }
}

/// One thing `publish` did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishAction {
    pub change_id: String,
    /// "opened_pr", "pushed_branch", "checks_pending", "checks_failed",
    /// "blocked" or "merged".
    pub action: String,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishOutcome {
    pub actions: Vec<PublishAction>,
    /// Pull requests merged in this run.
    pub merged: usize,
    /// Everything on local trunk is on the remote.
    pub done: bool,
    /// Stopped while CI is still running (run again, or use `--wait`).
    pub waiting: bool,
    /// `--wait` gave up after its timeout.
    #[serde(default)]
    pub timed_out: bool,
    /// Why publishing stopped: failed checks, a refused merge, and so on.
    #[serde(default)]
    pub failed: Option<String>,
    /// What's still unpublished, after this run.
    pub status: PublishStatus,
}

/// Show what's waiting to be published, without contacting GitHub.
pub async fn publish_status(repo: &Path) -> Result<PublishStatus, String> {
    decode(dispatch(repo, Request::PublishStatus { fetch: false }).await?)
}

/// Advance publication of local landings through pull requests.
pub async fn publish(repo: &Path, options: &PublishOptions) -> Result<PublishOutcome, String> {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(options.timeout_secs);
    let mut actions = Vec::new();
    let mut merged = 0;
    // A ceiling on steps without waiting, against loops a bug could cause.
    let mut steps = 0;
    loop {
        steps += 1;
        let status: PublishStatus =
            decode(dispatch(repo, Request::PublishStatus { fetch: true }).await?)?;
        if let Some(e) = &status.fetch_error {
            return Err(format!("couldn't fetch before publishing: {e}"));
        }
        let finish = |status: PublishStatus,
                      actions: Vec<PublishAction>,
                      waiting: bool,
                      timed_out: bool,
                      failed: Option<String>| {
            Ok(PublishOutcome {
                actions,
                merged,
                done: status.landings.is_empty(),
                waiting,
                timed_out,
                failed,
                status,
            })
        };
        let Some(landing) = status.landings.first().cloned() else {
            return finish(status, actions, false, false, None);
        };
        if steps > 200 {
            return Err(format!(
                "publishing made no progress on {} after 200 steps",
                landing.change_id
            ));
        }
        match step(repo, &status, &landing).await? {
            Step::Progress(action) => actions.push(action),
            Step::Pending(action) => {
                actions.push(action);
                if !options.wait {
                    let status = publish_status(repo).await?;
                    return finish(status, actions, true, false, None);
                }
                if Instant::now() >= deadline {
                    let status = publish_status(repo).await?;
                    return finish(status, actions, true, true, None);
                }
                steps = 0;
                tokio::time::sleep(Duration::from_secs(options.interval_secs)).await;
            }
            Step::Merged(action) => {
                merged += 1;
                actions.push(action);
            }
            Step::Failed(action) => {
                let why = action.detail.clone().unwrap_or_default();
                actions.push(action);
                let status = publish_status(repo).await?;
                return finish(status, actions, false, false, Some(why));
            }
        }
    }
}

/// Only `publish`'s first step, for one landing: open its pull request if
/// it's next in line (the oldest unpublished landing) and has none yet
/// (or report the one it has).
/// Merges nothing, neither this landing (its PR may still get edited, e.g.
/// cross-linked by `pons set land`) nor earlier ones the caller didn't ask
/// to publish. `Ok(None)` when an earlier landing is ahead of it.
pub(crate) async fn open_pr(repo: &Path, change_id: &str) -> Result<Option<PublishAction>, String> {
    let status: PublishStatus =
        decode(dispatch(repo, Request::PublishStatus { fetch: true }).await?)?;
    if let Some(e) = &status.fetch_error {
        return Err(format!("couldn't fetch before publishing: {e}"));
    }
    let Some(landing) = status.landings.first() else {
        return Err(format!("{change_id} isn't waiting to be published"));
    };
    if landing.change_id != change_id {
        if status.landings.iter().any(|l| l.change_id == change_id) {
            return Ok(None);
        }
        return Err(format!("{change_id} isn't waiting to be published"));
    }
    if let Some(pr) = &landing.pr {
        return Ok(Some(PublishAction {
            change_id: change_id.to_owned(),
            action: "opened_pr".into(),
            pr_url: Some(pr.url.clone()),
            detail: None,
        }));
    }
    match step(repo, &status, landing).await? {
        Step::Progress(action) | Step::Pending(action) | Step::Merged(action) => Ok(Some(action)),
        Step::Failed(action) => Err(action.detail.unwrap_or_else(|| action.action.clone())),
    }
}

enum Step {
    /// Did something; go round again.
    Progress(PublishAction),
    /// CI is still running.
    Pending(PublishAction),
    Merged(PublishAction),
    /// Stop: needs a person.
    Failed(PublishAction),
}

async fn step(
    repo: &Path,
    status: &PublishStatus,
    landing: &UnpublishedLanding,
) -> Result<Step, String> {
    let action = |kind: &str, pr: Option<&PrRecord>, detail: Option<String>| PublishAction {
        change_id: landing.change_id.clone(),
        action: kind.to_owned(),
        pr_url: pr.map(|p| p.url.clone()),
        detail,
    };
    let Some(mut pr) = landing.pr.clone() else {
        // No pull request yet: push the branch and open one.
        let pushed = push_branch(repo, landing).await?;
        let (title, body) = pr_text(landing);
        let url = gh_create(&status.root, &status.trunk, &pushed.branch, &title, &body).await?;
        let pr = PrRecord {
            number: pr_number(&url)?,
            url,
            branch: pushed.branch,
            head_commit: pushed.commit_id,
            state: PublishState::ChecksPending,
            detail: None,
            merged_commit: None,
            updated_at: 0,
        };
        record(repo, landing, &pr).await?;
        return Ok(Step::Progress(action("opened_pr", Some(&pr), None)));
    };

    let view = gh_view(&status.root, pr.number).await?;
    if pr.state == PublishState::Merged && view.state == "MERGED" {
        return Ok(Step::Failed(action(
            "blocked",
            Some(&pr),
            Some(format!(
                "pull request #{} is merged, but fetch didn't find its squash commit on {}/{}; \
                 check the merge commit kept the Pons-Change trailer",
                pr.number,
                status.remote.as_deref().unwrap_or("the remote"),
                status.trunk
            )),
        )));
    }
    match view.state.as_str() {
        "MERGED" => {
            // Merged outside Pons (e.g. on github.com): the next fetch adopts it.
            pr.state = PublishState::Merged;
            pr.detail = None;
            record(repo, landing, &pr).await?;
            return Ok(Step::Merged(action("merged", Some(&pr), None)));
        }
        "CLOSED" => {
            pr.state = PublishState::Blocked;
            pr.detail = Some(format!(
                "pull request #{} was closed without merging; reopen it, or remove the landing",
                pr.number
            ));
            record(repo, landing, &pr).await?;
            return Ok(Step::Failed(action(
                "blocked",
                Some(&pr),
                pr.detail.clone(),
            )));
        }
        _ => {}
    }
    if pr.head_commit != landing.commit_id {
        // The landing was rebased (the remote moved on): update the branch.
        let pushed = push_branch(repo, landing).await?;
        pr.head_commit = pushed.commit_id;
        pr.state = PublishState::ChecksPending;
        pr.detail = None;
        record(repo, landing, &pr).await?;
        return Ok(Step::Progress(action(
            "pushed_branch",
            Some(&pr),
            Some("the landing was rebased; its pull request was updated".into()),
        )));
    }
    match view.checks() {
        Checks::Failed(names) => {
            pr.state = PublishState::ChecksFailed;
            pr.detail = Some(format!("checks failed: {}", names.join(", ")));
            record(repo, landing, &pr).await?;
            Ok(Step::Failed(action(
                "checks_failed",
                Some(&pr),
                Some(format!(
                    "pull request #{} failed checks: {} ({})",
                    pr.number,
                    names.join(", "),
                    pr.url
                )),
            )))
        }
        Checks::Pending(names) => {
            let detail = if names.is_empty() {
                "waiting for checks to start".to_owned()
            } else {
                format!("waiting on CI: {}", names.join(", "))
            };
            if pr.state != PublishState::ChecksPending || pr.detail.as_deref() != Some(&detail) {
                pr.state = PublishState::ChecksPending;
                pr.detail = Some(detail.clone());
                record(repo, landing, &pr).await?;
            }
            Ok(Step::Pending(action(
                "checks_pending",
                Some(&pr),
                Some(detail),
            )))
        }
        Checks::Passed => {
            let (title, body) = pr_text(landing);
            let subject = format!("{title} (#{})", pr.number);
            match gh_merge(&status.root, pr.number, &subject, &body, &pr.head_commit).await {
                Ok(()) => {
                    pr.state = PublishState::Merged;
                    pr.detail = None;
                    record(repo, landing, &pr).await?;
                    if let Some(remote) = &status.remote {
                        // Best effort; GitHub may already delete merged branches.
                        delete_remote_branch(&status.root, remote, &pr.branch).await;
                    }
                    Ok(Step::Merged(action("merged", Some(&pr), None)))
                }
                Err(e) => {
                    pr.state = PublishState::Blocked;
                    pr.detail = Some(e.clone());
                    record(repo, landing, &pr).await?;
                    Ok(Step::Failed(action(
                        "blocked",
                        Some(&pr),
                        Some(format!("merging pull request #{} failed: {e}", pr.number)),
                    )))
                }
            }
        }
    }
}

async fn push_branch(repo: &Path, landing: &UnpublishedLanding) -> Result<BranchPush, String> {
    decode(
        dispatch(
            repo,
            Request::PublishBranch {
                change_id: landing.change_id.clone(),
            },
        )
        .await?,
    )
}

async fn record(repo: &Path, landing: &UnpublishedLanding, pr: &PrRecord) -> Result<(), String> {
    dispatch(
        repo,
        Request::PublishRecord {
            change_id: landing.change_id.clone(),
            pr: Some(pr.clone()),
        },
    )
    .await
    .map(|_| ())
}

/// The pull request's title and body: the landing's message, whose last
/// paragraph is the Pons trailers. The squash commit gets the same body, so
/// provenance survives the merge.
pub fn pr_text(landing: &UnpublishedLanding) -> (String, String) {
    let message = landing.message.trim();
    let (title, rest) = match message.split_once('\n') {
        Some((title, rest)) => (title.trim().to_owned(), rest.trim().to_owned()),
        None => (message.to_owned(), String::new()),
    };
    let title = if title.is_empty() {
        format!("Changes from lane {}", landing.lane)
    } else {
        title
    };
    let mut body = rest;
    // Change sets (`pons set land`): link the other repos' pull requests.
    if let Some(section) = crate::sets::pr_set_section(message, &landing.change_id) {
        body = before_trailers(&body, &section);
    }
    if let Some(issue) = linked_issue(landing) {
        body = before_trailers(&body, &format!("Closes #{issue}"));
    }
    (title, body)
}

/// Add a paragraph before the trailers, which must stay the last paragraph.
fn before_trailers(body: &str, footer: &str) -> String {
    match body.rsplit_once("\n\n") {
        Some((text, trailers)) if trailers.starts_with("Pons-") => {
            format!("{text}\n\n{footer}\n\n{trailers}")
        }
        _ if body.starts_with("Pons-") => format!("{footer}\n\n{body}"),
        _ if body.is_empty() => footer.to_owned(),
        _ => format!("{body}\n\n{footer}"),
    }
}

/// Rewrite a landing's pull request body from [`pr_text`] (e.g. once the
/// other pull requests of its change set exist).
pub(crate) async fn relink_pr(repo: &Path, change_id: &str) -> Result<(), String> {
    let status = publish_status(repo).await?;
    let landing = status
        .landings
        .iter()
        .find(|l| l.change_id == change_id)
        .ok_or_else(|| format!("{change_id} isn't waiting to be published"))?;
    let pr = landing
        .pr
        .as_ref()
        .ok_or_else(|| format!("{change_id} has no pull request yet"))?;
    let (_, body) = pr_text(landing);
    gh(
        &status.root,
        vec![
            "pr".into(),
            "edit".into(),
            pr.number.to_string(),
            "--body".into(),
            body,
        ],
    )
    .await
    .map(|_| ())
}

/// The GitHub issue a landing's lane worked on (`pons lane new --issue`),
/// once it's on GitHub.
fn linked_issue(landing: &UnpublishedLanding) -> Option<u64> {
    landing.issue
}

fn pr_number(url: &str) -> Result<u64, String> {
    url.trim_end_matches('/')
        .rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("`gh pr create` printed {url:?}, not a pull request URL"))
}

// ---------- gh ----------

/// The GitHub CLI: `$PONS_GH`, else `gh` on PATH.
fn gh_program() -> String {
    std::env::var("PONS_GH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gh".to_owned())
}

const PUBLISH: &str = "publishing through pull requests";

/// Who a `gh` call acts as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GhAs {
    /// The repo's credentials: the GitHub App's installation token when the
    /// app covers the repo, else its git account's (reads, comments, issue
    /// sync, PR edits).
    Repo,
    /// The repo's git account, or gh's own login for the system setup;
    /// never the App. For `gh pr create` and `gh pr merge`, because GitHub
    /// credits a squash commit to the pull request's author (L105).
    Author,
}

/// Run `gh` in the repo (so it finds the GitHub repo from the git remote).
async fn gh(root: &Path, args: Vec<String>) -> Result<String, String> {
    gh_as(root, args, PUBLISH, GhAs::Repo).await
}

/// [`gh`] as the repo's git account, for calls that author commits on trunk.
async fn gh_author(root: &Path, args: Vec<String>) -> Result<String, String> {
    gh_as(root, args, PUBLISH, GhAs::Author).await
}

/// [`gh`], naming what needs it (`purpose`) if `gh` isn't installed.
pub(crate) async fn gh_for(
    root: &Path,
    args: Vec<String>,
    purpose: &str,
) -> Result<String, String> {
    gh_as(root, args, purpose, GhAs::Repo).await
}

async fn gh_as(root: &Path, args: Vec<String>, purpose: &str, who: GhAs) -> Result<String, String> {
    let root = root.to_owned();
    let purpose = purpose.to_owned();
    let what = format!(
        "gh {}",
        args.iter().take(2).cloned().collect::<Vec<_>>().join(" ")
    );
    tokio::task::spawn_blocking(move || {
        let program = gh_program();
        // The repo's credentials for this call only (`GH_TOKEN`), never
        // gh's stored login or config, except for the system setup.
        let creds = match who {
            GhAs::Repo => pons_core::accounts::Credentials::for_root(&root)?,
            GhAs::Author => pons_core::accounts::Credentials::author_for_root(&root)?,
        };
        let redact = |text: String| match &creds {
            Some(c) => c.redact(&text),
            None => text,
        };
        let mut command = Command::new(&program);
        if who == GhAs::Author {
            // An inherited token may itself belong to an App. Without an
            // account token, use gh's stored login, not ambient credentials.
            for key in [
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_ENTERPRISE_TOKEN",
                "GITHUB_ENTERPRISE_TOKEN",
            ] {
                command.env_remove(key);
            }
        }
        let out = command
            .args(&args)
            .current_dir(&root)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .envs(creds.as_ref().map(|c| c.gh_env()).unwrap_or_default())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    format!(
                        "{purpose} needs the GitHub CLI: install `gh` \
                         (https://cli.github.com) and run `gh auth login`"
                    )
                } else {
                    format!("running {program}: {e}")
                }
            })?;
        if out.status.success() {
            return Ok(redact(String::from_utf8_lossy(&out.stdout).into_owned()));
        }
        let stderr = redact(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        if let Some(c) = &creds
            && !c.is_app()
            && (stderr.contains("HTTP 401") || stderr.contains("Bad credentials"))
        {
            return Err(format!(
                "GitHub rejected git account {}'s token; sign in again with `pons account login --id {}` ({stderr})",
                c.account().display(),
                c.account().id
            ));
        }
        let logged_out = stderr.contains("gh auth login") || stderr.contains("not logged in");
        if logged_out && who == GhAs::Author {
            // Never fall back to the App: its name would author trunk.
            return Err(format!(
                "`{what}` needs a GitHub login to act as: pull requests are opened and \
                 merged as the repo's git account (not the Pons GitHub App) so it authors \
                 the commits on trunk. Assign an account with a token \
                 (`pons account login`, then `pons account use <id>`) or run `gh auth login` ({stderr})"
            ));
        }
        if logged_out {
            return Err(format!(
                "the GitHub CLI isn't logged in; run `gh auth login` ({stderr})"
            ));
        }
        Err(format!("`{what}` failed: {stderr}"))
    })
    .await
    .map_err(|e| format!("running gh: {e}"))?
}

async fn gh_create(
    root: &Path,
    base: &str,
    head: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    let args = [
        "pr", "create", "--base", base, "--head", head, "--title", title, "--body", body,
    ];
    match gh_author(root, args.iter().map(|s| s.to_string()).collect()).await {
        Ok(out) => out
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with("http"))
            .map(str::to_owned)
            .ok_or_else(|| format!("`gh pr create` didn't print a URL: {out}")),
        // Opened by an earlier run that didn't get to record it.
        Err(e) if e.contains("already exists") => e
            .split_whitespace()
            .find(|w| w.starts_with("http"))
            .map(str::to_owned)
            .ok_or(e),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Deserialize)]
struct PrView {
    state: String,
    #[serde(default, rename = "mergeStateStatus")]
    merge_state_status: String,
    #[serde(default, rename = "statusCheckRollup")]
    status_check_rollup: Vec<Value>,
}

enum Checks {
    Passed,
    /// Names still running (empty: none reported yet).
    Pending(Vec<String>),
    Failed(Vec<String>),
}

impl PrView {
    fn checks(&self) -> Checks {
        let mut pending = Vec::new();
        let mut failed = Vec::new();
        for check in &self.status_check_rollup {
            let field = |k: &str| check.get(k).and_then(Value::as_str).unwrap_or("");
            let name = [field("name"), field("context")]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("check")
                .to_owned();
            if check.get("context").is_some() && check.get("status").is_none() {
                // A commit status (StatusContext).
                match field("state") {
                    "SUCCESS" => {}
                    "PENDING" | "EXPECTED" | "" => pending.push(name),
                    _ => failed.push(name),
                }
            } else {
                // A check run (CheckRun).
                if field("status") != "COMPLETED" {
                    pending.push(name);
                    continue;
                }
                match field("conclusion") {
                    "SUCCESS" | "NEUTRAL" | "SKIPPED" => {}
                    _ => failed.push(name),
                }
            }
        }
        if !failed.is_empty() {
            Checks::Failed(failed)
        } else if !pending.is_empty() {
            Checks::Pending(pending)
        } else if self.status_check_rollup.is_empty() && self.merge_state_status != "CLEAN" {
            // CI may not have started yet; a repo without CI reports CLEAN.
            Checks::Pending(Vec::new())
        } else {
            Checks::Passed
        }
    }
}

async fn gh_view(root: &Path, number: u64) -> Result<PrView, String> {
    let out = gh(
        root,
        vec![
            "pr".into(),
            "view".into(),
            number.to_string(),
            "--json".into(),
            "state,mergeable,mergeStateStatus,statusCheckRollup,url,headRefOid".into(),
        ],
    )
    .await?;
    serde_json::from_str(&out).map_err(|e| format!("reading `gh pr view` output: {e}"))
}

async fn gh_merge(
    root: &Path,
    number: u64,
    subject: &str,
    body: &str,
    head: &str,
) -> Result<(), String> {
    gh_author(
        root,
        vec![
            "pr".into(),
            "merge".into(),
            number.to_string(),
            "--squash".into(),
            "--subject".into(),
            subject.into(),
            "--body".into(),
            body.into(),
            // Never merge something other than what Pons pushed.
            "--match-head-commit".into(),
            head.into(),
        ],
    )
    .await
    .map(|_| ())
}

async fn delete_remote_branch(root: &Path, remote: &str, branch: &str) {
    let (root, remote, branch) = (root.to_owned(), remote.to_owned(), branch.to_owned());
    let _ = tokio::task::spawn_blocking(move || {
        let creds = pons_core::accounts::Credentials::for_root(&root)
            .ok()
            .flatten();
        pons_core::accounts::git_command(creds.as_ref())
            .args(["push", "--quiet", &remote, "--delete", &branch])
            .current_dir(root)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status()
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    mod auth;

    fn landing(message: &str) -> UnpublishedLanding {
        UnpublishedLanding {
            change_id: "abc".into(),
            lane: "l".into(),
            commit_id: "c".into(),
            intent: "x".into(),
            message: message.into(),
            state: PublishState::Unpublished,
            pr: None,
            issue: None,
        }
    }

    #[test]
    fn pr_text_keeps_trailers_last() {
        let (title, body) = pr_text(&landing(
            "Add login\n\nMore detail.\n\nPons-Change: abc\nPons-Lane: l\nPons-Actor: agent:claude",
        ));
        assert_eq!(title, "Add login");
        assert_eq!(
            body,
            "More detail.\n\nPons-Change: abc\nPons-Lane: l\nPons-Actor: agent:claude"
        );
    }

    #[test]
    fn pr_text_closes_the_linked_issue() {
        let mut l = landing("Add login\n\nMore detail.\n\nPons-Change: abc\nPons-Lane: l");
        l.issue = Some(42);
        let (_, body) = pr_text(&l);
        assert_eq!(
            body,
            "More detail.\n\nCloses #42\n\nPons-Change: abc\nPons-Lane: l"
        );
    }

    #[test]
    fn check_rollups() {
        let view = |rollup: Value, merge: &str| PrView {
            state: "OPEN".into(),
            merge_state_status: merge.into(),
            status_check_rollup: serde_json::from_value(rollup).unwrap(),
        };
        let run = |name: &str, status: &str, conclusion: &str| serde_json::json!({"__typename": "CheckRun", "name": name, "status": status, "conclusion": conclusion});
        assert!(matches!(
            view(
                serde_json::json!([run("ci", "COMPLETED", "SUCCESS")]),
                "BLOCKED"
            )
            .checks(),
            Checks::Passed
        ));
        assert!(matches!(
            view(serde_json::json!([run("ci", "IN_PROGRESS", "")]), "BLOCKED").checks(),
            Checks::Pending(n) if n == ["ci"]
        ));
        assert!(matches!(
            view(
                serde_json::json!([run("ci", "COMPLETED", "SUCCESS"), run("lint", "COMPLETED", "FAILURE")]),
                "BLOCKED"
            )
            .checks(),
            Checks::Failed(n) if n == ["lint"]
        ));
        assert!(matches!(
            view(serde_json::json!([{"__typename": "StatusContext", "context": "ci/x", "state": "ERROR"}]), "").checks(),
            Checks::Failed(n) if n == ["ci/x"]
        ));
        assert!(matches!(
            view(serde_json::json!([]), "UNKNOWN").checks(),
            Checks::Pending(_)
        ));
        assert!(matches!(
            view(serde_json::json!([]), "CLEAN").checks(),
            Checks::Passed
        ));
        assert_eq!(
            pr_number("https://github.com/o/r/pull/12\n".trim()).unwrap(),
            12
        );
    }
}
