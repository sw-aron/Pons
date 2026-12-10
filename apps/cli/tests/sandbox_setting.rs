//! A run doesn't start when Pons can't tell whether it must run in the
//! sandbox (Settings › Agents): the settings file is unreadable or invalid.
//! That holds for every way a run starts, also Codex's in its own sandbox
//! (Ask and Auto), which Pons doesn't wrap: `pons ask`, a saved queue entry
//! and a fixer. With the settings readable, the same runs start.
//!
//! Every run here is off the sandbox (Codex in Auto, or the setting off), so
//! these run anywhere, also inside another sandbox.

// Drives `sh` scripts (fake agents), so not on Windows.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;

/// What the error says when the setting can't be read.
const CANT_TELL: &str = "can't tell whether agents run in a sandbox";

/// Stand-in for Codex. Writes its arguments to `$FAKE_OUT/codex-<n>.txt`
/// and `done-<n>` when it ends; a prompt containing SLOW waits until
/// `$FAKE_OUT/release` exists (at most 120 seconds). Prints a plain answer.
const FAKE_CODEX: &str = r#"#!/bin/sh
if [ "$1" = login ]; then echo "Logged in using ChatGPT"; exit 0; fi
n=0
while ! mkdir "$FAKE_OUT/claim-codex-$n" 2>/dev/null; do n=$((n+1)); done
for a; do echo "$a"; done > "$FAKE_OUT/codex-$n.txt"
case "$*" in *SLOW*)
  i=0
  while [ ! -e "$FAKE_OUT/release" ] && [ "$i" -lt 1200 ]; do sleep 0.1; i=$((i+1)); done;;
esac
echo "the answer"
touch "$FAKE_OUT/done-$n"
"#;

/// Fake Claude Code: must never run here.
const FAKE_CLAUDE: &str = "#!/bin/sh\ntouch \"$FAKE_OUT/claude-ran\"\nexit 1\n";

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    socket: PathBuf,
    out: PathBuf,
    path: String,
}

