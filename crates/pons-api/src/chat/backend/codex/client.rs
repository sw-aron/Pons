//! Default-schema JSON-RPC, pinned to the 0.159.2 contract. No config writes,
//! login, experimental API, native execution, or shared daemon connection.
use crate::chat::{self, approvals};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use pons_platform::process::Tree;
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(30);
const SUPPORTED_VERSION: &str = "0.159.2";

/// The entire client method allowlist. Fork is deliberately not implemented:
/// adding it must go through `open_thread`'s fresh config/isolation checks.
#[derive(Clone, Copy)]
enum Method {
    Initialize,
    AccountRead,
    ConfigRead,
    ThreadStart,
    ThreadResume,
    ThreadRead,
    McpStatus,
    TurnStart,
    TurnInterrupt,
}
impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::AccountRead => "account/read",
            Self::ConfigRead => "config/read",
            Self::ThreadStart => "thread/start",
            Self::ThreadResume => "thread/resume",
            Self::ThreadRead => "thread/read",
            Self::McpStatus => "mcpServerStatus/list",
            Self::TurnStart => "turn/start",
            Self::TurnInterrupt => "turn/interrupt",
        }
    }
}

pub(super) struct Client {
    tree: Tree,
    root: PathBuf,
    generation: u64,
    questions: Vec<(Value, u64)>,
    writer: Sender<(Value, Sender<Result<(), String>>)>,
    reader: Receiver<Result<Value, String>>,
    next_id: u64,
    pending: VecDeque<Value>,
    startup: BTreeMap<String, String>,
    startup_thread: Option<String>,
    thread: Option<String>,
    idle: bool,
    active_turn: Option<String>,
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.tree.kill().is_ok() {
            let _ = chat::update(&self.root, |chat| {
                if let Some(d) = &mut chat.state.codex
                    && d.generation == self.generation
                {
                    d.child_pid = None;
                    d.child_token = None;
                }
                Ok(())
            });
        }
        for (_, id) in &self.questions {
            approvals::expire(&self.root, *id, "Codex connection ended");
        }
    }
}

