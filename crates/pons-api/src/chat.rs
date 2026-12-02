//! The main chat (M8): one Claude Code conversation per repo that works as
//! the person's orchestrator, only through Pons.
//!
//! - **Turns are short processes.** Each turn runs `claude -p` with
//!   `--output-format stream-json`, the repo's `pons mcp` attached and the
//!   orchestrator prompt ([`chat_prompt.md`](chat_prompt.md)) appended, then
//!   exits. The first turn starts a session with `--session-id <uuid>`; later
//!   turns `--resume` it. Nothing stays running between turns.
//! - **Storage** lives in `~/.pons/chat/<repo key>/` (like agent runs):
//!   `chat.json` (session, queue, the running turn, totals), `transcript.jsonl`
//!   (append-only [`ChatEntry`] lines with a monotonic `seq`), `turns/<n>.log`
//!   (each turn's raw stream-json) and `turns.jsonl` (finished turns' cost
//!   records, stored in the repo's metadata by [`sync_runs`]).
//! - **One turn at a time.** Messages are queued; when a turn ends, everything
//!   queued runs as the next turn (merged into one prompt). A runner
//!   ([`drain`]) holds `runner.lock` while it works through the queue; `ponsd`
//!   runs it when it's up (and streams entries on `/v1/events`), otherwise a
//!   detached `pons chat worker` process does. Claude writes to a file, not a
//!   pipe, so a turn survives its runner dying; the next runner picks it up.
//! - **Stop** kills the running turn's process group; queued messages then run
//!   (unless the queue is cleared too).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_core::runs::{AgentRunRecord, RunUsage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::{self, parse_usage, pid_alive};

pub mod events;

/// The orchestrator system prompt, appended to Claude Code's own.
const PROMPT: &str = include_str!("chat_prompt.md");

/// The agent name the chat's turns are recorded under (`pons cost`).
pub const CHAT_AGENT: &str = "main-chat";
/// The "lane" the chat's turns are recorded under. Not a valid lane name, so
/// it never mixes with a real lane's runs.
pub const CHAT_LANE: &str = "(main chat)";
/// MCP tools the chat must not call on itself (messaging, stopping or
/// resetting itself would loop), plus approvals, which are a person's.
pub const SELF_TOOLS: [&str; 4] = [
    "pons_chat_send",
    "pons_chat_stop",
    "pons_chat_reset",
    "pons_approve",
];

/// Tool results are kept up to this many bytes in the transcript.
const RESULT_MAX: usize = 2000;
/// Tool inputs bigger than this (serialized) are replaced by a preview.
const INPUT_MAX: usize = 4000;
const POLL: Duration = Duration::from_millis(150);

/// A message waiting for its turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QueuedMessage {
    /// The `seq` of its transcript entry.
    pub id: u64,
    pub text: String,
    /// `human:<name>`, `agent:...`, or `pons` for events.
    pub from: String,
    /// `user`, or `event` (Pons events waking the chat, #65).
    #[serde(default = "user_source")]
    pub source: String,
    /// Unix milliseconds.
    pub at: i64,
}

fn user_source() -> String {
    "user".to_owned()
}

/// The turn in progress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunningTurn {
    pub turn: u64,
    /// The `sh` wrapper's pid, which is also the process group (0 if the
    /// process couldn't be started).
    pub pid: u32,
    /// Unix milliseconds.
    pub started_at: i64,
    /// The queued messages this turn answers.
    pub messages: Vec<u64>,
    pub session_id: String,
    pub resumed: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub stop_requested: bool,
    /// Why the process couldn't be started.
    #[serde(default)]
    pub spawn_error: Option<String>,
    /// First line of the prompt, for the cost record.
    #[serde(default)]
    pub task: String,
}

/// `chat.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatState {
    pub repo: String,
    /// The Claude Code session the chat resumes.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Whether a turn got far enough to create the session (Claude Code
    /// reported it); until then the next turn starts it again.
    #[serde(default)]
    pub session_started: bool,
    /// `--model` for turns; `None` is Claude Code's default.
    #[serde(default)]
    pub model: Option<String>,
    /// The last `seq` given out (survives resets).
    #[serde(default)]
    pub last_seq: u64,
    /// Turns started so far (survives resets; turn numbers are unique).
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub queue: Vec<QueuedMessage>,
    #[serde(default)]
    pub running: Option<RunningTurn>,
    /// How many lines of `turns.jsonl` are stored in the repo's metadata.
    #[serde(default)]
    pub recorded_turns: usize,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub total_tokens: u64,
    /// Unix seconds.
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub resets: u32,
}

/// One line of the transcript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatEntry {
    /// Increases by one per entry, across resets: a cursor for `log --since`.
    pub seq: u64,
    /// Unix milliseconds.
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// Which line of the turn's raw log this came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(flatten)]
    pub entry: ChatEntryKind,
}

/// What a transcript entry is. Serialized with a `kind` tag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEntryKind {
    /// A message from a person (or another agent).
    User { text: String, from: String },
    /// A Pons event that wakes the chat (#65).
    Event { text: String, source: String },
    TurnStart {
        /// The `seq`s of the messages this turn answers.
        messages: Vec<u64>,
        session_id: String,
        resumed: bool,
        #[serde(default)]
        model: Option<String>,
    },
    /// Text from the assistant.
    Assistant { text: String },
    ToolCall {
        id: String,
        /// As Claude Code names it, e.g. `mcp__pons__pons_lane_new`.
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        #[serde(default)]
        name: Option<String>,
        is_error: bool,
        /// Up to 2000 bytes of the result.
        text: String,
        truncated: bool,
    },
    /// A line that wasn't a stream-json event (Claude Code's stderr).
    Stderr { text: String },
    TurnEnd {
        exit_code: Option<i32>,
        stopped: bool,
        #[serde(default)]
        error: Option<String>,
        duration_ms: u64,
        usage: RunUsage,
        #[serde(default)]
        model: Option<String>,
        /// The assistant's final answer.
        #[serde(default)]
        result: Option<String>,
    },
    /// Something Pons did to the chat (a reset, dropped messages).
    Notice { text: String },
}

