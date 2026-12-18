//! `!` commands (#147): shell commands a person runs from a chat, as
//! themselves, in the chat's directory (the repo root for the main chat, the
//! lane for a lane agent's chat). They come from the composer (`!npm test`),
//! a code block's Run here, `pons chat run` or `pons_chat_run`.
//!
//! - **Owner actions.** Only `human:` actors run them; the chat's and lane
//!   agents' MCP servers refuse the tools and the approval policy denies
//!   them. They don't go through agent approvals.
//! - **The process** is the user's login shell (`$SHELL -lc <command>`, so
//!   PATH has Homebrew, `npx` and the rest) under an `sh` wrapper in its own
//!   process group that writes an exit file, with its output going to a file:
//!   it keeps running past the request (and the turn) until it exits or is
//!   stopped. Files: `<chat dir>/shell/<id>.json` ([`ShellCommand`]),
//!   `<id>.log`, `<id>.exit`. The id is the `seq` of its `shell` entry.
//! - **The transcript** gets a `shell` entry when it starts, `shell_output`
//!   chunks (ANSI escapes stripped) as output arrives, up to [`STREAM_MAX`]
//!   bytes per command (the rest stays in the log: [`output`] reads it), and
//!   `shell_end` with the exit code. Whoever looks brings it up to date:
//!   `ponsd` follows running commands ([`follow`]) and streams the entries on
//!   `/v1/events`; without it, reading the chat's log does ([`try_catch_up`]).
//! - **The agent's next turn** sees what ran: the next message queued in the
//!   chat carries the commands' status and output tail ([`context_in`]),
//!   like Claude Code's bash mode. A command doesn't start a turn itself.
//! - **Stop** TERMs the process group, then KILLs it after [`STOP_GRACE`].
//!   `ponsd` stops every command it knows of when it shuts down.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_platform::process::{self, pid_alive};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{ChatEntry, ChatEntryKind, now_ms};

/// Output streamed into the transcript per command; the rest is in its log.
pub const STREAM_MAX: u64 = 64 * 1024;
/// The most [`output`] returns at once (the tail, or from an offset).
pub const OUTPUT_MAX: u64 = 1024 * 1024;
/// Output given to the agent's next turn per command (the tail).
pub const CONTEXT_MAX: usize = 4000;
/// All commands' context in one message, at most.
const CONTEXT_TOTAL_MAX: usize = 16_000;
/// The tail `shell_end` carries when the output went past [`STREAM_MAX`].
const TAIL_MAX: usize = 4000;
/// How long a stopped command gets between TERM and KILL.
pub const STOP_GRACE: Duration = Duration::from_secs(3);
const FOLLOW_POLL: Duration = Duration::from_millis(250);

/// The wrapper (not on Windows): runs the login shell with the command, then records its exit
/// code (`$0` is the shell, `$1` the command, `$2` the exit file).
#[cfg(not(windows))]
const WRAPPER: &str = "\"$0\" -lc \"$1\"; echo $? > \"$2.tmp\" && mv \"$2.tmp\" \"$2\"";

/// One `!` command (`<chat dir>/shell/<id>.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShellCommand {
    /// The `seq` of its `shell` entry.
    pub id: u64,
    pub command: String,
    /// Where it runs: the repo root, or the lane's directory.
    pub cwd: String,
    /// The repo root.
    pub repo: String,
    /// The lane whose agent chat it belongs to (`None`: the main chat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// The person who ran it, `human:<name>`.
    pub by: String,
    /// The wrapper's pid, which is also the process group.
    pub pid: u32,
    /// Unix milliseconds.
    pub started_at: i64,
    /// Until its `shell_end` entry is written.
    pub running: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Someone stopped it (or `ponsd` did, shutting down).
    #[serde(default)]
    pub stopped: bool,
    /// Unix milliseconds.
    #[serde(default)]
    pub ended_at: Option<i64>,
    /// Output so far, in bytes.
    #[serde(default)]
    pub bytes: u64,
    /// Bytes of output already in the transcript.
    #[serde(default)]
    pub streamed: u64,
    /// What the agent was last told about it: `running` or `ended`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<String>,
    /// Why it ended other than by exiting (e.g. `ponsd` shut down).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `chat_run_output`: a command and (part of) its output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellOutput {
    pub command: ShellCommand,
    /// Output from `offset` (ANSI escapes stripped).
    pub output: String,
    /// The byte offset in the raw output where `output` starts.
    pub offset: u64,
    /// Where the next read should start (the end of what was returned).
    pub next_offset: u64,
    /// Whether output before `offset` was left out.
    pub truncated: bool,
}

