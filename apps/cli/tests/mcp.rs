//! Drives `pons mcp` over stdio the way an agent (Claude Code, Codex) does.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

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
    let out = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .args(args)
        .current_dir(dir)
        .env("PONS_DAEMON", "off")
        .env("PONS_HOME", std::env::temp_dir().join("pons-test-home"))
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

    let mut child = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .arg("mcp")
        .current_dir(&root)
        .env("PONS_DAEMON", "off")
        .env("PONS_HOME", std::env::temp_dir().join("pons-test-home"))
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
            "pons_account_add",
            "pons_account_default",
            "pons_account_gh_logins",
            "pons_account_import_gh",
            "pons_account_list",
            "pons_account_login_poll",
            "pons_account_login_start",
            "pons_account_remove",
            "pons_account_show",
            "pons_account_use",
            "pons_add_remote",
            "pons_adopt",
            "pons_agent_chat_log",
            "pons_agent_config_set",
            "pons_agent_config_unset",
            "pons_agent_log",
            "pons_agent_options",
            "pons_agent_queue",
            "pons_agent_send",
            "pons_agent_start",
            "pons_agent_stop",
            "pons_agent_unqueue",
            "pons_agents",
            "pons_approve",
            "pons_ask",
            "pons_assets",
            "pons_assets_apply",
            "pons_assets_drift",
            "pons_assets_inherit",
            "pons_authority",
            "pons_build_cache",
            "pons_chat_answer",
            "pons_chat_approvals",
            "pons_chat_attachment",
            "pons_chat_briefing",
            "pons_chat_delete",
            "pons_chat_end",
            "pons_chat_events",
            "pons_chat_handoff_end",
            "pons_chat_log",
            "pons_chat_mode",
            "pons_chat_open",
            "pons_chat_reply",
            "pons_chat_reset",
            "pons_chat_run",
            "pons_chat_run_output",
            "pons_chat_run_stop",
            "pons_chat_send",
            "pons_chat_sessions",
            "pons_chat_show",
            "pons_chat_status",
            "pons_chat_stop",
            "pons_chat_task_stop",
            "pons_chat_threads",
            "pons_chat_unsend",
            "pons_checkpoints",
            "pons_cli_install",
            "pons_cli_status",
            "pons_cli_uninstall",
            "pons_clone",
            "pons_cloud_clone",
            "pons_cloud_connect",
            "pons_cloud_disconnect",
            "pons_cloud_host_clone",
            "pons_cloud_repos",
            "pons_cloud_status",
            "pons_conflicts",
            "pons_connector_add",
            "pons_connector_remove",
            "pons_connector_signin",
            "pons_connectors",
            "pons_cost",
            "pons_create",
            "pons_daemon_install",
            "pons_daemon_restart",
            "pons_daemon_serve_remote",
            "pons_daemon_status",
            "pons_daemon_uninstall",
            "pons_decision_add",
            "pons_decision_answer",
            "pons_decision_dismiss",
            "pons_decision_mark",
            "pons_decision_withdraw",
            "pons_decisions",
            "pons_deploy",
            "pons_device_add_ssh",
            "pons_device_code",
            "pons_device_join",
            "pons_device_label",
            "pons_device_remove",
            "pons_device_rename",
            "pons_device_route",
            "pons_devices",
            "pons_disk_guard",
            "pons_disk_guard_clean",
            "pons_disk_guard_set",
            "pons_exit_cancel",
            "pons_exit_queue",
            "pons_exit_status",
            "pons_fetch",
            "pons_files",
            "pons_general_send",
            "pons_general_status",
            "pons_general_unwatch",
            "pons_general_watch",
            "pons_general_watches",
            "pons_github_app_installations",
            "pons_github_app_post_checks",
            "pons_github_app_status",
            "pons_init",
            "pons_issue_close",
            "pons_issue_comment",
            "pons_issue_edit",
            "pons_issue_list",
            "pons_issue_new",
            "pons_issue_reopen",
            "pons_issue_show",
            "pons_issue_sync",
            "pons_land",
            "pons_lane_clean",
            "pons_lane_cleanup",
            "pons_lane_clone",
            "pons_lane_cost",
            "pons_lane_describe",
            "pons_lane_new",
            "pons_lane_rm",
            "pons_lane_scope",
            "pons_lanes",
            "pons_library_add",
            "pons_library_list",
            "pons_library_profile_edit",
            "pons_library_profile_list",
            "pons_library_profile_new",
            "pons_library_remove",
            "pons_library_show",
            "pons_log",
            "pons_machines",
            "pons_mcp_connection_add",
            "pons_mcp_connection_grant",
            "pons_mcp_connection_list",
            "pons_mcp_connection_remove",
            "pons_mcp_connection_revoke",
            "pons_mcp_connection_sign_in",
            "pons_mcp_connection_status",
            "pons_note",
            "pons_notify_list",
            "pons_notify_set",
            "pons_notify_test",
            "pons_overlaps",
            "pons_permission_prompt",
            "pons_preview_logs",
            "pons_preview_start",
            "pons_preview_status",
            "pons_preview_stop",
            "pons_previews",
            "pons_publish",
            "pons_push",
            "pons_queue_add",
            "pons_queue_list",
            "pons_queue_remove",
            "pons_queue_run",
            "pons_remote_can",
            "pons_remote_push_list",
            "pons_remote_push_remove",
            "pons_remote_status",
            "pons_remote_token_create",
            "pons_remote_token_import",
            "pons_remote_token_list",
            "pons_remote_token_rename",
            "pons_remote_token_revoke",
            "pons_remote_token_scope",
            "pons_remote_user_list",
            "pons_remote_user_remove",
            "pons_remote_user_set",
            "pons_repo_add",
            "pons_repo_remove",
            "pons_repos",
            "pons_review",
            "pons_scan",
            "pons_secret_ask",
            "pons_secret_decline",
            "pons_secret_delete",
            "pons_secret_fill",
            "pons_secret_grant",
            "pons_secret_import_env",
            "pons_secret_list",
            "pons_secret_remove",
            "pons_secret_requests",
            "pons_secret_revoke",
            "pons_secret_rotate",
            "pons_secret_run",
            "pons_secret_set",
            "pons_set_attach",
            "pons_set_detach",
            "pons_set_land",
            "pons_set_list",
            "pons_set_new",
            "pons_set_remove",
            "pons_set_status",
            "pons_snapshot",
            "pons_status",
            "pons_storage",
            "pons_sync",
            "pons_task_land",
            "pons_task_new",
            "pons_task_remove",
            "pons_task_retry",
            "pons_task_split",
            "pons_task_status",
            "pons_task_step",
            "pons_tasks",
            "pons_test",
            "pons_trunk_alerts",
            "pons_trunk_propose_revert",
            "pons_trunk_revert",
            "pons_trunk_status",
            "pons_undo",
            "pons_unland",
            "pons_why",
        ]
    );

    // Machines are the owner's: agents can list them but not add, route or pair.
    let (is_error, text) = mcp.call_tool("pons_devices", json!({}));
    assert!(!is_error, "{text}");
    let (is_error, text) = mcp.call_tool("pons_machines", json!({}));
    assert!(!is_error, "{text}");
    let machines: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(machines[0]["this"], true, "{text}");
    for (tool, args) in [
        ("pons_device_add_ssh", json!({ "target": "me@laptop" })),
        (
            "pons_device_route",
            json!({ "repo": root.to_str().unwrap(), "checks": ["local"] }),
        ),
        ("pons_device_code", json!({})),
        ("pons_device_remove", json!({ "name": "studio" })),
    ] {
        let (is_error, text) = mcp.call_tool(tool, args);
        assert!(is_error, "{tool}: {text}");
        assert!(text.contains("confirm_human"), "{tool}: {text}");
    }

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

    let (is_error, text) = mcp.call_tool("pons_review", json!({ "lane": "mcp-lane" }));
    assert!(!is_error, "{text}");
    let review: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(review["ready"], true, "{text}");
    assert!(
        review["diff"].as_str().unwrap().contains("+hello"),
        "{text}"
    );

    let (is_error, text) = mcp.call_tool("pons_test", json!({ "lane": "mcp-lane" }));
    assert!(is_error, "no checks configured yet: {text}");
    assert!(text.contains("no checks configured"), "{text}");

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

    // Issues: open one, pick it up in a lane, comment, close.
    let (is_error, text) = mcp.call_tool(
        "pons_issue_new",
        json!({ "title": "Document the MCP tools", "body": "List them in the README.", "labels": ["type: chore"], "actor": "agent:claude@claude-opus-5-5" }),
    );
    assert!(!is_error, "{text}");
    let issue: Value = serde_json::from_str(&text).unwrap();
    let key = issue["key"].as_str().unwrap().to_owned();
    assert_eq!(issue["author"], "agent:claude@claude-opus-5-5", "{text}");
    let (is_error, text) = mcp.call_tool("pons_issue_list", json!({ "label": "type: chore" }));
    assert!(!is_error, "{text}");
    assert!(text.contains("Document the MCP tools"), "{text}");
    let (is_error, text) = mcp.call_tool(
        "pons_lane_new",
        json!({ "name": "docs", "issue": key, "actor": "agent:claude@claude-opus-5-5" }),
    );
    assert!(!is_error, "{text}");
    let lane: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(lane["intent"], "Document the MCP tools", "{text}");
    assert_eq!(lane["issue"]["key"], key.as_str(), "{text}");
    let (is_error, text) = mcp.call_tool(
        "pons_issue_comment",
        json!({ "issue": key, "body": "starting" }),
    );
    assert!(!is_error, "{text}");
    let (is_error, text) = mcp.call_tool(
        "pons_issue_close",
        json!({ "issue": key, "comment": "done elsewhere" }),
    );
    assert!(!is_error, "{text}");
    let (is_error, text) = mcp.call_tool("pons_issue_show", json!({ "issue": key }));
    assert!(!is_error, "{text}");
    let issue: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(issue["state"], "closed", "{text}");
    assert_eq!(issue["comments"].as_array().unwrap().len(), 2, "{text}");
    let (is_error, text) = mcp.call_tool("pons_issue_reopen", json!({ "issue": key }));
    assert!(!is_error, "{text}");
    assert!(text.contains("\"open\""), "{text}");

    // Mistakes come back as tool errors the model can read, not protocol failures.
    let (is_error, text) = mcp.call_tool("pons_land", json!({ "lane": "missing" }));
    assert!(is_error);
    assert!(text.contains("no lane named"), "{text}");

    let (is_error, text) = mcp.call_tool("pons_log", json!({}));
    assert!(!is_error, "{text}");
    assert!(text.contains("add a file over MCP"), "{text}");

    let (is_error, text) = mcp.call_tool("pons_why", json!({ "path": "from-mcp.txt", "line": 1 }));
    assert!(!is_error, "{text}");
    let why: Value = serde_json::from_str(&text).unwrap();
    let hunk = &why["hunks"][0];
    assert_eq!(hunk["intent"], "add a file over MCP", "{text}");
    assert_eq!(hunk["actor"], "agent:claude@claude-opus-5-5", "{text}");
    assert_eq!(hunk["thread"], "t3://thread/mcp-test", "{text}");

    let (is_error, text) = mcp.call_tool(
        "pons_ask",
        json!({ "question": "where is from-mcp written?", "context_only": true }),
    );
    assert!(!is_error, "{text}");
    let asked: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        asked["context"]["files"][0]["path"], "from-mcp.txt",
        "{text}"
    );

    let (is_error, text) = mcp.call_tool("pons_cost", json!({}));
    assert!(!is_error, "{text}");
    let cost: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(cost["total"]["runs"], 0, "{text}");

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

