//! Red trunk (#166): noticing that CI failed on trunk after a merge, who to
//! tell, and what to offer.
//!
//! - [`TrunkCheck`] / [`Health`]: GitHub's check runs and commit statuses on
//!   one commit, reduced to green, red, pending or "no checks".
//! - [`Suspect`]: a commit merged since the last green trunk commit, with
//!   the Pons trailers (`Pons-Change`, `Pons-Lane`) and pull request number
//!   read from its message. [`culprit`] picks the likely one.
//! - [`RepoTrunk`]: per-repo watch state in `~/.pons/trunk.json` (keyed by
//!   repo root): whether trunk is being watched (after `pons publish`
//!   merges), its last health, the last green commit, the open red alert and
//!   agents' revert proposals. [`record`] is the state machine: one alert
//!   per red streak, cleared when trunk is green again.
//! - [`TrunkAlert`]: what's sent to every connected device. Every alert
//!   this machine raised or received goes in `~/.pons/trunk-alerts.json`;
//!   the notification watchers (the app's and ponsd's) turn new ones into
//!   [`NotifyKind::TrunkRed`] notifications.
//!
//! Talking to GitHub and to other devices lives in `pons-api` (`trunk`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::notify::{Notification, NotifyKind};
use crate::registry::pons_home;

/// How long trunk is watched after a publish merged something.
/// `$PONS_TRUNK_WATCH_SECS` overrides.
pub const WATCH_SECS: i64 = 2 * 60 * 60;
/// A watched trunk commit with no checks at all after this long means the
/// repo has no CI on trunk: stop watching.
pub const NO_CHECKS_GIVE_UP_SECS: i64 = 15 * 60;
/// How many alerts the inbox keeps.
const MAX_ALERTS: usize = 100;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Checks

/// One check's state on one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Pass,
    Fail,
    Pending,
    /// Cancelled, skipped, neutral or stale: says nothing either way (a
    /// run cancelled because a newer commit started one isn't a failure).
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrunkCheck {
    pub name: String,
    pub state: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A trunk commit's overall state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Green,
    Red,
    Pending,
    /// No check reported anything (yet).
    NoChecks,
}

impl Health {
    pub fn as_str(self) -> &'static str {
        match self {
            Health::Green => "green",
            Health::Red => "red",
            Health::Pending => "pending",
            Health::NoChecks => "no_checks",
        }
    }
}

/// Any failure makes it red; else anything running makes it pending.
pub fn health(checks: &[TrunkCheck]) -> Health {
    if checks.iter().any(|c| c.state == CheckState::Fail) {
        Health::Red
    } else if checks.iter().any(|c| c.state == CheckState::Pending) {
        Health::Pending
    } else if checks.iter().any(|c| c.state == CheckState::Pass) {
        Health::Green
    } else {
        Health::NoChecks
    }
}

/// The names of the failed checks.
pub fn failed(checks: &[TrunkCheck]) -> Vec<String> {
    checks
        .iter()
        .filter(|c| c.state == CheckState::Fail)
        .map(|c| c.name.clone())
        .collect()
}

