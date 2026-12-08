//! `pons clone` and `pons create` end to end through the real `pons`
//! binary, and their MCP tools. No network: clones come from a local bare repo.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    pons_home: PathBuf,
    socket: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let pons_home = tmp.path().join("pons-home");
        std::fs::create_dir_all(&home).unwrap();
        Self {
            socket: tmp.path().join("ponsd.sock"),
            home,
            pons_home,
            _tmp: tmp,
        }
    }

    fn cmd(&self, dir: &Path) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(dir)
            .env("HOME", &self.home)
            .env("PONS_HOME", &self.pons_home)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env_remove("PONS_ACTOR");
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        self.cmd(dir).args(args).output().expect("run pons")
    }

    fn json(&self, dir: &Path, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(dir, &all);
        assert!(
            out.status.success(),
            "pons {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn mcp_call(&self, dir: &Path, tool: &str, args: Value) -> (bool, String) {
        let mut child = self
            .cmd(dir)
            .arg("mcp")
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
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}}),
        );
        let mut wait_for = |id: u64| loop {
            let mut line = String::new();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "pons mcp exited");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message;
            }
        };
        wait_for(1);
        send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": tool, "arguments": args}}));
        let result = wait_for(2)["result"].clone();
        let _ = child.kill();
        let _ = child.wait();
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A bare repo with one commit holding README.md.
fn bare_origin(root: &Path) -> PathBuf {
    let work = root.join("seed");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    std::fs::write(work.join("README.md"), "hello\n").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "first"]);
    let bare = root.join("origin.git");
    git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    bare
}

fn registered(env: &Env, dir: &Path) -> Vec<String> {
    env.json(dir, &["repos", "list"])
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap().to_owned())
        .collect()
}

fn canon(p: &Path) -> String {
    pons_platform::paths::canonicalize(p)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn clone_starts_pons_and_registers() {
    let env = Env::new();
    let root = env._tmp.path().to_owned();
    let bare = bare_origin(&root);
    let dev = root.join("Developer");
    std::fs::create_dir_all(&dev).unwrap();

    // Default destination: a folder named after the repo, here.
    let info = env.json(&dev, &["clone", bare.to_str().unwrap()]);
    let cloned = dev.join("origin");
    assert_eq!(info["root"].as_str().unwrap(), canon(&cloned));
    assert_eq!(
        info["cloned_from"].as_str().unwrap(),
        bare.to_str().unwrap()
    );
    assert!(cloned.join("README.md").exists());
    assert!(cloned.join(".pons").exists(), "Pons started in the clone");
    assert!(registered(&env, &dev).contains(&canon(&cloned)));

    // The destination exists now: a clear error, and nothing is touched.
    let out = env.run(&dev, &["clone", bare.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));
    assert!(cloned.join("README.md").exists());

    // A bad URL fails and leaves no folder behind.
    let out = env.run(
        &dev,
        &["clone", root.join("nope.git").to_str().unwrap(), "gone"],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("git clone failed"));
    assert!(!dev.join("gone").exists());

    // MCP: an explicit destination, missing parents made.
    let (err, text) = env.mcp_call(
        &dev,
        "pons_clone",
        json!({"url": bare.to_str().unwrap(), "dest": "nested/again"}),
    );
    assert!(!err, "{text}");
    assert!(dev.join("nested/again/.pons").exists());
}

#[test]
fn create_makes_a_new_repo() {
    let env = Env::new();
    let root = env._tmp.path().to_owned();

    let info = env.json(&root, &["create", "projects/fresh"]);
    let made = root.join("projects/fresh");
    assert_eq!(info["root"].as_str().unwrap(), canon(&made));
    assert!(made.join(".git").is_dir() && made.join(".pons").exists());
    assert!(registered(&env, &root).contains(&canon(&made)));

    // An existing, non-empty folder is refused.
    std::fs::create_dir_all(root.join("busy")).unwrap();
    std::fs::write(root.join("busy/file"), "x").unwrap();
    let out = env.run(&root, &["create", "busy"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));
    assert!(!root.join("busy/.pons").exists());

    let (err, text) = env.mcp_call(&root, "pons_create", json!({"path": "via-mcp"}));
    assert!(!err, "{text}");
    assert!(root.join("via-mcp/.pons").exists());
    let (err, text) = env.mcp_call(&root, "pons_create", json!({"path": "busy"}));
    assert!(err && text.contains("already exists"), "{text}");
}
