//! The main chat end to end without ponsd: `pons chat send` starts a
//! background `pons chat worker`, which runs a fake `claude` on PATH (no real
//! model calls) that records its arguments and prompt.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Stand-in for Claude Code in print mode with stream-json output. Writes
/// its arguments (one per line) and the prompt it read on stdin to
/// `$FAKE_OUT/args-<n>.txt` / `prompt-<n>.txt`, then prints stream-json
/// events for the session it was given. A prompt containing SLOW waits 30s
/// mid-turn.
pub const FAKE_CLAUDE: &str = r#"#!/bin/sh
n=$(ls "$FAKE_OUT" | grep -c '^args-')
for a; do echo "$a"; done > "$FAKE_OUT/args-$n.tmp"
cat > "$FAKE_OUT/prompt-$n.txt"
echo "${ANTHROPIC_API_KEY:-unset}" > "$FAKE_OUT/key-$n.txt"
mv "$FAKE_OUT/args-$n.tmp" "$FAKE_OUT/args-$n.txt"
prompt=$(cat "$FAKE_OUT/prompt-$n.txt")
session=""
prev=""
for a; do
  case "$prev" in --session-id|--resume) session="$a";; esac
  prev="$a"
done
echo '{"type":"system","subtype":"init","cwd":"'"$PWD"'","session_id":"'"$session"'","model":"claude-fake","permissionMode":"dontAsk"}'
case "$prompt" in *SLOW*)
  echo '{"type":"assistant","message":{"content":[{"type":"text","text":"thinking slowly"}]},"parent_tool_use_id":null}'
  sleep 30;;
esac
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"on it"},{"type":"tool_use","id":"toolu_1","name":"mcp__pons__pons_lanes","input":{}}]},"parent_tool_use_id":null}'
echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"[]"}]},"parent_tool_use_id":null}'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]},"parent_tool_use_id":null}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":2,"result":"done","session_id":"'"$session"'","total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    home: PathBuf,
    out: PathBuf,
    path: String,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        let out = tmp.path().join("fake-out");
        for dir in [&root, &bin, &out] {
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
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            path: format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            root,
            out,
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            .env_remove("PONS_CHAT")
            .env_remove("PONS_CLAUDE")
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_THREAD");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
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
        serde_json::from_str(&self.ok(&full)).unwrap()
    }

    fn args(&self, n: usize) -> Vec<String> {
        std::fs::read_to_string(self.out.join(format!("args-{n}.txt")))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn prompt(&self, n: usize) -> String {
        std::fs::read_to_string(self.out.join(format!("prompt-{n}.txt"))).unwrap()
    }

    /// The value after `flag` in turn `n`'s arguments.
    fn arg_after(&self, n: usize, flag: &str) -> Option<String> {
        let args = self.args(n);
        let i = args.iter().position(|a| a == flag)?;
        args.get(i + 1).cloned()
    }

    fn wait_until(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let status = self.json(&["chat", "status"]);
            if done(&status) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("timed out waiting for {what}");
    }

    fn entries(&self) -> Vec<Value> {
        self.json(&["chat", "log", "--limit", "1000"])["entries"]
            .as_array()
            .unwrap()
            .clone()
    }
}

fn kinds(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}

