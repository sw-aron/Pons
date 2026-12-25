//! Lane agents as chats (#67): each lane agent Pons starts gets a transcript
//! like the main chat's, and people (or the main chat) can send it follow-up
//! messages that resume its Claude Code session in the same lane.
//!
//! - **A chat per lane agent.** `pons agent start` starts a new chat for the
//!   lane (an older one, from a lane of the same name, moves to
//!   `history/`); a fixer started in the lane joins it as a new session.
//!   Storage is `~/.pons/agents/chats/<lane key>/`: `chat.json`
//!   ([`AgentChatState`]), `transcript.jsonl` (the main chat's
//!   [`ChatEntry`] lines, `seq` cursor and all), `lock`, `runner.lock`.
//! - **Turns are agent runs.** The first turn is the run `pons agent start`
//!   made; each follow-up is a new run (kind `followup`) through the same
//!   spawn path, with `--resume <session>` and the message as the prompt. So
//!   `pons agent list|log|stop`, cost records and the `agent_finished`
//!   notification all work for follow-ups unchanged. Claude Code's session
//!   id is known from the start: Pons passes `--session-id` to new runs.
//! - **The transcript is read from the runs' raw logs** (the same
//!   stream-json parser as the main chat) by whoever looks: `send`, `log`
//!   and `status` bring it up to date before answering, and a detached
//!   `pons agent worker <lane>` does while messages wait for a running turn.
//! - **Queue.** Messages sent while a turn runs are queued; when it ends,
//!   everything queued runs as one follow-up turn.
//! - **Agent queue (#80).** Agents queued in the lane (`pons agent start
//!   --queue`) start when the lane is idle: no run going and no follow-up
//!   messages waiting, so follow-ups for the current step run first. The
//!   same worker and every look at the chat move the queue along (see
//!   `agent_queue`); each queued step joins this chat as a new session.
//! - **Lifetime follows the lane.** When the lane lands or is removed the
//!   chat is archived: read-only, queued messages dropped, further messages
//!   refused. A running turn still finishes into the transcript.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_core::broker::Injection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::{self, AgentRun, SpawnSpec};
use crate::chat::{self, ChatEntry, ChatEntryKind, QueuedMessage, StreamParser};
use crate::{Request, decode, dispatch};

/// The longest an agent chat log request waits.
pub const AGENT_CHAT_MAX_WAIT_MS: u64 = 30_000;
const POLL: Duration = Duration::from_millis(250);
/// [`AgentRun::kind`] of a follow-up turn.
pub const FOLLOWUP_KIND: &str = "followup";

/// One turn: an agent run in the lane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentTurn {
    pub turn: u64,
    pub run_id: String,
    /// `task`, `fix` or `followup`.
    pub kind: String,
    /// Unix milliseconds.
    pub started_at: i64,
    /// The `seq`s of the messages this turn answers.
    #[serde(default)]
    pub messages: Vec<u64>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub resumed: bool,
    /// Lines of the run's raw log already in the transcript.
    #[serde(default)]
    pub lines_done: u64,
    /// Bytes of the raw log read so far (to skip unchanged logs).
    #[serde(default)]
    pub bytes_seen: u64,
    #[serde(default)]
    pub ended: bool,
}

/// Why and when a chat was archived.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentChatArchived {
    /// Unix milliseconds.
    pub at: i64,
    /// `landed` or `removed`.
    pub reason: String,
}

/// `chat.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentChatState {
    pub repo: String,
    pub lane: String,
    /// "claude" or "codex".
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub model: Option<String>,
    /// `--effort` for follow-ups, when a person picked one (#104).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The Claude Code session follow-ups resume (the latest run's).
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub turns: Vec<AgentTurn>,
    #[serde(default)]
    pub queue: Vec<QueuedMessage>,
    /// Estimated API-equivalent cost of the finished turns.
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub total_tokens: u64,
    /// Unix milliseconds.
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub archived: Option<AgentChatArchived>,
    /// Unix milliseconds: a lane of this name closed (landed or was
    /// removed) before this chat replaced its archived one, so requests made
    /// in the lane before then are that closed lane's (L120). Carried over
    /// each time the chat is replaced. A second mark only: a chat rebuilt
    /// after it couldn't be read has none, so secret requests go by the
    /// close record that nothing resets (`secret-lane-closures.jsonl`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_before: Option<i64>,
}

impl AgentChatState {
    fn running_turn(&self) -> Option<&AgentTurn> {
        self.turns.last().filter(|t| !t.ended)
    }
}

/// `pons agent chat-log`'s status: shaped like the main chat's
/// [`ChatStatus`](crate::ChatStatus) where they overlap, so clients can
/// show either.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentChatStatus {
    #[serde(default)]
    pub progress: Vec<crate::progress::Progress>,
    pub repo: String,
    pub lane: String,
    pub agent: String,
    pub model: Option<String>,
    /// The effort follow-ups use (`None`: the agent's default).
    #[serde(default)]
    pub effort: Option<String>,
    pub running: bool,
    /// The running turn's number.
    pub turn: Option<u64>,
    /// When the running turn started, unix milliseconds.
    pub turn_started_at: Option<i64>,
    /// The latest turn's agent run.
    pub run_id: Option<String>,
    pub queued: usize,
    pub queue: Vec<QueuedMessage>,
    pub session_id: Option<String>,
    pub turns: u64,
    /// Estimated API-equivalent cost of the finished turns (not a charge on
    /// a subscription).
    pub cost_usd: f64,
    pub total_tokens: u64,
    /// The newest entry's `seq`.
    pub last_seq: u64,
    /// Archived chats are read-only (the lane landed or was removed).
    pub archived: bool,
    pub archived_reason: Option<String>,
    pub archived_at: Option<i64>,
    /// Whether follow-up messages are accepted (a Claude Code agent with a
    /// session, chat not archived).
    pub can_send: bool,
    /// The latest run's step role and tier (#80).
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    /// Agents queued in the lane, next first (#80).
    #[serde(default)]
    pub agent_queue: Vec<crate::agent_queue::QueuedAgent>,
    /// Why the lane's agent queue is paused, if it is.
    #[serde(default)]
    pub agent_queue_paused: Option<crate::agent_queue::QueuePause>,
    /// `!` commands still running in the lane (#147).
    #[serde(default)]
    pub shells: Vec<chat::shell::ShellCommand>,
    /// Secrets the lane's agent asked for (L120): open, saved, and the
    /// latest closed ones. Names and reasons, never values.
    #[serde(default)]
    pub secret_requests: Vec<chat::secrets::SecretRequest>,
    /// Connector sign-ins its agent asked for (L143).
    #[serde(default)]
    pub connector_requests: Vec<chat::connector_requests::ConnectorRequest>,
}

