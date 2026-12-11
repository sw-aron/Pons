//! Secret requests (L120): an agent asks the owner for a secret by name and
//! reason; the owner fills it into a masked field on a card in the chat;
//! the value goes straight into the OS keychain and never into the chat.
//! Modelled on T3 Code's `request_secret` (see SPEC › Secret requests).
//!
//! - **Asking** ([`ask`], `pons_secret_ask`): a chat (a repo's main chat or
//!   General) or a lane agent asks. The chat gets a `secret_request` entry,
//!   which the apps show as a card; the request lives in Pons's
//!   `secret-requests.json`, not in the turn, so the card outlives it. Open
//!   requests expire after [`OPEN_FOR_MS`].
//! - **Filling in** ([`fill`]): only a person (the owner; remotely the
//!   `secrets` role), never a run. The request is claimed under the store's
//!   lock and the value goes to the keychain through the broker
//!   ([`broker::store_pasted`]) in the same step, under an account of its
//!   own. The record keeps the name, reason, scope, expiry and status, never
//!   the value; so do the replies, events and the message that tells the
//!   agent. A message typed in the chat is never a secret.
//! - **Using it** ([`take`]): only in one command that names it, through
//!   `pons secret run --secret NAME` or `pons_secret_run` with
//!   `secrets: [NAME]`, which capture that command's output and replace the
//!   value with `[secret:NAME]` (see [`crate::secrets`]). Never injected when
//!   an agent starts, never handed out as a value or a file.
//! - **Limits**: who may use it ([`SecretScope`]: this chat, this lane, or
//!   the project) and how long it lasts ([`Lasts`]: one use, an hour, a day,
//!   or until deleted). The owner deletes it from the card or with
//!   `pons secret delete`. Spent, expired and deleted secrets leave the
//!   keychain at once; a failed delete is kept and retried until the
//!   keychain confirms it ([`sweep`]), and so is a fill whose keychain
//!   write failed (it may have been written anyway).
//! - **Lanes closing** ([`lane_closing`], [`lane_closed`]): before a lane
//!   lands or is removed, that it's closing goes in an append-only record
//!   (no record, no close); until the close or its failure is recorded
//!   too, the lane's requests and secrets can't be used. Its failure is
//!   recorded only once the repos say nothing happened (the caller checks;
//!   see `pons_engine::PonsRepo::lane_fate`). The close is
//!   recorded there and in the store, under its lock, and revokes the lane's
//!   requests and lane-scoped secrets. Asking, filling and using check the
//!   lane is still open, and [`tidy`] (every change, and ponsd's sweep
//!   every minute) revokes whatever a close missed, from that record or
//!   the lane's archived agent chat.
//!
//! What this doesn't do: a command given the secret gets the real value, so
//! an agent could still read it on purpose (the sandbox doesn't change
//! that). Scopes go by the run's environment (`$PONS_CHAT`, `$PONS_LANE`),
//! which keeps a secret out of other chats' commands but isn't a wall
//! against an agent set on getting it.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use pons_core::broker::{self, Injection, SecretValue};
use serde::{Deserialize, Serialize};

use super::shell::Target;
use super::{ChatEntryKind, now_ms};

/// How long a request waits for the owner.
pub const OPEN_FOR_MS: i64 = 24 * 3600 * 1000;
/// Open requests one chat may have.
pub const MAX_OPEN: usize = 10;
/// A reason, at most (characters, one line).
pub const REASON_MAX: usize = 300;
/// Closed records kept (the latest), across chats.
const KEEP_CLOSED: usize = 200;
/// Records a chat's status shows: the open and saved ones, then the latest
/// closed ones up to this many in all.
const SHOWN: usize = 30;

/// Who may use a saved secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretScope {
    /// The chat that asked: a repo's main chat or General.
    Chat,
    /// The lane whose agent asked: its agents' commands.
    Lane,
    /// Every chat and lane agent of the repo.
    Project,
}

impl SecretScope {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "chat" | "this-chat" | "this_chat" => Ok(Self::Chat),
            "lane" | "this-lane" | "this_lane" => Ok(Self::Lane),
            "project" | "repo" => Ok(Self::Project),
            other => Err(format!(
                "unknown scope {other:?}: use chat, lane (a lane agent's) or project"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Lane => "lane",
            Self::Project => "project",
        }
    }
}

/// How long a saved secret lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lasts {
    /// One command, then it's deleted (or after a day, unused).
    Once,
    Hour,
    Day,
    /// Until the owner deletes it.
    UntilDeleted,
}

impl Lasts {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "once" | "one-use" | "one_use" | "1" => Ok(Self::Once),
            "hour" | "1h" => Ok(Self::Hour),
            "day" | "24h" | "1d" => Ok(Self::Day),
            "until_deleted" | "until-deleted" | "forever" | "never" => Ok(Self::UntilDeleted),
            other => Err(format!(
                "unknown expiry {other:?}: use once, 1h, 24h or until-deleted"
            )),
        }
    }

    /// When a secret saved at `now` expires (`None`: never by itself).
    fn expires_at(self, now: i64) -> Option<i64> {
        match self {
            Self::Once | Self::Day => Some(now + 24 * 3600 * 1000),
            Self::Hour => Some(now + 3600 * 1000),
            Self::UntilDeleted => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::UntilDeleted => "until_deleted",
        }
    }
}

/// Where a request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Waiting for the owner.
    Open,
    /// The owner saved it; commands that name it may use it.
    Saved,
    /// The owner said no.
    Declined,
    /// Nobody answered in time (or its lane closed).
    Expired,
    /// It was saved and is gone now: used, expired, deleted or replaced.
    Gone,
}

/// A request for a secret and, once saved, the secret's record. Never holds
/// a value. `name` and `reason` are an agent's words: clients show them as
/// plain text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretRequest {
    /// Counts up across this computer's chats.
    pub id: u64,
    /// The environment variable it's used as.
    pub name: String,
    /// Why the agent needs it (one line).
    pub reason: String,
    /// The chat's repo root (or General's workspace).
    pub repo: String,
    /// The lane whose agent chat asked; none: the main chat or General.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// Who may use it: what the agent suggested while open, what the owner
    /// chose once saved.
    pub scope: SecretScope,
    pub status: RequestStatus,
    /// Who asked, e.g. `agent:main-chat`.
    pub asked_by: String,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Open: when the request expires. Saved: when the secret does (`None`:
    /// until deleted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// When it was saved, declined or expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    /// The person who saved or declined it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lasts: Option<Lasts>,
    /// Commands it went into.
    #[serde(default)]
    pub uses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    /// Gone: `used`, `expired`, `deleted`, `replaced`, `lane closed` or
    /// `missing` (the keychain lost it). Expired: `lane closed` when its
    /// lane closed before anyone answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_at: Option<i64>,
    /// Set while a value of it may still be in the keychain and deleting it
    /// failed (it's tried again): a fixed text, never the value, a keychain
    /// account or the keychain's own error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The keychain account holding the value (only in the store). On an
    /// open request, a fill that didn't finish: deleted by [`tidy`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    /// Accounts that may still hold a value and must leave the keychain:
    /// every one is kept until a delete is confirmed (only in the store).
    #[serde(
        default,
        alias = "pending_delete",
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pending_deletes: Vec<String>,
}

/// `pending_deletes`, also as the single account early builds kept.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<OneOrMany>::deserialize(d)? {
        None => Vec::new(),
        Some(OneOrMany::One(account)) => vec![account],
        Some(OneOrMany::Many(accounts)) => accounts,
    })
}

