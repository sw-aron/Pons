//! Runs the real `ponsd` with its HTTP listener on an ephemeral port and
//! drives it like a remote client: health, tokens, scopes, revocation, the
//! event stream and failed-auth rate limiting.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process (to create tokens and register the repo) and for ponsd.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_core::remote::Scope;
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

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

async fn fixture(tmp: &Path, name: &str) -> PathBuf {
    let root = tmp.join(name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.join(format!("{name}-lanes")))
        .unwrap();
    root
}

/// A minimal HTTP/1.1 client: one request per connection.
async fn http(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&body);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("http response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    // hyper sends fixed-length bodies here (no chunking) for JSON replies.
    let value = serde_json::from_str(body).unwrap_or(Value::String(body.to_owned()));
    (status, value)
}

async fn rpc(
    addr: &str,
    token: Option<&str>,
    repo: &Path,
    method: &str,
    params: Value,
) -> (u16, Value) {
    let auth = token.map(|t| format!("Bearer {t}"));
    let mut headers = Vec::new();
    if let Some(auth) = &auth {
        headers.push(("Authorization", auth.as_str()));
    }
    let mut envelope = json!({ "id": 1, "repo": repo, "method": method });
    if !params.is_null() {
        envelope["params"] = params;
    }
    http(addr, "POST", "/v1/rpc", &headers, Some(&envelope)).await
}

