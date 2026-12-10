//! OAuth sign-in for MCP connections (L127 step 2) end to end, in scratch
//! homes, against a fake authorization server and a fake MCP server on
//! 127.0.0.1 (never a real one): discovery from the server's 401, dynamic
//! client registration, PKCE (the fake server checks the verifier),
//! `state`, `resource`, the loopback redirect, refresh before expiry and on
//! a 401, expiry when a refresh is refused, signing in again, and
//! revocation on removal. A real `ponsd` does the sign-in; this test is the
//! browser. Tokens use the insecure file backend
//! (`PONS_SECRET_BACKEND=file:<dir>`, tests only) and must show up nowhere
//! else: no other file, no log, no command line, nothing a session sees.

// Drives `ps` and Unix sockets, so not on Windows.
#![cfg(unix)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::Digest as _;

const PONS: &str = env!("CARGO_BIN_EXE_pons");

fn git(dir: &Path, args: &[&str]) {
    let out = pons_testkit::command("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
                continue;
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn parse_form(text: &str) -> HashMap<String, String> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn b64url(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

// ---------- a fake authorization server and MCP server ----------

/// What the fake servers know and saw.
#[derive(Default)]
struct World {
    base: String,
    issued: usize,
    /// Access tokens the MCP server takes.
    valid_access: Vec<String>,
    /// Refresh tokens the authorization server takes.
    valid_refresh: Vec<String>,
    /// `expires_in` for the next tokens.
    expires_in: i64,
    /// Refuse every refresh (`invalid_grant`).
    refuse_refresh: bool,
    /// Leave registration out of the metadata.
    no_registration: bool,
    /// Protected-resource metadata for another server.
    wrong_resource: bool,
    /// code → (challenge, redirect_uri, client_id, resource)
    codes: HashMap<String, (String, String, String, String)>,
    /// redirect URIs each client registered.
    clients: HashMap<String, Vec<String>>,
    registrations: Vec<Value>,
    authorizations: Vec<HashMap<String, String>>,
    token_forms: Vec<HashMap<String, String>>,
    revoked: Vec<(String, String)>,
    /// The `Authorization` header of each MCP request, and what it got.
    mcp_auth: Vec<(Option<String>, u16)>,
    /// Every token issued, to look for everywhere.
    all_tokens: Vec<String>,
    /// The path of every request, in order.
    paths: Vec<String>,
    /// Where the authorization server's metadata is: 0 at OAuth's
    /// path-inserted place, 1 at OpenID's path-inserted, 2 at OpenID's
    /// path-appended.
    metadata_at: u8,
    /// The metadata names the issuer with a trailing `/`.
    issuer_slash: bool,
    /// The authorization page sends the browser back with this error (and
    /// an `error_description` that must never show).
    authorize_error: Option<String>,
    /// Tokens come without a refresh token.
    no_refresh_token: bool,
    /// The next registration waits for this to send (or close) first.
    hold_register: Option<std::sync::mpsc::Receiver<()>>,
    /// A registration is waiting on `hold_register`.
    register_held: bool,
    /// A metadata field (`resource_metadata`, `authorization_servers` or
    /// `token_endpoint`) the servers give this URL for instead.
    bad_url: Option<(&'static str, String)>,
}

/// Text in the fake's error descriptions, which Pons must never show.
const DESCRIPTION: &str = "desc_SYNTHETIC_never_shown";

type Shared = Arc<Mutex<World>>;

fn start_servers() -> Shared {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let world = Arc::new(Mutex::new(World {
        base,
        expires_in: 3600,
        ..Default::default()
    }));
    let shared = world.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = shared.clone();
            std::thread::spawn(move || serve(stream, &shared));
        }
    });
    world
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: String,
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return None;
    }
    let mut words = line.split_whitespace();
    let method = words.next()?.to_owned();
    let target = words.next()?.to_owned();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).unwrap();
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Some(Request {
        method,
        path: path.to_owned(),
        query: parse_form(query),
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn reply(mut stream: &TcpStream, status: &str, content_type: &str, extra: &str, text: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{text}",
        text.len()
    );
}

fn serve(stream: TcpStream, shared: &Shared) {
    let Some(req) = read_request(&stream) else {
        return;
    };
    let json_reply = |status: &str, value: Value| {
        reply(&stream, status, "application/json", "", &value.to_string())
    };
    let (base, metadata_path) = {
        let mut w = shared.lock().unwrap();
        w.paths.push(req.path.clone());
        let at = match w.metadata_at {
            0 => "/.well-known/oauth-authorization-server/as",
            1 => "/.well-known/openid-configuration/as",
            _ => "/as/.well-known/openid-configuration",
        };
        (w.base.clone(), at)
    };
    let issuer = format!("{base}/as");
    match (req.method.as_str(), req.path.as_str()) {
        (_, "/mcp") => serve_mcp(&stream, &req, shared),
        ("GET", "/.well-known/oauth-protected-resource/mcp") => {
            let w = shared.lock().unwrap();
            let resource = if w.wrong_resource {
                format!("{base}/elsewhere")
            } else {
                format!("{base}/mcp")
            };
            json_reply(
                "200 OK",
                json!({
                    "resource": resource,
                    "authorization_servers": [match &w.bad_url {
                        Some(("authorization_servers", bad)) => bad.clone(),
                        _ => issuer.clone(),
                    }],
                    "scopes_supported": ["docs.read"],
                }),
            )
        }
        ("GET", path) if path == metadata_path => {
            let w = shared.lock().unwrap();
            let named = if w.issuer_slash {
                format!("{issuer}/")
            } else {
                issuer.clone()
            };
            let mut metadata = json!({
                "issuer": named,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "registration_endpoint": format!("{issuer}/register"),
                "revocation_endpoint": format!("{issuer}/revoke"),
                "code_challenge_methods_supported": ["S256"],
                "authorization_response_iss_parameter_supported": true,
            });
            if let Some(("token_endpoint", bad)) = &w.bad_url {
                metadata["token_endpoint"] = json!(bad);
            }
            if w.no_registration {
                metadata
                    .as_object_mut()
                    .unwrap()
                    .remove("registration_endpoint");
            }
            json_reply("200 OK", metadata)
        }
        ("POST", "/as/register") => {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let held = {
                let mut w = shared.lock().unwrap();
                let held = w.hold_register.take();
                w.register_held = held.is_some();
                held
            };
            if let Some(held) = held {
                let _ = held.recv();
            }
            let mut w = shared.lock().unwrap();
            w.registrations.push(body.clone());
            let id = format!("client-{}", w.registrations.len());
            let redirects = body["redirect_uris"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.as_str().unwrap().to_owned())
                .collect();
            w.clients.insert(id.clone(), redirects);
            json_reply(
                "201 Created",
                json!({ "client_id": id, "token_endpoint_auth_method": "none" }),
            )
        }
        ("GET", "/as/authorize") => {
            let q = &req.query;
            let mut w = shared.lock().unwrap();
            w.authorizations.push(q.clone());
            let client = q.get("client_id").cloned().unwrap_or_default();
            let redirect = q.get("redirect_uri").cloned().unwrap_or_default();
            let registered = w
                .clients
                .get(&client)
                .is_some_and(|r| r.contains(&redirect));
            if !registered
                || q.get("response_type").map(String::as_str) != Some("code")
                || q.get("code_challenge_method").map(String::as_str) != Some("S256")
            {
                return reply(&stream, "400 Bad Request", "text/plain", "", "bad request");
            }
            if let Some(error) = w.authorize_error.clone() {
                let to = format!(
                    "{redirect}?error={}&error_description={}&state={}&iss={}",
                    encode(&error),
                    encode(DESCRIPTION),
                    encode(&q["state"]),
                    encode(&issuer)
                );
                return reply(
                    &stream,
                    "302 Found",
                    "text/plain",
                    &format!("Location: {to}\r\n"),
                    "",
                );
            }
            let code = format!("code-{}", w.authorizations.len());
            w.codes.insert(
                code.clone(),
                (
                    q["code_challenge"].clone(),
                    redirect.clone(),
                    client,
                    q.get("resource").cloned().unwrap_or_default(),
                ),
            );
            let to = format!(
                "{redirect}?code={code}&state={}&iss={}",
                encode(&q["state"]),
                encode(&issuer)
            );
            reply(
                &stream,
                "302 Found",
                "text/plain",
                &format!("Location: {to}\r\n"),
                "",
            )
        }
        ("POST", "/as/token") => {
            let form = parse_form(&req.body);
            let mut w = shared.lock().unwrap();
            w.token_forms.push(form.clone());
            let refuse = |code: &str| json!({ "error": code, "error_description": DESCRIPTION });
            match form.get("grant_type").map(String::as_str) {
                Some("authorization_code") => {
                    let Some((challenge, redirect, client, resource)) =
                        form.get("code").and_then(|c| w.codes.remove(c))
                    else {
                        return json_reply("400 Bad Request", refuse("invalid_grant"));
                    };
                    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                    let computed = b64url(&sha2::Sha256::digest(verifier.as_bytes()));
                    if computed != challenge
                        || form.get("redirect_uri") != Some(&redirect)
                        || form.get("client_id") != Some(&client)
                        || form.get("resource") != Some(&resource)
                    {
                        return json_reply("400 Bad Request", refuse("invalid_grant"));
                    }
                }
                Some("refresh_token") => {
                    let token = form.get("refresh_token").cloned().unwrap_or_default();
                    if w.refuse_refresh || !w.valid_refresh.contains(&token) {
                        return json_reply("400 Bad Request", refuse("invalid_grant"));
                    }
                    // Rotated: the old one is spent.
                    w.valid_refresh.retain(|t| *t != token);
                }
                _ => return json_reply("400 Bad Request", refuse("unsupported_grant_type")),
            }
            w.issued += 1;
            let n = w.issued;
            let access = format!("at_FAKE_{n}_0123456789abcdef");
            let refresh = format!("rt_FAKE_{n}_0123456789abcdef");
            w.valid_access.push(access.clone());
            w.all_tokens.push(access.clone());
            let mut answer = json!({
                "access_token": access,
                "token_type": "Bearer",
                "expires_in": w.expires_in,
                "scope": "docs.read",
            });
            if !w.no_refresh_token {
                w.valid_refresh.push(refresh.clone());
                w.all_tokens.push(refresh.clone());
                answer["refresh_token"] = json!(refresh);
            }
            json_reply("200 OK", answer)
        }
        ("POST", "/as/revoke") => {
            let form = parse_form(&req.body);
            let mut w = shared.lock().unwrap();
            let token = form.get("token").cloned().unwrap_or_default();
            w.valid_access.retain(|t| *t != token);
            w.valid_refresh.retain(|t| *t != token);
            w.revoked.push((
                token,
                form.get("token_type_hint").cloned().unwrap_or_default(),
            ));
            reply(&stream, "200 OK", "text/plain", "", "")
        }
        _ => reply(&stream, "404 Not Found", "text/plain", "", "not found"),
    }
}

/// A fake MCP server: 401 with where its metadata is, unless the bearer
/// token is one the authorization server issued and hasn't taken back.
fn serve_mcp(stream: &TcpStream, req: &Request, shared: &Shared) {
    let auth = req.headers.get("authorization").cloned();
    let mut w = shared.lock().unwrap();
    let ok = auth
        .as_deref()
        .and_then(|a| a.strip_prefix("Bearer "))
        .is_some_and(|t| w.valid_access.iter().any(|v| v == t));
    w.mcp_auth.push((auth, if ok { 200 } else { 401 }));
    let base = w.base.clone();
    let metadata = match &w.bad_url {
        Some(("resource_metadata", bad)) => bad.clone(),
        _ => format!("{base}/.well-known/oauth-protected-resource/mcp"),
    };
    drop(w);
    if !ok {
        let challenge = format!(
            "WWW-Authenticate: Bearer error=\"invalid_token\", resource_metadata=\"{metadata}\", scope=\"docs.read\"\r\n"
        );
        return reply(
            stream,
            "401 Unauthorized",
            "text/plain",
            &challenge,
            "sign in",
        );
    }
    if req.method == "DELETE" {
        return reply(stream, "200 OK", "text/plain", "", "");
    }
    let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
    let id = body["id"].clone();
    let answer =
        |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
    match body["method"].as_str().unwrap_or_default() {
        "initialize" => reply(
            stream,
            "200 OK",
            "application/json",
            "",
            &answer(json!({
                "protocolVersion": "2025-06-18",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "fake", "version": "1" },
            })),
        ),
        "notifications/initialized" => reply(stream, "202 Accepted", "text/plain", "", ""),
        "tools/list" => reply(
            stream,
            "200 OK",
            "application/json",
            "",
            &answer(json!({ "tools": [{
                "name": "search",
                "description": "Search the docs.",
                "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } },
            }]})),
        ),
        "tools/call" => {
            let q = body["params"]["arguments"]["q"].as_str().unwrap_or("?");
            reply(
                stream,
                "200 OK",
                "application/json",
                "",
                &answer(json!({ "content": [{ "type": "text", "text": format!("found: {q}") }] })),
            )
        }
        _ => reply(stream, "400 Bad Request", "text/plain", "", "unknown"),
    }
}

