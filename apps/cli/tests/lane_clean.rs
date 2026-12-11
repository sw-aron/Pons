//! `pons lane clean`, cleanup after landing and `pons lane-cleanup`, end
//! to end with the real binary and a fake `claude` that keeps running
//! until told to stop.

// Drives a `sh` fake agent, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

/// Stand-in for Claude Code: waits while `$FAKE_HOLD` exists, then
/// reports success.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
while [ -n "$FAKE_HOLD" ] && [ -e "$FAKE_HOLD" ]; do sleep 0.1; done
echo '{"type":"system","subtype":"init","model":"claude-test"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

struct Env {
    /// Stops what still runs from the temp dir (#249), before it goes.
    _reaper: pons_testkit::Reaper,
    _tmp: tempfile::TempDir,
    root: PathBuf,
    lanes: PathBuf,
    socket: PathBuf,
    home: PathBuf,
    hold: PathBuf,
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
        std::fs::write(root.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            lanes: tmp.path().join("lanes"),
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            hold: tmp.path().join("hold"),
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn run(&self, args: &[&str]) -> Output {
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_HOLD", &self.hold)
            .env_remove("PONS_THREAD")
            .output()
            .unwrap()
    }

    /// [`Env::run`] as if inside an agent run or chat (`var`=`value`).
    fn run_in(&self, args: &[&str], var: &str, value: &str) -> Output {
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env(var, value)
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

    /// Give a lane a build's worth of output.
    fn build(&self, name: &str) {
        let lane = self.lane(name);
        std::fs::create_dir_all(lane.join("target/debug")).unwrap();
        std::fs::write(lane.join("target/debug/app"), "x".repeat(2000)).unwrap();
        std::fs::create_dir_all(lane.join("web/node_modules/dep")).unwrap();
        std::fs::write(lane.join("web/node_modules/dep/index.js"), "dep\n").unwrap();
        std::fs::write(lane.join("web/node_modules/dep/package.json"), "{}\n").unwrap();
        // Not the build's: someone's notes in target/.
        std::fs::write(lane.join("target/notes.md"), "keep me\n").unwrap();
    }

    fn wait_until_stopped(&self, lane: &str) {
        for _ in 0..200 {
            let runs = self.json(&["agent", "list"]);
            let running = runs
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["lane"] == lane && r["running"] == true);
            if !running {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("agent in {lane} never finished");
    }
}

fn lane_result<'a>(report: &'a Value, lane: &str) -> &'a Value {
    report["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lane"] == lane)
        .unwrap_or_else(|| panic!("{lane} not in {report}"))
}