/// What a record's `error` says while a delete is outstanding. The cards
/// put it after "Deleting it from the keychain failed; Pons tries again."
const CLEANUP_ERROR: &str = "The keychain didn't confirm the delete.";

impl SecretRequest {
    /// As replies and status show it: no keychain account names.
    fn shown(&self) -> Self {
        Self {
            account: None,
            pending_deletes: Vec::new(),
            ..self.clone()
        }
    }

    /// Delete every outstanding account now; keep the ones whose delete
    /// fails, to try again.
    fn retry_deletes(&mut self) {
        self.pending_deletes
            .retain(|account| broker::delete_pasted(account).is_err());
        self.error = (!self.pending_deletes.is_empty()).then(|| CLEANUP_ERROR.to_owned());
    }

    /// Its value (if any) is to leave the keychain: out of `account`, onto
    /// the outstanding deletes (not tried yet).
    fn give_up_account(&mut self) {
        if let Some(account) = self.account.take()
            && !self.pending_deletes.contains(&account)
        {
            self.pending_deletes.push(account);
        }
    }

    fn in_chat(&self, root: &Path, lane: Option<&str>) -> bool {
        same_path(&self.repo, root) && self.lane.as_deref() == lane
    }

    /// Whether a command run for `caller` may use it.
    fn usable_by(&self, caller: &Caller) -> bool {
        if self.status != RequestStatus::Saved {
            return false;
        }
        match caller {
            Caller::Chat(root) => {
                same_path(&self.repo, root)
                    && match self.scope {
                        SecretScope::Chat => self.lane.is_none(),
                        SecretScope::Lane => false,
                        SecretScope::Project => true,
                    }
            }
            Caller::Lane(root, lane) => {
                same_path(&self.repo, root)
                    && match self.scope {
                        SecretScope::Chat | SecretScope::Lane => {
                            self.lane.as_deref() == Some(lane.as_str())
                        }
                        SecretScope::Project => true,
                    }
            }
            Caller::Person(Some(root)) => {
                same_path(&self.repo, root) && self.scope == SecretScope::Project
            }
            Caller::Person(None) => false,
        }
    }

    /// Where it may be used, in words.
    pub fn place(&self) -> String {
        match (self.scope, self.lane.as_deref()) {
            (SecretScope::Project, _) => "every chat and agent of this project".into(),
            (_, Some(lane)) => format!("the agents in lane {lane}"),
            (_, None) => "this chat".into(),
        }
    }

    /// How long it lasts, in words.
    pub fn lasts_text(&self) -> String {
        match self.lasts {
            Some(Lasts::Once) => "one command, then it's deleted".into(),
            Some(Lasts::Hour) => "deleted after an hour".into(),
            Some(Lasts::Day) => "deleted after 24 hours".into(),
            Some(Lasts::UntilDeleted) => "kept until the owner deletes it".into(),
            None => String::new(),
        }
    }
}

/// `pons secret ask`: the request, and what the agent does next.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretAsked {
    pub request: SecretRequest,
    /// It was already asked for and still open: no new card.
    pub already_open: bool,
    /// What happens next, for the agent.
    pub next: String,
}

/// `pons secret fill`, `decline`, `delete`: the record as it is now, and the
/// message that told the agent, if one was sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretAnswered {
    pub request: SecretRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<u64>,
}

/// Who a command runs for, as [`take`] matches it against scopes.
#[derive(Debug, Clone, PartialEq)]
pub enum Caller {
    /// A repo's main chat, or General (its workspace).
    Chat(PathBuf),
    /// A lane's agent (or a command it runs).
    Lane(PathBuf, String),
    /// Not a run: a person in a terminal, in this repo if any.
    Person(Option<PathBuf>),
}

impl Caller {
    /// The run in this process's environment (see
    /// [`super::approvals::RunContext`]), else a person in `cwd`'s repo.
    pub fn from_env(cwd: &Path) -> Self {
        use super::approvals::RunContext;
        match RunContext::from_env(cwd) {
            Some(RunContext::Chat { root }) => Self::Chat(root),
            Some(RunContext::Agent { root, lane }) => Self::Lane(root, lane),
            None if super::approvals::in_run() => Self::Person(None),
            None => Self::Person(pons_engine::find_root(cwd).ok()),
        }
    }
}

fn same_path(stored: &str, path: &Path) -> bool {
    let canon = |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    Path::new(stored) == path || canon(Path::new(stored)) == canon(path)
}

// ---------- the store: `~/.pons/secret-requests.json` ----------

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    last_id: u64,
    #[serde(default)]
    requests: Vec<SecretRequest>,
    /// Lanes that landed or were removed, latest last: what [`lane_life`]
    /// goes by, alongside the lanes' archived agent chats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    closed_lanes: Vec<ClosedLane>,
    /// Every lane closure known, read with the store: its own and the
    /// durable record's ([`closures_path`]).
    #[serde(skip)]
    closures: Closures,
}

/// The lane closures [`lane_life`] goes by: the store's `closed_lanes`
/// and the append-only record next to it, which nothing rewrites or
/// resets (not the store's trimming, not an agent chat being replaced or
/// rebuilt), so a closed lane's old requests can't come back.
#[derive(Debug, Clone, Default)]
struct Closures {
    all: Vec<ClosedLane>,
    /// Lanes the durable record has as closing ([`lane_closing`]) with no
    /// close or cancel after: the close may have happened without being
    /// recorded, so they're [`LaneLife::Unknown`], never open.
    closing: Vec<ClosedLane>,
    /// The durable record couldn't be read: a lane not known closed is
    /// [`LaneLife::Unknown`], never open.
    unreadable: bool,
}

impl Closures {
    fn closed_since(&self, repo: &str, lane: &str, since: i64) -> bool {
        closed_since(&self.all, repo, lane, since)
    }

    fn closing(&self, repo: &str, lane: &str) -> bool {
        is_closing(&self.closing, repo, lane)
    }
}

fn is_closing(closing: &[ClosedLane], repo: &str, lane: &str) -> bool {
    closing
        .iter()
        .any(|c| c.lane == lane && same_path(&c.repo, Path::new(repo)))
}

/// A lane that closed (landed or was removed) at `at`: every request made
/// in it before then is closed with it. A lane made again later under the
/// same name is a new lane, with requests of its own.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClosedLane {
    repo: String,
    lane: String,
    at: i64,
    /// In the durable record only: the lane is about to land or be removed
    /// ([`lane_closing`]). Until a close at or after `at` (or a cancel of
    /// it) is recorded, the lane is neither open nor known closed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
    /// In the durable record only: the landing or removal recorded as
    /// pending at `at` failed, and the lane stayed open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
    /// On a pending close: the lane's change when it began, which the
    /// facts that settle it go by (see `pons_engine::PonsRepo::lane_fate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change: Option<String>,
}

impl ClosedLane {
    fn new(repo: &str, lane: &str, at: i64) -> Self {
        ClosedLane {
            repo: repo.to_owned(),
            lane: lane.to_owned(),
            at,
            pending: false,
            cancelled: false,
            change: None,
        }
    }
}

/// Closed lanes kept in the store (the latest). Every close is also in
/// the durable record, which keeps them all.
const KEEP_CLOSED_LANES: usize = 500;

/// Whether a lane is open, as far as secret requests go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaneLife {
    Open,
    /// Landed or removed, or its agent chat is gone.
    Closed,
    /// Its agent chat couldn't be read: not usable, not revoked either.
    Unknown,
}

