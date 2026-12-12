//! Secret requests (L120) end to end: an agent asks, only the owner fills
//! the card in, the value goes to the (fake, file-backed) keychain and
//! nowhere else, and a command that names the secret gets it with its
//! output scrubbed. Synthetic values and scratch homes only.

// Drives `sh` scripts and Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

/// Synthetic; never a real secret.
const VALUE: &str = "sk_test_SYNTHETIC_0123456789abcdef";
const VALUE2: &str = "tok_SYNTHETIC_second_9876543210";

/// A Claude Code stand-in that only says it's done (it never sees a value).
const FAKE_CLAUDE: &str = r#"#!/bin/sh
echo '{"type":"system","subtype":"init","model":"claude-test"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
"#;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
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

struct Env {
    /// Stops what still runs from the temp dir (#249), before it goes.
    _reaper: pons_testkit::Reaper,
    tmp: tempfile::TempDir,
    root: PathBuf,
    path: String,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("repo");
        let bin = base.join("bin");
        for dir in [&root, &bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(bin.join("claude"))
            .status()
            .unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"], &[]);
        env
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn keychain(&self) -> PathBuf {
        self.tmp.path().join("fake-keychain")
    }

    fn command(&self, args: &[&str], extra: &[(&str, &str)]) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", self.tmp.path().join("no-daemon.sock"))
            .env("PONS_HOME", self.home())
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.keychain().display()),
            )
            .env("PATH", &self.path)
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_CHAT")
            .env_remove("PONS_LANE")
            .env_remove("PONS_AGENT_REPO")
            .env_remove("PONS_THREAD")
            .stdin(Stdio::null());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        self.command(args, extra).output().unwrap()
    }

    fn ok(&self, args: &[&str], extra: &[(&str, &str)]) -> String {
        let out = self.run(args, extra);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(!text.contains(VALUE) && !text.contains(VALUE2), "{text}");
        text
    }

    fn json(&self, args: &[&str], extra: &[(&str, &str)]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full, extra)).unwrap()
    }

    /// `pons secret fill ID …` as the owner in a terminal, value on stdin.
    fn fill(&self, id: u64, value: &str, extra_args: &[&str], env: &[(&str, &str)]) -> Output {
        let id = id.to_string();
        let mut args = vec!["--json", "secret", "fill", id.as_str()];
        args.extend_from_slice(extra_args);
        let mut child = self
            .command(&args, env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{value}\n").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        for text in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(text);
            assert!(
                !text.contains(value),
                "the reply never holds the value: {text}"
            );
        }
        out
    }

    /// The main chat's run environment.
    fn main_chat(&self) -> Vec<(&'static str, String)> {
        vec![
            ("PONS_CHAT", self.root.display().to_string()),
            ("PONS_ACTOR", "agent:main-chat@claude-test".into()),
        ]
    }

    /// Nothing Pons wrote holds a value: every file under its home, the
    /// repo and the lanes (the fake keychain lives elsewhere).
    fn assert_nowhere(&self, values: &[&str]) {
        fn walk(dir: &Path, values: &[&str]) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    walk(&path, values);
                } else if !kind.is_file() {
                    // A chat runner's FIFO would block the read; links are
                    // read where they point, if under these directories.
                    continue;
                } else if let Ok(bytes) = std::fs::read(&path) {
                    let text = String::from_utf8_lossy(&bytes);
                    for v in values {
                        assert!(!text.contains(v), "{} holds a value", path.display());
                    }
                }
            }
        }
        for dir in [
            self.home(),
            self.root.clone(),
            self.tmp.path().join("lanes"),
        ] {
            walk(&dir, values);
        }
    }
}

fn with<'a>(vars: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    vars.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

fn keychain_items(env: &Env) -> Vec<String> {
    std::fs::read_dir(env.keychain())
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                // The fake keychain's switches, not items.
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default()
}

/// Make the fake keychain fail on purpose (see `pons_core::broker`'s
/// `FAIL_*`), or stop.
fn failing(env: &Env, switch: &str, on: bool) {
    let path = env.keychain().join(switch);
    if on {
        std::fs::create_dir_all(env.keychain()).unwrap();
        std::fs::write(path, "").unwrap();
    } else {
        std::fs::remove_file(path).unwrap();
    }
}

