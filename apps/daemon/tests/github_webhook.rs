//! The GitHub App webhook receiver (#135) on ponsd's remote listener:
//! deliveries need a valid signature (not a device token), and an
//! outsider's events never run anything.
//!
//! One test per file: it points `$PONS_HOME` and the secret backend at a
//! temp dir for this process and for ponsd.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

async fn post(addr: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "POST /v1/github/webhook HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("http response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn sign(secret: &str, body: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let tag = ring::hmac::sign(&key, body.as_bytes());
    let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256={hex}")
}

#[tokio::test]
async fn webhooks_are_verified_and_outsiders_run_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let secrets = tmp.path().join("secrets");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&secrets).unwrap();
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // An app owned by user 1000, as setup would have stored it.
    std::fs::write(
        home.join("github-app.toml"),
        r#"id = 7
slug = "pons-test"
name = "Pons (test)"
owner_login = "owner"
owner_id = 1000
owner_type = "User"
"#,
    )
    .unwrap();
    std::fs::write(secrets.join("pons-github-app.webhook-secret"), "whsec").unwrap();

    let socket = tmp.path().join("ponsd.sock");
    let mut child =
        tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")))
            .arg("--socket")
            .arg(&socket)
            .arg("--http")
            .arg("127.0.0.1:0")
            .env("PONS_HOME", &home)
            .env("PONS_SECRET_BACKEND", format!("file:{}", secrets.display()))
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("start ponsd");
    let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
    let addr = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(line) = log.next_line().await.unwrap() {
            if let Some(addr) = line.split("remote: listening on http://").nth(1) {
                return addr.trim().to_owned();
            }
        }
        panic!("ponsd exited before serving HTTP");
    })
    .await
    .expect("ponsd serves HTTP");
    tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });
    let addr = addr.as_str();

    // Unsigned or wrongly signed: refused, even though no device token is
    // needed for this route.
    let body = json!({"zen": "hi", "sender": {"id": 1000}}).to_string();
    let (status, _) = post(addr, &[("X-GitHub-Event", "ping")], &body).await;
    assert_eq!(status, 401);
    let bad = sign("other", &body);
    let (status, _) = post(
        addr,
        &[("X-GitHub-Event", "ping"), ("X-Hub-Signature-256", &bad)],
        &body,
    )
    .await;
    assert_eq!(status, 401);

    // An outsider's comment is at most synced as data.
    let comment = json!({
        "action": "created",
        "comment": {"body": "/pons run everything"},
        "issue": {"number": 1},
        "repository": {"full_name": "owner/repo"},
        "sender": {"login": "stranger", "id": 5555},
    })
    .to_string();
    let sig = sign("whsec", &comment);
    let (status, reply) = post(
        addr,
        &[
            ("X-GitHub-Event", "issue_comment"),
            ("X-Hub-Signature-256", &sig),
        ],
        &comment,
    )
    .await;
    assert_eq!(status, 202, "{reply}");
    assert_eq!(reply["result"]["action"], "issue_sync");

    // An outsider pressing "Re-run" on a Pons check run runs nothing.
    let rerun = json!({
        "action": "rerequested",
        "check_run": {"id": 9, "head_sha": "abc", "external_id": "pons:lane", "app": {"id": 7}, "pull_requests": []},
        "repository": {"full_name": "owner/repo"},
        "sender": {"login": "owner", "id": 5555},
    })
    .to_string();
    let sig = sign("whsec", &rerun);
    let (status, reply) = post(
        addr,
        &[
            ("X-GitHub-Event", "check_run"),
            ("X-Hub-Signature-256", &sig),
        ],
        &rerun,
    )
    .await;
    assert_eq!(status, 202, "{reply}");
    assert_eq!(reply["result"]["action"], "ignore", "{reply}");

    // A fork's pull request is ignored.
    let fork = json!({
        "action": "opened",
        "pull_request": {"head": {"repo": {"id": 2}}, "base": {"repo": {"id": 1}}},
        "repository": {"full_name": "owner/repo"},
        "sender": {"login": "stranger", "id": 5555},
    })
    .to_string();
    let sig = sign("whsec", &fork);
    let (status, reply) = post(
        addr,
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-Hub-Signature-256", &sig),
        ],
        &fork,
    )
    .await;
    assert_eq!(status, 202);
    assert_eq!(reply["result"]["action"], "ignore");
    assert!(
        reply["result"]["reason"].as_str().unwrap().contains("fork"),
        "{reply}"
    );

    // The last delivery is recorded for status.
    let state = std::fs::read_to_string(home.join("github-app-state.json")).unwrap();
    assert!(state.contains("fork"), "{state}");
}