// ---------- the browser ----------

/// GET `url` (http only): status, headers (lowercased names) and body.
fn http_get(url: &str) -> (u16, HashMap<String, String>, String) {
    let rest = url.strip_prefix("http://").expect("an http URL");
    let split = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    let path = if path.is_empty() { "/" } else { path };
    let mut stream = TcpStream::connect(authority).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    (status, headers, body.to_owned())
}

/// The owner signing in: the authorization page (which the fake approves
/// at once), then where it sends the browser back to.
fn authorize(url: &str) -> String {
    let (status, headers, body) = http_get(url);
    assert_eq!(status, 302, "the authorization page: {body}");
    headers["location"].clone()
}

fn sign_in_in_browser(url: &str) -> (u16, String) {
    let back = authorize(url);
    assert!(back.starts_with("http://127.0.0.1:"), "{back}");
    let (status, _, body) = http_get(&back);
    (status, body)
}

// ---------- a stdio MCP client, as a session ----------

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    transcript: String,
}

impl Mcp {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut mcp = Self {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            next_id: 1,
            transcript: String::new(),
        };
        mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" },
            }),
        );
        writeln!(
            mcp.stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
        )
        .unwrap();
        mcp
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "pons mcp exited"
            );
            self.transcript.push_str(&line);
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method} failed: {message}");
                return message["result"].clone();
            }
        }
    }

    fn tool_names(&mut self) -> Vec<String> {
        self.request("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn call(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (result["isError"].as_bool().unwrap_or(false), text)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Ponsd(Child);

impl Drop for Ponsd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ponsd_bin() -> PathBuf {
    let bin = Path::new(PONS).with_file_name("ponsd");
    if !bin.exists() {
        let cargo = option_env!("CARGO").unwrap_or("cargo");
        let status = Command::new(cargo)
            .args(["build", "-p", "pons-daemon", "--bin", "ponsd"])
            .status()
            .unwrap();
        assert!(status.success(), "building ponsd failed");
    }
    bin
}

fn command_line(pid: u32) -> String {
    let out = Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

// ---------- the world: a repo, a home, a keychain file ----------

struct Env {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("repo");
        for dir in [&root, &base.join("home")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Self {
            _tmp: tmp,
            base,
            root,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"], false);
        env
    }

    fn keychain(&self) -> PathBuf {
        self.base.join("keychain")
    }

    fn socket(&self) -> PathBuf {
        self.base.join("home/ponsd.sock")
    }

    fn env(&self, command: &mut Command, daemon: bool) {
        for (key, _) in std::env::vars_os() {
            let key_text = key.to_string_lossy();
            if key_text.starts_with("PONS_")
                || key_text.starts_with("CLAUDE_CODE_")
                || key_text.to_ascii_lowercase().ends_with("_proxy")
            {
                command.env_remove(key);
            }
        }
        command
            .env("PONS_HOME", self.base.join("home"))
            .env("PONS_SOCKET", self.socket())
            .env("PONS_DAEMON", if daemon { "require" } else { "off" })
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.keychain().display()),
            )
            .env("PONS_COW", "off")
            .env("PONS_CHAT_LIVE", "0")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("PATH", pons_testkit::base_path());
        pons_testkit::isolate(command);
    }

    fn command(&self, extra: &[(&str, &str)], daemon: bool) -> Command {
        let mut command = Command::new(PONS);
        command.current_dir(&self.root);
        self.env(&mut command, daemon);
        for (k, v) in extra {
            command.env(k, v);
        }
        command
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)], daemon: bool) -> Output {
        self.command(extra, daemon)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str], daemon: bool) -> String {
        let out = self.run(args, &[], daemon);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full, true)).unwrap()
    }

    fn fails(&self, args: &[&str], extra: &[(&str, &str)], daemon: bool) -> String {
        let out = self.run(args, extra, daemon);
        assert!(
            !out.status.success(),
            "pons {args:?} should have failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn ponsd(&self) -> Ponsd {
        let mut command = Command::new(ponsd_bin());
        command.arg("--socket").arg(self.socket());
        self.env(&mut command, true);
        let log = std::fs::File::create(self.base.join("ponsd.log")).unwrap();
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let ponsd = Ponsd(child);
        wait_until("ponsd", || {
            self.run(&["lane", "list"], &[], true).status.success()
        });
        ponsd
    }

    fn mcp(&self, name: &str, vars: &[(&str, &str)]) -> Mcp {
        let mut command = self.command(vars, true);
        command.arg("mcp");
        let stderr = std::fs::File::create(self.base.join(format!("{name}.stderr"))).unwrap();
        command.stderr(stderr);
        Mcp::start(command)
    }

    /// Files under the scratch dir, but the secret backend's, holding any
    /// of `tokens`.
    fn files_with(&self, tokens: &[String]) -> Vec<PathBuf> {
        fn walk(dir: &Path, skip: &Path, tokens: &[String], found: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.starts_with(skip) {
                    continue;
                }
                if path.is_dir() {
                    walk(&path, skip, tokens, found);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    let text = String::from_utf8_lossy(&bytes);
                    if tokens.iter().any(|t| text.contains(t.as_str())) {
                        found.push(path);
                    }
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.base, &self.keychain(), tokens, &mut found);
        found
    }

    /// The keychain item holding `docs`'s sign-in.
    fn sign_in_item(&self) -> PathBuf {
        self.keychain().join("mcp-connection:docs:oauth")
    }
}

/// Start `pons mcp-connection sign-in docs --no-browser` (which waits) and
/// read the address it says to open.
fn start_waiting_sign_in(env: &Env) -> (Child, String, std::thread::JoinHandle<String>) {
    let mut child = env
        .command(&[], true)
        .args(["mcp-connection", "sign-in", "docs", "--no-browser"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut seen = String::new();
    let url = loop {
        let mut line = String::new();
        assert!(
            stderr.read_line(&mut line).unwrap() > 0,
            "sign-in ended early: {seen}"
        );
        seen.push_str(&line);
        if let Some(url) = line.trim().strip_prefix("http://") {
            break format!("http://{url}");
        }
    };
    let rest = std::thread::spawn(move || {
        let mut rest = String::new();
        let _ = stderr.read_to_string(&mut rest);
        seen + &rest
    });
    (child, url, rest)
}

#[test]
fn sign_in_refresh_expiry_and_revocation() {
    let env = Env::new();
    let world = start_servers();
    let base = world.lock().unwrap().base.clone();
    let url = format!("{base}/mcp");
    let root = env.root.display().to_string();
    env.ok(
        &["mcp-connection", "add", "docs", &url, "--auth", "oauth"],
        false,
    );
    env.ok(&["mcp-connection", "grant", "docs"], false);

    // Never signed in.
    let status = env.json(&["mcp-connection", "status", "docs"]);
    assert_eq!(status["status"], "signed_out", "{status}");
    assert_eq!(status["status_text"], "never signed in");
    let text = env.ok(&["mcp-connection", "status", "docs"], false);
    assert!(text.contains("never signed in"), "{text}");

    // Signing in is the owner's: not an agent's, not a run's.
    let refused = env.fails(
        &["mcp-connection", "sign-in", "docs", "--no-browser"],
        &[("PONS_ACTOR", "agent:claude@claude-test")],
        false,
    );
    assert!(refused.contains("owner"), "{refused}");
    let refused = env.fails(
        &["mcp-connection", "sign-in", "docs", "--no-browser"],
        &[("PONS_CHAT", &root)],
        false,
    );
    assert!(refused.contains("owner"), "{refused}");
    // And it's ponsd's: without it, nothing is started.
    let refused = env.fails(
        &["mcp-connection", "sign-in", "docs", "--no-browser"],
        &[],
        false,
    );
    assert!(refused.contains("ponsd"), "{refused}");
    assert!(world.lock().unwrap().registrations.is_empty());

    let ponsd = env.ponsd();
    // Tokens that expire within the minute: the first use refreshes.
    world.lock().unwrap().expires_in = 30;
    let (child, sign_in_url, stderr) = start_waiting_sign_in(&env);
    assert!(
        sign_in_url.starts_with(&format!("{base}/as/authorize?")),
        "{sign_in_url}"
    );
    let (status, page) = sign_in_in_browser(&sign_in_url);
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("Signed in to docs"), "{page}");
    let out = child.wait_with_output().unwrap();
    let stderr = stderr.join().unwrap();
    assert!(out.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Signed in to docs: connected"), "{stdout}");

    {
        let w = world.lock().unwrap();
        // Discovery went by the 401's resource_metadata to the right server.
        let reg = &w.registrations[0];
        assert_eq!(reg["token_endpoint_auth_method"], "none", "{reg}");
        let redirect = reg["redirect_uris"][0].as_str().unwrap();
        assert!(
            redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/callback"),
            "{redirect}"
        );
        assert!(reg["grant_types"].to_string().contains("refresh_token"));
        let auth = &w.authorizations[0];
        assert_eq!(auth["code_challenge_method"], "S256");
        assert_eq!(auth["code_challenge"].len(), 43);
        assert_eq!(auth["resource"], url);
        assert_eq!(auth["scope"], "docs.read");
        assert_eq!(auth["client_id"], "client-1");
        assert!(auth["state"].len() >= 43);
        // The fake checked the verifier against the challenge.
        let form = &w.token_forms[0];
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["code_verifier"].len(), 43);
        assert_eq!(form["resource"], url);
        assert!(!form.contains_key("client_secret"));
        assert_eq!(w.issued, 1);
    }

    let status = env.json(&["mcp-connection", "status", "docs"]);
    assert_eq!(status["status"], "ready", "{status}");
    assert_eq!(status["status_text"], "connected");
    assert_eq!(status["oauth"]["issuer"], format!("{base}/as"));
    assert_eq!(status["oauth"]["refreshable"], true);
    assert_eq!(status["sign_in"]["sign_in"], "connected");
    assert!(env.sign_in_item().exists());

    // A run uses it; the first call refreshes (it expires within a minute).
    world.lock().unwrap().expires_in = 3600;
    let mut chat = env.mcp("chat", &[("PONS_CHAT", &root)]);
    assert!(chat.tool_names().contains(&"docs__search".to_owned()));
    let (is_error, text) = chat.call("docs__search", json!({ "q": "pkce" }));
    assert!(!is_error, "{text}");
    assert_eq!(text, "found: pkce");
    {
        let w = world.lock().unwrap();
        let refreshes: Vec<_> = w
            .token_forms
            .iter()
            .filter(|f| f["grant_type"] == "refresh_token")
            .collect();
        assert!(!refreshes.is_empty(), "refreshed before expiry");
        assert_eq!(refreshes[0]["refresh_token"], "rt_FAKE_1_0123456789abcdef");
        assert_eq!(refreshes[0]["resource"], url);
        assert_eq!(refreshes[0]["client_id"], "client-1");
        assert_eq!(
            w.mcp_auth.last().unwrap().0.as_deref(),
            Some("Bearer at_FAKE_2_0123456789abcdef")
        );
        assert_eq!(w.issued, 2, "one refresh, reused by later requests");
    }

    // The server stops taking the access token: a 401, a refresh, a retry.
    world.lock().unwrap().valid_access.clear();
    let (is_error, text) = chat.call("docs__search", json!({ "q": "again" }));
    assert!(!is_error, "{text}");
    assert_eq!(text, "found: again");
    {
        let w = world.lock().unwrap();
        assert_eq!(w.issued, 3);
        assert_eq!(
            w.mcp_auth.last().unwrap().0.as_deref(),
            Some("Bearer at_FAKE_3_0123456789abcdef")
        );
        assert!(w.mcp_auth.iter().any(|(_, s)| *s == 401));
    }

    // The authorization server refuses to refresh: expired, sign in again.
    {
        let mut w = world.lock().unwrap();
        w.refuse_refresh = true;
        w.valid_access.clear();
    }
    let (is_error, text) = chat.call("docs__search", json!({ "q": "x" }));
    assert!(is_error, "{text}");
    assert!(text.contains("expired: sign in again"), "{text}");
    let status = env.json(&["mcp-connection", "status", "docs"]);
    assert_eq!(status["status"], "expired", "{status}");
    assert_eq!(status["status_text"], "expired: sign in again");
    let listed = env.json(&["mcp-connection", "list"]);
    assert_eq!(listed[0]["status"], "expired");
    assert!(!chat.tool_names().contains(&"docs__search".to_owned()));
    let text = env.ok(&["mcp-connection", "status", "docs"], true);
    assert!(text.contains("pons mcp-connection sign-in docs"), "{text}");

    // Signing in again, the app's way: start, open, poll. A request with
    // another state is turned away and the sign-in keeps waiting.
    world.lock().unwrap().refuse_refresh = false;
    let started = env.json(&[
        "mcp-connection",
        "sign-in",
        "docs",
        "--no-browser",
        "--no-wait",
    ]);
    assert_eq!(started["sign_in"], "pending", "{started}");
    let again = started["url"].as_str().unwrap().to_owned();
    let back = authorize(&again);
    let state = back
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let forged = back.replace(state, "forged-state");
    let (status, _, page) = http_get(&forged);
    assert_eq!(status, 400, "{page}");
    assert_eq!(
        env.json(&["mcp-connection", "status", "docs"])["sign_in"]["sign_in"],
        "pending"
    );
    let (status, _, page) = http_get(&back);
    assert_eq!(status, 200, "{page}");
    wait_until("the second sign-in", || {
        env.json(&["mcp-connection", "status", "docs"])["status"] == "ready"
    });
    let (is_error, text) = chat.call("docs__search", json!({ "q": "back" }));
    assert!(!is_error, "{text}");
    assert_eq!(world.lock().unwrap().registrations.len(), 2, "per sign-in");

    // Tokens are nowhere but the keychain: not in a file, a log, a session,
    // or a command line.
    let tokens = world.lock().unwrap().all_tokens.clone();
    assert!(tokens.len() >= 8, "{tokens:?}");
    assert_eq!(env.files_with(&tokens), Vec::<PathBuf>::new());
    let item = std::fs::read_to_string(env.sign_in_item()).unwrap();
    assert!(item.contains(tokens.last().unwrap()));
    for t in &tokens {
        assert!(!chat.transcript.contains(t.as_str()), "{t} in the session");
        assert!(!stderr.contains(t.as_str()));
        assert!(!command_line(ponsd.0.id()).contains(t.as_str()));
    }
    let log = std::fs::read_to_string(env.base.join("ponsd.log")).unwrap();
    assert!(log.contains("refused to refresh"), "{log}");

    // Removing it revokes both tokens and deletes them.
    let current_refresh = world.lock().unwrap().valid_refresh.last().cloned().unwrap();
    let removed = env.json(&["mcp-connection", "rm", "docs"]);
    assert_eq!(removed["removed"], true, "{removed}");
    assert_eq!(removed["tokens"], "revoked", "{removed}");
    {
        let w = world.lock().unwrap();
        assert!(
            w.revoked
                .iter()
                .any(|(t, hint)| *t == current_refresh && hint == "refresh_token"),
            "{:?}",
            w.revoked
        );
        assert!(w.revoked.iter().any(|(_, hint)| hint == "access_token"));
    }
    assert!(!env.sign_in_item().exists());
    drop(chat);
    drop(ponsd);
}

#[test]
fn sign_in_refuses_servers_it_cannot_trust() {
    let env = Env::new();
    let world = start_servers();
    let base = world.lock().unwrap().base.clone();
    let url = format!("{base}/mcp");
    env.ok(
        &["mcp-connection", "add", "docs", &url, "--auth", "oauth"],
        false,
    );
    env.ok(
        &[
            "mcp-connection",
            "add",
            "plain",
            &url,
            "--auth",
            "secret:PLAIN",
        ],
        false,
    );
    let _ponsd = env.ponsd();
    let sign_in = |name: &str| {
        env.fails(
            &[
                "mcp-connection",
                "sign-in",
                name,
                "--no-browser",
                "--no-wait",
            ],
            &[],
            true,
        )
    };
    let refused = sign_in("plain");
    assert!(refused.contains("not OAuth"), "{refused}");

    world.lock().unwrap().wrong_resource = true;
    let refused = sign_in("docs");
    assert!(refused.contains("another server"), "{refused}");
    world.lock().unwrap().wrong_resource = false;

    world.lock().unwrap().no_registration = true;
    let refused = sign_in("docs");
    assert!(refused.contains("dynamic client registration"), "{refused}");
    assert!(world.lock().unwrap().registrations.is_empty());

    // Removed while nobody signed in: nothing to revoke.
    let removed = env.json(&["mcp-connection", "rm", "docs"]);
    assert_eq!(removed["tokens"], "none", "{removed}");
    assert!(world.lock().unwrap().revoked.is_empty());
}

/// The review's fixes, end to end: a sign-in finished for a connection
/// removed and added again meanwhile is dropped; the authorization
/// server's metadata is looked for in the MCP spec's order (never at the
/// root for an issuer with a path) and its issuer compared exactly; only
/// known OAuth error codes are shown, never a description; and a token
/// with nothing to refresh it with is used until a server refuses it.
#[test]
fn sign_in_results_are_bound_and_checked() {
    let env = Env::new();
    let world = start_servers();
    let base = world.lock().unwrap().base.clone();
    let url = format!("{base}/mcp");
    let root = env.root.display().to_string();
    let add = || {
        env.ok(
            &["mcp-connection", "add", "docs", &url, "--auth", "oauth"],
            false,
        );
        env.ok(&["mcp-connection", "grant", "docs"], false);
    };
    add();
    let ponsd = env.ponsd();
    let start = || {
        let started = env.json(&[
            "mcp-connection",
            "sign-in",
            "docs",
            "--no-browser",
            "--no-wait",
        ]);
        assert_eq!(started["sign_in"], "pending", "{started}");
        started["url"].as_str().unwrap().to_owned()
    };

    // The metadata is only at OpenID's path-appended place: found after
    // the two path-inserted ones, and the root's never asked.
    world.lock().unwrap().metadata_at = 2;
    let pending = start();
    {
        let w = world.lock().unwrap();
        let asked: Vec<&str> = w
            .paths
            .iter()
            .map(String::as_str)
            .filter(|p| p.contains("openid-configuration") || p.contains("authorization-server"))
            .collect();
        assert_eq!(
            asked,
            [
                "/.well-known/oauth-authorization-server/as",
                "/.well-known/openid-configuration/as",
                "/as/.well-known/openid-configuration",
            ]
        );
    }

    // Removed (here without ponsd, so its sign-in isn't stopped) and added
    // again while that sign-in waits: finishing it keeps nothing, and the
    // new connection is still signed out.
    env.ok(&["mcp-connection", "rm", "docs"], false);
    add();
    let (status, page) = sign_in_in_browser(&pending);
    assert_eq!(status, 200, "{page}");
    assert!(
        page.contains("Sign-in failed") && page.contains("added again"),
        "{page}"
    );
    let status = env.json(&["mcp-connection", "status", "docs"]);
    assert_eq!(status["status"], "signed_out", "{status}");
    assert_eq!(status["sign_in"]["sign_in"], "failed", "{status}");
    assert!(!env.sign_in_item().exists());

    // Metadata naming the issuer but for a trailing `/` is another issuer.
    world.lock().unwrap().issuer_slash = true;
    let refused = env.fails(
        &[
            "mcp-connection",
            "sign-in",
            "docs",
            "--no-browser",
            "--no-wait",
        ],
        &[],
        true,
    );
    assert!(refused.contains("names another issuer"), "{refused}");
    world.lock().unwrap().issuer_slash = false;

    // An error code that isn't a known one shows as unknown_error; the
    // server's description never shows.
    for (code, shown) in [
        ("tok_SYNTHETIC_odd_code", "unknown_error"),
        ("access_denied", "access_denied"),
    ] {
        world.lock().unwrap().authorize_error = Some(code.into());
        let (status, page) = sign_in_in_browser(&start());
        assert_eq!(status, 200, "{page}");
        assert!(page.contains(&format!("({shown})")), "{page}");
        let progress = env.json(&["mcp-connection", "status", "docs"])["sign_in"].clone();
        assert_eq!(progress["sign_in"], "failed", "{progress}");
        assert!(
            progress["error"].as_str().unwrap().contains(shown),
            "{progress}"
        );
        for hidden in ["tok_SYNTHETIC", DESCRIPTION] {
            assert!(!page.contains(hidden), "{page}");
            assert!(!progress.to_string().contains(hidden), "{progress}");
        }
    }
    world.lock().unwrap().authorize_error = None;

    // No refresh token, and it expires within the minute: it's used as it
    // is, not refreshed and not marked expired...
    {
        let mut w = world.lock().unwrap();
        w.no_refresh_token = true;
        w.expires_in = 30;
    }
    let (status, page) = sign_in_in_browser(&start());
    assert_eq!(status, 200, "{page}");
    wait_until("the sign-in", || {
        env.json(&["mcp-connection", "status", "docs"])["status"] == "ready"
    });
    assert_eq!(
        env.json(&["mcp-connection", "status", "docs"])["oauth"]["refreshable"],
        false
    );
    let mut chat = env.mcp("chat", &[("PONS_CHAT", &root)]);
    let (is_error, text) = chat.call("docs__search", json!({ "q": "kept" }));
    assert!(!is_error, "{text}");
    assert_eq!(text, "found: kept");
    let (is_error, text) = chat.call("docs__search", json!({ "q": "still" }));
    assert!(!is_error, "{text}");
    assert_eq!(
        env.json(&["mcp-connection", "status", "docs"])["status"],
        "ready"
    );
    {
        let w = world.lock().unwrap();
        assert!(
            !w.token_forms
                .iter()
                .any(|f| f["grant_type"] == "refresh_token"),
            "nothing to refresh with"
        );
    }
    // ...until the server refuses it: then it's expired.
    world.lock().unwrap().valid_access.clear();
    let (is_error, text) = chat.call("docs__search", json!({ "q": "gone" }));
    assert!(is_error, "{text}");
    assert!(text.contains("expired: sign in again"), "{text}");
    assert_eq!(
        env.json(&["mcp-connection", "status", "docs"])["status"],
        "expired"
    );

    // Nothing the server said in an error reached the log.
    let log = std::fs::read_to_string(env.base.join("ponsd.log")).unwrap();
    for hidden in ["tok_SYNTHETIC", DESCRIPTION] {
        assert!(!log.contains(hidden), "{log}");
    }
    let tokens = world.lock().unwrap().all_tokens.clone();
    assert_eq!(env.files_with(&tokens), Vec::<PathBuf>::new());
    drop(chat);
    drop(ponsd);
}

/// A sign-in start that began for a connection since removed and added
/// again (with a sign-in of its own started) is dropped when it finishes
/// discovering and registering: it neither replaces nor stops the newer
/// one.
#[test]
fn a_stale_sign_in_start_leaves_the_newer_one_alone() {
    let env = Env::new();
    let world = start_servers();
    let base = world.lock().unwrap().base.clone();
    let url = format!("{base}/mcp");
    let add = || {
        env.ok(
            &["mcp-connection", "add", "docs", &url, "--auth", "oauth"],
            false,
        );
    };
    add();
    let ponsd = env.ponsd();
    let start_args = [
        "--json",
        "mcp-connection",
        "sign-in",
        "docs",
        "--no-browser",
        "--no-wait",
    ];

    // The first start waits in registration...
    let (release, held) = std::sync::mpsc::channel();
    world.lock().unwrap().hold_register = Some(held);
    let first = env
        .command(&[], true)
        .args(start_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the first registration", || {
        world.lock().unwrap().register_held
    });

    // ...while the connection is removed, added again and signed in to.
    env.ok(&["mcp-connection", "rm", "docs"], true);
    add();
    let newer: Value = serde_json::from_str(&env.ok(&start_args, true)).unwrap();
    assert_eq!(newer["sign_in"], "pending", "{newer}");
    let newer_url = newer["url"].as_str().unwrap().to_owned();

    // Let the first go on: it's dropped, and the newer one still waits.
    release.send(()).unwrap();
    let out = first.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("changed") && text.contains("start again"),
        "{text}"
    );
    let progress = env.json(&["mcp-connection", "status", "docs"])["sign_in"].clone();
    assert_eq!(progress["sign_in"], "pending", "{progress}");
    assert_eq!(progress["url"], newer_url.as_str(), "{progress}");

    // And it finishes.
    let (status, page) = sign_in_in_browser(&newer_url);
    assert_eq!(status, 200, "{page}");
    wait_until("the newer sign-in", || {
        env.json(&["mcp-connection", "status", "docs"])["status"] == "ready"
    });
    drop(ponsd);
}

