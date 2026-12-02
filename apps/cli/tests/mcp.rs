//! Drives `pons mcp` over stdio the way an agent (Claude Code, Codex) does.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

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

fn pons(dir: &Path, socket: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_pons"))
        .args(args)
        .current_dir(dir)
        .env("PONS_DAEMON", "off")
        .env("PONS_SOCKET", socket)
        .output()
        .expect("run pons");
    assert!(
        out.status.success(),
        "pons {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Mcp {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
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

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, String) {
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
}

#[test]
fn agent_workflow_over_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let socket = tmp.path().join("no-daemon.sock");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    pons(&root, &socket, &["init", "--lanes-dir", "../lanes"]);

    let mut child = Command::new(env!("CARGO_BIN_EXE_pons"))
        .arg("mcp")
        .current_dir(&root)
        .env("PONS_DAEMON", "off")
        .env("PONS_SOCKET", &socket)
        .env("PONS_THREAD", "t3://thread/mcp-test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start pons mcp");
    let mut mcp = Mcp {
        stdin: child.stdin.take().unwrap(),
        stdout: BufReader::new(child.stdout.take().unwrap()),
        next_id: 1,
    };

    let init = mcp.request(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "pons-test", "version": "0" }
        }),
    );
    assert!(init["instructions"].as_str().unwrap().contains("lane"));
    mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let tools = mcp.request("tools/list", json!({}));
    let mut names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "pons_land",
            "pons_lane_describe",
            "pons_lane_new",
            "pons_lane_rm",
            "pons_lanes",
            "pons_log",
            "pons_snapshot",
            "pons_status",
            "pons_sync"
        ]
    );

    let (is_error, text) = mcp.call_tool(
        "pons_lane_new",
        json!({ "name": "mcp-lane", "intent": "add a file over MCP", "actor": "agent:claude@claude-opus-5-5" }),
    );
    assert!(!is_error, "{text}");
    let lane: Value = serde_json::from_str(&text).unwrap();
    let lane_path = lane["path"].as_str().unwrap().to_owned();
    std::fs::write(Path::new(&lane_path).join("from-mcp.txt"), "hello\n").unwrap();

    let (is_error, text) = mcp.call_tool("pons_status", json!({ "lane": "mcp-lane" }));
    assert!(!is_error, "{text}");
    assert!(text.contains("from-mcp.txt"), "{text}");

    let (is_error, text) = mcp.call_tool("pons_land", json!({ "lane": "mcp-lane" }));
    assert!(!is_error, "{text}");
    let landed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        git(&root, &["rev-parse", "main"]),
        landed["commit_id"].as_str().unwrap()
    );
    let message = git(&root, &["log", "-1", "--format=%B", "main"]);
    assert!(
        message.contains("Pons-Actor: agent:claude@claude-opus-5-5"),
        "{message}"
    );
    assert!(
        message.contains("Pons-Thread: t3://thread/mcp-test"),
        "thread from env: {message}"
    );

    // Mistakes come back as tool errors the model can read, not protocol failures.
    let (is_error, text) = mcp.call_tool("pons_land", json!({ "lane": "missing" }));
    assert!(is_error);
    assert!(text.contains("no lane named"), "{text}");

    let (is_error, text) = mcp.call_tool("pons_log", json!({}));
    assert!(!is_error, "{text}");
    assert!(text.contains("add a file over MCP"), "{text}");

    drop(mcp);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn cli_reports_daemon_status_without_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("absent.sock");
    let out = pons(tmp.path(), &socket, &["--json", "daemon", "status"]);
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["running"], false);
}