#[test]
fn first_turn_starts_a_session_and_the_next_resumes_it() {
    let env = Env::new();
    let first = env.json(&["chat", "send", "hello there", "--wait", "--model", "haiku"]);
    let entries = first["entries"].as_array().unwrap();
    assert_eq!(
        kinds(entries),
        [
            "user",
            "notice",
            "turn_start",
            "assistant",
            "tool_call",
            "tool_result",
            "assistant",
            "turn_end"
        ]
    );
    assert!(entries[1]["text"].as_str().unwrap().contains("briefing"));
    assert_eq!(entries[2]["resumed"], false);
    assert_eq!(entries[4]["name"], "mcp__pons__pons_lanes");
    assert_eq!(entries[5]["name"], "mcp__pons__pons_lanes");
    let end = &entries[7];
    assert_eq!(end["exit_code"], 0);
    assert_eq!(end["usage"]["cost_usd"], 0.01);
    assert_eq!(end["result"], "done");

    // What claude was given.
    // A fresh session's first turn starts with the briefing.
    let prompt = env.prompt(0);
    assert!(prompt.starts_with("# Briefing"), "{prompt}");
    assert!(prompt.contains("## Open lanes"), "{prompt}");
    assert!(prompt.ends_with("hello there"), "{prompt}");
    let session = env.arg_after(0, "--session-id").expect("new session id");
    assert_eq!(session.len(), 36);
    assert!(env.arg_after(0, "--resume").is_none());
    assert_eq!(env.arg_after(0, "--model").as_deref(), Some("haiku"));
    assert_eq!(
        env.arg_after(0, "--permission-mode").as_deref(),
        Some("dontAsk")
    );
    assert_eq!(
        env.arg_after(0, "--output-format").as_deref(),
        Some("stream-json")
    );
    let args = env.args(0);
    assert!(args.contains(&"-p".to_owned()));
    assert!(args.contains(&"--strict-mcp-config".to_owned()));
    assert!(
        args.iter()
            .any(|a| a.contains("Never edit files in the main checkout"))
    );
    let mcp: Value = serde_json::from_str(&env.arg_after(0, "--mcp-config").unwrap()).unwrap();
    let server = &mcp["mcpServers"]["pons"];
    assert_eq!(server["args"], json!(["mcp"]));
    assert!(server["command"].as_str().unwrap().ends_with("pons"));
    assert_eq!(server["env"]["PONS_ACTOR"], "agent:main-chat@haiku");
    assert_eq!(server["env"]["PONS_THREAD"], "pons:chat/repo");
    let settings: Value = serde_json::from_str(&env.arg_after(0, "--settings").unwrap()).unwrap();
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    assert!(deny.contains(&json!("Bash")));
    assert!(deny.contains(&json!("mcp__pons__pons_chat_send")));

    let status = env.json(&["chat", "status"]);
    assert_eq!(status["session_id"], session.as_str());
    assert_eq!(status["running"], false);
    assert_eq!(status["turns"], 1);

    // The second turn resumes the session, with the same model.
    let text = env.ok(&["chat", "send", "and again", "--wait"]);
    assert!(text.contains("— turn 2 started"), "{text}");
    assert!(text.contains("→ pons_lanes"), "{text}");
    assert!(text.contains("— turn 2 finished: est. $0.01"), "{text}");
    assert_eq!(env.prompt(1), "and again");
    assert_eq!(env.arg_after(1, "--resume"), Some(session.clone()));
    assert!(env.arg_after(1, "--session-id").is_none());
    assert_eq!(env.arg_after(1, "--model").as_deref(), Some("haiku"));

    // `log --since` is a cursor; the text log renders the conversation.
    let since = env.json(&["chat", "log", "--since", "8"]);
    assert_eq!(since["entries"][0]["seq"], 9);
    assert_eq!(since["entries"][0]["text"], "and again");
    let log = env.ok(&["chat", "log"]);
    assert!(
        log.contains("hello there") && log.contains("on it"),
        "{log}"
    );

    // Each turn is a run of agent main-chat in `pons cost`.
    let cost = env.json(&["cost"]);
    let runs = cost["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2, "{cost}");
    assert!(runs.iter().all(|r| r["agent"] == "main-chat"));
    assert_eq!(cost["by_agent"][0]["key"], "main-chat@claude-fake");
    assert!((cost["total"]["cost_usd"].as_f64().unwrap() - 0.02).abs() < 1e-9);

    // Reset: a new session next time, old transcript archived.
    env.ok(&["chat", "reset"]);
    assert_eq!(kinds(&env.entries()), ["notice"]);
    env.ok(&["chat", "send", "fresh start", "--wait"]);
    let new_session = env.arg_after(2, "--session-id").expect("new session");
    assert_ne!(new_session, session);
    assert!(env.prompt(2).starts_with("# Briefing"));
}

#[test]
fn end_settles_archives_and_briefs_the_next_session() {
    let env = Env::new();
    // Billing safety: an API key in the environment never reaches a turn.
    let send = |text: &str| {
        let out = env
            .command()
            .args(["chat", "send", text, "--wait"])
            .env("ANTHROPIC_API_KEY", "sk-test")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    send("make a lane");
    assert_eq!(
        std::fs::read_to_string(env.out.join("key-0.txt"))
            .unwrap()
            .trim(),
        "unset"
    );
    let session = env.arg_after(0, "--session-id").unwrap();
    let status = env.json(&["chat", "status"]);
    assert_eq!(status["session"], 1);
    assert_eq!(
        status["context_tokens"], 0,
        "the fake reports no message usage"
    );
    assert_eq!(status["context_limit"], 200_000);

    let text = env.ok(&["chat", "end", "--wait"]);
    assert!(text.contains("— turn 2 finished"), "{text}");
    // The settle turn resumed the session and was told what to do.
    assert_eq!(env.arg_after(1, "--resume"), Some(session.clone()));
    let settle = env.prompt(1);
    assert!(
        settle.contains("Settle the lanes this session owns"),
        "{settle}"
    );
    assert!(settle.contains("session summary"), "{settle}");
    let status = env.json(&["chat", "status"]);
    assert_eq!(status["session"], 2);
    assert_eq!(status["ending"], false);
    assert_eq!(status["session_id"], Value::Null);

    let sessions = env.json(&["chat", "sessions"]);
    let list = sessions.as_array().unwrap();
    assert_eq!(list.len(), 2, "{sessions}");
    assert_eq!(list[0]["id"], 1);
    assert_eq!(list[0]["ended_by"], "end");
    assert_eq!(list[0]["summary"], "done");
    assert_eq!(list[0]["turns"], 2);
    assert_eq!(list[1]["current"], true);
    let shown = env.json(&["chat", "show", "1"]);
    assert!(
        shown["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["text"] == "make a lane"),
        "{shown}"
    );
    assert!(env.ok(&["chat", "sessions"]).contains("end"));

    // The briefing carries the summary; the next session starts with it.
    let briefing = env.ok(&["chat", "briefing"]);
    assert!(
        briefing.contains("Last session's summary (session 1"),
        "{briefing}"
    );
    send("what's next?");
    let prompt = env.prompt(2);
    assert!(prompt.contains("Last session's summary"), "{prompt}");
    assert!(prompt.ends_with("what's next?"), "{prompt}");
    assert_ne!(env.arg_after(2, "--session-id"), Some(session));

    assert!(
        !env.run(&["chat", "delete", "2"]).status.success(),
        "current"
    );
    env.ok(&["chat", "delete", "1"]);
    assert!(!env.run(&["chat", "show", "1"]).status.success());
}

#[test]
fn messages_queue_behind_a_turn_and_stop_kills_it() {
    let env = Env::new();
    let slow = env.json(&["chat", "send", "SLOW: take your time"]);
    assert_eq!(slow["queued"], false);
    env.wait_until("the slow turn to start", |s| s["running"] == true);
    let two = env.json(&["chat", "send", "second"]);
    let three = env.json(&["chat", "send", "third"]);
    assert_eq!(two["queued"], true);
    assert_eq!(three["status"]["queued"], 2);
    // Reset is refused mid-turn.
    assert!(!env.run(&["chat", "reset"]).status.success());

    // Wait for the slow turn to be mid-way, then stop it.
    for _ in 0..100 {
        if env.entries().iter().any(|e| e["text"] == "thinking slowly") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let stopped = env.json(&["chat", "stop"]);
    assert_eq!(stopped["queued"], 2, "queued messages are kept");

    // The queued messages then run together as one turn.
    env.wait_until("the queued turn to finish", |s| {
        s["running"] == false && s["queued"] == 0 && s["turns"] == 2
    });
    let entries = env.entries();
    let ends: Vec<&Value> = entries.iter().filter(|e| e["kind"] == "turn_end").collect();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0]["stopped"], true);
    assert_eq!(ends[0]["turn"], 1);
    assert_eq!(ends[1]["stopped"], false);
    assert_eq!(ends[1]["exit_code"], 0);
    let start = entries
        .iter()
        .find(|e| e["kind"] == "turn_start" && e["turn"] == 2)
        .unwrap();
    assert_eq!(start["messages"], json!([two["id"], three["id"]]));
    let prompt = env.prompt(1);
    assert!(
        prompt.contains("1. second") && prompt.contains("2. third"),
        "{prompt}"
    );
    // The stopped turn had already started the session (its init came
    // before the stop), so the next turn resumes it.
    assert_eq!(
        env.arg_after(1, "--resume"),
        env.arg_after(0, "--session-id")
    );
}

#[test]
fn chat_tools_over_mcp_and_no_self_messaging() {
    let env = Env::new();
    let start = |chat: bool| {
        let mut cmd = env.command();
        cmd.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped());
        if chat {
            cmd.env("PONS_CHAT", &env.root);
        }
        let mut child = cmd.spawn().unwrap();
        let mut mcp = Mcp {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            next_id: 1,
        };
        mcp.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
        );
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        (child, mcp)
    };

    let (mut child, mut mcp) = start(false);
    let (is_error, text) = mcp.call_tool(
        "pons_chat_send",
        json!({ "message": "hi over MCP", "actor": "agent:claude@x" }),
    );
    assert!(!is_error, "{text}");
    let sent: Value = serde_json::from_str(&text).unwrap();
    let id = sent["id"].as_u64().unwrap();
    // Follow the answer with a long poll.
    let mut done = false;
    let mut since = id - 1;
    for _ in 0..20 {
        let (is_error, text) =
            mcp.call_tool("pons_chat_log", json!({ "since": since, "wait_ms": 5000 }));
        assert!(!is_error, "{text}");
        let log: Value = serde_json::from_str(&text).unwrap();
        for e in log["entries"].as_array().unwrap() {
            since = e["seq"].as_u64().unwrap();
            if e["kind"] == "user" {
                assert_eq!(e["from"], "agent:claude@x");
            }
            done |= e["kind"] == "turn_end";
        }
        if done {
            break;
        }
    }
    assert!(done, "the turn never finished");
    let (_, text) = mcp.call_tool("pons_chat_status", json!({}));
    let status: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status["turns"], 1);
    let (is_error, _) = mcp.call_tool("pons_chat_stop", json!({}));
    assert!(!is_error);
    let (is_error, _) = mcp.call_tool("pons_chat_reset", json!({}));
    assert!(!is_error);
    child.kill().unwrap();

    // The chat's own MCP server can read but not message, stop or reset itself.
    let (mut child, mut mcp) = start(true);
    for tool in [
        "pons_chat_send",
        "pons_chat_stop",
        "pons_chat_reset",
        "pons_chat_end",
        "pons_chat_delete",
    ] {
        let (is_error, text) = mcp.call_tool(tool, json!({ "message": "loop", "id": 1 }));
        assert!(is_error, "{tool}: {text}");
        assert!(text.contains("main chat"), "{text}");
    }
    let (is_error, _) = mcp.call_tool("pons_chat_status", json!({}));
    assert!(!is_error);
    let (is_error, text) = mcp.call_tool("pons_chat_sessions", json!({}));
    assert!(!is_error, "{text}");
    let (is_error, text) = mcp.call_tool("pons_chat_briefing", json!({}));
    assert!(!is_error && text.contains("Briefing"), "{text}");
    child.kill().unwrap();
}

struct Mcp {
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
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
                assert!(message.get("error").is_none(), "{method} failed: {message}");
                return message["result"].clone();
            }
        }
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (is_error, text)
    }
}