/// `pons agent chat-log`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentChatLog {
    pub entries: Vec<ChatEntry>,
    pub status: AgentChatStatus,
}

/// `pons agent send`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSent {
    /// The message's `seq`; the turn answering it lists it in `messages`.
    pub id: u64,
    /// Whether it waits behind a running turn.
    pub queued: bool,
    /// The follow-up run it started at once, if the agent was idle.
    pub run: Option<AgentRun>,
    pub status: AgentChatStatus,
}

/// What to send a lane agent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentSendOptions {
    pub text: String,
    /// Who sends it, `kind:name`; defaults to `$PONS_ACTOR`, else the local
    /// user.
    pub from: Option<String>,
    /// The lane of the agent sending this, when a lane agent is the sender
    /// (`$PONS_LANE` in its tools' environment). Refused: lane agents don't
    /// message agents, so they can't loop.
    pub from_lane: Option<String>,
    /// Use this model for this and later follow-ups (Claude models only).
    #[serde(default)]
    pub model: Option<String>,
    /// Use this effort for this and later follow-ups; empty clears it.
    #[serde(default)]
    pub effort: Option<String>,
    /// Files to send with the message (#104): stored in the agent's chat
    /// directory and referenced by path in the follow-up's prompt.
    #[serde(default)]
    pub attachments: Vec<chat::AttachmentInput>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn chats_dir() -> PathBuf {
    pons_core::registry::pons_home()
        .join("agents")
        .join("chats")
}

fn dir_for(repo: &str, lane: &str) -> PathBuf {
    chats_dir().join(agents::key(repo, lane))
}

fn root_of(repo: &Path) -> Result<PathBuf, String> {
    pons_engine::find_root(repo).map_err(|e| e.to_string())
}

/// Where a lane's agent chat lives.
pub fn agent_chat_dir(root: &Path, lane: &str) -> PathBuf {
    dir_for(&root.to_string_lossy(), lane)
}

fn read_state(dir: &Path) -> Option<AgentChatState> {
    std::fs::read_to_string(dir.join("chat.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn write_state(dir: &Path, state: &AgentChatState) -> Result<(), String> {
    let tmp = dir.join("chat.json.tmp");
    pons_platform::private::write(&tmp, serde_json::to_string_pretty(state).unwrap())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join("chat.json"))
        .map_err(|e| format!("saving agent chat state: {e}"))
}

/// The state while the chat's lock is held; pushed entries are appended to
/// the transcript when the update finishes.
struct Chat {
    state: AgentChatState,
    new: Vec<ChatEntry>,
}

impl Chat {
    fn push(&mut self, turn: Option<u64>, line: Option<u64>, entry: ChatEntryKind) -> u64 {
        self.state.last_seq += 1;
        self.new.push(ChatEntry {
            seq: self.state.last_seq,
            ts: now_ms(),
            turn,
            line,
            entry,
        });
        self.state.last_seq
    }
}

/// Read-modify-write the chat in `dir` under its lock (creating it from
/// `init` if it doesn't exist). Nothing is saved if `f` fails.
fn update<T>(
    dir: &Path,
    init: impl FnOnce() -> AgentChatState,
    f: impl FnOnce(&mut Chat) -> Result<T, String>,
) -> Result<T, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|e| format!("opening agent chat lock: {e}"))?;
    lock.lock()
        .map_err(|e| format!("locking agent chat: {e}"))?;
    let mut chat = Chat {
        state: read_state(dir).unwrap_or_else(init),
        new: Vec::new(),
    };
    let out = f(&mut chat)?;
    chat::append_entries(dir, &chat.new)?;
    write_state(dir, &chat.state)?;
    drop(lock);
    Ok(out)
}

fn existing<T>(dir: &Path, f: impl FnOnce(&mut Chat) -> Result<T, String>) -> Result<T, String> {
    update(dir, AgentChatState::default, f)
}

impl chat::shell::Entries for Chat {
    fn next_seq(&self) -> u64 {
        self.state.last_seq + 1
    }

    fn push_entry(&mut self, entry: ChatEntryKind) -> u64 {
        self.push(None, None, entry)
    }
}

/// Change an existing lane agent chat under its lock for `!` commands
/// (#147); returns `f`'s result and the entries it appended.
pub(crate) fn with_entries<T>(
    dir: &Path,
    f: impl FnOnce(&mut dyn chat::shell::Entries) -> Result<T, String>,
) -> Result<(T, Vec<ChatEntry>), String> {
    if read_state(dir).is_none() {
        return Err("this lane has no agent chat".into());
    }
    existing(dir, |c| {
        let out = f(c)?;
        Ok((out, c.new.clone()))
    })
}

