//! Lane agents as chats (#67) through ponsd: messaging a lane agent
//! remotely needs what starting it needs (a contributor can't restart an
//! unscoped agent), reading its chat is a read, the sender is the
//! authenticated caller, and the follow-up turn finishing wakes the main
//! chat with `agent_finished` like any agent run.
//!
//! One test per file on purpose: it points `$PONS_HOME`, `$PONS_SOCKET`,
//! `$PATH` and `$FAKE_OUT` at temp dirs for this process.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{Client, Request};
use pons_core::permissions::{Principal, Role};
use pons_core::remote::Scope;
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// One `claude` for the main chat and the lane agents: records its
/// arguments and reports the session it was given.
const CLAUDE: &str = r#"#!/bin/sh
n=0
while ! mkdir "$FAKE_OUT/claim-args-$n" 2>/dev/null; do n=$((n+1)); done
for a; do echo "$a"; done > "$FAKE_OUT/args-$n.tmp"
mv "$FAKE_OUT/args-$n.tmp" "$FAKE_OUT/args-$n.txt"
session=""
prev=""
for a; do
  case "$prev" in --session-id|--resume) session="$a";; esac
  prev="$a"
done
echo '{"type":"system","subtype":"init","session_id":"'"$session"'","model":"claude-fake"}'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"noted"}]},"parent_tool_use_id":null}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","session_id":"'"$session"'","total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":20}}'
"#;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

async fn http(addr: &str, token: &str, path: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn chat_entries(client: &mut Client, root: &Path) -> Vec<Value> {
    let log = client
        .call(
            root,
            Request::ChatLog {
                since: None,
                limit: Some(10_000),
                wait_ms: None,
                decisions_rev: None,
            },
        )
        .await
        .unwrap();
    log["entries"].as_array().unwrap().clone()
}

async fn wait_for_turn(client: &mut Client, root: &Path, n: u64) -> Vec<Value> {
    for _ in 0..200 {
        let entries = chat_entries(client, root).await;
        if entries
            .iter()
            .any(|e| e["kind"] == "turn_end" && e["turn"] == n)
        {
            return entries;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the main chat's turn {n} never ended");
}

fn events(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|e| e["kind"] == "event")
        .cloned()
        .collect()
}

fn args(out: &Path, n: usize) -> Vec<String> {
    std::fs::read_to_string(out.join(format!("args-{n}.txt")))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .map(|i| args[i + 1].as_str())
}

#[tokio::test]
async fn lane_agent_follow_ups_through_ponsd() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("ponsd.sock");
    let bin = tmp.path().join("bin");
    let out: PathBuf = tmp.path().join("fake-out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("claude"), CLAUDE).unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(bin.join("claude"))
        .status()
        .unwrap();
    let path = format!("{}:{}", bin.display(), pons_testkit::base_path());
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe {
        pons_testkit::isolate_process();
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_SOCKET", &socket);
        std::env::set_var("PONS_DAEMON", "require");
        std::env::set_var("PATH", &path);
        std::env::set_var("FAKE_OUT", &out);
        std::env::remove_var("PONS_ACTOR");
        std::env::remove_var("PONS_LANE");
    }

    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    drop(repo);
    let root = std::fs::canonicalize(&root).unwrap();
    pons_core::registry::add(&root, None).unwrap();
    let admin = pons_core::remote::create_token("ipad", Scope::Admin).unwrap();
    let phone = pons_core::remote::create_token("phone", Scope::Write).unwrap();
    pons_core::permissions::set_role(&Principal::Token("phone".into()), Role::Contributor, None)
        .unwrap();

    let mut daemon =
        tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    daemon
        .arg("--socket")
        .arg(&socket)
        .arg("--http")
        .arg("127.0.0.1:0")
        .env("PONS_HOME", &home)
        .env("PATH", &path)
        .env("FAKE_OUT", &out)
        .env("PONS_NOTIFY_INTERVAL_MS", "100")
        .env("PONS_CHAT_EVENT_BATCH_MS", "800")
        .env_remove("PONS_CLAUDE")
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut daemon = daemon.spawn().expect("start ponsd");
    let mut log = BufReader::new(daemon.stderr.take().unwrap()).lines();
    let addr = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(line) = log.next_line().await.unwrap() {
            if let Some(a) = line.split("remote: listening on http://").nth(1) {
                return a.trim().to_owned();
            }
        }
        panic!("ponsd exited early");
    })
    .await
    .expect("ponsd starts");
    tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });
    let mut client = Client::connect(&socket).await.unwrap();

    // Use the main chat once, so events wake it.
    client
        .call(
            &root,
            Request::ChatSend {
                subscription: None,
                text: "hello".into(),
                from: None,
                model: None,
                effort: None,
                attachments: Vec::new(),
                general_relay: false,
            },
        )
        .await
        .unwrap();
    wait_for_turn(&mut client, &root, 1).await;
    tokio::time::sleep(Duration::from_millis(600)).await;

    // An agent starts and finishes: the chat hears about it (turn 2).
    let run = pons_api::agent_start(&root, "lane1", "work in lane1", "claude", None)
        .await
        .unwrap();
    let session = run.session_id.clone().unwrap();
    wait_for_turn(&mut client, &root, 2).await;

    // A contributor can't restart an unscoped agent by messaging it.
    let send = json!({ "repo": root, "lane": "lane1", "message": "also do X" });
    let (code, body) = http(&addr, &phone.token, "/v1/op/agent_send", &send).await;
    assert_eq!(code, 403, "{body}");
    // Reading its chat is fine.
    let read = json!({ "repo": root, "lane": "lane1" });
    let (code, body) = http(&addr, &phone.token, "/v1/op/agent_chat_log", &read).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["result"]["status"]["session_id"], session.as_str());

    // The admin can; the sender is the token, whatever the client claims.
    let mut send = send;
    send["from"] = "human:someone-else".into();
    let (code, body) = http(&addr, &admin.token, "/v1/op/agent_send", &send).await;
    assert_eq!(code, 200, "{body}");
    assert!(body.get("error").is_none(), "{body}");
    let id = body["result"]["id"].as_u64().unwrap();

    // The follow-up finishing wakes the main chat again (turn 3).
    let entries = wait_for_turn(&mut client, &root, 3).await;
    let evs = events(&entries);
    assert_eq!(evs.len(), 2, "{evs:?}");
    assert_eq!(evs[1]["source"], "agent_finished");
    assert!(
        evs[1]["text"].as_str().unwrap().contains("in lane1"),
        "{}",
        evs[1]["text"]
    );

    // It resumed the agent's session.
    // (The agent's session id differs from the main chat's; since #68 agent
    // runs also get the pons MCP server for permission prompts.)
    let resumed = (0..10)
        .map(|n| args(&out, n))
        .any(|a| after(&a, "--resume") == Some(session.as_str()));
    assert!(resumed, "a lane agent run resumed {session}");
    let read = json!({ "repo": root, "lane": "lane1", "since": id - 1 });
    let (code, body) = http(&addr, &admin.token, "/v1/op/agent_chat_log", &read).await;
    assert_eq!(code, 200, "{body}");
    let entries = body["result"]["entries"].as_array().unwrap();
    let user = entries.iter().find(|e| e["seq"] == id).unwrap();
    assert_eq!(user["from"], "human:ipad", "{user}");
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "turn_start" && e["resumed"] == true)
    );
    daemon.kill().await.unwrap();
}
