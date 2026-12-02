//! Change sets: one change made in lanes across several repos, reviewed and
//! landed together (`pons set ...`).
//!
//! A set is stored in `~/.pons/sets.toml` (see `pons_core::sets`) because it
//! spans repos; each member is a lane in a registered repo. Everything here
//! runs in the caller's process, like `pons queue run`: each repo only sees
//! its own short requests through [`dispatch`] (to its daemon thread, or
//! in-process), so no repo waits on another, and checks run here with the
//! caller's environment.
//!
//! Landing is all-or-nothing as far as git allows:
//!
//! 1. **Prepare every member** without landing anything: sync onto trunk,
//!    run trunk's checks (the `land --test` path), then review. A member that
//!    conflicts, fails a check, needs an approval, is out of scope or adds a
//!    secret makes the whole set not ready, and nothing lands.
//! 2. **Land** members one at a time, the ones that can be rolled back
//!    first (local trunk, PR mode) and push-mode repos last, each with a
//!    `Pons-Set: <id>` trailer.
//! 3. If a landing fails, **roll back** the ones already made in this run,
//!    newest first ([`Request::Unland`], a new jj operation that reverses
//!    the landing). A landing that was already pushed can't be rolled back
//!    (Pons never force-pushes); the outcome says so.
//! 4. PR mode: publish each landing (opens its pull request without waiting
//!    on CI) and cross-link the pull requests in their bodies.

use std::path::{Path, PathBuf};

use pons_core::registry::{self, RepoEntry};
use pons_core::sets::{self, ChangeSet, SetMember, SetStatus};
use pons_engine::{LandOutcome, LaneView, RemoteStatus, UnlandOutcome};
use serde::{Deserialize, Serialize};

use crate::{PublishOptions, Request, ReviewRuns, decode, dispatch, publish, test};

/// How a member's landings reach its remote, from its authority settings.
fn landing_mode(status: &RemoteStatus) -> &'static str {
    use pons_core::config::{Authority, LandVia};
    match (status.authority, &status.remote, status.land_via) {
        (Authority::Local, _, _) | (_, None, _) => "local",
        (Authority::Git, Some(_), LandVia::Pr) => "pr",
        (Authority::Git, Some(_), LandVia::Push) => "push",
    }
}

/// Options for [`set_new`].
#[derive(Debug, Clone, Default)]
pub struct SetNewOptions {
    /// Set name, and the lane name in every repo.
    pub name: String,
    pub intent: String,
    /// Registered repo names or paths (relative to the caller's directory).
    pub repos: Vec<String>,
    /// `kind:name[@model]`.
    pub actor: String,
    pub thread: Option<String>,
    /// Path globs every lane may change (repo-relative; empty means anything).
    pub scope: Vec<String>,
    pub exclusive: bool,
}

/// One lane `set new` made.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetLane {
    pub repo: String,
    pub repo_name: String,
    pub lane: String,
    /// The lane's working copy: edit files here.
    pub path: String,
}

/// Result of [`set_new`] and [`set_attach`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetCreated {
    #[serde(flatten)]
    pub set: ChangeSet,
    pub lanes: Vec<SetLane>,
}

