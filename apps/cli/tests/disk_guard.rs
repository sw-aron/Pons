//! `pons disk-guard`, and agent starts below its action line, end to end
//! with the real binary, a scratch home, a fake `claude` and a fake disk
//! (`$PONS_DISK_FAKE`): never the real disk's state or the owner's lanes.

// Drives a `sh` fake agent, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const G: u64 = 1_000_000_000;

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

/// Stand-in for Claude Code: reports success at once.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
echo '{"type":"system","subtype":"init","model":"claude-test"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    lanes: PathBuf,
    socket: PathBuf,
    home: PathBuf,
    fake: PathBuf,
    path: String,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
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
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            lanes: tmp.path().join("lanes"),
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            fake: tmp.path().join("disk.json"),
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            _tmp: tmp,
        };
        env.disk(1000 * G, 500 * G);
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    /// One fake volume holding everything: `free` once every lane's
    /// `target/` is gone, less a gigabyte per kilobyte in them now.
    fn disk(&self, total: u64, free: u64) {
        let count: Vec<PathBuf> = ["done", "wip", "work", "after"]
            .iter()
            .map(|l| self.lanes.join(l).join("target"))
            .collect();
        let fake = json!({ "volumes": [
            { "prefix": "", "total": total, "free": free, "count": count, "scale": 1_000_000 }
        ]});
        std::fs::write(&self.fake, fake.to_string()).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PONS_DISK_FAKE", &self.fake)
            .env("PATH", &self.path)
            .env_remove("PONS_THREAD");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// [`Env::run`] as if inside an agent's run.
    fn run_in_lane(&self, args: &[&str]) -> Output {
        self.command(args)
            .env("PONS_LANE", "work")
            .output()
            .unwrap()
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

    fn lane(&self, name: &str) -> PathBuf {
        self.lanes.join(name)
    }

    /// `kb` kilobytes of build output in a lane (a gigabyte each on the
    /// fake disk).
    fn build(&self, name: &str, kb: usize) {
        let out = self.lane(name).join("target/debug");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("app"), vec![b'x'; kb * 1000]).unwrap();
    }

    /// A landed lane `name` with `kb` of build output built after landing.
    fn landed(&self, name: &str, kb: usize) {
        self.ok(&["lane", "new", name, "-i", "a change"]);
        std::fs::write(self.lane(name).join(format!("{name}.txt")), "work\n").unwrap();
        self.ok(&["land", name]);
        self.build(name, kb);
    }

    /// Call one MCP tool through `pons mcp`, as if inside an agent's run
    /// when `in_run`.
    fn mcp(&self, tool: &str, args: Value, in_run: bool) -> (bool, String) {
        let mut cmd = self.command(&["mcp"]);
        if in_run {
            cmd.env("PONS_LANE", "work");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start pons mcp");
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut send = |m: Value| {
            writeln!(stdin, "{m}").unwrap();
            stdin.flush().unwrap();
        };
        let mut wait_for = |id: u64| loop {
            let mut line = String::new();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "pons mcp exited");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message;
            }
        };
        send(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "pons-test", "version": "0" } } }),
        );
        wait_for(1);
        send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": tool, "arguments": args } }));
        let reply = wait_for(2);
        let _ = child.kill();
        let _ = child.wait();
        let result = &reply["result"];
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Below the warning line: `pons disk-guard` (and its MCP tool, which a
/// run may use) shows the level and what finished lanes would free, and
/// nothing is deleted by looking.
#[test]
fn show_reports_free_space_and_what_is_reclaimable() {
    let env = Env::new();
    env.landed("done", 5);
    // 1000 GB volume; 25 GB free less 5 GB of build output: 20 GB.
    env.disk(1000 * G, 25 * G);
    let report = env.json(&["disk-guard", "show"]);
    assert_eq!(report["level"], "warn", "{report:#}");
    assert_eq!(report["starts_refused"], false);
    let volume = &report["volumes"][0];
    assert_eq!(volume["free"], 20 * G);
    assert_eq!(volume["warn_below"], 30 * G);
    assert_eq!(volume["act_below"], 15 * G);
    assert_eq!(volume["reclaimable"], 5000);
    assert_eq!(volume["reclaimable_lanes"], 1);
    assert!(
        report["message"].as_str().unwrap().contains("would free"),
        "{report:#}"
    );
    let kinds: Vec<&str> = volume["places"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"lanes")
            && kinds.contains(&"repo_lanes")
            && kinds.contains(&"main_checkout"),
        "{kinds:?}"
    );
    assert!(env.lane("done").join("target/debug/app").exists());

    let (err, text) = env.mcp("pons_disk_guard", json!({}), true);
    assert!(!err, "{text}");
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["level"], "warn");

    // Plain text names the thresholds.
    let text = env.ok(&["disk-guard", "show"]);
    assert!(
        text.contains("15% or 30 GB, whichever is smaller"),
        "{text}"
    );
}