/// Whether `closed` records `lane` of `repo` closing at or after `since`.
fn closed_since(closed: &[ClosedLane], repo: &str, lane: &str, since: i64) -> bool {
    closed
        .iter()
        .any(|c| c.lane == lane && c.at >= since && same_path(&c.repo, Path::new(repo)))
}

/// Whether the lane a request made at `since` was made in is still open:
/// not recorded closed since (in the store or the durable record), its
/// agent chat there and not archived, and not made before a close that
/// chat carries over from an archived one. `since: None` asks about the
/// lane as it is now (its chat's start).
fn lane_life(closed: &Closures, repo: &str, lane: &str, since: Option<i64>) -> LaneLife {
    if let Some(since) = since
        && closed.closed_since(repo, lane, since)
    {
        return LaneLife::Closed;
    }
    if closed.unreadable || closed.closing(repo, lane) {
        return LaneLife::Unknown;
    }
    match crate::agent_chat::chat_life(Path::new(repo), lane) {
        Err(_) => LaneLife::Unknown,
        Ok(None) => LaneLife::Closed,
        Ok(Some(chat)) if chat.archived => LaneLife::Closed,
        // Made before a close the lane's chat carries: the closed lane's,
        // even if the store has no record of the close.
        Ok(Some(chat))
            if since.is_some_and(|since| chat.closed_before.is_some_and(|b| since < b)) =>
        {
            LaneLife::Closed
        }
        Ok(Some(chat)) => {
            if closed.closed_since(repo, lane, since.unwrap_or(chat.created_at)) {
                LaneLife::Closed
            } else {
                LaneLife::Open
            }
        }
    }
}

/// Whether `r` should be revoked because its lane closed: an open request
/// of a lane, or a secret saved for a lane's agents (the project's stay).
fn lane_has_closed(closed: &Closures, r: &SecretRequest) -> bool {
    let Some(lane) = r.lane.as_deref() else {
        return false;
    };
    let revocable = r.status == RequestStatus::Open
        || r.status == RequestStatus::Saved && r.scope != SecretScope::Project;
    revocable && lane_life(closed, &r.repo, lane, Some(r.created_at)) == LaneLife::Closed
}

/// Revoke `r` for its lane closing: an open request expires, a lane's
/// secret goes out of use (its value onto the deletes, not tried yet).
fn close_for_lane(r: &mut SecretRequest, now: i64) {
    match r.status {
        RequestStatus::Open => {
            r.status = RequestStatus::Expired;
            r.closed_at = Some(now);
            r.gone_reason = Some("lane closed".into());
            r.give_up_account();
        }
        RequestStatus::Saved if r.scope != SecretScope::Project => {
            mark_gone(r, "lane closed", now);
        }
        _ => {}
    }
}

fn store_path() -> PathBuf {
    pons_core::registry::pons_home().join("secret-requests.json")
}

fn read_store() -> Result<Store, String> {
    let path = store_path();
    let mut store: Store = match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| format!("reading {}: {e}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let durable = read_closures();
    let unreadable = durable.is_err();
    let durable = durable.unwrap_or_default();
    store.closures = Closures {
        unreadable,
        all: store
            .closed_lanes
            .iter()
            .cloned()
            .chain(durable.closed)
            .collect(),
        closing: durable.closing,
    };
    Ok(store)
}

/// The durable record of lane closures (L120): one JSON line per close,
/// only ever appended to, written when the lane lands or is removed. Kept
/// apart from the store and the lanes' agent chats, which are rewritten,
/// trimmed and rebuilt; nothing resets it.
fn closures_path() -> PathBuf {
    pons_core::registry::pons_home().join("secret-lane-closures.jsonl")
}

/// What the durable record says: the lanes that closed, and those still
/// closing (a pending close with no close or cancel after it).
#[derive(Debug, Default)]
struct Journal {
    closed: Vec<ClosedLane>,
    closing: Vec<ClosedLane>,
}

/// Every close in the durable record. An error when it can't be read or a
/// line can't be made out (a close whose lane isn't known): lanes not
/// known closed are then not taken for open.
fn read_closures() -> Result<Journal, String> {
    let path = closures_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Journal::default()),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let lines = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|e| format!("reading {}: {e}", path.display())))
        .collect::<Result<Vec<ClosedLane>, String>>()?;
    Ok(journal(lines))
}

/// Sort the record's lines: a pending close is settled by a close of its
/// lane at or after it (the lane closed) or a cancel of it (it stayed
/// open); one not settled is still closing.
fn journal(lines: Vec<ClosedLane>) -> Journal {
    use std::collections::{HashMap, HashSet};
    let mut last_close: HashMap<(&str, &str), i64> = HashMap::new();
    let mut cancelled = HashSet::new();
    for l in &lines {
        let key = (l.repo.as_str(), l.lane.as_str());
        if l.cancelled {
            cancelled.insert((key, l.at));
        } else if !l.pending {
            let last = last_close.entry(key).or_insert(l.at);
            *last = (*last).max(l.at);
        }
    }
    let mut journal = Journal::default();
    for l in &lines {
        let key = (l.repo.as_str(), l.lane.as_str());
        if l.pending {
            let settled = cancelled.contains(&(key, l.at))
                || last_close.get(&key).is_some_and(|&at| at >= l.at);
            if !settled {
                journal.closing.push(l.clone());
            }
        } else if !l.cancelled {
            journal.closed.push(l.clone());
        }
    }
    journal
}

/// Add a close to the durable record. The line starts on a line of its
/// own, so an earlier write cut short can't swallow it.
fn record_closure(closed: &ClosedLane) -> Result<(), String> {
    use std::io::Write;
    let path = closures_path();
    let line = serde_json::to_string(closed).map_err(|e| e.to_string())?;
    let mut file = pons_platform::private::append(&path)
        .map_err(|e| format!("opening {}: {e}", path.display()))?;
    file.write_all(format!("\n{line}\n").as_bytes())
        .and_then(|()| file.sync_data())
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

impl Store {
    fn save(&self) -> Result<(), String> {
        let path = store_path();
        let tmp = path.with_extension(format!("json.{}", std::process::id()));
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        pons_platform::private::write(&tmp, text)
            .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("saving {}: {e}", path.display()))
    }

    fn get(&mut self, id: u64) -> Option<&mut SecretRequest> {
        self.requests.iter_mut().find(|r| r.id == id)
    }
}

/// Change the store under its lock: expired and spent secrets are tidied
/// first, and the store is saved, even when `f` fails: what `tidy` and `f`
/// did to the keychain (a delete, a revocation) must be on record either
/// way. So `f` only changes the store for things that have happened, never
/// to undo on an error.
fn with_store<T>(f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    locked(|| {
        let mut store = read_store()?;
        tidy(&mut store, now_ms());
        let out = f(&mut store);
        let saved = store.save();
        let out = out?;
        saved?;
        Ok(out)
    })
}

/// Run `f` under the secret requests' lock, which asking, filling, using
/// and closing a lane all take.
fn locked<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let home = pons_core::registry::pons_home();
    let hint = |e: std::io::Error| {
        format!(
            "Pons can't change its secret requests ({e}){}",
            if e.kind() == std::io::ErrorKind::PermissionDenied
                || e.raw_os_error() == Some(30)
                || e.raw_os_error() == Some(1)
            {
                "; in the sandbox, use the pons_secret_run tool (or pons_secret_ask) instead of the pons command"
            } else {
                ""
            }
        )
    };
    std::fs::create_dir_all(&home).map_err(hint)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("secret-requests.lock"))
        .map_err(hint)?;
    lock.lock()
        .map_err(|e| format!("locking secret requests: {e}"))?;
    let out = f();
    drop(lock);
    out
}

