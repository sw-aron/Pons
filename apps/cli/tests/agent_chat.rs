//! Lane agents as chats (#67) end to end without ponsd: a fake `claude` on
//! PATH records each invocation's arguments, prompt and working directory,
//! and reports the session it was given (`--session-id` / `--resume`).

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Output, Stdio};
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

/// Stand-in for Claude Code as Pons runs lane agents (the prompt is the last
/// argument). Writes `args-<n>.txt` (one per line, prompt excluded),
/// `prompt-<n>.txt`, `cwd-<n>.txt` and `key-<n>.txt` to `$FAKE_OUT`. A
/// prompt containing SLOW takes 3 seconds; WRITE writes `hello.txt`.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for last; do :; done
n=0
while ! mkdir "$FAKE_OUT/claim-args-$n" 2>/dev/null; do n=$((n+1)); done
for a; do [ "$a" = "$last" ] || echo "$a"; done > "$FAKE_OUT/args-$n.tmp"
printf '%s' "$last" > "$FAKE_OUT/prompt-$n.txt"
pwd > "$FAKE_OUT/cwd-$n.txt"
echo "${ANTHROPIC_API_KEY:-unset}" > "$FAKE_OUT/key-$n.txt"
mv "$FAKE_OUT/args-$n.tmp" "$FAKE_OUT/args-$n.txt"
session=""
prev=""
for a; do
  case "$prev" in --session-id|--resume) session="$a";; esac
  prev="$a"
done
echo '{"type":"system","subtype":"init","session_id":"'"$session"'","model":"claude-fake"}'
case "$last" in *SLOW*) sleep 3;; esac
case "$last" in *WRITE*) echo hello > hello.txt;; esac
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"turn '"$n"'"},{"type":"tool_use","id":"toolu_'"$n"'","name":"Edit","input":{"file_path":"src/x.rs"}}]},"parent_tool_use_id":null}'
echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_'"$n"'","content":"ok"}]},"parent_tool_use_id":null}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"answer '"$n"'","session_id":"'"$session"'","total_cost_usd":0.02,"usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

struct Env {
    /// Stops what still runs from the temp dir (#249), before it goes.
    _reaper: pons_testkit::Reaper,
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
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            out,
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            .env("ANTHROPIC_API_KEY", "sk-should-not-reach")
            .env_remove("PONS_ALLOW_API_BILLING")
            .env_remove("PONS_CHAT")
            .env_remove("PONS_LANE")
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

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.out.join(name))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn invocations(&self) -> usize {
        std::fs::read_dir(&self.out)
            .unwrap()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("args-") && name.ends_with(".txt")
            })
            .count()
    }

    /// The lane's latest run, once it has finished (without reading the
    /// chat, so nothing but the worker advances it).
    fn wait_for_run(&self, lane: &str, kind: &str) -> Value {
        for _ in 0..300 {
            let runs = self.json(&["agent", "list"]);
            if let Some(run) = runs
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["lane"] == lane && r["kind"] == kind && r["running"] == false)
            {
                return run.clone();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("no finished {kind} run in {lane}");
    }

    fn chat(&self, lane: &str) -> Value {
        self.json(&["agent", "chat-log", lane])
    }

    /// Read the chat until it has `n` turn_end entries.
    fn chat_with_turns(&self, lane: &str, n: usize) -> Value {
        for _ in 0..300 {
            let log = self.chat(lane);
            if kinds(&log, "turn_end").len() >= n {
                return log;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the chat in {lane} never had {n} finished turns");
    }
}

fn kinds(log: &Value, kind: &str) -> Vec<Value> {
    log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == kind)
        .cloned()
        .collect()
}

fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .map(|i| args[i + 1].as_str())
}