/// Whose chat a command belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    /// The repo's main chat (runs in the repo root).
    Main(PathBuf),
    /// A lane agent's chat (runs in the lane).
    Lane(PathBuf, String),
}

impl Target {
    /// The main chat when `lane` is empty or missing.
    pub fn new(root: &Path, lane: Option<&str>) -> Target {
        match lane.map(str::trim).filter(|l| !l.is_empty()) {
            Some(lane) => Target::Lane(root.to_owned(), lane.to_owned()),
            None => Target::Main(root.to_owned()),
        }
    }

    pub fn root(&self) -> &Path {
        match self {
            Target::Main(root) | Target::Lane(root, _) => root,
        }
    }

    pub fn lane(&self) -> Option<&str> {
        match self {
            Target::Main(_) => None,
            Target::Lane(_, lane) => Some(lane),
        }
    }

    /// The chat's directory.
    pub fn dir(&self) -> PathBuf {
        match self {
            Target::Main(root) => super::chat_dir(root),
            Target::Lane(root, lane) => crate::agent_chat::agent_chat_dir(root, lane),
        }
    }

    /// Change the chat under its lock; returns `f`'s result and the entries
    /// it appended.
    pub(crate) fn update<T>(
        &self,
        f: impl FnOnce(&mut dyn Entries, &Path) -> Result<T, String>,
    ) -> Result<(T, Vec<ChatEntry>), String> {
        match self {
            Target::Main(root) => super::update(root, |chat| {
                let dir = chat.dir.clone();
                f(chat, &dir)
            }),
            Target::Lane(..) => {
                let dir = self.dir();
                crate::agent_chat::with_entries(&dir, |chat| f(chat, &dir))
            }
        }
    }

    /// Send entries out as events: `chat` events for the main chat (as its
    /// runner does), `agent_chat` events (with the lane) for a lane's.
    pub fn emit(&self, entries: &[ChatEntry], emit: &dyn Fn(Value)) {
        match self {
            Target::Main(root) => super::emit_entries(root, entries, emit),
            Target::Lane(root, lane) => {
                for entry in entries {
                    emit(json!({
                        "type": "agent_chat",
                        "event": "entry",
                        "repo": root.to_string_lossy(),
                        "lane": lane,
                        "entry": entry,
                    }));
                }
            }
        }
    }

    /// The directory commands run in.
    fn cwd(&self) -> Result<PathBuf, String> {
        let path = match self {
            Target::Main(root) => root.clone(),
            Target::Lane(root, lane) => crate::agent_chat::shell_dir_for(root, lane)?,
        };
        if !path.is_dir() {
            return Err(format!("{} isn't a directory any more", path.display()));
        }
        Ok(path)
    }
}

/// A chat whose lock is held: what a command needs to add entries.
pub(crate) trait Entries {
    /// The `seq` the next entry gets.
    fn next_seq(&self) -> u64;
    fn push_entry(&mut self, entry: ChatEntryKind) -> u64;
}

fn shell_dir(dir: &Path) -> PathBuf {
    dir.join("shell")
}

fn meta_path(dir: &Path, id: u64) -> PathBuf {
    shell_dir(dir).join(format!("{id}.json"))
}

fn log_path(dir: &Path, id: u64) -> PathBuf {
    shell_dir(dir).join(format!("{id}.log"))
}

fn exit_path(dir: &Path, id: u64) -> PathBuf {
    shell_dir(dir).join(format!("{id}.exit"))
}

fn read_meta(dir: &Path, id: u64) -> Option<ShellCommand> {
    std::fs::read_to_string(meta_path(dir, id))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn write_meta(dir: &Path, cmd: &ShellCommand) -> Result<(), String> {
    let path = meta_path(dir, cmd.id);
    let tmp = path.with_extension("json.tmp");
    pons_platform::private::write(&tmp, serde_json::to_string_pretty(cmd).unwrap())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("saving {}: {e}", path.display()))
}

