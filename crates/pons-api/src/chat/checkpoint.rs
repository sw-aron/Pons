//! Owner operation checkpoint, scoped to a resolved conversation storage root.
//! This is an evidence record, never a grant, deployment baseline or instruction
//! to resume. Operations on a paired device run here on the owning daemon.
//! Callers must check thread and project access before passing the catalog root.
use super::{
    ChatState, approvals, chat_dir,
    decisions::{Decision, DecisionState},
    now_ms,
};
use pons_core::{registry, trunk};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Stdio,
};

const FILE: &str = "checkpoint.json";
const PENDING: &str = "checkpoint.pending";
const GENERATION: &str = "checkpoint.generation";
const HOLD: &str = "checkpoint.hold";

fn digest(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    id: u64,
    rev: u64,
    state: DecisionState,
    // One-based indexes into the canonical decision. Labels, questions and
    // custom answers can all contain credentials, so never copy their text.
    recommended_option: Option<usize>,
    selected_option: Option<usize>,
    custom_answer: bool,
}

impl From<&Decision> for Choice {
    fn from(d: &Decision) -> Self {
        let number = |label: &str| {
            d.ask
                .options
                .iter()
                .position(|o| o.label == label)
                .map(|n| n + 1)
        };
        let answer = d
            .answer
            .as_deref()
            .filter(|_| d.state == DecisionState::Answered);
        let selected_option = answer.and_then(number);
        Self {
            id: d.id,
            rev: d.rev,
            state: d.state,
            recommended_option: d.ask.recommended.as_deref().and_then(number),
            selected_option,
            custom_answer: answer.is_some() && selected_option.is_none(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    landing_receipts: Vec<super::landing::Receipt>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    landing_history_truncated: bool,
    version: u8,
    scope: String,
    observed_ms: i64,
    target: Option<String>,
    source_revision: Option<String>,
    cached_ci: Option<trunk::Health>,
    ci_checked_at: Option<i64>,
    decisions_rev: u64,
    decisions: Vec<Choice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_ids: Vec<u64>,
    pending_approvals: usize,
    held: bool,
}

fn revision(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Read the local checkout only. Never fetch or substitute the last known
/// green commit when the current revision is unavailable.
fn head(repo: &str) -> Option<String> {
    if !registry::list().ok()?.iter().any(|r| r.path == repo)
        || !super::threads::has_checkout_marker(Path::new(repo))
    {
        return None;
    }
    let out = pons_platform::git::command()
        .current_dir(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["--no-optional-locks", "rev-parse", "--verify", "HEAD"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let value = std::str::from_utf8(&out.stdout).ok()?.trim();
    (out.status.success() && revision(value)).then(|| value.to_owned())
}

// Allow two one-minute trunk watcher intervals. A cached observation is
// evidence for this revision alone, never an authorization to proceed.
const MAX_CI_AGE_SECS: i64 = 120;

fn recent_ci(report: &trunk::RepoTrunk, sha: &str, now: i64) -> Option<(trunk::Health, i64)> {
    let checked = report.checked_at?;
    if report.error.is_some()
        || (!report.failed_checks.is_empty() && report.health != Some(trunk::Health::Red))
        || report.head.as_deref() != Some(sha)
        || checked <= 0
        || !(0..=MAX_CI_AGE_SECS).contains(&now.checked_sub(checked)?)
    {
        return None;
    }
    Some((report.health?, checked))
}

pub(super) fn cached_ci(repo: &Path, sha: &str) -> Option<(trunk::Health, i64)> {
    recent_ci(&trunk::read_state(repo), sha, trunk::now())
}

fn current(root: &Path, repo: Option<&str>) -> Result<Snapshot, String> {
    // read_state() defaults on errors, which could incorrectly erase a hold
    // or report no pending decisions. Require a complete canonical snapshot.
    let bytes = fs::read(chat_dir(root).join("chat.json")).map_err(|_| "chat unavailable")?;
    let state: ChatState = serde_json::from_slice(&bytes).map_err(|_| "invalid chat state")?;
    if Path::new(&state.repo) != root {
        return Err("conversation ownership mismatch".into());
    }
    let source_revision = repo.and_then(head);
    let ci = repo
        .zip(source_revision.as_deref())
        .and_then(|(repo, sha)| cached_ci(Path::new(repo), sha));
    let scope = digest(&state.repo);
    if state.landing_receipts.iter().any(|r| !r.valid(&scope)) {
        return Err("invalid landing evidence, preserve for recovery".into());
    }
    let pending_ids: Vec<_> = approvals::pending(&state).iter().map(|a| a.id).collect();
    Ok(Snapshot {
        pending_approvals: pending_ids.len(),
        pending_ids,
        landing_receipts: state.landing_receipts,
        landing_history_truncated: state.landing_history_truncated,
        version: 1,
        scope,
        observed_ms: now_ms(),
        target: repo.map(digest),
        source_revision,
        cached_ci: ci.map(|(health, _)| health),
        ci_checked_at: ci.map(|(_, time)| time),
        decisions_rev: state.decisions_rev,
        decisions: state.decisions.iter().map(Choice::from).collect(),
        held: held(root)?,
    })
}

fn exists(path: &Path) -> Result<bool, String> {
    path.try_exists()
        .map_err(|_| "checkpoint storage unavailable".into())
}

/// A hold survives session changes, refresh and failed writes. The marker
/// contains no user data. Only explicit owner release removes this marker.
pub(crate) fn held(root: &Path) -> Result<bool, String> {
    exists(&chat_dir(root).join(HOLD))
}

/// Detect holds placed and then released while a card was awaiting the
/// owner. A fresh action still requires the normal policy and approval.
pub(super) fn dispatch_generation(root: &Path) -> Result<Option<String>, String> {
    let generation = generation(root)?;
    if held(root)? {
        return Err("The owner put operations in this conversation on hold.".into());
    }
    Ok(generation)
}

fn generation(root: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(chat_dir(root).join(GENERATION)) {
        Ok(id) if id.len() == 64 && revision(&id) => Ok(Some(id)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err("cannot verify operation hold history".into()),
    }
}

fn previous(dir: &Path, current: &Snapshot) -> Result<Option<Snapshot>, String> {
    let bytes = match fs::read(dir.join(FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot read checkpoint".into()),
    };
    let prior: Snapshot =
        serde_json::from_slice(&bytes).map_err(|_| "invalid checkpoint, preserve for recovery")?;
    if prior.version != 1
        || prior.scope != current.scope
        || prior
            .landing_receipts
            .iter()
            .any(|r| !r.valid(&current.scope))
        || prior
            .target
            .as_deref()
            .is_some_and(|s| s.len() != 64 || !revision(s))
        || prior
            .source_revision
            .as_deref()
            .is_some_and(|s| !revision(s))
    {
        return Err("unsupported or mismatched checkpoint, preserve for recovery".into());
    }
    Ok(Some(prior))
}

fn save(dir: &Path, snapshot: &Snapshot) -> Result<(), String> {
    let bytes = serde_json::to_vec(snapshot).map_err(|_| "cannot serialize checkpoint")?;
    let path = dir.join(PENDING);
    let mut file = pons_platform::private::create(&path).map_err(|_| "cannot stage checkpoint")?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "cannot sync checkpoint")?;
    drop(file);
    fs::rename(path, dir.join(FILE)).map_err(|_| "cannot publish checkpoint".into())
}

// Rotate while the hold marker is present, including when another owner
// reinforces an existing hold without changing any other evidence.
fn rotate_generation(dir: &Path) -> Result<(), String> {
    let mut file = pons_platform::private::create(&dir.join(GENERATION))
        .map_err(|_| "hold retained: cannot record generation")?;
    file.write_all(digest(&super::new_session_id()).as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| "hold retained: cannot sync generation".into())
}

// Equality guard only. Authorization is always checked by catalog dispatch.
fn review_facts(snapshot: &Snapshot) -> Value {
    let mut facts = json!(snapshot);
    facts["observed_ms"] = Value::Null;
    facts
}

fn review_cursor(root: &Path, snapshot: &Snapshot) -> Result<String, String> {
    Ok(digest(
        &json!([generation(root)?, review_facts(snapshot)]).to_string(),
    ))
}

enum Action<'a> {
    Read,
    Observe,
    Hold,
    Release(Option<&'a str>),
}

fn project(root: &Path, repo: Option<&str>, action: Action<'_>) -> Result<Value, String> {
    let dir = chat_dir(root);
    // A lock separate from chat.json keeps catalog reads and turn delivery
    // independent. Read-only requests never replace pending recovery data.
    let _guard = if matches!(action, Action::Read) {
        None
    } else {
        let lock = pons_platform::private::append(&dir.join("checkpoint.lock"))
            .map_err(|_| "cannot open checkpoint lock")?;
        lock.lock().map_err(|_| "cannot lock checkpoint")?;
        Some(lock)
    };
    if matches!(action, Action::Hold) {
        pons_platform::private::append(&dir.join(HOLD))
            .and_then(|f| f.sync_all())
            .map_err(|_| "cannot persist hold")?;
        rotate_generation(&dir)?;
    }
    let mut now = current(root, repo)?;
    let prior = previous(&dir, &now)?;
    let interrupted = exists(&dir.join(PENDING))?;
    let mismatch = prior.as_ref().is_some_and(|old| {
        old.target != now.target
            || old.source_revision != now.source_revision
            || old.decisions_rev > now.decisions_rev
            // Loss of a confirmed outcome is a discrepancy even if HEAD
            // still matches. Preserve the prior evidence on explicit refresh.
            || old.landing_receipts.iter().any(|r| !r.unverified() && !now.landing_receipts.contains(r))
            || old.held && !now.held
    });
    // Release clears a manual stop only. Never consume an approval, alter a
    // queue or infer that any operational prerequisite has been satisfied.
    if let Action::Release(Some(expected)) = action
        && (!now.held || review_cursor(root, &now)? != expected)
    {
        return Err("hold changed: review the current checkpoint".into());
    }
    let releasing = matches!(action, Action::Release(_)) && now.held;
    if releasing {
        if interrupted
            || mismatch
            || repo.is_some() && now.source_revision.is_none()
            || prior
                .as_ref()
                .is_none_or(|old| review_facts(old) != review_facts(&now))
        {
            return Err("hold retained: review and refresh changed or incomplete evidence".into());
        }
        now.held = false;
    }
    let mut blockers = Vec::new();
    if now.held {
        blockers.push("owner_hold");
    }
    if interrupted {
        blockers.push("interrupted_checkpoint");
    }
    if mismatch {
        blockers.push("evidence_changed");
    }
    if now.source_revision.is_none() {
        blockers.push("unknown_source_revision");
    }
    if now
        .landing_receipts
        .iter()
        .any(super::landing::Receipt::unverified)
    {
        blockers.push("unverified_landing");
    }
    if now.pending_approvals > 0 {
        blockers.push("pending_approval");
    }
    if now.decisions.iter().any(|d| d.state == DecisionState::Open) {
        blockers.push("pending_decision");
    }
    if now.cached_ci != Some(trunk::Health::Green) {
        blockers.push("checks_unconfirmed");
    }
    // The checkout is never evidence of what is currently deployed.
    blockers.push("unknown_deployment_base");
    // An explicit refresh can bind a new checkout to the same held thread.
    // Keep the old evidence and any interrupted write, never adopt a partial
    // snapshot or turn an unknown deployed revision into a known one.
    let refresh = matches!(action, Action::Observe)
        && prior
            .as_ref()
            .is_none_or(|old| old.decisions_rev <= now.decisions_rev && (!old.held || now.held))
        && (repo.is_none() || now.source_revision.is_some());
    if refresh && (interrupted || mismatch) {
        let backup = dir.join(format!("checkpoint-recovery-{}", super::new_session_id()));
        fs::create_dir(&backup).map_err(|_| "cannot preserve checkpoint history")?;
        if prior.is_some() {
            fs::copy(dir.join(FILE), backup.join(FILE))
                .map_err(|_| "cannot preserve previous checkpoint")?;
        }
        if interrupted {
            fs::rename(dir.join(PENDING), backup.join(PENDING))
                .map_err(|_| "cannot preserve interrupted write")?;
        }
    }
    let persist = releasing
        || refresh
        || (matches!(action, Action::Observe | Action::Hold) && !interrupted && !mismatch);
    if persist {
        save(&dir, &now)?;
        if releasing {
            // Publish the new generation before clearing the stop marker.
            rotate_generation(&dir)?;
            fs::remove_file(dir.join(HOLD)).map_err(|_| "hold retained: could not clear marker")?;
        }
    }
    let saved = if persist { Some(&now) } else { prior.as_ref() };
    let cursor = if now.held
        && !interrupted
        && !mismatch
        && (repo.is_none() || now.source_revision.is_some())
        && let Some(old) = saved
        && review_facts(old) == review_facts(&now)
    {
        Some(review_cursor(root, &now)?)
    } else {
        None
    };
    // Always report decisions from the canonical chat even on a historical
    // read. A stale selected option must not survive an unsend or dismissal.
    Ok(json!({
        "release_cursor":cursor,"current":now, "saved_at_ms":saved.map(|s|s.observed_ms),
        "saved_revision":saved.and_then(|s|s.source_revision.as_ref()),
        "blockers":blockers, "deployment_base":null,
        "can_resume":false,"requires_live_preflight":true,
    }))
}

pub(crate) fn read(root: &Path, repo: Option<&str>) -> Result<Value, String> {
    project(root, repo, Action::Read)
}

pub(crate) fn observe(root: &Path, repo: Option<&str>) -> Result<Value, String> {
    project(root, repo, Action::Observe)
}

pub(crate) fn hold(root: &Path, repo: Option<&str>) -> Result<Value, String> {
    project(root, repo, Action::Hold)
}

/// Called only on an explicit owner action. Clearing a hold is not resuming.
pub(crate) fn release_hold(root: &Path, repo: Option<&str>) -> Result<Value, String> {
    project(root, repo, Action::Release(None))
}

pub(crate) fn release_reviewed(
    root: &Path,
    repo: Option<&str>,
    cursor: &str,
) -> Result<Value, String> {
    project(root, repo, Action::Release(Some(cursor)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{
        self,
        decisions::{self, DecisionAnswer, DecisionOption, NewDecision},
    };
    use crate::via::{ClientKind, Via};

    fn conversation(name: &str) -> std::path::PathBuf {
        let root = chat::tests::temp_home().join(name);
        fs::create_dir_all(&root).unwrap();
        chat::open(&root, None).unwrap();
        root
    }

    #[test]
    fn cached_checks_require_same_revision_and_recent_successful_observation() {
        let sha = "a".repeat(40);
        let mut report = trunk::RepoTrunk {
            head: Some(sha.clone()),
            checked_at: Some(1000),
            health: Some(trunk::Health::Red),
            ..Default::default()
        };
        assert_eq!(
            recent_ci(&report, &sha, 1120),
            Some((trunk::Health::Red, 1000))
        );
        assert_eq!(recent_ci(&report, &sha, 1121), None);
        assert_eq!(recent_ci(&report, &sha, 999), None);
        assert_eq!(recent_ci(&report, &"b".repeat(40), 1001), None);
        report.error = Some("unavailable".into());
        assert_eq!(recent_ci(&report, &sha, 1001), None);
        report.error = None;
        report.health = Some(trunk::Health::Green);
        report.failed_checks.push("contradictory failure".into());
        assert_eq!(recent_ci(&report, &sha, 1001), None);
        report.failed_checks.clear();
        report.checked_at = Some(i64::MIN);
        assert_eq!(recent_ci(&report, &sha, 1001), None);
        report.checked_at = None;
        assert_eq!(recent_ci(&report, &sha, 1001), None);
    }

    #[test]
    fn reviewed_release_is_bound_to_one_hold_and_its_evidence() {
        let a = conversation("review-held");
        let b = conversation("review-peer");
        let first = hold(&a, None).unwrap()["release_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        hold(&b, None).unwrap();
        assert!(release_reviewed(&b, None, &first).is_err());
        assert!(held(&b).unwrap());
        assert_eq!(read(&a, None).unwrap()["release_cursor"], first);
        hold(&a, None).unwrap();
        assert!(release_reviewed(&a, None, &first).is_err());
        assert!(held(&a).unwrap());
        let second = read(&a, None).unwrap()["release_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        let result = release_reviewed(&a, None, &second).unwrap();
        assert_eq!(result["can_resume"], false);
        assert!(result["release_cursor"].is_null());
        assert!(release_reviewed(&a, None, &second).is_err());
        hold(&a, None).unwrap();
        assert!(release_reviewed(&a, None, &second).is_err());
        assert!(held(&a).unwrap());
    }

    #[test]
    fn releasing_a_hold_does_not_revive_pending_dispatches() {
        let root = conversation("held-dispatch");
        let other = conversation("unrelated-dispatch");
        let before = dispatch_generation(&root).unwrap();
        hold(&root, None).unwrap();
        assert!(dispatch_generation(&root).is_err());
        assert_eq!(dispatch_generation(&other).unwrap(), None);
        release_hold(&root, None).unwrap();
        let after = dispatch_generation(&root).unwrap();
        assert_ne!(before, after);
        hold(&root, None).unwrap();
        release_hold(&root, None).unwrap();
        assert_ne!(after, dispatch_generation(&root).unwrap());
        fs::write(chat_dir(&root).join(GENERATION), b"partial").unwrap();
        assert!(dispatch_generation(&root).is_err());
    }

    #[test]
    fn recommendation_is_not_an_answer_and_hold_survives_reset() {
        let a = conversation("checkpoint-owner");
        let b = conversation("checkpoint-other");
        let ask = NewDecision {
            question: "private question".into(),
            options: ["private A", "private B"]
                .map(|name| DecisionOption {
                    label: name.into(),
                    ..Default::default()
                })
                .to_vec(),
            recommended: Some("private A".into()),
            ..Default::default()
        };
        for root in [&a, &b] {
            decisions::add(root, std::slice::from_ref(&ask), Some("agent:test")).unwrap();
            let before = observe(root, None).unwrap();
            assert_eq!(before["current"]["decisions"][0]["recommended_option"], 1);
            assert!(before["current"]["decisions"][0]["selected_option"].is_null());
        }
        let stale = hold(&a, None).unwrap()["release_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        decisions::answer(
            &a,
            &DecisionAnswer {
                id: 1,
                option: Some("2".into()),
                by: Some("human:owner".into()),
                via: Some(Via::said(ClientKind::Desktop)),
                ..Default::default()
            },
        )
        .unwrap();
        let updated = read(&a, None).unwrap();
        assert!(updated["release_cursor"].is_null());
        observe(&a, None).unwrap();
        assert!(release_reviewed(&a, None, &stale).is_err());
        assert!(held(&a).unwrap());
        assert_eq!(updated["current"]["decisions"][0]["selected_option"], 2);
        hold(&a, None).unwrap();
        chat::reset(&a).unwrap();
        let after = read(&a, None).unwrap();
        assert_eq!(after["current"]["held"], true);
        assert_eq!(after["current"]["decisions"][0]["selected_option"], 2);
        assert_eq!(after["can_resume"], false);
        assert!(!after.to_string().contains("private"));
        assert!(
            !fs::read_to_string(chat_dir(&a).join(FILE))
                .unwrap()
                .contains("private")
        );
        assert!(!held(&b).unwrap());
        let released = release_hold(&a, None).unwrap();
        assert!(!held(&a).unwrap());
        assert_eq!(released["can_resume"], false);
        assert_eq!(released["current"]["held"], false);
        assert!(read(&b, None).unwrap()["current"]["decisions"][0]["selected_option"].is_null());
    }

    #[test]
    fn interrupted_snapshot_preserves_both_files_and_never_assumes_a_base() {
        let root = conversation("checkpoint-interrupted");
        let dir = chat_dir(&root);
        observe(&root, None).unwrap();
        let original = fs::read(dir.join(FILE)).unwrap();
        fs::write(dir.join(PENDING), b"interrupted-private").unwrap();
        let view = hold(&root, None).unwrap();
        assert!(
            view["blockers"]
                .as_array()
                .unwrap()
                .contains(&json!("interrupted_checkpoint"))
        );
        assert!(view["deployment_base"].is_null());
        assert_eq!(view["can_resume"], false);
        assert!(held(&root).unwrap());
        assert_eq!(fs::read(dir.join(FILE)).unwrap(), original);
        assert_eq!(fs::read(dir.join(PENDING)).unwrap(), b"interrupted-private");
        assert!(!view.to_string().contains("interrupted-private"));
        assert!(release_hold(&root, None).is_err());
        assert!(held(&root).unwrap());
        observe(&root, None).unwrap();
        assert!(held(&root).unwrap());
        assert!(!dir.join(PENDING).exists());
        let backup = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("checkpoint-recovery-")
            })
            .unwrap()
            .path();
        assert_eq!(
            fs::read(backup.join(PENDING)).unwrap(),
            b"interrupted-private"
        );
        assert_eq!(fs::read(backup.join(FILE)).unwrap(), original);
        assert_eq!(release_hold(&root, None).unwrap()["can_resume"], false);
    }

    #[test]
    fn never_repair_a_mismatched_checkpoint_from_another_thread() {
        let a = conversation("checkpoint-source");
        let b = conversation("checkpoint-destination");
        observe(&a, None).unwrap();
        fs::copy(chat_dir(&a).join(FILE), chat_dir(&b).join(FILE)).unwrap();
        assert!(observe(&b, None).is_err());
        assert!(read(&b, None).is_err());
    }
}
