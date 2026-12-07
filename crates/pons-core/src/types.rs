use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Who made a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    /// e.g. "aron", "claude", "codex".
    pub name: String,
    /// The model behind an agent, e.g. "claude-opus-5-5". None for humans.
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    Human,
    Agent,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::Human => "human",
            ActorKind::Agent => "agent",
        }
    }
}

impl FromStr for ActorKind {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "human" => Ok(ActorKind::Human),
            "agent" => Ok(ActorKind::Agent),
            other => Err(ParseError(format!(
                "unknown actor kind {other:?} (expected \"human\" or \"agent\")"
            ))),
        }
    }
}

impl Actor {
    pub fn human(name: impl Into<String>) -> Self {
        Self {
            kind: ActorKind::Human,
            name: name.into(),
            model: None,
        }
    }

    pub fn agent(name: impl Into<String>, model: Option<String>) -> Self {
        Self {
            kind: ActorKind::Agent,
            name: name.into(),
            model,
        }
    }
}

/// Formats as `kind:name` or `kind:name@model`, e.g. `agent:claude@claude-opus-5-5`.
impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.name)?;
        if let Some(model) = &self.model {
            write!(f, "@{model}")?;
        }
        Ok(())
    }
}

/// Parses `kind:name` or `kind:name@model`.
impl FromStr for Actor {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (kind, rest) = s
            .split_once(':')
            .ok_or_else(|| ParseError(format!("actor {s:?} must look like kind:name[@model]")))?;
        let kind: ActorKind = kind.parse()?;
        // Humans have no model, so a human's whole name is the rest: an
        // email (`human:alice@example.com`, a Cloudflare Access identity).
        let (name, model) = match rest.split_once('@') {
            _ if kind == ActorKind::Human => (rest, None),
            Some((name, model)) if !model.is_empty() => (name, Some(model.to_owned())),
            Some((name, _)) => (name, None),
            None => (rest, None),
        };
        if name.is_empty() || name.starts_with('@') {
            return Err(ParseError(format!("actor {s:?} has an empty name")));
        }
        Ok(Actor {
            kind,
            name: name.to_owned(),
            model,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ParseError(pub String);

/// Where a change came from, beyond the author line git records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub actor: Actor,
    /// A link or id for the conversation that produced the change, e.g. a
    /// T3 Code thread URL.
    pub thread: Option<String>,
}

/// Lifecycle of a lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaneStatus {
    /// Being worked on.
    Open,
    /// Its change is on trunk. The lane may keep going with a new change.
    Landed,
    /// Removed without landing.
    Abandoned,
}

impl LaneStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            LaneStatus::Open => "open",
            LaneStatus::Landed => "landed",
            LaneStatus::Abandoned => "abandoned",
        }
    }
}

impl FromStr for LaneStatus {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(LaneStatus::Open),
            "landed" => Ok(LaneStatus::Landed),
            "abandoned" => Ok(LaneStatus::Abandoned),
            other => Err(ParseError(format!("unknown lane status {other:?}"))),
        }
    }
}

/// A lane: an isolated workspace where one actor works on one change at a time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lane {
    pub name: String,
    /// Absolute path of the lane's working copy.
    pub path: String,
    /// The change currently being worked on in this lane.
    pub change_id: String,
    pub intent: String,
    pub provenance: Provenance,
    pub status: LaneStatus,
    /// Unix seconds.
    pub created_at: i64,
}

/// A record that a change reached trunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landing {
    pub change_id: String,
    pub lane: String,
    /// The commit that was put on trunk (jj commit id == git commit SHA).
    pub commit_id: String,
    pub intent: String,
    pub provenance: Provenance,
    /// Unix seconds.
    pub landed_at: i64,
}

/// Outcome of one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Fail,
    /// The check couldn't run or give a verdict (timeout, missing tool, no verdict line).
    Error,
}

impl CheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckStatus::Pass => "pass",
            CheckStatus::Fail => "fail",
            CheckStatus::Error => "error",
        }
    }
}

impl FromStr for CheckStatus {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pass" => Ok(CheckStatus::Pass),
            "fail" => Ok(CheckStatus::Fail),
            "error" => Ok(CheckStatus::Error),
            other => Err(ParseError(format!("unknown check status {other:?}"))),
        }
    }
}

/// The result of running one check against one exact change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub lane: String,
    pub change_id: String,
    /// The commit that was tested.
    pub commit_id: String,
    /// Tree and parent of the tested commit. A landing is covered by a check
    /// only if both still match, so editing the lane or moving trunk
    /// invalidates old results.
    pub tree_id: String,
    pub parent_id: String,
    pub name: String,
    /// "command" or "agent".
    pub kind: String,
    pub status: CheckStatus,
    /// One-line summary (an agent's verdict summary, or the exit status).
    pub summary: String,
    /// The end of the check's output.
    pub output: String,
    /// Who ran it, e.g. `command` or `agent:claude`.
    pub tester: String,
    pub duration_ms: u64,
    /// Unix seconds.
    pub created_at: i64,
}

/// The conversation link from the environment: `$PONS_THREAD`, else the
/// T3 Code thread this process runs in (`$T3CODE_THREAD_ID`).
pub fn thread_from_env() -> Option<String> {
    if let Ok(thread) = std::env::var("PONS_THREAD")
        && !thread.trim().is_empty()
    {
        return Some(thread);
    }
    match std::env::var("T3CODE_THREAD_ID") {
        Ok(id) if !id.trim().is_empty() => Some(format!("t3code:thread/{id}")),
        _ => None,
    }
}

/// Lane names become directory names and jj workspace names, so keep them
/// boring: ASCII letters, digits, `-`, `_` and `.`, not starting with `.`.
pub fn validate_lane_name(name: &str) -> Result<(), ParseError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name != "default"
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok && !pons_platform::paths::usable_name(name) {
        return Err(ParseError(format!(
            "Windows can't have a folder named {name:?}; pick another lane name"
        )));
    }
    if ok {
        Ok(())
    } else {
        Err(ParseError(format!(
            "invalid lane name {name:?}: use 1-64 of [A-Za-z0-9._-], not starting with '.', and not \"default\""
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_round_trips() {
        for s in [
            "human:aron",
            "human:alice@example.com",
            "agent:claude",
            "agent:claude@claude-opus-5-5",
        ] {
            let actor: Actor = s.parse().unwrap();
            assert_eq!(actor.to_string(), s);
        }
        // A human's name may be an email; humans never have a model.
        let alice: Actor = "human:alice@example.com".parse().unwrap();
        assert_eq!(alice.name, "alice@example.com");
        assert_eq!(alice.model, None);
    }

    #[test]
    fn actor_rejects_bad_input() {
        for s in ["claude", "robot:x", "agent:", "human:", "human:@x"] {
            assert!(s.parse::<Actor>().is_err(), "{s} should be rejected");
        }
    }

    #[test]
    fn lane_names() {
        for ok in ["fix-auth", "agent_1", "a.b"] {
            validate_lane_name(ok).unwrap();
        }
        for bad in ["", ".hidden", "has space", "a/b", "default"] {
            assert!(
                validate_lane_name(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }
}