#[test]
fn landing_cleans_the_lane_and_busy_or_unlanded_lanes_are_left_alone() {
    let env = Env::new();

    // A lane that lands loses its build output (without the daemon, the
    // land waits for it); its private notes stay.
    env.ok(&["lane", "new", "done", "-i", "a change"]);
    env.build("done");
    std::fs::write(env.lane("done").join(".pons-private/report.md"), "mine\n").unwrap();
    std::fs::write(env.lane("done").join("README.md"), "# changed\n").unwrap();
    env.ok(&["land", "done"]);
    assert!(!env.lane("done").join("target/debug").exists());
    assert!(!env.lane("done").join("web/node_modules/dep").exists());
    assert_eq!(
        std::fs::read_to_string(env.lane("done").join("target/notes.md")).unwrap(),
        "keep me\n",
        "a stray file in target/ survives"
    );
    assert!(env.lane("done").join(".pons-private/report.md").exists());
    assert!(!env.lanes.join(".pons-trash").exists(), "trash emptied");

    // Unlanded work: by name it's refused, and --finished doesn't count it.
    env.ok(&["lane", "new", "wip", "-i", "work in progress"]);
    env.build("wip");
    std::fs::write(env.lane("wip").join("new.txt"), "unlanded\n").unwrap();
    let report = env.json(&["lane", "clean", "wip"]);
    let wip = lane_result(&report, "wip");
    assert_eq!(wip["status"], "skipped");
    assert!(
        wip["reason"].as_str().unwrap().contains("unlanded"),
        "{wip}"
    );
    let report = env.json(&["lane", "clean", "--finished"]);
    let listed: Vec<&str> = report["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["lane"].as_str().unwrap())
        .collect();
    assert_eq!(listed, vec!["done"], "only landed lanes count: {report}");
    assert_eq!(lane_result(&report, "done")["status"], "nothing");
    assert!(env.lane("wip").join("target/debug/app").exists());

    // A running agent: left alone until it's done.
    std::fs::write(&env.hold, "").unwrap();
    env.json(&["agent", "start", "busy", "-t", "take your time"]);
    env.build("busy");
    let report = env.json(&["lane", "clean", "busy"]);
    let busy = lane_result(&report, "busy");
    assert_eq!(busy["status"], "skipped", "{busy}");
    assert_eq!(busy["reason"], "an agent is running in it");
    assert!(env.lane("busy").join("target/debug/app").exists());

    std::fs::remove_file(&env.hold).unwrap();
    env.wait_until_stopped("busy");
    // The dry run shows what would go and how much, and deletes nothing.
    let report = env.json(&["lane", "clean", "busy", "--dry-run"]);
    let busy = lane_result(&report, "busy");
    assert_eq!(busy["status"], "would_clean", "{busy}");
    let items: Vec<&str> = busy["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["path"].as_str().unwrap())
        .collect();
    assert!(
        items.contains(&"target/debug") && items.contains(&"web/node_modules/dep"),
        "{items:?}"
    );
    assert!(busy["bytes"].as_u64().unwrap() >= 2000, "{busy}");
    assert!(env.lane("busy").join("target/debug").exists());
    let text = env.ok(&["lane", "clean", "busy", "--dry-run"]);
    assert!(text.contains("busy: would delete"), "{text}");

    let report = env.json(&["lane", "clean", "busy"]);
    assert_eq!(lane_result(&report, "busy")["status"], "cleaned");
    assert!(!env.lane("busy").join("target/debug").exists());
    assert!(env.lane("busy").join("target/notes.md").exists());
    assert!(env.lane("busy").join("README.md").exists());
}

#[test]
fn cleanup_settings_turn_it_off_and_change_the_list() {
    let env = Env::new();
    let shown = env.json(&["lane-cleanup"]);
    assert_eq!(shown["auto"], true);
    assert_eq!(shown["default"], true);
    assert!(shown["archive"].as_str().unwrap().contains("private"));

    let off = env.json(&["lane-cleanup", "off", "--paths", "target/debug"]);
    assert_eq!(off["auto"], false);
    assert_eq!(off["paths"], serde_json::json!(["target/debug"]));
    // A whole folder is refused.
    assert!(
        !env.run(&["lane-cleanup", "--paths", "target"])
            .status
            .success()
    );
    // Off: landing leaves the build output; by hand, only the listed folders go.
    env.ok(&["lane", "new", "kept", "-i", "a change"]);
    env.build("kept");
    std::fs::write(env.lane("kept").join("README.md"), "# changed\n").unwrap();
    env.ok(&["land", "kept"]);
    assert!(env.lane("kept").join("target/debug").exists());
    let report = env.json(&["lane", "clean", "--finished"]);
    assert_eq!(lane_result(&report, "kept")["status"], "cleaned");
    assert!(!env.lane("kept").join("target/debug").exists());
    assert!(env.lane("kept").join("target/notes.md").exists());
    assert!(env.lane("kept").join("web/node_modules/dep").exists());

    let reset = env.json(&["lane-cleanup", "on", "--reset"]);
    assert_eq!(reset["default"], true);
    assert_eq!(reset["auto"], true);
}

/// Which build output is cleaned is the owner's: the main chat and agents
/// can look but not change it, through the CLI as through MCP, and a
/// refused change leaves the settings as they were.
#[test]
fn runs_cannot_change_cleanup_settings() {
    let env = Env::new();
    for (var, value) in [
        ("PONS_LANE", "some-lane"),
        ("PONS_ACTOR", "agent:claude"),
        ("PONS_CHAT", "1"),
    ] {
        for change in [
            vec!["lane-cleanup", "off"],
            vec!["lane-cleanup", "--paths", "target/debug"],
            vec!["lane-cleanup", "--reset"],
        ] {
            let out = env.run_in(&change, var, value);
            assert!(!out.status.success(), "{var}: {change:?} went through");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("owner's"), "{var}: {err}");
        }
        let shown = env.run_in(&["--json", "lane-cleanup"], var, value);
        assert!(shown.status.success(), "{var}: showing is fine");
    }
    let shown = env.json(&["lane-cleanup"]);
    assert_eq!(shown["auto"], true, "{shown}");
    assert_eq!(shown["default"], true, "{shown}");
}

/// Something holding the lane (an agent or preview starting) when the
/// cleanup comes to move things: it leaves the lane alone.
#[test]
fn a_lane_being_started_in_is_left_alone() {
    let env = Env::new();
    env.ok(&["lane", "new", "held", "-i", "a change"]);
    std::fs::write(env.lane("held").join("README.md"), "# changed\n").unwrap();
    env.ok(&["lane-cleanup", "off"]);
    env.ok(&["land", "held"]);
    env.build("held");
    // What starting an agent does, from another process.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open({
            let dir = env.root.join(".pons/locks");
            std::fs::create_dir_all(&dir).unwrap();
            dir.join("held.lock")
        })
        .unwrap();
    lock.lock_shared().unwrap();
    let out = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .args(["--json", "lane", "clean", "held"])
        .current_dir(&env.root)
        .env("PONS_DAEMON", "off")
        .env("PONS_SOCKET", &env.socket)
        .env("PONS_HOME", &env.home)
        .env("PATH", &env.path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let held = lane_result(&report, "held");
    assert_eq!(held["status"], "skipped", "{held}");
    assert_eq!(held["reason"], "something is changing it or starting in it");
    assert!(env.lane("held").join("target/debug/app").exists());
    drop(lock);
    let report = env.json(&["lane", "clean", "held"]);
    assert_eq!(
        lane_result(&report, "held")["status"],
        "cleaned",
        "{report}"
    );
    assert!(!env.lane("held").join("target/debug").exists());
}
