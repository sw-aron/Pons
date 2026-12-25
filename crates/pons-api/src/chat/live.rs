//! Live turns (#68): one long-lived `claude -p --input-format stream-json`
//! process per chat instead of one process per turn.
//!
//! - **Messages go in as they arrive.** The runner writes queued messages to
//!   the process's stdin as stream-json user messages, each batch with a
//!   uuid. Claude Code echoes a message back (`--replay-user-messages`) when
//!   it takes it in: the first batch of a turn starts the turn
//!   ([`ChatEntryKind::TurnStart`]); a batch taken in while a turn runs
//!   joins it ([`ChatEntryKind::TurnInput`]); the turn ends with Claude
//!   Code's `result`. A message sent mid-turn is seen at the turn's next
//!   step instead of waiting for it to end. Until echoed, a message stays in
//!   the queue (marked sent).
//! - **Mid-turn messages wait for a step boundary** (L103): a person's
//!   message sent while a turn runs stays in Pons's queue (`next_step`), so
//!   it can still be unsent or edited, until the stream shows the current
//!   step ended (an assistant message, a tool call or a tool result); then
//!   it's written, in time for the next step. No timer: a turn that ends
//!   first sends it as the next turn.
//! - **stdin is a FIFO** (`live/<n>.in`) that the process's `sh` wrapper
//!   holds open, so the process outlives the runner (a `ponsd` restart) and
//!   the next runner reattaches: it opens the FIFO to write and follows the
//!   log (`turns/p<n>.log`) from the last line it recorded.
//! - **Idle exit:** with nothing to do for [`idle_timeout`] the process is
//!   closed; the next message starts a new one with `--resume`. It's also
//!   closed when the model, effort or approval mode changes or the session
//!   is archived.
//! - **Background tasks** (#163): Claude Code's background Bash commands
//!   (e.g. a dev server) run in the process's group, so closing it stops
//!   them. The runner tracks them from the stream (`background_tasks_changed`,
//!   `task_started`, `task_updated`, `task_notification`) and shows them in
//!   the chat's status. They don't keep the process from idling out (the
//!   idle timeout is long for that reason), but a close that stops one adds a
//!   notice, unless the owner asked for it ([`STOP_TASKS`]).
//! - **Attachments** (#104): image attachments go in the user message as
//!   base64 `image` content blocks; other files are referenced by path.
//! - **Writes never block** (#159): a batch is marked sent under the chat's
//!   lock and written after it's let go, non-blocking, giving up once the
//!   process has taken none of it in for [`write_timeout`] (a slow reader
//!   isn't a stuck one, #227). A stuck process's group is killed (part of
//!   the line may be in the pipe) and the batch is resent to a fresh
//!   `--resume` process.
//! - **Stop** writes a stream-json `interrupt` control request; if the turn
//!   hasn't ended within [`STOP_GRACE`] the process group is killed.
//! - **Cost:** Claude Code's `total_cost_usd` is cumulative per process, so
//!   a turn's cost is the difference from the previous result.
//! - **Fallback:** if this `claude` can't do streaming input (it exits
//!   without output, complaining about the flags), the chat records that
//!   and goes back to one process per turn. `PONS_CHAT_LIVE=0` forces that,
//!   and Windows, which has no FIFOs, always works that way.

pub mod preview;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

use pons_platform::process;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
use super::StreamParser;
pub(crate) use super::backend::claude::live::fifo_path;
pub use super::backend::claude::live::{DEFAULT_WRITE_SECS, write_timeout};
#[cfg(test)]
use super::backend::claude::live::{Patience, track_tasks, user_line, write_line};
use super::backend::claude::live::{exit_path, log_path, write_lock_path};
use super::backend::{EventParser, Started, WriteError};

use super::{
    ApprovalMode, Chat, ChatEntryKind, ChatState, END_SOURCE, POLL, QueuedMessage, RunningTurn,
    agents, attachments, chat_dir, emit_entries, emit_status, finish_in, new_session_id,
    next_turn_briefing, now_ms, read_state, settle_prompt, turn_prompt, turn_prompt_with, update,
};

// The runner lock guarantees one reader per chat. A single buffered hint
// closes the race between reading state and going to sleep. The queue on disk
// remains authoritative, including writes from other processes.
static WAITERS: LazyLock<Mutex<HashMap<PathBuf, mpsc::SyncSender<()>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Waiter<'a> {
    dir: &'a Path,
    rx: mpsc::Receiver<()>,
}

impl<'a> Waiter<'a> {
    fn register(dir: &'a Path) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(dir.to_owned(), tx);
        Self { dir, rx }
    }
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.dir);
    }
}

pub(super) fn wake(dir: &Path) {
    if let Some(tx) = WAITERS.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
        let _ = tx.try_send(());
    }
}

/// How long a stopped turn gets to end after the interrupt before its
/// process is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long a closing process gets before it's killed outright.
const CLOSE_GRACE: Duration = Duration::from_secs(5);
/// How long a written message may wait to be taken in while no turn runs
/// before the process is presumed stuck (closed; the message is resent).
const TAKE_IN_TIMEOUT: Duration = Duration::from_secs(180);
/// The default idle timeout.
pub const DEFAULT_IDLE_SECS: u64 = 900;
/// Why a process is closed when the owner stops its background tasks (no
/// notice about stopping them, the owner asked for it).
pub(crate) const STOP_TASKS: &str = "the owner stopped its background tasks";

/// A background task the live process started (#163): a Claude Code
/// background Bash command such as a dev server, or a backgrounded agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackgroundTask {
    /// Claude Code's task id.
    pub id: String,
    /// What it runs, as Claude Code describes it.
    #[serde(default)]
    pub description: String,
    /// The shell command, when Pons saw the call that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Claude Code's task type (`local_bash`, `local_agent`, ...).
    #[serde(default)]
    pub task_type: String,
    /// When Pons first saw it, unix milliseconds.
    pub started_at: i64,
    /// The `tool_use` that started it, when known (L136 part 2b: the apps
    /// match a running tool call to its task by it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// The owner asked to stop it ([`super::tasks::stop`]) and it hasn't
    /// ended yet. Only set in the chat status.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
}

/// The chat's live process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveProcess {
    /// Its number: files `turns/p<n>.log`, `live/<n>.in`, `live/<n>.exit`.
    pub n: u64,
    /// The `sh` wrapper's pid, also its process group.
    pub pid: u32,
    /// Unix milliseconds.
    pub started_at: i64,
    pub session_id: String,
    /// Started with `--resume`.
    pub resumed: bool,
    #[serde(default)]
    pub model: Option<String>,
    /// The chat's effort it was started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The approval mode it was started with (#144; older processes ran in
    /// Ask).
    #[serde(default = "started_in_ask")]
    pub approval_mode: ApprovalMode,
    /// Lines of the log already turned into entries.
    #[serde(default)]
    pub lines: u64,
    /// Claude Code's cumulative `total_cost_usd` at the last result.
    #[serde(default)]
    pub cost_seen: f64,
    /// Since when it has had nothing to do, unix milliseconds.
    pub idle_since: i64,
    /// Batches written to stdin and not yet taken in.
    #[serde(default)]
    pub sent: Vec<SentBatch>,
    /// Whether it took in any message (it works).
    #[serde(default)]
    pub consumed: bool,
    /// Turns it finished.
    #[serde(default)]
    pub turns: u64,
    /// Why it's being closed, and since when (unix ms).
    #[serde(default)]
    pub closing: Option<(String, i64)>,
    /// Its running background tasks (#163).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<BackgroundTask>,
    /// Tasks running in the foreground of the current turn (a Bash call
    /// still in its first 30 s, a subagent), L136 part 2b.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreground: Vec<BackgroundTask>,
    /// The owner's requests to stop one task ([`super::tasks::stop`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopping: Vec<super::tasks::TaskStop>,
    /// Whether it runs in the sandbox (Settings › Agents).
    #[serde(default)]
    pub sandboxed: bool,
}