/// Which entries [`new_entries`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Since {
    /// Every entry of the chat.
    All,
    /// Entries after `seq` of the chat created at `chat` (its
    /// `created_at`). A different chat (a fresh one replaced it, its seqs
    /// start again) gives every entry of the new one.
    After { chat: i64, seq: u64 },
    /// None: only bring the chat up to date and say where it is.
    Nothing,
}

/// What [`new_entries`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentChatNews {
    pub entries: Vec<ChatEntry>,
    /// The chat's identity: its `created_at` (unix ms; 0 without a chat).
    pub chat: i64,
    /// The chat's last seq.
    pub last: u64,
    /// `Since::After` named another chat, so `entries` are all of this one.
    pub replaced: bool,
}

/// Bring a lane's agent chat up to date with its runs' raw logs, as any look
/// does (without moving its queue along), and return its entries `since`.
/// For failure alerts (#244), which `ponsd` follows while the agent runs.
/// Nothing when the lane has no agent chat.
pub fn new_entries(repo: &str, lane: &str, since: Since) -> Result<AgentChatNews, String> {
    let dir = dir_for(repo, lane);
    if read_state(&dir).is_none() {
        return Ok(AgentChatNews::default());
    }
    let (before, fresh, last, chat) = existing(&dir, |c| {
        let before = c.state.last_seq;
        ingest(c);
        Ok((before, c.new.clone(), c.state.last_seq, c.state.created_at))
    })?;
    let (since, replaced) = match since {
        Since::Nothing => {
            return Ok(AgentChatNews {
                entries: Vec::new(),
                chat,
                last,
                replaced: false,
            });
        }
        Since::All => (None, false),
        Since::After { chat: was, seq } if was == chat => (Some(seq), false),
        Since::After { .. } => (None, true),
    };
    let entries = match since {
        // Only what this look added.
        Some(since) if since >= before => fresh.into_iter().filter(|e| e.seq > since).collect(),
        // Someone else's look recorded some of it first.
        _ => {
            let mut all = chat::read_entries(&dir);
            if let Some(since) = since {
                all.retain(|e| e.seq > since);
            }
            all
        }
    };
    Ok(AgentChatNews {
        entries,
        chat,
        last,
        replaced,
    })
}

/// The unread entries of a lane's earlier agent chats, which a fresh one
/// moved to `history/`: those after `seq` of the chat created at `chat`,
/// then all of each chat created after it, oldest chat first. Each is
/// brought up to date with its runs' raw logs first, so a run's final turn
/// still unread when the next fresh start moved its chat aside is there.
/// For failure alerts (#244).
pub fn replaced_entries(repo: &str, lane: &str, chat: i64, seq: u64) -> Vec<ChatEntry> {
    let Some(name) = dir_for(repo, lane)
        .file_name()
        .map(|n| format!("{}.", n.to_string_lossy()))
    else {
        return Vec::new();
    };
    let Ok(dirs) = std::fs::read_dir(chats_dir().join("history")) else {
        return Vec::new();
    };
    let mut chats: Vec<(i64, PathBuf)> = dirs
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&name))
        .map(|e| e.path())
        .filter_map(|p| read_state(&p).map(|s| (s, p)))
        .filter(|(s, _)| s.repo == repo && s.lane == lane && s.created_at >= chat)
        .map(|(s, p)| (s.created_at, p))
        .collect();
    chats.sort();
    let mut out = Vec::new();
    for (created, dir) in chats {
        if existing(&dir, |c| {
            ingest(c);
            Ok(())
        })
        .is_err()
        {
            continue;
        }
        let mut entries = chat::read_entries(&dir);
        if created == chat {
            entries.retain(|e| e.seq > seq);
        }
        out.extend(entries);
    }
    out
}

/// Whether `lane` has an agent chat.
pub(crate) fn has_chat(root: &Path, lane: &str) -> bool {
    read_state(&agent_chat_dir(root, lane)).is_some()
}

/// A lane's agent chat as secret requests see it (L120).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChatLife {
    /// When the chat was created (Unix milliseconds).
    pub created_at: i64,
    /// Whether it's archived (its lane landed or was removed).
    pub archived: bool,
    /// Requests made in the lane before this are a closed lane's
    /// ([`AgentChatState::closed_before`]).
    pub closed_before: Option<i64>,
}