/// A request's record as Pons keeps it, keychain accounts and all.
fn stored(env: &Env, id: u64) -> Value {
    let text = std::fs::read_to_string(env.home().join("secret-requests.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    doc["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_u64() == Some(id))
        .cloned()
        .unwrap_or_else(|| panic!("no request #{id}: {doc}"))
}

fn pending(record: &Value) -> usize {
    record["pending_deletes"].as_array().map_or(0, Vec::len)
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn ask(env: &Env, name: &str, extra_args: &[&str], vars: &[(&str, &str)]) -> u64 {
    let mut args = vec!["secret", "ask", name, "--reason", "synthetic test"];
    args.extend_from_slice(extra_args);
    env.json(&args, vars)["request"]["id"].as_u64().unwrap()
}

/// `pons secret run --secret NAME -- sh -c 'echo $NAME'` for a run.
fn use_secret(env: &Env, name: &str, vars: &[(&str, &str)]) -> Output {
    let script = format!("echo \"${name}\"");
    env.run(
        &["secret", "run", "--secret", name, "--", "sh", "-c", &script],
        vars,
    )
}

#[test]
fn an_agent_asks_only_the_owner_fills_and_the_value_stays_out_of_the_chat() {
    let env = Env::new();
    let chat = env.main_chat();
    let chat = with(&chat);

    // The chat asks: a card in its transcript and status.
    let asked = env.json(
        &[
            "secret",
            "ask",
            "STRIPE_TEST_KEY",
            "--reason",
            "run the payment tests\u{202E} against the sandbox",
        ],
        &chat,
    );
    let id = asked["request"]["id"].as_u64().unwrap();
    assert_eq!(asked["request"]["status"], "open", "{asked}");
    assert_eq!(asked["request"]["scope"], "chat");
    assert_eq!(
        asked["request"]["reason"], "run the payment tests against the sandbox",
        "no characters that hide or reverse text"
    );
    assert!(asked["next"].as_str().unwrap().contains("pons_secret_run"));
    let again = env.json(
        &["secret", "ask", "STRIPE_TEST_KEY", "--reason", "again"],
        &chat,
    );
    assert_eq!(again["already_open"], true);
    assert_eq!(again["request"]["id"].as_u64(), Some(id));
    let log = env.json(&["chat", "log"], &[]);
    let cards: Vec<&Value> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "secret_request")
        .collect();
    assert_eq!(cards.len(), 1, "{log}");
    assert_eq!(cards[0]["id"].as_u64(), Some(id));
    assert_eq!(log["status"]["secret_requests"][0]["status"], "open");
    // Names that change how commands run aren't secrets.
    let out = env.run(&["secret", "ask", "PATH", "--reason", "x"], &chat);
    assert!(!out.status.success());

    // A run can't fill it in: not the CLI, not with another actor.
    let out = env.fill(id, VALUE, &[], &chat);
    assert!(!out.status.success());
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("owner"), "{said}");
    let out = env.fill(id, VALUE, &[], &[("PONS_ACTOR", "agent:claude")]);
    assert!(!out.status.success());
    assert!(keychain_items(&env).is_empty());

    // Too short to hide in output: refused, nothing stored.
    let out = env.fill(id, "short12", &[], &[]);
    assert!(!out.status.success());
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("8 characters"), "{said}");
    assert!(keychain_items(&env).is_empty());

    // The owner fills it in.
    let out = env.fill(id, VALUE, &["--expires", "1h"], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let saved: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(saved["request"]["status"], "saved", "{saved}");
    assert_eq!(saved["request"]["lasts"], "hour");
    assert!(
        saved["request"]["closed_by"]
            .as_str()
            .unwrap()
            .starts_with("human:")
    );
    let items = keychain_items(&env);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(
        items[0].starts_with("pasted:"),
        "its own keychain account: {items:?}"
    );
    // Once only.
    let out = env.fill(id, VALUE2, &[], &[]);
    assert!(!out.status.success());

    // The chat was told, by name.
    let log = env.json(&["chat", "log"], &[]);
    let told = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "event" && e["source"] == "secret")
        .unwrap_or_else(|| panic!("no secret event: {log}"));
    assert!(told["text"].as_str().unwrap().contains("STRIPE_TEST_KEY"));
    assert_eq!(log["status"]["secret_requests"][0]["status"], "saved");

    // The chat uses it by name: the command gets it, its output doesn't.
    let echo = [
        "secret",
        "run",
        "--secret",
        "STRIPE_TEST_KEY",
        "--",
        "sh",
        "-c",
        "echo \"key=$STRIPE_TEST_KEY\"; echo \"len=${#STRIPE_TEST_KEY}\" >&2",
    ];
    let out = env.run(&echo, &chat);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "key=[secret:STRIPE_TEST_KEY]"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        format!("len={}", VALUE.len())
    );
    let mut json_echo = vec!["--json"];
    json_echo.extend_from_slice(&echo);
    let run: Value = serde_json::from_str(&env.ok(&json_echo, &chat)).unwrap();
    assert_eq!(
        run["pasted"][0],
        format!("STRIPE_TEST_KEY (#{id})"),
        "{run}"
    );

    // Nobody else gets it: another lane's agent, a person in a terminal.
    for other in [
        vec![
            ("PONS_LANE", "elsewhere"),
            ("PONS_AGENT_REPO", env.root.to_str().unwrap()),
        ],
        vec![],
    ] {
        let out = env.run(&echo, &other);
        assert!(!out.status.success(), "{other:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("no secret named"));
    }
    // Granted secrets are a different thing: it isn't one.
    let list = env.json(&["secret", "list"], &[]);
    assert_eq!(list, json!([]));

    env.assert_nowhere(&[VALUE, VALUE2]);

    // Deleted from the CLI: out of the keychain, no command gets it.
    let deleted = env.json(&["secret", "delete", &id.to_string()], &[]);
    assert_eq!(deleted["request"]["status"], "gone");
    assert_eq!(deleted["request"]["gone_reason"], "deleted");
    assert!(keychain_items(&env).is_empty());
    assert!(!env.run(&echo, &chat).status.success());
    let out = env.run(&["secret", "delete", &id.to_string()], &chat);
    assert!(!out.status.success(), "a run can't delete either");
}