/// The chat's commands, oldest first.
pub fn list(dir: &Path) -> Vec<ShellCommand> {
    let mut ids: Vec<u64> = std::fs::read_dir(shell_dir(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            name.to_str()?.strip_suffix(".json")?.parse().ok()
        })
        .collect();
    ids.sort_unstable();
    ids.into_iter()
        .filter_map(|id| read_meta(dir, id))
        .collect()
}

/// The chat's commands still running (no `shell_end` yet).
pub fn running(dir: &Path) -> Vec<ShellCommand> {
    list(dir).into_iter().filter(|c| c.running).collect()
}

fn exit_code(dir: &Path, id: u64) -> Option<i32> {
    std::fs::read_to_string(exit_path(dir, id))
        .ok()
        .and_then(|t| t.trim().parse().ok())
}

/// Whether the process has ended (its exit file is there, or it's gone).
fn ended(dir: &Path, cmd: &ShellCommand) -> bool {
    exit_path(dir, cmd.id).exists() || !pid_alive(cmd.pid)
}

fn local_user() -> String {
    pons_core::Actor::human(pons_platform::user_name()).to_string()
}

/// `!` commands are a person's: refuse anyone else.
fn check_person(by: &str) -> Result<(), String> {
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only a person runs ! commands (not {by}); agents ask through approvals instead"
        ));
    }
    Ok(())
}

/// The user's login shell: `$SHELL`, else zsh on macOS, else `sh`.
pub fn login_shell() -> PathBuf {
    if let Some(shell) = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|s| s.is_absolute() && s.exists())
    {
        return shell;
    }
    let zsh = Path::new("/bin/zsh");
    if cfg!(target_os = "macos") && zsh.exists() {
        return zsh.to_owned();
    }
    PathBuf::from("/bin/sh")
}

/// Why [`run`] refuses a command that reads a password (L135/#246).
pub const NEEDS_PASSWORD: &str = "it asks for a password, which needs a terminal: \
     use Open in Terminal (or run it in your own terminal)";

/// Whether any command in `command` (one per line, or joined by `&&`, `||`,
/// `;`, `|`, `(`) reads a password from the terminal: `sudo`, `su`, `doas`
/// or `passwd`. A `!` command has no terminal, so those fail with "a
/// terminal is required to read the password". The desktop and phone hide
/// Run here on the same blocks (`passwordRules.ts`, mobile `Markdown.tsx`).
pub fn needs_password(command: &str) -> bool {
    const PASSWORD: [&str; 4] = ["sudo", "su", "doas", "passwd"];
    const PREFIXES: [&str; 9] = [
        "exec", "time", "command", "nohup", "env", "then", "do", "else", "!",
    ];
    let parts = command
        .replace("$(", "\n")
        .replace("&&", "\n")
        .replace("||", "\n");
    parts
        .split(['\n', ';', '|', '&', '(', ')', '{', '}', '`'])
        .any(|part| {
            let word = part
                .split_whitespace()
                .find(|w| !(PREFIXES.contains(w) || is_assignment(w)));
            word.is_some_and(|w| PASSWORD.contains(&w.rsplit('/').next().unwrap_or(w)))
        })
}

/// `NAME=value`: an environment assignment before a command.
pub(crate) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Run `command` as `by` (a person; default the local user) in the chat's
/// directory. Returns at once; the command keeps running in the background.
pub fn run(target: &Target, command: &str, by: Option<&str>) -> Result<ShellCommand, String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("the command is empty".into());
    }
    let by = by
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(local_user);
    check_person(&by)?;
    launch(target, command, by, target.cwd()?, false)
}

pub(super) fn background(
    root: &Path,
    cwd: &Path,
    command: &str,
    actor: &str,
) -> Result<ShellCommand, String> {
    if command.trim().is_empty() || !actor.starts_with("agent:") {
        return Err("Expected an agent command".into());
    }
    launch(
        &Target::new(root, None),
        command,
        actor.to_owned(),
        cwd.to_owned(),
        true,
    )
}