/// Below the action line, an agent start cleans finished lanes first; when
/// that's enough, the agent starts. When it isn't, the start is refused
/// with what to do, an agent can't override, and the owner can.
#[test]
fn agent_starts_below_the_action_line() {
    let env = Env::new();
    env.landed("done", 10);
    // 18 GB free once build output is gone; 8 GB now (below 15 GB).
    env.disk(1000 * G, 18 * G);
    let run = env.json(&["agent", "start", "work", "-t", "do something"]);
    assert_eq!(run["lane"], "work", "{run:#}");
    assert!(
        !env.lane("done").join("target/debug").exists(),
        "the finished lane was cleaned first"
    );
    // 18 GB is above the action line but below the warning line: the
    // start says so.
    let warnings = run["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("Free space is low")),
        "{run:#}"
    );

    // Nothing left to clean and 5 GB free: refused, saying what to do.
    env.disk(1000 * G, 5 * G);
    let out = env.run(&["agent", "start", "after", "-t", "more"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("critically low") && err.contains("pons disk-guard override"),
        "{err}"
    );
    assert!(err.contains("Cleaning finished lanes freed"), "{err}");
    assert!(!env.lane("after").exists(), "no lane made for it");

    // The guard says so too, and remembers it told the owner.
    let report = env.json(&["disk-guard", "show"]);
    assert_eq!(report["starts_refused"], true, "{report:#}");
    let state: Value =
        serde_json::from_slice(&std::fs::read(env.home.join("disk-guard.json")).unwrap()).unwrap();
    let titles: Vec<&str> = state["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["title"].as_str().unwrap())
        .collect();
    assert!(
        titles.iter().any(|t| t.contains("agent starts are paused")),
        "{titles:?}"
    );

    // An agent can't let itself through.
    let out = env.run_in_lane(&["disk-guard", "override"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("the owner's"), "{}", stderr(&out));
    let (err, text) = env.mcp(
        "pons_disk_guard_set",
        json!({ "allow_starts_minutes": 30 }),
        true,
    );
    assert!(
        err && (text.contains("isn't available") || text.contains("the owner's")),
        "{text}"
    );

    // The owner can, for a while.
    let report = env.json(&["disk-guard", "override", "--minutes", "30"]);
    assert_eq!(report["starts_overridden"], true, "{report:#}");
    let run = env.json(&["agent", "start", "after", "-t", "more"]);
    assert_eq!(run["lane"], "after");
    assert!(
        run["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("override")),
        "{run:#}"
    );
    let report = env.json(&["disk-guard", "override", "--end"]);
    assert_eq!(report["starts_refused"], true);
}

/// A queued agent that starts at once (an idle lane) carries the disk
/// warning, as a direct start does.
#[test]
fn a_queued_start_keeps_the_disk_warning() {
    let env = Env::new();
    // An existing, idle lane: the queue starts the agent itself.
    env.ok(&["lane", "new", "work", "-i", "a change"]);
    // 20 GB free: below the warning line, above the action line.
    env.disk(1000 * G, 20 * G);
    let started = env.json(&["agent", "start", "work", "--queue", "-t", "do something"]);
    let run = &started["run"];
    assert_eq!(run["lane"], "work", "{started:#}");
    assert!(
        run["warnings"].as_array().is_some_and(|w| w
            .iter()
            .any(|w| w.as_str().unwrap().contains("Free space is low"))),
        "{started:#}"
    );
}

/// Changing the guard is the owner's, and nonsense is refused; off, it
/// refuses nothing.
#[test]
fn settings_are_the_owners_and_checked() {
    let env = Env::new();
    let out = env.run_in_lane(&["disk-guard", "set", "--warn-gb", "50"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("the owner's"), "{}", stderr(&out));

    let out = env.run(&["disk-guard", "set", "--act-gb", "40"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("act_gb"), "{}", stderr(&out));

    // Leaving out the action line's percentage would put it above the
    // warning line on a small volume: refused, saying what to do.
    let out = env.run(&["disk-guard", "set", "--act-percent", "0"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("act_percent is off") && err.contains("before the warning"),
        "{err}"
    );
    // Turning acting off entirely is still allowed.
    let report = env.json(&["disk-guard", "set", "--act-percent", "0", "--act-gb", "0"]);
    assert_eq!(report["settings"]["act_gb"], 0.0, "{report:#}");
    env.ok(&["disk-guard", "set", "--reset"]);

    let report = env.json(&["disk-guard", "set", "--warn-gb", "50", "--act-percent", "5"]);
    assert_eq!(report["settings"]["warn_gb"], 50.0);
    assert_eq!(report["settings"]["act_percent"], 5.0);

    env.disk(1000 * G, 2 * G);
    let report = env.json(&["disk-guard", "set", "off"]);
    assert_eq!(report["starts_refused"], false, "{report:#}");
    let run = env.json(&["agent", "start", "work", "-t", "do something"]);
    assert_eq!(run["lane"], "work");

    let report = env.json(&["disk-guard", "set", "--reset"]);
    assert_eq!(report["settings"]["enabled"], true);
    assert_eq!(report["settings"]["warn_gb"], 30.0);
    assert_eq!(report["starts_refused"], true);
}

/// `pons disk-guard clean` below the warning line: finished lanes go,
/// oldest first, until it's back above; unlanded work stays.
#[test]
fn clean_now_frees_finished_lanes_until_above_the_warning_line() {
    let env = Env::new();
    env.landed("done", 8);
    env.ok(&["lane", "new", "wip", "-i", "unlanded"]);
    std::fs::write(env.lane("wip").join("new.txt"), "unlanded\n").unwrap();
    env.build("wip", 2);
    // 39 GB free less 10 GB of build output: 29 GB, just below the
    // warning line (30 GB) and above the action line.
    env.disk(1000 * G, 39 * G);
    let report = env.json(&["disk-guard", "clean"]);
    let cleanup = &report["cleanups"][0];
    let lanes: Vec<&str> = cleanup["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["lane"].as_str().unwrap())
        .collect();
    assert_eq!(lanes, ["done"], "{report:#}");
    assert_eq!(report["level"], "ok");
    assert!(!env.lane("done").join("target/debug").exists());
    assert!(env.lane("wip").join("target/debug/app").exists());
    // The last cleanup is kept for the next look.
    let report = env.json(&["disk-guard", "show"]);
    assert_eq!(report["last_cleanup"]["lanes"][0]["lane"], "done");
}
