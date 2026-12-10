//! Notifications: `pons notify` settings from the CLI and MCP, and the
//! watcher deriving notifications from a real repo's changes.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use pons_core::notify::NotifyKind;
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

fn pons_cmd(dir: &Path, home: &Path) -> Command {
    let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
    cmd.current_dir(dir)
        .env("PONS_DAEMON", "off")
        .env("PONS_HOME", home)
        .env("PONS_SOCKET", home.join("no-daemon.sock"))
        .env_remove("PONS_ACTOR");
    cmd
}

fn run(dir: &Path, home: &Path, args: &[&str]) -> Output {
    pons_cmd(dir, home).args(args).output().expect("run pons")
}

fn ok_json(dir: &Path, home: &Path, args: &[&str]) -> Value {
    let out = run(dir, home, args);
    assert!(
        out.status.success(),
        "pons {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Call one MCP tool on a fresh `pons mcp` server; returns (is_error, text).
fn mcp_call(dir: &Path, home: &Path, tool: &str, args: Value) -> (bool, String) {
    let mut child = pons_cmd(dir, home)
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
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

fn enabled(list: &Value, kind: &str) -> bool {
    list.as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == kind)
        .unwrap_or_else(|| panic!("{kind} missing from {list}"))["enabled"]
        .as_bool()
        .unwrap()
}

#[test]
fn notify_settings_from_cli_and_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let dir = tmp.path();

    let list = ok_json(dir, &home, &["--json", "notify", "list"]);
    assert_eq!(list.as_array().unwrap().len(), 12);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|k| k["enabled"] == true)
    );

    let list = ok_json(
        dir,
        &home,
        &["--json", "notify", "set", "lane-ready", "off"],
    );
    assert!(!enabled(&list, "lane_ready"));
    assert!(enabled(&list, "agent_finished"));
    let text = String::from_utf8_lossy(&run(dir, &home, &["notify", "list"]).stdout).into_owned();
    assert!(text.contains("off  lane_ready"), "{text}");
    assert!(
        std::fs::read_to_string(home.join("notify.toml"))
            .unwrap()
            .contains("lane_ready = false")
    );

    let bad = run(dir, &home, &["notify", "set", "bogus", "on"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown notification kind"));

    let test = ok_json(
        dir,
        &home,
        &["--json", "notify", "test", "lane_ready", "--dry-run"],
    );
    assert_eq!(test["enabled"], false);
    assert_eq!(test["shown"], false);
    assert_eq!(test["notification"]["kind"], "lane_ready");

    // The same through MCP.
    let (err, text) = mcp_call(
        dir,
        &home,
        "pons_notify_set",
        json!({ "kind": "landed", "enabled": false }),
    );
    assert!(!err, "{text}");
    let (err, text) = mcp_call(dir, &home, "pons_notify_list", json!({}));
    assert!(!err, "{text}");
    let list: Value = serde_json::from_str(&text).unwrap();
    assert!(!enabled(&list, "landed"));
    assert!(!enabled(&list, "lane_ready"));
    let (err, text) = mcp_call(
        dir,
        &home,
        "pons_notify_test",
        json!({ "kind": "approval_needed", "dry_run": true }),
    );
    assert!(!err, "{text}");
    let test: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(test["enabled"], true);
    assert_eq!(test["notification"]["kind"], "approval_needed");
    let (err, _) = mcp_call(
        dir,
        &home,
        "pons_notify_set",
        json!({ "kind": "nope", "enabled": true }),
    );
    assert!(err);
}

/// The watcher sees approvals needed, failed checks, ready lanes and
/// landings in a real repo, and only reports each transition once.
#[tokio::test(flavor = "multi_thread")]
async fn watcher_derives_notifications_from_a_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let root = tmp.path().join("repo");
    // The watcher runs in this process; it's the only test here that does.
    unsafe {
        pons_testkit::isolate_process();
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_DAEMON", "off");
        std::env::remove_var("PONS_ACTOR");
    }
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    // The check runs in the machine's shell: `cmd` on Windows.
    let check = if cfg!(windows) {
        "if exist FAIL exit 1"
    } else {
        "test ! -f FAIL"
    };
    std::fs::write(
        root.join("pons.toml"),
        format!(
            "[protect]\npaths = [\".github/**\"]\n\n[land]\nrequire_checks = true\n\n\
             [[check]]\nname = \"nofail\"\nrun = \"{check}\"\n"
        ),
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    ok_json(&root, &home, &["--json", "init", "--lanes-dir", "../lanes"]);
    let a = ok_json(
        &root,
        &home,
        &["--json", "lane", "new", "a", "-i", "add ci"],
    );
    let b = ok_json(
        &root,
        &home,
        &["--json", "lane", "new", "b", "-i", "break it"],
    );
    let a_path = Path::new(a["path"].as_str().unwrap()).to_owned();
    let b_path = Path::new(b["path"].as_str().unwrap()).to_owned();

    let mut watcher = pons_api::NotifyWatcher::new();
    assert!(
        watcher.poll().await.is_empty(),
        "the first poll only records"
    );

    let kinds = |n: &[pons_core::notify::Notification]| -> Vec<(NotifyKind, String)> {
        n.iter()
            .map(|n| (n.kind, n.lane.clone().unwrap_or_default()))
            .collect()
    };

    // A protected change waits for a person.
    std::fs::create_dir_all(a_path.join(".github")).unwrap();
    std::fs::write(a_path.join(".github/ci.yml"), "on: push\n").unwrap();
    ok_json(&root, &home, &["--json", "snapshot", "a"]);
    let n = watcher.poll().await;
    assert_eq!(kinds(&n), [(NotifyKind::ApprovalNeeded, "a".into())]);
    assert!(n[0].body.contains(".github/ci.yml"));
    assert_eq!(
        n[0].repo,
        pons_platform::paths::canonicalize(&root)
            .unwrap()
            .display()
            .to_string()
    );
    assert!(watcher.poll().await.is_empty(), "reported once");

    // A failing check.
    std::fs::write(b_path.join("FAIL"), "x\n").unwrap();
    let out = run(&root, &home, &["--json", "test", "b"]);
    assert!(!out.status.success());
    let n = watcher.poll().await;
    assert_eq!(kinds(&n), [(NotifyKind::ChecksFailed, "b".into())]);
    assert!(n[0].body.contains("nofail"));

    // Approved and green: ready to land.
    ok_json(&root, &home, &["--json", "approve", "a"]);
    ok_json(&root, &home, &["--json", "test", "a"]);
    let n = watcher.poll().await;
    assert_eq!(kinds(&n), [(NotifyKind::LaneReady, "a".into())]);

    // Landing it.
    ok_json(&root, &home, &["--json", "land", "a"]);
    let n = watcher.poll().await;
    assert_eq!(kinds(&n), [(NotifyKind::Landed, "a".into())]);

    // Switched-off kinds are dropped.
    ok_json(
        &root,
        &home,
        &["--json", "notify", "set", "checks_failed", "off"],
    );
    std::fs::write(b_path.join("more"), "y\n").unwrap();
    let out = run(&root, &home, &["--json", "test", "b"]);
    assert!(!out.status.success());
    assert!(watcher.poll().await.is_empty());
}