fn launch(
    target: &Target,
    command: &str,
    by: String,
    cwd: PathBuf,
    restricted: bool,
) -> Result<ShellCommand, String> {
    if needs_password(command) {
        return Err(NEEDS_PASSWORD.into());
    }
    let (cmd, _) = target.update(|chat, dir| {
        let id = chat.next_seq();
        std::fs::create_dir_all(shell_dir(dir)).map_err(|e| format!("creating shell dir: {e}"))?;
        let pid = spawn(dir, id, command, &cwd, &by, restricted)?;
        let cmd = ShellCommand {
            id,
            command: command.to_owned(),
            cwd: cwd.to_string_lossy().into_owned(),
            repo: target.root().to_string_lossy().into_owned(),
            lane: target.lane().map(str::to_owned),
            by: by.clone(),
            pid,
            started_at: now_ms(),
            running: true,
            exit_code: None,
            stopped: false,
            ended_at: None,
            bytes: 0,
            streamed: 0,
            told: None,
            note: None,
        };
        write_meta(dir, &cmd)?;
        let seq = chat.push_entry(start_kind(&cmd));
        debug_assert_eq!(seq, id);
        Ok(cmd)
    })?;
    Ok(cmd)
}

fn start_kind(cmd: &ShellCommand) -> ChatEntryKind {
    ChatEntryKind::Shell {
        id: cmd.id,
        command: cmd.command.clone(),
        cwd: cmd.cwd.clone(),
        by: cmd.by.clone(),
        lane: cmd.lane.clone(),
    }
}

/// The `shell` entry a command started with (`ponsd` sends it out as an
/// event after `chat_run`).
pub fn start_entry(cmd: &ShellCommand) -> ChatEntry {
    ChatEntry {
        seq: cmd.id,
        ts: cmd.started_at,
        turn: None,
        line: None,
        entry: start_kind(cmd),
    }
}

#[cfg(not(windows))]
fn wrapper(command: &str, exit: &Path) -> Result<Command, String> {
    let mut wrapper = Command::new("/bin/sh");
    wrapper
        .arg("-c")
        .arg(WRAPPER)
        .arg(login_shell())
        .arg(command)
        .arg(exit);
    Ok(wrapper)
}

/// Windows has no login shells: the machine's shell ([`pons_core::shell`])
/// runs it, with the PATH Pons itself has.
#[cfg(windows)]
fn wrapper(command: &str, exit: &Path) -> Result<Command, String> {
    process::Background {
        run: process::Run::Shell(pons_core::shell::configured()?, command),
        exit,
        exit_var: "PONS_SHELL_EXIT",
        stdin: None,
    }
    .command(&super::pons_bin())
}

fn spawn(
    dir: &Path,
    id: u64,
    command: &str,
    cwd: &Path,
    by: &str,
    restricted: bool,
) -> Result<u32, String> {
    let log = pons_platform::private::create(&log_path(dir, id))
        .map_err(|e| format!("creating log: {e}"))?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let exit = exit_path(dir, id);
    let _ = std::fs::remove_file(&exit);
    let mut child = if restricted {
        pons_platform::confine::readonly_background(command, &exit)?
    } else {
        wrapper(command, &exit)?
    };
    child
        .current_dir(cwd)
        // It runs as the person, not as a chat turn or an agent.
        .env("PONS_ACTOR", by)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    pons_platform::run_env::clear(&mut child);
    let mut child = process::spawn_detached(&mut child)
        .map_err(|e| format!("could not start the command: {e}"))?;
    let pid = child.id();
    // Reap the wrapper when it exits, so in a long-lived process it doesn't
    // linger as a zombie that still looks alive.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// Strip terminal escapes and carriage-return redraws from command output:
/// colours and cursor moves go, a line rewritten with `\r` keeps its last
/// version, other control characters (but tabs and newlines) go.
pub fn clean(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters, then a final byte in @..~.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: until BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                // Two-byte sequences (charset selection takes one more).
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\t' | '\r' => plain.push(c),
            c if c.is_control() => {}
            c => plain.push(c),
        }
    }
    // A carriage return redraws the line: keep what came after the last one.
    plain
        .split('\n')
        .map(|line| line.rsplit('\r').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Read `[from, to)` of a file.
fn read_range(path: &Path, from: u64, to: u64) -> Vec<u8> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    if to <= from || file.seek(SeekFrom::Start(from)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(to - from).read_to_end(&mut bytes);
    bytes
}

/// How many leading bytes are whole UTF-8 (an incomplete character at the
/// end waits for the rest).
fn complete_utf8(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => bytes.len(),
    }
}