/// Take a saved secret out of use; its value is to leave the keychain (not
/// tried yet: see [`retire`]).
fn mark_gone(r: &mut SecretRequest, reason: &str, now: i64) {
    r.status = RequestStatus::Gone;
    r.gone_reason = Some(reason.to_owned());
    r.gone_at = Some(now);
    r.give_up_account();
}

/// Take a saved secret out of use and delete its value now. A failed delete
/// is kept to try again; the secret is out of use either way.
fn retire(r: &mut SecretRequest, reason: &str, now: i64) {
    mark_gone(r, reason, now);
    r.retry_deletes();
}

/// What time does: open requests expire, saved secrets past their time are
/// deleted, requests and lane secrets of lanes that closed are revoked,
/// fills that didn't finish are taken back, failed deletes are tried again,
/// and old closed records are dropped.
fn tidy(store: &mut Store, now: i64) {
    let Store {
        requests,
        closed_lanes,
        closures,
        ..
    } = store;
    for r in requests.iter_mut() {
        if lane_has_closed(closures, r) {
            close_for_lane(r, now);
        }
        match r.status {
            RequestStatus::Open => {
                // A fill that stopped between the keychain and the record.
                r.give_up_account();
                if r.expires_at.is_some_and(|at| at <= now) {
                    r.status = RequestStatus::Expired;
                    r.closed_at = r.expires_at;
                }
            }
            RequestStatus::Saved if r.expires_at.is_some_and(|at| at <= now) => {
                mark_gone(r, "expired", now);
            }
            _ => {}
        }
        if !r.pending_deletes.is_empty() {
            r.retry_deletes();
        }
    }
    if closed_lanes.len() > KEEP_CLOSED_LANES {
        closed_lanes.drain(..closed_lanes.len() - KEEP_CLOSED_LANES);
    }
    let kept = |r: &SecretRequest| {
        matches!(r.status, RequestStatus::Open | RequestStatus::Saved)
            || !r.pending_deletes.is_empty()
    };
    let closed = store.requests.iter().filter(|r| !kept(r)).count();
    if closed > KEEP_CLOSED {
        let mut drop = closed - KEEP_CLOSED;
        store.requests.retain(|r| {
            if drop > 0 && !kept(r) {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

/// Delete what's due (expired secrets, failed deletes, the secrets of lanes
/// that closed). ponsd calls this every minute; every change to the store
/// does it too.
pub fn sweep() -> Result<(), String> {
    let store = read_store()?;
    let now = now_ms();
    let due = |r: &SecretRequest| {
        !r.pending_deletes.is_empty()
            || r.account.is_some() && r.status == RequestStatus::Open
            || matches!(r.status, RequestStatus::Open | RequestStatus::Saved)
                && r.expires_at.is_some_and(|at| at <= now)
            || lane_has_closed(&store.closures, r)
    };
    // Only reads, when nothing is due.
    if !store.requests.iter().any(due) {
        return Ok(());
    }
    with_store(|_| Ok(()))
}

// ---------- text ----------

/// Characters that don't show or that change how the text around them
/// does. A card shows an agent's words to the owner: they can't hide
/// anything or turn it around.
fn unseen(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}'
        | '\u{E0000}'..='\u{E007F}')
}

/// One line, no control or invisible characters, at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| !unseen(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut out = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > max {
        out = out.chars().take(max.saturating_sub(1)).collect::<String>() + "…";
    }
    out
}

/// Names that would change how the command runs, rather than give it a
/// secret.
const RESERVED: &[&str] = &[
    "PATH",
    "HOME",
    "SHELL",
    "USER",
    "LOGNAME",
    "PWD",
    "OLDPWD",
    "IFS",
    "ENV",
    "BASH_ENV",
    "TMPDIR",
    "TERM",
    "LANG",
    "CDPATH",
    "PS4",
    "PROMPT_COMMAND",
    "NODE_OPTIONS",
];
const RESERVED_PREFIXES: &[&str] = &["PONS_", "LD_", "DYLD_", "LC_", "GIT_"];

/// A request's name: an environment variable name that doesn't change how
/// commands run.
pub fn check_name(name: &str) -> Result<(), String> {
    broker::check_name(name)?;
    let upper = name.to_ascii_uppercase();
    if RESERVED.contains(&upper.as_str()) || RESERVED_PREFIXES.iter().any(|p| upper.starts_with(p))
    {
        return Err(format!(
            "{name} changes how commands run; ask for the secret under another name, such as API_TOKEN"
        ));
    }
    Ok(())
}

fn local_user() -> String {
    pons_core::Actor::human(pons_platform::user_name()).to_string()
}

/// Filling in, declining and deleting are a person's.
fn person(by: Option<&str>, what: &str) -> Result<String, String> {
    let by = by
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(local_user);
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only the owner {what} (not {by}); an agent asks with pons_secret_ask and the owner answers on the card"
        ));
    }
    Ok(by)
}

/// The scopes a chat may give: General only its own chat; a main chat
/// itself or the project; a lane's agent its lane or the project.
fn check_scope(repo: &Path, lane: Option<&str>, scope: SecretScope) -> Result<SecretScope, String> {
    let general = super::general::is_general(repo);
    match (scope, lane) {
        (SecretScope::Project, _) if general => Err(
            "General isn't a project: a secret it asks for is for General only (scope chat)".into(),
        ),
        (SecretScope::Project, _) => Ok(SecretScope::Project),
        (SecretScope::Chat | SecretScope::Lane, Some(_)) => Ok(SecretScope::Lane),
        (SecretScope::Lane, None) => {
            Err("this chat isn't a lane's: give it to this chat or the project".into())
        }
        (SecretScope::Chat, None) => Ok(SecretScope::Chat),
    }
}

fn default_scope(lane: Option<&str>) -> SecretScope {
    if lane.is_some() {
        SecretScope::Lane
    } else {
        SecretScope::Chat
    }
}

/// How the agent uses a saved secret.
fn how_to_use(name: &str) -> String {
    format!(
        "Use it only by name, in one command at a time: pons_secret_run with secrets: [\"{name}\"] (it's ${name} in that \
command's environment), or in a shell `pons secret run --secret {name} -- sh -c '… \"${name}\" …'` (single quotes, so your \
shell doesn't expand it; in the sandbox only pons_secret_run works). The output comes back with the value replaced by \
[secret:{name}]. You never need the value itself: don't print, save or send it anywhere else."
    )
}

fn closed_error(r: &SecretRequest) -> String {
    match r.status {
        RequestStatus::Open => format!("secret request #{} is still open", r.id),
        RequestStatus::Saved => format!("secret request #{} was already saved", r.id),
        RequestStatus::Declined => format!("secret request #{} was declined", r.id),
        RequestStatus::Expired => {
            format!("secret request #{} expired; the agent can ask again", r.id)
        }
        RequestStatus::Gone => format!(
            "the secret from request #{} is gone ({})",
            r.id,
            r.gone_reason.as_deref().unwrap_or("deleted")
        ),
    }
}

// ---------- asking ----------

