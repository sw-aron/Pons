//! Tasks (#79) end to end without ponsd: a fake `claude` on PATH stands in
//! for every agent (workers, coordinators, step agents). The task tree's
//! rules, self-updating statuses, retries, task-level steps on the combined
//! lane and landing as one unit, over the CLI and over MCP.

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
/// argument). Writes `prompt-<n>.txt` and `cwd-<n>.txt` to `$FAKE_OUT`. A
/// prompt containing WRITE writes `<lane dir name>.txt` in its lane; SLEEP
/// keeps running for 3s; EXIT1 exits 1. Agents can start at the same moment,
/// so each claims its number with an atomic `mkdir claim-<n>`.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for last; do :; done
n=0
while ! mkdir "$FAKE_OUT/claim-$n" 2>/dev/null; do n=$((n+1)); done
printf '%s' "$last" > "$FAKE_OUT/prompt-$n.tmp"
pwd > "$FAKE_OUT/cwd-$n.txt"
mv "$FAKE_OUT/prompt-$n.tmp" "$FAKE_OUT/prompt-$n.txt"
echo '{"type":"system","subtype":"init","session_id":"s","model":"claude-fake"}'
case "$last" in *WRITE*) echo "from $(basename "$PWD")" > "$(basename "$PWD").txt";; esac
case "$last" in *SLEEP*) sleep 3;; esac
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"answer '"$n"'","session_id":"s","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
case "$last" in *EXIT1*) exit 1;; esac
exit 0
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
        // A codex that's installed but must never run: tasks leave the agent
        // to the agent settings (#90), which balance unnamed starts, so the
        // settings below allow only claude (and a real codex on PATH is
        // shadowed).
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
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env.ok(&[
            "agent",
            "config",
            "set",
            "subscriptions.codex.enabled",
            "false",
        ]);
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
            .env_remove("PONS_ALLOW_API_BILLING")
            .env_remove("PONS_CHAT")
            .env_remove("PONS_LANE")
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_THREAD")
            .env_remove("PONS_MAX_AGENTS");
        cmd
    }

    fn run_as(&self, lane: Option<&str>, args: &[&str]) -> Output {
        let mut cmd = self.command();
        if let Some(lane) = lane {
            cmd.env("PONS_LANE", lane);
        }
        cmd.args(args).output().unwrap()
    }

    fn ok_as(&self, lane: Option<&str>, args: &[&str]) -> String {
        let out = self.run_as(lane, args);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn ok(&self, args: &[&str]) -> String {
        self.ok_as(None, args)
    }

    fn json_as(&self, lane: Option<&str>, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok_as(lane, &full)).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        self.json_as(None, args)
    }

    /// The error of a command that must fail.
    fn err_as(&self, lane: Option<&str>, args: &[&str]) -> String {
        let out = self.run_as(lane, args);
        assert!(
            !out.status.success(),
            "pons {args:?} should fail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// Poll `pons task status <id>` until `pred` holds.
    fn wait_task(&self, id: &str, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..1200 {
            last = self.json(&["task", "status", id]);
            if pred(&last) {
                return last;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("task {id} never became {what}: {last:#}");
    }

    /// The first prompt containing `text`, once an agent got it.
    fn prompt_with(&self, text: &str) -> String {
        for _ in 0..1200 {
            if let Some(p) = self.prompts().into_iter().find(|p| p.contains(text)) {
                return p;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("no agent got a prompt with {text:?}");
    }

    fn prompts(&self) -> Vec<String> {
        let mut out = Vec::new();
        for n in 0.. {
            match std::fs::read_to_string(self.out.join(format!("prompt-{n}.txt"))) {
                Ok(p) => out.push(p),
                Err(_) => break,
            }
        }
        out
    }
}

fn status(v: &Value) -> (&str, Option<&str>) {
    (v["status"].as_str().unwrap(), v["step"].as_str())
}

#[test]
fn split_steps_and_land_as_one_unit() {
    let env = Env::new();
    let root = env.json(&["task", "new", "Build the feature", "--step", "tester"]);
    assert_eq!(root["id"], "t1", "{root}");
    assert_eq!(root["kind"], "root");
    assert_eq!(root["layer"], 1);
    assert_eq!(root["status"], "planning");

    let split = env.json(&[
        "task",
        "split",
        "t1",
        "-g",
        "WRITE part a",
        "-g",
        "WRITE part b",
    ]);
    let subs = split["task"]["tasks"].as_array().unwrap();
    assert_eq!(subs.len(), 2, "{split}");
    assert_eq!(subs[0]["id"], "t2");
    assert_eq!(subs[0]["kind"], "worker");
    assert_eq!(subs[0]["layer"], 2);
    assert_eq!(subs[0]["lane"], "t2");
    assert_eq!(subs[0]["attempts"][0]["n"], 1);
    assert_eq!(split["runs"].as_array().unwrap().len(), 2);
    // No agent named: the agent settings (#90) pick it, as a worker; the
    // task records only what was named.
    assert!(subs[0].get("agent").is_none(), "{split}");
    assert_eq!(split["runs"][0]["agent"], "claude", "{split}");
    assert_eq!(split["runs"][0]["role"], "worker", "{split}");
    // Both workers' prompts can mention "part a" (the task's goals), and
    // prompt files list in a different order per filesystem, so find t2's.
    let worker_prompt = env.prompt_with("Pons task t2 (a worker)");
    assert!(worker_prompt.contains("part a"), "{worker_prompt}");
    assert!(worker_prompt.contains("part of task t1"), "{worker_prompt}");

    // Workers can't have sub-tasks, create tasks or start agents.
    let e = env.err_as(None, &["task", "split", "t2", "-g", "deeper"]);
    assert!(e.contains("workers can't have sub-tasks"), "{e}");
    let e = env.err_as(Some("t2"), &["task", "new", "my own tree"]);
    assert!(e.contains("workers can't"), "{e}");
    let e = env.err_as(Some("t2"), &["task", "split", "t1", "-g", "more"]);
    assert!(e.contains("workers can't"), "{e}");
    let e = env.err_as(Some("t2"), &["agent", "start", "sneaky", "-t", "x"]);
    assert!(e.contains("workers can't start agents"), "{e}");

    // Both workers finish: the root is ready for its tester.
    let ready = env.wait_task("t1", "ready", |v| status(v) == ("ready", Some("tester")));
    assert_eq!(ready["next_step"], "tester", "{ready}");
    assert_eq!(ready["can_land"], true);
    assert!(
        ready["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["status"] == "done"),
        "{ready}"
    );

    // The tester runs on the combined lane, which has both workers' work.
    let stepped = env.json(&["task", "step", "t1"]);
    assert_eq!(stepped["lane"], "t1-combined", "{stepped}");
    assert_eq!(stepped["combined"], json!(["t2", "t3"]));
    // Started as the lane's next queued agent (#80), with its step role.
    assert_eq!(stepped["run"]["role"], "tester", "{stepped}");
    assert!(stepped["run"]["queue_id"].is_string(), "{stepped}");
    let lane = env.json(&["status", "t1-combined"]);
    let combined = PathBuf::from(lane["path"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(combined.join("t2.txt")).unwrap(),
        "from t2\n"
    );
    assert_eq!(
        std::fs::read_to_string(combined.join("t3.txt")).unwrap(),
        "from t3\n"
    );
    let tester = env.prompt_with("You are the tester");
    assert!(tester.contains("t2 WRITE part a"), "{tester}");

    let done = env.wait_task("t1", "done", |v| v["status"] == "done");
    assert_eq!(done["step_runs"][0]["role"], "tester", "{done}");

    // Land the task as one unit, through a change set.
    let landed = env.json(&["task", "land", "t1"]);
    assert_eq!(landed["landing"]["landed"], true, "{landed}");
    assert_eq!(landed["landing"]["members"][0]["lane"], "t1-combined");
    assert_eq!(landed["removed_lanes"], json!(["t2", "t3"]));
    assert_eq!(landed["task"]["status"], "landed");
    assert!(landed["task"]["set"].as_str().unwrap().starts_with("set-"));
    let log = env.json(&["log"]);
    assert_eq!(log[0]["lane"], "t1-combined", "{log}");
    let tree = env.json(&["task", "tree"]);
    assert_eq!(tree.as_array().unwrap().len(), 1);
    assert!(
        tree[0]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["status"] == "landed"),
        "{tree}"
    );
    let e = env.err_as(None, &["task", "land", "t1"]);
    assert!(e.contains("already landed"), "{e}");
}

#[test]
fn small_task_lands_its_lanes_together_without_steps() {
    let env = Env::new();
    env.json(&["task", "new", "Two small fixes"]);
    env.json(&[
        "task",
        "split",
        "t1",
        "-g",
        "WRITE fix one",
        "-g",
        "WRITE fix two",
    ]);
    env.wait_task("t1", "done", |v| v["status"] == "done");
    let landed = env.json(&["task", "land", "t1"]);
    assert_eq!(landed["landing"]["landed"], true, "{landed}");
    let lanes: Vec<&str> = landed["landing"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["lane"].as_str().unwrap())
        .collect();
    assert_eq!(lanes, ["t2", "t3"]);
    assert!(landed.get("removed_lanes").is_none(), "{landed}");
    assert_eq!(landed["task"]["status"], "landed");
}

#[test]
fn failed_workers_get_limited_fresh_attempts() {
    let env = Env::new();
    env.json(&["task", "new", "Risky change", "--max-attempts", "2"]);
    env.json(&["task", "split", "t1", "-g", "EXIT1 the hard part"]);
    let failed = env.wait_task("t2", "failed", |v| v["status"] == "failed");
    assert_eq!(failed["can_retry"], true, "{failed}");
    assert!(
        failed["reason"].as_str().unwrap().contains("exited with 1"),
        "{failed}"
    );
    let parent = env.json(&["task", "status", "t1"]);
    assert_eq!(parent["status"], "failed", "{parent}");
    assert!(
        parent["reason"]
            .as_str()
            .unwrap()
            .contains("pons task retry t2"),
        "{parent}"
    );
    let e = env.err_as(None, &["task", "land", "t1"]);
    assert!(e.contains("failed"), "{e}");

    // Attempt B: a fresh lane like the failed one, told what failed.
    let retried = env.json(&["task", "retry", "t2", "--reason", "the parser broke"]);
    assert_eq!(retried["run"]["lane"], "t2-b", "{retried}");
    assert_eq!(retried["previous_lane"], "t2");
    assert_eq!(retried["task"]["attempt"], 2);
    let prompt = env.prompt_with("attempt 2");
    assert!(
        prompt.contains("attempt 2") && prompt.contains("the parser broke"),
        "{prompt}"
    );
    // It fails again; that was the last attempt.
    let failed = env.wait_task("t2", "failed again", |v| {
        v["status"] == "failed" && v["attempt"] == 2
    });
    assert_eq!(failed["can_retry"], false, "{failed}");
    let e = env.err_as(None, &["task", "retry", "t2"]);
    assert!(e.contains("used all 2 attempts"), "{e}");

    // Forgetting the tree keeps the lanes.
    let removed = env.json(&["task", "rm", "t1"]);
    assert_eq!(removed["removed"], json!(["t1", "t2"]));
    let mut lanes: Vec<&str> = removed["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    lanes.sort();
    assert_eq!(lanes, ["t2", "t2-b"]);
    assert_eq!(env.json(&["task", "tree"]), json!([]));
    env.json(&["status", "t2-b"]);
}

#[test]
fn coordinators_start_only_workers_of_their_own_task() {
    let env = Env::new();
    env.json(&["task", "new", "Big project"]);
    env.json(&["task", "new", "Other project"]);
    let split = env.json(&[
        "task",
        "split",
        "t1",
        "--coordinator",
        "--step",
        "reviewer",
        "-g",
        "Coordinate the backend",
    ]);
    let coordinator = &split["task"]["tasks"][0];
    assert_eq!(coordinator["id"], "t3", "{split}");
    assert_eq!(coordinator["kind"], "coordinator");
    assert_eq!(coordinator["steps"], json!(["reviewer"]));
    let prompt = env.prompt_with("Coordinate the backend");
    assert!(prompt.contains("pons task split t3"), "{prompt}");

    // The coordinator (its tools run with $PONS_LANE=t3) splits its own
    // task into workers: layer 3.
    let workers = env.json_as(Some("t3"), &["task", "split", "t3", "-g", "WRITE endpoint"]);
    let worker = &workers["task"]["tasks"][0];
    assert_eq!(worker["id"], "t4", "{workers}");
    assert_eq!(worker["layer"], 3);
    assert_eq!(worker["kind"], "worker");

    // ...but no coordinators, nothing outside its task, no plain agents.
    let e = env.err_as(
        Some("t3"),
        &["task", "split", "t3", "--coordinator", "-g", "sub-lead"],
    );
    assert!(e.contains("only start workers"), "{e}");
    let e = env.err_as(Some("t3"), &["task", "split", "t2", "-g", "elsewhere"]);
    assert!(e.contains("only split its own task"), "{e}");
    let e = env.err_as(Some("t3"), &["task", "new", "a new root"]);
    assert!(e.contains("can't create root tasks"), "{e}");
    let e = env.err_as(Some("t3"), &["agent", "start", "side", "-t", "x"]);
    assert!(e.contains("pons task split t3"), "{e}");
    // Depth: a coordinator only under a root; a layer-3 worker is a leaf.
    let e = env.err_as(None, &["task", "split", "t3", "--coordinator", "-g", "x"]);
    assert!(e.contains("only a root task can have coordinators"), "{e}");
    let e = env.err_as(None, &["task", "split", "t4", "-g", "x"]);
    assert!(e.contains("workers can't have sub-tasks"), "{e}");
    // A lane agent outside any task can't create tasks either.
    let e = env.err_as(Some("random-lane"), &["task", "new", "x"]);
    assert!(e.contains("lane agents can't"), "{e}");

    // The worker finishes: the coordinator's task is ready for its reviewer
    // and the root waits on it.
    env.wait_task("t3", "ready", |v| status(v) == ("ready", Some("reviewer")));
    let root = env.json(&["task", "status", "t1"]);
    assert_eq!(status(&root), ("running", Some("subtasks")), "{root}");
    let text = env.ok(&["task", "tree"]);
    assert!(text.contains("t3 coordinator"), "{text}");
    assert!(text.contains("    t4 worker"), "{text}");
}

/// #82's guardrails: the attempt cap comes from the agent settings, soft
/// caps warn in the result but never refuse, and workers can't spawn.
#[test]
fn guardrails_attempt_cap_soft_cap_and_workers() {
    let env = Env::new();
    env.ok(&["agent", "config", "set", "max_attempts", "1"]);
    let e = env.err_as(None, &["agent", "config", "set", "max_attempts", "x"]);
    assert!(e.contains("whole number"), "{e}");

    // Attempt cap from the settings: one attempt, no retry.
    let root = env.json(&["task", "new", "Risky change"]);
    assert_eq!(root["max_attempts"], 1, "{root}");
    env.json(&["task", "split", "t1", "-g", "EXIT1 the hard part"]);
    let failed = env.wait_task("t2", "failed", |v| v["status"] == "failed");
    assert_eq!(failed["can_retry"], false, "{failed}");
    let e = env.err_as(None, &["task", "retry", "t2"]);
    assert!(e.contains("used all 1 attempts"), "{e}");
    assert!(e.contains("max_attempts"), "{e}");
    // A tree can still ask for more (the person's word wins).
    let more = env.json(&["task", "new", "Another try", "--max-attempts", "3"]);
    assert_eq!(more["max_attempts"], 3, "{more}");

    // Workers can't spawn: no agents, no sub-tasks (t2 is a worker lane).
    let e = env.err_as(Some("t2"), &["agent", "start", "side", "-t", "x"]);
    assert!(e.contains("workers can't start agents"), "{e}");
    let e = env.err_as(Some("t2"), &["task", "split", "t1", "-g", "x"]);
    assert!(e.contains("workers can't"), "{e}");

    // The settings' soft cap: with one agent running and a cap of 1, the
    // next start warns in the result and still happens.
    env.ok(&["agent", "config", "set", "soft_cap", "1"]);
    let first = env.json(&[
        "task",
        "split",
        "t3",
        "-g",
        "SLEEP slow part",
        "--effort",
        "low",
    ]);
    assert_eq!(first["runs"][0]["effort"], "low", "{first}");
    let second = env.json(&["task", "split", "t3", "-g", "quick part"]);
    assert_eq!(second["runs"].as_array().unwrap().len(), 1, "{second}");
    let warnings = second["warnings"].to_string();
    assert!(warnings.contains("soft cap 1"), "{second}");
    // A tree's own cap warns the same way.
    let capped = env.json(&["task", "new", "Wide change", "--max-agents", "1"]);
    let id = capped["id"].as_str().unwrap().to_owned();
    let wide = env.json(&["task", "split", &id, "-g", "part a", "-g", "part b"]);
    assert_eq!(wide["runs"].as_array().unwrap().len(), 2, "{wide}");
    assert!(
        wide["warnings"]
            .to_string()
            .contains("past the soft cap of 1"),
        "{wide}"
    );
}

struct Mcp {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(env: &Env, lane: Option<&str>) -> (std::process::Child, Mcp) {
        let mut cmd = env.command();
        if let Some(lane) = lane {
            cmd.env("PONS_LANE", lane);
        }
        let mut child = cmd
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start pons mcp");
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
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        (child, mcp)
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
                assert!(message.get("error").is_none(), "{method} failed: {message}");
                return message["result"].clone();
            }
        }
    }

    fn call(&mut self, name: &str, arguments: Value) -> (bool, String) {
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

    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let (is_error, text) = self.call(name, arguments);
        assert!(!is_error, "{name}: {text}");
        serde_json::from_str(&text).unwrap()
    }
}

#[test]
fn tasks_over_mcp() {
    let env = Env::new();
    let (mut child, mut mcp) = Mcp::start(&env, None);
    let root = mcp.ok(
        "pons_task_new",
        json!({ "goal": "Ship it", "steps": ["tester", "reviewer"] }),
    );
    assert_eq!(root["id"], "t1", "{root}");
    assert_eq!(root["steps"], json!(["tester", "reviewer"]));
    let split = mcp.ok(
        "pons_task_split",
        json!({ "task": "t1", "tasks": [{ "goal": "WRITE one" }, { "goal": "WRITE two", "lane": "second" }] }),
    );
    assert_eq!(split["task"]["tasks"][1]["lane"], "second", "{split}");
    let (is_error, text) = mcp.call(
        "pons_task_split",
        json!({ "task": "t2", "tasks": [{ "goal": "deeper" }] }),
    );
    assert!(
        is_error && text.contains("workers can't have sub-tasks"),
        "{text}"
    );
    let mut tree = Value::Null;
    for _ in 0..1200 {
        tree = mcp.ok("pons_tasks", json!({}));
        if tree[0]["status"] == "ready" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(tree[0]["next_step"], "tester", "{tree}");
    let status = mcp.ok("pons_task_status", json!({ "task": "t1" }));
    assert_eq!(status["tasks"].as_array().unwrap().len(), 2);
    // Mark the task done by hand (e.g. the chat skips the steps).
    let marked = mcp.ok(
        "pons_task_step",
        json!({ "task": "t1", "mark": "done", "note": "trivial" }),
    );
    assert_eq!(marked["task"]["status"], "done", "{marked}");
    assert_eq!(marked["task"]["mark"]["reason"], "trivial");
    let removed = mcp.ok("pons_task_remove", json!({ "task": "t1" }));
    assert_eq!(removed["removed"], json!(["t1", "t2", "t3"]));
    drop(mcp);
    let _ = child.kill();

    // A worker's MCP server (its $PONS_LANE) can't create tasks or agents.
    env.json(&["task", "new", "Again"]);
    env.json(&["task", "split", "t4", "-g", "WRITE w"]);
    let (mut child, mut mcp) = Mcp::start(&env, Some("t5"));
    let (is_error, text) = mcp.call("pons_task_new", json!({ "goal": "mine" }));
    assert!(is_error && text.contains("workers can't"), "{text}");
    let (is_error, text) = mcp.call(
        "pons_agent_start",
        json!({ "lane": "x", "task": "do things" }),
    );
    assert!(
        is_error && text.contains("workers can't start agents"),
        "{text}"
    );
    let (is_error, text) = mcp.call("pons_task_land", json!({ "task": "t4" }));
    assert!(is_error && text.contains("workers can't"), "{text}");
    // Reads are fine.
    mcp.ok("pons_task_status", json!({ "task": "t4" }));
    drop(mcp);
    let _ = child.kill();
}

#[test]
fn long_goals_become_short_lane_intents() {
    let env = Env::new();
    env.json(&["task", "new", "Build the feature"]);
    let goal = "Add the first part. Keep this detail:\n- all of it";
    env.json(&["task", "split", "t1", "-g", goal]);
    // The lane gets the first sentence; the worker still gets the goal.
    let lane = env.json(&["status", "t2"]);
    assert_eq!(lane["intent"], "Add the first part.", "{lane}");
    env.prompt_with(goal);
    env.wait_task("t2", "done", |v| v["status"] == "done");
}