/// A lane's agent chat as secret requests see it: `Ok(None)` when it has
/// none. An error when it can't be read, so a caller can tell "closed"
/// from "don't know".
pub(crate) fn chat_life(root: &Path, lane: &str) -> Result<Option<ChatLife>, String> {
    let path = agent_chat_dir(root, lane).join("chat.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let state: AgentChatState =
        serde_json::from_str(&text).map_err(|e| format!("reading {}: {e}", path.display()))?;
    Ok(Some(ChatLife {
        created_at: state.created_at,
        archived: state.archived.is_some(),
        closed_before: state.closed_before,
    }))
}

/// Add a secret request's card to a lane's agent chat, under its lock,
/// unless the chat is archived (L120).
pub(crate) fn push_open(root: &Path, lane: &str, entry: ChatEntryKind) -> Result<u64, String> {
    let dir = agent_chat_dir(root, lane);
    if read_state(&dir).is_none() {
        return Err(format!("lane {lane:?} has no agent chat to ask in"));
    }
    existing(&dir, |c| {
        if c.state.archived.is_some() {
            return Err(format!(
                "lane {lane} has closed (landed or removed): its agent chat is read-only"
            ));
        }
        Ok(c.push(None, None, entry))
    })
}

/// Queue a Pons-written note for a lane's agent on `from`'s behalf (a
/// secret request answered, L120): an entry in its chat, and a follow-up
/// message when its agent takes them. The message's `seq` when queued.
pub(crate) fn queue_note(
    root: &Path,
    lane: &str,
    text: &str,
    from: &str,
) -> Result<Option<u64>, String> {
    let dir = agent_chat_dir(root, lane);
    let state = read_state(&dir).ok_or_else(|| format!("lane {lane:?} has no agent chat"))?;
    let takes_messages = state.archived.is_none() && state.agent == "claude";
    let id = existing(&dir, |c| {
        let id = c.push(
            None,
            None,
            ChatEntryKind::User {
                text: text.to_owned(),
                from: from.to_owned(),
                attachments: Vec::new(),
                via: None,
            },
        );
        if takes_messages {
            c.state.queue.push(QueuedMessage {
                id,
                text: text.to_owned(),
                from: from.to_owned(),
                source: "user".into(),
                at: now_ms(),
                sent: None,
                attachments: Vec::new(),
                context: chat::shell::context_in(&dir),
                next_step: false,
            });
        }
        Ok(id)
    })?;
    if takes_messages {
        let _ = ensure_local_runner(root, lane);
        Ok(Some(id))
    } else {
        Ok(None)
    }
}

/// Where a lane chat's `!` commands run: the lane's directory, while the
/// chat is open (#147).
pub(crate) fn shell_dir_for(root: &Path, lane: &str) -> Result<PathBuf, String> {
    let (dir, lane) = ensure_chat(root, lane)?;
    let state = read_state(&dir).ok_or_else(|| format!("lane {lane:?} has no agent chat"))?;
    if let Some(archived) = &state.archived {
        return Err(format!(
            "the agent chat in lane {lane:?} is archived (the lane was {}); commands run only in open lanes",
            archived.reason
        ));
    }
    agents::current_run(&state.repo, &state.lane)
        .map(|r| PathBuf::from(r.lane_path))
        .ok_or_else(|| format!("no agent was started in lane {lane:?}"))
}

/// Who started an agent: `$PONS_ACTOR` (the main chat's tools set it), else
/// the local user.
fn default_sender() -> String {
    std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string())
}

/// Record a run Pons just started in a lane (`pons agent start`, a fixer)
/// as a turn of the lane's agent chat. `fresh` starts a new chat; an
/// archived one is never continued. Best effort: a failure here doesn't
/// fail the run.
pub(crate) fn started(run: &AgentRun, text: &str, fresh: bool) {
    let _ = record_start(run, text, fresh, None);
}

/// [`started`] for a queued agent: joins the chat, sent by whoever queued it.
pub(crate) fn started_from(run: &AgentRun, text: &str, from: &str) {
    let _ = record_start(run, text, false, Some(from));
}

/// Add a notice to the lane's agent chat, if it has one. Best effort.
pub(crate) fn notice(repo: &str, lane: &str, text: String) {
    let dir = dir_for(repo, lane);
    if read_state(&dir).is_none() {
        return;
    }
    let _ = existing(&dir, |c| {
        c.push(None, None, ChatEntryKind::Notice { text });
        Ok(())
    });
}

/// Whether follow-up messages wait in the lane's agent chat (they run
/// before the next queued agent).
pub(crate) fn has_queued_messages(repo: &str, lane: &str) -> bool {
    read_state(&dir_for(repo, lane)).is_some_and(|s| s.archived.is_none() && !s.queue.is_empty())
}

/// Make sure a background worker moves the lane along (follow-ups, then
/// queued agents). Best effort.
pub(crate) fn kick(root: &Path, lane: &str) {
    if let Ok((_, lane)) = ensure_chat(root, lane) {
        let _ = ensure_local_runner(root, &lane);
    }
}

fn record_start(run: &AgentRun, text: &str, fresh: bool, from: Option<&str>) -> Result<(), String> {
    let dir = dir_for(&run.repo, &run.lane);
    let old = read_state(&dir);
    let stale = old.as_ref().is_some_and(|s| s.archived.is_some());
    let now = now_ms();
    // The close boundary outlives the chat moving to history (L120): a
    // lane closed (archived) or closed before it (carried over) stays
    // closed for the requests made in it, even when the secret store missed
    // the close. A chat that can't be read may be a closed lane's: taken
    // for one, so its requests stay unusable rather than come back.
    let mut closed_before = old.as_ref().and_then(|s| s.closed_before);
    let replacing = (fresh || stale) && dir.exists();
    if replacing && (stale || old.is_none()) {
        closed_before = Some(now);
    }
    if replacing {
        let history = chats_dir().join("history");
        std::fs::create_dir_all(&history).map_err(|e| e.to_string())?;
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        std::fs::rename(&dir, history.join(format!("{name}.{}", now_ms())))
            .map_err(|e| format!("moving the old agent chat aside: {e}"))?;
    }
    let init = || AgentChatState {
        repo: run.repo.clone(),
        lane: run.lane.clone(),
        created_at: now,
        closed_before,
        ..Default::default()
    };
    update(&dir, init, |c| {
        // Restoring a recorded queued launch may race discovery by a reader.
        if !fresh && c.state.turns.iter().any(|turn| turn.run_id == run.id) {
            return Ok(());
        }
        // The previous turn's tail goes in before the new turn starts.
        ingest(c);
        c.state.agent = run.agent.clone();
        c.state.model = run.model.clone();
        let id = c.push(
            None,
            None,
            ChatEntryKind::User {
                text: text.trim().to_owned(),
                from: from.map(str::to_owned).unwrap_or_else(default_sender),
                attachments: Vec::new(),
                via: None,
            },
        );
        let n = c.state.turns.len() as u64 + 1;
        c.push(
            Some(n),
            None,
            ChatEntryKind::TurnStart {
                messages: vec![id],
                session_id: run.session_id.clone().unwrap_or_default(),
                resumed: false,
                model: run.model.clone(),
            },
        );
        c.state.session_id = run.session_id.clone();
        c.state.turns.push(AgentTurn {
            turn: n,
            run_id: run.id.clone(),
            kind: run.kind.clone(),
            started_at: run.started_at * 1000,
            messages: vec![id],
            session_id: run.session_id.clone(),
            resumed: false,
            lines_done: 0,
            bytes_seen: 0,
            ended: false,
        });
        Ok(())
    })
}