/// `pons chat status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatStatus {
    pub repo: String,
    pub running: bool,
    /// The running turn's number.
    pub turn: Option<u64>,
    /// When the running turn started, unix milliseconds.
    pub turn_started_at: Option<i64>,
    pub queued: usize,
    pub queue: Vec<QueuedMessage>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub turns: u64,
    /// What every turn so far cost.
    pub cost_usd: f64,
    pub total_tokens: u64,
    /// The newest entry's `seq` (0 for an empty chat).
    pub last_seq: u64,
}

/// `pons chat send`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSent {
    /// The message's `seq`; the turn that answers it lists it in `messages`.
    pub id: u64,
    /// Whether it waits behind a running turn.
    pub queued: bool,
    pub status: ChatStatus,
}

/// `pons chat log`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatLog {
    pub entries: Vec<ChatEntry>,
    pub status: ChatStatus,
}

/// What to send.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatSendOptions {
    pub text: String,
    /// Who sends it, `kind:name`; defaults to the local user.
    pub from: Option<String>,
    /// Use this model for this and later turns.
    pub model: Option<String>,
    /// Set for Pons events (#65): the event's source, e.g. `checks_failed`.
    pub event: Option<String>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn root_string(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// Where a repo's chat lives.
pub fn chat_dir(root: &Path) -> PathBuf {
    pons_core::registry::pons_home()
        .join("chat")
        .join(agents::key(&root_string(root), "main"))
}

fn turn_file(dir: &Path, turn: u64, ext: &str) -> PathBuf {
    dir.join("turns").join(format!("{turn}.{ext}"))
}

fn read_state(dir: &Path, root: &Path) -> ChatState {
    std::fs::read_to_string(dir.join("chat.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| ChatState {
            repo: root_string(root),
            created_at: now_ms() / 1000,
            ..Default::default()
        })
}

fn write_state(dir: &Path, state: &ChatState) -> Result<(), String> {
    let tmp = dir.join("chat.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(state).unwrap())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join("chat.json")).map_err(|e| format!("saving chat state: {e}"))
}

/// The chat state while its lock is held; entries pushed are appended to the
/// transcript when the update finishes.
struct Chat {
    dir: PathBuf,
    state: ChatState,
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

/// Read-modify-write the chat under its lock. Nothing is saved if `f` fails.
/// Returns `f`'s result and the entries it appended.
fn update<T>(
    root: &Path,
    f: impl FnOnce(&mut Chat) -> Result<T, String>,
) -> Result<(T, Vec<ChatEntry>), String> {
    let dir = chat_dir(root);
    std::fs::create_dir_all(dir.join("turns"))
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|e| format!("opening chat lock: {e}"))?;
    lock.lock().map_err(|e| format!("locking chat: {e}"))?;
    let mut chat = Chat {
        state: read_state(&dir, root),
        dir: dir.clone(),
        new: Vec::new(),
    };
    let out = f(&mut chat)?;
    if !chat.new.is_empty() {
        let mut text = String::new();
        for entry in &chat.new {
            text.push_str(&serde_json::to_string(entry).unwrap());
            text.push('\n');
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("transcript.jsonl"))
            .map_err(|e| format!("opening transcript: {e}"))?;
        file.write_all(text.as_bytes())
            .map_err(|e| format!("writing transcript: {e}"))?;
    }
    write_state(&dir, &chat.state)?;
    drop(lock);
    Ok((out, chat.new))
}

fn status_of(state: &ChatState) -> ChatStatus {
    ChatStatus {
        repo: state.repo.clone(),
        running: state.running.is_some(),
        turn: state.running.as_ref().map(|r| r.turn),
        turn_started_at: state.running.as_ref().map(|r| r.started_at),
        queued: state.queue.len(),
        queue: state.queue.clone(),
        session_id: state.session_id.clone(),
        model: state.model.clone(),
        turns: state.turns,
        cost_usd: state.cost_usd,
        total_tokens: state.total_tokens,
        last_seq: state.last_seq,
    }
}

/// The chat's state now.
pub fn status(root: &Path) -> ChatStatus {
    status_of(&read_state(&chat_dir(root), root))
}

/// Queue a message (or a Pons event). A runner must then be started (see
/// [`needs_runner`]); `dispatch` does that.
pub fn send(root: &Path, options: &ChatSendOptions) -> Result<ChatSent, String> {
    let text = options.text.trim();
    if text.is_empty() {
        return Err("the message is empty".into());
    }
    let from = options.from.clone().unwrap_or_else(|| {
        pons_core::Actor::human(std::env::var("USER").unwrap_or_else(|_| "me".into())).to_string()
    });
    let ((id, queued), _) = update(root, |chat| {
        let (entry, source) = match &options.event {
            Some(source) => (
                ChatEntryKind::Event {
                    text: text.to_owned(),
                    source: source.clone(),
                },
                "event",
            ),
            None => (
                ChatEntryKind::User {
                    text: text.to_owned(),
                    from: from.clone(),
                },
                "user",
            ),
        };
        let id = chat.push(None, None, entry);
        let queued = chat.state.running.is_some() || !chat.state.queue.is_empty();
        chat.state.queue.push(QueuedMessage {
            id,
            text: text.to_owned(),
            from: from.clone(),
            source: source.to_owned(),
            at: now_ms(),
        });
        if let Some(model) = &options.model {
            chat.state.model = Some(model.clone()).filter(|m| !m.is_empty());
        }
        Ok((id, queued))
    })?;
    Ok(ChatSent {
        id,
        queued,
        status: status(root),
    })
}

/// Stop the running turn (killing its process group). Queued messages run
/// next unless `clear_queue` drops them.
pub fn stop(root: &Path, clear_queue: bool) -> Result<ChatStatus, String> {
    update(root, |chat| {
        let dir = chat.dir.clone();
        if let Some(turn) = &mut chat.state.running
            && !turn.stop_requested
        {
            turn.stop_requested = true;
            if turn.pid > 0 {
                let _ = Command::new("kill")
                    .args(["-TERM", &format!("-{}", turn.pid)])
                    .stderr(Stdio::null())
                    .status();
            }
            let exit = turn_file(&dir, turn.turn, "exit");
            if !exit.exists() {
                let _ = std::fs::write(&exit, "143\n");
            }
        }
        if clear_queue && !chat.state.queue.is_empty() {
            let n = chat.state.queue.len();
            chat.state.queue.clear();
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "dropped {n} queued message{}",
                        if n == 1 { "" } else { "s" }
                    ),
                },
            );
        }
        Ok(())
    })?;
    Ok(status(root))
}

