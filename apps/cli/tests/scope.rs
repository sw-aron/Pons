//! Lane scopes and approvals through the real `pons` binary: CLI flags and
//! the MCP tools, including that agents can't approve.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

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

fn pons_cmd(dir: &Path, socket: &Path) -> Command {
    let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
    cmd.current_dir(dir)
        .env("PONS_DAEMON", "off")
        .env("PONS_HOME", std::env::temp_dir().join("pons-test-home"))
        .env("PONS_SOCKET", socket)
        .env_remove("PONS_ACTOR");
    cmd
}

fn run(dir: &Path, socket: &Path, args: &[&str], actor: Option<&str>) -> Output {
    let mut cmd = pons_cmd(dir, socket);
    if let Some(actor) = actor {
        cmd.env("PONS_ACTOR", actor);
    }
    cmd.args(args).output().expect("run pons")
}

fn ok_json(dir: &Path, socket: &Path, args: &[&str]) -> Value {
    let out = run(dir, socket, args, None);
    assert!(
        out.status.success(),
        "pons {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Call one MCP tool on a fresh `pons mcp` server.
fn mcp_call(
    dir: &Path,
    socket: &Path,
    actor: Option<&str>,
    tool: &str,
    args: Value,
) -> (bool, String) {
    let mut cmd = pons_cmd(dir, socket);
    if let Some(actor) = actor {
        cmd.env("PONS_ACTOR", actor);
    }
    let mut child = cmd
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
    if let Some(error) = reply.get("error") {
        return (true, error.to_string());
    }
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

#[test]
fn scopes_and_approvals_from_cli_and_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let socket = tmp.path().join("no-daemon.sock");
    std::fs::create_dir_all(root.join("src")).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "// lib\n").unwrap();
    std::fs::write(
        root.join("pons.toml"),
        "[protect]\npaths = [\".github/**\"]\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    ok_json(
        &root,
        &socket,
        &["--json", "init", "--lanes-dir", "../lanes"],
    );

    // Scope and lock at creation.
    let a = ok_json(
        &root,
        &socket,
        &[
            "--json",
            "lane",
            "new",
            "a",
            "-i",
            "auth",
            "--actor",
            "agent:claude",
            "--scope",
            "src/**",
            "--scope",
            ".github/",
            "--exclusive",
        ],
    );
    assert_eq!(a["scope"]["globs"], json!(["src/**", ".github/**"]));
    assert_eq!(a["scope"]["exclusive"], json!(true));
    let lane_dir = std::path::PathBuf::from(a["path"].as_str().unwrap());

    let out = run(
        &root,
        &socket,
        &[
            "lane",
            "new",
            "b",
            "-i",
            "x",
            "--scope",
            "src/auth",
            "--exclusive",
        ],
        None,
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("lane \"a\""));

    // Show, switch to shared, and back.
    let shown = ok_json(&root, &socket, &["--json", "lane", "scope", "a"]);
    assert_eq!(shown["scope"]["exclusive"], json!(true));
    let shared = ok_json(
        &root,
        &socket,
        &["--json", "lane", "scope", "a", "--shared"],
    );
    assert_eq!(shared["scope"]["exclusive"], json!(false));
    let (is_error, text) = mcp_call(
        &root,
        &socket,
        Some("agent:claude"),
        "pons_lane_scope",
        json!({ "lane": "a", "exclusive": true }),
    );
    assert!(!is_error, "{text}");
    assert!(text.contains("\"exclusive\": true"), "{text}");

    // A protected change needs a human.
    std::fs::create_dir_all(lane_dir.join(".github")).unwrap();
    std::fs::write(lane_dir.join(".github/ci.yml"), "on: push\n").unwrap();
    let review = ok_json(&root, &socket, &["--json", "review", "a"]);
    assert_eq!(review["ready"], json!(false));
    assert_eq!(review["protected_files"], json!([".github/ci.yml"]));
    assert!(
        review["blockers"][0]
            .as_str()
            .unwrap()
            .contains("needs human approval")
    );
    let out = run(&root, &socket, &["land", "a"], None);
    assert!(!out.status.success());

    // An agent's environment can't approve, not even by naming a human.
    let out = run(
        &root,
        &socket,
        &["approve", "a", "--actor", "human:aron"],
        Some("agent:claude"),
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("agents can't approve"));
    let (is_error, text) = mcp_call(
        &root,
        &socket,
        Some("agent:claude"),
        "pons_approve",
        json!({ "lane": "a", "confirm_human": true, "actor": "human:aron" }),
    );
    assert!(is_error && text.contains("only a human"), "{text}");
    let (is_error, text) = mcp_call(
        &root,
        &socket,
        None,
        "pons_approve",
        json!({ "lane": "a", "confirm_human": false }),
    );
    assert!(is_error && text.contains("confirm_human"), "{text}");

    // The app, on a person's click.
    let (is_error, text) = mcp_call(
        &root,
        &socket,
        None,
        "pons_approve",
        json!({ "lane": "a", "confirm_human": true, "actor": "human:aron" }),
    );
    assert!(!is_error, "{text}");
    assert!(text.contains("human"), "{text}");
    let review = ok_json(&root, &socket, &["--json", "review", "a"]);
    assert_eq!(review["ready"], json!(true), "{review}");
    ok_json(&root, &socket, &["--json", "land", "a"]);

    // Clearing the scope releases the lock.
    let cleared = ok_json(&root, &socket, &["--json", "lane", "scope", "a", "--clear"]);
    assert_eq!(cleared["scope"], Value::Null);
    ok_json(
        &root,
        &socket,
        &[
            "--json",
            "lane",
            "new",
            "b",
            "-i",
            "x",
            "--scope",
            "src/auth",
            "--exclusive",
        ],
    );
}