/// A run of the chat's lane by id, with its live state (current or in
/// history).
fn find_run(state: &AgentChatState, id: &str) -> Option<AgentRun> {
    agents::lane_runs(Path::new(&state.repo), &state.lane)
        .ok()?
        .into_iter()
        .find(|r| r.id == id)
}

fn redact(injected: &Injection, kind: ChatEntryKind) -> ChatEntryKind {
    if injected.is_empty() {
        return kind;
    }
    match kind {
        ChatEntryKind::Assistant { text } => ChatEntryKind::Assistant {
            text: injected.redact(&text),
        },
        ChatEntryKind::Stderr { text } => ChatEntryKind::Stderr {
            text: injected.redact(&text),
        },
        ChatEntryKind::ToolCall { id, name, input } => ChatEntryKind::ToolCall {
            id,
            name,
            input: serde_json::from_str(&injected.redact(&input.to_string()))
                .unwrap_or(Value::Null),
        },
        ChatEntryKind::ToolResult {
            id,
            name,
            is_error,
            text,
            truncated,
        } => ChatEntryKind::ToolResult {
            id,
            name,
            is_error,
            text: injected.redact(&text),
            truncated,
        },
        ChatEntryKind::TaskEnd {
            task_id,
            tool_use_id,
            command,
            status,
            exit_code,
            text,
        } => ChatEntryKind::TaskEnd {
            task_id,
            tool_use_id,
            command: injected.redact(&command),
            status,
            exit_code,
            text: injected.redact(&text),
        },
        other => other,
    }
}