/// Ask the owner for a secret: a `secret_request` entry in the chat (a card
/// in the apps) and an open request. Asking again for a name that's still
/// asked for in this chat returns that request.
pub fn ask(
    target: &Target,
    name: &str,
    reason: &str,
    scope: Option<SecretScope>,
    by: Option<&str>,
) -> Result<SecretAsked, String> {
    let name = name.trim();
    check_name(name)?;
    let reason = one_line(reason, REASON_MAX);
    if reason.is_empty() {
        return Err("say why you need it (reason): the owner reads it on the card".into());
    }
    let root = target.root();
    let lane = target.lane();
    let scope = check_scope(root, lane, scope.unwrap_or_else(|| default_scope(lane)))?;
    if let Target::Lane(root, lane) = target
        && !crate::agent_chat::has_chat(root, lane)
    {
        return Err(format!("lane {lane:?} has no agent chat to ask in"));
    }
    let repo = root.to_string_lossy().into_owned();
    let asked_by = by
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .or_else(super::approvals::run_actor)
        .unwrap_or_else(local_user);
    let (request, already_open) = with_store(|store| {
        // Under the store's lock, which closing a lane takes too: a lane
        // that closed (or is closing) gets no new requests.
        if let Some(lane) = lane {
            match lane_life(&store.closures, &repo, lane, None) {
                LaneLife::Open => {}
                LaneLife::Closed => {
                    return Err(format!(
                        "lane {lane} has closed (landed or removed): it can't ask for secrets"
                    ));
                }
                LaneLife::Unknown => {
                    return Err(format!(
                        "Pons can't tell lane {lane} is still open (its agent chat or record of closes couldn't be read, or its landing or removal isn't settled); try again"
                    ));
                }
            }
        }
        if let Some(open) = store
            .requests
            .iter()
            .find(|r| r.status == RequestStatus::Open && r.name == name && r.in_chat(root, lane))
        {
            return Ok((open.clone(), true));
        }
        let open = store
            .requests
            .iter()
            .filter(|r| r.status == RequestStatus::Open && r.in_chat(root, lane))
            .count();
        if open >= MAX_OPEN {
            return Err(format!(
                "{open} secret requests already wait for the owner in this chat; wait for them to be answered"
            ));
        }
        store.last_id += 1;
        let now = now_ms();
        let request = SecretRequest {
            id: store.last_id,
            name: name.to_owned(),
            reason: reason.clone(),
            repo: repo.clone(),
            lane: lane.map(str::to_owned),
            scope,
            status: RequestStatus::Open,
            asked_by: asked_by.clone(),
            created_at: now,
            expires_at: Some(now + OPEN_FOR_MS),
            closed_at: None,
            closed_by: None,
            lasts: None,
            uses: 0,
            last_used_at: None,
            gone_reason: None,
            gone_at: None,
            error: None,
            account: None,
            pending_deletes: Vec::new(),
        };
        store.requests.push(request.clone());
        Ok((request, false))
    })?;
    if !already_open {
        let card = ChatEntryKind::SecretRequest {
            id: request.id,
            name: request.name.clone(),
            reason: request.reason.clone(),
            scope: request.scope,
            asked_by: request.asked_by.clone(),
        };
        let pushed = match target {
            // Not into a lane chat archived meanwhile.
            Target::Lane(root, lane) => crate::agent_chat::push_open(root, lane, card).map(|_| ()),
            Target::Main(_) => target
                .update(|chat, _| Ok(chat.push_entry(card)))
                .map(|_| ()),
        };
        if let Err(e) = pushed {
            let id = request.id;
            let _ = with_store(|store| {
                store.requests.retain(|r| r.id != id);
                Ok(())
            });
            return Err(e);
        }
    }
    let next = format!(
        "The owner sees a card for {name} (request #{}) and fills it into a masked field; the value goes into this computer's \
keychain, never into the chat or your context. Don't ask them to paste or type it in the chat. You get a message when they \
save it or decline; meanwhile carry on with other work or end your turn. {}",
        request.id,
        how_to_use(name)
    );
    Ok(SecretAsked {
        request: request.shown(),
        already_open,
        next,
    })
}

// ---------- answering (the owner's) ----------

fn find_in<'a>(
    store: &'a mut Store,
    root: &Path,
    id: u64,
) -> Result<&'a mut SecretRequest, String> {
    store
        .get(id)
        .filter(|r| same_path(&r.repo, root))
        .ok_or_else(|| format!("no secret request #{id} in this chat's project"))
}

/// Save the secret a request asks for, as a person: the value goes to the
/// keychain and the request is closed in one step under the store's lock
/// (one that was declined, expired or saved meanwhile is refused). The
/// agent is told, by name only.
pub fn fill(
    root: &Path,
    id: u64,
    value: &SecretValue,
    scope: Option<SecretScope>,
    lasts: Option<Lasts>,
    by: Option<&str>,
) -> Result<SecretAnswered, String> {
    let by = person(by, "fills in secrets")?;
    if let Some(problem) = value.problem() {
        return Err(problem);
    }
    let request = with_store(|store| {
        let now = now_ms();
        let closures = store.closures.clone();
        let r = find_in(store, root, id)?;
        if r.status != RequestStatus::Open {
            return Err(closed_error(r));
        }
        // `tidy` closed it if its lane is known to have closed; one closing
        // now waits for this lock and revokes what's saved here.
        if let Some(lane) = r.lane.clone() {
            match lane_life(&closures, &r.repo, &lane, Some(r.created_at)) {
                LaneLife::Open => {}
                LaneLife::Closed => {
                    close_for_lane(r, now);
                    return Err(format!(
                        "lane {lane} has closed (landed or removed): request #{id} closed with it"
                    ));
                }
                LaneLife::Unknown => {
                    return Err(format!(
                        "Pons can't tell lane {lane} is still open (its agent chat or record of closes couldn't be read, or its landing or removal isn't settled); nothing was saved, try again"
                    ));
                }
            }
        }
        let scope = check_scope(
            Path::new(&r.repo),
            r.lane.as_deref(),
            scope.unwrap_or(r.scope),
        )?;
        let lasts = lasts.unwrap_or(Lasts::Day);
        let account = broker::pasted_account(id)?;
        // What's about to be in the keychain, written down first: a fill
        // that stops halfway is taken back by `tidy`.
        r.account = Some(account.clone());
        store.save()?;
        if let Err(e) = broker::store_pasted(&account, value) {
            // A failed write may have been written anyway: it's deleted, or
            // kept to delete until the keychain confirms it, and never used.
            // The request stays open, so the owner can try again.
            let r = store.get(id).expect("found above");
            r.give_up_account();
            r.retry_deletes();
            // Saved on the way out; if that fails, the record on disk still
            // names the account (as `account`), so `tidy` deletes it later.
            return Err(e.replace(&account, "the secret"));
        }
        let (repo, lane, name) = {
            let r = store.get(id).expect("found above");
            (r.repo.clone(), r.lane.clone(), r.name.clone())
        };
        // A secret of the same name for the same place is replaced.
        for other in &mut store.requests {
            if other.id != id
                && other.status == RequestStatus::Saved
                && other.name == name
                && other.repo == repo
                && other.scope == scope
                && (scope == SecretScope::Project || other.lane == lane)
            {
                retire(other, "replaced", now);
            }
        }
        let r = store.get(id).expect("found above");
        let asked = r.clone();
        r.status = RequestStatus::Saved;
        r.scope = scope;
        r.lasts = Some(lasts);
        r.expires_at = lasts.expires_at(now);
        r.closed_at = Some(now);
        r.closed_by = Some(by.clone());
        let saved = r.clone();
        if let Err(e) = store.save() {
            // Not on record as saved: still open, its value deleted (or
            // kept to delete). `with_store` tries saving that once more; if
            // it can't, the record on disk still names the account.
            let r = store.get(id).expect("found above");
            *r = asked;
            r.give_up_account();
            r.retry_deletes();
            return Err(e);
        }
        Ok(saved)
    })?;
    let text = format!(
        "The owner saved the secret {} you asked for (request #{}): {}; {}. {}",
        request.name,
        request.id,
        request.place(),
        request.lasts_text(),
        how_to_use(&request.name)
    );
    let told = tell(&request, &text, &by);
    Ok(SecretAnswered {
        request: request.shown(),
        told,
    })
}