impl Client {
    pub(super) fn spawn(root: &Path, stderr: &Path) -> Result<Self, String> {
        if cfg!(windows) {
            return Err("Codex main chat is not supported on Windows yet".into());
        }
        let mut command = Command::new("codex");
        command
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(root)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("PONS_DOOR")
            .env_remove("PONS_SOCKET")
            .env_remove("PONS_DAEMON")
            .env_remove("PONS_LANE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(pons_platform::private::append(stderr).map_err(|e| e.to_string())?);
        crate::agent_guard::check_command(&command, command.get_program())?;
        let mut tree =
            Tree::spawn(&mut command).map_err(|e| format!("starting Codex app-server: {e}"))?;
        let mut stdin = tree.child_mut().stdin.take().ok_or("Codex stdin missing")?;
        let stdout = tree
            .child_mut()
            .stdout
            .take()
            .ok_or("Codex stdout missing")?;
        let (writer, writes) = mpsc::channel::<(Value, Sender<Result<(), String>>)>();
        std::thread::spawn(move || {
            while let Ok((message, done)) = writes.recv() {
                let result = writeln!(stdin, "{message}")
                    .and_then(|_| stdin.flush())
                    .map_err(|e| e.to_string());
                let failed = result.is_err();
                let _ = done.send(result);
                if failed {
                    break;
                }
            }
        });
        let (sender, reader) = mpsc::sync_channel(256);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let value = line.map_err(|e| e.to_string()).and_then(|line| {
                    serde_json::from_str(&line)
                        .map_err(|_| "malformed Codex JSON-RPC output".to_owned())
                });
                let failed = value.is_err();
                if sender.send(value).is_err() || failed {
                    return;
                }
            }
            let _ = sender.send(Err("Codex app-server disconnected".into()));
        });
        let mut client = Self {
            tree,
            root: root.to_owned(),
            generation: 0,
            questions: Vec::new(),
            writer,
            reader,
            next_id: 0,
            pending: VecDeque::new(),
            startup: BTreeMap::new(),
            startup_thread: None,
            thread: None,
            idle: false,
            active_turn: None,
        };
        let pid = client.tree.child_mut().id();
        let token = pons_platform::process::birth_token(pid)
            .ok_or("Cannot identify the Codex child process")?;
        let (generation, _) = chat::update(root, |chat| {
            let d = chat.state.codex.get_or_insert_with(super::Durable::default);
            d.generation += 1;
            d.child_pid = Some(pid);
            d.child_token = Some(token);
            if let Some(turn) = &mut chat.state.running {
                turn.pid = pid;
            }
            Ok(d.generation)
        })?;
        client.generation = generation;
        let initialized = client.call(
            Method::Initialize,
            json!({
                "clientInfo": {"name":"pons", "title":"Pons", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"explicitGatewayOauth": true}
            }),
        )?;
        check_version(initialized["userAgent"].as_str().unwrap_or_default())?;
        let expected_home = std::env::var_os("CODEX_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| pons_platform::home_dir().map(|p| p.join(".codex")))
            .ok_or("Cannot determine the existing Codex home")?;
        let actual = initialized["codexHome"]
            .as_str()
            .ok_or("Codex initialize omitted codexHome")?;
        let canonical =
            |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        if canonical(Path::new(actual)) != canonical(&expected_home) {
            return Err(
                "Codex returned a different home; refusing to use a different sign-in".into(),
            );
        }
        client.write(json!({"method":"initialized"}))?;
        let account = client.call(Method::AccountRead, json!({"refreshToken":false}))?;
        if account["account"]["type"] != "chatgpt" {
            return Err("Codex main chat requires a ChatGPT subscription sign-in; API-key billing is refused".into());
        }
        Ok(client)
    }

    fn write(&self, value: Value) -> Result<(), String> {
        let (done, result) = mpsc::channel();
        self.writer
            .send((value, done))
            .map_err(|_| "Codex input closed")?;
        result
            .recv_timeout(TIMEOUT)
            .map_err(|_| "Codex input write timed out; delivery is uncertain".to_owned())?
    }

    fn receive(&mut self, timeout: Duration) -> Result<Option<Value>, String> {
        let deadline = Instant::now() + timeout;
        for _ in 0..1024 {
            self.poll_questions()?;
            let value = match self.reader.recv_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100)),
            ) {
                Ok(value) => value?,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("Codex app-server disconnected".into());
                }
            };
            if value.get("method").is_some() && value.get("id").is_some() {
                if value["method"] == "item/tool/requestUserInput" {
                    if let Err(error) = self.question(&value) {
                        self.write(
                            json!({"id":value["id"],"error":{"code":-32602,"message":error}}),
                        )?;
                    }
                } else {
                    self.write(refusal(&value))?;
                }
                continue;
            }
            if let Some(method) = value["method"].as_str() {
                let p = &value["params"];
                if method == "serverRequest/resolved"
                    && self.thread.as_deref() == p["threadId"].as_str()
                {
                    self.questions.retain(|(id, card)| {
                        if *id == p["requestId"] {
                            approvals::expire(&self.root, *card, "Codex resolved the question");
                            false
                        } else {
                            true
                        }
                    });
                }
                if method == "mcpServer/startupStatus/updated" {
                    let name = p["name"]
                        .as_str()
                        .ok_or("Codex MCP startup event omitted name")?;
                    let status = p["status"]
                        .as_str()
                        .ok_or("Codex MCP startup event omitted status")?;
                    // Even a server that failed has already run. Never trust the
                    // inventory alone: 0.159.2 can omit a started project server.
                    if name != "pons" {
                        return Err(format!(
                            "Codex isolation failed: unexpected MCP server {name}; no further turns will be sent"
                        ));
                    }
                    self.startup.insert(name.into(), status.into());
                    self.startup_thread = p["threadId"].as_str().map(str::to_owned);
                }
                if self.thread.as_deref() == p["threadId"].as_str() {
                    match method {
                        "turn/started" => {
                            self.idle = false;
                            self.active_turn = p["turn"]["id"].as_str().map(str::to_owned);
                        }
                        "turn/completed"
                            if self
                                .active_turn
                                .as_deref()
                                .is_some_and(|id| p["turn"]["id"] == id) =>
                        {
                            self.idle = true;
                            self.active_turn = None;
                        }
                        "thread/status/changed" if p["status"]["type"] != "idle" => {
                            self.idle = false
                        }
                        _ => {}
                    }
                }
            }
            return Ok(Some(value));
        }
        Err("Codex sent too many unsupported requests without progress".into())
    }

    fn question(&mut self, request: &Value) -> Result<(), String> {
        let p = &request["params"];
        if self.thread.is_none()
            || self.thread.as_deref() != p["threadId"].as_str()
            || self.active_turn.is_none()
            || self.active_turn.as_deref() != p["turnId"].as_str()
        {
            return Err("Question does not belong to the active Codex turn".into());
        }
        let qs = p["questions"]
            .as_array()
            .filter(|q| !q.is_empty())
            .ok_or("Question has no questions")?;
        let mut ids = std::collections::HashSet::new();
        for q in qs {
            let id = q["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("Question omitted id")?;
            if !ids.insert(id) || q["question"].as_str().is_none() {
                return Err("Invalid question ids or text".into());
            }
        }
        let card = approvals::request(
            &self.root,
            &approvals::ApprovalRequest {
                category: approvals::QUESTION.into(),
                tool: "item/tool/requestUserInput".into(),
                input: json!({"questions":qs}),
                summary: "Codex has a question".into(),
                requester: "chat".into(),
                tool_use_id: Some(request["id"].to_string()),
                waiter_pid: std::process::id(),
                ..Default::default()
            },
        )?;
        self.questions.push((request["id"].clone(), card.id));
        Ok(())
    }

    fn poll_questions(&mut self) -> Result<(), String> {
        let mut pending = Vec::new();
        for (id, card) in std::mem::take(&mut self.questions) {
            let approval = approvals::get(&self.root, card);
            if approval
                .as_ref()
                .is_some_and(|a| a.status == approvals::ApprovalStatus::Pending)
            {
                pending.push((id, card));
                continue;
            }
            let response = match approval {
                Some(a)
                    if a.status == approvals::ApprovalStatus::Allowed && a.answers.is_some() =>
                {
                    let answers: serde_json::Map<String, Value> = a
                        .answers
                        .unwrap()
                        .into_iter()
                        .map(|(key, answer)| (key, json!({"answers":[answer]})))
                        .collect();
                    json!({"id":id,"result":{"answers":answers}})
                }
                _ => {
                    approvals::expire(&self.root, card, "Question ended unanswered");
                    json!({"id":id,"error":{"code":-32000,"message":"Owner did not answer the question"}})
                }
            };
            self.write(response)?;
        }
        self.questions = pending;
        Ok(())
    }

    fn call(&mut self, method: Method, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(json!({"id":id, "method":method.name(), "params":params}))?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("Codex {} timed out", method.name()));
            }
            let Some(value) = self.receive(left)? else {
                continue;
            };
            if value["id"] == id && value.get("method").is_none() {
                if let Some(error) = value.get("error") {
                    return Err(format!(
                        "Codex {} failed: {}",
                        method.name(),
                        error["message"].as_str().unwrap_or("protocol error")
                    ));
                }
                return value
                    .get("result")
                    .cloned()
                    .ok_or_else(|| "Codex response omitted result".into());
            }
            if value.get("method").is_some() {
                self.pending.push_back(value);
            }
        }
    }

    pub(super) fn open_thread(
        &mut self,
        root: &Path,
        git_root: &Path,
        id: Option<&str>,
        prompt: &str,
        model: Option<&str>,
        pons: Value,
    ) -> Result<Value, String> {
        let inventory = self.call(Method::ConfigRead, json!({"cwd":root,"includeLayers":true}))?;
        let config = isolation_config(&inventory, root, git_root, pons)?;
        let mut params = json!({"cwd":root,"model":model,"modelProvider":"openai","sandbox":"read-only","approvalPolicy":"never","developerInstructions":prompt,"config":config});
        let method = if let Some(id) = id {
            params["threadId"] = id.into();
            Method::ThreadResume
        } else {
            params["ephemeral"] = false.into();
            Method::ThreadStart
        };
        let result = self.call(method, params)?;
        let thread = result["thread"]["id"]
            .as_str()
            .ok_or("Codex omitted thread id")?;
        if id.is_some_and(|id| id != thread) {
            return Err("Codex resumed a different thread".into());
        }
        self.thread = Some(thread.into());
        // Validate the effective policy too: managed layers can beat overrides.
        if result["modelProvider"] != "openai" {
            return Err("Codex main chat requires the OpenAI ChatGPT provider".into());
        }
        if result["approvalPolicy"] != "never"
            || result["sandbox"]["type"] != "readOnly"
            || result["sandbox"]["networkAccess"] != false
        {
            return Err("Codex isolation failed: effective policy is not read-only, no network, approval never".into());
        }
        Ok(result)
    }

    /// Called after the returned thread id is durable, before ANY turn input.
    pub(super) fn verify_thread(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.startup.get("pons").map(String::as_str) {
                Some("ready") if self.startup_thread == self.thread => break,
                Some("failed" | "cancelled") => {
                    return Err("Codex isolation failed: Pons MCP did not start".into());
                }
                _ => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("Codex isolation failed: no Pons MCP ready event".into());
            }
            if let Some(value) = self.receive(left)? {
                self.pending.push_back(value);
            }
        }
        // 0.159.2 probes a separate MCP connection for an unfiltered inventory.
        // Supplying serverName would reuse Pons's connection but hide unexpected
        // servers. Keep every page of the full inventory (see SPEC, #274).
        let mut cursor = Value::Null;
        let mut cursors = std::collections::HashSet::new();
        let mut pons_connected = false;
        loop {
            let status = self.call(
                Method::McpStatus,
                json!({"threadId":self.thread,"cursor":cursor}),
            )?;
            for server in status["data"]
                .as_array()
                .ok_or("Codex MCP status omitted data")?
            {
                let name = server["name"]
                    .as_str()
                    .ok_or("Codex MCP status omitted name")?;
                if name == "pons" {
                    pons_connected |= server["runtimeStatus"] == "connected";
                } else if server["runtimeStatus"] != "disabled"
                    && server["runtimeStatus"] != "notStarted"
                {
                    return Err(format!(
                        "Codex isolation failed: MCP server {name} is running or its state is unknown"
                    ));
                }
            }
            cursor = status["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
            if !cursors.insert(cursor.to_string()) {
                return Err("Codex MCP pagination repeated a cursor".into());
            }
        }
        if !pons_connected {
            return Err("Codex isolation failed: Pons MCP is not connected".into());
        }
        let read = self.call(
            Method::ThreadRead,
            json!({"threadId":self.thread,"includeTurns":false}),
        )?;
        if read["thread"]["status"]["type"] != "idle" {
            return Err(
                "Codex thread is active or its state is unknown; queued input was not sent".into(),
            );
        }
        self.idle = true;
        Ok(())
    }

    pub(super) fn start_turn(
        &mut self,
        text: &str,
        input_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<String, String> {
        if !self.idle {
            return Err("Codex turn/start refused: a turn is active or unknown".into());
        }
        self.active_turn = None;
        self.idle = false; // Before writing: a lost reply must never allow another start.
        let result = self.call(
            Method::TurnStart,
            json!({
                "threadId":self.thread,"clientUserMessageId":input_id,
                "input":[{"type":"text","text":text}],
                "model":model,"effort":effort,"approvalPolicy":"never",
                "sandboxPolicy":{"type":"readOnly","networkAccess":false}
            }),
        )?;
        result["turn"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Codex omitted turn id; delivery is uncertain".into())
    }

    pub(super) fn interrupt(&mut self, turn: &str) -> Result<(), String> {
        self.call(
            Method::TurnInterrupt,
            json!({"threadId":self.thread,"turnId":turn}),
        )?;
        Ok(())
    }

    pub(super) fn next(&mut self, timeout: Duration) -> Result<Option<Value>, String> {
        if let Some(value) = self.pending.pop_front() {
            return Ok(Some(value));
        }
        self.receive(timeout)
    }
}

/// One nested map, never dotted overrides. Enumerate effective AND reported
/// layers, including skipped project layers. Feature flags exclude built-ins.
pub(super) fn isolation_config(
    inventory: &Value,
    cwd: &Path,
    git_root: &Path,
    pons: Value,
) -> Result<Value, String> {
    let config = inventory["config"]
        .as_object()
        .ok_or("Codex config/read omitted config")?;
    let provider = &inventory["config"]["model_providers"]["openai"];
    if provider.get("env_key").is_some()
        || provider.get("experimental_bearer_token").is_some()
        || provider["requires_openai_auth"] == false
    {
        return Err("Codex main chat refuses API-key overrides for the OpenAI provider".into());
    }
    let mut servers = serde_json::Map::new();
    let mut disable = |config: &serde_json::Map<String, Value>| -> Result<(), String> {
        if let Some(entries) = config.get("mcp_servers") {
            for (name, entry) in entries
                .as_object()
                .ok_or("Codex mcp_servers is not a table")?
            {
                if name == "pons"
                    && entry.as_object().is_none_or(|fields| {
                        fields
                            .keys()
                            .any(|key| !["command", "args", "enabled"].contains(&key.as_str()))
                    })
                {
                    return Err(
                        "Codex isolation refuses inherited pons fields; remove or rename that MCP entry".into(),
                    );
                }
                servers.insert(name.clone(), json!({"enabled":false}));
            }
        }
        Ok(())
    };
    disable(config)?;
    if let Some(layers) = inventory["layers"].as_array() {
        for layer in layers {
            if let Some(config) = layer["config"].as_object() {
                disable(config)?;
            }
        }
    }
    servers.insert("pons".into(), pons);
    let mut projects = serde_json::Map::new();
    // Codex may match trust on the resolved path (/var vs /private/var), so
    // untrust both spellings.
    let resolved = |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.into());
    for root in [cwd, git_root, &resolved(cwd), &resolved(git_root)] {
        projects.insert(
            root.to_string_lossy().into_owned(),
            json!({"trust_level":"untrusted"}),
        );
    }
    Ok(json!({"mcp_servers":servers,"features":{"apps":false,"plugins":false},"projects":projects}))
}

