//! The per-lane agent queue (#80) end to end without ponsd: a fake `claude`
//! on PATH records each invocation, and agents queued behind a running one
//! start in order when the lane is idle; a failed step pauses the queue.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

/// Stand-in for Claude Code (the prompt is the last argument). Writes
/// `args-<n>.txt`, `prompt-<n>.txt` and `cwd-<n>.txt` to `$FAKE_OUT`, and
/// `done-<n>` when it ends. A prompt containing SLOW waits until the test
/// calls [`Env::release`] (at most 120 seconds), so a step can't finish before
/// the test has queued work behind it however loaded the machine is; FAIL
/// reports an error and exits 1.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for last; do :; done
n=0
while ! mkdir "$FAKE_OUT/claim-args-$n" 2>/dev/null; do n=$((n+1)); done
for a; do [ "$a" = "$last" ] || echo "$a"; done > "$FAKE_OUT/args-$n.tmp"
printf '%s' "$last" > "$FAKE_OUT/prompt-$n.txt"
pwd > "$FAKE_OUT/cwd-$n.txt"
mv "$FAKE_OUT/args-$n.tmp" "$FAKE_OUT/args-$n.txt"
session=""
prev=""
for a; do
  case "$prev" in --session-id|--resume) session="$a";; esac
  prev="$a"
done
echo '{"type":"system","subtype":"init","session_id":"'"$session"'","model":"claude-fake"}'
case "$last" in *SLOW*)
  i=0
  while [ ! -e "$FAKE_OUT/release" ] && [ "$i" -lt 1200 ]; do sleep 0.1; i=$((i+1)); done;;
esac
case "$last" in *FAIL*)
  echo '{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":10,"num_turns":1,"result":"it broke","session_id":"'"$session"'","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
  touch "$FAKE_OUT/done-$n"
  exit 1;;