/// Turn a request down, as a person. The agent is told.
pub fn decline(root: &Path, id: u64, by: Option<&str>) -> Result<SecretAnswered, String> {
    let by = person(by, "declines secret requests")?;
    let request = with_store(|store| {
        let r = find_in(store, root, id)?;
        if r.status != RequestStatus::Open {
            return Err(closed_error(r));
        }
        r.status = RequestStatus::Declined;
        r.closed_at = Some(now_ms());
        r.closed_by = Some(by.clone());
        Ok(r.clone())
    })?;
    let text = format!(
        "The owner declined your request for the secret {} (request #{}). Don't ask them to type it in the chat; carry on \
without it, or ask what they'd like instead.",
        request.name, request.id
    );
    let told = tell(&request, &text, &by);
    Ok(SecretAnswered {
        request: request.shown(),
        told,
    })
}

/// Delete a saved secret, as a person: no command gets it from now on and
/// its value leaves the keychain. Deleting one that's already gone is fine.
pub fn delete(root: &Path, id: u64, by: Option<&str>) -> Result<SecretAnswered, String> {
    let by = person(by, "deletes saved secrets")?;
    let request = with_store(|store| {
        let r = find_in(store, root, id)?;
        match r.status {
            RequestStatus::Saved => {
                retire(r, "deleted", now_ms());
                r.closed_by = Some(by.clone());
            }
            RequestStatus::Open => {
                return Err(format!(
                    "secret request #{id} is still open: decline it instead"
                ));
            }
            _ => {}
        }
        Ok(r.clone())
    })?;
    Ok(SecretAnswered {
        request: request.shown(),
        told: None,
    })
}

/// The owner's answer, for the agent: a Pons event in a main chat or
/// General, a message in a lane chat (when its agent takes them). `None`
/// when it couldn't be queued; the card says what happened either way.
fn tell(r: &SecretRequest, text: &str, by: &str) -> Option<u64> {
    let root = Path::new(&r.repo);
    match &r.lane {
        None => super::send(
            root,
            &super::ChatSendOptions {
                text: text.to_owned(),
                from: Some(by.to_owned()),
                event: Some(SECRET_SOURCE.to_owned()),
                ..Default::default()
            },
        )
        .ok()
        .map(|sent| sent.id),
        Some(lane) => crate::agent_chat::queue_note(root, lane, text, by)
            .ok()
            .flatten(),
    }
}

/// The `source` of the Pons events that tell a chat about its requests.
pub const SECRET_SOURCE: &str = "secret";

// ---------- reading ----------

/// A chat's requests for its status and cards: open and saved ones, then
/// the latest closed ones, oldest first. Only reads.
pub fn for_chat(root: &Path, lane: Option<&str>) -> Vec<SecretRequest> {
    let Ok(store) = read_store() else {
        return Vec::new();
    };
    let now = now_ms();
    let mut mine: Vec<SecretRequest> = store
        .requests
        .iter()
        .filter(|r| r.in_chat(root, lane))
        .map(|r| {
            let mut r = r.shown();
            // What `tidy` will make of it.
            if matches!(r.status, RequestStatus::Open | RequestStatus::Saved)
                && r.expires_at.is_some_and(|at| at <= now)
            {
                if r.status == RequestStatus::Open {
                    r.status = RequestStatus::Expired;
                } else {
                    r.status = RequestStatus::Gone;
                    r.gone_reason = Some("expired".into());
                }
            }
            r
        })
        .collect();
    let live = |r: &SecretRequest| matches!(r.status, RequestStatus::Open | RequestStatus::Saved);
    let room = SHOWN.saturating_sub(mine.iter().filter(|r| live(r)).count());
    let closed = mine.iter().filter(|r| !live(r)).count();
    let mut skip = closed.saturating_sub(room);
    mine.retain(|r| {
        if skip > 0 && !live(r) {
            skip -= 1;
            false
        } else {
            true
        }
    });
    mine
}

/// The open requests of a chat.
pub fn open_in(root: &Path, lane: Option<&str>) -> Vec<SecretRequest> {
    for_chat(root, lane)
        .into_iter()
        .filter(|r| r.status == RequestStatus::Open)
        .collect()
}

/// Every open request on this computer, in every chat (lanes' too), oldest
/// first: what waits for the owner in General ([`super::waiting`]). Only
/// reads; one expired by time is left out, as [`tidy`] will close it.
pub fn open_all() -> Vec<SecretRequest> {
    let Ok(store) = read_store() else {
        return Vec::new();
    };
    let now = now_ms();
    store
        .requests
        .iter()
        .filter(|r| r.status == RequestStatus::Open && !r.expires_at.is_some_and(|at| at <= now))
        .map(SecretRequest::shown)
        .collect()
}

impl SecretRequest {
    /// Whether it was asked in a chat of the project at `root` (its main
    /// chat or a lane's agent), or in General when `root` is its workspace.
    pub fn is_for(&self, root: &Path) -> bool {
        same_path(&self.repo, root)
    }
}

/// One request by id (to find which chat it's in). Only reads.
pub fn find(id: u64) -> Option<SecretRequest> {
    read_store()
        .ok()?
        .requests
        .iter()
        .find(|r| r.id == id)
        .map(SecretRequest::shown)
}

/// The chat a run asks in, from its environment (see
/// [`super::approvals::RunContext`]): its repo (or General's workspace)
/// and lane. `None` outside runs.
pub fn run_chat(cwd: &Path) -> Option<(PathBuf, Option<String>)> {
    use super::approvals::RunContext;
    match RunContext::from_env(cwd)? {
        RunContext::Chat { root } => Some((root, None)),
        RunContext::Agent { root, lane } => Some((root, Some(lane))),
    }
}

/// The chat `pons secret ask` (and `pons_secret_ask`) asks in: `lane`'s
/// agent chat in this repo, else the run it's in, else General when `cwd`
/// is its workspace, else `cwd`'s repo's main chat.
pub fn ask_target(cwd: &Path, lane: Option<String>) -> Result<(PathBuf, Option<String>), String> {
    let lane = lane.filter(|l| !l.trim().is_empty());
    let run = run_chat(cwd);
    if let Some(lane) = lane {
        let root = match run {
            Some((root, _)) => root,
            None => pons_engine::find_root(cwd).map_err(|e| e.to_string())?,
        };
        return Ok((root, Some(lane)));
    }
    if let Some(chat) = run {
        return Ok(chat);
    }
    match super::general::resolve(cwd) {
        Some(general) => Ok((general, None)),
        None => Ok((
            pons_engine::find_root(cwd).map_err(|e| e.to_string())?,
            None,
        )),
    }
}

/// Every request of a repo (all its chats), for `pons secret requests`.
pub fn for_repo(root: &Path) -> Vec<SecretRequest> {
    read_store()
        .map(|s| {
            s.requests
                .iter()
                .filter(|r| same_path(&r.repo, root))
                .map(SecretRequest::shown)
                .collect()
        })
        .unwrap_or_default()
}