impl Env {
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("repo");
        let bin = base.join("bin");
        let out = base.join("fake-out");
        for dir in [&root, &bin, &out] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (name, script) in [("codex", FAKE_CODEX), ("claude", FAKE_CLAUDE)] {
            std::fs::write(bin.join(name), script).unwrap();
            let chmod = Command::new("chmod").arg("+x").arg(bin.join(name)).status();
            assert!(chmod.unwrap().success());
        }
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        for (path, text) in files {
            std::fs::write(root.join(path), text).unwrap();
        }
        for args in [
            &["init", "--quiet", "-b", "main"][..],
            &["add", "."],
            &["commit", "--quiet", "-m", "initial"],
        ] {
            let out = pons_testkit::command("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        }
        let env = Env {
            socket: base.join("no-daemon.sock"),
            home: base.join("home"),
            path: pons_testkit::path_with(&[&bin]),
            root,
            out,
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pons"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("PONS_") {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PONS_COW", "off")
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out);
        pons_testkit::isolate(&mut cmd);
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
            stderr(&out),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full)).unwrap()
    }

    fn settings(&self) -> PathBuf {
        self.home.join("agents.toml")
    }

    /// Make the settings unreadable (`dir`) or invalid.
    fn break_settings(&self, dir: bool) {
        self.mend_settings();
        if dir {
            std::fs::create_dir_all(self.settings()).unwrap();
        } else {
            std::fs::write(self.settings(), "sandbox = \"maybe\"\n").unwrap();
        }
    }

    fn mend_settings(&self) {
        let path = self.settings();
        if path.is_dir() {
            std::fs::remove_dir(&path).unwrap();
        } else {
            let _ = std::fs::remove_file(&path);
        }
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

    fn codex_runs(&self) -> usize {
        self.count("codex-")
    }

    fn wait_done(&self, n: usize) {
        for _ in 0..1200 {
            if self.count("done-") >= n {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("only {} runs ended, wanted {n}", self.count("done-"));
    }

    /// The agent in `lane`, once it has ended.
    fn ended(&self, lane: &str) -> Value {
        for _ in 0..1200 {
            let runs = self.json(&["agent", "list"]);
            let run = runs
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["lane"] == lane)
                .cloned();
            if let Some(run) = run.filter(|r| r["running"] == false) {
                return run;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the agent in {lane} never ended");
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_refused(out: &Output, what: &str) {
    assert!(!out.status.success(), "{what} started");
    // On standard output with --json.
    let said = format!("{}{}", stderr(out), String::from_utf8_lossy(&out.stdout));
    assert!(said.contains(CANT_TELL), "{what}: {said}");
}

#[test]
fn ask_doesnt_start_without_the_setting() {
    let env = Env::new(&[]);
    for dir in [false, true] {
        env.break_settings(dir);
        for agent in ["codex", "claude"] {
            let out = env.run(&["ask", "What is this?", "--agent", agent]);
            assert_refused(&out, &format!("ask with {agent}, unreadable {dir}"));
        }
        assert_eq!(env.codex_runs(), 0);
        assert!(!env.out.join("claude-ran").exists());
    }

    // Readable: Codex answers, in its own sandbox.
    env.mend_settings();
    let asked = env.json(&["ask", "What is this?", "--agent", "codex"]);
    assert_eq!(asked["answer"], "the answer", "{asked}");
    assert_eq!(env.codex_runs(), 1);
    let args = std::fs::read_to_string(env.out.join("codex-0.txt")).unwrap();
    assert!(args.contains("read-only"), "{args}");
}

#[test]
fn a_saved_queue_entry_doesnt_start_without_the_setting() {
    let env = Env::new(&[]);
    let first = env.json(&[
        "agent",
        "start",
        "feat",
        "-t",
        "SLOW first",
        "--agent",
        "codex",
    ]);
    assert_eq!(first["agent"], "codex", "{first}");
    let queued = env.json(&[
        "agent", "start", "feat", "-t", "second", "--agent", "codex", "--queue",
    ]);
    assert_eq!(queued["queued"], true, "{queued}");

    // The settings break while the first runs: the queued one doesn't start.
    env.break_settings(false);
    std::fs::write(env.out.join("release"), "").unwrap();
    env.wait_done(1);
    let mut paused = Value::Null;
    for _ in 0..600 {
        let q = env.run(&["--json", "agent", "queue", "feat"]);
        if let Ok(q) = serde_json::from_slice::<Value>(&q.stdout)
            && !q["paused"].is_null()
        {
            paused = q;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let reason = paused["paused"]["reason"].as_str().unwrap_or_default();
    assert!(reason.contains(CANT_TELL), "{paused}");
    assert_eq!(
        paused["items"].as_array().map(Vec::len),
        Some(1),
        "{paused}"
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(env.codex_runs(), 1, "nothing started");

    // Readable again: resumed, it starts.
    env.mend_settings();
    let q = env.json(&["agent", "queue", "feat", "--resume"]);
    assert!(q["paused"].is_null(), "{q}");
    env.wait_done(2);
    assert_eq!(env.codex_runs(), 2);
    let args = std::fs::read_to_string(env.out.join("codex-1.txt")).unwrap();
    assert!(args.contains("second"), "{args}");
}

/// The check breaks the settings (`$BREAK`) after the checks' own read, so
/// only the fixer's start can notice.
const FIXING: &str = "[fix]\nagent = \"codex\"\n\n[[check]]\nname = \"fails\"\n\
                      run = '[ -z \"$BREAK\" ] || printf \"sandbox = 3\\n\" > \"$BREAK\"; exit 1'\n";

#[test]
fn a_fixer_doesnt_start_without_the_setting() {
    let env = Env::new(&[("pons.toml", FIXING)]);
    let lane = env.json(&["lane", "new", "feat", "-i", "a change"]);
    let lane = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(lane.join("feature.txt"), "feature\n").unwrap();
    let settings = env.settings();
    let out = env
        .command()
        .args(["--json", "test", "feat", "--fix"])
        .env("BREAK", &settings)
        .output()
        .unwrap();
    assert!(
        settings.exists(),
        "the check broke the settings: {}\n{}",
        stderr(&out),
        String::from_utf8_lossy(&out.stdout)
    );
    assert_refused(&out, "the fixer");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(env.codex_runs(), 0);
    let runs = env.json(&["agent", "list"]);
    assert_eq!(runs, Value::Array(vec![]), "{runs}");

    // Readable: the fixer starts, as Codex in its own sandbox.
    env.mend_settings();
    let out = env.run(&["--json", "test", "feat", "--fix"]);
    assert!(!out.status.success(), "the check still fails");
    let outcome: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(outcome["fix"]["kind"], "fix", "{outcome}");
    assert_eq!(outcome["fix"]["sandboxed"], false, "{outcome}");
    let run = env.ended("feat");
    assert_eq!(run["agent"], "codex", "{run}");
    assert_eq!(env.codex_runs(), 1);
}