/// The notice for a close that stopped background tasks, or `None` when
/// there were none or the owner asked for it.
pub(crate) fn tasks_stopped_notice(p: &LiveProcess) -> Option<String> {
    let why = p.closing.as_ref().map(|(why, _)| why.as_str());
    if p.tasks.is_empty() || why == Some(STOP_TASKS) {
        return None;
    }
    let what = p
        .tasks
        .iter()
        .map(|t| {
            if t.description.trim().is_empty() {
                t.id.clone()
            } else {
                agents::clip(t.description.trim(), 120)
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    let s = if p.tasks.len() == 1 { "" } else { "s" };
    if why == Some(IDLE) {
        return Some(format!(
            "{} of silence: shutting down the chat's background service{s} ({what}). Your next message picks up the same conversation.",
            silence(idle_timeout())
        ));
    }
    let because = match why {
        Some(why) => format!(" ({why})"),
        None => " (its process ended)".to_owned(),
    };
    Some(format!(
        "Closing the chat stopped its background task{s}{because}: {what}"
    ))
}

/// Why an idle process is closed.
const IDLE: &str = "idle";

/// "15 minutes", "90 seconds".
fn silence(d: Duration) -> String {
    let secs = d.as_secs();
    let (n, unit) = if secs >= 60 && secs.is_multiple_of(60) {
        (secs / 60, "minute")
    } else {
        (secs, "second")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// Track background (and foreground) tasks from a `system` stream line
/// (`parser` has seen it already, so it knows the commands). Returns whether
/// either set changed.
fn started_in_ask() -> ApprovalMode {
    ApprovalMode::Ask
}

/// Messages written to the live process together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SentBatch {
    pub uuid: String,
    pub messages: Vec<u64>,
    /// Prefixed with the fresh session's briefing.
    #[serde(default)]
    pub briefed: bool,
    /// First line of the prompt, for the cost record.
    #[serde(default)]
    pub task: String,
    /// When it was written, unix milliseconds.
    #[serde(default)]
    pub sent_at: i64,
}

/// Whether the chat runs live turns: unless `PONS_CHAT_LIVE=0`, this
/// `claude` couldn't do it, or this is Windows.
pub(crate) fn enabled(state: &ChatState) -> bool {
    let off = std::env::var("PONS_CHAT_LIVE")
        .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
    // Codex owns its own stdio connection, not Claude's live process.
    if state.backend == super::ChatBackend::Codex {
        return state.backend.capabilities().live_input && !off;
    }
    // Live turns need a FIFO, which Windows doesn't have.
    state.backend.capabilities().live_input && !off && state.live_unsupported.is_none()
}

/// How long an idle process stays: `$PONS_CHAT_IDLE_SECS` (fractions
/// allowed), else [`DEFAULT_IDLE_SECS`].
pub fn idle_timeout() -> Duration {
    std::env::var("PONS_CHAT_IDLE_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|s| *s >= 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(Duration::from_secs(DEFAULT_IDLE_SECS))
}

/// Close the live process right away (the session is being archived): the
/// runner sees it gone and drops it. Returns the notice about background
/// tasks it stopped, if any.
pub(crate) fn discard(dir: &Path, state: &mut ChatState) -> Result<Option<String>, String> {
    let mut stopped = None;
    if let Some(p) = &mut state.live {
        state.backend.close(dir, p, "the session ended")?;
        stopped = tasks_stopped_notice(p);
        let _ = std::fs::remove_file(fifo_path(dir, p.n));
        // Unsent marks go; their messages run in the next session.
        for m in &mut state.queue {
            m.sent = None;
        }
        state.live = None;
    }
    Ok(stopped)
}

/// Messages that can go to the live process now, and whether it's the settle
/// turn. A settle turn (`end`) goes alone once nothing else is in flight, and
/// messages after it wait for it; nothing goes while a stop is pending.
fn sendable(state: &ChatState) -> Option<Vec<QueuedMessage>> {
    // follow() can finish a settle turn inside this loop iteration. Recheck
    // here and under the send lock so Claude never takes a Codex message.
    if state.backend != super::ChatBackend::Claude {
        return None;
    }
    if state.pending_selection.is_some() && state.ending.is_none() {
        return None;
    }
    if state.running.as_ref().is_some_and(|r| r.stop_requested) {
        return None;
    }
    // A scheduled handoff end (L163) closes the session when this turn
    // finishes: nothing else joins the closing turn (its answer is the
    // summary), so what's queued starts the next session with a briefing.
    if state.handoff_end.is_some() {
        return None;
    }
    let settling = state.running.as_ref().is_some_and(|r| r.task == END_TASK);
    let unsent: Vec<&QueuedMessage> = state.queue.iter().filter(|m| m.sent.is_none()).collect();
    let first = unsent.first()?;
    let sent_any = state.queue.iter().any(|m| m.sent.is_some())
        || state.live.as_ref().is_some_and(|p| !p.sent.is_empty());
    if first.source == END_SOURCE {
        if state.running.is_some() || sent_any {
            return None;
        }
        return Some(vec![(*first).clone()]);
    }
    if settling
        || state
            .queue
            .iter()
            .any(|m| m.sent.is_some() && m.source == END_SOURCE)
    {
        return None;
    }
    // A message sent mid-turn waits for the turn's step to end (L103), and
    // so does everything after it (they go in order).
    let held = |m: &QueuedMessage| m.next_step && state.running.is_some();
    let batch: Vec<QueuedMessage> = unsent
        .iter()
        .take_while(|m| m.source != END_SOURCE && !held(m))
        .map(|m| (*m).clone())
        .collect();
    (!batch.is_empty()).then_some(batch)
}

/// The `task` of a settle turn (to know a running turn is one).
const END_TASK: &str = "End the session (settle lanes, write a summary)";

/// Follows a live process's log.
struct Tail {
    n: u64,
    offset: u64,
    line_no: u64,
    pending: Vec<u8>,
    parser: EventParser,
    /// The running turn's raw lines.
    turn_raw: String,
    /// Whether any line was JSON.
    any_json: bool,
    /// The last lines that weren't JSON.
    stderr: Vec<String>,
}

impl Tail {
    fn new(n: u64, backend: super::ChatBackend) -> Self {
        Self {
            n,
            offset: 0,
            line_no: 0,
            pending: Vec::new(),
            parser: EventParser::new(backend),
            turn_raw: String::new(),
            any_json: false,
            stderr: Vec::new(),
        }
    }

    /// New complete lines (and the unterminated rest once `finished`).
    fn read(&mut self, dir: &Path, finished: bool) -> Vec<String> {
        let mut chunk = Vec::new();
        if let Ok(mut file) = File::open(log_path(dir, self.n))
            && file.seek(SeekFrom::Start(self.offset)).is_ok()
        {
            let _ = file.read_to_end(&mut chunk);
        }
        self.offset += chunk.len() as u64;
        self.pending.extend_from_slice(&chunk);
        let mut lines = Vec::new();
        while let Some(i) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=i).collect();
            lines.push(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned());
        }
        if finished && !self.pending.is_empty() {
            lines.push(String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned());
        }
        lines
    }

    /// Forget the finished turn's per-turn data.
    fn end_turn(&mut self) {
        self.turn_raw.clear();
        self.parser.end_turn();
    }
}

/// Run the chat with a live process until there's nothing left to do (no
/// process, nothing queued, no turn), or live turns turn out unsupported.
/// The caller holds the runner lock.
pub(crate) fn run(
    root: &Path,
    stopping: &dyn Fn() -> bool,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let dir = chat_dir(root);
    let waiter = Waiter::register(&dir);
    let mut poll = JournalPoll::new(Instant::now());
    let mut tail: Option<Tail> = None;
    // Processes this runner started, with a handle on their FIFO: until the
    // wrapper has opened it too, ours keeps what's written in it (a FIFO
    // nobody holds open drops its data).
    let mut children: HashMap<u64, Started> = HashMap::new();
    loop {
        // Reap processes that are no longer the chat's.
        children.retain(|_, c| c.child.try_wait().ok().flatten().is_none());
        let state = read_state(&dir, root);
        // A settle turn can transfer the chat to the Codex stdio runner.
        if state.backend != super::ChatBackend::Claude
            || (state.pending_selection.is_some()
                && state.ending.is_none()
                && state.running.is_none())
            || (!enabled(&state) && state.live.is_none())
        {
            return Ok(());
        }
        match &state.live {
            Some(p) => {
                if tail.as_ref().is_none_or(|t| t.n != p.n) {
                    tail = Some(Tail::new(p.n, state.backend));
                }
                let t = tail.as_mut().unwrap();
                let finished = exit_path(&dir, p.n).exists()
                    || match children.get_mut(&p.n) {
                        Some(c) => c.child.try_wait().ok().flatten().is_some(),
                        None => !process::pid_alive(p.pid),
                    };
                follow(root, t, finished, emit)?;
                if finished {
                    exited(root, t, emit)?;
                    children.remove(&p.n);
                    tail = None;
                    continue;
                }
            }
            None => tail = None,
        }
        let state = read_state(&dir, root);
        if stopping() {
            // A new wrapper must have opened its FIFO before we can drop
            // the original handle. Its first JSON output proves that.
            if state
                .live
                .as_ref()
                .is_some_and(|p| children.contains_key(&p.n))
                && !tail.as_ref().is_some_and(|t| t.any_json)
            {
                std::thread::sleep(POLL);
                continue;
            }
            return Ok(());
        }
        timers(root, &state)?;
        if state.live.as_ref().is_some_and(|p| p.closing.is_some()) {
            std::thread::sleep(POLL);
            continue;
        }
        if let Some(batch) = sendable(&state)
            && enabled(&state)
        {
            let mode = state
                .approval_mode
                .unwrap_or_else(super::default_approval_mode);
            // Unknown: as if it changed, and the start says why it can't.
            let sandbox = crate::sandbox::applies().unwrap_or(true);
            // What changed since the process started, for the close reason
            // (and the notice if it stops background tasks, #163).
            let changed: Vec<&str> = state.live.as_ref().map_or_else(Vec::new, |p| {
                [
                    (p.model != state.model, "model"),
                    (p.effort != state.effort, "effort"),
                    (p.approval_mode != mode, "approval mode"),
                    (p.sandboxed != sandbox, "sandbox setting"),
                ]
                .into_iter()
                .filter_map(|(c, what)| c.then_some(what))
                .collect()
            });
            if !changed.is_empty() {
                // Finish what's in flight first, then restart with the model.
                let idle = state.running.is_none()
                    && state.live.as_ref().is_some_and(|p| p.sent.is_empty());
                if idle {
                    update(root, |chat| {
                        let dir = chat.dir.clone();
                        if let Some(p) = &mut chat.state.live {
                            chat.state.backend.close(
                                &dir,
                                p,
                                &format!("the {} changed", changed.join(" and ")),
                            )?;
                        }
                        Ok(())
                    })?;
                }
            } else {
                // A fresh session's first batch gets the briefing (built
                // outside the lock).
                let briefing = if state.live.is_none() {
                    next_turn_briefing(root)
                } else {
                    None
                };
                if let Some(child) = send(root, batch, briefing, emit)? {
                    children.insert(child.0, child.1);
                }
                poll.dispatched(Instant::now());
            }
        }
        let state = read_state(&dir, root);
        if state.live.is_none() && state.queue.is_empty() && state.running.is_none() {
            return Ok(());
        }
        let awaiting =
            state.running.is_none() && state.live.as_ref().is_some_and(|p| !p.sent.is_empty());
        let _ = waiter.rx.recv_timeout(poll.wait(Instant::now(), awaiting));
    }
}

// Early acknowledgement checks and queue hints must not postpone the
// regular journal read. Use a monotonic deadline and skip missed ticks
// after a slow read or suspend, so there is no catch-up loop.
struct JournalPoll {
    due: Instant,
    probes: u8,
}

impl JournalPoll {
    fn new(now: Instant) -> Self {
        Self {
            due: now + POLL,
            probes: 0,
        }
    }

    fn dispatched(&mut self, now: Instant) {
        self.due = now + POLL;
        self.probes = 2;
    }

    fn wait(&mut self, now: Instant, awaiting: bool) -> Duration {
        if now >= self.due {
            self.due = now + POLL;
            self.probes = 0;
        }
        if !awaiting {
            self.probes = 0;
        }
        let remaining = self.due.duration_since(now);
        let early = match self.probes {
            2 => 10,
            1 => 30,
            _ => return remaining,
        };
        self.probes -= 1;
        remaining.min(Duration::from_millis(early))
    }
}

/// Idle exit, the stop deadline, and killing a process that won't close.
fn timers(root: &Path, state: &ChatState) -> Result<(), String> {
    let Some(p) = &state.live else {
        return Ok(());
    };
    let now = now_ms();
    let idle = state.running.is_none()
        && p.sent.is_empty()
        && sendable(state).is_none()
        && state.queue.iter().all(|m| m.sent.is_none());
    let stop_late = state.running.as_ref().is_some_and(|r| {
        r.stop_requested
            && r.stop_at
                .is_some_and(|at| now - at >= STOP_GRACE.as_millis() as i64)
    });
    let close_late = p
        .closing
        .as_ref()
        .is_some_and(|(_, at)| now - at >= CLOSE_GRACE.as_millis() as i64);
    let idle_out =
        p.closing.is_none() && idle && now - p.idle_since >= idle_timeout().as_millis() as i64;
    let stuck = p.closing.is_none()
        && state.running.is_none()
        && p.sent
            .iter()
            .any(|b| b.sent_at > 0 && now - b.sent_at >= TAKE_IN_TIMEOUT.as_millis() as i64);
    // The owner's stops (L136 part 2b) Claude Code didn't carry out.
    if !p.stopping.is_empty() {
        super::tasks::overdue(root, p)?;
    }
    if close_late {
        return state.backend.kill(p);
    }
    if stop_late || idle_out || stuck {
        update(root, |chat| {
            let dir = chat.dir.clone();
            if let Some(p) = &mut chat.state.live {
                chat.state.backend.close(
                    &dir,
                    p,
                    if stop_late {
                        "the turn didn't stop in time"
                    } else if stuck {
                        "it didn't take in a message"
                    } else {
                        IDLE
                    },
                )?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Turn the live process's new log lines into entries.
fn follow(root: &Path, t: &mut Tail, finished: bool, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = chat_dir(root);
    let lines = t.read(&dir, finished);
    if lines.is_empty() {
        return Ok(());
    }
    let (changed, entries) = update(root, |chat| {
        let mut changed = false;
        for line in &lines {
            let no = t.line_no;
            t.line_no += 1;
            let replaying = match chat.state.live.as_ref().filter(|p| p.n == t.n) {
                Some(p) => no < p.lines,
                None => break,
            };
            changed |= line_in(chat, t, line, no, replaying)?;
            if let Some(p) = chat.state.live.as_mut().filter(|p| p.n == t.n)
                && !replaying
            {
                p.lines = no + 1;
            }
        }
        Ok(changed)
    })?;
    emit_entries(root, &entries, emit);
    if changed {
        emit_status(root, emit);
    }
    Ok(())
}

/// One log line. `replaying`: an earlier runner already recorded it (only
/// rebuild what the tail remembers). Returns whether the status changed (a
/// turn started or ended, background tasks changed).
fn line_in(
    chat: &mut Chat,
    t: &mut Tail,
    line: &str,
    no: u64,
    replaying: bool,
) -> Result<bool, String> {
    let mut event = chat.state.backend.normalize_event(&mut t.parser, line);
    if event.is_json {
        t.any_json = true;
    } else if !line.trim().is_empty() {
        t.stderr.push(line.trim_end().to_owned());
        if t.stderr.len() > 20 {
            t.stderr.remove(0);
        }
    }
    let live_turn = chat
        .state
        .running
        .as_ref()
        .filter(|r| r.live == Some(t.n))
        .cloned();
    if live_turn.is_some() {
        t.turn_raw.push_str(line);
        t.turn_raw.push('\n');
    }
    if let Some(uuid) = &event.acknowledgement {
        if replaying {
            if live_turn.is_none() {
                t.turn_raw = format!("{line}\n");
            }
            return Ok(false);
        }
        return Ok(taken_in(chat, t, uuid, line, no));
    }
    if let Some(completion) = &event.completion {
        if replaying {
            t.end_turn();
            return Ok(false);
        }
        let Some(turn) = live_turn else {
            return Ok(false);
        };
        let total = completion.cumulative_cost;
        let p = chat.state.live.clone().unwrap();
        let exit_code = completion.exit_code;
        let error = completion.error.clone();
        let raw = std::mem::take(&mut t.turn_raw);
        finish_in(
            chat,
            &turn,
            t.parser.outcome(&raw, exit_code, error, Some(p.cost_seen)),
        )?;
        if let Some(p) = &mut chat.state.live {
            if let Some(total) = total {
                p.cost_seen = total;
            }
            p.turns += 1;
            p.idle_since = now_ms();
            // Nothing runs in the foreground of a turn that ended.
            p.foreground.clear();
        }
        t.end_turn();
        return Ok(true);
    }
    if replaying {
        return Ok(false);
    }
    // Claude Code started a turn by itself (L136 part 2b; a background
    // command ended while no turn ran, #247): the model speaks with no
    // batch taken in. Record it as a turn, so its entries carry a turn
    // number, its `result` ends it and its cost is counted.
    let wakes = live_turn.is_none() && event.starts_turn;
    let woke = wakes.then(|| self_started(chat, t, line, no)).flatten();
    let live_turn = woke.clone().or(live_turn);
    let woke = woke.is_some();
    // Background tasks coming and going change the status, not the idle
    // timer: a finished task doesn't keep the process up longer.
    let tasks_changed = chat
        .state
        .live
        .as_mut()
        .filter(|p| p.n == t.n)
        .is_some_and(|p| t.parser.update_tasks(p, &mut event));
    let kinds = event.entries;
    // The running turn's step ended (L103): messages held for it go now,
    // in time for its next step.
    let step_ended = live_turn.is_some() && kinds.iter().any(ends_step);
    let mut released = false;
    if step_ended {
        for m in &mut chat.state.queue {
            released |= std::mem::take(&mut m.next_step);
        }
    }
    let turn = live_turn.map(|r| r.turn);
    for k in kinds {
        chat.push(turn, Some(no), k);
    }
    Ok(tasks_changed || released || woke)
}

/// The `task` of a turn Claude Code started by itself (for the cost record).
pub(crate) const WAKE_TASK: &str = "Claude Code started a turn by itself (a background task ended)";

/// Start a turn Claude Code began by itself at log line `no` (no messages
/// taken in). `None` when the process isn't the chat's anymore, or hasn't
/// taken in a message yet: only a working live process (it echoes what it
/// takes in, before answering) starts turns by itself, and only after a
/// turn of its own started a background command.
fn self_started(chat: &mut Chat, t: &mut Tail, line: &str, no: u64) -> Option<RunningTurn> {
    let p = chat
        .state
        .live
        .as_ref()
        .filter(|p| p.n == t.n && p.consumed)?
        .clone();
    chat.state.turns += 1;
    let n = chat.state.turns;
    let resumed = p.resumed || p.turns > 0;
    let turn = RunningTurn {
        backend: chat.state.backend,
        turn: n,
        pid: p.pid,
        started_at: now_ms(),
        messages: Vec::new(),
        session_id: p.session_id.clone(),
        resumed,
        model: p.model.clone(),
        effort: p.effort.clone(),
        stop_requested: false,
        spawn_error: None,
        task: WAKE_TASK.to_owned(),
        live: Some(p.n),
        first_line: no,
        stop_at: None,
        sandboxed: false,
    };
    chat.push(
        Some(n),
        Some(no),
        ChatEntryKind::TurnStart {
            messages: Vec::new(),
            session_id: p.session_id.clone(),
            resumed,
            model: p.model.clone(),
        },
    );
    chat.state.running = Some(turn.clone());
    t.turn_raw = format!("{line}\n");
    Some(turn)
}

/// Whether a stream entry marks the end of one of the turn's steps: the
/// model finished a message (text or a tool call) or a tool returned. The
/// parser drops subagent traffic, so a subagent's steps don't count (its
/// parent tool is still running). Claude Code reads input written after this
/// before its next model call (after the running tools, if any), so a held
/// message is handed over here, not earlier.
fn ends_step(kind: &ChatEntryKind) -> bool {
    matches!(
        kind,
        ChatEntryKind::Assistant { .. }
            | ChatEntryKind::ToolCall { .. }
            | ChatEntryKind::ToolResult { .. }
    )
}

/// Claude Code took in batch `uuid`: start a turn with it, or add it to the
/// running one.
fn taken_in(chat: &mut Chat, t: &mut Tail, uuid: &str, line: &str, no: u64) -> bool {
    let Some(p) = chat.state.live.as_mut() else {
        return false;
    };
    let Some(i) = p.sent.iter().position(|b| b.uuid == uuid) else {
        return false;
    };
    let batch = p.sent.remove(i);
    p.consumed = true;
    let p = p.clone();
    chat.state.queue.retain(|m| !batch.messages.contains(&m.id));
    if let Some(running) = chat.state.running.as_mut().filter(|r| r.live == Some(t.n)) {
        running.messages.extend(&batch.messages);
        let turn = running.turn;
        chat.push(
            Some(turn),
            Some(no),
            ChatEntryKind::TurnInput {
                messages: batch.messages,
            },
        );
        return false;
    }
    chat.state.turns += 1;
    let n = chat.state.turns;
    let resumed = p.resumed || p.turns > 0;
    let turn = RunningTurn {
        backend: chat.state.backend,
        turn: n,
        pid: p.pid,
        started_at: now_ms(),
        messages: batch.messages.clone(),
        session_id: p.session_id.clone(),
        resumed,
        model: p.model.clone(),
        effort: p.effort.clone(),
        stop_requested: false,
        spawn_error: None,
        task: batch.task.clone(),
        live: Some(p.n),
        first_line: no,
        stop_at: None,
        sandboxed: false,
    };
    if batch.briefed {
        chat.push(
            Some(n),
            None,
            ChatEntryKind::Notice {
                text: format!(
                    "session {} starts with a briefing from Pons state (not the old transcript)",
                    chat.state.session_number()
                ),
            },
        );
    }
    chat.push(
        Some(n),
        Some(no),
        ChatEntryKind::TurnStart {
            messages: batch.messages,
            session_id: p.session_id.clone(),
            resumed,
            model: p.model.clone(),
        },
    );
    chat.state.running = Some(turn);
    t.turn_raw = format!("{line}\n");
    true
}

/// The live process ended: record its turn (if one was running) and put
/// back what it hadn't taken in.
fn exited(root: &Path, t: &mut Tail, emit: &dyn Fn(Value)) -> Result<(), String> {
    let _ = std::fs::remove_file(preview::location(&chat_dir(root), t.n));
    let (_, entries) = update(root, |chat| {
        let dir = chat.dir.clone();
        let Some(p) = chat.state.live.take().filter(|p| p.n == t.n) else {
            return Ok(());
        };
        let exit_code: Option<i32> = std::fs::read_to_string(exit_path(&dir, p.n))
            .ok()
            .and_then(|c| c.trim().parse().ok());
        let closed = p.closing.as_ref().map(|(why, _)| why.clone());
        if let Some(text) = tasks_stopped_notice(&p) {
            chat.push(None, None, ChatEntryKind::Notice { text });
        }
        if let Some(turn) = chat.state.running.clone().filter(|r| r.live == Some(p.n)) {
            let error = (!turn.stop_requested).then(|| match &closed {
                Some(why) => format!("the turn's process was closed ({why})"),
                None => chat.state.backend.tail_error(&t.stderr, exit_code),
            });
            let raw = std::mem::take(&mut t.turn_raw);
            finish_in(
                chat,
                &turn,
                t.parser.outcome(
                    &raw,
                    exit_code.filter(|c| *c != 0).or(Some(1)),
                    error,
                    Some(p.cost_seen),
                ),
            )?;
        }
        if !p.sent.is_empty() {
            let ids: Vec<u64> = p.sent.iter().flat_map(|b| b.messages.clone()).collect();
            let unsupported = if !p.consumed && closed.is_none() {
                chat.state
                    .backend
                    .unsupported(t.any_json, &t.stderr, exit_code)
            } else {
                None
            };
            if p.consumed || closed.is_some() || unsupported.is_some() {
                for m in &mut chat.state.queue {
                    if ids.contains(&m.id) {
                        m.sent = None;
                    }
                }
                if let Some(why) = unsupported {
                    chat.state.live_unsupported = Some(why.clone());
                    chat.push(
                        None,
                        None,
                        ChatEntryKind::Notice {
                            text: format!(
                                "this claude can't run live turns ({}); the chat runs one process per turn instead",
                                agents::clip(&why, 200)
                            ),
                        },
                    );
                }
            } else {
                // It never got going: answer the messages with a failed turn
                // rather than retrying forever.
                let messages: Vec<QueuedMessage> = chat
                    .state
                    .queue
                    .iter()
                    .filter(|m| ids.contains(&m.id))
                    .cloned()
                    .collect();
                chat.state.queue.retain(|m| !ids.contains(&m.id));
                chat.state.turns += 1;
                let n = chat.state.turns;
                let turn = RunningTurn {
                    backend: chat.state.backend,
                    turn: n,
                    pid: p.pid,
                    started_at: p.started_at,
                    messages: messages.iter().map(|m| m.id).collect(),
                    session_id: p.session_id.clone(),
                    resumed: p.resumed,
                    model: p.model.clone(),
                    effort: p.effort.clone(),
                    stop_requested: false,
                    spawn_error: None,
                    task: p.sent.first().map(|b| b.task.clone()).unwrap_or_default(),
                    live: Some(p.n),
                    first_line: 0,
                    stop_at: None,
                    sandboxed: false,
                };
                chat.push(
                    Some(n),
                    None,
                    ChatEntryKind::TurnStart {
                        messages: turn.messages.clone(),
                        session_id: p.session_id.clone(),
                        resumed: p.resumed,
                        model: p.model.clone(),
                    },
                );
                chat.state.running = Some(turn.clone());
                let error = chat.state.backend.tail_error(&t.stderr, exit_code);
                let raw = std::mem::take(&mut t.turn_raw);
                finish_in(
                    chat,
                    &turn,
                    t.parser
                        .outcome(&raw, exit_code.or(Some(1)), Some(error), Some(p.cost_seen)),
                )?;
            }
        }
        let _ = std::fs::remove_file(fifo_path(&dir, p.n));
        let _ = std::fs::remove_file(exit_path(&dir, p.n));
        let _ = std::fs::remove_file(write_lock_path(&dir, p.n));
        Ok(())
    })?;
    emit_entries(root, &entries, emit);
    emit_status(root, emit);
    Ok(())
}

/// Write `batch` to the live process, starting one first if there's none.
/// Returns the child it started.
fn send(
    root: &Path,
    batch: Vec<QueuedMessage>,
    briefing: Option<String>,
    emit: &dyn Fn(Value),
) -> Result<Option<(u64, Started)>, String> {
    let ids: Vec<u64> = batch.iter().map(|m| m.id).collect();
    let (out, entries) = update(root, |chat| {
        // Still what can go now (the lock was let go)?
        let fresh = sendable(&chat.state);
        if fresh
            .as_ref()
            .map(|b| b.iter().map(|m| m.id).collect::<Vec<_>>())
            != Some(ids.clone())
        {
            return Ok((None, None));
        }
        // Unsend can move shell context onto a surviving message without
        // changing this batch's ids. Use the contents read under the lock.
        let batch = fresh.unwrap();
        let dir = chat.dir.clone();
        let mut child = None;
        if chat.state.live.is_none() {
            match chat.state.backend.start_resume(root, chat) {
                Ok(c) => child = Some(c),
                Err(e) => {
                    // Couldn't start: answer the batch with a failed turn.
                    spawn_failed(chat, &batch, &e)?;
                    return Ok((None, None));
                }
            }
        }
        let p = chat.state.live.as_ref().unwrap().clone();
        let settling = batch.iter().any(|m| m.source == END_SOURCE);
        let mut prompt = if settling {
            settle_prompt(root, &chat.state.session_lanes)
        } else {
            chat.state
                .focus
                .prompt(&batch, turn_prompt_with(&batch, true))
        };
        let images: Vec<attachments::ChatAttachment> = batch
            .iter()
            .flat_map(|m| m.attachments.iter().cloned())
            .filter(|a| attachments::is_image(&a.mime))
            .collect();
        let briefed = briefing.is_some() && !p.resumed && p.turns == 0 && !p.consumed && !settling;
        if let (Some(briefing), true) = (&briefing, briefed) {
            let _ = pons_platform::private::write(
                &dir.join("turns").join(format!("p{}.briefing", p.n)),
                briefing,
            );
            prompt = format!(
                "{briefing}\n\n---\n\nThe person's message (this is the first turn of a fresh session):\n\n{prompt}"
            );
        }
        let uuid = new_session_id();
        // Marked sent now, written after the lock is let go (#159).
        let input = chat.state.backend.prepare_input(&uuid, &prompt, &images);
        for m in &mut chat.state.queue {
            if ids.contains(&m.id) {
                m.sent = Some(uuid.clone());
            }
        }
        let p = chat.state.live.as_mut().unwrap();
        p.sent.push(SentBatch {
            uuid,
            messages: ids.clone(),
            briefed,
            task: if settling {
                END_TASK.to_owned()
            } else {
                agents::clip(&prompt, 120)
            },
            sent_at: now_ms(),
        });
        Ok((
            child.map(|c| (p.n, c)),
            Some((chat.state.backend, p.n, input)),
        ))
    })?;
    let (child, write) = out;
    emit_entries(root, &entries, emit);
    emit_status(root, emit);
    let Some((backend, n, input)) = write else {
        return Ok(child);
    };
    // The process may be slow to read (or not reading at all): never block
    // on it while holding the chat's lock, and not past the deadline.
    let dir = chat_dir(root);
    let dispatch = std::time::Instant::now();
    let at = now_ms();
    if let Err(e) = backend.steer(&dir, n, &input) {
        written_badly(root, n, &e, emit)?;
    } else if std::env::var_os("PONS_CHAT_TIMING").is_some_and(|v| v == "1") {
        // Host clock only. Keep one sample per chat, without identifiers,
        // absolute timestamps, arguments or any provider/user text.
        let write_us = dispatch.elapsed().as_micros();
        let delay = |m: &QueuedMessage| at.saturating_sub(m.at).max(0);
        let timing = serde_json::json!({
            "clock":"host",
            "stage":"live_stdin",
            "write_us":write_us,
            "owner_queue_ms":batch.iter().filter(|m|m.from.starts_with("human:")).map(delay).max(),
            "event_queue_ms":batch.iter().filter(|m|m.source=="event").map(delay).max(),
        });
        let _ = pons_platform::fs::replace_private(
            &dir.join("dispatch-timing.json"),
            &dir.join("dispatch-timing.tmp"),
            timing.to_string().as_bytes(),
            false,
        );
    }
    Ok(child)
}

/// A batch couldn't be written to live process `n`: unless it's already
/// gone, close it (killed: part of the line may be in its input) so it
/// exits and the batch goes back in the queue, to be resent to a fresh
/// `--resume` process, like one that didn't take a message in.
fn written_badly(root: &Path, n: u64, e: &WriteError, emit: &dyn Fn(Value)) -> Result<(), String> {
    let (_, entries) = update(root, |chat| {
        let dir = chat.dir.clone();
        if let Some(p) = chat.state.live.as_mut().filter(|p| p.n == n)
            && p.closing.is_none()
        {
            chat.state.backend.close(
                &dir,
                p,
                match e {
                    WriteError::Timeout => "it stopped reading its input",
                    WriteError::Failed(_) => "a message couldn't be written to it",
                },
            )?;
            chat.state.backend.kill(p)?;
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!("{e}; restarting it to resend the message"),
                },
            );
        }
        Ok(())
    })?;
    emit_entries(root, &entries, emit);
    emit_status(root, emit);
    Ok(())
}

/// Record a batch that couldn't start a process as a failed turn.
fn spawn_failed(chat: &mut Chat, batch: &[QueuedMessage], error: &str) -> Result<(), String> {
    let ids: Vec<u64> = batch.iter().map(|m| m.id).collect();
    chat.state.queue.retain(|m| !ids.contains(&m.id));
    chat.state.turns += 1;
    let n = chat.state.turns;
    let turn = RunningTurn {
        backend: chat.state.backend,
        turn: n,
        pid: 0,
        started_at: now_ms(),
        messages: ids.clone(),
        session_id: chat.state.session_id.clone().unwrap_or_default(),
        resumed: false,
        model: chat.state.model.clone(),
        effort: chat.state.effort.clone(),
        stop_requested: false,
        spawn_error: Some(error.to_owned()),
        task: agents::clip(&turn_prompt(batch), 120),
        live: None,
        first_line: 0,
        stop_at: None,
        sandboxed: false,
    };
    chat.push(
        Some(n),
        None,
        ChatEntryKind::TurnStart {
            messages: ids,
            session_id: turn.session_id.clone(),
            resumed: false,
            model: turn.model.clone(),
        },
    );
    chat.state.running = Some(turn.clone());
    finish_in(
        chat,
        &turn,
        EventParser::new(turn.backend).outcome("", Some(127), None, None),
    )
}

#[cfg(test)]
mod tests {
    use super::super::backend::claude::live::live_dir;
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn early_ack_and_wake_hints_preserve_the_regular_deadline() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut poll = JournalPoll::new(start);
        assert_eq!(poll.wait(start, false), POLL);
        poll.dispatched(start);
        assert_eq!(poll.wait(start, true), ms(10));
        assert_eq!(poll.wait(start + ms(14), false), POLL - ms(14));
        assert_eq!(poll.wait(start + ms(51), false), POLL - ms(51));
        assert_eq!(poll.wait(start + POLL, false), POLL);
    }

    #[test]
    fn slow_ack_is_bounded_and_suspension_skips_missed_ticks() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut poll = JournalPoll::new(start);
        poll.dispatched(start);
        assert_eq!(poll.wait(start, true), ms(10));
        assert_eq!(poll.wait(start + ms(11), true), ms(30));
        assert_eq!(poll.wait(start + ms(46), true), POLL - ms(46));
        assert_eq!(poll.wait(start + Duration::from_secs(300), true), POLL);
    }

    fn q(id: u64, source: &str, sent: bool) -> QueuedMessage {
        QueuedMessage {
            id,
            text: "t".into(),
            from: "human:me".into(),
            source: source.into(),
            at: 0,
            sent: sent.then(|| "u".to_owned()),
            attachments: Vec::new(),
            context: None,
            next_step: false,
        }
    }

    #[test]
    fn settle_turns_go_alone_and_hold_later_messages() {
        let ids =
            |b: Option<Vec<QueuedMessage>>| b.map(|b| b.iter().map(|m| m.id).collect::<Vec<_>>());
        let mut state = ChatState {
            queue: vec![
                q(1, "user", false),
                q(2, END_SOURCE, false),
                q(3, "user", false),
            ],
            ..Default::default()
        };
        assert_eq!(ids(sendable(&state)), Some(vec![1]));
        state.queue[0].sent = Some("u".into());
        assert_eq!(
            ids(sendable(&state)),
            None,
            "end waits for 1 to be taken in"
        );
        state.queue.remove(0);
        assert_eq!(ids(sendable(&state)), Some(vec![2]));
        state.queue[0].sent = Some("u".into());
        assert_eq!(ids(sendable(&state)), None, "3 waits for the settle turn");
        // Mid-turn messages that aren't held for the step go straight away.
        let state = ChatState {
            queue: vec![q(4, "user", false), q(5, "event", false)],
            running: Some(RunningTurn {
                backend: crate::chat::ChatBackend::Claude,
                turn: 1,
                pid: 1,
                started_at: 0,
                messages: vec![],
                session_id: "s".into(),
                resumed: false,
                model: None,
                effort: None,
                stop_requested: false,
                spawn_error: None,
                task: "x".into(),
                live: Some(1),
                first_line: 0,
                stop_at: None,
                sandboxed: false,
            }),
            ..Default::default()
        };
        assert_eq!(ids(sendable(&state)), Some(vec![4, 5]));
        let mut stopping = state.clone();
        stopping.running.as_mut().unwrap().stop_requested = true;
        assert_eq!(ids(sendable(&stopping)), None);
        // A scheduled handoff end (L163) takes nothing more into the
        // closing turn, events included: they wait for the next session.
        let mut handing_off = state.clone();
        handing_off.handoff_end = Some(crate::chat::HandoffEnd {
            turn: 1,
            requested_by: crate::chat::HandoffRequester {
                seq: 1,
                from: "human:owner".into(),
            },
        });
        assert_eq!(ids(sendable(&handing_off)), None);
        // One held for the step holds what's after it too (L103).
        let mut held = state.clone();
        held.queue[1].next_step = true;
        assert_eq!(ids(sendable(&held)), Some(vec![4]));
        held.queue[0].next_step = true;
        assert_eq!(ids(sendable(&held)), None);
        // With no turn running it goes.
        held.running = None;
        assert_eq!(ids(sendable(&held)), Some(vec![4, 5]));
    }

    fn live_turn() -> RunningTurn {
        RunningTurn {
            backend: crate::chat::ChatBackend::Claude,
            turn: 1,
            pid: 1,
            started_at: 0,
            messages: vec![1],
            session_id: "s".into(),
            resumed: false,
            model: None,
            effort: None,
            stop_requested: false,
            spawn_error: None,
            task: "x".into(),
            live: Some(1),
            first_line: 0,
            stop_at: None,
            sandboxed: false,
        }
    }

    /// L103: a person's message sent while a live turn runs is held in Pons
    /// until the stream shows the turn's step ended, can be unsent until
    /// then, and is written to the process after it.
    #[test]
    fn settled_codex_batch_stays_with_the_stdio_runner() {
        let mut state: ChatState = serde_json::from_value(serde_json::json!({
            "backend":"codex", "repo":"/test","queue":[{"id":42,"text":"first GPT message","from":"human:test","at":1}]
        })).unwrap();
        assert!(sendable(&state).is_none());
        state.backend = super::super::ChatBackend::Claude;
        assert_eq!(sendable(&state).unwrap()[0].id, 42);
    }

    #[test]
    fn mid_turn_messages_wait_for_the_step_boundary() {
        let root = super::super::tests::temp_home().join("mid-turn-step");
        let dir = chat_dir(&root);
        update(&root, |chat| {
            chat.state.running = Some(live_turn());
            chat.state.live = Some(process());
            Ok(())
        })
        .unwrap();
        let send_text = |text: &str| {
            super::super::send(
                &root,
                &super::super::ChatSendOptions {
                    text: text.into(),
                    from: Some("human:me".into()),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let oops = send_text("oops");
        let keep = send_text("keep");
        assert!(oops.queued);
        assert!(
            keep.status
                .queue
                .iter()
                .all(|m| m.next_step && m.sent.is_none())
        );
        assert!(
            sendable(&read_state(&dir, &root)).is_none(),
            "held for the step"
        );

        // Lines that don't end a step (system events, thinking, subagent
        // traffic) don't release it.
        let mut t = Tail::new(1, crate::chat::ChatBackend::Claude);
        let quiet = [
            json!({"type":"system","subtype":"status"}),
            json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"}]}}),
            json!({"type":"assistant","parent_tool_use_id":"toolu_task","message":{"content":[{"type":"text","text":"subagent"}]}}),
            json!({"type":"user","parent_tool_use_id":"toolu_task","message":{"content":[{"type":"tool_result","tool_use_id":"x","content":"sub"}]}}),
        ];
        let feed = |t: &mut Tail, line: &Value| {
            let no = t.line_no;
            t.line_no += 1;
            update(&root, |chat| line_in(chat, t, &line.to_string(), no, false))
                .unwrap()
                .0
        };
        for line in &quiet {
            assert!(!feed(&mut t, line), "{line}");
        }
        assert!(sendable(&read_state(&dir, &root)).is_none());

        // Before the step ends it can be taken back.
        super::super::unsend(&root, oops.id, Some("human:me")).unwrap();

        // A replayed line (an earlier runner recorded it) doesn't count again.
        let result = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},"parent_tool_use_id":null});
        let no = t.line_no;
        update(&root, |chat| {
            line_in(chat, &mut t, &result.to_string(), no, true)
        })
        .unwrap();
        assert!(sendable(&read_state(&dir, &root)).is_none());

        // The tool result ends the step: it's released (the status changed)
        // and goes to the process.
        t.line_no = no;
        assert!(feed(&mut t, &result));
        let state = read_state(&dir, &root);
        assert!(state.queue.iter().all(|m| !m.next_step));
        let batch = sendable(&state).expect("released");
        assert_eq!(
            batch.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![keep.id]
        );
        std::fs::create_dir_all(live_dir(&dir)).unwrap();
        std::fs::write(fifo_path(&dir, 1), "").unwrap();
        send(&root, batch, None, &|_| {}).unwrap();
        let written = std::fs::read_to_string(fifo_path(&dir, 1)).unwrap();
        assert!(
            written.contains("keep") && !written.contains("oops"),
            "{written}"
        );
        let err = super::super::unsend(&root, keep.id, Some("human:me")).unwrap_err();
        assert!(err.contains("already taken by the running turn"), "{err}");

        // An assistant message ends a step too; a turn that ends first
        // releases what's held, to go as the next turn.
        let next = send_text("next");
        assert!(
            read_state(&dir, &root)
                .queue
                .iter()
                .any(|m| m.id == next.id && m.next_step)
        );
        assert!(feed(
            &mut t,
            &json!({"type":"assistant","message":{"content":[{"type":"text","text":"done"}]},"parent_tool_use_id":null})
        ));
        let after = send_text("after");
        assert!(feed(
            &mut t,
            &json!({"type":"result","subtype":"success","total_cost_usd":0.01})
        ));
        let state = read_state(&dir, &root);
        assert!(state.running.is_none());
        assert!(state.queue.iter().any(|m| m.id == after.id && !m.next_step));
    }

    #[test]
    fn committed_input_wakes_only_its_runner_and_coalesces_before_sleep() {
        let root = super::super::tests::temp_home().join("wake-own-runner");
        let dir = chat_dir(&root);
        let other_dir = chat_dir(&root.join("other"));
        let waiter = Waiter::register(&dir);
        let other = Waiter::register(&other_dir);
        for message in ["one", "two"] {
            super::super::send(
                &root,
                &super::super::ChatSendOptions {
                    text: message.into(),
                    from: Some("human:fixture".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        assert_eq!(waiter.rx.try_recv(), Ok(()));
        assert!(waiter.rx.try_recv().is_err());
        assert!(other.rx.try_recv().is_err());
        assert_eq!(read_state(&dir, &root).queue.len(), 2);
        drop(waiter);
        assert!(!WAITERS.lock().unwrap().contains_key(&dir));
    }

    #[test]
    fn boundary_delivery_rechecks_unsend_and_reserves_each_message_once() {
        let root = super::super::tests::temp_home().join("boundary-unsend");
        let dir = chat_dir(&root);
        let mut tail = Tail::new(1, crate::chat::ChatBackend::Claude);
        let (batch, _) = update(&root, |chat| {
            chat.state.running = Some(live_turn());
            chat.state.live = Some(process());
            chat.state.turns = 1;
            chat.state.last_seq = 4;
            chat.state.queue = vec![q(2, "user", false), q(3, "user", false), q(4, "event", false)];
            for m in &mut chat.state.queue {
                m.text = format!("message-{}", m.id);
                m.next_step = m.source == "user";
            }
            assert!(sendable(&chat.state).is_none(), "the event cannot overtake held messages");
            let boundary = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Bash","input":{}}]}});
            assert!(line_in(chat, &mut tail, &boundary.to_string(), 0, false)?);
            Ok(sendable(&chat.state).unwrap())
        }).unwrap();
        std::fs::create_dir_all(live_dir(&dir)).unwrap();
        std::fs::write(fifo_path(&dir, 1), "").unwrap();

        // Unsend wins after selection but before the runner reserves the batch.
        super::super::unsend(&root, 2, Some("human:me")).unwrap();
        send(&root, batch, None, &|_| {}).unwrap();
        assert!(
            std::fs::read_to_string(fifo_path(&dir, 1))
                .unwrap()
                .is_empty()
        );
        let batch = sendable(&read_state(&dir, &root)).unwrap();
        assert_eq!(batch.iter().map(|m| m.id).collect::<Vec<_>>(), vec![3, 4]);
        send(&root, batch.clone(), None, &|_| {}).unwrap();
        let written = std::fs::read_to_string(fifo_path(&dir, 1)).unwrap();
        assert!(!written.contains("message-2"));
        assert!(written.find("message-3").unwrap() < written.find("message-4").unwrap());
        // Delivery wins the opposite ordering: neither Unsend nor a stale
        // selection can take or write the reserved messages again.
        assert!(super::super::unsend(&root, 3, Some("human:me")).is_err());
        send(&root, batch, None, &|_| {}).unwrap();
        assert_eq!(
            std::fs::read_to_string(fifo_path(&dir, 1)).unwrap(),
            written
        );
        let input: Value = serde_json::from_str(&written).unwrap();
        let echo = json!({"type":"user","isReplay":true,"uuid":input["uuid"]});
        update(&root, |chat| {
            line_in(chat, &mut tail, &echo.to_string(), 1, false)?;
            line_in(chat, &mut tail, &echo.to_string(), 2, false)?;
            assert_eq!(chat.state.running.as_ref().unwrap().messages, vec![1, 3, 4]);
            assert!(chat.state.queue.is_empty());
            assert!(chat.state.live.as_ref().unwrap().sent.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn held_messages_start_a_followup_when_the_turn_has_no_more_steps() {
        let root = super::super::tests::temp_home().join("held-followup");
        let dir = chat_dir(&root);
        let mut tail = Tail::new(1, crate::chat::ChatBackend::Claude);
        let (batch, _) = update(&root, |chat| {
            chat.state.running = Some(live_turn());
            chat.state.live = Some(process());
            chat.state.turns = 1;
            chat.state.last_seq = 3;
            chat.state.queue = vec![q(2, "user", false), q(3, "user", false)];
            for m in &mut chat.state.queue {
                m.next_step = true;
            }
            assert!(sendable(&chat.state).is_none());
            let result = json!({"type":"result","subtype":"success"});
            assert!(line_in(chat, &mut tail, &result.to_string(), 0, false)?);
            assert!(chat.state.running.is_none());
            assert!(chat.state.queue.iter().all(|m| !m.next_step));
            Ok(sendable(&chat.state).unwrap())
        })
        .unwrap();
        std::fs::create_dir_all(live_dir(&dir)).unwrap();
        std::fs::write(fifo_path(&dir, 1), "").unwrap();
        send(&root, batch, None, &|_| {}).unwrap();
        let input: Value =
            serde_json::from_str(&std::fs::read_to_string(fifo_path(&dir, 1)).unwrap()).unwrap();
        let echo = json!({"type":"user","isReplay":true,"uuid":input["uuid"]});
        update(&root, |chat| {
            assert!(line_in(chat, &mut tail, &echo.to_string(), 1, false)?);
            let turn = chat.state.running.as_ref().unwrap();
            assert_eq!(turn.turn, 2);
            assert_eq!(turn.messages, vec![2, 3]);
            assert!(chat.state.queue.is_empty());
            assert!(chat.state.live.as_ref().unwrap().sent.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unsend_preserves_context_when_a_live_batch_was_already_selected() {
        let root = super::super::tests::temp_home().join("unsend-live-context");
        let (batch, _) = update(&root, |chat| {
            chat.state.queue = vec![
                q(1, "user", false),
                q(2, END_SOURCE, false),
                q(3, "user", false),
            ];
            chat.state.queue[2].context = Some("shell output to preserve".into());
            chat.state.last_seq = 3;
            chat.state.live = Some(process());
            Ok(sendable(&chat.state).unwrap())
        })
        .unwrap();
        assert_eq!(batch.len(), 1);
        assert!(batch[0].context.is_none());

        // Before send reacquires the lock, unsend moves context from a
        // message beyond the settle boundary onto the selected message.
        super::super::unsend(&root, 3, Some("human:me")).unwrap();
        let dir = chat_dir(&root);
        std::fs::create_dir_all(live_dir(&dir)).unwrap();
        // Capture stdin in a file; no agent process is needed.
        std::fs::write(fifo_path(&dir, 1), "").unwrap();
        assert!(send(&root, batch, None, &|_| {}).unwrap().is_none());
        let line = std::fs::read_to_string(fifo_path(&dir, 1)).unwrap();
        let input: Value = serde_json::from_str(&line).unwrap();
        assert!(
            input["message"]["content"]
                .as_str()
                .unwrap()
                .contains("shell output to preserve")
        );
        let err = super::super::unsend(&root, 1, Some("human:me")).unwrap_err();
        assert!(err.contains("already taken by the running turn"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn writes_give_up_when_nobody_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(live_dir(dir)).unwrap();
        let made = Command::new("mkfifo")
            .arg(fifo_path(dir, 1))
            .status()
            .unwrap();
        assert!(made.success());
        // A small line fits in the pipe.
        write_line(
            dir,
            1,
            "hello",
            Patience::Progress(Duration::from_millis(200)),
        )
        .unwrap();
        // A big one (an image as base64) doesn't when nothing reads it: the
        // write gives up at the deadline instead of blocking forever.
        let big = "x".repeat(1024 * 1024);
        let start = std::time::Instant::now();
        let err =
            write_line(dir, 1, &big, Patience::Progress(Duration::from_millis(300))).unwrap_err();
        assert!(matches!(err, WriteError::Timeout), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));
        // A process that went away ends the wait early.
        std::fs::write(exit_path(dir, 1), "143\n").unwrap();
        let start = std::time::Instant::now();
        let err =
            write_line(dir, 1, &big, Patience::Progress(Duration::from_secs(60))).unwrap_err();
        assert!(matches!(err, WriteError::Failed(_)), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Reads the FIFO slowly but steadily, like an agent on a busy computer:
    /// a chunk every `every` until `stop` is set, counting what it read.
    #[cfg(unix)]
    fn slow_reader(
        fifo: PathBuf,
        every: Duration,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> std::thread::JoinHandle<usize> {
        std::thread::spawn(move || {
            use std::sync::atomic::Ordering;
            // Read+write so opening never blocks and reads don't see EOF.
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(fifo)
                .unwrap();
            let mut buf = [0u8; 16 * 1024];
            let mut total = 0;
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(every);
                total += f.read(&mut buf).unwrap();
            }
            total
        })
    }

    /// A process that's slow to read a big message but keeps reading isn't
    /// stuck (#227): the write goes on as long as it takes some in, though
    /// the whole line takes many times the timeout. A write with a total
    /// limit (`stop`'s interrupt, under the chat's lock) still gives up.
    #[cfg(unix)]
    #[test]
    fn writes_wait_for_a_slow_reader_that_keeps_reading() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(live_dir(dir)).unwrap();
        let made = Command::new("mkfifo")
            .arg(fifo_path(dir, 1))
            .status()
            .unwrap();
        assert!(made.success());
        let stop = Arc::new(AtomicBool::new(false));
        // A read every 100 ms (8 KB on macOS, 16 KB on Linux): past what the
        // pipe holds (64 KB on Linux), a 192 KB line takes 800 ms or more,
        // well past the timeout, but no gap comes close to it.
        let timeout = Duration::from_millis(400);
        let reader = slow_reader(fifo_path(dir, 1), Duration::from_millis(100), stop.clone());
        let big = "x".repeat(192 * 1024);
        let start = std::time::Instant::now();
        write_line(dir, 1, &big, Patience::Progress(timeout)).unwrap();
        assert!(start.elapsed() > timeout, "{:?}", start.elapsed());

        // A second writer waits its turn behind a slow big write without
        // taking the process for stuck, and its line goes in after.
        let first = {
            let dir = dir.to_owned();
            let big = big.clone();
            std::thread::spawn(move || write_line(&dir, 1, &big, Patience::Progress(timeout)))
        };
        std::thread::sleep(Duration::from_millis(50));
        let start = std::time::Instant::now();
        write_line(dir, 1, "after", Patience::Progress(timeout)).unwrap();
        assert!(start.elapsed() > timeout, "{:?}", start.elapsed());
        first.join().unwrap().unwrap();

        // A total limit still gives up on a slow big write.
        let err = write_line(dir, 1, &big, Patience::Total(timeout)).unwrap_err();
        assert!(matches!(err, WriteError::Timeout), "{err}");
        stop.store(true, Ordering::SeqCst);
        // Wakes the reader if it's waiting on an empty pipe.
        write_line(dir, 1, "", Patience::Total(timeout)).unwrap();
        assert!(reader.join().unwrap() > 2 * big.len());
    }

    #[test]
    fn user_lines_are_stream_json() {
        let v: Value = serde_json::from_str(&user_line("u-1", "hi\nthere", &[])).unwrap();
        assert_eq!(v["type"], "user");
        assert_eq!(v["uuid"], "u-1");
        assert_eq!(v["message"]["content"], "hi\nthere");
        let tmp = tempfile::tempdir().unwrap();
        let png = tmp.path().join("a.png");
        std::fs::write(&png, b"PNG").unwrap();
        let image = attachments::ChatAttachment {
            name: "a.png".into(),
            mime: "image/png".into(),
            path: png.to_string_lossy().into(),
            size: 3,
        };
        let v: Value = serde_json::from_str(&user_line("u-2", "look", &[image])).unwrap();
        let content = &v["message"]["content"];
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[0]["source"]["data"], "UE5H");
        assert_eq!(content[1], json!({"type": "text", "text": "look"}));
    }

    fn process() -> LiveProcess {
        LiveProcess {
            n: 1,
            pid: 1,
            started_at: 0,
            session_id: "s".into(),
            resumed: false,
            model: None,
            effort: None,
            approval_mode: ApprovalMode::Auto,
            lines: 0,
            cost_seen: 0.0,
            idle_since: 0,
            sent: Vec::new(),
            consumed: false,
            turns: 0,
            closing: None,
            tasks: Vec::new(),
            foreground: Vec::new(),
            stopping: Vec::new(),
            sandboxed: false,
        }
    }

    #[test]
    fn background_tasks_follow_the_stream() {
        // Shapes from a real `claude -p --output-format stream-json` log.
        let mut p = process();
        let started = serde_json::json!({"type":"system","subtype":"task_started","task_id":"b1","run_id":"r","tool_use_id":"t","description":"Restart Metro","is_backgrounded":true,"task_type":"local_bash"});
        assert!(track_tasks(&mut p, &started, &StreamParser::default()));
        assert!(
            !track_tasks(&mut p, &started, &StreamParser::default()),
            "seen already"
        );
        let changed = serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","run_id":"r","task_type":"local_bash","description":"Restart Metro"},{"task_id":"b2","task_type":"local_bash","description":"Watch tests"}]});
        let first_seen = p.tasks[0].started_at;
        assert!(track_tasks(&mut p, &changed, &StreamParser::default()));
        assert_eq!(p.tasks.len(), 2);
        assert_eq!(
            p.tasks[0].started_at, first_seen,
            "keeps when it was first seen"
        );
        let running = serde_json::json!({"type":"system","subtype":"task_updated","task_id":"b2","patch":{"status":"running"}});
        assert!(!track_tasks(&mut p, &running, &StreamParser::default()));
        let killed = serde_json::json!({"type":"system","subtype":"task_updated","task_id":"b2","patch":{"status":"killed","end_time":1}});
        assert!(track_tasks(&mut p, &killed, &StreamParser::default()));
        let stopped = serde_json::json!({"type":"system","subtype":"task_notification","task_id":"b1","status":"stopped","summary":"Restart Metro"});
        assert!(track_tasks(&mut p, &stopped, &StreamParser::default()));
        assert!(p.tasks.is_empty());
        let foreground = serde_json::json!({"type":"system","subtype":"task_started","task_id":"a1","is_backgrounded":false});
        assert!(track_tasks(&mut p, &foreground, &StreamParser::default()));
        assert!(
            p.tasks.is_empty(),
            "a foreground task isn't a background one"
        );
        assert_eq!(p.foreground.len(), 1);
        let moved = serde_json::json!({"type":"system","subtype":"task_updated","task_id":"a1","patch":{"is_backgrounded":true}});
        assert!(track_tasks(&mut p, &moved, &StreamParser::default()));
        assert!(p.foreground.is_empty());
        assert_eq!(p.tasks[0].id, "a1", "moved to the background");
        assert!(!track_tasks(
            &mut p,
            &serde_json::json!({"type":"assistant","task_id":"x"}),
            &StreamParser::default()
        ));
    }

    /// L136 part 2b: a background command ends while no turn runs and
    /// Claude Code starts a turn by itself. The task's end is recorded (with
    /// its command), the self-started turn gets a number, a start, an end
    /// and its own cost, and the status lists the background task with its
    /// command while it runs.
    #[test]
    fn a_turn_claude_code_starts_by_itself_is_recorded() {
        let root = super::super::tests::temp_home().join("self-started-turn");
        let dir = chat_dir(&root);
        update(&root, |chat| {
            chat.state.turns = 1;
            chat.state.running = Some(live_turn());
            chat.state.live = Some(LiveProcess {
                consumed: true,
                ..process()
            });
            Ok(())
        })
        .unwrap();
        let mut t = Tail::new(1, crate::chat::ChatBackend::Claude);
        let mut feed = |line: Value| {
            let no = t.line_no;
            t.line_no += 1;
            update(&root, |chat| {
                line_in(chat, &mut t, &line.to_string(), no, false)
            })
            .unwrap();
        };
        feed(
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"./deploy.sh prod","run_in_background":true}}]}}),
        );
        feed(
            json!({"type":"system","subtype":"task_started","task_id":"bgx","tool_use_id":"c1","description":"Deploy","is_backgrounded":true,"task_type":"local_bash"}),
        );
        let tasks = super::super::status(&root).background_tasks;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].command.as_deref(), Some("./deploy.sh prod"));
        assert_eq!(tasks[0].description, "Deploy");
        feed(
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"Command running in background with ID: bgx. Output is being written to: /tmp/bgx.output"}]}}),
        );
        feed(json!({"type":"result","subtype":"success","total_cost_usd":1.0,"result":"started"}));
        assert!(read_state(&dir, &root).running.is_none());

        // Idle: the task fails, then Claude Code wakes itself.
        feed(
            json!({"type":"system","subtype":"task_updated","task_id":"bgx","patch":{"status":"failed","end_time":1}}),
        );
        feed(
            json!({"type":"system","subtype":"task_notification","task_id":"bgx","tool_use_id":"c1","status":"failed","summary":"Background command \"Deploy\" failed with exit code 3"}),
        );
        feed(json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
        feed(json!({"type":"system","subtype":"init","session_id":"s"}));
        assert!(
            read_state(&dir, &root).running.is_none(),
            "init alone isn't a turn"
        );
        assert!(super::super::status(&root).background_tasks.is_empty());
        feed(
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"The deploy failed."}]}}),
        );
        let state = read_state(&dir, &root);
        let running = state.running.as_ref().expect("a self-started turn");
        assert_eq!((running.turn, running.task.as_str()), (2, WAKE_TASK));
        assert!(running.messages.is_empty());
        feed(
            json!({"type":"result","subtype":"success","total_cost_usd":1.5,"result":"The deploy failed."}),
        );
        let state = read_state(&dir, &root);
        assert!(state.running.is_none());
        assert_eq!(state.live.as_ref().unwrap().turns, 2);

        let entries = super::super::read_entries(&dir);
        let task_end = entries
            .iter()
            .find(|e| matches!(e.entry, ChatEntryKind::TaskEnd { .. }))
            .expect("the task's end");
        assert_eq!(task_end.turn, None, "it ended while no turn ran");
        let ChatEntryKind::TaskEnd {
            command,
            status,
            exit_code,
            ..
        } = &task_end.entry
        else {
            unreachable!()
        };
        assert_eq!(
            (command.as_str(), status.as_str(), *exit_code),
            ("./deploy.sh prod", "failed", Some(3))
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| matches!(e.entry, ChatEntryKind::TaskEnd { .. }))
                .count(),
            1
        );
        let turn2: Vec<&ChatEntryKind> = entries
            .iter()
            .filter(|e| e.turn == Some(2))
            .map(|e| &e.entry)
            .collect();
        assert!(
            matches!(turn2.first(), Some(ChatEntryKind::TurnStart { messages, .. }) if messages.is_empty()),
            "{turn2:?}"
        );
        assert!(
            turn2
                .iter()
                .any(|e| matches!(e, ChatEntryKind::Assistant { .. }))
        );
        let Some(ChatEntryKind::TurnEnd { usage, error, .. }) = turn2.last() else {
            panic!("the turn ends: {turn2:?}");
        };
        assert_eq!(*error, None);
        assert_eq!(usage.cost_usd, Some(0.5), "its own cost, not the process's");
        let records = std::fs::read_to_string(dir.join("turns.jsonl")).unwrap();
        let last: Value = serde_json::from_str(records.lines().last().unwrap()).unwrap();
        assert_eq!(last["task"], WAKE_TASK);
    }

    /// L136 part 2b: a foreground Bash call is a task while it runs (with
    /// its call's id, for the apps), leaves when its result comes, and
    /// moves to the background when the result says it went there. The
    /// owner's stop goes to Claude Code as a `stop_task` control request.
    #[test]
    fn foreground_tasks_follow_the_stream_and_stop_by_request() {
        let root = super::super::tests::temp_home().join("foreground-tasks");
        let dir = chat_dir(&root);
        update(&root, |chat| {
            chat.state.turns = 1;
            chat.state.running = Some(live_turn());
            chat.state.live = Some(LiveProcess {
                consumed: true,
                ..process()
            });
            Ok(())
        })
        .unwrap();
        let mut t = Tail::new(1, crate::chat::ChatBackend::Claude);
        let mut feed = |line: Value| {
            let no = t.line_no;
            t.line_no += 1;
            update(&root, |chat| {
                line_in(chat, &mut t, &line.to_string(), no, false)
            })
            .unwrap()
            .0
        };
        feed(
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"cargo build"}}]}}),
        );
        assert!(feed(
            json!({"type":"system","subtype":"task_started","task_id":"f1","tool_use_id":"c1","description":"Build","is_backgrounded":false,"task_type":"local_bash"})
        ));
        let status = super::super::status(&root);
        assert!(status.background_tasks.is_empty());
        let fg = &status.foreground_tasks;
        assert_eq!(fg.len(), 1);
        assert_eq!(
            (
                fg[0].id.as_str(),
                fg[0].tool_use_id.as_deref(),
                fg[0].command.as_deref()
            ),
            ("f1", Some("c1"), Some("cargo build"))
        );
        assert!(feed(
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"Finished"}]}})
        ));
        assert!(super::super::status(&root).foreground_tasks.is_empty());

        // A second call goes to the background after 30 s.
        feed(
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c2","name":"Bash","input":{"command":"./poll.sh"}}]}}),
        );
        feed(
            json!({"type":"system","subtype":"task_started","task_id":"f2","tool_use_id":"c2","is_backgrounded":false,"task_type":"local_bash"}),
        );
        feed(
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c2","content":"Command was moved to the background (ID: f2). Output is being written to: /tmp/f2.output"}]}}),
        );
        let status = super::super::status(&root);
        assert!(status.foreground_tasks.is_empty());
        assert_eq!(status.background_tasks[0].id, "f2");
        assert_eq!(
            status.background_tasks[0].command.as_deref(),
            Some("./poll.sh")
        );

        // The stop request, read from the FIFO as Claude Code would.
        std::fs::create_dir_all(live_dir(&dir)).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(fifo_path(&dir, 1))
                .status()
                .unwrap()
                .success()
        );
        let mut reader = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(fifo_path(&dir, 1))
            .unwrap();
        let stopped = super::super::tasks::stop(&root, "f2", Some("human:aron")).unwrap();
        assert!(!stopped.already);
        let mut buf = [0u8; 4096];
        let n = reader.read(&mut buf).unwrap();
        let line: Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(line["type"], "control_request");
        assert_eq!(
            line["request"],
            json!({"subtype": "stop_task", "task_id": "f2"})
        );
        let p = read_state(&dir, &root).live.unwrap();
        assert_eq!(p.stopping[0].request, line["request_id"].as_str().unwrap());
        // Claude Code reports it killed: the task's end says so, it's gone.
        feed(
            json!({"type":"system","subtype":"task_notification","task_id":"f2","tool_use_id":"c2","status":"killed","summary":"Background command \"./poll.sh\" was stopped"}),
        );
        let entries = super::super::read_entries(&dir);
        let end = entries
            .iter()
            .find_map(|e| match &e.entry {
                ChatEntryKind::TaskEnd { status, text, .. } => Some((status.clone(), text.clone())),
                _ => None,
            })
            .expect("the task's end");
        assert_eq!(end.0, "killed");
        assert!(end.1.ends_with("(stopped by human:aron)"), "{}", end.1);
        assert!(read_state(&dir, &root).live.unwrap().stopping.is_empty());
        assert!(super::super::status(&root).background_tasks.is_empty());
        // A turn's end clears what's left in the foreground.
        update(&root, |chat| {
            chat.state
                .live
                .as_mut()
                .unwrap()
                .foreground
                .push(BackgroundTask {
                    id: "f3".into(),
                    description: String::new(),
                    command: None,
                    task_type: "local_agent".into(),
                    started_at: 0,
                    tool_use_id: None,
                    stopping: false,
                });
            Ok(())
        })
        .unwrap();
        feed(json!({"type":"result","subtype":"success","total_cost_usd":0.1}));
        assert!(read_state(&dir, &root).live.unwrap().foreground.is_empty());
    }

    /// A process that never took a message in (one that can't do live
    /// turns prints its answer without echoing the batch) doesn't start
    /// turns by itself; the fallback handles it.
    #[test]
    fn only_a_working_live_process_starts_turns_by_itself() {
        let root = super::super::tests::temp_home().join("no-self-start");
        let dir = chat_dir(&root);
        update(&root, |chat| {
            chat.state.live = Some(process());
            Ok(())
        })
        .unwrap();
        let mut t = Tail::new(1, crate::chat::ChatBackend::Claude);
        let line = json!({"type":"assistant","message":{"content":[{"type":"text","text":"noted"}]},"parent_tool_use_id":null});
        update(&root, |chat| {
            line_in(chat, &mut t, &line.to_string(), 0, false)
        })
        .unwrap();
        let state = read_state(&dir, &root);
        assert!(state.running.is_none());
        assert_eq!(state.turns, 0);
    }

    #[test]
    fn a_close_that_stops_tasks_says_so_unless_the_owner_asked() {
        let mut p = process();
        p.closing = Some((IDLE.into(), 0));
        assert_eq!(tasks_stopped_notice(&p), None, "no tasks: quiet");
        p.tasks.push(BackgroundTask {
            id: "b1".into(),
            command: None,
            description: "Restart Metro from the main checkout".into(),
            task_type: "local_bash".into(),
            started_at: 0,
            tool_use_id: None,
            stopping: false,
        });
        let idle = tasks_stopped_notice(&p).unwrap();
        assert!(
            idle.ends_with(" of silence: shutting down the chat's background service (Restart Metro from the main checkout). Your next message picks up the same conversation."),
            "{idle}"
        );
        p.closing = Some(("the model changed".into(), 0));
        assert_eq!(
            tasks_stopped_notice(&p).unwrap(),
            "Closing the chat stopped its background task (the model changed): Restart Metro from the main checkout"
        );
        p.closing = Some((STOP_TASKS.into(), 0));
        assert_eq!(tasks_stopped_notice(&p), None);
        assert_eq!(silence(Duration::from_secs(900)), "15 minutes");
        assert_eq!(silence(Duration::from_secs(60)), "1 minute");
        assert_eq!(silence(Duration::from_secs(90)), "90 seconds");
    }
}