// ---------- using ----------

/// A chat-saved secret going into a command: its value (in an
/// [`Injection`], which also scrubs the command's output) and what was used.
pub struct Taken {
    pub injection: Injection,
    /// `NAME (#id)` for each.
    pub used: Vec<String>,
}

/// Take the chat-saved secrets `names` for one command run for `caller`:
/// each must have been saved for a place `caller` is in, and not be spent
/// or expired. A one-use secret is spent here (its value leaves the
/// keychain; the command still gets it). Errors never hold a value.
pub fn take(caller: &Caller, names: &[String]) -> Result<Taken, String> {
    if names.is_empty() {
        return Ok(Taken {
            injection: Injection::default(),
            used: Vec::new(),
        });
    }
    for name in names {
        broker::check_name(name)?;
    }
    with_store(|store| {
        let now = now_ms();
        // A lane's secret only while the lane it was saved in is open
        // (`tidy` has just revoked those whose lanes are known closed).
        let lane_open = |r: &SecretRequest| match (r.scope, r.lane.as_deref()) {
            (SecretScope::Project, _) | (_, None) => true,
            (_, Some(lane)) => {
                lane_life(&store.closures, &r.repo, lane, Some(r.created_at)) == LaneLife::Open
            }
        };
        // Every name first, so a missing one spends nothing.
        let mut picked = Vec::new();
        for name in names {
            // The narrowest place first (this chat or lane, then the
            // project), then the newest.
            let pick = store
                .requests
                .iter()
                .enumerate()
                .filter(|(_, r)| &r.name == name && r.usable_by(caller) && lane_open(r))
                .max_by_key(|(_, r)| (r.scope != SecretScope::Project, r.id))
                .map(|(i, _)| i);
            let Some(i) = pick else {
                return Err(format!(
                    "no secret named {name} is saved for this chat: ask the owner for it with pons_secret_ask (or `pons secret ask`), then wait for them to save it"
                ));
            };
            if !picked.contains(&i) {
                picked.push(i);
            }
        }
        let mut injection = Injection::default();
        let mut used = Vec::new();
        for i in picked {
            let r = &mut store.requests[i];
            let name = r.name.clone();
            let name = &name;
            let Some(account) = r.account.clone() else {
                retire(r, "missing", now);
                return Err(format!(
                    "{name}'s value is gone from the keychain; ask the owner again"
                ));
            };
            // The keychain's own error isn't passed on: it could name the
            // account, or worse.
            let loaded = broker::load_pasted(&account, name).map_err(|_| {
                format!("Pons couldn't read {name} from the keychain; try again, or ask the owner to save it again")
            })?;
            let Some(loaded) = loaded else {
                retire(r, "missing", now);
                return Err(format!(
                    "{name}'s value is gone from the keychain; ask the owner again"
                ));
            };
            injection.extend(loaded);
            r.uses += 1;
            r.last_used_at = Some(now);
            used.push(format!("{name} (#{})", r.id));
            if r.lasts == Some(Lasts::Once) {
                retire(r, "used", now);
            }
        }
        Ok(Taken { injection, used })
    })
}

/// A lane is about to land or be removed: recorded as closing in the
/// durable record first, with the lane's change `change`, so the close can
/// never happen without a record of it. Until [`lane_closed`] records the
/// close (or [`lane_close_failed`] the lane staying open), the lane's
/// requests and secrets can't be asked, filled or used, and aren't revoked
/// either. An error means nothing was recorded: the caller doesn't land or
/// remove the lane. Returns the time to hand to [`lane_close_failed`].
pub fn lane_closing(root: &Path, lane: &str, change: &str) -> Result<i64, String> {
    let at = now_ms();
    let closing = ClosedLane {
        pending: true,
        change: Some(change.to_owned()),
        ..ClosedLane::new(&root.to_string_lossy(), lane, at)
    };
    locked(|| record_closure(&closing)).map_err(|e| {
        format!(
            "Pons couldn't record that lane {lane} is closing, so it was left as it was \
             (its secret requests must be closed with it): {e}"
        )
    })?;
    Ok(at)
}

/// A close of a lane recorded as pending ([`lane_closing`]) and not
/// settled yet.
#[derive(Debug, Clone)]
pub struct PendingClose {
    pub at: i64,
    /// The lane's change when it began (none if an earlier build recorded it).
    pub change: Option<String>,
}

/// `lane`'s closes still pending in the durable record: neither a close
/// nor a cancel recorded since.
pub fn pending_closes(root: &Path, lane: &str) -> Result<Vec<PendingClose>, String> {
    Ok(read_closures()?
        .closing
        .into_iter()
        .filter(|c| c.lane == lane && same_path(&c.repo, root))
        .map(|c| PendingClose {
            at: c.at,
            change: c.change,
        })
        .collect())
}

/// The landing or removal [`lane_closing`] recorded at `at` didn't happen:
/// the lane is open again. Only once the facts say so (the lane is still
/// there and its change on trunk neither in jj nor in git), never because
/// of which error it ended with. An error leaves its secrets unusable
/// (closing) until the close is settled.
pub fn lane_close_failed(root: &Path, lane: &str, at: i64) -> Result<(), String> {
    let cancel = ClosedLane {
        cancelled: true,
        ..ClosedLane::new(&root.to_string_lossy(), lane, at)
    };
    locked(|| record_closure(&cancel))
}