/// The last `max` bytes of a command's output, cleaned.
fn tail_text(dir: &Path, id: u64, max: usize) -> (String, bool) {
    let path = log_path(dir, id);
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(max as u64);
    let bytes = read_range(&path, from, len);
    // Start at a character boundary.
    let skip = bytes
        .iter()
        .position(|b| (*b & 0xC0) != 0x80)
        .unwrap_or(bytes.len());
    (clean(&String::from_utf8_lossy(&bytes[skip..])), from > 0)
}

/// Whether a command has news for the transcript: output not streamed yet
/// (under the cap) or an end not recorded.
fn has_news(dir: &Path, cmd: &ShellCommand) -> bool {
    if !cmd.running {
        return false;
    }
    let len = std::fs::metadata(log_path(dir, cmd.id))
        .map(|m| m.len())
        .unwrap_or(0);
    (cmd.streamed < STREAM_MAX && len > cmd.streamed) || ended(dir, cmd)
}

/// Bring the chat's transcript up to date with its commands (the lock is
/// held): new output as `shell_output`, finished ones as `shell_end`.
/// Returns whether any is still running.
pub(crate) fn catch_up_in(dir: &Path, chat: &mut dyn Entries) -> Result<bool, String> {
    let mut any_running = false;
    for mut cmd in running(dir) {
        // Whether it has ended, before reading: then all its output is read.
        let done = ended(dir, &cmd);
        let log = log_path(dir, cmd.id);
        let len = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
        cmd.bytes = len;
        if cmd.streamed < STREAM_MAX && len > cmd.streamed {
            let end = len.min(STREAM_MAX);
            let bytes = read_range(&log, cmd.streamed, end);
            let take = if done || end == STREAM_MAX {
                bytes.len()
            } else {
                complete_utf8(&bytes)
            };
            cmd.streamed += take as u64;
            let text = clean(&String::from_utf8_lossy(&bytes[..take]));
            let capped = cmd.streamed >= STREAM_MAX && len > cmd.streamed;
            if !text.is_empty() || capped {
                chat.push_entry(ChatEntryKind::ShellOutput {
                    id: cmd.id,
                    text,
                    capped,
                });
            }
        }
        if done {
            let code = exit_code(dir, cmd.id);
            let ended_at = now_ms();
            let tail = (cmd.bytes > cmd.streamed).then(|| tail_text(dir, cmd.id, TAIL_MAX).0);
            chat.push_entry(ChatEntryKind::ShellEnd {
                id: cmd.id,
                exit_code: code,
                stopped: cmd.stopped,
                duration_ms: (ended_at - cmd.started_at).max(0) as u64,
                bytes: cmd.bytes,
                tail,
                note: cmd.note.clone(),
            });
            cmd.running = false;
            cmd.exit_code = code;
            cmd.ended_at = Some(ended_at);
        } else {
            any_running = true;
        }
        write_meta(dir, &cmd)?;
    }
    Ok(any_running)
}

fn needs_catch_up(dir: &Path) -> bool {
    running(dir).iter().any(|c| has_news(dir, c))
}

/// Bring the transcript up to date now, under the chat's lock.
fn catch_up(target: &Target) -> Result<(bool, Vec<ChatEntry>), String> {
    target.update(|chat, dir| catch_up_in(dir, chat))
}

fn follow_lock(dir: &Path) -> Result<File, String> {
    std::fs::create_dir_all(shell_dir(dir)).map_err(|e| e.to_string())?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(shell_dir(dir).join("follow.lock"))
        .map_err(|e| format!("opening shell follow lock: {e}"))
}