/// Find a repo by registered name, else as a path (relative to `cwd`) inside
/// a Pons repo, which is registered if it isn't yet (as `pons init` does).
fn resolve_repo(cwd: &Path, reference: &str) -> Result<RepoEntry, String> {
    let repos = registry::list().map_err(|e| e.to_string())?;
    let by_name: Vec<&RepoEntry> = repos.iter().filter(|r| r.name == reference).collect();
    match by_name.as_slice() {
        [one] => return Ok((*one).clone()),
        [] => {}
        many => {
            return Err(format!(
                "{} registered repos are named {reference:?} ({}); pass a path",
                many.len(),
                many.iter()
                    .map(|r| r.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let path = cwd.join(reference);
    let root = pons_engine::find_root(&path).map_err(|_| {
        format!(
            "{reference:?} is neither a registered repo (`pons repos list`) nor a path inside a Pons repo"
        )
    })?;
    let root_str = root.to_string_lossy();
    if let Some(entry) = repos.iter().find(|r| r.path == root_str) {
        return Ok(entry.clone());
    }
    registry::add(&root, None).map_err(|e| e.to_string())
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Make a lane named after the set in each repo, and store the set. If any
/// lane can't be made, the lanes already made are removed and nothing is
/// stored.
pub async fn set_new(cwd: &Path, options: &SetNewOptions) -> Result<SetCreated, String> {
    pons_core::validate_lane_name(&options.name).map_err(|e| e.0)?;
    if options.intent.trim().is_empty() {
        return Err("a change set needs an intent (-i): what the change is for".into());
    }
    if options.repos.len() < 2 {
        return Err("a change set spans at least two repos (--repo, repeated)".into());
    }
    let mut entries: Vec<RepoEntry> = Vec::new();
    for reference in &options.repos {
        let entry = resolve_repo(cwd, reference)?;
        if entries.iter().any(|e| e.path == entry.path) {
            return Err(format!("repo {} is listed twice", entry.name));
        }
        entries.push(entry);
    }
    if let Ok(existing) = sets::find(&options.name)
        && existing.status == SetStatus::Open
    {
        return Err(format!(
            "an open change set is already named {:?} ({})",
            options.name, existing.id
        ));
    }
    let mut made: Vec<SetLane> = Vec::new();
    for entry in &entries {
        let root = PathBuf::from(&entry.path);
        let created = dispatch(
            &root,
            Request::LaneNew {
                name: options.name.clone(),
                intent: options.intent.clone(),
                actor: options.actor.clone(),
                thread: options.thread.clone(),
                scope: options.scope.clone(),
                exclusive: options.exclusive,
                issue: None,
            },
        )
        .await
        .and_then(decode::<LaneView>);
        match created {
            Ok(view) => made.push(SetLane {
                repo: entry.path.clone(),
                repo_name: entry.name.clone(),
                lane: view.lane.name,
                path: view.lane.path,
            }),
            Err(e) => {
                for lane in &made {
                    let _ = dispatch(
                        Path::new(&lane.repo),
                        Request::LaneRemove {
                            lane: lane.lane.clone(),
                        },
                    )
                    .await;
                }
                return Err(format!(
                    "couldn't create lane {:?} in {}: {e}; no lanes were kept",
                    options.name, entry.name
                ));
            }
        }
    }
    let set = ChangeSet {
        id: sets::new_id(),
        name: options.name.clone(),
        intent: options.intent.clone(),
        status: SetStatus::Open,
        created_at: now(),
        landed_at: None,
        members: made
            .iter()
            .map(|l| SetMember {
                repo: l.repo.clone(),
                repo_name: l.repo_name.clone(),
                lane: l.lane.clone(),
                change_id: None,
                commit_id: None,
                pr_url: None,
            })
            .collect(),
    };
    let set = sets::create(set)?;
    Ok(SetCreated { set, lanes: made })
}

/// Add an existing lane (default: one named like the set) in a repo to a set.
pub async fn set_attach(
    cwd: &Path,
    set_ref: &str,
    repo: &str,
    lane: Option<&str>,
) -> Result<SetCreated, String> {
    let set = open_set(set_ref)?;
    let entry = resolve_repo(cwd, repo)?;
    let lane = lane.unwrap_or(&set.name).to_owned();
    if set.member(Path::new(&entry.path)).is_some() {
        return Err(format!(
            "change set {} already has a lane in {}; detach it first",
            set.id, entry.name
        ));
    }
    if let Some(other) = sets::set_of_lane(Path::new(&entry.path), &lane) {
        return Err(format!(
            "lane {lane:?} in {} is already in change set {} ({})",
            entry.name, other.id, other.name
        ));
    }
    let view: LaneView = decode(
        dispatch(
            Path::new(&entry.path),
            Request::Status { lane: lane.clone() },
        )
        .await?,
    )?;
    let set = sets::update(&set.id, |s| {
        s.members.push(SetMember {
            repo: entry.path.clone(),
            repo_name: entry.name.clone(),
            lane: lane.clone(),
            change_id: None,
            commit_id: None,
            pr_url: None,
        })
    })?;
    Ok(SetCreated {
        set,
        lanes: vec![SetLane {
            repo: entry.path,
            repo_name: entry.name,
            lane,
            path: view.lane.path,
        }],
    })
}

/// Take a repo's lane out of a set. The lane itself is untouched.
pub fn set_detach(cwd: &Path, set_ref: &str, repo: &str) -> Result<ChangeSet, String> {
    let set = open_set(set_ref)?;
    let root = match resolve_member_repo(&set, cwd, repo) {
        Some(root) => root,
        None => {
            return Err(format!(
                "change set {} has no lane in {repo:?}; members: {}",
                set.id,
                member_names(&set)
            ));
        }
    };
    sets::update(&set.id, |s| s.members.retain(|m| m.repo != root))
}

/// Forget a set. Its lanes (and anything landed) are untouched.
pub fn set_remove(set_ref: &str) -> Result<serde_json::Value, String> {
    let set = sets::find(set_ref)?;
    sets::remove(&set.id)?;
    Ok(serde_json::json!({ "removed": set.id, "name": set.name }))
}

/// Every set, newest first.
pub fn set_list() -> Result<Vec<ChangeSet>, String> {
    sets::list().map_err(|e| e.to_string())
}

fn open_set(set_ref: &str) -> Result<ChangeSet, String> {
    let set = sets::find(set_ref)?;
    if set.status != SetStatus::Open {
        return Err(format!(
            "change set {} ({}) has already landed",
            set.id, set.name
        ));
    }
    Ok(set)
}

fn member_names(set: &ChangeSet) -> String {
    set.members
        .iter()
        .map(|m| m.repo_name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A member's repo by its registered name in the set, or as a path.
fn resolve_member_repo(set: &ChangeSet, cwd: &Path, reference: &str) -> Option<String> {
    if let Some(m) = set.members.iter().find(|m| m.repo_name == reference) {
        return Some(m.repo.clone());
    }
    let path = cwd.join(reference);
    let root = pons_engine::find_root(&path).unwrap_or(path);
    let root = root.to_string_lossy().into_owned();
    set.members
        .iter()
        .find(|m| m.repo == root)
        .map(|m| m.repo.clone())
}

/// One member's readiness in [`set_status`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetMemberStatus {
    pub repo: String,
    pub repo_name: String,
    pub lane: String,
    /// "local", "push" or "pr": how its landing reaches the remote.
    #[serde(default)]
    pub mode: Option<String>,
    /// The lane's working copy.
    #[serde(default)]
    pub path: Option<String>,
    /// Changed files, as `kind path`.
    #[serde(default)]
    pub files: Vec<String>,
    pub on_trunk_tip: bool,
    pub has_conflict: bool,
    /// Checks configured in trunk's `pons.toml`.
    #[serde(default)]
    pub configured_checks: Vec<String>,
    /// Latest result of each check on exactly this version, `name: status`.
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub protected_files: Vec<String>,
    /// A human approved this version (needed when `protected_files` isn't empty).
    pub approved: bool,
    #[serde(default)]
    pub out_of_scope: Vec<String>,
    /// Secret-scan findings, `path:line (kind)`; never the value.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Whether `pons land` would go through right now.
    pub ready: bool,
    /// Why not, in plain words.
    #[serde(default)]
    pub blockers: Vec<String>,
    /// After `set land`: the trunk commit and pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
}

/// Result of [`set_status`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetStatusView {
    #[serde(flatten)]
    pub set: ChangeSet,
    /// Every member is ready to land as it is now.
    pub ready: bool,
    pub member_status: Vec<SetMemberStatus>,
}

async fn member_status(member: &SetMember) -> SetMemberStatus {
    let mut status = SetMemberStatus {
        repo: member.repo.clone(),
        repo_name: member.repo_name.clone(),
        lane: member.lane.clone(),
        mode: None,
        path: None,
        files: Vec::new(),
        on_trunk_tip: false,
        has_conflict: false,
        configured_checks: Vec::new(),
        checks: Vec::new(),
        protected_files: Vec::new(),
        approved: false,
        out_of_scope: Vec::new(),
        secrets: Vec::new(),
        ready: false,
        blockers: Vec::new(),
        commit_id: member.commit_id.clone(),
        pr_url: member.pr_url.clone(),
    };
    let repo = Path::new(&member.repo);
    if !repo.exists() {
        status.blockers.push(format!(
            "repo {} is gone from {}",
            member.repo_name, member.repo
        ));
        return status;
    }
    match dispatch(
        repo,
        Request::Authority {
            set: None,
            remote: None,
            land_via: None,
        },
    )
    .await
    .and_then(decode::<RemoteStatus>)
    {
        Ok(remote) => status.mode = Some(landing_mode(&remote).to_owned()),
        Err(e) => status.blockers.push(e),
    }
    let review = match dispatch(
        repo,
        Request::Review {
            lane: member.lane.clone(),
        },
    )
    .await
    .and_then(decode::<ReviewRuns>)
    {
        Ok(review) => review.review,
        Err(e) => {
            status.blockers.push(e);
            return status;
        }
    };
    let view = &review.view;
    status.path = Some(view.lane.path.clone());
    status.files = view
        .files
        .iter()
        .map(|f| format!("{} {}", f.kind, f.path))
        .collect();
    status.on_trunk_tip = view.on_trunk_tip;
    status.has_conflict = view.has_conflict;
    status.configured_checks = review.configured_checks.clone();
    status.checks = review
        .checks
        .iter()
        .map(|c| format!("{}: {}", c.name, c.status.as_str()))
        .collect();
    status.protected_files = review.rules.protected_files.clone();
    status.approved = review.rules.approval.is_some();
    status.out_of_scope = review.rules.out_of_scope.clone();
    status.secrets = review
        .secrets
        .iter()
        .map(|s| format!("{}:{} ({})", s.path, s.line, s.kind))
        .collect();
    status.ready = review.ready && status.blockers.is_empty();
    status.blockers.extend(review.blockers.iter().cloned());
    status
}

/// One combined review across the set's repos: per member, its changes,
/// checks, protected-path approval, scope, secret findings and conflicts,
/// and whether it would land now. Doesn't run checks (`set land` does).
pub async fn set_status(set_ref: &str) -> Result<SetStatusView, String> {
    let set = sets::find(set_ref)?;
    let mut members = Vec::with_capacity(set.members.len());
    for member in &set.members {
        members.push(member_status(member).await);
    }
    let ready =
        set.status == SetStatus::Open && !members.is_empty() && members.iter().all(|m| m.ready);
    Ok(SetStatusView {
        set,
        ready,
        member_status: members,
    })
}

/// Options for [`set_land`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetLandOptions {
    /// PR mode: publish each landing right away (opens its pull request
    /// without waiting on CI) and cross-link the pull requests.
    pub publish: bool,
}

impl Default for SetLandOptions {
    fn default() -> Self {
        Self { publish: true }
    }
}

/// What happened to one member in [`set_land`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetMemberLanding {
    pub repo: String,
    pub repo_name: String,
    pub lane: String,
    #[serde(default)]
    pub mode: Option<String>,
    /// Passed preparation (synced, checks green, no blockers).
    pub ready: bool,
    /// Why it wasn't ready, or why landing it failed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
    /// Check results from preparation, when the repo has checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<pons_engine::TestOutcome>,
    /// The landing, if it landed (and still stands unless `rolled_back`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land: Option<LandOutcome>,
    /// The landing was taken off trunk again because another member failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<UnlandOutcome>,
    /// Why rolling back failed: this landing is still on trunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_error: Option<String>,
    /// PR mode: its pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// PR mode: publishing or cross-linking failed (the landing stands; run
    /// `pons publish` in the repo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_error: Option<String>,
}

/// Result of [`set_land`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetLandOutcome {
    pub id: String,
    pub name: String,
    /// Every member landed.
    pub landed: bool,
    /// Why not: members not ready, or the landing that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// Some landings couldn't be rolled back and are still on trunk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    pub members: Vec<SetMemberLanding>,
}

/// Land every member of a set, or none (see the module docs).
pub async fn set_land(set_ref: &str, options: &SetLandOptions) -> Result<SetLandOutcome, String> {
    let set = open_set(set_ref)?;
    if set.members.is_empty() {
        return Err(format!("change set {} has no lanes", set.id));
    }
    let mut results: Vec<SetMemberLanding> = Vec::with_capacity(set.members.len());
    // 1. Prepare everyone; land nothing yet.
    for member in &set.members {
        results.push(prepare(member).await);
    }
    let mut outcome = SetLandOutcome {
        id: set.id.clone(),
        name: set.name.clone(),
        landed: false,
        failed: None,
        partial: false,
        members: Vec::new(),
    };
    let not_ready: Vec<&str> = results
        .iter()
        .filter(|r| !r.ready)
        .map(|r| r.repo_name.as_str())
        .collect();
    if !not_ready.is_empty() {
        outcome.failed = Some(format!(
            "not ready in {}; nothing was landed",
            not_ready.join(", ")
        ));
        outcome.members = results;
        return Ok(outcome);
    }

    // 2. Land, reversible repos first. Stable sort keeps the set's order
    // otherwise.
    let mut order: Vec<usize> = (0..results.len()).collect();
    order.sort_by_key(|&i| results[i].mode.as_deref() == Some("push"));
    let mut landed: Vec<usize> = Vec::new();
    let mut failure: Option<String> = None;
    for &i in &order {
        let r = &mut results[i];
        let attempt = dispatch(
            Path::new(&r.repo),
            Request::Land {
                lane: r.lane.clone(),
                allow_secrets: Vec::new(),
                set: Some(set.id.clone()),
            },
        )
        .await
        .and_then(decode::<LandOutcome>);
        match attempt {
            Ok(land) => {
                let push_error = land.push_error.clone();
                r.land = Some(land);
                landed.push(i);
                if let Some(e) = push_error {
                    // Landed locally but not on the remote: not done, and
                    // still reversible.
                    r.blockers.push(format!("push failed: {e}"));
                    failure = Some(format!("pushing {} failed: {e}", r.repo_name));
                    break;
                }
            }
            Err(e) => {
                r.blockers.push(e.clone());
                failure = Some(format!("landing {} failed: {e}", r.repo_name));
                break;
            }
        }
    }

    // 3. Roll back what this run landed, newest first.
    if let Some(why) = failure {
        for &i in landed.iter().rev() {
            let r = &mut results[i];
            let Some(land) = &r.land else { continue };
            if let Some(remote) = &land.pushed_to {
                r.rollback_error = Some(format!(
                    "already pushed to {remote}; Pons never force-pushes, so revert it with a new landing"
                ));
                outcome.partial = true;
                continue;
            }
            match dispatch(
                Path::new(&r.repo),
                Request::Unland {
                    lane: r.lane.clone(),
                    change_id: land.change_id.clone(),
                },
            )
            .await
            .and_then(decode::<UnlandOutcome>)
            {
                Ok(undone) => {
                    r.rolled_back = true;
                    r.rollback = Some(undone);
                }
                Err(e) => {
                    r.rollback_error = Some(e);
                    outcome.partial = true;
                }
            }
        }
        outcome.failed = Some(if outcome.partial {
            format!("{why}; some landings could not be rolled back and are still on trunk")
        } else if landed.is_empty() {
            format!("{why}; nothing was landed")
        } else {
            format!("{why}; the landings already made were rolled back")
        });
        outcome.members = results;
        return Ok(outcome);
    }

    // 4. Everyone landed: record it, then publish PR-mode landings.
    let landed_at = now();
    sets::update(&set.id, |s| {
        s.status = SetStatus::Landed;
        s.landed_at = Some(landed_at);
        for m in &mut s.members {
            if let Some(r) = results
                .iter()
                .find(|r| r.repo == m.repo && r.lane == m.lane)
                && let Some(land) = &r.land
            {
                m.change_id = Some(land.change_id.clone());
                m.commit_id = Some(land.commit_id.clone());
            }
        }
    })?;
    for r in &results {
        if let Some(land) = &r.land {
            // Comment on (and close) a linked issue on GitHub now if
            // possible; otherwise the next `pons issue sync` does.
            let _ = crate::sync_landed_issue(Path::new(&r.repo), land).await;
        }
    }
    if options.publish {
        publish_members(&set.id, &mut results).await;
    }
    outcome.landed = true;
    outcome.members = results;
    Ok(outcome)
}

/// Sync, test and review one member, landing nothing.
async fn prepare(member: &SetMember) -> SetMemberLanding {
    let mut r = SetMemberLanding {
        repo: member.repo.clone(),
        repo_name: member.repo_name.clone(),
        lane: member.lane.clone(),
        mode: None,
        ready: false,
        blockers: Vec::new(),
        test: None,
        land: None,
        rolled_back: false,
        rollback: None,
        rollback_error: None,
        pr_url: None,
        publish_error: None,
    };
    let repo = Path::new(&member.repo);
    if !repo.exists() {
        r.blockers.push(format!(
            "repo {} is gone from {}",
            member.repo_name, member.repo
        ));
        return r;
    }
    match dispatch(
        repo,
        Request::Authority {
            set: None,
            remote: None,
            land_via: None,
        },
    )
    .await
    .and_then(decode::<RemoteStatus>)
    {
        Ok(remote) => r.mode = Some(landing_mode(&remote).to_owned()),
        Err(e) => {
            r.blockers.push(e);
            return r;
        }
    }
    let synced = dispatch(
        repo,
        Request::Sync {
            lane: Some(member.lane.clone()),
        },
    )
    .await
    .and_then(decode::<pons_engine::SyncOutcome>);
    match synced {
        Ok(sync) if sync.has_conflict => {
            r.blockers.push(format!(
                "conflicts with trunk after syncing; resolve them in lane {:?}",
                member.lane
            ));
            return r;
        }
        Ok(_) => {}
        Err(e) => {
            r.blockers.push(e);
            return r;
        }
    }
    let review = |lane: String| async move {
        dispatch(repo, Request::Review { lane })
            .await
            .and_then(decode::<ReviewRuns>)
    };
    let first = match review(member.lane.clone()).await {
        Ok(review) => review.review,
        Err(e) => {
            r.blockers.push(e);
            return r;
        }
    };
    let review = if first.configured_checks.is_empty() {
        first
    } else {
        // The same checks `land --test` runs, on the synced change.
        match test(repo, &member.lane).await {
            Ok(tested) => {
                let passed = tested.passed;
                if !passed {
                    let failing: Vec<String> = tested
                        .results
                        .iter()
                        .filter(|c| c.status != pons_core::CheckStatus::Pass)
                        .map(|c| c.name.clone())
                        .collect();
                    r.blockers
                        .push(format!("checks did not pass: {}", failing.join(", ")));
                }
                r.test = Some(tested);
                if !passed {
                    return r;
                }
            }
            Err(e) => {
                r.blockers.push(e);
                return r;
            }
        }
        match review(member.lane.clone()).await {
            Ok(review) => review.review,
            Err(e) => {
                r.blockers.push(e);
                return r;
            }
        }
    };
    if !review.ready {
        r.blockers.extend(review.blockers);
        return r;
    }
    r.ready = true;
    r
}

/// PR mode: open each landing's pull request and cross-link them. Failures
/// are reported per member; the landings stand either way.
async fn publish_members(set_id: &str, results: &mut [SetMemberLanding]) {
    let options = PublishOptions {
        wait: false,
        ..PublishOptions::default()
    };
    for r in results.iter_mut() {
        if r.mode.as_deref() != Some("pr") {
            continue;
        }
        let Some(land) = &r.land else { continue };
        let repo = PathBuf::from(&r.repo);
        match publish(&repo, &options).await {
            Ok(published) => {
                let url = published
                    .actions
                    .iter()
                    .find(|a| a.change_id == land.change_id)
                    .and_then(|a| a.pr_url.clone());
                match url {
                    Some(url) => r.pr_url = Some(url),
                    None => {
                        r.publish_error = Some(published.failed.unwrap_or_else(|| {
                            "earlier landings are published first; run `pons publish` in this repo"
                                .into()
                        }))
                    }
                }
            }
            Err(e) => r.publish_error = Some(e),
        }
    }
    let _ = sets::update(set_id, |s| {
        for m in &mut s.members {
            if let Some(r) = results
                .iter()
                .find(|r| r.repo == m.repo && r.lane == m.lane)
                && r.pr_url.is_some()
            {
                m.pr_url = r.pr_url.clone();
            }
        }
    });
    // Now that every pull request exists, rewrite their bodies so each
    // links to the others (`pr_text` reads them from the set).
    for r in results.iter_mut() {
        let (Some(land), Some(_)) = (&r.land, &r.pr_url) else {
            continue;
        };
        let repo = PathBuf::from(&r.repo);
        if let Err(e) = crate::publish::relink_pr(&repo, &land.change_id).await {
            r.publish_error = Some(format!("cross-linking the pull request failed: {e}"));
        }
    }
}

/// The "Part of change set" paragraph for a landing's pull request body:
/// the set and its other members, with their pull requests where known.
/// `None` when the message has no `Pons-Set` trailer or the set is gone.
pub(crate) fn pr_set_section(message: &str, change_id: &str) -> Option<String> {
    let id = message
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("Pons-Set:"))?
        .trim();
    let set = sets::find(id).ok()?;
    Some(set_section(&set, change_id))
}

fn set_section(set: &ChangeSet, change_id: &str) -> String {
    let mut out = format!(
        "Part of change set {} ({}): {}. It lands together with:",
        set.name, set.id, set.intent
    );
    for m in set
        .members
        .iter()
        .filter(|m| m.change_id.as_deref() != Some(change_id))
    {
        let link = m.pr_url.clone().unwrap_or_else(|| match &m.commit_id {
            Some(commit) => format!("landed as {}", &commit[..commit.len().min(12)]),
            None => "not landed yet".to_owned(),
        });
        out.push_str(&format!("\n- {} (lane {}): {link}", m.repo_name, m.lane));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_section_lists_the_other_members() {
        let member = |name: &str, change: Option<&str>, pr: Option<&str>| SetMember {
            repo: format!("/r/{name}"),
            repo_name: name.into(),
            lane: "auth".into(),
            change_id: change.map(str::to_owned),
            commit_id: change.map(|_| "0123456789abcdef".to_owned()),
            pr_url: pr.map(str::to_owned),
        };
        let set = ChangeSet {
            id: "set-1234abcd".into(),
            name: "auth".into(),
            intent: "Rotate tokens".into(),
            status: SetStatus::Landed,
            created_at: 0,
            landed_at: None,
            members: vec![
                member("api", Some("c1"), Some("https://github.com/o/api/pull/3")),
                member("web", Some("c2"), None),
            ],
        };
        assert_eq!(
            set_section(&set, "c2"),
            "Part of change set auth (set-1234abcd): Rotate tokens. It lands together with:\n\
             - api (lane auth): https://github.com/o/api/pull/3"
        );
        assert_eq!(
            set_section(&set, "c1"),
            "Part of change set auth (set-1234abcd): Rotate tokens. It lands together with:\n\
             - web (lane auth): landed as 0123456789ab"
        );
    }
}