#[test]
fn one_use_project_secrets_and_declines() {
    let env = Env::new();
    let chat = env.main_chat();
    let chat = with(&chat);

    let asked = env.json(
        &[
            "secret",
            "ask",
            "DEPLOY_TOKEN",
            "--reason",
            "deploy the preview",
            "--scope",
            "project",
        ],
        &chat,
    );
    let id = asked["request"]["id"].as_u64().unwrap();
    assert_eq!(asked["request"]["scope"], "project");
    let out = env.fill(id, VALUE, &["--expires", "once"], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A project secret: a lane's agent may use it. Once.
    let lane = [
        ("PONS_LANE", "fix"),
        ("PONS_AGENT_REPO", env.root.to_str().unwrap()),
    ];
    let echo = [
        "secret",
        "run",
        "--secret",
        "DEPLOY_TOKEN",
        "--",
        "sh",
        "-c",
        "echo $DEPLOY_TOKEN",
    ];
    let out = env.run(&echo, &lane);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "[secret:DEPLOY_TOKEN]"
    );
    assert!(
        keychain_items(&env).is_empty(),
        "spent: out of the keychain"
    );
    let out = env.run(&echo, &chat);
    assert!(!out.status.success(), "one use only");
    let list = env.json(&["secret", "requests"], &[]);
    let r = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_u64() == Some(id))
        .unwrap();
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "used");
    assert_eq!(r["uses"], 1);

    // Declined: the chat is told, nothing is stored.
    let asked = env.json(
        &["secret", "ask", "OTHER_KEY", "--reason", "nice to have"],
        &chat,
    );
    let other = asked["request"]["id"].as_u64().unwrap();
    assert!(
        !env.run(&["secret", "decline", &other.to_string()], &chat)
            .status
            .success()
    );
    let declined = env.json(&["secret", "decline", &other.to_string()], &[]);
    assert_eq!(declined["request"]["status"], "declined");
    let out = env.fill(other, VALUE2, &[], &[]);
    assert!(!out.status.success(), "a declined request can't be filled");
    assert!(keychain_items(&env).is_empty());

    // Expired: past its time it's deleted from the keychain and unusable.
    let asked = env.json(&["secret", "ask", "SHORT_LIVED", "--reason", "x"], &chat);
    let short = asked["request"]["id"].as_u64().unwrap();
    assert!(env.fill(short, VALUE2, &[], &[]).status.success());
    assert_eq!(keychain_items(&env).len(), 1);
    let store = env.home().join("secret-requests.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
    for r in doc["requests"].as_array_mut().unwrap() {
        if r["id"].as_u64() == Some(short) {
            r["expires_at"] = json!(1);
        }
    }
    std::fs::write(&store, doc.to_string()).unwrap();
    let out = env.run(
        &["secret", "run", "--secret", "SHORT_LIVED", "--", "true"],
        &chat,
    );
    assert!(!out.status.success());
    assert!(keychain_items(&env).is_empty(), "expired: deleted");

    env.assert_nowhere(&[VALUE, VALUE2]);
}

struct Mcp {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(env: &Env, vars: &[(&str, &str)]) -> Self {
        let mut child = env
            .command(&["mcp"], vars)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut mcp = Mcp {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            next_id: 1,
        };
        mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "pons-test", "version": "0" }
            }),
        );
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        mcp
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "pons mcp exited"
            );
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message["result"].clone();
            }
        }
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
        assert!(!text.contains(VALUE), "{name}: {text}");
        (result["isError"].as_bool().unwrap_or(false), text)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_asks_runs_and_refuses_runs_the_owners_tools() {
    let env = Env::new();
    let root = env.root.display().to_string();
    let mut chat = Mcp::start(
        &env,
        &[
            ("PONS_CHAT", root.as_str()),
            ("PONS_ACTOR", "agent:main-chat@claude-test"),
            ("MY_VALUE", VALUE),
        ],
    );
    let (is_error, text) = chat.call(
        "pons_secret_ask",
        json!({ "name": "API_TOKEN", "reason": "call the staging API" }),
    );
    assert!(!is_error, "{text}");
    let asked: Value = serde_json::from_str(&text).unwrap();
    let id = asked["request"]["id"].as_u64().unwrap();
    assert!(
        asked["request"]["asked_by"]
            .as_str()
            .unwrap()
            .starts_with("agent:")
    );

    // The owner's tools are refused for a run, whatever it passes.
    for (tool, args) in [
        (
            "pons_secret_fill",
            json!({ "id": id, "from_env": "MY_VALUE" }),
        ),
        (
            "pons_secret_fill",
            json!({ "id": id, "value": VALUE, "allow_inline": true }),
        ),
        ("pons_secret_decline", json!({ "id": id })),
        ("pons_secret_delete", json!({ "id": id })),
    ] {
        let (is_error, text) = chat.call(tool, args);
        assert!(is_error && text.contains("owner"), "{tool}: {text}");
    }
    assert!(keychain_items(&env).is_empty());
    let (_, text) = chat.call("pons_secret_requests", json!({}));
    assert!(text.contains("\"open\""), "{text}");

    // The owner's own MCP (not a run) fills it, from an environment variable.
    let mut owner = Mcp::start(&env, &[("MY_VALUE", VALUE)]);
    let (is_error, text) = owner.call("pons_secret_fill", json!({ "id": id, "value": VALUE }));
    assert!(is_error && text.contains("transcripts"), "{text}");
    let (is_error, text) = owner.call(
        "pons_secret_fill",
        json!({ "id": id, "from_env": "MY_VALUE", "expires": "until-deleted" }),
    );
    assert!(!is_error, "{text}");
    drop(owner);

    let (is_error, text) = chat.call(
        "pons_secret_run",
        json!({ "command": ["sh", "-c", "printf 'Bearer %s' \"$API_TOKEN\""], "secrets": ["API_TOKEN"] }),
    );
    assert!(!is_error, "{text}");
    let run: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(run["stdout"], "Bearer [secret:API_TOKEN]", "{run}");
    let (is_error, text) = chat.call(
        "pons_secret_run",
        json!({ "command": ["true"], "secrets": ["NOT_ASKED"] }),
    );
    assert!(is_error && text.contains("pons_secret_ask"), "{text}");

    env.assert_nowhere(&[VALUE]);
}