/// Whether the chat has running commands and nobody follows them.
pub fn needs_follower(target: &Target) -> bool {
    let dir = target.dir();
    if running(&dir).is_empty() {
        return false;
    }
    follow_lock(&dir).is_ok_and(|lock| lock.try_lock().is_ok())
}

/// Catch up unless a follower (`ponsd`) is on it: readers of the transcript
/// call this so it moves along without the daemon. Best effort.
pub fn try_catch_up(target: &Target) {
    let dir = target.dir();
    if !needs_catch_up(&dir) {
        return;
    }
    let Ok(lock) = follow_lock(&dir) else {
        return;
    };
    if lock.try_lock().is_ok() {
        let _ = catch_up(target);
    }
}

/// Follow the chat's running commands until none is left, streaming new
/// entries to `emit`. Returns at once if another follower holds the chat.
/// Blocking; `ponsd` runs it on a thread.
pub fn follow(target: &Target, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = target.dir();
    let lock = follow_lock(&dir)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(e)) => return Err(format!("locking shell follow: {e}")),
    }
    loop {
        let running = if needs_catch_up(&dir) {
            let (running, entries) = catch_up(target)?;
            target.emit(&entries, emit);
            running
        } else {
            !running(&dir).is_empty()
        };
        if !running {
            return Ok(());
        }
        std::thread::sleep(FOLLOW_POLL);
    }
}

/// Mark commands stopped (under the chat's lock) and TERM their groups, with
/// `end`. Marked first, so whoever records a command's end sees it was
/// stopped; one that couldn't be stopped is unmarked again. Returns the ones
/// signalled, and why the others weren't.
fn signal_stop(
    target: &Target,
    ids: &[u64],
    note: Option<&str>,
    end: &dyn Fn(u32) -> io::Result<()>,
) -> Result<(Vec<Signalled>, Vec<String>), String> {
    let (marked, _) = target.update(|_, dir| {
        let mut marked = Vec::new();
        for id in ids {
            let Some(mut cmd) = read_meta(dir, *id) else {
                continue;
            };
            if !cmd.running {
                continue;
            }
            cmd.stopped = true;
            cmd.note = note.map(str::to_owned);
            write_meta(dir, &cmd)?;
            marked.push(Signalled {
                target: target.clone(),
                id: *id,
                pid: cmd.pid,
            });
        }
        Ok(marked)
    })?;
    Ok(end_marked(marked, end))
}

/// A command marked stopped.
struct Signalled {
    target: Target,
    id: u64,
    pid: u32,
}

/// End commands marked stopped; unmark the ones that can't be.
fn end_marked(
    marked: Vec<Signalled>,
    end: &dyn Fn(u32) -> io::Result<()>,
) -> (Vec<Signalled>, Vec<String>) {
    let mut errors = Vec::new();
    let ended = marked
        .into_iter()
        .filter(|c| {
            let Err(e) = end(c.pid) else {
                return true;
            };
            errors.push(crate::stopping::failed(&format!("command {}", c.id), &e));
            let unmarked = c.target.update(|_, dir| {
                if let Some(mut cmd) = read_meta(dir, c.id).filter(|cmd| cmd.running) {
                    cmd.stopped = false;
                    cmd.note = None;
                    write_meta(dir, &cmd)?;
                }
                Ok(())
            });
            errors.extend(unmarked.err());
            false
        })
        .collect();
    (ended, errors)
}

/// KILL whatever is left of the groups after the grace period. Returns what
/// couldn't be.
fn finish_stop(commands: Vec<Signalled>) -> Vec<String> {
    let deadline = std::time::Instant::now() + STOP_GRACE;
    while commands.iter().any(|c| pid_alive(c.pid)) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Children that ignored TERM (or the group, once the wrapper is gone).
    end_marked(commands, &process::kill).1
}

/// Stop a command: TERM its process group, KILL it after [`STOP_GRACE`].
/// Its `shell_end` (stopped) follows. Stopping a finished command is a
/// no-op. An error if it can't be stopped: it's still running.
pub fn stop(target: &Target, id: u64) -> Result<ShellCommand, String> {
    stop_with(target, id, &process::terminate)
}

