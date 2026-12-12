//! `pons storage` (lane storage, stage 3), end to end with the real binary
//! in a scratch home: each lane's source, build output and private notes,
//! its status and what cleanup would free, the trash and the archive. A
//! fake `claude` that keeps running until told to stop makes a lane busy.

// Drives a `sh` fake agent, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// A scratch home for git and the `pons` under test: its own global
/// config, and no system one, so the developer's identity, signing, hooks
/// and templates never apply.
fn git_home(tmp: &Path) -> PathBuf {
    let home = tmp.join("git-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        "[user]\n\tname = Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n",
    )
    .unwrap();
    home
}

fn git(home: &Path, dir: &Path, args: &[&str]) {
    let out = pons_testkit::command("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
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
    git_home: PathBuf,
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
        let git_home = git_home(tmp.path());
        git(&git_home, &root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&git_home, &root, &["add", "."]);
        git(&git_home, &root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            lanes: tmp.path().join("lanes"),
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            hold: tmp.path().join("hold"),
            git_home,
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
            .env("HOME", &self.git_home)
            .env("XDG_CONFIG_HOME", self.git_home.join(".config"))
            .env("GIT_CONFIG_GLOBAL", self.git_home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("PONS_THREAD")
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

    /// A build's worth of output (1 MB) and someone's notes beside it.
    fn build(&self, name: &str) {
        let lane = self.lane(name);
        std::fs::create_dir_all(lane.join("target/debug")).unwrap();
        std::fs::write(lane.join("target/debug/app"), vec![7u8; 1_000_000]).unwrap();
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

fn lane<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lane"] == name)
        .unwrap_or_else(|| panic!("{name} not in {report}"))
}

fn bytes(v: &Value) -> u64 {
    v["bytes"]
        .as_u64()
        .unwrap_or_else(|| panic!("no bytes in {v}"))
}

#[test]
fn storage_splits_each_lane_and_says_what_cleanup_would_free() {
    let env = Env::new();
    // Keep build output after landing, so there's some to report.
    env.ok(&["lane-cleanup", "off"]);

    // Nothing measured yet: an answer at once, with the lanes listed.
    env.ok(&["lane", "new", "done", "-i", "a change"]);
    let first = env.json(&["storage"]);
    assert!(first["measured_at"].is_null(), "{first}");
    assert!(lane(&first, "done")["sizes"].is_null(), "{first}");

    env.build("done");
    std::fs::write(
        env.lane("done").join(".pons-private/report.md"),
        vec![b'n'; 50_000],
    )
    .unwrap();
    std::fs::write(env.lane("done").join("README.md"), "# changed\n").unwrap();
    env.ok(&["land", "done"]);

    env.ok(&["lane", "new", "wip", "-i", "work in progress"]);
    env.build("wip");
    std::fs::write(env.lane("wip").join("new.txt"), "unlanded\n").unwrap();

    let report = env.json(&["storage", "--refresh"]);
    assert!(report["measured_at"].as_i64().unwrap() > 0, "{report}");
    assert_eq!(report["measuring"], false);

    let done = lane(&report, "done");
    assert_eq!(done["status"], "landed", "{done}");
    assert!(
        done["busy"].is_null() && done["blocked"].is_null(),
        "{done}"
    );
    let sizes = &done["sizes"];
    // target/debug is build output; target/notes.md isn't (stage 1's rules).
    assert!(bytes(&sizes["build"]) >= 1_000_000, "{sizes}");
    assert!(bytes(&sizes["build"]) < 1_200_000, "{sizes}");
    assert!(bytes(&sizes["private"]) >= 50_000, "{sizes}");
    assert!(bytes(&sizes["private"]) < 1_000_000, "{sizes}");
    assert!(bytes(&sizes["source"]) > 0, "{sizes}");
    assert_eq!(done["would_free"], sizes["build"], "{done}");
    assert!(done["last_activity"].as_i64().unwrap() > 0);

    // Unlanded: measured, but nothing to free from here.
    let wip = lane(&report, "wip");
    assert_eq!(wip["status"], "open", "{wip}");
    assert_eq!(wip["blocked"], "it hasn't landed");
    assert!(wip["would_free"].is_null(), "{wip}");
    assert!(bytes(&wip["sizes"]["build"]) >= 1_000_000, "{wip}");

    assert_eq!(report["reclaimable"], done["would_free"], "{report}");
    assert!(bytes(&report["total"]) >= 2_000_000, "{report}");
    assert!(report["trash"].is_null(), "no trash yet: {report}");
    assert!(
        report["archive_path"]
            .as_str()
            .unwrap()
            .starts_with(env.home.join("private").to_str().unwrap()),
        "{report}"
    );
    assert_eq!(report["auto_clean"], false);

    // The cache answers again at once, and the text says it plainly.
    let again = env.json(&["storage"]);
    assert_eq!(again["measured_at"], report["measured_at"]);
    assert_eq!(lane(&again, "done")["sizes"], *sizes);
    let text = env.ok(&["storage"]);
    assert!(text.contains("done (landed)"), "{text}");
    assert!(text.contains("wip (open)"), "{text}");
    assert!(text.contains("cleaning frees"), "{text}");

    // Cleaning goes through stage 1, and the next measurement shows it.
    let cleaned = env.json(&["lane", "clean", "done"]);
    assert_eq!(cleaned["lanes"][0]["status"], "cleaned", "{cleaned}");
    let after = env.json(&["storage", "--refresh"]);
    let done = lane(&after, "done");
    assert!(bytes(&done["sizes"]["build"]) < 100_000, "{done}");
    assert!(env.lane("done").join("target/notes.md").exists());

    // Removing archives the private notes; the lane leaves the report.
    env.ok(&["lane", "rm", "done"]);
    let after = env.json(&["storage", "--refresh"]);
    assert!(
        after["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["lane"] != "done"),
        "{after}"
    );
    assert!(bytes(&after["archive"]) >= 50_000, "{after}");
    assert!(bytes(&after["archive_all"]) >= bytes(&after["archive"]));
}

#[test]
fn a_busy_lane_is_blocked_until_its_agent_is_done() {
    let env = Env::new();
    env.ok(&["lane-cleanup", "off"]);
    std::fs::write(&env.hold, "").unwrap();
    env.json(&["agent", "start", "busy", "-t", "take your time"]);
    env.build("busy");
    let report = env.json(&["storage", "--refresh"]);
    let busy = lane(&report, "busy");
    assert_eq!(busy["busy"], "an agent is running in it", "{busy}");
    assert!(busy["would_free"].is_null(), "{busy}");
    assert!(busy["blocked"].is_string(), "{busy}");

    std::fs::remove_file(&env.hold).unwrap();
    env.wait_until_stopped("busy");
    let report = env.json(&["storage"]);
    assert!(lane(&report, "busy")["busy"].is_null(), "{report}");
}

/// Sizes never come from following a link out of the lane, and a lane
/// folder that isn't a real folder in the lanes folder isn't walked.
#[test]
fn links_out_of_a_lane_are_not_counted() {
    let env = Env::new();
    env.ok(&["lane", "new", "linky", "-i", "links"]);
    let outside = env.root.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("huge"), vec![1u8; 3_000_000]).unwrap();
    std::os::unix::fs::symlink(&outside, env.lane("linky").join("elsewhere")).unwrap();
    let report = env.json(&["storage", "--refresh"]);
    let total = &lane(&report, "linky")["sizes"];
    let all = bytes(&total["source"]) + bytes(&total["build"]) + bytes(&total["private"]);
    assert!(all < 3_000_000, "{total}");
}

/// The storage view checks a lane before asking, but removing it as
/// finished checks again when it removes: a lane that gained work after
/// that check stays, whatever the check said; so does a landed lane with
/// an agent still running in it (an agent that landed its own lane). A
/// start racing the removal itself is covered in `pons_api::lane_clean`.
#[test]
fn removing_a_finished_lane_refuses_one_that_changed_since_the_check() {
    let env = Env::new();
    env.ok(&["lane-cleanup", "off"]);
    env.ok(&["lane", "new", "edited", "-i", "a change"]);
    std::fs::write(env.lane("edited").join("edited.txt"), "work\n").unwrap();
    env.ok(&["land", "edited"]);
    // The check the page makes before its confirmation: finished.
    let report = env.json(&["storage", "--refresh"]);
    let l = lane(&report, "edited");
    assert_eq!(l["status"], "landed", "{l}");
    assert!(l["busy"].is_null() && l["blocked"].is_null(), "{l}");
    // While the owner reads the confirmation: new work.
    std::fs::write(env.lane("edited").join("more.txt"), "unlanded\n").unwrap();
    let out = env.run(&["lane", "rm", "--if-finished", "edited"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unlanded"), "{err}");
    assert!(env.lane("edited").join("more.txt").exists());

    // An agent at work in a lane that landed meanwhile.
    std::fs::write(&env.hold, "").unwrap();
    env.json(&["agent", "start", "taken", "-t", "take your time"]);
    std::fs::write(env.lane("taken").join("taken.txt"), "work\n").unwrap();
    env.ok(&["land", "taken"]);
    let out = env.run(&["lane", "rm", "--if-finished", "taken"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("agent"), "{err}");
    assert!(env.lane("taken").exists());

    // Once the agent is done (it changed nothing), the lane goes.
    std::fs::remove_file(&env.hold).unwrap();
    env.wait_until_stopped("taken");
    env.ok(&["lane", "rm", "--if-finished", "taken"]);
    assert!(!env.lane("taken").exists());
    let lanes = env.json(&["lanes"]);
    let names: Vec<&str> = lanes
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["name"].as_str())
        .collect();
    assert!(!names.contains(&"taken"), "{lanes}");
    assert!(names.contains(&"edited"), "{lanes}");
}
