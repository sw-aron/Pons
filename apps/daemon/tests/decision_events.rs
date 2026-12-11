//! Decisions stay in sync across the apps (decision-sync): every change to a
//! chat's open decisions goes out as a `chat` `status` event on
//! `/v1/events`, including a decision that opens again because the message
//! that answered it was taken back. The phone follows a chat by these events
//! (and only polls slowly while they flow), and the desktop's sidebar rows
//! and Decisions page reload on them.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process (to create a token and register the repo) and for ponsd.
//! Uses the CLI tests' fake `claude` on ponsd's PATH (no real model calls).

// Drives the `sh` fake agent, so not on Windows.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{Client, Request};
use pons_core::remote::Scope;
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::TcpStream;

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

fn request(method: &str, params: Value) -> Request {
    serde_json::from_value(json!({ "method": method, "params": params })).unwrap()
}

/// The next `chat` `status` event for which `done` holds, within `secs`.
async fn status_event(
    events: &mut Lines<BufReader<TcpStream>>,
    secs: u64,
    done: impl Fn(&Value) -> bool,
) -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(secs), async {
        while let Some(line) = events.next_line().await.unwrap() {
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            let event: Value = serde_json::from_str(data).unwrap();
            if event["type"] == "chat" && event["event"] == "status" && done(&event["status"]) {
                return event["status"].clone();
            }
        }
        panic!("the event stream ended");
    })
    .await
    .ok()
}

fn open_ids(status: &Value) -> Vec<u64> {
    status["decisions"]
        .as_array()
        .map(|d| d.iter().filter_map(|d| d["id"].as_u64()).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_decision_that_opens_again_goes_out_as_a_status_event() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };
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
    let owner = pons_core::remote::create_token("ipad", Scope::Admin).unwrap();

    let bin = tmp.path().join("bin");
    let out = tmp.path().join("fake-out");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(bin.join("claude"))
        .status()
        .unwrap();
    let socket = tmp.path().join("ponsd.sock");
    let mut cmd = tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    cmd.arg("--socket")
        .arg(&socket)
        .arg("--http")
        .arg("127.0.0.1:0")
        .env("PONS_HOME", &home)
        .env(
            "PATH",
            format!("{}:{}", bin.display(), pons_testkit::base_path()),
        )
        .env("FAKE_OUT", &out)
        // The turn holding the answer in the queue outlasts the test.
        .env("FAKE_SLOW_SECS", "600")
        .env("PONS_CHAT_IDLE_SECS", "600")
        .env_remove("PONS_CHAT_LIVE")
        .env_remove("PONS_CLAUDE")
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut daemon = cmd.spawn().expect("start ponsd");
    let mut log = BufReader::new(daemon.stderr.take().unwrap()).lines();
    let addr = tokio::time::timeout(Duration::from_secs(120), async {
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

    let mut events = TcpStream::connect(&addr).await.unwrap();
    events
        .write_all(
            format!(
                "GET /v1/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\n\r\n",
                owner.token
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut events = BufReader::new(events).lines();

    let mut client = Client::connect(&socket).await.unwrap();
    let options = json!([{ "label": "Yes" }, { "label": "No" }]);
    client
        .call(
            &root,
            request(
                "chat_decision_add",
                json!({ "decisions": [{ "question": "Pay for X?", "options": options }], "by": "agent:main-chat" }),
            ),
        )
        .await
        .unwrap();
    let added = status_event(&mut events, 10, |s| open_ids(s) == [1]).await;
    assert!(added.is_some(), "recording one is an event");

    // A turn that holds what's sent after it in the queue.
    client
        .call(&root, request("chat_send", json!({ "text": "SLOW work" })))
        .await
        .unwrap();
    for _ in 0..600 {
        let status = client
            .call(&root, request("chat_status", Value::Null))
            .await
            .unwrap();
        if status["running"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The owner answers it (the answer waits behind the turn) ...
    let sent = client
        .call(
            &root,
            request(
                "chat_decision_answer",
                json!({ "id": 1, "option": "Yes", "by": "human:me", "via": { "client": "desktop" } }),
            ),
        )
        .await
        .unwrap();
    let answered = status_event(&mut events, 10, |s| open_ids(s).is_empty()).await;
    assert!(answered.is_some(), "answering is an event");

    // ... and takes the answer back: the decision is open again, and every
    // app following the chat is told at once.
    let message = sent["id"].as_u64().unwrap();
    client
        .call(
            &root,
            request("chat_unsend", json!({ "id": message, "by": "human:me" })),
        )
        .await
        .unwrap();
    let reopened = status_event(&mut events, 5, |s| open_ids(s) == [1]).await;
    assert!(
        reopened.is_some(),
        "a decision that opens again goes out as a status event"
    );

    // So does one a cleared queue opens again.
    client
        .call(
            &root,
            request(
                "chat_decision_answer",
                json!({ "id": 1, "option": "No", "by": "human:me", "via": { "client": "desktop" } }),
            ),
        )
        .await
        .unwrap();
    assert!(
        status_event(&mut events, 10, |s| open_ids(s).is_empty())
            .await
            .is_some()
    );
    client
        .call(&root, request("chat_stop", json!({ "clear_queue": true })))
        .await
        .unwrap();
    assert!(
        status_event(&mut events, 5, |s| open_ids(s) == [1])
            .await
            .is_some(),
        "a cleared queue's answer opening it again goes out as a status event"
    );

    daemon.kill().await.ok();
}