/// Bring the transcript up to date with the unfinished turns' raw logs, and
/// end turns whose run has finished.
fn ingest(c: &mut Chat) {
    for i in 0..c.state.turns.len() {
        if c.state.turns[i].ended {
            continue;
        }
        let mut turn = c.state.turns[i].clone();
        let n = turn.turn;
        let Some(run) = find_run(&c.state, &turn.run_id) else {
            c.push(
                Some(n),
                None,
                ChatEntryKind::TurnEnd {
                    exit_code: None,
                    stopped: false,
                    error: Some("the agent run's record is gone".into()),
                    duration_ms: 0,
                    usage: Default::default(),
                    model: None,
                    result: None,
                },
            );
            c.state.turns[i].ended = true;
            continue;
        };
        let finished = !run.running;
        let bytes = std::fs::read(&run.log).unwrap_or_default();
        if !finished && bytes.len() as u64 == turn.bytes_seen {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        // Mid-run, only complete lines.
        let complete = if finished {
            &text[..]
        } else {
            match text.rfind('\n') {
                Some(i) => &text[..=i],
                None => "",
            }
        };
        let injected = agents::run_injection(&run).unwrap_or_default();
        let mut parser = StreamParser::default();
        let mut line_no = 0u64;
        let mut batch = Vec::new();
        for line in complete.lines() {
            let kinds = parser.line(line);
            if line_no >= turn.lines_done {
                batch.extend(kinds.into_iter().map(|k| (line_no, redact(&injected, k))));
            }
            line_no += 1;
        }
        for (line, kind) in batch {
            c.push(Some(n), Some(line), kind);
        }
        turn.lines_done = line_no;
        turn.bytes_seen = complete.len() as u64;
        if let Some(id) = &parser.session_id {
            turn.session_id = Some(id.clone());
            if i + 1 == c.state.turns.len() {
                c.state.session_id = Some(id.clone());
            }
        }
        if finished {
            let parsed = agents::parse_usage(&text);
            let stopped = run.exit_code == Some(143);
            let error = if stopped {
                None
            } else if parsed.is_error {
                Some(
                    parsed
                        .answer
                        .clone()
                        .map(|a| injected.redact(&a))
                        .unwrap_or_else(|| "the agent reported an error".into()),
                )
            } else if run.exit_code != Some(0) {
                Some(match run.exit_code {
                    Some(code) => format!("{} exited with code {code}", run.agent),
                    None => "the agent's process went away".to_owned(),
                })
            } else {
                None
            };
            let usage = run.usage.clone().unwrap_or(parsed.usage.clone());
            c.state.cost_usd += usage.cost_usd.unwrap_or(0.0);
            c.state.total_tokens += usage.total_tokens().unwrap_or(0);
            let model = run.model.clone().or(parser.model.clone());
            if model.is_some() {
                c.state.model = model.clone();
            }
            c.push(
                Some(n),
                None,
                ChatEntryKind::TurnEnd {
                    exit_code: run.exit_code,
                    stopped,
                    error,
                    duration_ms: run
                        .duration_ms
                        .unwrap_or_else(|| (now_ms() - turn.started_at).max(0) as u64),
                    usage,
                    model,
                    result: parsed.answer.map(|a| injected.redact(&a)),
                },
            );
            turn.ended = true;
        }
        c.state.turns[i] = turn;
    }
}

fn status_of(state: &AgentChatState) -> AgentChatStatus {
    let running = state.running_turn();
    let latest = agents::current_run(&state.repo, &state.lane);
    let queue = crate::agent_queue::read(&state.repo, &state.lane);
    AgentChatStatus {
        progress: latest
            .as_ref()
            .map(|r| crate::progress::for_run(r, &crate::progress::settings(), now_ms()))
            .unwrap_or_default(),
        repo: state.repo.clone(),
        lane: state.lane.clone(),
        agent: state.agent.clone(),
        model: state.model.clone(),
        effort: state.effort.clone(),
        running: running.is_some(),
        turn: running.map(|t| t.turn),
        turn_started_at: running.map(|t| t.started_at),
        run_id: state.turns.last().map(|t| t.run_id.clone()),
        queued: state.queue.len(),
        queue: state.queue.clone(),
        session_id: state.session_id.clone(),
        turns: state.turns.len() as u64,
        cost_usd: state.cost_usd,
        total_tokens: state.total_tokens,
        last_seq: state.last_seq,
        archived: state.archived.is_some(),
        archived_reason: state.archived.as_ref().map(|a| a.reason.clone()),
        archived_at: state.archived.as_ref().map(|a| a.at),
        can_send: state.archived.is_none() && state.agent == "claude" && state.session_id.is_some(),
        role: latest.as_ref().and_then(|r| r.role.clone()),
        tier: latest.as_ref().and_then(|r| r.tier.clone()),
        agent_queue: queue.items,
        agent_queue_paused: queue.paused,
        shells: chat::shell::running(&dir_for(&state.repo, &state.lane)),
        secret_requests: chat::secrets::for_chat(Path::new(&state.repo), Some(&state.lane)),
        connector_requests: chat::connector_requests::for_chat(
            Path::new(&state.repo),
            Some(&state.lane),
        ),
    }
}

/// The lane's agent run, current or by run id.
fn find_target(root: &Path, target: &str) -> Result<AgentRun, String> {
    agents::agent_list(Some(root))?
        .into_iter()
        .find(|r| r.lane == target || r.id == target)
        .ok_or_else(|| format!("no agent was started in lane {target:?}"))
}

/// The lane's chat directory, creating the chat from the lane's latest run
/// when the run predates agent chats (or its chat went missing).
fn ensure_chat(root: &Path, lane: &str) -> Result<(PathBuf, String), String> {
    let dir = agent_chat_dir(root, lane);
    if read_state(&dir).is_some() {
        return Ok((dir, lane.to_owned()));
    }
    let run = find_target(root, lane)?;
    let dir = dir_for(&run.repo, &run.lane);
    if read_state(&dir).is_none() {
        record_start(&run, &run.task, false, None)?;
    }
    Ok((dir, run.lane))
}

/// Archive the lane's agent chat, if it has one: read-only from now on;
/// queued messages are dropped. Called when the lane lands or is removed.
/// An error says the lane's secrets couldn't be revoked now; the chat is
/// archived anyway, and the secret store's sweep revokes them from that or
/// the close record (a landing or removal records the lane as closing
/// there first, so they stay unusable even if the close itself isn't).
pub(crate) fn archive(root: &Path, lane: &str, reason: &str) -> Result<(), String> {
    // Its open secret requests expire and secrets saved for it go (L120):
    // recorded under the secret store's lock first, so a request or fill
    // racing the close is either refused or closed with it.
    let secrets = chat::secrets::lane_closed(root, lane);
    archive_chat(root, lane, reason);
    secrets.map_err(|e| format!("revoking lane {lane}'s secrets (ponsd tries again): {e}"))
}

fn archive_chat(root: &Path, lane: &str, reason: &str) {
    let dir = agent_chat_dir(root, lane);
    if read_state(&dir).is_none() {
        return;
    }
    let _ = existing(&dir, |c| {
        if c.state.archived.is_some() {
            return Ok(());
        }
        c.state.archived = Some(AgentChatArchived {
            at: now_ms(),
            reason: reason.to_owned(),
        });
        let dropped = std::mem::take(&mut c.state.queue).len();
        let mut text = format!("lane {lane} {reason}: this agent chat is archived and read-only");
        if dropped > 0 {
            text.push_str(&format!(
                " ({dropped} queued message{} dropped)",
                if dropped == 1 { "" } else { "s" }
            ));
        }
        c.push(None, None, ChatEntryKind::Notice { text });
        Ok(())
    });
}

/// What the lane looks like now: `Ok(None)` when it's gone (removed).
async fn lane_view(root: &Path, lane: &str) -> Result<Option<pons_engine::LaneView>, String> {
    let lanes: Vec<pons_engine::LaneView> = decode(dispatch(root, Request::Lanes).await?)?;
    Ok(lanes.into_iter().find(|l| l.lane.name == lane))
}

/// Archive the chat if its lane is no longer open; returns the lane's view
/// when it is.
async fn open_lane(root: &Path, lane: &str) -> Result<Option<pons_engine::LaneView>, String> {
    match lane_view(root, lane).await? {
        None => {
            // A secret store error: the sweep revokes them from the chat.
            let _ = archive(root, lane, "removed");
            Ok(None)
        }
        Some(view) if view.lane.status != pons_core::LaneStatus::Open => {
            // A secret store error: the sweep revokes them from the chat.
            let _ = archive(root, lane, "landed");
            Ok(None)
        }
        Some(view) => Ok(Some(view)),
    }
}

/// Bring the transcript up to date and, if the agent is idle with messages
/// queued, start the follow-up turn; with none waiting, start the lane's
/// next queued agent (#80). Returns the run it started.
async fn advance(root: &Path, dir: &Path, lane: &str) -> Result<Option<AgentRun>, String> {
    if let Some(run) = advance_followups(root, dir, lane).await? {
        return Ok(Some(run));
    }
    Ok(crate::agent_queue::advance(root, lane).await)
}

async fn advance_followups(
    root: &Path,
    dir: &Path,
    lane: &str,
) -> Result<Option<AgentRun>, String> {
    let wants_turn = existing(dir, |c| {
        ingest(c);
        Ok(c.state.archived.is_none()
            && c.state.running_turn().is_none()
            && !c.state.queue.is_empty())
    })?;
    if !wants_turn {
        return Ok(None);
    }
    let Some(view) = open_lane(root, lane).await? else {
        return Ok(None);
    };
    existing(dir, |c| {
        ingest(c);
        if c.state.archived.is_some()
            || c.state.running_turn().is_some()
            || c.state.queue.is_empty()
        {
            return Ok(None);
        }
        let messages = std::mem::take(&mut c.state.queue);
        let ids: Vec<u64> = messages.iter().map(|m| m.id).collect();
        let Some(session) = c.state.session_id.clone() else {
            c.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text:
                        "this agent has no Claude Code session to resume; the message was dropped"
                            .into(),
                },
            );
            return Ok(None);
        };
        let prompt = chat::turn_prompt(&messages);
        // A follow-up continues the current step (role, tier).
        let step = agents::current_run(&c.state.repo, &c.state.lane)
            .map(|r| agents::Step::of(&r))
            .unwrap_or_default();
        let spec = SpawnSpec {
            task: agents::clip(&prompt, 120),
            prompt,
            agent: c.state.agent.clone(),
            model: c.state.model.clone(),
            kind: FOLLOWUP_KIND.to_owned(),
            effort: c.state.effort.clone(),
            step,
            without_sandbox: false,
        };
        match agents::spawn_with(&view, &[], spec, Some(&session)) {
            Ok(run) => {
                let n = c.state.turns.len() as u64 + 1;
                c.push(
                    Some(n),
                    None,
                    ChatEntryKind::TurnStart {
                        messages: ids.clone(),
                        session_id: session.clone(),
                        resumed: true,
                        model: c.state.model.clone(),
                    },
                );
                c.state.turns.push(AgentTurn {
                    turn: n,
                    run_id: run.id.clone(),
                    kind: run.kind.clone(),
                    started_at: run.started_at * 1000,
                    messages: ids,
                    session_id: Some(session),
                    resumed: true,
                    lines_done: 0,
                    bytes_seen: 0,
                    ended: false,
                });
                Ok(Some(run))
            }
            Err(e) => {
                c.push(
                    None,
                    None,
                    ChatEntryKind::Notice {
                        text: format!(
                            "couldn't start the follow-up turn ({e}); {} message{} dropped",
                            ids.len(),
                            if ids.len() == 1 { " was" } else { "s were" }
                        ),
                    },
                );
                Ok(None)
            }
        }
    })
}