/// A lane landed or was removed: recorded, under the store's lock, so no
/// request or fill gets in after: first in the durable record of closes
/// ([`closures_path`]), which the store, a rebuilt agent chat or a replaced
/// one can't undo, then in the store. Its open requests expire and the
/// secrets saved for its agents are deleted (the project's stay). A delete
/// that fails is kept and retried. An error means a record couldn't be
/// written: [`tidy`] revokes them later from the other record or the
/// lane's archived agent chat.
pub fn lane_closed(root: &Path, lane: &str) -> Result<(), String> {
    let repo = root.to_string_lossy().into_owned();
    let mine = |r: &SecretRequest| r.lane.as_deref() == Some(lane) && same_path(&r.repo, root);
    let live = |r: &SecretRequest| {
        mine(r)
            && (r.status == RequestStatus::Open
                || r.status == RequestStatus::Saved && r.scope != SecretScope::Project)
    };
    let chat = crate::agent_chat::chat_life(root, lane);
    // Recorded already for the lane's current chat (a chat opened in a
    // closed lane archives it again), or no chat: nothing can ask in it (a
    // chat made later is a new lane's).
    let recorded = |closed: &[ClosedLane]| match &chat {
        Ok(Some(c)) => closed_since(closed, &repo, lane, c.created_at),
        Ok(None) => true,
        Err(_) => false,
    };
    let durable = locked(|| {
        let has_live = read_store().map_or(true, |s| s.requests.iter().any(live));
        match read_closures() {
            Ok(j) if recorded(&j.closed) && !has_live && !is_closing(&j.closing, &repo, lane) => {
                Ok(())
            }
            _ => record_closure(&ClosedLane::new(&repo, lane, now_ms())),
        }
    });
    let store = read_store()?;
    if recorded(&store.closed_lanes) && !store.requests.iter().any(live) {
        return durable;
    }
    with_store(|store| {
        let now = now_ms();
        if !recorded(&store.closed_lanes) || store.requests.iter().any(live) {
            store.closed_lanes.push(ClosedLane::new(&repo, lane, now));
        }
        for r in store.requests.iter_mut().filter(|r| mine(r)) {
            close_for_lane(r, now);
            if !r.pending_deletes.is_empty() {
                r.retry_deletes();
            }
        }
        Ok(())
    })?;
    durable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_change_how_commands_run_are_refused() {
        assert!(check_name("STRIPE_KEY").is_ok());
        for bad in [
            "PATH",
            "path",
            "PONS_HOME",
            "LD_PRELOAD",
            "DYLD_X",
            "GIT_DIR",
            "1X",
            "A-B",
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reasons_are_one_visible_line() {
        assert_eq!(
            one_line("deploy\nto \u{202E}prod\u{200B}", 50),
            "deploy to prod"
        );
        assert_eq!(one_line(&"x".repeat(10), 5).chars().count(), 5);
    }

    #[test]
    fn scopes_fit_the_chat() {
        let repo = Path::new("/r");
        assert_eq!(
            check_scope(repo, None, SecretScope::Chat),
            Ok(SecretScope::Chat)
        );
        assert!(check_scope(repo, None, SecretScope::Lane).is_err());
        assert_eq!(
            check_scope(repo, Some("l"), SecretScope::Chat),
            Ok(SecretScope::Lane)
        );
        assert_eq!(
            check_scope(repo, Some("l"), SecretScope::Project),
            Ok(SecretScope::Project)
        );
    }

    fn saved(scope: SecretScope, lane: Option<&str>) -> SecretRequest {
        SecretRequest {
            id: 1,
            name: "K".into(),
            reason: "r".into(),
            repo: "/r".into(),
            lane: lane.map(str::to_owned),
            scope,
            status: RequestStatus::Saved,
            asked_by: "agent:x".into(),
            created_at: 0,
            expires_at: None,
            closed_at: None,
            closed_by: None,
            lasts: Some(Lasts::Day),
            uses: 0,
            last_used_at: None,
            gone_reason: None,
            gone_at: None,
            error: None,
            account: Some("pasted:1-x".into()),
            pending_deletes: Vec::new(),
        }
    }

    #[test]
    fn a_secret_goes_only_to_the_places_it_was_saved_for() {
        let main = Caller::Chat("/r".into());
        let other_repo = Caller::Chat("/other".into());
        let lane = Caller::Lane("/r".into(), "l".into());
        let other_lane = Caller::Lane("/r".into(), "m".into());
        let person = Caller::Person(Some("/r".into()));
        let nowhere = Caller::Person(None);

        let chat = saved(SecretScope::Chat, None);
        assert!(chat.usable_by(&main));
        for c in [&other_repo, &lane, &other_lane, &person, &nowhere] {
            assert!(!chat.usable_by(c), "{c:?}");
        }
        let in_lane = saved(SecretScope::Lane, Some("l"));
        assert!(in_lane.usable_by(&lane));
        for c in [&main, &other_repo, &other_lane, &person, &nowhere] {
            assert!(!in_lane.usable_by(c), "{c:?}");
        }
        let project = saved(SecretScope::Project, Some("l"));
        for c in [&main, &lane, &other_lane, &person] {
            assert!(project.usable_by(c), "{c:?}");
        }
        assert!(!project.usable_by(&other_repo));
        assert!(!project.usable_by(&nowhere));
        let mut gone = saved(SecretScope::Project, None);
        gone.status = RequestStatus::Gone;
        assert!(!gone.usable_by(&main));
    }

    #[test]
    fn replies_name_no_keychain_account() {
        let shown = serde_json::to_string(&saved(SecretScope::Chat, None).shown()).unwrap();
        assert!(!shown.contains("pasted:"), "{shown}");
    }

    #[test]
    fn every_outstanding_delete_is_kept() {
        let mut r = saved(SecretScope::Chat, None);
        r.pending_deletes = vec!["pasted:1-a".into()];
        r.give_up_account();
        assert_eq!(r.pending_deletes, ["pasted:1-a", "pasted:1-x"]);
        assert_eq!(r.account, None);
        // Records from early builds kept one account.
        let mut doc = serde_json::to_value(&r).unwrap();
        doc.as_object_mut().unwrap().remove("pending_deletes");
        doc["pending_delete"] = "pasted:1-old".into();
        let old: SecretRequest = serde_json::from_value(doc).unwrap();
        assert_eq!(old.pending_deletes, ["pasted:1-old"]);
    }

    #[test]
    fn a_closed_lane_covers_the_requests_made_before_it_closed() {
        let closed = vec![ClosedLane::new("/r", "l", 100)];
        assert!(closed_since(&closed, "/r", "l", 50));
        assert!(closed_since(&closed, "/r", "l", 100));
        // A lane made again later under the same name is a new lane.
        assert!(!closed_since(&closed, "/r", "l", 101));
        assert!(!closed_since(&closed, "/r", "m", 50));
        assert!(!closed_since(&closed, "/other", "l", 50));
        let closed = Closures {
            all: closed,
            closing: Vec::new(),
            unreadable: false,
        };
        let mut r = saved(SecretScope::Lane, Some("l"));
        r.created_at = 50;
        assert!(lane_has_closed(&closed, &r));
        r.scope = SecretScope::Project;
        assert!(!lane_has_closed(&closed, &r), "the project's stay");
    }

    #[test]
    fn a_pending_close_is_settled_only_by_a_close_or_its_cancel() {
        let pending = |lane: &str, at| ClosedLane {
            pending: true,
            ..ClosedLane::new("/r", lane, at)
        };
        let cancel = |lane: &str, at| ClosedLane {
            cancelled: true,
            ..ClosedLane::new("/r", lane, at)
        };
        let j = journal(vec![
            ClosedLane::new("/r", "old", 10),
            // Closed after: settled, and the close covers it.
            pending("a", 100),
            ClosedLane::new("/r", "a", 101),
            // Its landing failed: open again, no close.
            pending("b", 100),
            cancel("b", 100),
            // Nothing after (both writes of the close failed): closing.
            pending("c", 100),
            // A cancel of another attempt, or an older close, doesn't settle it.
            pending("d", 100),
            cancel("d", 90),
            ClosedLane::new("/r", "d", 99),
        ]);
        let lanes = |v: &[ClosedLane]| v.iter().map(|c| c.lane.clone()).collect::<Vec<_>>();
        assert_eq!(lanes(&j.closed), ["old", "a", "d"]);
        assert_eq!(lanes(&j.closing), ["c", "d"]);
        let closures = Closures {
            all: j.closed,
            closing: j.closing,
            unreadable: false,
        };
        // Closing: neither usable nor revoked, whatever its chat says.
        assert_eq!(lane_life(&closures, "/r", "c", Some(50)), LaneLife::Unknown);
        assert_eq!(lane_life(&closures, "/r", "c", None), LaneLife::Unknown);
        let mut r = saved(SecretScope::Lane, Some("c"));
        r.repo = "/r".into();
        r.created_at = 50;
        assert!(!lane_has_closed(&closures, &r));
        // A request from before the settled close is closed.
        assert_eq!(lane_life(&closures, "/r", "a", Some(50)), LaneLife::Closed);
        // Written lines carry no flags they don't need.
        assert_eq!(
            serde_json::to_string(&ClosedLane::new("/r", "l", 1)).unwrap(),
            r#"{"repo":"/r","lane":"l","at":1}"#
        );
    }

    #[test]
    fn people_answer_agents_dont() {
        assert!(person(Some("agent:main-chat"), "fills in secrets").is_err());
        assert_eq!(person(Some("human:ann"), "x").unwrap(), "human:ann");
    }
}