#[test]
fn multiline_values_stay_in_the_keychain_and_out_of_mcp_results() {
    let env = Env::new();
    let vars = env.main_chat();
    let mut chat = Mcp::start(&env, &with(&vars));
    let (is_error, text) = chat.call(
        "pons_secret_ask",
        json!({ "name": "PEM_KEY", "reason": "sign the test artifact" }),
    );
    assert!(!is_error, "{text}");
    let asked: Value = serde_json::from_str(&text).unwrap();
    let id = asked["request"]["id"].as_u64().unwrap();
    let body = ["SYNTHETICmultiline0123456789", "YQ=="];
    let pem = format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        body[0], body[1]
    );
    let mut owner = Mcp::start(&env, &[("REVIEW_PEM", &pem)]);
    let (is_error, filled) = owner.call(
        "pons_secret_fill",
        json!({ "id": id, "from_env": "REVIEW_PEM" }),
    );
    assert!(!is_error, "{filled}");
    assert!(!filled.contains("SYNTHETIC"));
    drop(owner);
    let items = keychain_items(&env);
    assert_eq!(items.len(), 1);
    assert_eq!(
        std::fs::read_to_string(env.keychain().join(&items[0])).unwrap(),
        pem
    );

    // A command can print only some lines, or prefix each with diagnostic
    // text, on either stream. Those results still must not reveal a line.
    let (is_error, text) = chat.call(
        "pons_secret_run",
        json!({
            "command": ["sh", "-c", "printf '%s' \"$PEM_KEY\" | sed -n '2p'; printf '%s' \"$PEM_KEY\" | sed 's/^/diagnostic: /' >&2"],
            "secrets": ["PEM_KEY"]
        }),
    );
    assert!(!is_error, "{text}");
    assert!(!text.contains("SYNTHETIC"), "{text}");
    assert!(!text.contains(body[1]), "short final line is hidden too");
    let run: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(run["stdout"], "[secret:PEM_KEY]\n");
    assert!(
        run["stderr"]
            .as_str()
            .unwrap()
            .contains("diagnostic: [secret:PEM_KEY]")
    );
    let (is_error, status) = chat.call("pons_chat_status", json!({}));
    assert!(!is_error && !status.contains("SYNTHETIC"), "{status}");
    let (is_error, requests) = chat.call("pons_secret_requests", json!({}));
    assert!(!is_error && !requests.contains("SYNTHETIC"), "{requests}");
    env.assert_nowhere(&body);
}