/// Start a new Claude Code session. The old transcript and raw logs move to
/// `archive/<unix ms>/`; queued messages go to the new session. Refused while
/// a turn runs.
pub fn reset(root: &Path) -> Result<ChatStatus, String> {
    update(root, |chat| {
        if chat.state.running.is_some() {
            return Err("a turn is running; stop it first (`pons chat stop`)".into());
        }
        let archive = chat.dir.join("archive").join(now_ms().to_string());
        std::fs::create_dir_all(&archive).map_err(|e| format!("creating archive: {e}"))?;
        for name in ["transcript.jsonl", "turns"] {
            let from = chat.dir.join(name);
            if from.exists() {
                std::fs::rename(&from, archive.join(name))
                    .map_err(|e| format!("archiving {name}: {e}"))?;
            }
        }
        std::fs::create_dir_all(chat.dir.join("turns")).map_err(|e| e.to_string())?;
        chat.state.session_id = None;
        chat.state.session_started = false;
        chat.state.resets += 1;
        chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: format!(
                    "started a new session (the old transcript is in {})",
                    archive.display()
                ),
            },
        );
        Ok(())
    })?;
    Ok(status(root))
}

fn read_entries(dir: &Path) -> Vec<ChatEntry> {
    let Ok(text) = std::fs::read_to_string(dir.join("transcript.jsonl")) else {
        return Vec::new();
    };
    // A line still being written has no newline yet; skip it.
    let complete = match text.rfind('\n') {
        Some(i) => &text[..=i],
        None => "",
    };
    complete
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Transcript entries after `since` (a `seq`), or the last `limit` entries.
/// With `wait`, waits up to that long for an entry after `since` to arrive.
pub fn log(
    root: &Path,
    since: Option<u64>,
    limit: Option<usize>,
    wait: Option<Duration>,
) -> ChatLog {
    let dir = chat_dir(root);
    let deadline = wait.map(|w| std::time::Instant::now() + w);
    loop {
        let mut entries = read_entries(&dir);
        if let Some(since) = since {
            entries.retain(|e| e.seq > since);
        }
        let limit = limit.unwrap_or(if since.is_some() { usize::MAX } else { 200 });
        if entries.len() > limit {
            entries.drain(..entries.len() - limit);
        }
        let waiting = deadline.is_some_and(|d| std::time::Instant::now() < d);
        if !entries.is_empty() || !waiting {
            return ChatLog {
                entries,
                status: status(root),
            };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn runner_lock(dir: &Path) -> Result<File, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("runner.lock"))
        .map_err(|e| format!("opening runner lock: {e}"))
}

/// Whether the chat has work (queued messages, or a turn whose runner went
/// away) and no runner is working on it.
pub fn needs_runner(root: &Path) -> bool {
    let dir = chat_dir(root);
    if !dir.join("chat.json").exists() {
        return false;
    }
    let state = read_state(&dir, root);
    if state.queue.is_empty() && state.running.is_none() {
        return false;
    }
    let Ok(lock) = runner_lock(&dir) else {
        return false;
    };
    lock.try_lock().is_ok()
}

/// Work through the queue, one turn at a time, until it's empty. Returns at
/// once if another runner holds the chat. `emit` gets each transcript entry
/// (`{"type":"chat","event":"entry",...}`) and status changes
/// (`{"type":"chat","event":"status",...}`) as they happen. Blocking.
pub fn drain(root: &Path, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = chat_dir(root);
    loop {
        let lock = runner_lock(&dir)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("locking runner: {e}")),
        }
        // A turn left behind by a runner that went away.
        if let Some(turn) = read_state(&dir, root).running {
            follow(root, turn, emit)?;
        }
        while let Some(turn) = start_turn(root, emit)? {
            follow(root, turn, emit)?;
        }
        drop(lock);
        // Something queued while the lock was being released goes round again
        // (the sender's own attempt to start a runner saw the lock held).
        let state = read_state(&dir, root);
        if state.queue.is_empty() && state.running.is_none() {
            return Ok(());
        }
    }
}

fn emit_entries(root: &Path, entries: &[ChatEntry], emit: &dyn Fn(Value)) {
    for entry in entries {
        emit(json!({
            "type": "chat",
            "event": "entry",
            "repo": root_string(root),
            "entry": entry,
        }));
    }
}

fn emit_status(root: &Path, emit: &dyn Fn(Value)) {
    emit(json!({
        "type": "chat",
        "event": "status",
        "repo": root_string(root),
        "status": status(root),
    }));
}

/// The prompt for a turn answering `messages`.
fn turn_prompt(messages: &[QueuedMessage]) -> String {
    let render = |m: &QueuedMessage| match m.source.as_str() {
        "event" => format!("[Pons event] {}", m.text),
        _ => m.text.clone(),
    };
    if messages.len() == 1 {
        return render(&messages[0]);
    }
    let mut text = format!(
        "{} messages arrived while you were busy; answer them together:",
        messages.len()
    );
    for (i, m) in messages.iter().enumerate() {
        text.push_str(&format!("\n\n{}. {}", i + 1, render(m)));
    }
    text
}