#[test]
fn follow_up_resumes_the_same_session_in_the_same_lane() {
    let env = Env::new();
    let started = env.json(&["agent", "start", "helper", "-t", "write hello"]);
    let session = started["session_id"].as_str().unwrap().to_owned();
    assert_eq!(session.len(), 36, "a UUID: {started}");
    env.wait_for_run("helper", "task");
    let first = env.args(0);
    assert_eq!(after(&first, "--session-id"), Some(session.as_str()));
    assert!(after(&first, "--resume").is_none());

    // The first run is turn 1 of the chat.
    let log = env.chat_with_turns("helper", 1);
    let status = &log["status"];
    assert_eq!(status["session_id"], session.as_str(), "{status}");
    assert_eq!(status["can_send"], true, "{status}");
    assert_eq!(status["running"], false, "{status}");
    let users = kinds(&log, "user");
    assert!(users[0]["text"].as_str().unwrap().contains("write hello"));
    assert!(
        kinds(&log, "assistant")
            .iter()
            .any(|e| e["text"] == "turn 0")
    );
    assert_eq!(kinds(&log, "tool_call")[0]["name"], "Edit");
    assert_eq!(kinds(&log, "turn_end")[0]["result"], "answer 0");

    // Follow up: it resumes the same session, in the same lane, with the
    // same flags, and only the message as the prompt.
    let sent = env.json(&["agent", "send", "helper", "also add a test", "--wait"]);
    let id = sent["id"].as_u64().unwrap();
    let second = env.args(1);
    assert_eq!(
        after(&second, "--resume"),
        Some(session.as_str()),
        "{second:?}"
    );
    assert!(after(&second, "--session-id").is_none());
    // Auto is the default approval mode (#144).
    assert_eq!(after(&second, "--permission-mode"), Some("auto"));
    assert!(second.contains(&"stream-json".to_owned()));
    assert_eq!(env.file("prompt-1.txt"), "also add a test");
    assert_eq!(env.file("cwd-0.txt"), env.file("cwd-1.txt"));
    assert!(env.file("cwd-1.txt").ends_with("helper"));
    // API keys stay out of follow-ups too.
    assert_eq!(env.file("key-1.txt"), "unset");

    let log = env.chat("helper");
    let starts = kinds(&log, "turn_start");
    assert_eq!(starts.len(), 2, "{log}");
    assert_eq!(starts[0]["resumed"], false);
    assert_eq!(starts[1]["resumed"], true);
    assert_eq!(starts[1]["session_id"], session.as_str());
    assert_eq!(starts[1]["messages"], json!([id]));
    let ends = kinds(&log, "turn_end");
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[1]["result"], "answer 1");
    assert_eq!(log["status"]["turns"], 2);
    assert!((log["status"]["cost_usd"].as_f64().unwrap() - 0.04).abs() < 1e-9);

    // The follow-up is an ordinary agent run: listed, with its own log.
    let run = env.wait_for_run("helper", "followup");
    assert_eq!(run["session_id"], session.as_str());
    assert_eq!(run["exit_code"], 0);
    let agent_log = env.json(&["agent", "log", "helper"]);
    assert_eq!(agent_log["answer"], "answer 1", "{agent_log}");

    // Readable text too.
    let text = env.ok(&["agent", "chat-log", "helper"]);
    assert!(text.contains("also add a test"), "{text}");
    assert!(text.contains("est. $0.02"), "{text}");

    // Lane agents can't message agents.
    let out = env
        .command()
        .args(["agent", "send", "helper", "loop!"])
        .env("PONS_LANE", "helper")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("lane agents can't message agents"));
    assert_eq!(env.invocations(), 2);
}