#[test]
fn keychain_failures_keep_every_value_to_delete_until_confirmed() {
    let env = Env::new();
    let chat = env.main_chat();
    let chat = with(&chat);
    let id = ask(&env, "FLAKY_KEY", &[], &chat);

    // The keychain writes the value but reports a failure, and won't delete:
    // the fill fails, the request stays open, and the value it may have
    // left is kept to delete, not forgotten.
    failing(&env, pons_core::broker::FAIL_STORE_AFTER, true);
    failing(&env, pons_core::broker::FAIL_DELETE, true);
    let out = env.fill(id, VALUE, &[], &[]);
    assert!(!out.status.success());
    assert!(!said(&out).contains("pasted:"), "{}", said(&out));
    assert_eq!(keychain_items(&env).len(), 1);
    let r = stored(&env, id);
    assert_eq!(r["status"], "open", "{r}");
    assert_eq!(pending(&r), 1, "{r}");
    assert!(r.get("account").is_none(), "never usable: {r}");

    // Tried again, failing the same way: both values are kept, neither
    // overwrites the other.
    let out = env.fill(id, VALUE2, &[], &[]);
    assert!(!out.status.success());
    assert_eq!(keychain_items(&env).len(), 2);
    assert_eq!(pending(&stored(&env, id)), 2);
    // The card says a delete is outstanding, without naming an account.
    let list = env.json(&["secret", "requests"], &[]);
    assert!(list[0]["error"].is_string(), "{list}");
    assert!(!list.to_string().contains("pasted:"), "{list}");
    assert!(
        !use_secret(&env, "FLAKY_KEY", &chat).status.success(),
        "a failed fill saves nothing usable"
    );

    // The keychain writes again (deletes still fail): saved, and the two
    // earlier values are still kept to delete.
    failing(&env, pons_core::broker::FAIL_STORE_AFTER, false);
    let out = env.fill(id, VALUE, &["--expires", "until-deleted"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(keychain_items(&env).len(), 3);
    let r = stored(&env, id);
    assert_eq!(
        (r["status"].as_str(), pending(&r)),
        (Some("saved"), 2),
        "{r}"
    );
    let out = use_secret(&env, "FLAKY_KEY", &chat);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "[secret:FLAKY_KEY]"
    );

    // Deleted while deletes fail: out of use at once, all three kept.
    let deleted = env.json(&["secret", "delete", &id.to_string()], &[]);
    assert_eq!(deleted["request"]["status"], "gone");
    assert!(deleted["request"]["error"].is_string(), "{deleted}");
    assert!(!deleted.to_string().contains("pasted:"), "{deleted}");
    assert_eq!(pending(&stored(&env, id)), 3);
    assert_eq!(keychain_items(&env).len(), 3);
    assert!(!use_secret(&env, "FLAKY_KEY", &chat).status.success());

    // The keychain recovers: the next change (or ponsd's sweep) deletes
    // every one of them, and only then is the record clear.
    failing(&env, pons_core::broker::FAIL_DELETE, false);
    env.json(&["secret", "delete", &id.to_string()], &[]);
    assert!(
        keychain_items(&env).is_empty(),
        "{:?}",
        keychain_items(&env)
    );
    let r = stored(&env, id);
    assert_eq!(pending(&r), 0, "{r}");
    assert!(r.get("error").is_none(), "{r}");

    // A write that fails outright leaves nothing, and the owner can retry.
    let other = ask(&env, "OTHER_KEY", &[], &chat);
    failing(&env, pons_core::broker::FAIL_STORE, true);
    assert!(!env.fill(other, VALUE2, &[], &[]).status.success());
    assert!(keychain_items(&env).is_empty());
    assert_eq!(pending(&stored(&env, other)), 0);
    failing(&env, pons_core::broker::FAIL_STORE, false);
    assert!(env.fill(other, VALUE2, &[], &[]).status.success());
    assert_eq!(keychain_items(&env).len(), 1);

    env.assert_nowhere(&[VALUE, VALUE2]);
}

impl Env {
    /// Start a (fake) agent in `lane`, so it has an agent chat, and wait for
    /// its run to end.
    fn lane_agent(&self, lane: &str) -> Vec<(&'static str, String)> {
        self.ok(&["agent", "start", lane, "-t", "work"], &[]);
        for _ in 0..300 {
            let runs = self.json(&["agent", "list"], &[]);
            if runs
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["lane"] == lane && r["running"] == false)
            {
                return vec![
                    ("PONS_LANE", lane.to_owned()),
                    ("PONS_AGENT_REPO", self.root.display().to_string()),
                    ("PONS_ACTOR", "agent:claude@claude-test".into()),
                ];
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("the agent in {lane} never finished");
    }
}

#[test]
fn closing_a_lane_revokes_its_secrets_and_refuses_new_ones() {
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);

    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    let open_id = ask(&env, "LATER_KEY", &[], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }
    assert_eq!(stored(&env, lane_id)["scope"], "lane");
    assert!(use_secret(&env, "LANE_KEY", &fix).status.success());

    // The lane is removed while the keychain won't delete: the lane's
    // secret is out of use all the same, its value kept to delete.
    failing(&env, pons_core::broker::FAIL_DELETE, true);
    env.ok(&["lane", "rm", "fix"], &[]);
    let r = stored(&env, lane_id);
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "lane closed");
    assert_eq!(pending(&r), 1, "{r}");
    assert!(!use_secret(&env, "LANE_KEY", &fix).status.success());
    // Its open request closed with it: a fill is refused and stores nothing.
    assert_eq!(stored(&env, open_id)["status"], "expired");
    let before = keychain_items(&env).len();
    let out = env.fill(open_id, VALUE, &[], &[]);
    assert!(!out.status.success(), "{}", said(&out));
    assert_eq!(keychain_items(&env).len(), before);
    // The closed lane can't ask again.
    let out = env.run(&["secret", "ask", "NEW_KEY", "--reason", "x"], &fix);
    assert!(!out.status.success());
    assert!(said(&out).contains("closed"), "{}", said(&out));
    // What the owner gave the whole project stays.
    assert_eq!(stored(&env, project_id)["status"], "saved");
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));

    // The keychain recovers: the lane's value goes on the next change.
    failing(&env, pons_core::broker::FAIL_DELETE, false);
    env.json(&["secret", "delete", &project_id.to_string()], &[]);
    assert!(
        keychain_items(&env).is_empty(),
        "{:?}",
        keychain_items(&env)
    );
    assert_eq!(pending(&stored(&env, lane_id)), 0);

    env.assert_nowhere(&[VALUE, VALUE2]);
}

