//! Claude Code launch, wire format and turn accounting. Pons owns policy and persistence.
use super::TurnOutcome;
use crate::agents;
use crate::agents::parse_usage;
use crate::chat::{
    ApprovalMode, ChatEntryKind, INPUT_MAX, PROMPT, RESULT_MAX, RunningTurn, approvals, bash_hook,
    chat_actor, chat_sandbox, chat_thread, general, lanes_dir, mcp_config, pons_bin, root_string,
    tool_policy, truncate, turn_file,
};
use pons_platform::process;
use pons_platform::process::{Background, Run};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;

pub(crate) mod live;

/// A Claude Code permission rule path for an absolute directory (`//abs`).
fn rule_path(dir: &Path) -> Result<String, String> {
    Ok(format!("{}/**", pons_platform::paths::claude_rule(dir)?))
}

/// Claude Code settings for a turn, mirroring the default approval policy
/// ([`approvals::decide`]): Pons read and lane tools, reading anywhere and
/// editing inside the lanes directory are allowed; edits to the main
/// checkout and the chat's self-tools are denied outright (so allow rules in
/// the user's own settings can't re-enable them); everything else (Bash,
/// web, other Pons tools) goes to the permission prompt tool, which asks a
/// person. In Auto mode Claude Code's classifier decides those first and
/// asks only about risky ones; in Full access nothing asks, but the deny
/// rules still hold (#144).
///
/// An error where Claude Code isn't known to obey the rules for paths
/// (Windows): the turn must not run without them.
pub(crate) fn claude_settings(
    root: &Path,
    lanes: &Path,
    mode: ApprovalMode,
) -> Result<Value, String> {
    let mut allow: Vec<String> = ["Read", "Glob", "Grep", "LS", "TodoWrite"]
        .map(str::to_owned)
        .to_vec();
    let in_general = general::is_general(root);
    if crate::chat::threads::workspace(root) {
        return Ok(
            json!({"permissions":{"defaultMode":mode.claude_permission_mode(),
            "allow":["mcp__pons__pons_chat_threads"],"deny":approvals::pons_state_denies()?}}),
        );
    }
    let mut deny = Vec::new();
    let mut ask = vec![approvals::QUESTION_TOOL.to_owned()];
    let mut general_allow = Vec::new();
    for (tool, rule) in tool_policy::rules(in_general) {
        let name = format!("mcp__pons__{tool}");
        match rule {
            // Keep General's allows after native edit rules, as in trunk's
            // serialized settings. The shared policy decides every rule.
            tool_policy::Rule::Allow if approvals::GENERAL_TOOLS.contains(&tool) => {
                general_allow.push(name);
            }
            tool_policy::Rule::Allow => allow.push(name),
            tool_policy::Rule::Deny => deny.push(name),
            tool_policy::Rule::Ask => ask.push(name),
            tool_policy::Rule::Prompt => {}
        }
    }
    // The general chat (L112) edits in its workspace and any registered
    // repo's lanes, never a registered main checkout.
    let edit_dirs = if in_general {
        general::edit_dirs(root)
    } else {
        vec![lanes.to_owned()]
    };
    for dir in &edit_dirs {
        let path = rule_path(dir)?;
        for tool in approvals::EDIT_TOOLS {
            allow.push(format!("{tool}({path})"));
        }
    }
    allow.extend(general_allow);
    let checkouts = if in_general {
        general::main_checkouts()
    } else if !lanes.starts_with(root) {
        vec![root.to_owned()]
    } else {
        Vec::new()
    };
    for checkout in &checkouts {
        let path = rule_path(checkout)?;
        for tool in approvals::EDIT_TOOLS {
            deny.push(format!("{tool}({path})"));
        }
    }
    // Pons's own state (the approval mode, chats' approvals, permissions)
    // is never the chat's to edit, in any mode.
    deny.extend(approvals::pons_state_denies()?);
    Ok(json!({
        "permissions": {
            "defaultMode": mode.claude_permission_mode(),
            "allow": allow,
            "deny": deny,
            // AskUserQuestion always reaches the prompt tool, so the owner
            // answers it in the chat whatever the mode (#157).
            "ask": ask,
            "additionalDirectories": edit_dirs,
        },
        // Long Bash commands go to the background, so the chat keeps taking
        // messages while they run (#247).
        "hooks": bash_hook::settings(),
    }))
}