#[test]
fn messages_sent_while_running_queue_into_one_follow_up() {
    let env = Env::new();
    env.ok(&["agent", "start", "slow", "-t", "SLOW task"]);
    let a = env.json(&["agent", "send", "slow", "first question"]);
    let b = env.json(&["agent", "send", "slow", "second question"]);
    assert_eq!(a["queued"], true, "{a}");
    assert_eq!(b["queued"], true, "{b}");
    assert_eq!(b["status"]["queued"], 2, "{b}");

    // Nobody reads the chat: the background worker starts the follow-up
    // when the first run ends.
    let run = env.wait_for_run("slow", "followup");
    assert_eq!(run["exit_code"], 0, "{run}");
    assert_eq!(env.invocations(), 2);
    let prompt = env.file("prompt-1.txt");
    assert!(prompt.contains("2 messages arrived"), "{prompt}");
    assert!(prompt.contains("first question") && prompt.contains("second question"));

    let log = env.chat_with_turns("slow", 2);
    let starts = kinds(&log, "turn_start");
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[1]["messages"], json!([a["id"], b["id"]]));
    assert_eq!(log["status"]["queued"], 0);
}

#[test]
fn landing_or_removing_the_lane_archives_the_chat() {
    let env = Env::new();
    env.ok(&["agent", "start", "done", "-t", "WRITE a file"]);
    env.wait_for_run("done", "task");
    env.chat_with_turns("done", 1);
    env.ok(&["land", "done"]);
    let log = env.chat("done");
    assert_eq!(log["status"]["archived"], true, "{}", log["status"]);
    assert_eq!(log["status"]["archived_reason"], "landed");
    assert_eq!(log["status"]["can_send"], false);
    assert!(
        kinds(&log, "notice")
            .iter()
            .any(|n| n["text"].as_str().unwrap().contains("archived"))
    );
    let out = env.run(&["agent", "send", "done", "one more thing"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("archived"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    env.ok(&["agent", "start", "gone", "-t", "nothing"]);
    env.wait_for_run("gone", "task");
    env.ok(&["lane", "rm", "gone"]);
    let out = env.run(&["agent", "send", "gone", "hello?"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("archived"));
    // Only the two first runs ever ran.
    assert_eq!(env.invocations(), 2);
}

struct Mcp {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(
            self.stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
        )
        .unwrap();
        self.stdin.flush().unwrap();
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
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    }
}

#[test]
fn the_main_chat_messages_a_lane_agent_over_mcp() {
    let env = Env::new();
    env.ok(&["agent", "start", "worker-lane", "-t", "first"]);
    env.wait_for_run("worker-lane", "task");

    // As the main chat runs it: $PONS_CHAT and its actor.
    let mut child = env
        .command()
        .arg("mcp")
        .env("PONS_CHAT", &env.root)
        .env("PONS_ACTOR", "agent:main-chat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp = Mcp {
        stdin: child.stdin.take().unwrap(),
        stdout: BufReader::new(child.stdout.take().unwrap()),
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
    writeln!(
        mcp.stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();

    let (err, text) = mcp.call(
        "pons_agent_send",
        json!({ "lane": "worker-lane", "message": "please also update the docs" }),
    );
    assert!(!err, "{text}");
    let sent: Value = serde_json::from_str(&text).unwrap();
    let id = sent["id"].as_u64().unwrap();

    let mut since = id - 1;
    let mut seen = Vec::new();
    for _ in 0..20 {
        let (err, text) = mcp.call(
            "pons_agent_chat_log",
            json!({ "lane": "worker-lane", "since": since, "wait_ms": 2000 }),
        );
        assert!(!err, "{text}");
        let log: Value = serde_json::from_str(&text).unwrap();
        for e in log["entries"].as_array().unwrap() {
            since = since.max(e["seq"].as_u64().unwrap());
            seen.push(e.clone());
        }
        if seen.iter().any(|e| e["kind"] == "turn_end") {
            break;
        }
    }
    let user = seen.iter().find(|e| e["kind"] == "user").unwrap();
    assert_eq!(user["from"], "agent:main-chat");
    assert!(seen.iter().any(|e| e["kind"] == "turn_end"), "{seen:?}");
    assert_eq!(
        after(&env.args(1), "--resume"),
        after(&env.args(0), "--session-id")
    );
    drop(mcp);
    let _ = child.kill();
    let _ = child.wait();
}