/// No server request may wait for an unsupported UI. Refusals cannot grant
/// permissions, edit global rules or refresh the owner's credentials.
fn refusal(request: &Value) -> Value {
    let id = &request["id"];
    match request["method"].as_str().unwrap_or("") {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"id":id,"result":{"decision":"decline"}})
        }
        "execCommandApproval" | "applyPatchApproval" => {
            json!({"id":id,"result":{"decision":"denied"}})
        }
        "item/permissions/requestApproval" => {
            json!({"id":id,"result":{"permissions":{},"scope":"turn"}})
        }
        "mcpServer/elicitation/request" => {
            json!({"id":id,"result":{"action":"decline","content":null,"_meta":null}})
        }
        _ => {
            json!({"id":id,"error":{"code":-32601,"message":"Pons does not support this Codex server request"}})
        }
    }
}

/// 0.159.2 answers `<originator>/<build version> (<os>) <terminal> (<client>; <ver>)`
/// and sets the originator to our `clientInfo.name` ("pons"); see
/// codex-rs/login/src/auth/default_client.rs `get_codex_user_agent`. Only the
/// first token is Codex's own build version: later tokens are the terminal's.
fn check_version(agent: &str) -> Result<(), String> {
    let supported = agent
        .split_ascii_whitespace()
        .next()
        .and_then(|token| token.split_once('/'))
        .is_some_and(|(product, version)| {
            version == SUPPORTED_VERSION
                && matches!(
                    product,
                    "pons"
                        | "codex"
                        | "codex-cli"
                        | "codex_cli"
                        | "codex_cli_rs"
                        | "codex-app-server"
                        | "codex_app_server"
                )
        });
    if supported {
        Ok(())
    } else {
        Err(format!(
            "Unsupported Codex app-server version ({agent}); Pons requires codex/{SUPPORTED_VERSION}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_requires_one_exact_codex_product() {
        for agent in [
            "codex/0.159.2",
            "codex_cli_rs/0.159.2 (Mac OS)",
            // What a real 0.159.2 app-server answers Pons's initialize with.
            "pons/0.159.2 (Mac OS 26.2.0; arm64) iTerm.app/3.6.6 (pons; 0.2.20)",
            "pons/0.159.2 (Mac OS 26.2.0; arm64) unknown (pons; 0.2.20)",
        ] {
            assert!(check_version(agent).is_ok(), "{agent}");
        }
        for agent in [
            "0.159.2",
            "other/0.159.2",
            "codex/0.160.0 other/0.159.2",
            "codex/0.159.2-dev",
            "codex/0.159.20",
            "codex/0.159.2/extra",
            "pons/1 codex-cli/0.159.2",
            "pons/0.160.0 (Mac OS 26.2.0; arm64) codex/0.159.2 (pons; 0.159.2)",
            "pons/0.159.2-alpha.1 (Mac OS 26.2.0; arm64) unknown (pons; 0.2.20)",
            "",
        ] {
            assert!(
                check_version(agent)
                    .unwrap_err()
                    .contains("Unsupported Codex"),
                "{agent}"
            );
        }
    }
}
