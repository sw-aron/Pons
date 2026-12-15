//! Codex repo-chat transport. The runner owns stdio; it never replays uncertain
//! input, falls back to exec, or reconnects to a shared Codex daemon.
mod client;
mod isolation;
mod parser;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{self, ChatBackend, ChatEntryKind, RunningTurn};
use client::Client;
pub(crate) use parser::Parser;
use parser::Totals;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Durable {
    pub generation: u64,
    #[serde(default)]
    pub child_pid: Option<u32>,
    #[serde(default)]
    pub child_token: Option<String>,
    /// Pons session binding, created before Codex returns its native thread id.
    #[serde(default)]
    pub policy_session: Option<String>,
    pub native_turn: Option<String>,
    pub input_id: Option<String>,
    pub delivery: Delivery,
    /// Last fully accounted thread total. None means incomplete/unknown, not zero.
    pub usage_total: Option<Totals>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    #[default]
    Queued,
    Sending,
    Accepted,
    Uncertain,
    Completed,
}

pub(crate) fn prepare(dir: &Path, turn: &RunningTurn, prompt: &str) -> Result<(u32, bool), String> {
    pons_platform::private::write(&chat::turn_file(dir, turn.turn, "prompt"), prompt)
        .map_err(|e| e.to_string())?;
    // Not Pons's sandbox (Settings › Agents): Codex's own read-only sandbox
    // is checked separately, so don't claim the Pons one in status.
    Ok((0, false))
}

fn developer_prompt(root: &Path) -> String {
    // Keep the common instructions, replacing only Claude-specific execution
    // capabilities. Even small changes must be delegated in this release.
    let mut prompt = chat::PROMPT
        .replace("{{repo}}", &root.to_string_lossy())
        .replace(
            "{{repo_name}}",
            &root.file_name().unwrap_or_default().to_string_lossy(),
        )
        .replace("{{lanes_dir}}", &chat::lanes_dir(root).to_string_lossy());
    if let (Some(start), Some(end)) = (
        prompt.find("- If you do run a shell command:"),
        prompt.find("- Edits in a lane"),
    ) {
        prompt.replace_range(start..end, "- Native commands are read-only and have no network. Delegate all writes, builds and network work to Pons lane agents. There are no native approval cards, background controls or live steering.\n");
    }
    prompt = prompt
        .replace(
            "Do it yourself:",
            "Delegate the implementation to one lane agent:",
        )
        .replace(
            "2. Edit files inside the returned lane path.",
            "2. Start a lane agent with `pons_agent_start` to edit the returned lane path.",
        )
        .replace(
            "fix them in the lane and land again",
            "ask the lane agent to fix them and land again",
        );
    prompt = prompt.replace("There is no shell:", "For workflow operations,")
        .replace("(Read, Grep, Glob)", "(read files and search)")
        .replace("Never tell them to use Claude Code's\nTerminal panel or its `!` prefix: they're in Pons, not Claude Code.", "Direct the owner to Pons's command composer.");
    prompt = prompt
        .replace("Use `AskUserQuestion` only when you can't go on without the answer.", "If you cannot continue without an answer, ask the person in prose and wait for their next message, or use `pons_decision_add`.")
        .replace("I'll do it myself", "one lane agent")
        .replace(
            "fix the `<<<<<<<` markers in the lane",
            "ask the lane agent to resolve the conflict",
        )
        .replace(
            "Or hand it to one agent with `pons_agent_start` if you'd rather not.",
            "Always delegate implementation to a lane agent with `pons_agent_start`.",
        );
    prompt.push_str("\n\nCodex capabilities: delegate even small edits to lane agents. Ask the person in prose or use `pons_decision_add` for decisions. Native question cards are unavailable in this release. Never use native subagents. Messages received mid-turn wait for your next turn.\n");
    prompt
}

fn pons_server(root: &Path, model: Option<&str>, session: &str) -> Value {
    // Codex inherits a small default OS environment for stdio MCP children.
    // No PONS transport variable is inherited: build this identity explicitly.
    let mut env = serde_json::Map::new();
    for (key, value) in chat::chat_identity(root, model) {
        env.insert(key.into(), value.into());
    }
    if let Ok(home) = std::env::var("PONS_HOME") {
        env.insert("PONS_HOME".into(), home.into());
    }
    env.insert(
        "PONS_SOCKET".into(),
        // ponsd sets PONS_SOCKET to its actual listener before starting chats.
        crate::socket_path().to_string_lossy().into_owned().into(),
    );
    env.insert("PONS_DAEMON".into(), "require".into());
    // Codex does not inherit arbitrary env into MCP children. Keep the card
    // lifetime and the checked client timeout on the same launch policy.
    env.insert(
        "PONS_APPROVAL_TIMEOUT_SECS".into(),
        chat::approvals::timeout().as_secs_f64().to_string().into(),
    );
    // Only this server delegates approval to Pons (decision 33). Without this,
    // Codex rejects MCP calls under approvalPolicy=never before --enforce runs.
    // 0.159.2 config/schema: tool_timeout_sec is a number (f64 seconds).
    serde_json::json!({"default_tools_approval_mode":"approve", "tool_timeout_sec":chat::approvals::mcp_tool_timeout().as_secs_f64(), "command":chat::pons_bin(), "args":["mcp", "--enforce", session], "enabled":true, "env":env, "env_vars":[]})
}