fn stop_with(
    target: &Target,
    id: u64,
    end: &dyn Fn(u32) -> io::Result<()>,
) -> Result<ShellCommand, String> {
    let dir = target.dir();
    let cmd = read_meta(&dir, id)
        .ok_or_else(|| format!("no command {id} in this chat (see the transcript)"))?;
    if !cmd.running {
        return Ok(cmd);
    }
    let (signalled, mut errors) = signal_stop(target, &[id], None, end)?;
    errors.extend(finish_stop(signalled));
    try_catch_up(target);
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    read_meta(&dir, id).ok_or_else(|| format!("command {id} went missing"))
}

/// A command and its output: the tail (up to [`OUTPUT_MAX`] bytes), or from
/// `offset` on (for following it).
pub fn output(target: &Target, id: u64, offset: Option<u64>) -> Result<ShellOutput, String> {
    try_catch_up(target);
    let dir = target.dir();
    let command = read_meta(&dir, id)
        .ok_or_else(|| format!("no command {id} in this chat (see the transcript)"))?;
    let path = log_path(&dir, id);
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let tail_from = len.saturating_sub(OUTPUT_MAX);
    let from = offset.unwrap_or(tail_from).min(len);
    let to = len.min(from + OUTPUT_MAX);
    let bytes = read_range(&path, from, to);
    let take = if command.running {
        complete_utf8(&bytes)
    } else {
        bytes.len()
    };
    Ok(ShellOutput {
        output: clean(&String::from_utf8_lossy(&bytes[..take])),
        offset: from,
        next_offset: from + take as u64,
        truncated: from > 0 && offset.is_none(),
        command,
    })
}

/// What the agent should hear about the chat's commands since it last did
/// (the lock is held): each new or finished command with its status and
/// output tail. Called when a message is queued, so it goes with that turn.
pub(crate) fn context_in(dir: &Path) -> Option<String> {
    let mut parts = Vec::new();
    let mut total = 0;
    for mut cmd in list(dir) {
        let done = !cmd.running || ended(dir, &cmd);
        match (done, cmd.told.as_deref()) {
            (_, Some("ended")) | (false, Some("running")) => continue,
            _ => {}
        }
        cmd.told = Some(if done { "ended" } else { "running" }.to_owned());
        let _ = write_meta(dir, &cmd);
        if total >= CONTEXT_TOTAL_MAX {
            continue;
        }
        let status = if !done {
            "still running".to_owned()
        } else if cmd.stopped {
            "stopped".to_owned()
        } else {
            match exit_code(dir, cmd.id).or(cmd.exit_code) {
                Some(code) => format!("exit code {code}"),
                None => "ended without an exit code".to_owned(),
            }
        };
        let (tail, cut) = tail_text(dir, cmd.id, CONTEXT_MAX);
        let tail = tail.trim_end();
        let body = if tail.is_empty() {
            "(no output)".to_owned()
        } else {
            format!(
                "{}```\n{}\n```",
                if cut { "(output cut to its end)\n" } else { "" },
                tail.replace("```", "ˋˋˋ")
            )
        };
        let part = format!("$ {}\n(in {}; {status})\n{body}", cmd.command, cmd.cwd);
        total += part.len();
        parts.push(part);
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "[The person ran these shell commands themselves in this chat (`!` commands) since your last turn. \
They ran as the person, not through you; you don't need to run them again.]\n\n{}",
        parts.join("\n\n")
    ))
}

/// Every chat with a command still running (by its files under the Pons
/// home), so `ponsd` can follow them after a restart and stop them when it
/// shuts down.
pub fn unfinished() -> Vec<Target> {
    let home = pons_core::registry::pons_home();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for parent in [home.join("chat"), home.join("agents").join("chats")] {
        for entry in std::fs::read_dir(&parent).into_iter().flatten().flatten() {
            for cmd in running(&entry.path()) {
                let target = Target::new(Path::new(&cmd.repo), cmd.lane.as_deref());
                if seen.insert(target.clone()) {
                    out.push(target);
                }
            }
        }
    }
    out
}

