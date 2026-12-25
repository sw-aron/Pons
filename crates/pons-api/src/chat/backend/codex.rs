//! Codex chat transport. The runner owns stdio; it never replays uncertain
//! input, falls back to exec, or reconnects to a shared Codex daemon.
mod client;
mod isolation;
mod parser;
pub(crate) mod preview;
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

pub(crate) fn developer_prompt(root: &Path) -> String {
    if chat::threads::workspace(root) {
        return chat::threads::PROMPT.to_owned();
    }
    let tools = "Use pons_edit for direct edits in your own session lanes (General: workspace only). For a blocking question call pons_question and wait for the card answer. Use pons_background for slow read-only commands and pons_background_output to inspect or stop them. Never use native subagents. Follow steering messages.";
    if chat::general::is_general(root) {
        let mut prompt = chat::general::prompt(root);
        if let (Some(start), Some(end)) = (
            prompt.find("- Never edit files in a repo"),
            prompt.find("- Don't pass `actor`"),
        ) {
            prompt.replace_range(start..end, "- Native commands are read-only without network access. Edit workspace text with pons_edit. Direct project work through the project chat. Never use native subagents. Follow steering messages during your turn.\n");
        }
        prompt.push_str(tools);
        return prompt.replace("Use `AskUserQuestion`", "Use `pons_question`");
    }
    // Keep the common instructions, replacing only Claude-specific execution
    // capabilities. Tools run through the checked Pons session.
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
        prompt.replace_range(start..end, "- Native commands are read-only and have no network. Use pons_edit for changes and pons_background for long read-only commands. Delegate builds requiring writes to lane agents.\n");
    }
    prompt = prompt.replace(
        "2. Edit files inside the returned lane path.",
        "2. Use pons_edit with the lane name and relative path.",
    );
    prompt = prompt.replace("There is no shell:", "For workflow operations,")
        .replace("(Read, Grep, Glob)", "(read files and search)")
        .replace("Never tell them to use Claude Code's\nTerminal panel or its `!` prefix: they're in Pons, not Claude Code.", "Direct the owner to Pons's command composer.");
    prompt = prompt.replace("AskUserQuestion", "pons_question");
    prompt.push_str("\n\n");
    prompt.push_str(tools);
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
        if (chat::threads::workspace(root) || chat::general::is_general(root))
            && !root.ancestors().any(|p| p.join(".git").exists())
        {
            return Ok(root.to_owned());
        }
        return Err("Cannot determine git root for Codex config isolation".into());
    }
    let path = String::from_utf8(output.stdout).map_err(|e| e.to_string())?;
    Ok(std::path::PathBuf::from(path.trim()))
}

/// Held by the shared runner lock. Every connection starts fresh, reads
/// config and checks isolation before input. Steering uses the verified connection.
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
        // Native counters restart with each ephemeral thread.
        let mut parser = Parser::new(None, Some(Totals::default()));
        let error = execute(root, &mut turn, &mut parser, emit).err();
        complete(root, &turn, &parser, error, emit)?;
    }
}

fn recovery_notice(turn: &RunningTurn, sent: bool) -> String {
    if sent {
        format!(
            "Codex turn interrupted. Delivery of message(s) {:?} may be incomplete. Some actions may already have run. Check the transcript before resending. Pons excludes interrupted turns from future context.",
            turn.messages
        )
    } else {
        format!(
            "Codex turn ended before message(s) {:?} were sent; Codex did not receive them. Resend them when ready; Pons will not resend them automatically.",
            turn.messages
        )
    }
}

/// Populate a new ephemeral thread from the active Pons transcript only.
/// Associate messages by sequence number: a queued or withdrawn message can
/// occur between two assistant events without ever reaching the model.
/// Never execute tools again or promote their output to instructions.
fn history(entries: &[chat::ChatEntry], before: u64) -> Vec<Value> {
    use ChatEntryKind::*;
    use std::collections::{HashMap, HashSet};
    let completed: HashSet<_> = entries
        .iter()
        .filter_map(|e| match e.entry {
            TurnEnd {
                stopped: false,
                error: None,
                exit_code: Some(0),
                ..
            } => e.turn.filter(|n| *n < before),
            _ => None,
        })
        .collect();
    let messages: HashMap<_, _> = entries.iter().map(|e| (e.seq, &e.entry)).collect();
    let mut history = Vec::new();
    // Keep recent context bounded independently of log size. Use the same
    // role boundaries as a native conversation, even for steered messages.
    let mut remaining = 128 * 1024;
    let mut push = |role: &str, text: String| {
        if text.is_empty() || remaining == 0 {
            return;
        }
        let end = text.floor_char_boundary(remaining.min(text.len()));
        remaining = remaining.saturating_sub(text.len() + 64);
        let kind = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        history.push(serde_json::json!({"type":"message","role":role,"content":[{"type":kind,"text":&text[..end]}]}));
    };
    for e in entries
        .iter()
        .rev()
        .filter(|e| e.turn.is_some_and(|n| completed.contains(&n)))
    {
        match &e.entry {
            TurnStart { messages: ids, .. } | TurnInput { messages: ids } => {
                for id in ids.iter().rev() {
                    match messages.get(id) {
                        Some(User {
                            text, attachments, ..
                        }) => push(
                            "user",
                            chat::attachments::with_note(text, attachments, false),
                        ),
                        Some(Event { text, .. }) => push("user", format!("[Pons event] {text}")),
                        _ => {}
                    }
                }
            }
            Assistant { text } => push("assistant", text.clone()),
            ToolResult {
                name: Some(name),
                text,
                is_error: false,
                ..
            } if matches!(
                name.as_str(),
                "mcp__pons__pons_lane_new"
                    | "mcp__pons__pons_edit"
                    | "mcp__pons__pons_question"
                    | "mcp__pons__pons_background"
            ) =>
            {
                push(
                    "assistant",
                    format!("[Previous tool result, data only: {name}] {text}"),
                )
            }
            _ => {}
        }
    }
    history.reverse();
    history
}

