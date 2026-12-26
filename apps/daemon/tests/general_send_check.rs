//! The general chat's messages to a project are checked where every message
//! is queued (L112, L117), so ponsd's socket and `/v1/rpc` get the check
//! too: `chat_send` and `general_send` from the general chat's agent to a
//! project no watch includes are refused before anything is queued. A token
//! that isn't one of the owner's machines keeps its agent claim, so the
//! check applies to it, and no request can say it was relayed. A person's
//! messages go, and so do the general chat's to a watched project. Uses a
//! fake `claude` on ponsd's PATH.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process (to create a token and register the repo) and for ponsd.

// Drives `sh` scripts (fake agents), so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{Client, Request};
use pons_core::remote::Scope;
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");
const GENERAL: &str = "@general";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

/// Start ponsd with remote access on loopback; returns it and the address.
async fn ponsd(
    home: &Path,
    socket: &Path,
    path: &str,
    out: &Path,
) -> (tokio::process::Child, String) {
    let mut cmd = tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    cmd.arg("--socket")
        .arg(socket)
        .arg("--http")
        .arg("127.0.0.1:0")
        .env("PONS_HOME", home)
        .env("PATH", path)
        .env("FAKE_OUT", out)
        .env_remove("PONS_CHAT_LIVE")
        .env_remove("PONS_CLAUDE")
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().expect("start ponsd");
    let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
    let addr = tokio::time::timeout(Duration::from_secs(120), async {
        let mut addr = None;
        while let Some(line) = log.next_line().await.unwrap() {
            if let Some(a) = line.split("remote: listening on http://").nth(1) {
                addr = Some(a.trim().to_owned());
            }
            if line.contains("listening on")
                && let Some(addr) = addr.take()
            {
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

/// A request on ponsd's socket, as a program on this machine sends it.
async fn socket(socket: &Path, repo: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut client = Client::connect(socket).await.unwrap();
    let mut request = json!({ "method": method });
    if !params.is_null() {
        request["params"] = params;
    }
    let request: Request = serde_json::from_value(request).unwrap();
    client.call(Path::new(repo), request).await
}

/// A request over `/v1/rpc`: its status and body.
async fn rpc(addr: &str, token: &str, repo: &str, method: &str, params: Value) -> (u16, Value) {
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

#[tokio::test]
async fn ponsd_checks_the_general_chats_messages_before_queueing() {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };
    let root = base.join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&base.join("lanes")).unwrap();
    drop(repo);
    pons_core::registry::add(&root, Some("demo")).unwrap();
    let project = root.to_string_lossy().into_owned();
    let ipad = pons_core::remote::create_token("ipad", Scope::Admin)
        .unwrap()
        .token;

    let bin = base.join("bin");
    let out = base.join("fake-out");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(bin.join("claude"))
        .status()
        .unwrap();
    let path = format!("{}:{}", bin.display(), pons_testkit::base_path());
    let sock: PathBuf = base.join("ponsd.sock");
    let (mut daemon, addr) = ponsd(&home, &sock, &path, &out).await;

    // Sidebar and inbox polling must leave a fresh profile without General.
    for (method, params) in [
        ("chat_status", Value::Null),
        ("chat_log", json!({})),
        ("general_waiting", Value::Null),
        ("general_watches", Value::Null),
        ("general_status", Value::Null),
    ] {
        socket(&sock, GENERAL, method, params).await.unwrap();
        assert!(!home.join("general").exists(), "{method}");
    }
    // Legacy clients opening the transcript get the same non-creating read.
    let opened = socket(&sock, GENERAL, "chat_open", json!({}))
        .await
        .unwrap();
    assert_eq!(opened["created"], false);
    assert_eq!(opened["status"]["history_only"], true);
    let refusal = socket(&sock, GENERAL, "mcp_connection_tools", Value::Null)
        .await
        .unwrap_err();
    assert!(
        refusal.contains("history cannot use MCP connections"),
        "{refusal}"
    );
    assert!(!home.join("general").exists());
    let got = async |text: &str| {
        let log = socket(&sock, &project, "chat_log", json!({ "limit": 1000 }))
            .await
            .unwrap();
        let status = socket(&sock, &project, "chat_status", Value::Null)
            .await
            .unwrap();
        log["entries"].to_string().contains(text) || status["queue"].to_string().contains(text)
    };

    // Unwatched: refused before anything is queued, on the socket and over
    // `/v1/rpc` (whose token isn't one of the owner's machines, so it stays
    // the agent it says it is), by `chat_send` and `general_send`.
    for from in ["agent:general-chat", "agent:general-chat@opus"] {
        let sends = [
            (
                project.as_str(),
                "chat_send",
                json!({ "text": format!("chat_send {from}"), "from": from }),
            ),
            (
                GENERAL,
                "general_send",
                json!({ "repo": project, "text": format!("general_send {from}"), "from": from }),
            ),
        ];
        for (repo, method, params) in sends {
            let e = socket(&sock, repo, method, params.clone())
                .await
                .unwrap_err();
            assert!(e.contains("isn't watched"), "socket {method}: {e}");
            let (_, body) = rpc(&addr, &ipad, repo, method, params).await;
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("isn't watched")),
                "rpc {method}: {body}"
            );
        }
        for text in [format!("chat_send {from}"), format!("general_send {from}")] {
            assert!(!got(&text).await, "{text}: nothing was queued");
        }
    }
    // No request says it was relayed by the machine General lives on.
    let says_relayed =
        json!({ "text": "says relayed", "from": "agent:general-chat", "general_relay": true });
    assert!(
        socket(&sock, &project, "chat_send", says_relayed.clone())
            .await
            .is_err()
    );
    let (_, body) = rpc(&addr, &ipad, &project, "chat_send", says_relayed).await;
    assert!(body["error"].is_string(), "{body}");
    assert!(!got("says relayed").await);

    // The owner's own messages go.
    socket(
        &sock,
        &project,
        "chat_send",
        json!({ "text": "owner on the socket" }),
    )
    .await
    .unwrap();
    let (status, body) = rpc(
        &addr,
        &ipad,
        &project,
        "chat_send",
        json!({ "text": "owner over rpc" }),
    )
    .await;
    assert!(status == 200 && body["error"].is_null(), "{body}");
    assert!(got("owner on the socket").await && got("owner over rpc").await);

    // Watched: the general chat's go without asking, by either path.
    socket(
        &sock,
        GENERAL,
        "general_watch",
        json!({ "repos": [project], "instructions": "x", "by": "human:me" }),
    )
    .await
    .unwrap();
    socket(
        &sock,
        &project,
        "chat_send",
        json!({ "text": "watched socket", "from": "agent:general-chat" }),
    )
    .await
    .unwrap();
    let (status, body) = rpc(
        &addr,
        &ipad,
        &project,
        "chat_send",
        json!({ "text": "watched rpc", "from": "agent:general-chat" }),
    )
    .await;
    assert!(status == 200 && body["error"].is_null(), "{body}");
    assert!(got("watched socket").await && got("watched rpc").await);
    let log = socket(&sock, &project, "chat_log", json!({ "limit": 1000 }))
        .await
        .unwrap();
    let from_rpc = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == "watched rpc")
        .unwrap_or_else(|| panic!("{log}"))
        .clone();
    assert_eq!(from_rpc["from"], "agent:general-chat", "{from_rpc}");

    daemon.kill().await.unwrap();
}
