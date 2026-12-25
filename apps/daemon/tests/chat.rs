//! The main chat run by `ponsd`: turns stream as `chat` events on
//! `/v1/events`, remote senders need maintainer, and a live turn in progress
//! plus the transcript survive the daemon restarting (the new daemon
//! reattaches to the live process). Uses a fake `claude` on ponsd's PATH (no
//! real model calls).
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process (to create tokens and register the repo) and for ponsd.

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

/// The CLI tests' fake `claude` (live stream-json mode; SLOW waits
/// `$FAKE_SLOW_SECS`).
const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

/// A 1x1 PNG, base64.
const DOT_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Setup {
    home: PathBuf,
    socket: PathBuf,
    out: PathBuf,
    path: String,
}

impl Setup {
    /// Start ponsd; returns it and its HTTP address when `http` is set.
    async fn ponsd(&self, http: bool) -> (tokio::process::Child, Option<String>) {
        let mut cmd =
            tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
        cmd.arg("--socket")
            .arg(&self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            // Generous on purpose: the slow turn must still be running when
            // the test kills and restarts ponsd and then stops it, and the
            // live process must not idle out between steps, however loaded
            // the machine is. The test ends both itself.
            .env("FAKE_SLOW_SECS", "600")
            .env("PONS_CHAT_IDLE_SECS", "600")
            .env_remove("PONS_CHAT_LIVE")
            .env_remove("PONS_CLAUDE")
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if http {
            cmd.arg("--http").arg("127.0.0.1:0");
        }
        let mut child = cmd.spawn().expect("start ponsd");
        let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
        let addr = tokio::time::timeout(Duration::from_secs(120), async {
            let mut addr = None;
            while let Some(line) = log.next_line().await.unwrap() {
                if let Some(a) = line.split("remote: listening on http://").nth(1) {
                    addr = Some(a.trim().to_owned());
                }
                if line.contains("listening on") && (!http || addr.is_some()) {
                    return addr;
                }
            }
            panic!("ponsd exited early");
        })
        .await
        .expect("ponsd starts");
        tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });
        (child, addr)
    }

    fn args(&self, n: usize) -> Vec<String> {
        std::fs::read_to_string(self.out.join(format!("args-{n}.txt")))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn arg_after(&self, n: usize, flag: &str) -> Option<String> {
        let args = self.args(n);
        let i = args.iter().position(|a| a == flag)?;
        args.get(i + 1).cloned()
    }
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

/// Poll the transcript (over the socket) until `done` holds for some entry.
async fn wait_for_entry(
    client: &mut Client,
    root: &Path,
    what: &str,
    done: impl Fn(&Value) -> bool,
) {
    for _ in 0..1200 {
        let log = client
            .call(
                root,
                Request::ChatLog {
                    since: None,
                    limit: Some(1000),
                    wait_ms: None,
                    decisions_rev: None,
                },
            )
            .await
            .unwrap();
        if log["entries"].as_array().unwrap().iter().any(&done) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn ponsd_runs_chat_turns_streams_them_and_survives_a_restart() {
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
    let admin = pons_core::remote::create_token("ipad", Scope::Admin).unwrap();
    let phone = pons_core::remote::create_token("phone", Scope::Write).unwrap();
    pons_core::permissions::set_role(&Principal::Token("phone".into()), Role::Contributor, None)
        .unwrap();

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
    let setup = Setup {
        home,
        socket: tmp.path().join("ponsd.sock"),
        out,
        path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
    };

    let (mut daemon, addr) = setup.ponsd(true).await;
    let addr = addr.unwrap();

    // Subscribe to events before sending.
    let mut events = TcpStream::connect(&addr).await.unwrap();
    events
        .write_all(
            format!(
                "GET /v1/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\n\r\n",
                admin.token
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut events = BufReader::new(events).lines();

    // A contributor may read the chat but not talk to it: the chat starts
    // any agent and lands.
    let (status, body) = rpc(
        &addr,
        &phone.token,
        &root,
        "chat_send",
        json!({ "text": "hi" }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = rpc(&addr, &phone.token, &root, "chat_status", Value::Null).await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = rpc(
        &addr,
        &admin.token,
        &root,
        "chat_send",
        json!({
            "text": "hello from the ipad [Image #1]",
            "from": "human:spoofed",
            "attachments": [{ "name": "dot.png", "data": DOT_PNG }],
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["id"], 1);

    // Another device reads the photo back by message id and index (#199),
    // with read access: the contributor's phone may.
    let (status, body) = rpc(
        &addr,
        &phone.token,
        &root,
        "chat_attachment",
        json!({ "message": 1, "index": 0 }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["name"], "dot.png");
    assert_eq!(body["result"]["mime"], "image/png");
    assert_eq!(body["result"]["width"], 1);
    assert_eq!(body["result"]["data"], DOT_PNG);
    let (_, body) = rpc(
        &addr,
        &phone.token,
        &root,
        "chat_attachment",
        json!({ "message": 1, "index": 1 }),
    )
    .await;
    assert!(
        body["error"].as_str().unwrap().contains("no attachment 1"),
        "{body}"
    );

    // The turn streams as chat events.
    let mut kinds = Vec::new();
    let mut statuses = 0;
    tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(line) = events.next_line().await.unwrap() {
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            let event: Value = serde_json::from_str(data).unwrap();
            if event["type"] != "chat" {
                continue;
            }
            assert_eq!(event["repo"], root.to_string_lossy().as_ref());
            match event["event"].as_str() {
                Some("status") => statuses += 1,
                Some("entry") => {
                    let kind = event["entry"]["kind"].as_str().unwrap().to_owned();
                    let end = kind == "turn_end";
                    kinds.push(kind);
                    if end {
                        return;
                    }
                }
                other => panic!("unexpected chat event {other:?}"),
            }
        }
    })
    .await
    .expect("chat events arrive");
    assert_eq!(
        kinds,
        [
            // The fresh session's briefing (built through ponsd itself).
            "notice",
            "turn_start",
            "assistant",
            "tool_call",
            "tool_result",
            "assistant",
            "turn_end"
        ]
    );
    assert!(statuses >= 1);

    let mut client = Client::connect(&setup.socket).await.unwrap();
    let log = client
        .call(
            &root,
            Request::ChatLog {
                since: None,
                limit: None,
                wait_ms: None,
                decisions_rev: None,
            },
        )
        .await
        .unwrap();
    // Over remote, the sender is the authenticated device, not the claim.
    assert_eq!(log["entries"][0]["from"], "human:ipad");
    let session = setup.arg_after(0, "--session-id").unwrap();
    assert_eq!(log["status"]["session_id"], session.as_str());

    // A slow turn, then the daemon dies mid-turn.
    client
        .call(
            &root,
            Request::ChatSend {
                subscription: None,
                text: "SLOW please".into(),
                from: None,
                model: None,
                effort: None,
                attachments: Vec::new(),
                general_relay: false,
            },
        )
        .await
        .unwrap();
    wait_for_entry(&mut client, &root, "the slow turn", |e| {
        e["text"] == "thinking slowly"
    })
    .await;
    daemon.kill().await.unwrap();
    drop(client);

    // The new daemon picks the turn up (the repo is registered) and the
    // transcript is all there.
    let (mut daemon, _) = setup.ponsd(false).await;
    let mut client = Client::connect(&setup.socket).await.unwrap();
    // The new runner adopts the live process and catches up on its output;
    // on a slow machine that can take a moment after startup.
    let mut status = client.call(&root, Request::ChatStatus).await.unwrap();
    for _ in 0..1200 {
        if status["running"] == true {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        status = client.call(&root, Request::ChatStatus).await.unwrap();
    }
    assert_eq!(status["running"], true, "{status}");
    assert_eq!(status["turn"], 2);
    let log = client
        .call(
            &root,
            Request::ChatLog {
                since: None,
                limit: None,
                wait_ms: None,
                decisions_rev: None,
            },
        )
        .await
        .unwrap();
    let entries = log["entries"].as_array().unwrap();
    assert_eq!(entries[0]["text"], "hello from the ipad [Image #1]");
    assert_eq!(
        entries
            .iter()
            .filter(|e| e["text"] == "thinking slowly")
            .count(),
        1,
        "the new runner doesn't repeat entries"
    );
    // The live process carried on through the restart: no new one.
    assert!(!setup.out.join("args-1.txt").exists());

    // A graceful restart must also return while the detached turn is
    // running. Signal only this test daemon, never the provider group.
    assert!(
        Command::new("kill")
            .args(["-TERM", &daemon.id().unwrap().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(10), daemon.wait())
            .await
            .expect("daemon waited for the live turn")
            .unwrap()
            .success()
    );
    drop(client);
    let (mut daemon, _) = setup.ponsd(false).await;
    let mut client = Client::connect(&setup.socket).await.unwrap();
    let status = client.call(&root, Request::ChatStatus).await.unwrap();
    assert_eq!(status["running"], true, "{status}");
    assert_eq!(status["turn"], 2);
    assert!(!setup.out.join("args-1.txt").exists());

    // Stop interrupts it; the new daemon records the end.
    let stopped = client
        .call(
            &root,
            Request::ChatStop {
                clear_queue: false,
                background: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(stopped["queued"], 0);
    wait_for_entry(&mut client, &root, "the stopped turn's end", |e| {
        e["kind"] == "turn_end" && e["turn"] == 2 && e["stopped"] == true
    })
    .await;

    // And the conversation carries on in the same session.
    client
        .call(
            &root,
            Request::ChatSend {
                subscription: None,
                text: "after the restart".into(),
                from: None,
                model: None,
                effort: None,
                attachments: Vec::new(),
                general_relay: false,
            },
        )
        .await
        .unwrap();
    wait_for_entry(&mut client, &root, "the third turn", |e| {
        e["kind"] == "turn_end" && e["turn"] == 3
    })
    .await;
    // Still the same process and session.
    assert!(!setup.out.join("args-1.txt").exists());
    assert_eq!(log["status"]["session_id"], session.as_str());
    // The turn_end entry can be visible a moment before the runner saves
    // the turn count, so wait for the status to settle.
    let mut status = client.call(&root, Request::ChatStatus).await.unwrap();
    for _ in 0..1200 {
        if status["running"] == false && status["turns"] == 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        status = client.call(&root, Request::ChatStatus).await.unwrap();
    }
    assert_eq!(status["running"], false, "{status}");
    assert_eq!(status["turns"], 3, "{status}");
    assert_eq!(status["live"], true);

    // Reset closes the live process (it belongs to the session).
    client.call(&root, Request::ChatReset).await.unwrap();
    let status = client.call(&root, Request::ChatStatus).await.unwrap();
    assert_eq!(status["live"], false);

    // The general chat isn't in the repo registry, but queued work must
    // recover at startup just like a registered repo's chat.
    daemon.kill().await.unwrap();
    drop(client);
    let general = pons_api::chat::general::ensure().unwrap();
    pons_api::chat::send(
        &general,
        &pons_api::chat::ChatSendOptions {
            text: "queued while the daemon was down".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let (_daemon, _) = setup.ponsd(false).await;
    let mut client = Client::connect(&setup.socket).await.unwrap();
    wait_for_entry(&mut client, &general, "the recovered general turn", |e| {
        e["kind"] == "turn_end" && e["turn"] == 1
    })
    .await;
    let status = client.call(&general, Request::ChatStatus).await.unwrap();
    assert_eq!(status["general"], true);
    client.call(&general, Request::ChatReset).await.unwrap();
}