/// Called under the runner lock, before any cold resume. EOF normally stops
/// the old server; a killed runner may have left it alive. Never start a new
/// connection while the persisted generation's process can still be running.
pub(crate) fn reap_orphan(root: &Path) -> Result<(), String> {
    let state = chat::read_state(&chat::chat_dir(root), root);
    let Some(durable) = state.codex else {
        return Ok(());
    };
    ensure_child_gone(&durable)?;
    let pid = durable.child_pid;
    chat::update(root, |chat| {
        if let Some(current) = &mut chat.state.codex
            && current.generation == durable.generation
            && current.child_pid == pid
        {
            current.child_pid = None;
            current.child_token = None;
        }
        Ok(())
    })?;
    Ok(())
}

/// Also used while archiving, before the persisted child identity is discarded.
pub(crate) fn ensure_child_gone(durable: &Durable) -> Result<(), String> {
    let Some(pid) = durable.child_pid.filter(|p| *p > 0) else {
        return Ok(());
    };
    let same_child = || -> Result<bool, String> {
        if !pons_platform::process::pid_alive(pid) {
            return Ok(false);
        }
        let saved = durable
            .child_token
            .as_ref()
            .ok_or("Cannot identify the previous Codex child; refusing resume")?;
        let current = pons_platform::process::birth_token(pid)
            .ok_or("Cannot inspect the previous Codex child; refusing resume")?;
        Ok(*saved == current)
    };
    let wait = |duration| -> Result<bool, String> {
        let until = Instant::now() + duration;
        while same_child()? && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(!same_child()?)
    };
    if !wait(Duration::from_millis(500))? && same_child()? {
        pons_platform::process::kill(pid).map_err(|e| format!("Stopping orphaned Codex: {e}"))?;
        if !wait(Duration::from_secs(3))? {
            return Err(format!(
                "Codex connection {} (pid {pid}) is still running; refusing resume",
                durable.generation
            ));
        }
    }
    Ok(())
}

fn git_root(root: &Path) -> Result<std::path::PathBuf, String> {
    let output = std::process::Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("Cannot determine git root for Codex config isolation".into());
    }
    let path = String::from_utf8(output.stdout).map_err(|e| e.to_string())?;
    Ok(std::path::PathBuf::from(path.trim()))
}

/// Held by the shared runner lock. Every connection cold-resumes, re-reads
/// config and checks isolation before input. No live steering or fallback.
pub(crate) fn run(root: &Path, emit: &dyn Fn(Value)) -> Result<(), String> {
    let dir = chat::chat_dir(root);
    reap_orphan(root)?;
    if let Some(turn) = chat::read_state(&dir, root).running {
        let durable = chat::read_state(&dir, root).codex.unwrap_or_default();
        let mut parser = Parser::new(
            (!turn.session_id.is_empty()).then(|| turn.session_id.clone()),
            durable.usage_total,
        );
        parser.native_turn = durable.native_turn;
        replay(root, &turn, &mut parser, emit)?;
        complete(root, &turn, &parser, None, emit)?;
    }
    loop {
        if chat::read_state(&dir, root).backend != ChatBackend::Codex {
            return Ok(());
        }
        let briefing = chat::next_turn_briefing(root);
        let Some(mut turn) = chat::start_turn(root, briefing, emit)? else {
            return Ok(());
        };
        // Last turn's delivery state must not describe this one (a failure
        // before input would otherwise read as uncertain or completed).
        chat::update(root, |chat| {
            let durable = chat.state.codex.get_or_insert_with(Durable::default);
            durable.native_turn = None;
            durable.input_id = None;
            durable.delivery = Delivery::Queued;
            Ok(())
        })?;
        let state = chat::read_state(&dir, root);
        let baseline = if turn.resumed {
            state.codex.as_ref().and_then(|d| d.usage_total.clone())
        } else {
            Some(Totals::default())
        };
        let mut parser = Parser::new(None, baseline);
        let result = execute(root, &mut turn, &mut parser, emit);
        let error = result.err().map(|e| {
            let action = if e.contains("no rollout found") {
                " The thread was lost before Codex saved its first input. Reset the Pons session, then resend the request."
            } else { "" };
            format!("{e}.{action}")
        });
        complete(root, &turn, &parser, error, emit)?;
    }
}