#[test]
fn a_lane_close_the_secret_store_missed_is_revoked_later() {
    let env = Env::new();
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let id = ask(&env, "LANE_KEY", &[], &fix);
    let out = env.fill(id, VALUE, &["--expires", "until-deleted"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(keychain_items(&env).len(), 1);

    // The secret store can't be read while the lane is removed: the lane
    // goes anyway (its chat is archived), with a warning.
    let store = env.home().join("secret-requests.json");
    let saved = std::fs::read(&store).unwrap();
    std::fs::remove_file(&store).unwrap();
    std::fs::create_dir(&store).unwrap();
    let out = env.run(&["lane", "rm", "fix"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("revoking lane fix"), "{}", said(&out));
    std::fs::remove_dir(&store).unwrap();
    std::fs::write(&store, saved).unwrap();
    assert_eq!(stored(&env, id)["status"], "saved", "the close was missed");

    // The next use (any change, or ponsd's sweep) finds the lane closed
    // from its archived chat: refused, revoked, out of the keychain.
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(!out.status.success(), "{}", said(&out));
    let r = stored(&env, id);
    assert_eq!(r["status"], "gone", "{r}\n{}", said(&out));
    assert_eq!(r["gone_reason"], "lane closed");
    assert!(keychain_items(&env).is_empty());

    env.assert_nowhere(&[VALUE]);
}

#[test]
fn a_missed_lane_close_survives_the_lane_being_made_again() {
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    let open_id = ask(&env, "OPEN_KEY", &[], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }

    // In use while the lane is open.
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(out.status.success(), "{}", said(&out));

    // The secret store can't be read while the lane is removed and made
    // again (its archived chat moves to history): the store recovers only
    // after the new lane's chat replaced the old one.
    let store = env.home().join("secret-requests.json");
    let saved = std::fs::read(&store).unwrap();
    std::fs::remove_file(&store).unwrap();
    std::fs::create_dir(&store).unwrap();
    let out = env.run(&["lane", "rm", "fix"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("revoking lane fix"), "{}", said(&out));
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    std::fs::remove_dir(&store).unwrap();
    std::fs::write(&store, saved).unwrap();

    // The closed lane's secret and open request stay closed.
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(!out.status.success(), "{}", said(&out));
    let out = env.fill(open_id, VALUE, &[], &[]);
    assert!(!out.status.success(), "{}", said(&out));
    let r = stored(&env, lane_id);
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "lane closed");
    assert_eq!(stored(&env, open_id)["status"], "expired");
    assert_eq!(keychain_items(&env).len(), 1, "only the project's value");

    // The project's secret stays; the new lane asks, fills and uses its own.
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));
    let new_id = ask(&env, "LANE_KEY", &[], &fix);
    let out = env.fill(new_id, VALUE, &["--expires", "until-deleted"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(out.status.success(), "{}", said(&out));

    env.assert_nowhere(&[VALUE, VALUE2]);
}

/// The one agent chat file under the scratch Pons home (not history).
fn lane_chat_file(env: &Env) -> std::path::PathBuf {
    fn find(dir: &std::path::Path, paths: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.file_name().unwrap() == "history" {
                continue;
            }
            if path.is_dir() {
                find(&path, paths);
            } else if path.file_name().unwrap() == "chat.json" {
                paths.push(path);
            }
        }
    }
    let mut paths = Vec::new();
    find(&env.home(), &mut paths);
    assert_eq!(paths.len(), 1, "{paths:?}");
    paths.pop().unwrap()
}

#[test]
fn a_missed_lane_close_survives_the_lane_chat_being_rebuilt() {
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    let open_id = ask(&env, "OPEN_KEY", &[], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }

    // The secret store misses the close; the lane is made again, then its
    // new chat can't be read and is rebuilt in place before the store
    // recovers. The close is in its own record, which neither touches.
    let store = env.home().join("secret-requests.json");
    let saved = std::fs::read(&store).unwrap();
    std::fs::remove_file(&store).unwrap();
    std::fs::create_dir(&store).unwrap();
    let out = env.run(&["lane", "rm", "fix"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let closures = env.home().join("secret-lane-closures.jsonl");
    let record = std::fs::read(&closures).expect("the close is recorded");
    std::fs::write(lane_chat_file(&env), "{cut short").unwrap();
    std::fs::remove_dir(&store).unwrap();
    std::fs::write(&store, saved).unwrap();
    for _ in 0..2 {
        let out = use_secret(&env, "LANE_KEY", &fix);
        assert!(!out.status.success(), "{}", said(&out));
        let out = env.fill(open_id, VALUE, &[], &[]);
        assert!(!out.status.success(), "{}", said(&out));
        // Opening the chat rebuilds it (fresh=false, nothing to carry over).
        let out = env.run(&["agent", "chat-log", "fix"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }
    assert!(std::fs::read(&closures).unwrap().starts_with(&record));

    // The closed lane's secret and open request stay closed.
    let r = stored(&env, lane_id);
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "lane closed");
    assert_eq!(stored(&env, open_id)["status"], "expired");
    assert_eq!(keychain_items(&env).len(), 1, "only the project's value");

    // The project's secret stays; the rebuilt lane asks, fills and uses its own.
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));
    let new_id = ask(&env, "LANE_KEY", &[], &fix);
    let out = env.fill(new_id, VALUE, &["--expires", "until-deleted"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(out.status.success(), "{}", said(&out));

    env.assert_nowhere(&[VALUE, VALUE2]);
}

#[test]
fn an_unreadable_closure_record_keeps_lane_secrets_unusable() {
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }
    let closures = env.home().join("secret-lane-closures.jsonl");
    std::fs::write(&closures, "{cut short\n").unwrap();
    // Not known open: not used, not revoked either; the project's still is.
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(!out.status.success(), "{}", said(&out));
    assert_eq!(stored(&env, lane_id)["status"], "saved");
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));
    std::fs::remove_file(&closures).unwrap();
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(out.status.success(), "{}", said(&out));

    env.assert_nowhere(&[VALUE, VALUE2]);
}

#[test]
fn a_lane_never_closes_without_a_record_of_it() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    let open_id = ask(&env, "OPEN_KEY", &[], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }

    // Both records of the close can't be written: the record of closes
    // (read-only, still valid) and the secret store. Removing the lane
    // stops with an error and changes nothing.
    let closures = env.home().join("secret-lane-closures.jsonl");
    std::fs::write(&closures, "").unwrap();
    std::fs::set_permissions(&closures, std::fs::Permissions::from_mode(0o444)).unwrap();
    let store = env.home().join("secret-requests.json");
    let saved = std::fs::read(&store).unwrap();
    std::fs::remove_file(&store).unwrap();
    std::fs::create_dir(&store).unwrap();
    let out = env.run(&["lane", "rm", "fix"], &[]);
    assert!(!out.status.success(), "{}", said(&out));
    assert!(
        said(&out).contains("couldn't record that lane fix is closing"),
        "{}",
        said(&out)
    );
    std::fs::remove_dir(&store).unwrap();
    std::fs::write(&store, &saved).unwrap();
    assert_eq!(std::fs::read(&closures).unwrap(), b"");
    assert!(env.tmp.path().join("lanes").join("fix").is_dir());
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(out.status.success(), "still open: {}", said(&out));

    // No such lane: refused before anything is recorded.
    std::fs::set_permissions(&closures, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = env.run(&["land", "no-such-lane"], &[]);
    assert!(!out.status.success(), "{}", said(&out));
    assert_eq!(std::fs::read(&closures).unwrap(), b"");
    // A failed landing (nothing to land) settles its pending close from
    // the facts: the lane is there and its change isn't on trunk, so the
    // close is cancelled and the lane stays usable.
    let out = env.run(&["land", "fix"], &[]);
    assert!(!out.status.success(), "{}", said(&out));
    let text = std::fs::read_to_string(&closures).unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].contains(r#""pending":true"#), "{text}");
    assert!(lines[1].contains(r#""cancelled":true"#), "{text}");
    let out = use_secret(&env, "LANE_KEY", &fix);
    assert!(out.status.success(), "{}", said(&out));

    // The lane is removed with its pending close recorded, then both
    // writes of the close itself fail (left as if: only the pending line,
    // the store from before). The lane is made again and its chat rebuilt
    // in place; neither settles the close, so the old lane's secret and
    // request can't be used or filled (nor revoked: not known closed).
    let saved = std::fs::read(&store).unwrap();
    let out = env.run(&["lane", "rm", "fix"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    let text = std::fs::read_to_string(&closures).unwrap();
    let pending: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(r#""pending":true"#) && l.contains(r#""lane":"fix""#))
        .collect();
    // The cancelled landing's, then the removal's.
    assert_eq!(pending.len(), 2, "{text}");
    let pending = &pending[1..];
    let others: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.contains(r#""lane":"fix""#))
        .collect();
    let mut kept = others.join("\n");
    kept.push('\n');
    kept.push_str(pending[0]);
    kept.push('\n');
    std::fs::write(&closures, kept).unwrap();
    std::fs::write(&store, &saved).unwrap();
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    std::fs::write(lane_chat_file(&env), "{cut short").unwrap();
    for _ in 0..2 {
        let out = env.run(&["agent", "chat-log", "fix"], &[]);
        assert!(out.status.success(), "{}", said(&out));
        let out = use_secret(&env, "LANE_KEY", &fix);
        assert!(!out.status.success(), "{}", said(&out));
        assert!(!said(&out).contains(VALUE), "{}", said(&out));
        let out = env.fill(open_id, VALUE, &[], &[]);
        assert!(!out.status.success(), "{}", said(&out));
    }
    assert_eq!(stored(&env, lane_id)["status"], "saved");
    assert_eq!(stored(&env, open_id)["status"], "open");
    // The project's secret is unaffected.
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));

    // Once a close of the lane is recorded, the old lane's are revoked.
    let out = env.run(&["lane", "rm", "fix"], &[]);
    assert!(out.status.success(), "{}", said(&out));
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));
    let r = stored(&env, lane_id);
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "lane closed");
    assert_eq!(stored(&env, open_id)["status"], "expired");
    assert_eq!(keychain_items(&env).len(), 1, "only the project's value");

    env.assert_nowhere(&[VALUE, VALUE2]);
}

#[test]
fn a_lane_closed_before_a_late_error_is_closed_all_the_same() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    let open_id = ask(&env, "OPEN_KEY", &[], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }

    // Injected late error: the removal commits, then the lane's directory
    // can't be deleted (a folder in it is read-only).
    let locked = env.tmp.path().join("lanes").join("fix").join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("file"), "synthetic").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = env.run(&["lane", "rm", "fix"], &[]);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!out.status.success(), "the late error is reported");
    assert!(
        said(&out).contains("removed all the same"),
        "{}",
        said(&out)
    );

    // The close went ahead: recorded, not cancelled.
    let text = std::fs::read_to_string(env.home().join("secret-lane-closures.jsonl")).unwrap();
    let fix_lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(r#""lane":"fix""#))
        .collect();
    assert!(!text.contains(r#""cancelled":true"#), "{text}");
    assert!(
        fix_lines.iter().any(|l| !l.contains(r#""pending":true"#)),
        "{text}"
    );
    // The lane's secret and open request are revoked; the project's stays.
    let r = stored(&env, lane_id);
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "lane closed");
    assert_eq!(stored(&env, open_id)["status"], "expired");
    assert!(!use_secret(&env, "LANE_KEY", &fix).status.success());
    assert!(!env.fill(open_id, VALUE, &[], &[]).status.success());
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));

    env.assert_nowhere(&[VALUE, VALUE2]);
}

#[test]
fn a_landing_whose_git_export_half_failed_is_closed_all_the_same() {
    let env = Env::new();
    let main = env.main_chat();
    let main = with(&main);
    let fix = env.lane_agent("fix");
    let fix = with(&fix);
    // Something to land, and a second git branch on the lane's change, so
    // the landing moves it too. Recorded before the secrets are filled in
    // (which tells the lane's agent, and its run looks at the lane too).
    let lane_dir = env.tmp.path().join("lanes").join("fix");
    std::fs::write(lane_dir.join("feature.txt"), "synthetic\n").unwrap();
    let status = env.json(&["status", "fix"], &[]);
    let commit = status["commit_id"].as_str().unwrap().to_owned();
    git(&env.root, &["update-ref", "refs/heads/side", &commit]);
    let lane_id = ask(&env, "LANE_KEY", &[], &fix);
    let project_id = ask(&env, "PROJECT_KEY", &["--scope", "project"], &fix);
    let open_id = ask(&env, "OPEN_KEY", &[], &fix);
    for (id, value) in [(lane_id, VALUE), (project_id, VALUE2)] {
        let out = env.fill(id, value, &["--expires", "until-deleted"], &[]);
        assert!(out.status.success(), "{}", said(&out));
    }

    // The second branch's ref is locked: git's refs are written one by
    // one, so trunk's is written and this one fails, and the landing ends
    // with an export error before jj records it.
    let lock = env
        .root
        .join(".git")
        .join("refs")
        .join("heads")
        .join("side.lock");
    std::fs::write(&lock, "").unwrap();
    let out = env.run(&["land", "fix"], &[]);
    std::fs::remove_file(&lock).unwrap();
    assert!(!out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("exporting to git"), "{}", said(&out));
    // Git's trunk has the landing all the same.
    let trunk = Command::new("git")
        .args(["log", "-1", "--format=%B", "refs/heads/main"])
        .current_dir(&env.root)
        .output()
        .unwrap();
    let trunk = String::from_utf8_lossy(&trunk.stdout);
    assert!(trunk.contains("Pons-Lane: fix"), "{trunk}");

    // The close went ahead: recorded, not cancelled.
    let text = std::fs::read_to_string(env.home().join("secret-lane-closures.jsonl")).unwrap();
    assert!(!text.contains(r#""cancelled":true"#), "{text}");
    assert!(
        text.lines()
            .any(|l| l.contains(r#""lane":"fix""#) && !l.contains(r#""pending":true"#)),
        "{text}"
    );
    // The lane's secret and open request are revoked; the project's stays.
    let r = stored(&env, lane_id);
    assert_eq!(r["status"], "gone", "{r}");
    assert_eq!(r["gone_reason"], "lane closed");
    assert_eq!(stored(&env, open_id)["status"], "expired");
    assert!(!use_secret(&env, "LANE_KEY", &fix).status.success());
    assert!(!env.fill(open_id, VALUE, &[], &[]).status.success());
    let out = use_secret(&env, "PROJECT_KEY", &main);
    assert!(out.status.success(), "{}", said(&out));

    env.assert_nowhere(&[VALUE, VALUE2]);
}