/// Send a lane agent a follow-up message (`target` is the lane or a run
/// id). It runs at once when the agent is idle, else queued as the next
/// turn. Refused when the chat is archived, the agent isn't Claude Code, or
/// the sender is a lane agent.
pub async fn agent_send(
    repo: &Path,
    target: &str,
    options: &AgentSendOptions,
) -> Result<AgentSent, String> {
    let text = options.text.trim();
    if text.is_empty() && options.attachments.is_empty() {
        return Err("the message is empty".into());
    }
    let effort = chat::check_effort(options.effort.as_deref())?;
    let loaded = chat::attachments::load(&options.attachments)?;
    if let Some(from) = options.from_lane.as_deref().filter(|l| !l.is_empty()) {
        return Err(format!(
            "lane agents can't message agents (this one runs in lane {from:?}); only people and the main chat can, so agents can't loop"
        ));
    }
    let root = root_of(repo)?;
    let (dir, lane) = ensure_chat(&root, target)?;
    // Up to date first: an archived chat or a finished turn changes things.
    let state = existing(&dir, |c| {
        ingest(c);
        Ok(c.state.clone())
    })?;
    if let Some(archived) = &state.archived {
        return Err(format!(
            "the agent chat in lane {lane:?} is archived (the lane was {}); it's read-only",
            archived.reason
        ));
    }
    if state.agent != "claude" {
        return Err(format!(
            "the agent in lane {lane:?} is {}; only Claude Code agents take follow-up messages",
            state.agent
        ));
    }
    if open_lane(&root, &lane).await?.is_none() {
        let reason = read_state(&dir)
            .and_then(|s| s.archived.map(|a| a.reason))
            .unwrap_or_else(|| "closed".into());
        return Err(format!(
            "lane {lane:?} was {reason}, so its agent chat is archived; it's read-only"
        ));
    }
    let from = options.from.clone().unwrap_or_else(default_sender);
    // A waiting follow-up keeps the lane's build output: a cleanup either
    // sees it queued or has finished moving things out.
    let hold = crate::lane_clean::hold(&root, &lane)?;
    let id = existing(&dir, |c| {
        if c.state.archived.is_some() {
            return Err(format!("the agent chat in lane {lane:?} is archived"));
        }
        let files = chat::attachments::store(&dir, c.state.last_seq + 1, loaded)?;
        let id = c.push(
            None,
            None,
            ChatEntryKind::User {
                text: text.to_owned(),
                from: from.clone(),
                attachments: files.clone(),
                via: None,
            },
        );
        c.state.queue.push(QueuedMessage {
            id,
            text: text.to_owned(),
            from: from.clone(),
            source: "user".into(),
            at: now_ms(),
            sent: None,
            attachments: files,
            context: chat::shell::context_in(&dir),
            next_step: false,
        });
        if let Some(model) = options.model.as_deref().filter(|m| !m.is_empty()) {
            c.state.model = Some(model.to_owned());
        }
        if let Some(effort) = &effort {
            c.state.effort = Some(effort.clone()).filter(|e| !e.is_empty());
        }
        Ok(id)
    })?;
    // Queued now, which a cleanup checks; starting it asks ponsd things.
    drop(hold);
    let run = advance(&root, &dir, &lane).await?;
    let state = read_state(&dir).unwrap_or_default();
    let queued = state.queue.iter().any(|m| m.id == id);
    if queued {
        // Nobody may look before the running turn ends; a worker starts the
        // follow-up then.
        let _ = ensure_local_runner(&root, &lane);
    }
    Ok(AgentSent {
        id,
        queued,
        run,
        status: status_of(&state),
    })
}