/// Read GitHub's `GET /repos/{o}/{r}/commits/{ref}/check-runs` and
/// `.../status` replies (either may be `null`).
pub fn parse_checks(check_runs: &Value, status: &Value) -> Vec<TrunkCheck> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let mut out = Vec::new();
    for run in check_runs["check_runs"].as_array().into_iter().flatten() {
        let state = if s(run, "status") != "completed" {
            CheckState::Pending
        } else {
            match s(run, "conclusion").as_str() {
                "success" => CheckState::Pass,
                "neutral" | "skipped" | "cancelled" | "stale" => CheckState::Skipped,
                _ => CheckState::Fail,
            }
        };
        out.push(TrunkCheck {
            name: s(run, "name"),
            state,
            url: run["html_url"].as_str().map(str::to_owned),
        });
    }
    for st in status["statuses"].as_array().into_iter().flatten() {
        let state = match s(st, "state").as_str() {
            "success" => CheckState::Pass,
            "pending" => CheckState::Pending,
            _ => CheckState::Fail,
        };
        out.push(TrunkCheck {
            name: s(st, "context"),
            state,
            url: st["target_url"].as_str().map(str::to_owned),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Suspects

/// A trunk commit merged since the last green one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suspect {
    pub sha: String,
    /// The commit's first line.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// From the `Pons-Lane` trailer (landings made with Pons).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// From the `Pons-Change` trailer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    /// Its own checks.
    pub health: Health,
}

impl Suspect {
    /// Read a commit message.
    pub fn from_commit(sha: &str, message: &str, health: Health) -> Suspect {
        let title = message.lines().next().unwrap_or("").trim().to_owned();
        let trailer = |key: &str| {
            message.lines().rev().find_map(|l| {
                l.trim()
                    .strip_prefix(key)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            })
        };
        let pr = title
            .rsplit_once("(#")
            .and_then(|(_, rest)| rest.strip_suffix(')'))
            .and_then(|n| n.parse().ok());
        Suspect {
            sha: sha.to_owned(),
            title,
            pr,
            lane: trailer("Pons-Lane"),
            change_id: trailer("Pons-Change"),
            health,
        }
    }

    /// Short and free of commit text: the lane, else the PR, else the sha.
    /// Pushes use this (commit titles stay on the host, like intents).
    pub fn short_label(&self) -> String {
        let sha = &self.sha[..self.sha.len().min(8)];
        match (&self.lane, self.pr) {
            (Some(lane), Some(pr)) => format!("{lane} (#{pr})"),
            (Some(lane), None) => lane.clone(),
            (None, Some(pr)) => format!("#{pr}"),
            (None, None) => sha.to_owned(),
        }
    }

    /// For people: the title with the lane or PR.
    pub fn label(&self) -> String {
        let short = self.short_label();
        if self.title.is_empty() {
            short
        } else if self.lane.is_some() {
            format!("{short}: {}", self.title)
        } else {
            self.title.clone()
        }
    }

    /// Whether `target` names this commit: its sha (or a prefix of at
    /// least 7), change id, lane, or `#<pr>`.
    pub fn matches(&self, target: &str) -> bool {
        let t = target.trim();
        if t.is_empty() {
            return false;
        }
        (t.len() >= 7 && self.sha.starts_with(t))
            || self.change_id.as_deref() == Some(t)
            || self
                .change_id
                .as_deref()
                .is_some_and(|c| t.len() >= 8 && c.starts_with(t))
            || self.lane.as_deref() == Some(t)
            || t.strip_prefix('#')
                .and_then(|n| n.parse::<u64>().ok())
                .is_some_and(|n| self.pr == Some(n))
    }
}

/// The likely culprit among `suspects` (newest first): the oldest one whose
/// own checks are red, i.e. the first commit to go red. `certain` when it's
/// the commit right after a known green one, so nothing untested came
/// between.
pub fn culprit(suspects: &[Suspect], found_green: bool) -> Option<(usize, bool)> {
    let idx = suspects.iter().rposition(|s| s.health == Health::Red)?;
    Some((idx, found_green && idx + 1 == suspects.len()))
}

// ---------------------------------------------------------------------------
// Alerts

/// A red trunk, as told to every connected device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrunkAlert {
    /// `<owner/name>@<head sha>`: one per red streak.
    pub id: String,
    /// The repo root on the machine that saw it.
    pub repo: String,
    pub repo_name: String,
    /// `owner/name` on GitHub.
    pub remote: String,
    /// The trunk branch, e.g. `main`.
    pub trunk: String,
    /// The red trunk commit.
    pub head: String,
    pub failed_checks: Vec<String>,
    /// Commits merged since the last green trunk commit, newest first.
    pub suspects: Vec<Suspect>,
    /// The likely culprit's sha (see [`culprit`]).
    #[serde(default)]
    pub culprit: Option<String>,
    /// The culprit is the commit right after a green one.
    #[serde(default)]
    pub certain: bool,
    /// The machine that saw it.
    pub host: String,
    pub at: i64,
    /// Set on a machine that received it from `host` (a paired device).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

impl TrunkAlert {
    pub fn culprit_suspect(&self) -> Option<&Suspect> {
        let sha = self.culprit.as_deref()?;
        self.suspects.iter().find(|s| s.sha == sha)
    }

    /// One paragraph for people (notifications, the chat, the CLI).
    pub fn summary(&self) -> String {
        let checks = if self.failed_checks.is_empty() {
            "checks".to_owned()
        } else {
            self.failed_checks.join(", ")
        };
        let mut text = format!("{checks} failed on {}.", self.trunk);
        if let Some(c) = self.culprit_suspect() {
            text.push_str(&format!(
                " {}: {}.",
                if self.certain {
                    "Culprit"
                } else {
                    "Likely culprit"
                },
                c.label()
            ));
        }
        let others: Vec<String> = self
            .suspects
            .iter()
            .filter(|s| Some(&s.sha) != self.culprit.as_ref())
            .map(Suspect::label)
            .collect();
        if !others.is_empty() {
            text.push_str(&format!(
                " Also merged since the last green: {}.",
                others.join("; ")
            ));
        }
        text
    }

    /// The notification for it. `local`: the repo is registered here (so
    /// a click opens it and its chat can be woken).
    pub fn notification(&self, local: bool) -> Notification {
        let repo_name = match &self.from {
            Some(_) => format!("{} on {}", self.repo_name, self.host),
            None => self.repo_name.clone(),
        };
        let mut body = self.summary();
        if self.culprit.is_some() {
            body.push_str(" The owner can revert it as a new landing: pons trunk revert.");
        }
        Notification {
            completion_id: None,
            kind: NotifyKind::TrunkRed,
            repo: if local {
                self.repo.clone()
            } else {
                String::new()
            },
            repo_name,
            lane: None,
            title: self.title(),
            body,
        }
    }

    /// Names only (checks, branch, lane or PR), no commit text, so phone
    /// pushes can use it: "Trunk is red: test failed on main · likely
    /// rename-foo (#201)".
    pub fn title(&self) -> String {
        let checks = match self.failed_checks.len() {
            0 => "checks".to_owned(),
            1..=3 => self.failed_checks.join(", "),
            n => format!("{n} checks"),
        };
        let mut title = format!("Trunk is red: {checks} failed on {}", self.trunk);
        if let Some(c) = self.culprit_suspect() {
            title.push_str(&format!(
                " · {} {}",
                if self.certain { "culprit" } else { "likely" },
                c.short_label()
            ));
        }
        title
    }
}

/// An agent's proposal to revert a trunk commit (`pons trunk propose-revert`).
/// Only a person reverts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertProposal {
    pub sha: String,
    pub label: String,
    /// Who proposed it (`agent:<name>@<model>`).
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at: i64,
}

/// One repo's trunk watch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoTrunk {
    /// Watched until then (unix seconds); `None`: not watched.
    #[serde(default)]
    pub watch_until: Option<i64>,
    #[serde(default)]
    pub watch_since: Option<i64>,
    /// The trunk commit last looked at.
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub health: Option<Health>,
    #[serde(default)]
    pub failed_checks: Vec<String>,
    #[serde(default)]
    pub last_green: Option<String>,
    /// The open red alert (cleared when trunk is green again).
    #[serde(default)]
    pub alert: Option<TrunkAlert>,
    #[serde(default)]
    pub proposals: Vec<RevertProposal>,
    #[serde(default)]
    pub checked_at: Option<i64>,
    /// Why the last check couldn't finish.
    #[serde(default)]
    pub error: Option<String>,
}