fn new_session_id() -> String {
    let mut b = [0u8; 16];
    let random = File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok();
    if !random {
        use std::hash::{Hash, Hasher};
        for (i, chunk) in b.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (now_ms(), std::process::id(), i).hash(&mut h);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Take everything queued and start a turn for it. `None` when the queue is
/// empty.
fn start_turn(root: &Path, emit: &dyn Fn(Value)) -> Result<Option<RunningTurn>, String> {
    let (turn, entries) = update(root, |chat| {
        if chat.state.running.is_some() || chat.state.queue.is_empty() {
            return Ok(None);
        }
        let messages = std::mem::take(&mut chat.state.queue);
        chat.state.turns += 1;
        let n = chat.state.turns;
        let resumed = chat.state.session_started && chat.state.session_id.is_some();
        let session_id = match (&chat.state.session_id, resumed) {
            (Some(id), true) => id.clone(),
            _ => new_session_id(),
        };
        chat.state.session_id = Some(session_id.clone());
        let prompt = turn_prompt(&messages);
        let model = chat.state.model.clone();
        let mut turn = RunningTurn {
            turn: n,
            pid: 0,
            started_at: now_ms(),
            messages: messages.iter().map(|m| m.id).collect(),
            session_id: session_id.clone(),
            resumed,
            model: model.clone(),
            stop_requested: false,
            spawn_error: None,
            task: agents::clip(&prompt, 120),
        };
        match spawn_turn(root, &chat.dir, &turn, &prompt) {
            Ok(pid) => turn.pid = pid,
            Err(e) => {
                let _ = std::fs::write(turn_file(&chat.dir, n, "exit"), "127\n");
                turn.spawn_error = Some(e);
            }
        }
        chat.push(
            Some(n),
            None,
            ChatEntryKind::TurnStart {
                messages: turn.messages.clone(),
                session_id,
                resumed,
                model,
            },
        );
        chat.state.running = Some(turn.clone());
        Ok(Some(turn))
    })?;
    emit_entries(root, &entries, emit);
    if turn.is_some() {
        emit_status(root, emit);
    }
    Ok(turn)
}

/// Find the `pons` binary for the chat's MCP server and the local runner:
/// `$PONS_BIN`, this process if it is `pons`, `pons` next to it (`ponsd`,
/// the app), else `pons` on PATH.
pub fn pons_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("PONS_BIN") {
        return PathBuf::from(bin);
    }
    if let Ok(exe) = std::env::current_exe() {
        if exe.file_stem().is_some_and(|s| s == "pons") {
            return exe;
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("pons");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("pons")
}

/// The repo's lanes directory (created, so Claude Code can be given it).
fn lanes_dir(root: &Path) -> PathBuf {
    let config = pons_core::config::RepoConfig::load(&root.join(".pons").join("config.toml")).ok();
    let dir = match config.as_ref().and_then(|c| c.lanes_dir.clone()) {
        Some(dir) => root.join(dir),
        None => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            let id = config.map(|c| c.repo_id).unwrap_or_default();
            home.join(".pons").join("lanes").join(id)
        }
    };
    let _ = std::fs::create_dir_all(&dir);
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

fn chat_actor(model: Option<&str>) -> String {
    match model {
        Some(m) => format!("agent:{CHAT_AGENT}@{m}"),
        None => format!("agent:{CHAT_AGENT}"),
    }
}

fn chat_thread(root: &Path) -> String {
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    format!("pons:chat/{name}")
}

/// A Claude Code permission rule path for an absolute directory (`//abs`).
fn rule_path(dir: &Path) -> String {
    format!("/{}/**", dir.display())
}

/// Claude Code settings for a turn: the pons MCP tools, reading anywhere and
/// editing only inside the lanes directory are allowed; with `dontAsk`
/// everything else (Bash, web, subagents) is refused. Edits to the main
/// checkout and the chat's self-tools are denied outright, so allow rules in
/// the user's own settings can't re-enable them.
pub(crate) fn claude_settings(root: &Path, lanes: &Path) -> Value {
    let mut allow: Vec<String> = ["mcp__pons", "Read", "Glob", "Grep", "LS", "TodoWrite"]
        .map(str::to_owned)
        .to_vec();
    let edit_tools = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
    for tool in edit_tools {
        allow.push(format!("{tool}({})", rule_path(lanes)));
    }
    let mut deny: Vec<String> = ["Bash", "WebFetch", "WebSearch", "Task", "Agent"]
        .map(str::to_owned)
        .to_vec();
    deny.extend(SELF_TOOLS.iter().map(|t| format!("mcp__pons__{t}")));
    if !lanes.starts_with(root) {
        for tool in edit_tools {
            deny.push(format!("{tool}({})", rule_path(root)));
        }
    }
    json!({
        "permissions": {
            "defaultMode": "dontAsk",
            "allow": allow,
            "deny": deny,
            "additionalDirectories": [lanes],
        }
    })
}

/// The MCP config that runs this machine's `pons mcp` for the repo.
pub(crate) fn mcp_config(root: &Path, model: Option<&str>) -> Value {
    let mut env = serde_json::Map::new();
    env.insert("PONS_ACTOR".into(), chat_actor(model).into());
    env.insert("PONS_THREAD".into(), chat_thread(root).into());
    env.insert("PONS_CHAT".into(), root_string(root).into());
    for key in ["PONS_HOME", "PONS_SOCKET", "PONS_DAEMON"] {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.into(), value.into());
        }
    }
    json!({
        "mcpServers": {
            "pons": {
                "type": "stdio",
                "command": pons_bin(),
                "args": ["mcp"],
                "env": env,
            }
        }
    })
}

/// The `claude` arguments for a turn (the prompt goes on stdin).
pub(crate) fn claude_args(root: &Path, turn: &RunningTurn) -> Vec<String> {
    let lanes = lanes_dir(root);
    let prompt = PROMPT
        .replace("{{repo}}", &root_string(root))
        .replace("{{lanes_dir}}", &lanes.to_string_lossy())
        .replace(
            "{{repo_name}}",
            &root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "dontAsk",
    ]
    .map(str::to_owned)
    .to_vec();
    args.push("--settings".into());
    args.push(claude_settings(root, &lanes).to_string());
    args.push("--append-system-prompt".into());
    args.push(prompt);
    if let Some(model) = &turn.model {
        args.push("--model".into());
        args.push(model.clone());
    }
    args.push(if turn.resumed {
        "--resume".into()
    } else {
        "--session-id".into()
    });
    args.push(turn.session_id.clone());
    // Variadic, so it goes last: nothing after it can be taken for a config.
    args.push("--strict-mcp-config".into());
    args.push("--mcp-config".into());
    args.push(mcp_config(root, turn.model.as_deref()).to_string());
    args
}

/// Start `claude` (or `$PONS_CLAUDE`) for a turn in the background, writing
/// to the turn's log.
/// Returns the wrapper's pid (its own process group).
fn spawn_turn(root: &Path, dir: &Path, turn: &RunningTurn, prompt: &str) -> Result<u32, String> {
    let n = turn.turn;
    let log = turn_file(dir, n, "log");
    let exit = turn_file(dir, n, "exit");
    let prompt_file = turn_file(dir, n, "prompt");
    let _ = std::fs::remove_file(&exit);
    std::fs::write(&prompt_file, prompt).map_err(|e| format!("writing prompt: {e}"))?;
    let out = File::create(&log).map_err(|e| format!("creating turn log: {e}"))?;
    pons_core::broker::restrict(&log);
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(
            "\"$@\" < \"$PONS_CHAT_PROMPT\"; echo $? > \"$PONS_AGENT_EXIT.tmp\" && mv \"$PONS_AGENT_EXIT.tmp\" \"$PONS_AGENT_EXIT\"",
        )
        .arg("sh")
        .arg(std::env::var_os("PONS_CLAUDE").unwrap_or_else(|| "claude".into()))
        .args(claude_args(root, turn))
        .current_dir(root)
        .env("PONS_CHAT_PROMPT", &prompt_file)
        .env("PONS_AGENT_EXIT", &exit)
        .env("PONS_ACTOR", chat_actor(turn.model.as_deref()))
        .env("PONS_THREAD", chat_thread(root))
        .env("PONS_CHAT", root)
        // Started from inside a Claude Code session (the CLI run by an
        // agent), claude would otherwise think it's nested.
        .env_remove("CLAUDECODE")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let child = command
        .spawn()
        .map_err(|e| format!("could not start claude: {e}"))?;
    Ok(child.id())
}

/// Follow a turn's raw log into the transcript until the process exits, then
/// record how it ended. Resumes where an earlier runner left off.
fn follow(root: &Path, turn: RunningTurn, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = chat_dir(root);
    let n = turn.turn;
    let log_path = turn_file(&dir, n, "log");
    let exit_path = turn_file(&dir, n, "exit");
    // Lines an earlier runner already put in the transcript.
    let done: Option<u64> = read_entries(&dir)
        .iter()
        .filter(|e| e.turn == Some(n))
        .filter_map(|e| e.line)
        .max();
    let mut parser = StreamParser::default();
    let mut offset = 0u64;
    let mut line_no = 0u64;
    let mut pending: Vec<u8> = Vec::new();
    loop {
        // Look before reading, so the last read sees everything written
        // before the exit.
        let finished = exit_path.exists() || turn.pid == 0 || !pid_alive(turn.pid);
        let mut chunk = Vec::new();
        if let Ok(mut file) = File::open(&log_path)
            && file.seek(SeekFrom::Start(offset)).is_ok()
        {
            let _ = file.read_to_end(&mut chunk);
        }
        offset += chunk.len() as u64;
        pending.extend_from_slice(&chunk);
        let mut lines: Vec<String> = Vec::new();
        while let Some(i) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            lines.push(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned());
        }
        if finished && !pending.is_empty() {
            lines.push(String::from_utf8_lossy(&std::mem::take(&mut pending)).into_owned());
        }
        let mut batch: Vec<(u64, ChatEntryKind)> = Vec::new();
        for line in lines {
            let kinds = parser.line(&line);
            if done.is_none_or(|d| line_no > d) {
                batch.extend(kinds.into_iter().map(|k| (line_no, k)));
            }
            line_no += 1;
        }
        if !batch.is_empty() {
            let (_, entries) = update(root, |chat| {
                for (line, kind) in batch {
                    chat.push(Some(n), Some(line), kind);
                }
                Ok(())
            })?;
            emit_entries(root, &entries, emit);
        }
        if finished {
            break;
        }
        std::thread::sleep(POLL);
    }
    finish(root, &turn, &parser, emit)
}