/// A lane agent's transcript: entries after `since` (a `seq`), else the last
/// `limit` (default 200). `wait` waits up to that long for an entry after
/// `since`. Brings the transcript up to date (and starts a queued follow-up)
/// while it looks.
pub async fn agent_chat_log(
    repo: &Path,
    lane: &str,
    since: Option<u64>,
    limit: Option<usize>,
    wait: Option<Duration>,
) -> Result<AgentChatLog, String> {
    let root = root_of(repo)?;
    let (dir, lane) = ensure_chat(&root, lane)?;
    let deadline = wait.map(|w| std::time::Instant::now() + w);
    let target = chat::shell::Target::Lane(root.clone(), lane.clone());
    loop {
        let _ = advance(&root, &dir, &lane).await;
        chat::shell::try_catch_up(&target);
        let mut entries = chat::read_entries(&dir);
        if let Some(since) = since {
            entries.retain(|e| e.seq > since);
        }
        let limit = limit.unwrap_or(if since.is_some() { usize::MAX } else { 200 });
        if entries.len() > limit {
            entries.drain(..entries.len() - limit);
        }
        let waiting = deadline.is_some_and(|d| std::time::Instant::now() < d);
        if !entries.is_empty() || !waiting {
            return Ok(AgentChatLog {
                entries,
                status: status_of(&read_state(&dir).unwrap_or_default()),
            });
        }
        tokio::time::sleep(POLL).await;
    }
}

/// A lane agent's chat status, brought up to date.
pub async fn agent_chat_status(repo: &Path, lane: &str) -> Result<AgentChatStatus, String> {
    let root = root_of(repo)?;
    let (dir, lane) = ensure_chat(&root, lane)?;
    let _ = advance(&root, &dir, &lane).await;
    Ok(status_of(&read_state(&dir).unwrap_or_default()))
}

fn runner_lock(dir: &Path) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("runner.lock"))
        .map_err(|e| format!("opening runner lock: {e}"))
}

/// Keep the lane's agent chat moving until nothing is queued or running:
/// follow the running turn, then start the queued follow-up. Returns at once
/// if another worker holds it. Run by the detached `pons agent worker`.
pub async fn agent_chat_drain(repo: &Path, lane: &str) -> Result<(), String> {
    let root = root_of(repo)?;
    let dir = agent_chat_dir(&root, lane);
    if read_state(&dir).is_none() {
        return Ok(());
    }
    let lock = runner_lock(&dir)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(e)) => return Err(format!("locking runner: {e}")),
    }
    loop {
        advance(&root, &dir, lane).await?;
        let state = read_state(&dir).unwrap_or_default();
        let running = state.running_turn().is_some()
            || agents::current_run(&state.repo, &state.lane).is_some_and(|r| r.running);
        if !running
            && (state.queue.is_empty() || state.archived.is_some())
            && !crate::agent_queue::pending(&state.repo, &state.lane)
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Start a detached `pons agent worker <lane>` if messages (or agents) are
/// queued and no worker is running.
fn ensure_local_runner(root: &Path, lane: &str) -> Result<(), String> {
    let dir = agent_chat_dir(root, lane);
    let lock = runner_lock(&dir)?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    drop(lock);
    let log = pons_platform::private::append(&dir.join("worker.log"))
        .map_err(|e| format!("opening worker log: {e}"))?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let bin = chat::pons_bin();
    let mut command = Command::new(&bin);
    command
        .args(["agent", "worker", lane])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    pons_platform::run_env::clear(&mut command);
    pons_platform::process::spawn_detached(&mut command)
        .map_err(|e| format!("could not start {} agent worker: {e}", bin.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reflects_turns_and_archive() {
        let mut state = AgentChatState {
            repo: "/r".into(),
            lane: "l".into(),
            agent: "claude".into(),
            session_id: Some("s".into()),
            ..Default::default()
        };
        assert!(status_of(&state).can_send);
        assert!(!status_of(&state).running);
        state.turns.push(AgentTurn {
            turn: 1,
            run_id: "r1".into(),
            kind: "task".into(),
            started_at: 5,
            messages: vec![1],
            session_id: Some("s".into()),
            resumed: false,
            lines_done: 0,
            bytes_seen: 0,
            ended: false,
        });
        let s = status_of(&state);
        assert!(s.running && s.turn == Some(1) && s.turn_started_at == Some(5));
        state.archived = Some(AgentChatArchived {
            at: 1,
            reason: "landed".into(),
        });
        let s = status_of(&state);
        assert!(s.archived && !s.can_send);
        assert_eq!(s.archived_reason.as_deref(), Some("landed"));
        state.archived = None;
        state.agent = "codex".into();
        assert!(!status_of(&state).can_send);
    }
}
