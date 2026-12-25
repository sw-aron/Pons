//! Claude's FIFO, replay/control protocol, launch and task tracking.
use super::{StreamParser, claude_args, claude_program};
use crate::agents;
use crate::chat::live::{BackgroundTask, LiveProcess};
use crate::chat::tasks::{FORGET_AFTER, running, what};
use crate::chat::{
    Chat, ChatEntryKind, RunningTurn, approvals, attachments, bash_hook, chat_actor, chat_sandbox,
    chat_thread, effective_approval_mode, new_session_id, now_ms,
};
use pons_platform::process;
use serde_json::{Value, json};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Track background (and foreground) tasks from a `system` stream line
/// (`parser` has seen it already, so it knows the commands). Returns whether
/// either set changed.
pub(crate) fn track_tasks(p: &mut LiveProcess, event: &Value, parser: &StreamParser) -> bool {
    if event.get("type").and_then(Value::as_str) != Some("system") {
        return false;
    }
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let before = (p.tasks.clone(), p.foreground.clone());
    let id = text(event, "task_id");
    let task = |id: String, description: String, task_type: String| BackgroundTask {
        command: parser.task_command(&id),
        tool_use_id: parser.task_tool_use(&id),
        started_at: now_ms(),
        description,
        task_type,
        stopping: false,
        id,
    };
    match event.get("subtype").and_then(Value::as_str).unwrap_or("") {
        "background_tasks_changed" => {
            let Some(tasks) = event.get("tasks").and_then(Value::as_array) else {
                return false;
            };
            let now = now_ms();
            let known = |id: &str| {
                before
                    .0
                    .iter()
                    .chain(&before.1)
                    .find(|b| b.id == id)
                    .cloned()
            };
            p.tasks = tasks
                .iter()
                .filter_map(|t| {
                    let id = text(t, "task_id");
                    if id.is_empty() {
                        return None;
                    }
                    let seen = known(&id);
                    Some(BackgroundTask {
                        description: text(t, "description"),
                        task_type: text(t, "task_type"),
                        command: seen
                            .as_ref()
                            .and_then(|b| b.command.clone())
                            .or_else(|| parser.task_command(&id)),
                        tool_use_id: seen
                            .as_ref()
                            .and_then(|b| b.tool_use_id.clone())
                            .or_else(|| parser.task_tool_use(&id)),
                        started_at: seen.map_or(now, |b| b.started_at),
                        stopping: false,
                        id,
                    })
                })
                .collect();
            let tasks = p.tasks.clone();
            p.foreground.retain(|f| !tasks.iter().any(|t| t.id == f.id));
        }
        "task_started" if !id.is_empty() => {
            let backgrounded = event["is_backgrounded"] == true;
            let new = task(
                id.clone(),
                text(event, "description"),
                text(event, "task_type"),
            );
            let list = if backgrounded {
                &mut p.tasks
            } else {
                &mut p.foreground
            };
            if !list.iter().any(|t| t.id == id) {
                list.push(new);
            }
        }
        "task_updated" | "task_notification" if !id.is_empty() => {
            let status = event
                .get("patch")
                .and_then(|patch| patch.get("status"))
                .or_else(|| event.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !status.is_empty() && !matches!(status, "running" | "pending") {
                p.tasks.retain(|t| t.id != id);
                p.foreground.retain(|t| t.id != id);
            } else if event["patch"]["is_backgrounded"] == true {
                to_background(p, &id);
            }
        }
        _ => return false,
    }
    (p.tasks.clone(), p.foreground.clone()) != before
}

/// Move foreground task `id` to the background tasks.
pub(crate) fn to_background(p: &mut LiveProcess, id: &str) {
    if let Some(i) = p.foreground.iter().position(|t| t.id == id) {
        let task = p.foreground.remove(i);
        if !p.tasks.iter().any(|t| t.id == id) {
            p.tasks.push(task);
        }
    }
}

/// A foreground task whose call got its result has ended, or went to the
/// background (the result says so). Returns whether anything changed.
pub(crate) fn results_end_foreground(
    p: &mut LiveProcess,
    kinds: &[ChatEntryKind],
    parser: &StreamParser,
) -> bool {
    let mut changed = false;
    for kind in kinds {
        let ChatEntryKind::ToolResult { id: call, .. } = kind else {
            continue;
        };
        let ended: Vec<String> = p
            .foreground
            .iter()
            .filter(|t| t.tool_use_id.as_deref() == Some(call.as_str()))
            .map(|t| t.id.clone())
            .collect();
        for id in ended {
            changed = true;
            if parser.task_backgrounded(&id) {
                to_background(p, &id);
            } else {
                p.foreground.retain(|t| t.id != id);
            }
        }
    }
    changed
}

/// Give tasks the shell command (and call) that started them once the
/// parser knows it (a result saying the command went to the background can
/// come after the task did). Returns whether any changed.
pub(crate) fn fill_commands(p: &mut LiveProcess, parser: &StreamParser) -> bool {
    let mut changed = false;
    for task in p.tasks.iter_mut().chain(p.foreground.iter_mut()) {
        if task.command.is_none() {
            task.command = parser.task_command(&task.id);
            changed |= task.command.is_some();
        }
        if task.tool_use_id.is_none() {
            task.tool_use_id = parser.task_tool_use(&task.id);
            changed |= task.tool_use_id.is_some();
        }
    }
    changed
}

pub(crate) fn log_path(dir: &Path, n: u64) -> PathBuf {
    dir.join("turns").join(format!("p{n}.log"))
}

pub(crate) fn live_dir(dir: &Path) -> PathBuf {
    dir.join("live")
}

pub(crate) fn fifo_path(dir: &Path, n: u64) -> PathBuf {
    live_dir(dir).join(format!("{n}.in"))
}

pub(crate) fn exit_path(dir: &Path, n: u64) -> PathBuf {
    live_dir(dir).join(format!("{n}.exit"))
}

pub(crate) fn write_lock_path(dir: &Path, n: u64) -> PathBuf {
    live_dir(dir).join(format!("{n}.in.lock"))
}

/// Start closing the live process (TERM to its group).
pub(crate) fn close(dir: &Path, p: &mut LiveProcess, why: &str) -> Result<(), String> {
    let exit = exit_path(dir, p.n);
    crate::stopping::stop(WHAT, p.pid, &exit, process::terminate)?;
    if p.closing.is_none() {
        p.closing = Some((why.to_owned(), now_ms()));
    }
    Ok(())
}

/// The live process, in errors.
const WHAT: &str = "the chat's agent";

pub(crate) fn kill(p: &LiveProcess) -> Result<(), String> {
    process::kill(p.pid).map_err(|e| crate::stopping::failed(WHAT, &e))
}

/// How long the live process may go without taking in any of a line being
/// written before it's presumed stuck (it stopped reading its input):
/// `$PONS_CHAT_WRITE_SECS` (fractions allowed), else [`DEFAULT_WRITE_SECS`].
/// The clock restarts whenever it takes some in, so a process that's slow
/// to read a big message (a busy computer) isn't mistaken for a stuck one
/// (#227).
pub fn write_timeout() -> Duration {
    std::env::var("PONS_CHAT_WRITE_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|s| *s >= 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(Duration::from_secs(DEFAULT_WRITE_SECS))
}

/// The default [`write_timeout`].
pub const DEFAULT_WRITE_SECS: u64 = 30;
/// How long `stop` (under the chat's lock) waits to write its interrupt.
const INTERRUPT_WRITE: Duration = Duration::from_secs(1);

/// How [`write_line`]'s timeout counts.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Patience {
    /// Give up once the process has taken in nothing for this long: neither
    /// this line nor, while waiting for our turn, another writer's (#227).
    Progress(Duration),
    /// Give up this long after starting, however it's going (for writes
    /// under the chat's lock, which must not wait long).
    Total(Duration),
}

/// Why a line couldn't be written to the live process.
#[derive(Debug)]
pub(crate) enum WriteError {
    /// The process stopped taking in the line before it was all in (see
    /// [`Patience`]): it isn't reading its input, and part of the line may
    /// be in the pipe.
    Timeout,
    Failed(String),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("the chat's process stopped reading its input"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}

/// Write one line to the live process's stdin, giving up as `patience`
/// says. Never blocks past that (#159): the FIFO is written non-blocking,
/// and writers take turns through `live/<n>.in.lock` so lines don't
/// interleave. The writer holding it bumps the lock file's modified time
/// whenever the process takes some in, so a writer waiting its turn behind
/// a big message that's going in slowly doesn't take the process for stuck.
/// Must not be called with [`Patience::Progress`] or a long timeout under
/// the chat's lock.
pub(crate) fn write_line(
    dir: &Path,
    n: u64,
    line: &str,
    patience: Patience,
) -> Result<(), WriteError> {
    use std::time::{Instant, SystemTime};
    let (timeout, progress) = match patience {
        Patience::Progress(t) => (t, true),
        Patience::Total(t) => (t, false),
    };
    // When it last took something in (as far as this writer knows).
    let mut moved = Instant::now();
    let fifo = fifo_path(dir, n);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(write_lock_path(dir, n))
        .map_err(|e| WriteError::Failed(format!("opening the chat's input lock: {e}")))?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(WriteError::Failed(format!("locking the chat's input: {e}")));
            }
        }
        if progress {
            // The writer ahead of us got some in since we last looked.
            let bumped = lock
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .and_then(|ago| Instant::now().checked_sub(ago));
            if let Some(t) = bumped.filter(|t| *t > moved) {
                moved = t;
            }
        }
        if moved.elapsed() >= timeout {
            return Err(WriteError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Read+write never blocks on opening a FIFO, and the wrapper holds it
    // open for reading through the process.
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options
        .open(&fifo)
        .map_err(|e| WriteError::Failed(format!("opening the chat's input: {e}")))?;
    let data = format!("{line}\n");
    let mut rest = data.as_bytes();
    while !rest.is_empty() {
        match file.write(rest) {
            Ok(0) => {
                return Err(WriteError::Failed(
                    "writing to the chat: no progress".into(),
                ));
            }
            Ok(k) => {
                rest = &rest[k..];
                if progress {
                    moved = Instant::now();
                    let _ = lock.set_modified(SystemTime::now());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if moved.elapsed() >= timeout {
                    return Err(WriteError::Timeout);
                }
                // The process went away (closed or discarded meanwhile).
                if !fifo.exists() || exit_path(dir, n).exists() {
                    return Err(WriteError::Failed("the chat's process went away".into()));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(WriteError::Failed(format!("writing to the chat: {e}"))),
        }
    }
    Ok(())
}

/// A stream-json user message, its fields in a fixed order (the content
/// last): plain text, or image blocks then the text when there are images.
pub(crate) fn user_line(uuid: &str, text: &str, images: &[attachments::ChatAttachment]) -> String {
    let content = if images.iter().any(|a| attachments::is_image(&a.mime)) {
        attachments::content_blocks(text, images)
    } else {
        Value::from(text)
    };
    format!(
        r#"{{"type":"user","uuid":{},"session_id":"","parent_tool_use_id":null,"message":{{"role":"user","content":{}}}}}"#,
        Value::from(uuid),
        content
    )
}

/// Ask the live process to interrupt its turn. Called from `stop` (under the
/// chat's lock), so it waits only briefly: if the line can't go in (the
/// process isn't reading, or a big message is still being written), the
/// caller closes the process instead.
pub(crate) fn interrupt(dir: &Path, p: &LiveProcess) -> Result<(), String> {
    let line = json!({
        "type": "control_request",
        "request_id": format!("pons-stop-{}", now_ms()),
        "request": { "subtype": "interrupt" },
    });
    write_line(
        dir,
        p.n,
        &line.to_string(),
        Patience::Total(INTERRUPT_WRITE),
    )
    .map_err(|e| e.to_string())
}

/// Ask the live process to stop one task (Claude Code's `stop_task`
/// control request, L136 part 2b, decision 22): it ends the command and
/// reports it `killed`, and the turn (if any) carries on. Waits only
/// briefly, like [`interrupt`].
pub(crate) fn stop_task(
    dir: &Path,
    p: &LiveProcess,
    task_id: &str,
    request_id: &str,
) -> Result<(), String> {
    let line = json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "stop_task", "task_id": task_id },
    });
    write_line(
        dir,
        p.n,
        &line.to_string(),
        Patience::Total(INTERRUPT_WRITE),
    )
    .map_err(|e| e.to_string())
}

/// Why the process ended, from its last stderr lines.
pub(crate) fn tail_error(stderr: &[String], exit_code: Option<i32>) -> String {
    let tail = stderr[stderr.len().saturating_sub(5)..].join("\n");
    match (exit_code, tail.is_empty()) {
        (Some(c), true) => format!("claude exited with code {c}"),
        (None, true) => "the turn's process went away".to_owned(),
        (_, false) => tail,
    }
}

/// Whether the process died because this `claude` doesn't know the live
/// flags (no JSON at all, an error naming them).
pub(crate) fn unsupported(
    any_json: bool,
    stderr: &[String],
    exit_code: Option<i32>,
) -> Option<String> {
    if any_json || exit_code == Some(0) {
        return None;
    }
    let text = stderr.join("\n");
    let lower = text.to_lowercase();
    [
        "input-format",
        "replay-user-messages",
        "include-partial-messages",
        "unknown option",
    ]
    .iter()
    .any(|flag| lower.contains(flag))
    .then(|| text.trim().to_owned())
}

/// Start the live process (under the chat's lock): a FIFO for stdin, the
/// log for stdout and stderr.
pub(crate) fn spawn(root: &Path, chat: &mut Chat) -> Result<Started, String> {
    if cfg!(windows) {
        return Err("the chat can't keep its agent running between turns on Windows".into());
    }
    let dir = chat.dir.clone();
    std::fs::create_dir_all(live_dir(&dir)).map_err(|e| e.to_string())?;
    chat.state.procs += 1;
    let n = chat.state.procs;
    let resumed = chat.state.session_started && chat.state.session_id.is_some();
    let session_id = match (&chat.state.session_id, resumed) {
        (Some(id), true) => id.clone(),
        _ => new_session_id(),
    };
    chat.state.session_id = Some(session_id.clone());
    let fifo = fifo_path(&dir, n);
    let exit = exit_path(&dir, n);
    let _ = std::fs::remove_file(&fifo);
    let _ = std::fs::remove_file(&exit);
    let made = Command::new("mkfifo")
        .arg("-m")
        .arg("600")
        .arg(&fifo)
        .status()
        .map_err(|e| format!("could not run mkfifo: {e}"))?;
    if !made.success() {
        return Err(format!("could not create {}", fifo.display()));
    }
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .map_err(|e| format!("opening {}: {e}", fifo.display()))?;
    let log = log_path(&dir, n);
    let out = pons_platform::private::create(&log)
        .map_err(|e| format!("creating the chat's log: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let model = chat.state.model.clone();
    let effort = chat.state.effort.clone();
    let mode = effective_approval_mode(&chat.state);
    let turn = RunningTurn {
        backend: chat.state.backend,
        turn: 0,
        pid: 0,
        started_at: now_ms(),
        messages: Vec::new(),
        session_id: session_id.clone(),
        resumed,
        model: model.clone(),
        effort: effort.clone(),
        stop_requested: false,
        spawn_error: None,
        task: String::new(),
        live: Some(n),
        first_line: 0,
        stop_at: None,
        sandboxed: false,
    };
    let sandboxed = chat_sandbox(root, model.as_deref())?;
    let mut run: Vec<std::ffi::OsString> = vec![claude_program()];
    run.extend(
        claude_args(root, &turn, mode, sandboxed.as_ref())?
            .into_iter()
            .map(Into::into),
    );
    let filter =
        crate::chat::live::preview::executable().filter(|_| crate::chat::threads::workspace(root));
    if filter.is_some() {
        run.push("--include-partial-messages".into());
    }
    // In the sandbox, Pons's wrapper runs it: its input is the FIFO, read
    // only, as for claude itself.
    let run = match &sandboxed {
        Some(sandboxed) => sandboxed.argv(&run)?,
        None => run,
    };
    let mut command = Command::new("sh");
    command.arg("-c").arg(WRAPPER).arg("sh");
    if let Some(exe) = filter {
        command.arg(exe).arg(n.to_string()).arg(&session_id);
    } else {
        command.arg("");
    }
    command
        .args(&run)
        .current_dir(root)
        .env("PONS_CHAT_FIFO", &fifo)
        .env("PONS_AGENT_EXIT", &exit)
        .env("PONS_ACTOR", chat_actor(root, model.as_deref()))
        .env("PONS_THREAD", chat_thread(root))
        .env("PONS_CHAT", root)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    pons_platform::run_env::clear(&mut command);
    approvals::claude_env(&mut command);
    bash_hook::env(&mut command);
    agents::guard_api_billing(&mut command);
    crate::agent_guard::check_command(&command, &claude_program())?;
    let child = process::spawn_detached(&mut command)
        .map_err(|e| format!("could not start claude: {e}"))?;
    chat.state.live = Some(LiveProcess {
        n,
        pid: child.id(),
        started_at: now_ms(),
        session_id,
        resumed,
        model,
        effort,
        approval_mode: mode,
        lines: 0,
        cost_seen: 0.0,
        idle_since: now_ms(),
        sent: Vec::new(),
        consumed: false,
        turns: 0,
        closing: None,
        tasks: Vec::new(),
        foreground: Vec::new(),
        stopping: Vec::new(),
        sandboxed: sandboxed.is_some(),
    });
    Ok(Started { child, _fifo: hold })
}

/// The `sh` script that runs a live process. fd 3 holds the FIFO open, so
/// claude never sees end of input when a runner goes away; claude itself
/// doesn't get fd 3 or the wrapper's variables. Holding it open also means
/// nothing would ever end the process once no runner comes back, so a
/// watcher stops the wrapper's process group (claude, a sandbox's `pons
/// door`, background tasks) once the FIFO is gone: the chat or its home was
/// deleted, e.g. a test's temp dir (#249); it checks every 2 s. The wrapper leads its own group
/// (`spawn_detached`), so `kill 0` reaches only the process's own. Once
/// claude has ended the wrapper's stderr goes, so the shell's notice that the
/// watcher was stopped doesn't end up in the log.
/// The optional filter belongs to the detached wrapper so daemon restarts
/// never break its pipe. Preserve the provider's exit status across the
/// pipeline, and publish the exit marker only after the filter drains.
const WRAPPER: &str = concat!(
    "pons_fifo=\"$PONS_CHAT_FIFO\"; pons_exit=\"$PONS_AGENT_EXIT\"; unset PONS_CHAT_FIFO PONS_AGENT_EXIT; ",
    "exec 3<>\"$pons_fifo\"; ",
    "(while [ -p \"$pons_fifo\" ]; do sleep 2; done; kill -TERM 0) 3<&- </dev/null >/dev/null 2>&1 & pons_watch=$!; ",
    r#"filter="$1"; shift; if [ -n "$filter" ]; then "#,
    r#"n="$1"; session="$2"; shift 2; "#,
    r#"( "$@" < "$pons_fifo" 3<&- 2>&1; echo $? > "$pons_exit.tmp" ) | "#,
    r#""$filter" --filter-live-prose "$n" "$session" 3<&-; filtered=$?; "#,
    r#"pons_status=1; if [ "$filtered" = 0 ]; then read -r pons_status < "$pons_exit.tmp" || pons_status=1; fi; "#,
    r#"else "$@" < "$pons_fifo" 3<&-; pons_status=$?; fi; exec 2>/dev/null; kill "$pons_watch"; "#,
    "echo $pons_status > \"$pons_exit.tmp\" && mv \"$pons_exit.tmp\" \"$pons_exit\"",
);

/// A live process this runner started.
pub(crate) struct Started {
    pub(crate) child: Child,
    _fifo: File,
}

/// `request_id` prefix of Pons's `stop_task` control requests.
pub(crate) const REQUEST_PREFIX: &str = "pons-task-stop-";

/// A new `request_id` for a `stop_task` request for task `id`.
pub(crate) fn request_id(id: &str) -> String {
    format!("{REQUEST_PREFIX}{id}-{}", now_ms())
}

/// A stream line seen by the runner: Claude Code refusing a `stop_task`
/// gives the stop up with a notice, a stopped task's `task_end` says
/// `stopped` and who did it, and stops of tasks that left a while ago are
/// forgotten. Notices go in `kinds`, after the line's own entries.
pub(crate) fn line_in(p: &mut LiveProcess, event: &Value, kinds: &mut Vec<ChatEntryKind>) {
    if p.stopping.is_empty() {
        return;
    }
    if event.get("type").and_then(Value::as_str) == Some("control_response") {
        let response = &event["response"];
        let request = response.get("request_id").and_then(Value::as_str);
        if response.get("subtype").and_then(Value::as_str) == Some("error")
            && let Some(i) = p
                .stopping
                .iter()
                .position(|s| Some(s.request.as_str()) == request)
        {
            let stop = p.stopping.remove(i);
            let error = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("no reason given");
            kinds.push(ChatEntryKind::Notice {
                text: format!(
                    "Couldn't stop {}: Claude Code said {}. It's still running.",
                    what(&stop),
                    agents::clip(error, 300)
                ),
            });
        }
    }
    for kind in kinds.iter_mut() {
        if let ChatEntryKind::TaskEnd {
            task_id,
            status,
            text,
            ..
        } = kind
            && let Some(i) = p.stopping.iter().position(|s| &s.id == task_id)
        {
            let stop = p.stopping.remove(i);
            if !matches!(status.as_str(), "killed" | "stopped") {
                *status = "stopped".to_owned();
            }
            text.push_str(&format!(" (stopped by {})", stop.by));
        }
    }
    let now = now_ms();
    let gone: Vec<bool> = p
        .stopping
        .iter()
        .map(|s| !running(p, &s.id) && now - s.at >= FORGET_AFTER.as_millis() as i64)
        .collect();
    let mut gone = gone.into_iter();
    p.stopping.retain(|_| !gone.next().unwrap_or(false));
}
