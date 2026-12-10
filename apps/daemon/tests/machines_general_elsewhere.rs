//! General directs projects on the owner's other machines (L117, release B
//! part 2): two real `ponsd`s on a made-up tailnet; General lives on the
//! mini and the project is on the MacBook. The mini's General sees it,
//! messages its chat and hears the answer, reads its log, watches it, and
//! is told plainly when the MacBook is away or kept out. Nothing reaches the
//! mini's General through the MacBook, or the MacBook's projects through
//! anything but the mini's own socket. Agents are fakes.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::Path;
use std::time::Duration;

use pons_api::machines;
use pons_api::{Client, Request};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes, wait_for};

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

const GENERAL: &str = "@general";

/// A fake Claude Code, and quick event batches and looks.
fn equip(m: &mut Machine) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = m.dir.join("bin");
    let out = m.dir.join("fake-out");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
    std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), pons_testkit::base_path());
    m.env = [
        ("PATH", path.as_str()),
        ("FAKE_OUT", out.to_str().unwrap()),
        ("PONS_CHAT_EVENT_BATCH_MS", "200"),
        ("PONS_NOTIFY_INTERVAL_MS", "200"),
        ("PONS_GENERAL_FOLLOW_MS", "200"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec();
}

/// As a program on the machine itself asks, over its socket.
async fn try_there(m: &Machine, repo: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut client = Client::connect(&m.dir.join("sock")).await.unwrap();
    let mut request = json!({ "method": method });
    if !params.is_null() {
        request["params"] = params;
    }
    let request: Request = serde_json::from_value(request).unwrap();
    client.call(Path::new(repo), request).await
}

async fn there(m: &Machine, repo: &str, method: &str, params: Value) -> Value {
    match try_there(m, repo, method, params).await {
        Ok(v) => v,
        Err(e) => panic!("{method}: {e}"),
    }
}

/// Wait up to a minute.
async fn eventually(what: &str, mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..600 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The mini's General's transcript.
async fn general_log(mini: &Machine) -> String {
    there(mini, GENERAL, "chat_log", json!({"limit": 1000})).await["entries"].to_string()
}

/// What the mini knows of the MacBook.
fn mini_sees_book(mini: &Machine) -> Value {
    let text = std::fs::read_to_string(mini.home().join("machines.json")).unwrap_or_default();
    let cache: Value = serde_json::from_str(&text).unwrap_or_default();
    cache["machines"]
        .as_array()
        .and_then(|all| all.iter().find(|m| m["id"] == "nBook").cloned())
        .unwrap_or_default()
}

/// The answers the mini's General waits for (by project).
fn awaiting(mini: &Machine) -> serde_json::Map<String, Value> {
    for dir in std::fs::read_dir(mini.home().join("chat")).unwrap() {
        let text = std::fs::read_to_string(dir.unwrap().path().join("chat.json"));
        let state: Value = serde_json::from_str(&text.unwrap_or_default()).unwrap_or_default();
        if state["repo"]
            .as_str()
            .is_some_and(|r| r.ends_with("general"))
        {
            return state["awaiting"].as_object().cloned().unwrap_or_default();
        }
    }
    panic!("the mini has no General");
}

fn lives_on(m: &Machine, node: &str) -> bool {
    std::fs::read_to_string(m.home().join("general-home.toml"))
        .is_ok_and(|text| text.contains(&format!("node = \"{node}\"")))
}

fn book_in_overview(overview: &Value) -> Value {
    overview
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "nBook")
        .unwrap_or_else(|| panic!("{overview}"))
        .clone()
}

/// A made-up ponsd on the MacBook's port.
#[derive(Clone)]
enum Fake {
    /// From the release before this (0.2.16): one General, but it takes
    /// whatever a machine sends as the owner's.
    Older,
    /// This release, whose project chat takes a message and answers `delay`
    /// later (as `ChatSent` with `status`), counting them in `got`.
    Slow {
        status: Value,
        delay: Duration,
        got: std::sync::Arc<std::sync::atomic::AtomicU64>,
    },
}

async fn older_ponsd(port: u16, project: &str) -> tokio::task::JoinHandle<()> {
    fake_ponsd(port, project, Fake::Older).await
}

async fn fake_ponsd(port: u16, project: &str, fake: Fake) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let repos = json!([{"path": project, "name": "project", "added_at": 1}]);
    let sent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(100));
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (repos, fake, sent) = (repos.clone(), fake.clone(), sent.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(b) => head.push(b),
                        Err(_) => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok());
                let mut body = vec![0; length.unwrap_or(0)];
                let _ = stream.read_exact(&mut body).await;
                let (version, directed) = match fake {
                    Fake::Older => ("0.2.16", false),
                    Fake::Slow { .. } => ("0.2.99", true),
                };
                let body: Value = serde_json::from_slice(&body).unwrap_or_default();
                let reply = match (head.split(' ').nth(1).unwrap(), &fake) {
                    ("/v1/health", _) => json!({"name": "ponsd", "version": version, "ok": true}),
                    ("/v1/peers/enroll", _) => json!({"token": "pons_fake", "node": "nBook"}),
                    ("/v1/peers/exclusions", _) => json!({"node": "nBook", "claims": [],
                        "general": {"first_used": null, "home": null, "directed": directed}}),
                    ("/v1/op/repos", _) => json!({"result": repos}),
                    ("/v1/rpc", Fake::Slow { status, delay, got })
                        if body["method"] == "chat_send" =>
                    {
                        got.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        tokio::time::sleep(*delay).await;
                        let id = sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        json!({"result": {"id": id, "queued": false, "status": status}})
                    }
                    (path, _) => json!({"error": format!("{path}?")}),
                }
                .to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    })
}