impl RepoTrunk {
    pub fn watching(&self, now: i64) -> bool {
        self.watch_until.is_some_and(|t| t > now)
    }

    /// Whether a red head needs its suspects looked up (no alert yet).
    pub fn needs_suspects(&self, health: Health) -> bool {
        health == Health::Red && self.alert.is_none()
    }
}

/// What [`record`] needs besides the check results.
pub struct Observed<'a> {
    pub head: &'a str,
    pub checks: &'a [TrunkCheck],
    /// Only when [`RepoTrunk::needs_suspects`]; newest first.
    pub suspects: Option<(Vec<Suspect>, bool)>,
    pub repo: &'a str,
    pub repo_name: &'a str,
    pub remote: &'a str,
    pub trunk: &'a str,
    pub host: &'a str,
}

/// Apply one look at trunk to the state. Returns a new alert when trunk
/// just went red (once per red streak); green clears the alert and the
/// proposals and ends the watch.
pub fn record(state: &mut RepoTrunk, seen: Observed<'_>, now: i64) -> Option<TrunkAlert> {
    let h = health(seen.checks);
    state.head = Some(seen.head.to_owned());
    state.health = Some(h);
    state.failed_checks = failed(seen.checks);
    state.checked_at = Some(now);
    state.error = None;
    match h {
        Health::Green => {
            state.last_green = Some(seen.head.to_owned());
            state.alert = None;
            state.proposals.clear();
            state.watch_until = None;
            None
        }
        Health::Red if state.alert.is_none() => {
            let (suspects, found_green) = seen.suspects.unwrap_or_else(|| {
                (
                    vec![Suspect {
                        sha: seen.head.to_owned(),
                        title: String::new(),
                        pr: None,
                        lane: None,
                        change_id: None,
                        health: Health::Red,
                    }],
                    false,
                )
            });
            let picked = culprit(&suspects, found_green);
            let alert = TrunkAlert {
                id: format!("{}@{}", seen.remote, seen.head),
                repo: seen.repo.to_owned(),
                repo_name: seen.repo_name.to_owned(),
                remote: seen.remote.to_owned(),
                trunk: seen.trunk.to_owned(),
                head: seen.head.to_owned(),
                failed_checks: state.failed_checks.clone(),
                culprit: picked.map(|(i, _)| suspects[i].sha.clone()),
                certain: picked.is_some_and(|(_, c)| c),
                suspects,
                host: seen.host.to_owned(),
                at: now,
                from: None,
            };
            state.alert = Some(alert.clone());
            Some(alert)
        }
        Health::Red | Health::Pending => None,
        Health::NoChecks => {
            if state
                .watch_since
                .is_some_and(|since| now - since > NO_CHECKS_GIVE_UP_SECS)
            {
                state.watch_until = None;
            }
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Storage

pub fn state_path() -> PathBuf {
    pons_home().join("trunk.json")
}

pub fn alerts_path() -> PathBuf {
    pons_home().join("trunk-alerts.json")
}

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Written by rename, so a reader never sees half a file.
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// Every repo's trunk state, keyed by root.
pub fn all_states() -> BTreeMap<String, RepoTrunk> {
    read_json(&state_path())
}

/// One repo's trunk state.
pub fn read_state(root: &Path) -> RepoTrunk {
    all_states()
        .remove(&root.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Change one repo's trunk state.
pub fn update_state<R>(root: &Path, f: impl FnOnce(&mut RepoTrunk) -> R) -> Result<R, String> {
    let path = state_path();
    let mut all: BTreeMap<String, RepoTrunk> = read_json(&path);
    let entry = all.entry(root.to_string_lossy().into_owned()).or_default();
    let out = f(entry);
    write_json(&path, &all)?;
    Ok(out)
}

/// Watch `root`'s trunk for the next `secs` seconds (after a merge).
pub fn watch(root: &Path, secs: i64) -> Result<RepoTrunk, String> {
    let now = now();
    update_state(root, |s| {
        s.watch_since = Some(now);
        s.watch_until = Some(now + secs);
        s.clone()
    })
}

/// [`WATCH_SECS`], or `$PONS_TRUNK_WATCH_SECS`.
pub fn watch_secs() -> i64 {
    std::env::var("PONS_TRUNK_WATCH_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(WATCH_SECS)
}

/// Repos whose trunk is being watched now.
pub fn watched(now: i64) -> Vec<String> {
    all_states()
        .into_iter()
        .filter(|(_, s)| s.watching(now))
        .map(|(root, _)| root)
        .collect()
}

/// Every alert raised here or received, oldest first.
pub fn alerts() -> Vec<TrunkAlert> {
    read_json(&alerts_path())
}

/// Add an alert to the inbox. `false` when it was already there.
pub fn add_alert(alert: TrunkAlert) -> Result<bool, String> {
    let path = alerts_path();
    let mut all: Vec<TrunkAlert> = read_json(&path);
    if all.iter().any(|a| a.id == alert.id) {
        return Ok(false);
    }
    all.push(alert);
    if all.len() > MAX_ALERTS {
        let drop = all.len() - MAX_ALERTS;
        all.drain(..drop);
    }
    write_json(&path, &all)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(name: &str, state: CheckState) -> TrunkCheck {
        TrunkCheck {
            name: name.into(),
            state,
            url: None,
        }
    }

    #[test]
    fn parses_check_runs_and_statuses() {
        let runs = json!({"check_runs": [
            {"name": "test", "status": "completed", "conclusion": "failure", "html_url": "https://x/1"},
            {"name": "fmt", "status": "completed", "conclusion": "success"},
            {"name": "old", "status": "completed", "conclusion": "cancelled"},
            {"name": "slow", "status": "in_progress", "conclusion": null},
        ]});
        let status = json!({"statuses": [{"context": "ci/legacy", "state": "error"}]});
        let checks = parse_checks(&runs, &status);
        assert_eq!(
            checks.iter().map(|c| c.state).collect::<Vec<_>>(),
            [
                CheckState::Fail,
                CheckState::Pass,
                CheckState::Skipped,
                CheckState::Pending,
                CheckState::Fail
            ]
        );
        assert_eq!(health(&checks), Health::Red);
        assert_eq!(failed(&checks), ["test", "ci/legacy"]);
        assert_eq!(parse_checks(&Value::Null, &Value::Null), []);
    }

    #[test]
    fn health_rules() {
        assert_eq!(health(&[]), Health::NoChecks);
        assert_eq!(health(&[check("a", CheckState::Skipped)]), Health::NoChecks);
        assert_eq!(
            health(&[
                check("a", CheckState::Pass),
                check("b", CheckState::Pending)
            ]),
            Health::Pending
        );
        assert_eq!(
            health(&[
                check("a", CheckState::Pass),
                check("b", CheckState::Skipped)
            ]),
            Health::Green
        );
    }

    #[test]
    fn suspects_read_trailers_and_pr() {
        let s = Suspect::from_commit(
            "abcdef1234",
            "Rename foo (#201)\n\nBody.\n\nPons-Change: kxyzkxyz\nPons-Lane: rename-foo",
            Health::Red,
        );
        assert_eq!(s.title, "Rename foo (#201)");
        assert_eq!(s.pr, Some(201));
        assert_eq!(s.lane.as_deref(), Some("rename-foo"));
        assert_eq!(s.change_id.as_deref(), Some("kxyzkxyz"));
        assert_eq!(s.short_label(), "rename-foo (#201)");
        assert!(s.matches("#201"));
        assert!(s.matches("rename-foo"));
        assert!(s.matches("abcdef1"));
        assert!(s.matches("kxyzkxyz"));
        assert!(!s.matches("abc"));
        let plain = Suspect::from_commit("0123456789", "Fix it", Health::Pending);
        assert_eq!(plain.short_label(), "01234567");
        assert_eq!(plain.label(), "Fix it");
    }

    fn suspect(sha: &str, h: Health) -> Suspect {
        Suspect::from_commit(sha, &format!("{sha} title"), h)
    }

    #[test]
    fn culprit_is_the_first_to_go_red() {
        // Newest first: c (red), b (red), a (untested).
        let list = vec![
            suspect("c", Health::Red),
            suspect("b", Health::Red),
            suspect("a", Health::NoChecks),
        ];
        assert_eq!(culprit(&list, true), Some((1, false)));
        let list = vec![suspect("c", Health::Red), suspect("b", Health::Red)];
        assert_eq!(culprit(&list, true), Some((1, true)));
        assert_eq!(culprit(&list, false), Some((1, false)));
        assert_eq!(culprit(&[suspect("x", Health::Pending)], true), None);
    }

    fn observe<'a>(
        head: &'a str,
        checks: &'a [TrunkCheck],
        suspects: Option<(Vec<Suspect>, bool)>,
    ) -> Observed<'a> {
        Observed {
            head,
            checks,
            suspects,
            repo: "/r",
            repo_name: "r",
            remote: "o/r",
            trunk: "main",
            host: "mini",
        }
    }

    #[test]
    fn one_alert_per_red_streak() {
        let mut s = RepoTrunk {
            watch_until: Some(1_000),
            watch_since: Some(0),
            ..Default::default()
        };
        let green = [check("ci", CheckState::Pass)];
        let red = [check("ci", CheckState::Fail)];
        let pending = [check("ci", CheckState::Pending)];

        assert!(record(&mut s, observe("g", &pending, None), 1).is_none());
        assert!(s.watching(1));
        assert!(record(&mut s, observe("g", &green, None), 2).is_none());
        assert_eq!(s.last_green.as_deref(), Some("g"));
        assert!(!s.watching(2), "green ends the watch");

        s.watch_until = Some(1_000);
        assert!(s.needs_suspects(Health::Red));
        let alert = record(
            &mut s,
            observe(
                "h2",
                &red,
                Some((
                    vec![suspect("h2", Health::Red), suspect("h1", Health::Red)],
                    true,
                )),
            ),
            3,
        )
        .expect("went red");
        assert_eq!(alert.id, "o/r@h2");
        assert_eq!(alert.culprit.as_deref(), Some("h1"));
        assert!(alert.certain);
        assert_eq!(alert.failed_checks, ["ci"]);
        assert!(
            alert
                .summary()
                .starts_with("ci failed on main. Culprit: h1 title."),
            "{}",
            alert.summary()
        );
        let n = alert.notification(true);
        assert_eq!(n.kind, NotifyKind::TrunkRed);
        assert_eq!(n.repo, "/r");
        assert_eq!(n.title, "Trunk is red: ci failed on main · culprit h1");
        assert!(n.body.contains("pons trunk revert"));

        // Still red, a newer commit: no new alert.
        assert!(!s.needs_suspects(Health::Red));
        assert!(record(&mut s, observe("h3", &red, None), 4).is_none());
        assert!(s.watching(4));

        // Green again clears it.
        s.proposals.push(RevertProposal {
            sha: "h1".into(),
            label: "h1".into(),
            by: "agent:x".into(),
            reason: None,
            at: 4,
        });
        record(&mut s, observe("h4", &green, None), 5);
        assert!(s.alert.is_none() && s.proposals.is_empty());

        // A received alert names the host and isn't local.
        let mut got = alert.clone();
        got.from = Some("mini".into());
        let n = got.notification(false);
        assert_eq!(n.repo, "");
        assert_eq!(n.repo_name, "r on mini");
    }

    #[test]
    fn no_checks_gives_up() {
        let mut s = RepoTrunk {
            watch_until: Some(100_000),
            watch_since: Some(0),
            ..Default::default()
        };
        record(&mut s, observe("h", &[], None), 60);
        assert!(s.watching(60));
        record(&mut s, observe("h", &[], None), NO_CHECKS_GIVE_UP_SECS + 1);
        assert!(!s.watching(NO_CHECKS_GIVE_UP_SECS + 1));
    }

    #[test]
    fn red_without_suspects_blames_head() {
        let mut s = RepoTrunk::default();
        let red = [check("ci", CheckState::Fail)];
        let alert = record(&mut s, observe("h", &red, None), 1).unwrap();
        assert_eq!(alert.culprit.as_deref(), Some("h"));
        assert!(!alert.certain);
    }
}