fn recovery_notice(turn: &RunningTurn, sent: bool) -> String {
    if sent {
        format!(
            "Codex turn interrupted. Delivery of message(s) {:?} may be incomplete. Codex's own history may still contain these messages, and the chat may act on them. Check the transcript before resending any request. Pons will resume the saved thread on your next message and will not resend these messages automatically.",
            turn.messages
        )
    } else {
        format!(
            "Codex turn ended before message(s) {:?} were sent; Codex did not receive them. Resend them when ready; Pons will not resend them automatically.",
            turn.messages
        )
    }
}

fn execute(
    root: &Path,
    turn: &mut RunningTurn,
    parser: &mut Parser,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let dir = chat::chat_dir(root);
    let state = chat::read_state(&dir, root);
    if chat::effective_approval_mode(&state) != chat::ApprovalMode::Ask {
        return Err("Codex main chat currently supports only Ask mode".into());
    }
    if chat::general::is_general(root) {
        return Err("Codex is not supported in General yet".into());
    }
    if let Some(error) = &turn.spawn_error {
        return Err(error.clone());
    }
    let prompt = std::fs::read_to_string(chat::turn_file(&dir, turn.turn, "prompt"))
        .map_err(|e| e.to_string())?;
    reap_orphan(root)?;
    let (binding, _) = chat::update(root, |chat| {
        let durable = chat.state.codex.get_or_insert_with(Durable::default);
        Ok(durable
            .policy_session
            .get_or_insert_with(chat::new_session_id)
            .clone())
    })?;
    let pons = pons_server(root, turn.model.as_deref(), &binding);
    let mut client = Client::spawn(root, &chat::turn_file(&dir, turn.turn, "stderr"), &pons)?;
    let result = client.open_thread(
        root,
        &git_root(root)?,
        turn.resumed.then_some(turn.session_id.as_str()),
        &developer_prompt(root),
        turn.model.as_deref(),
        pons,
    )?;
    let id = result["thread"]["id"]
        .as_str()
        .ok_or("Codex omitted thread id")?
        .to_owned();
    turn.session_id = id.clone();
    parser.thread = Some(id.clone());
    // Save the returned native id BEFORE startup checks and BEFORE any input.
    chat::update(root, |chat| {
        chat.state.session_id = Some(id.clone());
        chat.state.session_started = true;
        if let Some(running) = &mut chat.state.running {
            running.session_id = id.clone();
        }
        chat.push(
            Some(turn.turn),
            None,
            ChatEntryKind::TurnStart {
                messages: turn.messages.clone(),
                session_id: id,
                resumed: turn.resumed,
                model: turn.model.clone(),
            },
        );
        let durable = chat.state.codex.get_or_insert_with(Durable::default);
        durable.native_turn = None;
        durable.input_id = None;
        durable.delivery = Delivery::Queued;
        durable.usage_total = parser.baseline.clone();
        Ok(())
    })?;
    client.verify_thread()?;
    // Startup notifications are not this turn's transcript or usage. A resume
    // may report a current cumulative baseline; retain it before sending.
    while let Some(value) = client.next(Duration::ZERO)? {
        if value["method"] == "thread/tokenUsage/updated"
            && value["params"]["threadId"] == turn.session_id
        {
            parser.baseline =
                serde_json::from_value(value["params"]["tokenUsage"]["total"].clone()).ok();
        }
    }
    if chat::read_state(&dir, root)
        .running
        .is_some_and(|r| r.stop_requested)
    {
        return Err("Codex stopped before input was sent".into());
    }
    let input_id = chat::new_session_id();
    chat::update(root, |chat| {
        let durable = chat.state.codex.as_mut().ok_or("Codex state missing")?;
        durable.input_id = Some(input_id.clone());
        durable.delivery = Delivery::Sending;
        durable.usage_total = parser.baseline.clone();
        Ok(())
    })?;
    let native_turn = client.start_turn(
        &prompt,
        &input_id,
        turn.model.as_deref(),
        turn.effort.as_deref(),
    )?;
    parser.native_turn = Some(native_turn.clone());
    chat::update(root, |chat| {
        let durable = chat.state.codex.as_mut().ok_or("Codex state missing")?;
        durable.native_turn = Some(native_turn.clone());
        durable.delivery = Delivery::Accepted;
        Ok(())
    })?;
    let mut log = pons_platform::private::append(&chat::turn_file(&dir, turn.turn, "log"))
        .map_err(|e| e.to_string())?;
    let mut line = 0;
    let mut stopped_at = None;
    loop {
        if chat::read_state(&dir, root)
            .running
            .is_some_and(|r| r.stop_requested)
            && stopped_at.is_none()
        {
            stopped_at = Some(Instant::now());
            client.interrupt(&native_turn)?;
        }
        if stopped_at.is_some_and(|at| at.elapsed() > chat::live::STOP_GRACE) {
            return Err("Codex did not finish after Stop; its app-server was shut down".into());
        }
        let Some(value) = client.next(chat::POLL)? else {
            continue;
        };
        // Journal only default notifications for this thread. Config/account
        // responses and unsupported server request payloads can contain secrets.
        if value["params"]["threadId"] != turn.session_id {
            continue;
        }
        let text = value.to_string();
        writeln!(log, "{text}")
            .and_then(|_| log.sync_data())
            .map_err(|e| e.to_string())?;
        publish(root, turn, parser, &text, line, true, emit)?;
        line += 1;
        if parser.complete {
            return Ok(());
        }
    }
}