#[tokio::test]
async fn remote_transport_authenticates_and_enforces_scopes() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };
    let root = fixture(tmp.path(), "repo").await;
    let unregistered = fixture(tmp.path(), "other").await;
    pons_core::registry::add(&root, None).unwrap();

    let read = pons_core::remote::create_token("laptop", Scope::Read).unwrap();
    let write = pons_core::remote::create_token("phone", Scope::Write).unwrap();
    let admin = pons_core::remote::create_token("ipad", Scope::Admin).unwrap();
    let file = std::fs::read_to_string(pons_core::remote::tokens_path()).unwrap();
    assert!(!file.contains(&read.token), "token stored in plain text");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(pons_core::remote::tokens_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let socket = tmp.path().join("ponsd.sock");
    let mut child =
        tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")))
            .arg("--socket")
            .arg(&socket)
            .arg("--http")
            .arg("127.0.0.1:0")
            .env("PONS_HOME", &home)
            .env("PONS_NOTIFY_INTERVAL_MS", "100")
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
    // Keep draining the log so ponsd never blocks on a full pipe.
    tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });
    let addr = addr.as_str();

    // Health needs no token.
    let (status, health) = http(addr, "GET", "/v1/health", &[], None).await;
    assert_eq!(status, 200);
    assert_eq!(health["name"], "ponsd");

    // Repository clients cannot enumerate private threads. Paired phones
    // need an owner grant in addition to the device label.
    let paired = |name, scope| {
        pons_core::remote::create_token_with(name, scope, Some(pons_core::remote::PURPOSE_PHONE))
            .unwrap()
    };
    let viewer = paired("guest-phone", Scope::Read);
    let owner = paired("owner-phone", Scope::Admin);
    let params = json!({"operation":{"op":"list"}});
    for token in [&viewer.token, &admin.token] {
        let (status, _) = rpc(addr, Some(token), &root, "chat_threads", params.clone()).await;
        assert_eq!(status, 403);
    }
    let (status, body) = rpc(
        addr,
        Some(&owner.token),
        Path::new(""),
        "chat_threads",
        params,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body["result"].is_array(), "{body}");

    // No token, or a wrong one: 401.
    let (status, body) = rpc(addr, None, &root, "lanes", Value::Null).await;
    assert_eq!(status, 401, "{body}");
    let (status, _) = rpc(addr, Some("pons_nope"), &root, "lanes", Value::Null).await;
    assert_eq!(status, 401);

    // whoami.
    let auth = format!("Bearer {}", read.token);
    let (status, me) = http(addr, "GET", "/v1/whoami", &[("Authorization", &auth)], None).await;
    assert_eq!(status, 200);
    assert_eq!(me["name"], "laptop");
    assert_eq!(me["scope"], "read");

    // The event stream: subscribe with the read token before writing.
    let mut events = TcpStream::connect(addr).await.unwrap();
    events
        .write_all(
            format!("GET /v1/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut events = BufReader::new(events).lines();
    let first = events.next_line().await.unwrap().unwrap();
    assert!(first.contains("200"), "{first}");
    // Let the notification watcher record the repo before anything changes.
    tokio::time::sleep(Duration::from_millis(600)).await;

    // A read token can list lanes but not change anything.
    let (status, lanes) = rpc(addr, Some(&read.token), &root, "lanes", Value::Null).await;
    assert_eq!(status, 200, "{lanes}");
    assert_eq!(lanes["result"], json!([]));
    let (status, body) = rpc(
        addr,
        Some(&read.token),
        &root,
        "land",
        json!({ "lane": "x" }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, _) = rpc(
        addr,
        Some(&read.token),
        &root,
        "lane_new",
        json!({ "name": "x", "intent": "x", "actor": "human:x", "thread": null }),
    )
    .await;
    assert_eq!(status, 403);

    // Remote callers only reach registered repos.
    let (status, body) = rpc(
        addr,
        Some(&write.token),
        &unregistered,
        "lanes",
        Value::Null,
    )
    .await;
    assert_eq!(status, 403, "{body}");

    // A write token can create a lane and land it.
    let (status, lane) = rpc(
        addr,
        Some(&write.token),
        &root,
        "lane_new",
        json!({ "name": "remote", "intent": "add a file from the phone", "actor": "human:phone", "thread": null }),
    )
    .await;
    assert_eq!(status, 200, "{lane}");
    assert!(lane["error"].is_null(), "{lane}");
    let lane_path = PathBuf::from(lane["result"]["path"].as_str().unwrap());
    std::fs::write(lane_path.join("phone.md"), "from the phone\n").unwrap();
    let (_, snap) = rpc(
        addr,
        Some(&write.token),
        &root,
        "snapshot",
        json!({ "lane": "remote" }),
    )
    .await;
    assert!(snap["error"].is_null(), "{snap}");

    // ...but not approve (admin only).
    let (status, body) = rpc(
        addr,
        Some(&write.token),
        &root,
        "approve",
        json!({ "lane": "remote", "actor": "human:someone" }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    // An admin token can, and the approver is the token's device name.
    let (status, approval) = rpc(
        addr,
        Some(&admin.token),
        &root,
        "approve",
        json!({ "lane": "remote", "actor": "human:someone-else" }),
    )
    .await;
    assert_eq!(status, 200, "{approval}");
    assert_eq!(approval["result"]["actor"]["name"], "ipad", "{approval}");

    // Updated phones send the version displayed by their review. The
    // transport keeps it while replacing the claimed actor with the device.
    let (_, review) = rpc(
        addr,
        Some(&admin.token),
        &root,
        "review",
        json!({ "lane": "remote" }),
    )
    .await;
    let version = json!({
        "tree_id": review["result"]["tree_id"],
        "parent_id": review["result"]["base_commit_id"],
    });
    std::fs::write(lane_path.join("phone.md"), "updated from the phone\n").unwrap();
    let (_, stale) = rpc(
        addr,
        Some(&admin.token),
        &root,
        "approve",
        json!({ "lane": "remote", "actor": "human:someone-else", "version": version }),
    )
    .await;
    assert!(
        stale["error"]
            .as_str()
            .unwrap()
            .contains("changed after it was shown"),
        "{stale}"
    );
    let (_, review) = rpc(
        addr,
        Some(&admin.token),
        &root,
        "review",
        json!({ "lane": "remote" }),
    )
    .await;
    let (_, fresh) = rpc(
        addr,
        Some(&admin.token),
        &root,
        "approve",
        json!({ "lane": "remote", "actor": "human:someone-else", "version": {
            "tree_id": review["result"]["tree_id"],
            "parent_id": review["result"]["base_commit_id"],
        }}),
    )
    .await;
    assert!(fresh["error"].is_null(), "{fresh}");
    assert_eq!(fresh["result"]["actor"]["name"], "ipad");

    let (status, landed) = rpc(
        addr,
        Some(&write.token),
        &root,
        "land",
        json!({ "lane": "remote" }),
    )
    .await;
    assert_eq!(status, 200, "{landed}");
    assert!(landed["error"].is_null(), "{landed}");
    assert_eq!(
        git(&root, &["rev-parse", "main"]),
        landed["result"]["commit_id"].as_str().unwrap()
    );

    // The event stream saw the landing.
    let saw_land = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(line) = events.next_line().await.unwrap() {
            if line.contains("\"method\":\"land\"") {
                return line;
            }
        }
        panic!("event stream closed");
    })
    .await
    .expect("land event");
    assert!(saw_land.contains("\"type\":\"request\""), "{saw_land}");
    // ...and the notification watcher reported it.
    let landed_note = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(line) = events.next_line().await.unwrap() {
            if line.contains("\"type\":\"notification\"") && line.contains("\"kind\":\"landed\"") {
                return line;
            }
        }
        panic!("event stream closed");
    })
    .await
    .expect("landed notification");
    assert!(landed_note.contains("\"lane\":\"remote\""), "{landed_note}");

    // Ops: repos and agents need read; agent_start needs write.
    let (status, repos) = http(
        addr,
        "POST",
        "/v1/op/repos",
        &[("Authorization", &auth)],
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 200, "{repos}");
    assert_eq!(repos["result"].as_array().unwrap().len(), 1);
    let (status, _) = http(
        addr,
        "POST",
        "/v1/op/agent_start",
        &[("Authorization", &auth)],
        Some(&json!({ "repo": root, "lane": "a", "task": "t" })),
    )
    .await;
    assert_eq!(status, 403);

    // Revoking takes effect without restarting ponsd.
    pons_core::remote::revoke_token(&read.record.id).unwrap();
    let (status, _) = rpc(addr, Some(&read.token), &root, "lanes", Value::Null).await;
    assert_eq!(status, 401);

    // Repeated failures from one client get 429, even with a good token.
    let mut limited = false;
    for _ in 0..12 {
        let (status, _) = rpc(addr, Some("pons_guess"), &root, "lanes", Value::Null).await;
        if status == 429 {
            limited = true;
            break;
        }
        assert_eq!(status, 401);
    }
    assert!(limited, "failed auth was never rate limited");
    let (status, _) = rpc(addr, Some(&write.token), &root, "lanes", Value::Null).await;
    assert_eq!(status, 429);

    child.kill().await.unwrap();
}