esac
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"turn '"$n"'"}]},"parent_tool_use_id":null}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"answer '"$n"'","session_id":"'"$session"'","total_cost_usd":0.02,"usage":{"input_tokens":100,"output_tokens":20}}'
touch "$FAKE_OUT/done-$n"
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
        // A codex that's installed but must never run: agent settings (#90)
        // balance unnamed starts, and a queued agent behind a running claude
        // must not be steered to codex by that running agent.
        std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
        std::fs::write(bin.join("codex"), "#!/bin/sh\nexit 1\n").unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(bin.join("claude"))
            .arg(bin.join("codex"))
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

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.out.join(name)).unwrap_or_default()
    }

    fn count(&self, prefix: &str) -> usize {
        std::fs::read_dir(&self.out)
            .unwrap()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(prefix) && !name.ends_with(".tmp")
            })
            .count()
    }

    /// Let SLOW runs finish.
    fn release(&self) {
        std::fs::write(self.out.join("release"), "").unwrap();
    }

    /// Wait (without reading the lane, so only the worker advances it)
    /// until `n` fake runs have ended.
    fn wait_done(&self, n: usize) {
        for _ in 0..1200 {
            if self.count("done-") >= n {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("only {} runs ended, wanted {n}", self.count("done-"));
    }

    /// Poll the lane's queue until `f` holds.
    fn queue_until(&self, lane: &str, f: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..1200 {
            let q = self.json(&["agent", "queue", lane]);
            if f(&q) {
                return q;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the queue in {lane} never got there");
    }
}

#[test]
fn queued_agents_run_in_order_after_follow_ups() {
    let env = Env::new();
    let coder = env.json(&[
        "agent",
        "start",
        "feat",
        "-t",
        "SLOW write it",
        "--role",
        "coder",
        "--tier",
        "deep",
    ]);
    assert_eq!(coder["role"], "coder", "{coder}");
    assert_eq!(coder["tier"], "deep", "{coder}");
    // A follow-up for the running coder, then two queued steps.
    let sent = env.json(&["agent", "send", "feat", "also handle errors"]);
    assert_eq!(sent["queued"], true, "{sent}");
    let tester = env.json(&[
        "agent",
        "start",
        "feat",
        "-t",
        "run the tests",
        "--queue",
        "--role",
        "tester",
    ]);
    assert_eq!(tester["queued"], true, "{tester}");
    assert_eq!(tester["position"], 1);
    assert_eq!(tester["item"]["id"], "q1");
    // Resolved by the agent settings when queued (#90): the lane's running
    // claude doesn't count against claude.
    assert_eq!(tester["item"]["agent"], "claude", "{tester}");
    let reviewer = env.json(&[
        "agent",
        "start",
        "feat",
        "-t",
        "review it",
        "--queue",
        "--role",
        "reviewer",
        "--model",
        "opus",
    ]);
    assert_eq!(reviewer["position"], 2, "{reviewer}");
    let text = env.ok(&["agent", "queue", "feat"]);
    assert!(text.contains("q1") && text.contains("[tester]"), "{text}");
    assert!(text.contains("[reviewer]"), "{text}");
    // Without --queue the lane is taken.
    assert!(
        !env.run(&["agent", "start", "feat", "-t", "x"])
            .status
            .success()
    );

    env.release();

    // Nobody reads the lane: the worker runs coder, its follow-up, tester,
    // reviewer, in that order, in the same lane.
    env.wait_done(4);
    assert!(env.file("prompt-0.txt").contains("SLOW write it"));
    assert_eq!(env.file("prompt-1.txt"), "also handle errors");
    let p2 = env.file("prompt-2.txt");
    assert!(p2.starts_with("You are the tester step"), "{p2}");
    assert!(p2.contains("run the tests"));
    let p3 = env.file("prompt-3.txt");
    assert!(p3.contains("You are the reviewer step") && p3.contains("review it"));
    let cwd = env.file("cwd-0.txt");
    assert!(cwd.trim().ends_with("feat"));
    for n in 1..4 {
        assert_eq!(env.file(&format!("cwd-{n}.txt")), cwd);
    }
    // Each step is a new session; the reviewer gets its model.
    assert!(env.file("args-2.txt").contains("--session-id"));
    assert!(env.file("args-3.txt").contains("opus"));

    let q = env.queue_until("feat", |q| q["current"]["running"] == false);
    assert_eq!(q["items"], json!([]), "{q}");
    assert!(q["paused"].is_null());
    assert_eq!(q["current"]["role"], "reviewer");
    assert_eq!(q["current"]["queue_id"], "q2");
    let list = env.ok(&["agent", "list"]);
    assert!(list.contains("[reviewer]"), "{list}");
    let log = env.ok(&["agent", "log", "feat"]);
    assert!(log.starts_with("[reviewer]"), "{log}");

    // The follow-up kept the coder's role; all four are turns of the chat.
    let chat = env.json(&["agent", "chat-log", "feat"]);
    let starts = chat["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "turn_start")
        .count();
    assert_eq!(starts, 4, "{chat}");
    assert_eq!(chat["status"]["role"], "reviewer");
    assert_eq!(env.count("args-"), 4);
}

fn queue_file(env: &Env) -> PathBuf {
    std::fs::read_dir(env.home.join("agents/queues"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|e| e == "json"))
        .unwrap()
}

#[test]
fn recorded_launch_reconciles_once_and_uncertain_launch_cannot_be_retried() {
    let env = Env::new();
    env.ok(&["agent", "start", "replay", "-t", "SLOW first"]);
    let queued = env.json(&["agent", "start", "replay", "-t", "second", "--queue"]);
    assert_eq!(queued["queued"], true);
    let path = queue_file(&env);
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    env.release();
    env.wait_done(2);
    let done = env.queue_until("replay", |q| {
        q["current"]["queue_id"] == "q1"
            && q["current"]["running"] == false
            && q["items"] == json!([])
    });
    // Restore the exact state after recording the run but before removing
    // the queue item. A different process opens the queue each time.
    let mut restore = |id: Value| {
        saved["items"][0]["binding"]["launch"] = id;
        let tmp = path.with_extension("saved");
        std::fs::write(&tmp, serde_json::to_vec(&saved).unwrap()).unwrap();
        std::fs::rename(tmp, &path).unwrap();
    };
    let id = done["current"]["id"].clone();
    assert!(id.as_str().is_some_and(|id| !id.is_empty()));
    for _ in 0..2 {
        restore(id.clone());
        let q = env.json(&["agent", "queue", "replay"]);
        assert_eq!(q["items"], json!([]));
        assert_eq!(q["current"]["id"], id);
        assert!(q["paused"].is_null());
    }
    let chat = env.json(&["agent", "chat-log", "replay"]);
    let starts = chat["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "turn_start")
        .count();
    assert_eq!(starts, 2);
    restore(json!("unverified-launch"));
    for _ in 0..2 {
        let q = env.json(&["agent", "queue", "replay", "--resume"]);
        assert_eq!(q["items"][0]["id"], "q1");
        assert!(
            q["paused"]["reason"]
                .as_str()
                .unwrap()
                .contains("could not be verified")
        );
        assert_eq!(q["current"]["id"], id);
    }
    assert_eq!(env.count("args-"), 2);
    env.ok(&["agent", "unqueue", "replay", "q1"]);
}

#[test]
fn a_changed_queue_binding_pauses_before_the_next_worker_sees_input() {
    let env = Env::new();
    env.ok(&["agent", "start", "bound", "-t", "SLOW first"]);
    let queued = env.json(&["agent", "start", "bound", "-t", "follow-up", "--queue"]);
    assert_eq!(queued["queued"], true);
    assert!(queued["item"].get("binding").is_none());
    let path = queue_file(&env);
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(stored["items"][0]["binding"]["change"].is_string());
    stored["items"][0]["binding"]["change"] = json!("replacement");
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, serde_json::to_vec(&stored).unwrap()).unwrap();
    std::fs::rename(tmp, path).unwrap();
    env.release();
    env.wait_done(1);
    let q = env.queue_until("bound", |q| {
        !q["paused"].is_null() || q["items"] == json!([])
    });
    assert_eq!(q["items"][0]["id"], "q1");
    assert!(q["paused"]["reason"].as_str().unwrap().contains("changed"));
    let again = env.json(&["agent", "queue", "bound", "--resume"]);
    assert!(!again["paused"].is_null());
    assert_eq!(env.count("args-"), 1);
    env.ok(&["agent", "unqueue", "bound", "1"]);
}

#[test]
fn a_failed_step_pauses_the_queue_until_resumed() {
    let env = Env::new();
    env.ok(&[
        "agent",
        "start",
        "f",
        "-t",
        "SLOW FAIL coder",
        "--role",
        "coder",
    ]);
    let queued = env.json(&[
        "agent", "start", "f", "-t", "test it", "--queue", "--role", "tester",
    ]);
    assert_eq!(queued["queued"], true, "{queued}");
    env.release();
    env.wait_done(1);
    let q = env.queue_until("f", |q| !q["paused"].is_null());
    let reason = q["paused"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("coder step") && reason.contains("exit 1"),
        "{reason}"
    );
    assert_eq!(q["items"].as_array().unwrap().len(), 1);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(env.count("args-"), 1, "nothing started after the failure");
    let chat = env.json(&["agent", "chat-log", "f"]);
    assert_eq!(
        chat["status"]["agent_queue"].as_array().unwrap().len(),
        1,
        "{}",
        chat["status"]
    );
    assert!(!chat["status"]["agent_queue_paused"].is_null());
    assert!(chat["entries"].as_array().unwrap().iter().any(
        |e| e["kind"] == "notice" && e["text"].as_str().unwrap().contains("agent queue paused")
    ));

    // Resume: the tester runs.
    let q = env.json(&["agent", "queue", "f", "--resume"]);
    assert!(q["paused"].is_null(), "{q}");
    env.wait_done(2);
    assert!(env.file("prompt-1.txt").contains("test it"));
    let q = env.queue_until("f", |q| q["current"]["running"] == false);
    assert_eq!(q["current"]["role"], "tester");
}

#[test]
fn continue_on_failure_and_unqueue() {
    let env = Env::new();
    env.ok(&[
        "agent",
        "start",
        "c",
        "-t",
        "SLOW FAIL try",
        "--continue-on-failure",
    ]);
    let a = env.json(&["agent", "start", "c", "-t", "first", "--queue"]);
    let b = env.json(&["agent", "start", "c", "-t", "second", "--queue"]);
    assert_eq!(a["item"]["id"], "q1");
    assert_eq!(b["item"]["id"], "q2");
    let q = env.json(&["agent", "unqueue", "c", "1"]);
    assert_eq!(q["items"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["items"][0]["id"], "q2");
    assert!(!env.run(&["agent", "unqueue", "c", "q9"]).status.success());
    env.release();
    env.wait_done(2);
    assert!(env.file("prompt-1.txt").contains("second"));
    let q = env.queue_until("c", |q| q["current"]["running"] == false);
    assert!(q["paused"].is_null(), "{q}");
    assert_eq!(env.count("args-"), 2);

    // An idle lane: a queued agent starts at once, even after a failure.
    let started = env.json(&["agent", "start", "c", "-t", "third", "--queue"]);
    assert_eq!(started["queued"], false, "{started}");
    assert_eq!(started["run"]["lane"], "c");
    env.wait_done(3);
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

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        assert!(!result["isError"].as_bool().unwrap_or(false), "{text}");
        serde_json::from_str(text).unwrap()
    }
}

#[test]
fn queue_over_mcp() {
    let env = Env::new();
    let mut child = env
        .command()
        .arg("mcp")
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

    // A new lane: queue=true starts it at once.
    let first = mcp.call(
        "pons_agent_start",
        json!({ "lane": "m", "task": "SLOW code it", "queue": true, "role": "coder", "tier": "fast" }),
    );
    assert_eq!(first["queued"], false, "{first}");
    assert_eq!(first["run"]["role"], "coder");
    assert_eq!(first["run"]["tier"], "fast");
    let second = mcp.call(
        "pons_agent_start",
        json!({ "lane": "m", "task": "test it", "queue": true, "role": "tester" }),
    );
    assert_eq!(second["queued"], true, "{second}");
    let third = mcp.call(
        "pons_agent_start",
        json!({ "lane": "m", "task": "review it", "queue": true, "role": "reviewer" }),
    );
    let q = mcp.call("pons_agent_queue", json!({ "lane": "m" }));
    assert_eq!(q["items"].as_array().unwrap().len(), 2, "{q}");
    let q = mcp.call(
        "pons_agent_unqueue",
        json!({ "lane": "m", "id": third["item"]["id"] }),
    );
    assert_eq!(q["items"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["items"][0]["role"], "tester");
    env.release();
    env.wait_done(2);
    let q = env.queue_until("m", |q| q["current"]["running"] == false);
    assert_eq!(q["current"]["role"], "tester");
    assert_eq!(env.count("args-"), 2);
    drop(mcp);
    let _ = child.kill();
    let _ = child.wait();
}