/// A URL a server supplied that Pons won't use is named by its field
/// only: never the URL (which may hold a credential) nor what checking it
/// said, in the reply or in ponsd's log.
#[test]
fn unusable_server_urls_are_never_shown() {
    let env = Env::new();
    let world = start_servers();
    let base = world.lock().unwrap().base.clone();
    let url = format!("{base}/mcp");
    env.ok(
        &["mcp-connection", "add", "docs", &url, "--auth", "oauth"],
        false,
    );
    let ponsd = env.ponsd();
    const CRED: &str = "tok_SYNTHETIC_url_cred";
    for (field, bad) in [
        (
            "resource_metadata",
            format!("http://203.0.113.9/.well-known/oauth-protected-resource?access_token={CRED}"),
        ),
        (
            "authorization_servers",
            format!("https://user:{CRED}@203.0.113.9/as"),
        ),
        (
            "token_endpoint",
            format!("http://203.0.113.9/as/token?access_token={CRED}"),
        ),
    ] {
        world.lock().unwrap().bad_url = Some((field, bad));
        let refused = env.fails(
            &[
                "mcp-connection",
                "sign-in",
                "docs",
                "--no-browser",
                "--no-wait",
            ],
            &[],
            true,
        );
        assert!(
            refused.contains(&format!("unusable {field} URL")),
            "{refused}"
        );
        for hidden in [CRED, "203.0.113.9", "user:"] {
            assert!(!refused.contains(hidden), "{refused}");
        }
    }
    assert!(world.lock().unwrap().registrations.is_empty());
    let log = std::fs::read_to_string(env.base.join("ponsd.log")).unwrap();
    assert!(log.contains("unusable token_endpoint URL"), "{log}");
    for hidden in [CRED, "203.0.113.9"] {
        assert!(!log.contains(hidden), "{log}");
    }
    drop(ponsd);
}