/// The `claude` arguments for a turn (the prompt goes on stdin). In
/// `sandboxed`, its Pons tools use that run's own connection.
pub(crate) fn claude_args(
    root: &Path,
    turn: &RunningTurn,
    mode: ApprovalMode,
    sandboxed: Option<&crate::sandbox::Sandboxed>,
) -> Result<Vec<String>, String> {
    let lanes = lanes_dir(root);
    let standalone = crate::chat::threads::workspace(root);
    let mut prompt = if standalone {
        crate::chat::threads::PROMPT.to_owned()
    } else if general::is_general(root) {
        general::prompt(root)
    } else {
        PROMPT
            .replace("{{repo}}", &root_string(root))
            .replace("{{lanes_dir}}", &lanes.to_string_lossy())
            .replace(
                "{{repo_name}}",
                &root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
    };
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        mode.claude_permission_mode(),
        "--permission-prompt-tool",
        approvals::PROMPT_TOOL,
    ]
    .map(str::to_owned)
    .to_vec();
    if standalone {
        args.truncate(args.len() - 2);
        args.extend(["--tools".to_owned(), String::new()]);
    }
    if turn.live.is_some() {
        args.extend(["--input-format", "stream-json", "--replay-user-messages"].map(str::to_owned));
    }
    args.push("--settings".into());
    args.push(claude_settings(root, &lanes, mode)?.to_string());
    if sandboxed.is_some() {
        prompt.push_str("\n\n");
        prompt.push_str(crate::sandbox::CHAT_NOTE);
    }
    args.push("--append-system-prompt".into());
    args.push(prompt);
    // The chat's own model and effort win (#104); otherwise the orchestrator
    // defaults from the agent settings (#90).
    let (subscription, mut default_model, mut default_effort) =
        crate::agent_options::orchestrator_default(root);
    if subscription != "claude" {
        default_model = None;
        default_effort = None;
    }
    if let Some(model) = turn.model.clone().or(default_model) {
        args.push("--model".into());
        args.push(model);
    }
    if let Some(effort) = turn.effort.clone().or(default_effort) {
        args.push("--effort".into());
        args.push(effort);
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
    args.push(if standalone {
        if sandboxed.is_some() || turn.session_id.is_empty() {
            json!({"mcpServers":{}}).to_string()
        } else {
            let mut config = mcp_config(root, turn.model.as_deref());
            config["mcpServers"]["pons"]["args"] = json!(["mcp", "--enforce", turn.session_id]);
            config.to_string()
        }
    } else {
        match sandboxed {
            Some(sandboxed) => sandboxed.mcp_config().to_string(),
            None => mcp_config(root, turn.model.as_deref()).to_string(),
        }
    });
    Ok(args)
}

/// `$PONS_CLAUDE`, else `claude`.
pub(crate) fn claude_program() -> std::ffi::OsString {
    std::env::var_os("PONS_CLAUDE").unwrap_or_else(|| "claude".into())
}

/// Start `claude` (or `$PONS_CLAUDE`) for a turn in the background, writing
/// to the turn's log.
/// Returns the wrapper's pid (its own process group), and whether it's in
/// the sandbox.
pub(crate) fn spawn_turn(
    root: &Path,
    dir: &Path,
    turn: &RunningTurn,
    prompt: &str,
    mode: ApprovalMode,
) -> Result<(u32, bool), String> {
    let n = turn.turn;
    let log = turn_file(dir, n, "log");
    let exit = turn_file(dir, n, "exit");
    let prompt_file = turn_file(dir, n, "prompt");
    let _ = std::fs::remove_file(&exit);
    let sandboxed = chat_sandbox(root, turn.model.as_deref())?;
    // First: where Claude's rules don't work, it's refused.
    let mut run: Vec<std::ffi::OsString> = vec![claude_program()];
    run.extend(
        claude_args(root, turn, mode, sandboxed.as_ref())?
            .into_iter()
            .map(Into::into),
    );
    let run = match &sandboxed {
        Some(sandboxed) => sandboxed.argv(&run)?,
        None => run,
    };
    pons_platform::private::write(&prompt_file, prompt)
        .map_err(|e| format!("writing prompt: {e}"))?;
    let out =
        pons_platform::private::create(&log).map_err(|e| format!("creating turn log: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut command = Background {
        run: Run::Program(&run[0], &run[1..]),
        exit: &exit,
        exit_var: "PONS_AGENT_EXIT",
        stdin: Some(("PONS_CHAT_PROMPT", &prompt_file)),
    }
    .command(&pons_bin())?;
    command
        .current_dir(root)
        .env("PONS_ACTOR", chat_actor(root, turn.model.as_deref()))
        .env("PONS_THREAD", chat_thread(root))
        .env("PONS_CHAT", root)
        // Started from inside a Claude Code session (the CLI run by an
        // agent), claude would otherwise think it's nested.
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
    Ok((child.id(), sandboxed.is_some()))
}

/// Turns Claude Code's stream-json into transcript entries, line by line.
#[derive(Debug, Default)]
pub(crate) struct StreamParser {
    /// tool_use id -> tool name, to name results.
    tools: HashMap<String, String>,
    /// From the `system`/`init` event: the session actually used.
    pub session_id: Option<String>,
    pub model: Option<String>,
    /// tool_use id -> lane, for `pons_lane_new` / `pons_agent_start` calls
    /// waiting for their result.
    lane_calls: HashMap<String, String>,
    /// Lanes created by this turn's successful `pons_lane_new` and
    /// `pons_agent_start` calls.
    pub created_lanes: Vec<String>,
    /// Input + cache tokens of the latest assistant message: the context size.
    pub context_tokens: Option<u64>,
    /// The model's context window, from the result's `modelUsage`.
    pub context_window: Option<u64>,
    /// tool_use id -> shell command, for Bash calls.
    commands: HashMap<String, String>,
    /// Background tasks by Claude Code's task id (#247): those that went to
    /// the background get a `TaskEnd` entry when they end.
    tasks: HashMap<String, StreamTask>,
}

/// A task Claude Code reported (`task_started`), or a command whose result
/// said it went to the background.
#[derive(Debug, Default, Clone)]
struct StreamTask {
    tool_use_id: Option<String>,
    /// The shell command, else Claude Code's description.
    command: String,
    backgrounded: bool,
    ended: bool,
}

/// The task id in a Bash result saying the command went to the background:
/// `Command running in background with ID: X.` or `... was moved to the
/// background (ID: X).`
fn backgrounded_task(text: &str) -> Option<String> {
    let head = text.get(..text.len().min(400)).unwrap_or(text);
    let rest = head
        .split_once("background with ID: ")
        .or_else(|| head.split_once("background (ID: "))?
        .1;
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then_some(id)
}

/// `... failed with exit code N` / `(exit code N)` in a task summary.
fn summary_exit_code(summary: &str) -> Option<i32> {
    let rest = summary.rsplit_once("exit code ")?.1;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

impl StreamParser {
    /// The shell command (else description) of background task `id`.
    pub(crate) fn task_command(&self, id: &str) -> Option<String> {
        self.tasks
            .get(id)
            .map(|t| t.command.clone())
            .filter(|c| !c.is_empty())
    }

    /// The `tool_use` id that started task `id`, when known.
    pub(crate) fn task_tool_use(&self, id: &str) -> Option<String> {
        self.tasks.get(id).and_then(|t| t.tool_use_id.clone())
    }

    /// Whether task `id` went to the background.
    pub(crate) fn task_backgrounded(&self, id: &str) -> bool {
        self.tasks.get(id).is_some_and(|t| t.backgrounded)
    }

    /// Track a `system` task event; a backgrounded task ending comes back
    /// as a `TaskEnd` entry (once).
    fn task_event(&mut self, event: &Value) -> Option<ChatEntryKind> {
        let str_at = |k: &str| {
            event
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let id = str_at("task_id");
        if id.is_empty() {
            return None;
        }
        let tool_use_id = Some(str_at("tool_use_id")).filter(|t| !t.is_empty());
        let command_of = |tool: &Option<String>, commands: &HashMap<String, String>| {
            tool.as_ref().and_then(|t| commands.get(t)).cloned()
        };
        match event.get("subtype").and_then(Value::as_str).unwrap_or("") {
            "task_started" => {
                let command = command_of(&tool_use_id, &self.commands)
                    .unwrap_or_else(|| str_at("description"));
                let task = self.tasks.entry(id).or_default();
                task.tool_use_id = task.tool_use_id.take().or(tool_use_id);
                if task.command.is_empty() {
                    task.command = command;
                }
                task.backgrounded |= event["is_backgrounded"] == true;
                None
            }
            "task_updated" => {
                if event["patch"]["is_backgrounded"] == true {
                    self.tasks.entry(id).or_default().backgrounded = true;
                }
                None
            }
            "task_notification" => {
                let status = str_at("status");
                if matches!(status.as_str(), "" | "running" | "pending") {
                    return None;
                }
                let task = self.tasks.get_mut(&id)?;
                if !task.backgrounded || task.ended {
                    return None;
                }
                task.ended = true;
                let tool_use_id = task.tool_use_id.clone().or(tool_use_id);
                let command = match &task.command {
                    c if !c.is_empty() => c.clone(),
                    _ => command_of(&tool_use_id, &self.commands).unwrap_or_default(),
                };
                let summary = str_at("summary");
                let text = if summary.trim().is_empty() {
                    format!("Background command {status}")
                } else {
                    summary.clone()
                };
                let (text, _) = truncate(&text, RESULT_MAX);
                Some(ChatEntryKind::TaskEnd {
                    task_id: id,
                    tool_use_id,
                    command,
                    exit_code: summary_exit_code(&summary),
                    status,
                    text,
                })
            }
            _ => None,
        }
    }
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
            Some("system") => out.extend(self.task_event(&event)),
            Some("assistant") => {
                let usage = &event["message"]["usage"];
                if usage.is_object() {
                    let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let tokens = n("input_tokens")
                        + n("cache_read_input_tokens")
                        + n("cache_creation_input_tokens");
                    if tokens > 0 {
                        self.context_tokens = Some(tokens);
                    }
                }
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
                            if name == "Bash"
                                && let Some(command) =
                                    item["input"].get("command").and_then(Value::as_str)
                            {
                                self.commands.insert(id.clone(), command.to_owned());
                            }
                            let lane_key = match name.strip_prefix("mcp__pons__") {
                                Some("pons_lane_new") => Some("name"),
                                Some("pons_agent_start") => Some("lane"),
                                _ => None,
                            };
                            if let Some(lane) = lane_key
                                .and_then(|k| item["input"].get(k))
                                .and_then(Value::as_str)
                            {
                                self.lane_calls.insert(id.clone(), lane.to_owned());
                            }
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
                    let is_error = item.get("is_error").and_then(Value::as_bool) == Some(true);
                    if let Some(lane) = self.lane_calls.remove(&id)
                        && !is_error
                        && !self.created_lanes.contains(&lane)
                    {
                        self.created_lanes.push(lane);
                    }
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
                    if !is_error && let Some(task) = backgrounded_task(&text) {
                        let command = self.commands.get(&id).cloned().unwrap_or_default();
                        let entry = self.tasks.entry(task).or_default();
                        entry.backgrounded = true;
                        entry.tool_use_id.get_or_insert_with(|| id.clone());
                        if entry.command.is_empty() || !command.is_empty() {
                            entry.command = command;
                        }
                    }
                    let (text, truncated) = truncate(&text, RESULT_MAX);
                    out.push(ChatEntryKind::ToolResult {
                        name: self.tools.get(&id).cloned(),
                        id,
                        is_error,
                        text,
                        truncated,
                    });
                }
            }
            Some("result") => {
                let window = event["modelUsage"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .filter_map(|u| u.get("contextWindow").and_then(Value::as_u64))
                    .max();
                if window.is_some() {
                    self.context_window = window;
                }
            }
            _ => {}
        }
        out
    }
}

pub(crate) fn outcome(
    parser: &StreamParser,
    raw: &str,
    exit_code: Option<i32>,
    error_hint: Option<String>,
    cost_base: Option<f64>,
) -> TurnOutcome {
    let mut parsed = parse_usage(raw);
    if let (Some(base), Some(cost)) = (cost_base, parsed.usage.cost_usd) {
        parsed.usage.cost_usd = Some((cost - base).max(0.0));
    }
    let error = if parsed.is_error && parsed.answer.is_some() {
        parsed.answer.clone()
    } else if error_hint.is_some() {
        error_hint
    } else if parsed.is_error {
        Some(
            parsed
                .answer
                .clone()
                .unwrap_or_else(|| "Claude Code reported an error".into()),
        )
    } else if exit_code != Some(0) {
        let stderr: Vec<String> = raw
            .lines()
            .filter(|l| serde_json::from_str::<Value>(l.trim()).is_err())
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect();
        Some(live::tail_error(&stderr, exit_code))
    } else {
        None
    };
    TurnOutcome {
        answer: parsed.answer,
        error,
        usage: parsed.usage,
        session_id: parser.session_id.clone(),
        model: parser.model.clone().or(parsed.model),
        exit_code,
        created_lanes: parser.created_lanes.clone(),
        context_tokens: parser.context_tokens,
        context_window: parser.context_window,
    }
}

pub(crate) fn normalize_event(parser: &mut StreamParser, line: &str) -> super::Event {
    let native: Option<Value> = serde_json::from_str(line.trim()).ok();
    let kind = native
        .as_ref()
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str);
    let acknowledgement = (kind == Some("user")
        && native.as_ref().is_some_and(|e| e["isReplay"] == true))
    .then(|| {
        native
            .as_ref()
            .and_then(|e| e.get("uuid"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    });
    let completion = (kind == Some("result")).then(|| {
        let event = native.as_ref().unwrap();
        let subtype = event.get("subtype").and_then(Value::as_str).unwrap_or("");
        super::Completion {
            exit_code: Some(if subtype == "success" { 0 } else { 1 }),
            error: (subtype != "success").then(|| format!("Claude Code ended the turn: {subtype}")),
            cumulative_cost: event.get("total_cost_usd").and_then(Value::as_f64),
        }
    });
    super::Event {
        entries: parser.line(line),
        is_json: native.is_some(),
        acknowledgement,
        completion,
        starts_turn: kind == Some("assistant")
            && native
                .as_ref()
                .is_some_and(|e| e.get("parent_tool_use_id").is_none_or(Value::is_null)),
        native,
    }
}

pub(crate) fn update_tasks(
    parser: &StreamParser,
    p: &mut crate::chat::live::LiveProcess,
    event: &mut super::Event,
) -> bool {
    let Some(native) = &event.native else {
        return false;
    };
    let changed = live::track_tasks(p, native, parser);
    let ended = live::results_end_foreground(p, &event.entries, parser);
    live::line_in(p, native, &mut event.entries);
    live::fill_commands(p, parser) || changed || ended
}

pub(crate) fn answer_request(answer: super::RequestAnswer<'_>) -> Value {
    match answer {
        super::RequestAnswer::Permission {
            allow,
            input,
            message,
        } => {
            if allow {
                json!({ "behavior": "allow", "updatedInput": input })
            } else {
                json!({ "behavior": "deny", "message": message })
            }
        }
        super::RequestAnswer::Question { input, answers } => {
            let mut updated = input.clone();
            if let Some(obj) = updated.as_object_mut() {
                obj.insert("answers".into(), json!(answers));
            } else {
                updated = json!({ "answers": answers });
            }
            json!({ "behavior": "allow", "updatedInput": updated })
        }
    }
}

#[cfg(all(test, unix))]
mod settings_tests {
    use super::*;

    include!("../../../tests/fixtures/claude_settings_6c077e1c.rs");

    #[test]
    fn shared_policy_settings_preserve_trunk_except_handoff_tool() {
        let _general = crate::chat::tests::general_lock();
        let home = crate::chat::tests::temp_home();
        let repo = home.join("settings-compatibility-repo");
        let general = general::ensure().unwrap();
        for (root, lanes) in [
            (&repo, home.join("lanes")),
            (&repo, repo.join("lanes")),
            (&general, general.clone()),
        ] {
            for mode in [ApprovalMode::Ask, ApprovalMode::Auto, ApprovalMode::Full] {
                let mut settings = claude_settings(root, &lanes, mode).unwrap();
                // L163 deliberately adds one self-only tool. Preserve every
                // pre-existing setting and its ordering byte for byte.
                let allow = settings["permissions"]["allow"].as_array_mut().unwrap();
                let handoff = serde_json::json!("mcp__pons__pons_chat_handoff_end");
                assert_eq!(allow.iter().filter(|t| *t == &handoff).count(), 1);
                allow.retain(|t| t != &handoff);
                assert_eq!(
                    settings.to_string(),
                    trunk_claude_settings(root, &lanes, mode)
                        .unwrap()
                        .to_string(),
                    "{root:?} {lanes:?} {mode}",
                );
            }
        }
    }
}
