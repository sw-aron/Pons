//! Pons events wake the main chat (#65): an agent finishing starts one event
//! turn, a burst becomes one turn, events the chat caused itself and kinds
//! switched off don't wake it, and changing the switches remotely needs
//! maintainer. Fake `claude`s: one on ponsd's PATH for chat turns, one on
//! this process's PATH for agents (no real model calls).
//!
//! One test per file on purpose: it points `$PONS_HOME`, `$PONS_SOCKET` and
//! `$PATH` at temp dirs for this process.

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

/// The chat's `claude`: records the stdin prompt and prints stream-json. A
/// prompt with STOPLANE makes the turn "stop" the agent in lane `selfie`
/// (a `pons_agent_stop` tool call in the transcript).
const CHAT_CLAUDE: &str = r#"#!/bin/sh
n=0
while ! mkdir "$FAKE_OUT/claim-prompt-$n" 2>/dev/null; do n=$((n+1)); done
cat > "$FAKE_OUT/prompt-$n.tmp"
mv "$FAKE_OUT/prompt-$n.tmp" "$FAKE_OUT/prompt-$n.txt"
prompt=$(cat "$FAKE_OUT/prompt-$n.txt")
session=""
prev=""
for a; do
  case "$prev" in --session-id|--resume) session="$a";; esac
  prev="$a"
done
echo '{"type":"system","subtype":"init","session_id":"'"$session"'","model":"claude-fake"}'
case "$prompt" in *STOPLANE*)
  echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_s","name":"mcp__pons__pons_agent_stop","input":{"lane":"selfie"}}]},"parent_tool_use_id":null}'
  echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_s","content":"stopped"}]},"parent_tool_use_id":null}'
  ;;
esac
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"noted"}]},"parent_tool_use_id":null}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","session_id":"'"$session"'","total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":20}}'
"#;

/// An agent's `claude`: finishes at once.
const AGENT_CLAUDE: &str = r#"#!/bin/sh
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"num_turns":1,"result":"ok","total_cost_usd":0.02,"usage":{"input_tokens":10,"output_tokens":2}}'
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

fn script(dir: &Path, body: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("claude"), body).unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(dir.join("claude"))
        .status()
        .unwrap();
}

async fn start_daemon(daemon: &mut tokio::process::Command) -> (tokio::process::Child, String) {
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
    (daemon, addr)
}