#[tokio::test]
async fn general_directs_a_project_on_another_machine() {
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let mini_node = node("nMini", "mini", "100.64.0.1");
    let book_node = node("nBook", "macbook", "100.64.0.2");
    let mut mini = Machine::new(&base, "mini", &mini_node, std::slice::from_ref(&book_node));
    let mut book = Machine::new(&base, "book", &book_node, &[mini_node]);
    equip(&mut mini);
    equip(&mut book);
    let net = routes(&[("100.64.0.1", mini.port), ("100.64.0.2", book.port)]);
    // This process is the MacBook's app, where it acts as one.
    // SAFETY: as above.
    unsafe {
        for var in tailnet::RUN_ENV {
            std::env::remove_var(var);
        }
        std::env::set_var("PONS_HOME", book.home());
        std::env::set_var("PONS_SOCKET", book.dir.join("sock"));
        std::env::set_var("PONS_DAEMON", "require");
        std::env::set_var("PONS_TEST_TAILNET", &net);
        std::env::set_var("PONS_TAILSCALE_CLI", book.tailscale.cli());
        std::env::set_var(
            "PONS_SECRET_BACKEND",
            format!("file:{}", book.dir.join("keychain").display()),
        );
    }
    // One project on the mini, where General lives (made before the
    // MacBook's list below is written).
    let mini_project = base.join("mini-project");
    std::fs::create_dir(&mini_project).unwrap();
    pons_engine::PonsRepo::init(&mini_project).await.unwrap();
    let mini_project = mini_project.to_str().unwrap().to_owned();
    std::fs::write(
        mini.home().join("repos.toml"),
        format!("[[repo]]\npath = {mini_project:?}\nname = \"mini-project\"\nadded_at = 1\n"),
    )
    .unwrap();
    // The project is on the MacBook.
    let project = base.join("project");
    std::fs::create_dir(&project).unwrap();
    pons_engine::PonsRepo::init(&project).await.unwrap();
    let project = project.to_str().unwrap().to_owned();
    std::fs::write(
        book.home().join("repos.toml"),
        format!("[[repo]]\npath = {project:?}\nname = \"project\"\nadded_at = 1\n"),
    )
    .unwrap();
    let reference = format!("@machine:nBook:{project}");

    // General is used on the mini first, so it lives there.
    mini.start(&net, 200).await;
    book.start(&net, 200).await;
    there(&mini, GENERAL, "chat_send", json!({"text": "hello"})).await;
    wait_for("both to settle on the mini", || {
        lives_on(&mini, "nMini") && lives_on(&book, "nMini")
    })
    .await;
    eventually("the mini to see the MacBook's project", async || {
        let b = mini_sees_book(&mini);
        b["state"] == "connected" && b["repos"].to_string().contains(&project)
    })
    .await;

    // Every machine's projects, from the mini's socket only.
    let overview = there(&mini, GENERAL, "general_machines", Value::Null).await;
    let b = book_in_overview(&overview);
    assert_eq!(
        (b["name"].as_str(), b["state"].as_str()),
        (Some("macbook"), Some("connected")),
        "{b}"
    );
    assert!(b.get("error").is_none(), "{b}");
    let p = &b["repos"][0];
    assert_eq!(p["path"], reference.as_str(), "{b}");
    assert_eq!(p["path_there"], project.as_str());
    assert_eq!(
        (p["name"].as_str(), p["watched"].as_bool()),
        (Some("project"), Some(false))
    );
    // The MacBook isn't where General lives.
    let e = try_there(&book, GENERAL, "general_machines", Value::Null)
        .await
        .unwrap_err();
    assert!(e.contains("General lives on mini"), "{e}");
    let e = try_there(
        &book,
        GENERAL,
        "general_send",
        json!({"repo": format!("@machine:nMini:{project}"), "text": "x"}),
    )
    .await
    .unwrap_err();
    assert!(
        e.contains("project") || e.contains("General lives on mini"),
        "{e}"
    );

    // A message to its chat, as General sends it. The project isn't
    // watched: not without the owner's yes, whatever path it comes by.
    let ask_general =
        json!({"repo": reference, "text": "what's left?", "from": "agent:general-chat@x"});
    let e = try_there(&mini, GENERAL, "general_send", ask_general.clone())
        .await
        .unwrap_err();
    assert!(e.contains("isn't watched"), "{e}");
    let log = there(&book, &project, "chat_log", json!({"limit": 50})).await;
    assert!(
        !log.to_string().contains("what's left?"),
        "nothing sent: {log}"
    );
    // The owner allows this message (as pons_general_send asks); it goes, once.
    let allow = json!({"category": "tool", "tool": "mcp__pons__pons_general_send",
        "input": {"repo": reference, "message": "what's left?"},
        "summary": "message project", "requester": "chat", "waiter_pid": std::process::id()});
    let asked = there(&mini, GENERAL, "chat_approval_request", allow).await;
    let answer = json!({"id": asked["id"], "allow": true, "asked_at": asked["created_at"]});
    there(&mini, GENERAL, "chat_answer", answer).await;
    let sent = there(&mini, GENERAL, "general_send", ask_general.clone()).await;
    assert_eq!(sent["repo"]["path"], reference.as_str(), "{sent}");
    assert_eq!(sent["repo"]["machine"], "macbook", "{sent}");
    assert_eq!(sent["watched"], false, "{sent}");
    let id = sent["id"].as_u64().unwrap();
    let log = there(&book, &project, "chat_log", json!({"limit": 50})).await;
    let user = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["seq"] == id)
        .unwrap_or_else(|| panic!("{log}"))
        .clone();
    assert_eq!(user["from"], "agent:general-chat@x", "{user}");
    assert!(
        user["text"]
            .as_str()
            .unwrap()
            .starts_with("[From the general chat] what's left?")
    );
    let answered = format!("answered your message {id}: done");
    eventually("General to hear the answer", async || {
        general_log(&mini).await.contains(&answered)
    })
    .await;
    let log = general_log(&mini).await;
    assert!(log.contains("project on macbook"), "{log}");
    assert_eq!(log.matches(&answered).count(), 1, "once: {log}");
    let e = try_there(&mini, GENERAL, "general_send", ask_general)
        .await
        .unwrap_err();
    assert!(e.contains("isn't watched"), "the yes was used up: {e}");
    // What the project's chat says of itself, for the made-up MacBook below.
    let book_status = there(&book, &project, "chat_status", Value::Null).await;
    // Only General (or a person) sends this, never another agent.
    let e = try_there(
        &mini,
        GENERAL,
        "general_send",
        json!({"repo": reference, "text": "thanks", "from": "agent:someone"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("only the general chat or a person"), "{e}");

    // Reading its chat: the log and the status, nothing else.
    let read = |request: Value| json!({"repo": reference, "request": request});
    let log = there(
        &mini,
        GENERAL,
        "general_remote",
        read(json!({"method": "chat_log", "params": {"limit": 50}})),
    )
    .await;
    assert!(
        log["entries"]
            .to_string()
            .contains("[From the general chat]"),
        "{log}"
    );
    let status = there(
        &mini,
        GENERAL,
        "general_remote",
        read(json!({"method": "chat_status"})),
    )
    .await;
    assert_eq!(status["repo"], project.as_str(), "{status}");
    for method in [
        "chat_answer",
        "chat_send",
        "chat_run",
        "chat_mode",
        "approve",
    ] {
        let e = try_there(
            &mini,
            GENERAL,
            "general_remote",
            read(json!({"method": method, "params": {}})),
        )
        .await
        .unwrap_err();
        assert!(e.contains("only reads"), "{method}: {e}");
    }

    // Watching it: what it asks the owner reaches General, named as the
    // owner's to answer.
    let w = there(
        &mini,
        GENERAL,
        "general_watch",
        json!({"repos": [reference], "instructions": "tell me what it needs", "by": "human:me"}),
    )
    .await;
    assert_eq!(w["repos"][0]["path"], reference.as_str(), "{w}");
    assert_eq!(w["repos"][0]["machine"], "macbook", "{w}");
    let overview = there(&mini, GENERAL, "general_machines", Value::Null).await;
    assert_eq!(book_in_overview(&overview)["repos"][0]["watched"], true);
    // The mini follows the MacBook's events from the next look.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let ask = json!({"category": "tool", "tool": "Bash", "input": {"command": "npm i"},
        "summary": "run npm i", "requester": "chat", "waiter_pid": std::process::id()});
    let asked = there(&book, &project, "chat_approval_request", ask).await;
    eventually("General to hear what the project asks", async || {
        general_log(&mini)
            .await
            .contains("asks the owner to allow: run npm i")
    })
    .await;
    let log = general_log(&mini).await;
    assert!(log.contains("the owner answers it, not you"), "{log}");
    assert!(log.contains("tell me what it needs"), "{log}");
    // Answering stays the owner's: only on that machine, by a person.
    let answer = json!({"id": asked["id"], "allow": false, "asked_at": asked["created_at"]});
    there(&book, &project, "chat_answer", answer).await;
    let left = there(
        &mini,
        GENERAL,
        "general_unwatch",
        json!({"repos": [reference]}),
    )
    .await;
    assert_eq!(left, json!([]));

    // A machine being the owner's isn't the owner's yes. From the MacBook,
    // which isn't where General lives, General's message to a project on
    // the mini (General's own machine) stays General's and is checked there
    // like one sent there: by `general_send` and by an ordinary `chat_send`,
    // which only General's home may relay unchecked. Nothing is queued.
    for (repo, method, text) in [
        (GENERAL, "general_send", "the book's general_send"),
        (mini_project.as_str(), "chat_send", "relayed by the book"),
    ] {
        let mut params = json!({"text": text, "from": "agent:general-chat@x"});
        if method == "general_send" {
            params["repo"] = mini_project.as_str().into();
        }
        let request = json!({"method": method, "params": params});
        let e = machines::rpc("nMini", repo, &request).await.unwrap_err();
        assert!(e.contains("isn't watched"), "{method}: {e}");
    }
    let mini_log = || async {
        let log = there(&mini, &mini_project, "chat_log", json!({"limit": 100})).await;
        let status = there(&mini, &mini_project, "chat_status", Value::Null).await;
        format!("{} {}", log["entries"], status["queue"])
    };
    let log = mini_log().await;
    for not in ["the book's general_send", "relayed by the book"] {
        assert!(!log.contains(not), "nothing queued: {log}");
    }
    // The owner's own message from the MacBook goes, as the owner's.
    let request = json!({"method": "chat_send", "params": {"text": "owner from the book"}});
    machines::rpc("nMini", &mini_project, &request)
        .await
        .unwrap();
    let log = there(&mini, &mini_project, "chat_log", json!({"limit": 100})).await;
    let owner = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == "owner from the book")
        .unwrap_or_else(|| panic!("{log}"))
        .clone();
    assert!(
        owner["from"].as_str().unwrap().starts_with("human:"),
        "{owner}"
    );

    // Nothing of this goes through another machine: the MacBook's app (this
    // process) asking the mini is refused.
    for (method, params) in [
        ("general_machines", Value::Null),
        (
            "general_send",
            json!({"repo": reference, "text": "via the mini"}),
        ),
        ("general_remote", read(json!({"method": "chat_log"}))),
        (
            "general_watch",
            json!({"repos": [reference], "instructions": "x"}),
        ),
    ] {
        let mut request = json!({ "method": method });
        if !params.is_null() {
            request["params"] = params;
        }
        let e = machines::rpc("nMini", GENERAL, &request).await.unwrap_err();
        assert!(e.contains("only by General"), "{method}: {e}");
    }
    let log = there(&book, &project, "chat_log", json!({"limit": 100})).await;
    assert!(!log.to_string().contains("via the mini"), "{log}");

    // Away: a clear error, nothing kept or done here instead.
    book.stop().await;
    eventually("the mini to see the MacBook away", async || {
        mini_sees_book(&mini)["state"] == "offline"
    })
    .await;
    let e = try_there(
        &mini,
        GENERAL,
        "general_send",
        json!({"repo": reference, "text": "lost"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e, "macbook is offline");
    let e = try_there(
        &mini,
        GENERAL,
        "general_remote",
        read(json!({"method": "chat_status"})),
    )
    .await
    .unwrap_err();
    assert_eq!(e, "macbook is offline");
    let e = try_there(
        &mini,
        GENERAL,
        "general_watch",
        json!({"repos": [reference], "instructions": "x"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e, "macbook is offline");
    let overview = there(&mini, GENERAL, "general_machines", Value::Null).await;
    let b = book_in_overview(&overview);
    assert_eq!(b["error"], "macbook is offline", "{b}");
    assert_eq!(b["repos"][0]["path"], reference.as_str(), "last known: {b}");
    assert!(b["repos"][0]["chat"].is_null(), "{b}");
    // A project nobody has: told so.
    let e = try_there(
        &mini,
        GENERAL,
        "general_send",
        json!({"repo": "@machine:nBook:/nowhere", "text": "x"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("has no project"), "{e}");

    // An older Pons there would take General's message for the owner's own
    // word: General doesn't direct its projects.
    let older = older_ponsd(book.port, &project).await;
    eventually("the mini to reach the older MacBook", async || {
        let b = mini_sees_book(&mini);
        b["state"] == "connected" && b["version"] == "0.2.16"
    })
    .await;
    let e = try_there(
        &mini,
        GENERAL,
        "general_send",
        json!({"repo": reference, "text": "too old"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("older Pons"), "{e}");
    let overview = there(&mini, GENERAL, "general_machines", Value::Null).await;
    let b = book_in_overview(&overview);
    assert!(b["error"].as_str().unwrap().contains("older Pons"), "{b}");
    assert_eq!(b["repos"][0]["path"], reference.as_str(), "{b}");
    older.abort();
    let _ = older.await;

    // A message whose sending takes a while, and General's session reset
    // meanwhile (L112): its answer isn't the new session's to wait for.
    let got = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let slow = fake_ponsd(
        book.port,
        &project,
        Fake::Slow {
            status: book_status,
            delay: Duration::from_secs(3),
            got: got.clone(),
        },
    )
    .await;
    eventually("the mini to reach the made-up MacBook", async || {
        let b = mini_sees_book(&mini);
        b["state"] == "connected" && b["version"] == "0.2.99"
    })
    .await;
    let person = |text: &str| json!({"repo": reference, "text": text, "from": "human:me"});
    let first = there(&mini, GENERAL, "general_send", person("first")).await;
    assert!(
        awaiting(&mini).contains_key(&reference),
        "{first} {:?}",
        awaiting(&mini)
    );
    eventually("General to be idle", async || {
        there(&mini, GENERAL, "chat_status", Value::Null).await["running"] == false
    })
    .await;
    let sock = mini.dir.join("sock");
    let second = tokio::spawn({
        let request: Request =
            serde_json::from_value(json!({"method": "general_send", "params": person("second")}))
                .unwrap();
        async move {
            let mut client = Client::connect(&sock).await.unwrap();
            client.call(Path::new(GENERAL), request).await
        }
    });
    eventually(
        "the made-up MacBook to get the second message",
        async || got.load(std::sync::atomic::Ordering::Relaxed) == 2,
    )
    .await;
    there(&mini, GENERAL, "chat_reset", Value::Null).await;
    assert!(awaiting(&mini).is_empty(), "{:?}", awaiting(&mini));
    let second = second.await.unwrap().unwrap();
    assert!(second["id"].as_u64().is_some(), "it was sent: {second}");
    assert!(
        awaiting(&mini).is_empty(),
        "nothing waits in the new session: {:?}",
        awaiting(&mini)
    );
    slow.abort();
    let _ = slow.await;

    // Labelled shared on the mini: kept out, and so are its projects.
    book.start(&net, 200).await;
    eventually("the mini to see the MacBook back", async || {
        mini_sees_book(&mini)["state"] == "connected"
    })
    .await;
    mini.share("me@macbook.tail1.ts.net");
    eventually("the MacBook to be kept out", async || {
        mini_sees_book(&mini)["state"] == "excluded"
    })
    .await;
    let e = try_there(
        &mini,
        GENERAL,
        "general_send",
        json!({"repo": reference, "text": "shared"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("shared"), "{e}");
    let overview = there(&mini, GENERAL, "general_machines", Value::Null).await;
    let b = book_in_overview(&overview);
    assert!(b["error"].as_str().unwrap().contains("shared"), "{b}");
    assert_eq!(b["repos"], json!([]), "{b}");
    let log = there(&book, &project, "chat_log", json!({"limit": 100})).await;
    for not in ["lost", "\"shared\""] {
        assert!(!log.to_string().contains(not), "{log}");
    }

    book.stop().await;
    mini.stop().await;
}
