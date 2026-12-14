//! Default-schema JSON-RPC, pinned to the 0.159.2 contract. No config writes,
//! login, experimental API, native execution, or shared daemon connection.
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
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
        let _ = self.tree.kill();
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
        let initialized = client.call(
            Method::Initialize,
            json!({
                "clientInfo": {"name":"pons", "title":"Pons", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"explicitGatewayOauth": true}
            }),
        )?;
        let supported = initialized["userAgent"].as_str().is_some_and(|agent| {
            agent
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
                .any(|part| part == SUPPORTED_VERSION)
        });
        if !supported {
            return Err(format!(
                "Unsupported Codex app-server version; Pons requires the tested {SUPPORTED_VERSION} protocol"
            ));
        }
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
            let value = match self
                .reader
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(value) => value?,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("Codex app-server disconnected".into());
                }
            };
            if value.get("method").is_some() && value.get("id").is_some() {
                self.write(refusal(&value))?;
                continue;
            }
            if let Some(method) = value["method"].as_str() {
                let p = &value["params"];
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
                if name == "pons" && entry.get("url").is_some() {
                    return Err(
                        "Codex isolation cannot replace an inherited HTTP server named pons".into(),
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