/// Stop every running command (`ponsd` shutting down) and record their
/// ends, sent to `emit`.
pub fn stop_all(emit: &dyn Fn(Value)) {
    let mut all = Vec::new();
    let mut failed = Vec::new();
    for target in unfinished() {
        let ids: Vec<u64> = running(&target.dir()).iter().map(|c| c.id).collect();
        match signal_stop(
            &target,
            &ids,
            Some("stopped when Pons shut down"),
            &process::terminate,
        ) {
            Ok((signalled, errors)) => {
                all.extend(signalled);
                failed.extend(errors);
            }
            Err(e) => failed.push(e),
        }
    }
    failed.extend(finish_stop(all));
    for e in failed {
        eprintln!("ponsd: {e}");
    }
    for target in unfinished() {
        if let Ok((_, entries)) = catch_up(&target) {
            target.emit(&entries, emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_escapes_and_redraws() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m done"), "red done");
        assert_eq!(clean("a\r\nb\n"), "a\nb\n");
        assert_eq!(clean("10%\r50%\r100%\nok"), "100%\nok");
        assert_eq!(clean("\u{1b}]0;title\u{7}x"), "x");
        assert_eq!(clean("tab\there\u{8}"), "tab\there");
    }

    #[test]
    fn utf8_waits_for_whole_characters() {
        let s = "é".as_bytes();
        assert_eq!(complete_utf8(&s[..1]), 0);
        assert_eq!(complete_utf8(s), 2);
        assert_eq!(complete_utf8(b"abc"), 3);
    }

    #[test]
    fn commands_that_read_a_password_are_refused() {
        for c in [
            "sudo port install foo",
            "/usr/bin/sudo ls",
            "FOO=1 sudo make install",
            "brew update && sudo softwareupdate -i -a",
            "cd /tmp; sudo rm -rf x",
            "echo hi | sudo tee /etc/hosts",
            "npm ci\nsudo npm i -g pons",
            "su - admin",
            "doas reboot",
            "passwd",
            "time sudo du -sh /",
            "if true; then sudo ls; fi",
            "echo $(sudo cat /etc/sudoers)",
        ] {
            assert!(needs_password(c), "{c}");
        }
        for c in [
            "npm test",
            "grep sudo /etc/sudoers.d/x",
            "echo \"use sudo later\"",
            "brew install sudo-prompt",
            "git log --author=su",
            "",
        ] {
            assert!(!needs_password(c), "{c}");
        }
        let root = crate::chat::tests::temp_home().join("repo-shell-sudo");
        std::fs::create_dir_all(&root).unwrap();
        let err = run(&Target::new(&root, None), "sudo true", Some("human:me")).unwrap_err();
        assert_eq!(err, NEEDS_PASSWORD);
    }

    #[test]
    fn only_people_run_commands() {
        assert!(check_person("human:aron").is_ok());
        assert!(check_person("agent:main-chat").is_err());
    }

    /// A command that couldn't be stopped runs on, and isn't marked stopped.
    #[cfg(unix)]
    #[test]
    fn a_stop_that_fails_leaves_the_command_running() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = crate::chat::tests::temp_home().join("repo-shell-stop");
        std::fs::create_dir_all(&root).unwrap();
        let target = Target::new(&root, None);
        let cmd = run(&target, "sleep 30", Some("human:me")).unwrap();
        crate::chat::tests::assert_private(&meta_path(&target.dir(), cmd.id));
        let mode = std::fs::metadata(log_path(&target.dir(), cmd.id))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        let err = stop_with(&target, cmd.id, &crate::stopping::tests::denied).unwrap_err();
        assert!(err.contains("could not stop command"), "{err}");
        let meta = read_meta(&target.dir(), cmd.id).unwrap();
        assert!(meta.running && !meta.stopped, "{meta:?}");
        assert!(pid_alive(cmd.pid));

        let meta = stop(&target, cmd.id).unwrap();
        assert!(!meta.running && meta.stopped, "{meta:?}");
    }

    #[test]
    fn targets() {
        let root = Path::new("/r");
        assert_eq!(Target::new(root, None), Target::Main(root.to_owned()));
        assert_eq!(Target::new(root, Some(" ")), Target::Main(root.to_owned()));
        assert_eq!(Target::new(root, Some("x")).lane(), Some("x"));
    }
}