/// The CLI end to end: T3 Code thread links, `pons why`, and `pons land --test`.
#[test]
fn cli_checks_and_why() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let socket = tmp.path().join("no-daemon.sock");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("pons.toml"), "[land]\nrequire_checks = true\n\n[[check]]\nname = \"no-todo\"\nrun = \"! grep -rq TODO --include=*.txt .\"\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    pons(&root, &socket, &["init", "--lanes-dir", "../lanes"]);

    let run = |dir: &Path, args: &[&str]| {
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(dir)
            .env("PONS_DAEMON", "off")
            .env("PONS_HOME", std::env::temp_dir().join("pons-test-home"))
            .env("PONS_SOCKET", &socket)
            .env_remove("PONS_THREAD")
            .env("T3CODE_THREAD_ID", "thread-123")
            .output()
            .unwrap()
    };
    let out = run(&root, &["--json", "lane", "new", "feat", "-i", "add notes"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lane: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(lane["provenance"]["thread"], "t3code:thread/thread-123");
    let lane_dir = Path::new(lane["path"].as_str().unwrap()).to_owned();

    std::fs::write(lane_dir.join("notes.txt"), "one\nTODO two\n").unwrap();
    let out = run(&lane_dir, &["land"]);
    assert!(!out.status.success(), "gate must refuse an untested lane");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("checks required"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run(&lane_dir, &["land", "--test"]);
    assert!(
        !out.status.success(),
        "failing check must block land --test"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("FAIL"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    std::fs::write(lane_dir.join("notes.txt"), "one\ntwo\n").unwrap();
    let out = run(&lane_dir, &["land", "--test"]);
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let message = git(&root, &["log", "-1", "--format=%B", "main"]);
    assert!(message.contains("Pons-Check: no-todo pass"), "{message}");
    assert!(
        message.contains("Pons-Thread: t3code:thread/thread-123"),
        "{message}"
    );

    let out = run(&lane_dir, &["--json", "why", "notes.txt:2", "--trunk"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let why: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(why["hunks"][0]["intent"], "add notes");
    assert_eq!(why["hunks"][0]["checks"][0], "no-todo");
}

/// `pons agent start` runs the agent in its own lane, in the background.
#[test]
fn agents_run_in_their_own_lane() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let socket = tmp.path().join("no-daemon.sock");
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A stand-in for Claude Code: writes a file in its working directory.
    std::fs::write(
        bin.join("claude"),
        "#!/bin/sh\nfor last; do :; done\necho \"task: $last\" | head -1\necho made > made-by-agent.txt\necho \"actor=$PONS_ACTOR\"\n",
    )
    .unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(bin.join("claude"))
        .status()
        .unwrap();
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);

    let path = format!("{}:{}", bin.display(), pons_testkit::base_path());
    let run = |args: &[&str]| {
        let out = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(&root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &socket)
            .env("PONS_HOME", &home)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "pons {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    run(&["--json", "init", "--lanes-dir", "../lanes"]);
    let repos = run(&["--json", "repos", "list"]);
    assert_eq!(
        repos.as_array().unwrap().len(),
        1,
        "init registers the repo"
    );

    let started = run(&["--json", "agent", "start", "helper", "-t", "write a file"]);
    assert_eq!(started["running"], true);
    let mut done = Value::Null;
    for _ in 0..100 {
        let runs = run(&["--json", "agent", "list"]);
        if runs[0]["running"] == false {
            done = runs[0].clone();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(done["exit_code"], 0, "{done}");
    let log = run(&["--json", "agent", "log", "helper"]);
    assert!(
        log["output"]
            .as_str()
            .unwrap()
            .contains("actor=agent:claude"),
        "{log}"
    );

    let review = run(&["--json", "review", "helper"]);
    assert_eq!(review["intent"], "write a file");
    assert_eq!(review["files"][0]["path"], "made-by-agent.txt", "{review}");
    let files = run(&["--json", "files", "helper"]);
    assert!(
        files["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "made-by-agent.txt")
    );
}

#[test]
fn lane_previews_over_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let socket = tmp.path().join("no-daemon.sock");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    pons(&root, &socket, &["init", "--lanes-dir", "../lanes"]);

    let mut child = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .arg("mcp")
        .current_dir(&root)
        .env("PONS_DAEMON", "off")
        .env("PONS_HOME", &home)
        .env("PONS_SOCKET", &socket)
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

    let (err, text) = mcp.call_tool(
        "pons_lane_new",
        json!({ "name": "web", "intent": "try the page" }),
    );
    assert!(!err, "{text}");

    let (err, text) = mcp.call_tool("pons_preview_status", json!({ "lane": "web" }));
    assert!(!err, "{text}");
    let status: Value = serde_json::from_str(&text).unwrap();
    assert!(status["preview"].is_null() && status["plan"].is_null());

    let (err, text) = mcp.call_tool(
        "pons_preview_start",
        json!({ "lane": "web", "command": "exec python3 -u -m http.server $PORT --bind 127.0.0.1" }),
    );
    assert!(!err, "{text}");
    let started: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(started["ready"], true);
    assert_eq!(started["source"], "cmd");
    let port = started["port"].as_u64().unwrap() as u16;
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());

    let (err, text) = mcp.call_tool("pons_previews", json!({}));
    assert!(!err, "{text}");
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list[0]["lane"], "web");
    assert_eq!(list[0]["running"], true);

    let (err, text) = mcp.call_tool("pons_preview_logs", json!({ "lane": "web", "kb": 4 }));
    assert!(!err, "{text}");
    assert!(serde_json::from_str::<Value>(&text).unwrap()["output"].is_string());

    let (err, text) = mcp.call_tool("pons_preview_stop", json!({ "lane": "web" }));
    assert!(!err, "{text}");
    let stopped: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(stopped["running"], false);
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());

    let (err, _) = mcp.call_tool("pons_preview_stop", json!({ "lane": "nope" }));
    assert!(err);

    drop(mcp);
    let _ = child.kill();
    let _ = child.wait();
}

/// Paired devices (#146) over MCP: rename and change access work for the
/// owner's own server, are refused from the main chat's and agents' servers,
/// and no reply carries a token.
#[test]
fn paired_devices_are_owner_only_over_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("no-daemon.sock");
    let out = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .args(["remote", "token", "create", "--name", "phone", "--json"])
        .env("PONS_DAEMON", "off")
        .env("PONS_HOME", &home)
        .output()
        .unwrap();
    assert!(out.status.success());
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let secret = created["token"].as_str().unwrap().to_owned();

    let start = |env: &[(&str, &str)]| {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.arg("mcp")
            .current_dir(tmp.path())
            .env("PONS_DAEMON", "off")
            .env("PONS_HOME", &home)
            .env("PONS_SOCKET", &socket)
            .env_remove("PONS_CHAT")
            .env_remove("PONS_LANE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("start pons mcp");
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
    };

    for env in [
        ("PONS_CHAT", tmp.path().to_str().unwrap()),
        ("PONS_LANE", "fix"),
    ] {
        let (mut child, mut mcp) = start(&[env]);
        let (is_error, text) = mcp.call_tool(
            "pons_remote_token_rename",
            json!({ "id": id, "name": "stolen" }),
        );
        assert!(is_error && text.contains("only the owner"), "{text}");
        let (is_error, text) = mcp.call_tool(
            "pons_remote_token_scope",
            json!({ "id": id, "scope": "admin" }),
        );
        assert!(is_error && text.contains("only the owner"), "{text}");
        drop(mcp);
        let _ = child.wait();
    }

    let (mut child, mut mcp) = start(&[]);
    let (is_error, text) = mcp.call_tool(
        "pons_remote_token_rename",
        json!({ "id": id, "name": "my-phone" }),
    );
    assert!(!is_error, "{text}");
    assert!(
        text.contains("my-phone") && !text.contains(&secret),
        "{text}"
    );
    let (is_error, text) = mcp.call_tool(
        "pons_remote_token_scope",
        json!({ "id": id, "scope": "write" }),
    );
    assert!(!is_error && text.contains("\"write\""), "{text}");
    let (is_error, text) = mcp.call_tool("pons_remote_token_list", json!({}));
    assert!(!is_error, "{text}");
    assert!(
        text.contains("\"kind\"") && text.contains("\"phone\"") && !text.contains(&secret),
        "{text}"
    );
    drop(mcp);
    let _ = child.wait();
}
