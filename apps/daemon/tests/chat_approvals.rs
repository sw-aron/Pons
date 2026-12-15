//! Chat approvals through `ponsd` (#68): answering over remote needs
//! maintainer (and owner for a protected-paths approval), the answerer is
//! the authenticated device, runs can't file requests over remote, and
//! requests and answers go out as `chat` events on `/v1/events`.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process and for ponsd.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{ApprovalRequest, Client, Request};
use pons_core::permissions::{Principal, Role};
use pons_core::remote::Scope;
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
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

fn request(category: &str, tool: &str, summary: &str) -> ApprovalRequest {
    ApprovalRequest {
        category: category.into(),
        tool: tool.into(),
        input: json!({ "command": "npm install" }),
        summary: summary.into(),
        requester: "chat".into(),
        // The test process waits for it.
        waiter_pid: std::process::id(),
        ..Default::default()
    }
}

#[tokio::test]
async fn approvals_are_answered_over_remote_with_the_right_role() {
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
    let maintainer = pons_core::remote::create_token("laptop", Scope::Write).unwrap();
    pons_core::permissions::set_role(&Principal::Token("laptop".into()), Role::Maintainer, None)
        .unwrap();
    let contributor = pons_core::remote::create_token("phone", Scope::Write).unwrap();
    pons_core::permissions::set_role(&Principal::Token("phone".into()), Role::Contributor, None)
        .unwrap();

    let socket = tmp.path().join("ponsd.sock");
    let mut cmd = tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    cmd.arg("--socket")
        .arg(&socket)
        .arg("--http")
        .arg("127.0.0.1:0")
        .env("PONS_HOME", &home)
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut daemon = cmd.spawn().expect("start ponsd");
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

    // A run on the host files a request through the socket (as `pons mcp`
    // does); remote callers can't.
    let mut client = Client::connect(&socket).await.unwrap();
    let tool = client
        .call(
            &root,
            Request::ChatApprovalRequest {
                request: request("tool", "Bash", "run `npm install`"),
            },
        )
        .await
        .unwrap();
    assert_eq!(tool["id"], 1);
    assert_eq!(tool["status"], "pending");
    let (status, body) = rpc(
        &addr,
        &owner.token,
        &root,
        "chat_approval_request",
        json!({ "category": "tool", "tool": "Bash", "summary": "x", "requester": "chat" }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    // Door-less policy checks are host-only too, even for an owner token.
    let (status, body) = rpc(
        &addr,
        &owner.token,
        &root,
        "chat_tool_policy",
        json!({ "session_id": "unknown", "tool": "pons_status", "input": {} }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = rpc(
        &addr, &owner.token, &root, "chat_approval_cancel",
        json!({"session_id":"unknown", "id":1, "created_at":tool["created_at"], "waiter_pid":std::process::id()}),
    ).await;
    assert_eq!(status, 403, "{body}");
    // So do MCP connections' tools (L127): their servers and tokens aren't
    // reached over remote access, not even by the owner's device.
    for (method, params) in [
        ("mcp_connection_tools", Value::Null),
        (
            "mcp_connection_call",
            json!({ "tool": "docs__search", "arguments": {} }),
        ),
    ] {
        let (status, body) = rpc(&addr, &owner.token, &root, method, params).await;
        assert_eq!(status, 403, "{method}: {body}");
        assert!(body.to_string().contains("remote access"), "{body}");
    }

    // The app on this machine sees every project's at once (L119); over
    // remote each repo is asked, with the caller's role there.
    let general = Path::new("@general");
    let all = client.call(general, Request::GeneralWaiting).await.unwrap();
    assert_eq!(all[0]["repo"], root.to_string_lossy().as_ref());
    assert_eq!(all[0]["approvals"], json!([tool]));
    let (status, body) = rpc(&addr, &owner.token, general, "general_waiting", Value::Null).await;
    assert_eq!(status, 403, "{body}");
    // The general chat's agent answers nothing, on the socket either.
    for params in [
        json!({ "id": 1, "allow": true, "by": "agent:general-chat@opus" }),
        json!({ "id": 1, "allow": false, "by": "agent:general-chat" }),
    ] {
        let request =
            serde_json::from_value(json!({ "method": "chat_answer", "params": params })).unwrap();
        let refused = client.call(&root, request).await.unwrap_err().to_string();
        assert!(refused.contains("only a person"), "{refused}");
    }

    // Anyone who can read sees it.
    let (status, body) = rpc(
        &addr,
        &contributor.token,
        &root,
        "chat_approvals",
        json!({}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"][0]["summary"], "run `npm install`");
    let (status, body) = rpc(&addr, &contributor.token, &root, "chat_status", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["approvals"][0]["id"], 1);

    // Answering lets the run act: maintainer. The answerer is the device.
    let (status, body) = rpc(
        &addr,
        &contributor.token,
        &root,
        "chat_answer",
        json!({ "id": 1, "allow": true }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = rpc(
        &addr,
        &maintainer.token,
        &root,
        "chat_answer",
        json!({ "id": 1, "allow": true, "by": "human:spoofed" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["status"], "allowed");
    assert_eq!(body["result"]["answered_by"], "human:laptop");

    // Approving a protected-paths landing is an owner's.
    let protected = client
        .call(
            &root,
            Request::ChatApprovalRequest {
                request: request(
                    "protected_paths",
                    "pons_land",
                    "land api, which changes protected paths",
                ),
            },
        )
        .await
        .unwrap();
    let id = protected["id"].as_u64().unwrap();
    let (status, body) = rpc(
        &addr,
        &maintainer.token,
        &root,
        "chat_answer",
        json!({ "id": id, "allow": true }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = rpc(
        &addr,
        &owner.token,
        &root,
        "chat_answer",
        json!({ "id": id, "allow": false, "message": "not yet" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["status"], "denied");
    assert_eq!(body["result"]["answered_by"], "human:ipad");

    // The approval mode is the owner's (#144): a maintainer can't change
    // it, the owner can, and it's recorded as the device whichever person
    // `by` names. An agent claim stays the agent's, even on the owner's
    // token, and is refused with nothing changed (L117).
    let (status, body) = rpc(
        &addr,
        &maintainer.token,
        &root,
        "chat_mode",
        json!({ "mode": "full" }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = rpc(
        &addr,
        &owner.token,
        &root,
        "chat_mode",
        json!({ "mode": "full", "by": "agent:main-chat" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let refused = body["error"].as_str().unwrap_or_default();
    assert!(refused.contains("only a person"), "{body}");
    assert!(refused.contains("agent:main-chat"), "{body}");
    let (_, body) = rpc(&addr, &owner.token, &root, "chat_status", Value::Null).await;
    assert!(body["result"]["approval_mode_chosen"].is_null(), "{body}");
    let (status, body) = rpc(
        &addr,
        &owner.token,
        &root,
        "chat_mode",
        json!({ "mode": "ask", "by": "human:someone-else" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["approval_mode"], "ask");
    assert_eq!(body["result"]["approval_mode_chosen"], "ask");
    let (status, body) = rpc(&addr, &contributor.token, &root, "chat_status", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["approval_mode"], "ask");
    // The default mode in the agent settings is the owner's too.
    let op = |token: &str, key: &str| {
        let body = json!({ "key": key, "value": "full" }).to_string();
        let addr = addr.clone();
        let token = token.to_owned();
        async move {
            let mut stream = TcpStream::connect(&addr).await.unwrap();
            let req = format!(
                "POST /v1/op/agent_config_set HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.unwrap();
            let text = String::from_utf8_lossy(&raw).into_owned();
            text.split(' ').nth(1).unwrap().parse::<u16>().unwrap()
        }
    };
    assert_eq!(op(&maintainer.token, "approval_mode").await, 403);
    assert_eq!(op(&owner.token, "approval_mode").await, 200);
    assert_eq!(
        pons_core::agent_settings::load(None).unwrap().approval_mode,
        pons_core::agent_settings::ApprovalMode::Full
    );

    // Requests and answers went out as events.
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(line) = events.next_line().await.unwrap() {
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            let event: Value = serde_json::from_str(data).unwrap();
            if event["type"] != "chat" {
                continue;
            }
            if let Some(kind @ ("approval_request" | "approval_answer")) = event["event"].as_str() {
                seen.push((kind.to_owned(), event["approval"]["id"].as_u64().unwrap()));
                if seen.len() == 4 {
                    return;
                }
            }
        }
    })
    .await
    .expect("approval events arrive");
    assert_eq!(
        seen,
        [
            ("approval_request".to_owned(), 1),
            ("approval_answer".to_owned(), 1),
            ("approval_request".to_owned(), id),
            ("approval_answer".to_owned(), id),
        ]
    );

    // The transcript has a request and an answer entry for each.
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
    let kinds: Vec<&str> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "approval_request",
            "approval_answer",
            "approval_request",
            "approval_answer",
            "notice"
        ]
    );
    let notice = log["entries"][4]["text"].as_str().unwrap();
    assert!(notice.contains("Ask, set by ipad"), "{notice}");

    // A question (AskUserQuestion, #157): the phone answers it with
    // chat_answer + answers; allow without answers is refused.
    let mut ask = request("question", "AskUserQuestion", "ask: Which database?");
    ask.input = json!({ "questions": [{
        "question": "Which database?", "header": "DB", "multiSelect": false,
        "options": [{ "label": "Postgres", "description": "" }, { "label": "SQLite", "description": "" }]
    }] });
    let question = client
        .call(&root, Request::ChatApprovalRequest { request: ask })
        .await
        .unwrap();
    let qid = question["id"].as_u64().unwrap();
    let (status, body) = rpc(
        &addr,
        &maintainer.token,
        &root,
        "chat_answer",
        json!({ "id": qid, "allow": true }),
    )
    .await;
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("answer every question")),
        "{status} {body}"
    );
    let (status, body) = rpc(
        &addr,
        &contributor.token,
        &root,
        "chat_answer",
        json!({ "id": qid, "allow": true, "answers": { "1": "SQLite" } }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = rpc(
        &addr,
        &maintainer.token,
        &root,
        "chat_answer",
        json!({ "id": qid, "allow": true, "always": true, "answers": { "1": "SQLite" } }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["status"], "allowed");
    assert_eq!(body["result"]["always"], false);
    assert_eq!(body["result"]["answers"]["Which database?"], "SQLite");
    assert_eq!(body["result"]["answered_by"], "human:laptop");
    // The General card uses the collected project route and the same answer
    // request as the project card. Both choices settle every reader, and
    // only Always stores a rule, in the requesting chat/lane of that repo.
    // The canonical workspace, as the daemon keys General's chat: `dir()`
    // under a symlinked temp dir (macOS /var) would read an empty state.
    let general_root = pons_api::chat::general::ensure().unwrap();
    let general_rules = pons_api::chat::approvals::always_allowed(&general_root, None);
    for lane in [None, Some("worker")] {
        for always in [false, true] {
            let mut ask = request("tool", "WebFetch", "fetch project documentation");
            ask.input = json!({ "url": "https://example.com/docs" });
            ask.requester = if lane.is_some() { "agent" } else { "chat" }.into();
            ask.lane = lane.map(str::to_owned);
            let pending = client
                .call(&root, Request::ChatApprovalRequest { request: ask })
                .await
                .unwrap();
            let collected = client.call(general, Request::GeneralWaiting).await.unwrap();
            let project = collected
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["repo"] == root.to_string_lossy().as_ref())
                .unwrap();
            assert_eq!(project["approvals"], json!([pending]));
            let route = Path::new(project["repo"].as_str().unwrap());
            let answer = serde_json::from_value(json!({
                "method": "chat_answer",
                "params": { "id": pending["id"], "allow": true, "always": always,
                    "asked_at": pending["created_at"], "by": "human:owner" }
            }))
            .unwrap();
            let settled = client.call(route, answer).await.unwrap();
            assert_eq!(settled["status"], "allowed");
            assert_eq!(settled["always"], always);

            // These read the file afresh, as a later prompt does. The chat
            // and the lane must not acquire each other's rules.
            assert_eq!(
                pons_api::chat::approvals::always_allowed(&root, lane)
                    .contains(&"WebFetch".to_owned()),
                always
            );
            assert!(
                pons_api::chat::approvals::always_allowed(&root, Some("other-worker")).is_empty()
            );
            assert_eq!(
                pons_api::chat::approvals::always_allowed(&general_root, None),
                general_rules
            );
            if lane.is_some() {
                assert!(pons_api::chat::approvals::always_allowed(&general_root, lane).is_empty());
            }
            if lane.is_none() {
                assert!(
                    pons_api::chat::approvals::always_allowed(&root, Some("worker")).is_empty()
                );
            }

            // General, the project transcript/status, and the phone's RPC
            // lists agree. The answered transcript remains as history.
            let collected = client.call(general, Request::GeneralWaiting).await.unwrap();
            assert!(
                collected
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|p| p["approvals"].as_array().unwrap().is_empty())
            );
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
            assert!(log["status"]["approvals"].as_array().unwrap().is_empty());
            assert!(log["entries"].as_array().unwrap().iter().any(|e| e["kind"]
                == "approval_answer"
                && e["id"] == pending["id"]
                && e["status"] == "allowed"
                && e["always"] == always));
            for method in ["chat_approvals", "chat_status"] {
                let params = if method == "chat_status" {
                    Value::Null
                } else {
                    json!({})
                };
                let (status, body) = rpc(&addr, &owner.token, &root, method, params).await;
                assert_eq!(status, 200, "{body}");
                let list = if method == "chat_status" {
                    &body["result"]["approvals"]
                } else {
                    &body["result"]
                };
                assert!(list.as_array().unwrap().is_empty(), "{body}");
            }
        }
    }
    let _ = daemon.kill().await;
}
