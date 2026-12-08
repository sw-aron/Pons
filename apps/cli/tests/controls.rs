//! M5 agent controls through the real `pons` binary: the landing queue,
//! handoff notes, undo and secret scanning.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

struct Repo {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
}

impl Repo {
    fn new(pons_toml: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let socket = tmp.path().join("no-daemon.sock");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        // Git for Windows checks files out with CRLF unless told not to.
        git(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("pons.toml"), pons_toml).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let repo = Self {
            _tmp: tmp,
            root,
            socket,
        };
        repo.ok(&["init", "--lanes-dir", "../lanes"]);
        repo
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        command
            .args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_HOME", std::env::temp_dir().join("pons-test-home"))
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_ACTOR", "agent:claude@claude-opus-5-5");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run pons")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "pons {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        serde_json::from_str(&self.ok(&all)).unwrap()
    }

    fn lane(&self, name: &str, intent: &str) -> PathBuf {
        let lane = self.json(&["lane", "new", name, "-i", intent]);
        PathBuf::from(lane["path"].as_str().unwrap())
    }
}

/// Run by the machine's shell: `cmd` on Windows.
const NO_TODO: &str = if cfg!(windows) {
    "[[check]]\nname = \"no-todo\"\nrun = \"findstr /s TODO *.txt && exit 1 || exit 0\"\n"
} else {
    "[[check]]\nname = \"no-todo\"\nrun = \"! grep -rq TODO --include=*.txt .\"\n"
};

#[test]
fn queue_lands_green_lanes_and_reports_failures() {
    let repo = Repo::new(NO_TODO);
    let bad = repo.lane("bad", "unfinished work");
    let good = repo.lane("good", "finished work");
    std::fs::write(bad.join("bad.txt"), "TODO finish\n").unwrap();
    std::fs::write(good.join("good.txt"), "done\n").unwrap();

    let queue = repo.json(&["queue", "add", "bad", "good"]);
    let order: Vec<&str> = queue
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["lane"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["bad", "good"]);
    assert!(!repo.run(&["queue", "add", "missing"]).status.success());

    let out = repo.run(&["--json", "queue", "run"]);
    assert!(!out.status.success(), "a failed lane makes the run exit 1");
    let run: Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = run["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{run}");
    assert_eq!(results[0]["lane"], "bad");
    assert_eq!(results[0]["landed"], false);
    assert!(
        results[0]["reason"]
            .as_str()
            .unwrap()
            .contains("checks did not pass: no-todo"),
        "{run}"
    );
    assert_eq!(results[1]["lane"], "good");
    assert_eq!(results[1]["landed"], true, "{run}");
    assert_eq!(
        git(&repo.root, &["rev-parse", "main"]),
        results[1]["commit_id"].as_str().unwrap()
    );
    assert!(
        !git(&repo.root, &["ls-tree", "--name-only", "main"]).contains("bad.txt"),
        "the failing lane didn't land"
    );

    // The failure stays queued with its reason; the landed lane is gone.
    let queue = repo.json(&["queue", "list"]);
    assert_eq!(queue.as_array().unwrap().len(), 1, "{queue}");
    assert_eq!(queue[0]["lane"], "bad");
    assert_eq!(queue[0]["status"], "failed");
    assert!(
        repo.ok(&["queue", "list"])
            .contains("failed: checks did not pass")
    );

    // A second run doesn't retry failures until they're re-added.
    let run = repo.json(&["queue", "run"]);
    assert!(run["results"].as_array().unwrap().is_empty());
    std::fs::write(bad.join("bad.txt"), "finished\n").unwrap();
    repo.ok(&["queue", "add", "bad"]);
    let run = repo.json(&["queue", "run"]);
    assert_eq!(run["results"][0]["landed"], true, "{run}");
    assert!(run["queue"].as_array().unwrap().is_empty());

    repo.ok(&["queue", "add", "good"]);
    let queue = repo.json(&["queue", "rm", "good"]);
    assert!(queue.as_array().unwrap().is_empty());
    assert!(!repo.run(&["queue", "rm", "good"]).status.success());
}

#[test]
fn notes_undo_and_secrets_from_the_cli() {
    let repo = Repo::new("");
    let dir = repo.lane("work", "add a config");

    // Handoff notes.
    let shown = repo.json(&["lane", "show", "work"]);
    assert!(shown["note"].is_null());
    let note = repo.json(&["note", "work", "Done: config. Next: docs."]);
    assert_eq!(note["actor"], "agent:claude@claude-opus-5-5");
    assert!(repo.ok(&["note", "work"]).contains("Next: docs."));
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    let review = repo.json(&["review", "work"]);
    assert_eq!(review["note"]["text"], "Done: config. Next: docs.");
    assert!(repo.ok(&["review", "work"]).contains("Next: docs."));
    repo.ok(&["note", "work", "--clear"]);
    assert!(repo.json(&["note", "work"]).is_null());

    // Undo and checkpoints.
    repo.ok(&["snapshot", "work"]);
    std::fs::write(dir.join("a.txt"), "oops\n").unwrap();
    repo.ok(&["snapshot", "work"]);
    let list = repo.json(&["checkpoints", "work"]);
    assert!(list["checkpoints"].as_array().unwrap().len() >= 3, "{list}");
    let undone = repo.json(&["undo", "work"]);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "a\n");
    let back = undone["previous_commit_id"].as_str().unwrap();
    repo.ok(&["undo", "work", "--to", &back[..8]]);
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "oops\n"
    );

    // Secret scanning blocks land; a waiver lets it through.
    let token = format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
    std::fs::write(dir.join("ci.txt"), format!("x\nGH_TOKEN={token}\n")).unwrap();
    let out = repo.run(&["scan", "work"]);
    assert!(!out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("ci.txt:2"), "{text}");
    assert!(text.contains("GitHub token"), "{text}");
    assert!(!text.contains(&token), "{text}");
    let out = repo.run(&["land", "work"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--allow-secret ci.txt:2"), "{err}");
    assert!(!err.contains(&token), "{err}");
    let args = ["land", "work", "--allow-secret", "ci.txt:2"];
    let refused = repo.run(&args);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("owner's approval"));
    let owner = repo
        .command(&args)
        .env("PONS_ACTOR", "human:owner")
        .output()
        .unwrap();
    assert!(
        owner.status.success(),
        "{}",
        String::from_utf8_lossy(&owner.stderr)
    );
}