fn publish(
    root: &Path,
    turn: &RunningTurn,
    parser: &mut Parser,
    text: &str,
    line: u64,
    append: bool,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let event = parser.line(text);
    if append {
        let (_, entries) = chat::update(root, |chat| {
            for entry in event.entries {
                chat.push(Some(turn.turn), Some(line), entry);
            }
            Ok(())
        })?;
        chat::emit_entries(root, &entries, emit);
    }
    Ok(())
}

fn replay(
    root: &Path,
    turn: &RunningTurn,
    parser: &mut Parser,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let dir = chat::chat_dir(root);
    let done = chat::read_entries(&dir)
        .iter()
        .filter(|e| e.turn == Some(turn.turn))
        .filter_map(|e| e.line)
        .max();
    let raw = std::fs::read_to_string(chat::turn_file(&dir, turn.turn, "log")).unwrap_or_default();
    for (line, text) in raw.lines().enumerate() {
        publish(
            root,
            turn,
            parser,
            text,
            line as u64,
            done.is_none_or(|done| line as u64 > done),
            emit,
        )?;
    }
    Ok(())
}

fn complete(
    root: &Path,
    turn: &RunningTurn,
    parser: &Parser,
    error: Option<String>,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let (_, entries) = chat::update(root, |chat| {
        if !chat
            .state
            .running
            .as_ref()
            .is_some_and(|r| r.turn == turn.turn && r.backend == ChatBackend::Codex)
        {
            return Ok(());
        }
        let durable = chat.state.codex.get_or_insert_with(Durable::default);
        // Only a durable sending attempt can have reached Codex.
        let sent = matches!(
            durable.delivery,
            Delivery::Sending | Delivery::Accepted | Delivery::Uncertain
        );
        let error = if parser.complete {
            error
        } else {
            let notice = recovery_notice(turn, sent);
            Some(error.map_or(notice.clone(), |e| format!("{e} {notice}")))
        };
        if let Some(error) = &error {
            chat.push(
                Some(turn.turn),
                None,
                ChatEntryKind::Notice {
                    text: error.clone(),
                },
            );
        }
        let durable = chat.state.codex.get_or_insert_with(Durable::default);
        durable.delivery = if parser.complete {
            Delivery::Completed
        } else if sent {
            Delivery::Uncertain
        } else {
            Delivery::Queued
        };
        // A crash can lose usage after the last snapshot. Don't charge it to
        // the next turn. Resume must provide a fresh baseline in that case.
        durable.usage_total = if parser.complete {
            parser.total.clone()
        } else {
            None
        };
        chat.state.context_tokens = parser.outcome(None).context_tokens.unwrap_or(0);
        chat.state.context_limit = parser.outcome(None).context_window;
        let mut outcome = parser.outcome(error);
        if outcome.error.is_some() {
            outcome.exit_code = Some(1);
        }
        chat::finish_in(chat, turn, outcome)
    })?;
    chat::emit_entries(root, &entries, emit);
    chat::emit_status(root, emit);
    Ok(())
}

/// A completion can be journaled before chat.json is replaced. Its stable
/// Pons run id makes replay idempotent without ever replaying model/tool input.
pub(crate) fn append_cost(path: &Path, record: &chat::ChatCostRecord) -> Result<(), String> {
    let mut bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("reading Codex cost journal: {e}")),
    };
    // Recover an incomplete last append; complete rows always end in newline.
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    if end != bytes.len() {
        pons_platform::private::append(path)
            .and_then(|file| file.set_len(end as u64))
            .map_err(|e| format!("repairing Codex cost journal: {e}"))?;
        bytes.truncate(end);
    }
    for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let row: Value =
            serde_json::from_slice(line).map_err(|e| format!("invalid cost journal: {e}"))?;
        if row["id"] == record.run.id {
            return Ok(());
        }
    }
    let mut file = pons_platform::private::append(path).map_err(|e| e.to_string())?;
    writeln!(
        file,
        "{}",
        serde_json::to_string(record).map_err(|e| e.to_string())?
    )
    .and_then(|_| file.sync_data())
    .map_err(|e| format!("writing Codex cost journal: {e}"))
}