async fn rpc(addr: &str, token: &str, repo: &Path, method: &str, params: Value) -> (u16, Value) {
    let mut envelope = json!({ "id": 1, "repo": repo, "method": method });
    if !params.is_null() {
        envelope["params"] = params;
    }
    let body = envelope.to_string();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST /v1/rpc HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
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

async fn entries(client: &mut Client, root: &Path) -> Vec<Value> {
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

fn events(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|e| e["kind"] == "event")
        .cloned()
        .collect()
}

async fn wait_for(client: &mut Client, root: &Path, what: &str, done: impl Fn(&[Value]) -> bool) {
    for _ in 0..200 {
        if done(&entries(client, root).await) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

fn turn_ended(n: u64) -> impl Fn(&[Value]) -> bool {
    move |entries| {
        entries
            .iter()
            .any(|e| e["kind"] == "turn_end" && e["turn"] == n)
    }
}

async fn start_agent(root: &Path, lane: &str) {
    pons_api::agent_start(root, lane, &format!("work in {lane}"), "claude", None)
        .await
        .unwrap_or_else(|e| panic!("starting agent in {lane}: {e}"));
}

/// Long enough for several polls and a batch window to pass.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(3_000)).await;
}

#[tokio::test]
async fn pons_events_wake_the_main_chat() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("ponsd.sock");
    let chat_bin = tmp.path().join("chat-bin");
    let agent_bin = tmp.path().join("agent-bin");
    let out: PathBuf = tmp.path().join("fake-out");
    std::fs::create_dir_all(&out).unwrap();
    script(&chat_bin, CHAT_CLAUDE);
    script(&agent_bin, AGENT_CLAUDE);
    let path = pons_testkit::base_path();
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe {
        pons_testkit::isolate_process();
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_SOCKET", &socket);
        std::env::set_var("PONS_DAEMON", "require");
        std::env::set_var("PATH", format!("{}:{path}", agent_bin.display()));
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
        .env("PATH", format!("{}:{path}", chat_bin.display()))
        .env("FAKE_OUT", &out)
        .env("PONS_NOTIFY_INTERVAL_MS", "100")
        .env("PONS_CHAT_EVENT_BATCH_MS", "1200")
        // One process per turn (the fake reads one prompt): keeps that mode
        // covered end to end.
        .env("PONS_CHAT_LIVE", "0")
        .env_remove("PONS_CLAUDE")
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut command = daemon;
    let (mut daemon, _) = start_daemon(&mut command).await;
    let mut client = Client::connect(&socket).await.unwrap();

    // A chat nobody has used isn't woken: an agent finishing does nothing.
    start_agent(&root, "early").await;
    settle().await;
    assert!(
        !pons_api::chat::chat_dir(&root).join("chat.json").exists(),
        "an unused chat stays unused"
    );

    // Use the chat once.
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
    wait_for(&mut client, &root, "the first turn", turn_ended(1)).await;
    // Let the watcher record the repo before anything changes.
    tokio::time::sleep(Duration::from_millis(800)).await;

    // An agent finishing wakes the chat: one event message, one turn.
    start_agent(&root, "one").await;
    // Crash after selection, before the batch deadline. The next watcher
    // sees an already-finished worker in its baseline.
    let pending = pons_api::chat::chat_dir(&root).join("pending-completions.json");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !pending.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("selected worker result persisted");
    daemon.kill().await.unwrap();
    assert!(pending.exists());
    drop(client);
    let (mut daemon, addr) = start_daemon(&mut command).await;
    let mut client = Client::connect(&socket).await.unwrap();
    wait_for(&mut client, &root, "the event turn", turn_ended(2)).await;
    settle().await;
    let all = entries(&mut client, &root).await;
    assert!(!pending.exists());
    let evs = events(&all);
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0]["source"], "agent_finished");
    assert!(
        evs[0]["text"]
            .as_str()
            .unwrap()
            .contains("Agent finished in one"),
        "{}",
        evs[0]["text"]
    );
    let prompt = std::fs::read_to_string(out.join("prompt-1.txt")).unwrap();
    assert!(prompt.starts_with("[Pons event] "), "{prompt}");
    let status = client.call(&root, Request::ChatStatus).await.unwrap();
    assert_eq!(status["turns"], 2, "{status}");

    // A burst becomes one message and one turn.
    start_agent(&root, "two").await;
    start_agent(&root, "three").await;
    wait_for(&mut client, &root, "the batched turn", turn_ended(3)).await;
    settle().await;
    let all = entries(&mut client, &root).await;
    let evs = events(&all);
    assert_eq!(evs.len(), 2, "{evs:?}");
    let text = evs[1]["text"].as_str().unwrap();
    assert!(text.starts_with("2 things happened:"), "{text}");
    assert!(
        text.contains("in two") && text.contains("in three"),
        "{text}"
    );
    let status = client.call(&root, Request::ChatStatus).await.unwrap();
    assert_eq!(status["turns"], 3, "{status}");

    // What the chat did itself doesn't wake it: its turn "stopped" the agent
    // in `selfie`, so that agent finishing is the chat's own doing.
    client
        .call(
            &root,
            Request::ChatSend {
                subscription: None,
                text: "STOPLANE".into(),
                from: None,
                model: None,
                effort: None,
                attachments: Vec::new(),
                general_relay: false,
            },
        )
        .await
        .unwrap();
    wait_for(&mut client, &root, "the stopping turn", turn_ended(4)).await;
    start_agent(&root, "selfie").await;
    settle().await;
    let all = entries(&mut client, &root).await;
    assert_eq!(events(&all).len(), 2, "self-caused event skipped");
    let status = client.call(&root, Request::ChatStatus).await.unwrap();
    assert_eq!(status["turns"], 4, "{status}");

    // Switches: a contributor may look but not change them.
    let (code, body) = rpc(&addr, &phone.token, &root, "chat_events", json!({})).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["result"]["enabled"], true);
    let (code, body) = rpc(
        &addr,
        &phone.token,
        &root,
        "chat_events",
        json!({ "disable": ["agent_finished"] }),
    )
    .await;
    assert_eq!(code, 403, "{body}");
    let (code, body) = rpc(
        &addr,
        &admin.token,
        &root,
        "chat_events",
        json!({ "disable": ["agent_finished"] }),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let kinds = body["result"]["kinds"].as_array().unwrap();
    let agent = kinds
        .iter()
        .find(|k| k["kind"] == "agent_finished")
        .unwrap();
    assert_eq!(agent["enabled"], false);
    assert!(
        kinds
            .iter()
            .filter(|k| k["kind"] != "agent_finished")
            .all(|k| k["enabled"] == true)
    );

    // A kind switched off doesn't wake the chat.
    start_agent(&root, "four").await;
    settle().await;
    let all = entries(&mut client, &root).await;
    assert_eq!(events(&all).len(), 2, "disabled kind skipped");

    // Switched back on, over the socket, it does again.
    let settings = client
        .call(
            &root,
            Request::ChatEvents {
                on: None,
                enable: vec!["all".into()],
                disable: vec![],
                failures: None,
                failure_every_secs: None,
                risky_add: vec![],
                risky_remove: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(settings["kinds"][0]["enabled"], true);
    start_agent(&root, "five").await;
    wait_for(
        &mut client,
        &root,
        "the re-enabled event turn",
        turn_ended(5),
    )
    .await;
    let all = entries(&mut client, &root).await;
    let evs = events(&all);
    assert_eq!(evs.len(), 3);
    assert!(evs[2]["text"].as_str().unwrap().contains("in five"));
    daemon.kill().await.unwrap();
}