/// Record a finished turn: its end entry, cost record and the session.
fn finish(
    root: &Path,
    turn: &RunningTurn,
    parser: &StreamParser,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let dir = chat_dir(root);
    let n = turn.turn;
    let raw = std::fs::read(turn_file(&dir, n, "log")).unwrap_or_default();
    let raw = String::from_utf8_lossy(&raw);
    let parsed = parse_usage(&raw);
    let exit_code: Option<i32> = std::fs::read_to_string(turn_file(&dir, n, "exit"))
        .ok()
        .and_then(|c| c.trim().parse().ok());
    let ended = now_ms();
    let duration_ms = (ended - turn.started_at).max(0) as u64;
    let model = parser
        .model
        .clone()
        .or(parsed.model.clone())
        .or(turn.model.clone());
    let (_, entries) = update(root, |chat| {
        let stopped = chat
            .state
            .running
            .as_ref()
            .is_some_and(|r| r.turn == n && r.stop_requested);
        let error = if stopped {
            None
        } else if let Some(e) = &turn.spawn_error {
            Some(e.clone())
        } else if parsed.is_error {
            Some(
                parsed
                    .answer
                    .clone()
                    .unwrap_or_else(|| "Claude Code reported an error".into()),
            )
        } else if exit_code != Some(0) {
            let stderr: Vec<&str> = raw
                .lines()
                .filter(|l| serde_json::from_str::<Value>(l.trim()).is_err())
                .filter(|l| !l.trim().is_empty())
                .collect();
            let tail = stderr[stderr.len().saturating_sub(5)..].join("\n");
            Some(match (exit_code, tail.is_empty()) {
                (Some(c), true) => format!("claude exited with code {c}"),
                (None, true) => "the turn's process went away".to_owned(),
                (_, false) => tail,
            })
        } else {
            None
        };
        if parser.session_id.is_some() {
            chat.state.session_started = true;
            if let Some(id) = &parser.session_id {
                chat.state.session_id = Some(id.clone());
            }
        }
        chat.state.cost_usd += parsed.usage.cost_usd.unwrap_or(0.0);
        chat.state.total_tokens += parsed.usage.total_tokens().unwrap_or(0);
        chat.state.running = None;
        let record = AgentRunRecord {
            id: format!(
                "chat-{}-{n}",
                chat.dir
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            lane: CHAT_LANE.to_owned(),
            change_id: String::new(),
            agent: CHAT_AGENT.to_owned(),
            model: model.clone(),
            kind: "chat".to_owned(),
            task: turn.task.clone(),
            started_at: turn.started_at / 1000,
            ended_at: Some(ended / 1000),
            duration_ms: Some(duration_ms),
            exit_code,
            usage: parsed.usage.clone(),
        };
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(chat.dir.join("turns.jsonl"))
            .map_err(|e| format!("opening turns.jsonl: {e}"))?;
        writeln!(file, "{}", serde_json::to_string(&record).unwrap())
            .map_err(|e| format!("writing turns.jsonl: {e}"))?;
        chat.push(
            Some(n),
            None,
            ChatEntryKind::TurnEnd {
                exit_code,
                stopped,
                error,
                duration_ms,
                usage: parsed.usage.clone(),
                model: model.clone(),
                result: parsed.answer.clone(),
            },
        );
        Ok(())
    })?;
    emit_entries(root, &entries, emit);
    emit_status(root, emit);
    Ok(())
}

/// Store finished turns' cost in the repo's metadata, as agent `main-chat`
/// (so `pons cost` counts them). Best effort.
pub(crate) fn sync_runs(repo: &pons_engine::PonsRepo) {
    let root = repo.root();
    if !chat_dir(root).join("turns.jsonl").exists() {
        return;
    }
    let _ = update(root, |chat| {
        let text = std::fs::read_to_string(chat.dir.join("turns.jsonl")).unwrap_or_default();
        let records: Vec<&str> = text.lines().collect();
        while chat.state.recorded_turns < records.len() {
            let line = records[chat.state.recorded_turns];
            if let Ok(record) = serde_json::from_str::<AgentRunRecord>(line)
                && repo.record_run(&record).is_err()
            {
                break;
            }
            chat.state.recorded_turns += 1;
        }
        Ok(())
    });
}

/// Turns Claude Code's stream-json into transcript entries, line by line.
#[derive(Debug, Default)]
pub(crate) struct StreamParser {
    /// tool_use id -> tool name, to name results.
    tools: HashMap<String, String>,
    /// From the `system`/`init` event: the session actually used.
    pub session_id: Option<String>,
    pub model: Option<String>,
}

fn truncate(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let cut = (0..=max)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    (text[..cut].to_owned(), true)
}

impl StreamParser {
    pub fn line(&mut self, line: &str) -> Vec<ChatEntryKind> {
        let trimmed = line.trim();
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            if trimmed.is_empty() {
                return Vec::new();
            }
            return vec![ChatEntryKind::Stderr {
                text: line.trim_end().to_owned(),
            }];
        };
        let str_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        // Subagent traffic (not allowed by default, but be safe) stays out.
        if event
            .get("parent_tool_use_id")
            .is_some_and(|p| !p.is_null())
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        match event.get("type").and_then(Value::as_str) {
            Some("system") if event.get("subtype").and_then(Value::as_str) == Some("init") => {
                if let Some(id) = str_at(&event, "session_id") {
                    self.session_id = Some(id);
                }
                if let Some(m) = str_at(&event, "model") {
                    self.model = Some(m);
                }
            }
            Some("assistant") => {
                for item in event["message"]["content"].as_array().into_iter().flatten() {
                    match item.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = str_at(item, "text")
                                && !t.trim().is_empty()
                            {
                                out.push(ChatEntryKind::Assistant { text: t });
                            }
                        }
                        Some("tool_use") => {
                            let id = str_at(item, "id").unwrap_or_default();
                            let name = str_at(item, "name").unwrap_or_else(|| "tool".into());
                            self.tools.insert(id.clone(), name.clone());
                            let mut input = item.get("input").cloned().unwrap_or(Value::Null);
                            let serialized = input.to_string();
                            if serialized.len() > INPUT_MAX {
                                input = json!({
                                    "_truncated": truncate(&serialized, INPUT_MAX).0,
                                });
                            }
                            out.push(ChatEntryKind::ToolCall { id, name, input });
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for item in event["message"]["content"].as_array().into_iter().flatten() {
                    if item.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let id = str_at(item, "tool_use_id").unwrap_or_default();
                    let text = match &item["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(parts) => parts
                            .iter()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    let (text, truncated) = truncate(&text, RESULT_MAX);
                    out.push(ChatEntryKind::ToolResult {
                        name: self.tools.get(&id).cloned(),
                        id,
                        is_error: item.get("is_error").and_then(Value::as_bool) == Some(true),
                        text,
                        truncated,
                    });
                }
            }
            _ => {}
        }
        out
    }
}

/// One entry as readable text (empty for entries not worth a line).
pub fn render_entry(entry: &ChatEntry) -> String {
    match &entry.entry {
        ChatEntryKind::User { text, from } => format!("[{from}] {text}"),
        ChatEntryKind::Event { text, source } => format!("[event: {source}] {text}"),
        ChatEntryKind::TurnStart { resumed, .. } => format!(
            "— turn {} started{}",
            entry.turn.unwrap_or(0),
            if *resumed { "" } else { " (new session)" }
        ),
        ChatEntryKind::Assistant { text } => text.trim_end().to_owned(),
        ChatEntryKind::ToolCall { name, input, .. } => {
            agents::tool_line(name.strip_prefix("mcp__pons__").unwrap_or(name), input)
        }
        ChatEntryKind::ToolResult { is_error, text, .. } => {
            if *is_error {
                format!("  ✗ {}", agents::clip(text, 160))
            } else {
                String::new()
            }
        }
        ChatEntryKind::Stderr { text } => format!("  stderr: {text}"),
        ChatEntryKind::TurnEnd {
            exit_code,
            stopped,
            error,
            duration_ms,
            usage,
            ..
        } => {
            let mut parts = Vec::new();
            if let Some(c) = usage.cost_usd {
                parts.push(format!("${c:.2}"));
            }
            parts.push(pons_core::runs::human_duration(*duration_ms));
            let how = if *stopped {
                "stopped".to_owned()
            } else if let Some(e) = error {
                format!("failed ({})", agents::clip(e, 200))
            } else if *exit_code == Some(0) {
                "finished".to_owned()
            } else {
                format!("exit {exit_code:?}")
            };
            format!(
                "— turn {} {how}: {}",
                entry.turn.unwrap_or(0),
                parts.join(", ")
            )
        }
        ChatEntryKind::Notice { text } => format!("— {text}"),
    }
}

/// Start a detached `pons chat worker` for the repo if the chat needs a
/// runner (used when `ponsd` isn't running).
pub fn ensure_local_runner(root: &Path) -> Result<(), String> {
    if !needs_runner(root) {
        return Ok(());
    }
    let dir = chat_dir(root);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("worker.log"))
        .map_err(|e| format!("opening worker log: {e}"))?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let bin = pons_bin();
    let mut command = Command::new(&bin);
    command
        .args(["chat", "worker"])
        .current_dir(root)
        .env("PONS_DAEMON", "off")
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command
        .spawn()
        .map_err(|e| format!("could not start {} chat worker: {e}", bin.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Realistic Claude Code stream-json (trimmed): init, text + tool_use,
    /// tool_result, a stderr line, and the result with usage and cost.
    const STREAM: &str = r#"{"type":"system","subtype":"init","cwd":"/r","session_id":"11111111-2222-4333-8444-555555555555","tools":["Read","mcp__pons__pons_lane_new"],"mcp_servers":[{"name":"pons","status":"connected"}],"model":"claude-haiku-5-5","permissionMode":"dontAsk","apiKeySource":"none"}
{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"I'll make a lane for this."},{"type":"tool_use","id":"toolu_1","name":"mcp__pons__pons_lane_new","input":{"name":"hello","intent":"Add hello.txt"}}],"stop_reason":null,"usage":{"input_tokens":3,"output_tokens":40}},"parent_tool_use_id":null,"session_id":"11111111-2222-4333-8444-555555555555"}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_1","type":"tool_result","content":[{"type":"text","text":"{\"lane\":{\"name\":\"hello\",\"path\":\"/l/hello\"}}"}]}]},"parent_tool_use_id":null,"session_id":"11111111-2222-4333-8444-555555555555"}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"Write","input":{"file_path":"/r/hello.txt","content":"hi"}}]},"parent_tool_use_id":null}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Permission to use Write has been denied.","is_error":true,"tool_use_id":"toolu_2"}]},"parent_tool_use_id":null}
warning: something on stderr
{"type":"assistant","message":{"content":[{"type":"text","text":"Inner"}]},"parent_tool_use_id":"toolu_9"}
{"type":"assistant","message":{"content":[{"type":"text","text":"Done: landed hello."}]},"parent_tool_use_id":null}
{"type":"result","subtype":"success","is_error":false,"duration_ms":9000,"num_turns":4,"result":"Done: landed hello.","session_id":"11111111-2222-4333-8444-555555555555","total_cost_usd":0.0123,"usage":{"input_tokens":12,"output_tokens":300,"cache_read_input_tokens":5000,"cache_creation_input_tokens":800}}
"#;

    #[test]
    fn parses_stream_json_into_entries() {
        let mut p = StreamParser::default();
        let kinds: Vec<ChatEntryKind> = STREAM.lines().flat_map(|l| p.line(l)).collect();
        assert_eq!(
            p.session_id.as_deref(),
            Some("11111111-2222-4333-8444-555555555555")
        );
        assert_eq!(p.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(
            kinds,
            vec![
                ChatEntryKind::Assistant {
                    text: "I'll make a lane for this.".into()
                },
                ChatEntryKind::ToolCall {
                    id: "toolu_1".into(),
                    name: "mcp__pons__pons_lane_new".into(),
                    input: json!({"name":"hello","intent":"Add hello.txt"}),
                },
                ChatEntryKind::ToolResult {
                    id: "toolu_1".into(),
                    name: Some("mcp__pons__pons_lane_new".into()),
                    is_error: false,
                    text: r#"{"lane":{"name":"hello","path":"/l/hello"}}"#.into(),
                    truncated: false,
                },
                ChatEntryKind::ToolCall {
                    id: "toolu_2".into(),
                    name: "Write".into(),
                    input: json!({"file_path":"/r/hello.txt","content":"hi"}),
                },
                ChatEntryKind::ToolResult {
                    id: "toolu_2".into(),
                    name: Some("Write".into()),
                    is_error: true,
                    text: "Permission to use Write has been denied.".into(),
                    truncated: false,
                },
                ChatEntryKind::Stderr {
                    text: "warning: something on stderr".into()
                },
                ChatEntryKind::Assistant {
                    text: "Done: landed hello.".into()
                },
            ]
        );
        let usage = parse_usage(STREAM);
        assert_eq!(usage.usage.cost_usd, Some(0.0123));
        assert_eq!(usage.answer.as_deref(), Some("Done: landed hello."));
    }

    #[test]
    fn truncates_big_results_and_inputs() {
        let mut p = StreamParser::default();
        let big = "x".repeat(10_000);
        let line = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":big}]}});
        let kinds = p.line(&line.to_string());
        let ChatEntryKind::ToolResult {
            text, truncated, ..
        } = &kinds[0]
        else {
            panic!("{kinds:?}")
        };
        assert!(*truncated);
        assert_eq!(text.len(), RESULT_MAX);
        let line = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Write","input":{"content":big}}]}});
        let kinds = p.line(&line.to_string());
        let ChatEntryKind::ToolCall { input, .. } = &kinds[0] else {
            panic!()
        };
        assert!(input["_truncated"].as_str().unwrap().len() <= INPUT_MAX);
    }

    #[test]
    fn entries_round_trip_with_a_kind_tag() {
        let entry = ChatEntry {
            seq: 3,
            ts: 1,
            turn: Some(2),
            line: None,
            entry: ChatEntryKind::User {
                text: "hi".into(),
                from: "human:me".into(),
            },
        };
        let text = serde_json::to_string(&entry).unwrap();
        assert_eq!(
            text,
            r#"{"seq":3,"ts":1,"turn":2,"kind":"user","text":"hi","from":"human:me"}"#
        );
        assert_eq!(serde_json::from_str::<ChatEntry>(&text).unwrap(), entry);
    }

    #[test]
    fn merges_queued_messages_into_one_prompt() {
        let m = |id, text: &str, source: &str| QueuedMessage {
            id,
            text: text.into(),
            from: "human:me".into(),
            source: source.into(),
            at: 0,
        };
        assert_eq!(turn_prompt(&[m(1, "one", "user")]), "one");
        let merged = turn_prompt(&[m(1, "one", "user"), m(2, "checks failed", "event")]);
        assert!(merged.starts_with("2 messages arrived"));
        assert!(merged.contains("1. one"));
        assert!(merged.contains("2. [Pons event] checks failed"));
    }

    #[test]
    fn settings_allow_lane_edits_and_deny_the_rest() {
        let s = claude_settings(Path::new("/r/app"), Path::new("/home/.pons/lanes/x"));
        let allow = s["permissions"]["allow"].as_array().unwrap();
        let deny = s["permissions"]["deny"].as_array().unwrap();
        assert!(allow.contains(&json!("mcp__pons")));
        assert!(allow.contains(&json!("Edit(//home/.pons/lanes/x/**)")));
        assert!(deny.contains(&json!("Bash")));
        assert!(deny.contains(&json!("Edit(//r/app/**)")));
        assert!(deny.contains(&json!("mcp__pons__pons_chat_send")));
        assert_eq!(s["permissions"]["defaultMode"], "dontAsk");
        // Lanes inside the repo: don't deny edits to the repo (it would
        // cover the lanes too).
        let s = claude_settings(Path::new("/r/app"), Path::new("/r/app/.lanes"));
        let deny = s["permissions"]["deny"].as_array().unwrap();
        assert!(!deny.contains(&json!("Edit(//r/app/**)")));
    }

    /// Point `PONS_HOME` at a temp dir for the tests that store chats (only
    /// these tests in this crate read it).
    fn temp_home() -> &'static Path {
        static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        HOME.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            // SAFETY: set once, before any test reads it.
            unsafe { std::env::set_var("PONS_HOME", dir.path()) };
            dir
        })
        .path()
    }

    #[test]
    fn messages_queue_behind_a_running_turn_and_stop_kills_it() {
        let root = temp_home().join("repo-queue");
        std::fs::create_dir_all(&root).unwrap();
        let first = send(
            &root,
            &ChatSendOptions {
                text: "first".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!first.queued);
        assert_eq!(first.status.queued, 1);
        assert!(needs_runner(&root));
        assert!(send(&root, &ChatSendOptions::default()).is_err());

        // Pretend a turn took the first message and is running `sleep`.
        let mut sleeper = Command::new("sleep");
        sleeper.arg("30");
        {
            use std::os::unix::process::CommandExt as _;
            sleeper.process_group(0);
        }
        let mut child = sleeper.spawn().unwrap();
        update(&root, |chat| {
            let messages: Vec<u64> = chat.state.queue.drain(..).map(|m| m.id).collect();
            chat.state.turns = 1;
            chat.state.running = Some(RunningTurn {
                turn: 1,
                pid: child.id(),
                started_at: now_ms(),
                messages,
                session_id: "s".into(),
                resumed: false,
                model: None,
                stop_requested: false,
                spawn_error: None,
                task: "first".into(),
            });
            Ok(())
        })
        .unwrap();
        let second = send(
            &root,
            &ChatSendOptions {
                text: "second".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(second.queued);
        assert_eq!(second.id, first.id + 1);
        assert!(reset(&root).is_err(), "reset is refused while a turn runs");

        let status = stop(&root, false).unwrap();
        assert_eq!(status.queued, 1, "stop keeps queued messages");
        assert_eq!(child.wait().unwrap().code(), None, "killed by a signal");
        assert_eq!(
            std::fs::read_to_string(turn_file(&chat_dir(&root), 1, "exit")).unwrap(),
            "143\n"
        );
        // The runner records the stopped turn, then runs the queued message
        // (here with no `claude` on PATH, so that turn fails to start).
        let emitted = std::sync::Mutex::new(Vec::new());
        // SAFETY: only this test in the crate reads PONS_CLAUDE.
        unsafe { std::env::set_var("PONS_CLAUDE", "/nonexistent/claude") };
        drain(&root, &|v| emitted.lock().unwrap().push(v)).unwrap();
        let entries = log(&root, None, None, None).entries;
        let ends: Vec<&ChatEntryKind> = entries
            .iter()
            .map(|e| &e.entry)
            .filter(|k| matches!(k, ChatEntryKind::TurnEnd { .. }))
            .collect();
        assert!(matches!(
            ends[0],
            ChatEntryKind::TurnEnd { stopped: true, .. }
        ));
        assert!(matches!(
            ends[1],
            ChatEntryKind::TurnEnd { stopped: false, exit_code: Some(c), .. } if *c != 0
        ));
        let status = super::status(&root);
        assert!(!status.running);
        assert_eq!(status.queued, 0);
        assert_eq!(status.turns, 2);
        assert!(!emitted.lock().unwrap().is_empty());

        // Clearing the queue drops messages and says so.
        send(
            &root,
            &ChatSendOptions {
                text: "third".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stop(&root, true).unwrap().queued, 0);
        let last = log(&root, None, Some(1), None).entries;
        assert!(
            matches!(&last[0].entry, ChatEntryKind::Notice { text } if text.contains("dropped 1"))
        );
        let reset = reset(&root).unwrap();
        assert!(reset.session_id.is_none());
        assert_eq!(
            log(&root, None, None, None).entries.len(),
            1,
            "fresh transcript"
        );
    }

    #[test]
    fn session_ids_are_uuids() {
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, new_session_id());
    }
}