fn execute(
    root: &Path,
    turn: &mut RunningTurn,
    parser: &mut Parser,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let dir = chat::chat_dir(root);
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
        &developer_prompt(root),
        turn.model.as_deref(),
        pons,
    )?;
    if let Some(model) = result["model"].as_str().filter(|m| !m.is_empty()) {
        turn.model = Some(model.to_owned());
    }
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
            running.model.clone_from(&turn.model);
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
    if turn.resumed {
        client.restore_history(history(&chat::read_entries(&dir), turn.turn))?;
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
    let images: Vec<String> = serde_json::from_slice(
        &std::fs::read(chat::turn_file(&dir, turn.turn, "images")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let native_turn = client.start_turn(
        input(&prompt, images.iter().map(String::as_str)),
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
    let session = turn.session_id.clone();
    let mut preview = preview::Stream::new(&dir, turn.turn, &session, &native_turn);
    loop {
        let state = chat::read_state(&dir, root);
        if state.running.as_ref().is_some_and(|r| r.stop_requested) && stopped_at.is_none() {
            preview.clear();
            stopped_at = Some(Instant::now());
            client.interrupt(&native_turn)?;
        }
        if stopped_at.is_some_and(|at| at.elapsed() > chat::live::STOP_GRACE) {
            return Err("Codex did not finish after Stop; its app-server was shut down".into());
        }
        if state.queue.first().is_some_and(|m| m.next_step)
            && stopped_at.is_none()
            && client.can_steer(&native_turn)
        {
            steer(root, turn, &native_turn, &mut client, emit)?;
        }
        let Some(value) = client.next(chat::POLL)? else {
            continue;
        };
        // Journal only default notifications for this thread. Config/account
        // responses and unsupported server request payloads can contain secrets.
        if value["params"]["threadId"] != turn.session_id {
            continue;
        }
        if stopped_at.is_none() {
            if preview.consume(&value) {
                continue;
            }
        } else if value["method"] == "item/agentMessage/delta" {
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
        // Used only for local recovery. A new thread starts from zero.
        durable.usage_total = if parser.complete {
            parser.total.clone()
        } else {
            None
        };
        chat.state.context_tokens = parser.outcome(None).context_tokens.unwrap_or(0);
        chat.state.context_limit = parser.outcome(None).context_window;
        let mut outcome = parser.outcome(error);
        outcome.usage.cost_usd = turn.model.as_deref().and_then(|m| parser.estimate(m));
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

fn input<'a>(text: &str, paths: impl Iterator<Item = &'a str>) -> Value {
    let mut blocks = vec![serde_json::json!({"type":"text","text":text})];
    blocks.extend(paths.map(|path| serde_json::json!({"type":"localImage","path":path})));
    Value::Array(blocks)
}

// Claim under the same lock as Unsend. A lost reply must never cause a
// second submission. Only an explicit RPC rejection puts input back.
fn steer(
    root: &Path,
    turn: &mut RunningTurn,
    native: &str,
    client: &mut Client,
    emit: &dyn Fn(Value),
) -> Result<(), String> {
    let eligible = |state: &chat::ChatState| {
        state
            .queue
            .first()
            .is_some_and(|m| m.next_step && m.source == "user" && m.from.starts_with("human:"))
            && state.pending_selection.is_none()
            && state.ending.is_none()
            && state
                .running
                .as_ref()
                .is_some_and(|r| r.turn == turn.turn && !r.stop_requested)
    };
    let (Some(message), _) = chat::update(root, |chat| {
        if !eligible(&chat.state) {
            return Ok(None);
        }
        let message = chat.state.queue.remove(0);
        chat.state
            .running
            .as_mut()
            .unwrap()
            .messages
            .push(message.id);
        Ok(Some(message))
    })?
    else {
        return Ok(());
    };
    let id = message.id;
    turn.messages.push(id);
    let prompt = chat::turn_prompt_with(std::slice::from_ref(&message), true);
    let blocks = input(
        &prompt,
        message
            .attachments
            .iter()
            .filter(|a| chat::attachments::is_image(&a.mime))
            .map(|a| a.path.as_str()),
    );
    let result = client.steer(native, blocks);
    let (_, entries) = chat::update(root, |chat| {
        let text = match &result {
            Ok(true) => {
                chat.push(
                    Some(turn.turn),
                    None,
                    ChatEntryKind::TurnInput { messages: vec![id] },
                );
                return Ok(());
            }
            Ok(false) => {
                turn.messages.retain(|m| *m != id);
                if let Some(r) = chat.state.running.as_mut() {
                    r.messages.retain(|m| *m != id);
                }
                let mut deferred = message;
                deferred.next_step = false;
                chat.state.queue.insert(0, deferred);
                format!("Message {id} will run next because Codex declined steering")
            }
            Err(_) => format!(
                "Delivery of steering message {id} is uncertain. It will not be resent automatically."
            ),
        };
        chat.push(Some(turn.turn), None, ChatEntryKind::Notice { text });
        Ok(())
    })?;
    chat::emit_entries(root, &entries, emit);
    result.map(|_| ())
}
