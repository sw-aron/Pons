//! One General chat on all the owner's machines (L117): two real `ponsd`s
//! settle where it lives, and the MacBook's app uses the mini's, against a
//! General of its own with other messages. Agents are fakes.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::Path;
use std::time::Duration;

use pons_api::machines::{self, general};
use pons_api::{Client, Request};
use pons_core::general_home::{Home, HomeFile};
use pons_core::peers;
use pons_core::remote::{Scope, create_token};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes, wait_for};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

const DOT_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

/// The one General.
const GENERAL: &str = "@general";

/// Give a machine a fake Claude Code, and a `$MACHINE` that says which it is.
fn equip(m: &mut Machine, name: &str) {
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
        ("FAKE_SLOW_SECS", "600"),
        ("MACHINE", name),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec();
}

/// As a program on the machine itself asks.
async fn there(m: &Machine, repo: &str, method: &str, params: Value) -> Value {
    let mut client = Client::connect(&m.dir.join("sock")).await.unwrap();
    let mut request = json!({ "method": method });
    if !params.is_null() {
        request["params"] = params;
    }
    let request: Request = serde_json::from_value(request).unwrap();
    client.call(Path::new(repo), request).await.unwrap()
}

/// Say something in a machine's own General and wait for the answer.
async fn say(m: &Machine, text: &str) {
    there(m, GENERAL, "chat_send", json!({ "text": text })).await;
    for _ in 0..400 {
        let status = there(m, GENERAL, "chat_status", Value::Null).await;
        if status["running"] == false && status["queued"] == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no answer to {text:?}");
}

async fn log_of(m: &Machine) -> String {
    let log = there(m, GENERAL, "chat_log", json!({"limit": 1000})).await;
    log["entries"].to_string()
}

/// The MacBook's app, asking the mini.
async fn ask(repo: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut request = json!({ "method": method });
    if !params.is_null() {
        request["params"] = params;
    }
    machines::rpc("nMini", repo, &request).await
}

async fn general(method: &str, params: Value) -> Value {
    match ask(GENERAL, method, params).await {
        Ok(v) => v,
        Err(e) => panic!("{method}: {e}"),
    }
}

async fn until(method: &str, params: Value, done: impl Fn(&Value) -> bool) -> Value {
    let mut last = Ok(Value::Null);
    for _ in 0..400 {
        last = ask(GENERAL, method, params.clone()).await;
        if let Ok(v) = &last
            && done(v)
        {
            return v.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{method} never got there: {last:?}");
}

async fn entry(done: impl Fn(&Value) -> bool) -> Value {
    let has = |l: &Value| l["entries"].as_array().unwrap().iter().any(&done);
    let log = until("chat_log", json!({"limit": 1000}), has).await;
    let entries = log["entries"].as_array().unwrap();
    entries.iter().find(|e| done(e)).unwrap().clone()
}

async fn idle() {
    let idle = |s: &Value| s["running"] == false && s["queued"] == 0;
    until("chat_status", Value::Null, idle).await;
}

async fn mini_is(state: machines::State) {
    wait_for("the mini's state", || {
        let list = machines::list().unwrap();
        list.iter().any(|m| m.id == "nMini" && m.state == state)
    })
    .await;
}

/// What a machine has stored.
fn home_of(m: &Machine) -> Option<Home> {
    let text = std::fs::read_to_string(m.home().join("general-home.toml")).ok()?;
    toml::from_str::<HomeFile>(&text).ok()?.home
}

fn lives_on(m: &Machine, node: &str) -> bool {
    home_of(m).is_some_and(|h| h.node == node)
}

/// Where the MacBook's app opens General.
fn app_home() -> Option<String> {
    let list = machines::list().unwrap();
    let homes: Vec<&machines::Machine> = list.iter().filter(|m| m.general_home).collect();
    assert!(homes.len() <= 1, "{homes:?}");
    homes.first().map(|m| m.id.clone())
}

/// A few looks at the other machines.
async fn looks() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

/// A ponsd from before this, as far as looking at it goes.
async fn older_ponsd(port: u16, node: &'static str) -> tokio::task::JoinHandle<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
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
                let reply = match head.split(' ').nth(1).unwrap() {
                    "/v1/health" => json!({"name": "ponsd", "version": "0.2.15", "ok": true}),
                    "/v1/peers/enroll" => json!({"token": "pons_old", "node": node}),
                    "/v1/peers/exclusions" => json!({"node": node, "claims": []}),
                    "/v1/op/repos" => json!({"result": []}),
                    path => json!({"error": format!("{path}?")}),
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

/// The mini's General, from the MacBook, like a project's chat.
async fn it_works() {
    let dot = json!([{"name": "dot.png", "mime": "image/png", "data": DOT_PNG}]);
    let opened = general("chat_open", json!({"limit": 200})).await;
    assert!(opened["entries"].to_string().contains("long ago"));
    assert_eq!(opened["status"]["general"], true, "{opened}");

    // Streaming and sending, with a file.
    let since = opened["status"]["last_seq"].as_u64().unwrap();
    let (polled, sent) = tokio::join!(
        general("chat_log", json!({"since": since, "wait_ms": 25_000})),
        async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let hello = json!({"text": "from the sofa [Image #1]", "attachments": dot});
            general("chat_send", hello).await
        }
    );
    assert_eq!(polled["entries"][0]["kind"], "user", "{polled}");
    assert_eq!(polled["entries"][0]["from"], "human:macbook", "{polled}");
    idle().await;
    let file = json!({"message": sent["id"], "index": 0, "full": true});
    assert_eq!(general("chat_attachment", file).await["data"], DOT_PNG);

    // The queue, taking back, stopping.
    general("chat_send", json!({"text": "SLOW"})).await;
    entry(|e| e["kind"] == "assistant" && e["text"] == "thinking slowly").await;
    let id = general("chat_send", json!({"text": "later"})).await["id"].clone();
    until("chat_status", Value::Null, |s| s["queued"] == 1).await;
    let unsent = general("chat_unsend", json!({ "id": id })).await;
    assert_eq!(unsent["message"]["text"], "later");
    general(
        "chat_stop",
        json!({"clear_queue": true, "background": true}),
    )
    .await;
    idle().await;

    // Run here runs there.
    let run = json!({"command": "echo it is $MACHINE in $PWD"});
    let run = general("chat_run", run).await;
    assert_eq!(run["by"], "human:macbook");
    let out = until("chat_run_output", json!({"id": run["id"]}), |o| {
        o.to_string().contains("it is mini")
    })
    .await;
    assert!(out.to_string().contains("mini/home/general"), "{out}");

    // Its model and mode pickers.
    let options = machines::op("nMini", "agent_options", &json!({}))
        .await
        .unwrap();
    assert!(options["settings"].is_object(), "{options}");
    let mode = general("chat_mode", json!({"mode": "ask"})).await;
    assert_eq!(mode["approval_mode_chosen"], "ask", "{mode}");
    general("chat_mode", json!({"mode": "default"})).await;
    assert_eq!(
        general("general_unwatch", json!({"all": true})).await,
        json!([])
    );

    // Sessions.
    idle().await;
    general("chat_reset", Value::Null).await;
    let sessions = general("chat_sessions", Value::Null).await;
    let old = general("chat_show", json!({"id": sessions[0]["id"]})).await;
    assert!(old.to_string().contains("from the sofa"), "{old}");
}

/// What waits for the owner on the mini, answered from the MacBook.
async fn what_waits(mini: &Machine, project: &str) {
    let request = |summary: &str| {
        json!({"category": "tool", "tool": "Bash", "input": {"command": "npm i"}, "summary": summary,
            "requester": "chat", "waiter_pid": std::process::id()})
    };
    let method = "chat_approval_request";
    there(mini, project, method, request("in the project")).await;
    there(mini, GENERAL, method, request("in General")).await;
    let question = json!({"category": "question", "tool": "AskUserQuestion", "summary": "ask: Which?",
        "input": {"questions": [{"question": "Which?", "header": "Which", "multiSelect": false,
            "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]},
        "requester": "chat", "waiter_pid": std::process::id()});
    there(mini, GENERAL, method, question).await;

    // One list, with each where it was asked.
    let waiting = general("general_waiting", Value::Null).await;
    let of = |repo: &str| -> Vec<Value> {
        let all = waiting.as_array().unwrap();
        let found: Vec<&Value> = all.iter().filter(|p| p["repo"] == repo).collect();
        assert_eq!(found.len(), 1, "{waiting}");
        found[0]["approvals"].as_array().unwrap().clone()
    };
    let (project_asks, general_asks) = (of(project), of(GENERAL));
    assert_eq!(project_asks.len(), 1, "{waiting}");
    assert_eq!(general_asks.len(), 2, "{waiting}");
    // With the mini's time, by which they expire.
    let said: Value = general("chat_status", Value::Null).await;
    let all = waiting.as_array().unwrap().iter();
    let times = all.filter(|p| p["approvals"] != json!([])).chain([&said]);
    for at in times {
        let now = at["host_now"].as_i64().expect("the mini's time");
        for a in at["approvals"].as_array().unwrap() {
            let (asked, expires) = (a["created_at"].as_i64(), a["expires_at"].as_i64());
            assert!(asked <= Some(now) && Some(now) < expires, "{at}");
        }
    }
    // It's General's to list.
    assert!(ask(project, "general_waiting", Value::Null).await.is_err());

    // The answer is the ordinary one, to the project that asked.
    let mut answers = Vec::new();
    for (repo, a, answer) in [
        (project, &project_asks[0], json!({"allow": true})),
        (GENERAL, &general_asks[0], json!({"allow": false})),
        (
            GENERAL,
            &general_asks[1],
            json!({"allow": true, "answers": {"Which?": "B"}}),
        ),
    ] {
        let mut answer = answer;
        answer["id"] = a["id"].clone();
        answer["asked_at"] = a["created_at"].clone();
        let done = ask(repo, "chat_answer", answer.clone()).await.unwrap();
        assert_eq!(done["answered_by"], "human:macbook", "{done}");
        // Once.
        let again = ask(repo, "chat_answer", answer).await.unwrap_err();
        assert!(again.contains("already answered"), "{again}");
        answers.push(done["status"].clone());
    }
    assert_eq!(answers, ["allowed", "denied", "allowed"]);
    let waiting = general("general_waiting", Value::Null).await;
    for p in waiting.as_array().unwrap() {
        assert_eq!(p["approvals"], json!([]), "{waiting}");
    }

    let options = json!([{"label": "Yes"}, {"label": "No"}]);
    let add =
        json!({"by": "agent:claude@x", "decisions": [{"question": "One?", "options": options}]});
    there(mini, GENERAL, "chat_decision_add", add).await;
    let open = general("chat_status", Value::Null).await["decisions"].clone();
    let answer = json!({"id": open[0]["id"], "option": "Yes"});
    let answered = general("chat_decision_answer", answer).await;
    assert_eq!(answered["decision"]["closed_by"], "human:macbook");
    idle().await;
}

/// An agent on the MacBook gets nowhere.
async fn not_for_agents() {
    for (var, value) in [
        ("PONS_CHAT", "/x"),
        ("PONS_LANE", "x"),
        ("PONS_ACTOR", "agent:general-chat"),
    ] {
        // SAFETY: the only test in this binary; nothing reads the
        // environment meanwhile.
        unsafe { std::env::set_var(var, value) };
        for method in ["chat_status", "general_waiting"] {
            let e = ask(GENERAL, method, Value::Null).await.unwrap_err();
            assert!(e.contains("owner's"), "{var}: {e}");
        }
        let e = general::choose("nBook").unwrap_err();
        assert!(e.contains("owner's"), "{var}: {e}");
        // SAFETY: as above.
        unsafe { std::env::remove_var(var) };
    }
}

/// A phone paired with the MacBook keeps talking to the MacBook.
async fn phones(book: &Machine) {
    let phone = create_token("phone", Scope::Admin).unwrap().token;
    let rpc = async |method: &str| {
        let mut body = json!({"id": 1, "repo": GENERAL, "method": method});
        if method == "chat_log" {
            body["params"] = json!({"limit": 1000});
        }
        book.request(None, "POST", "/v1/rpc", Some(&phone), &[], &body)
            .await
    };
    let (status, log) = rpc("chat_log").await;
    assert_eq!(status, 200, "{log}");
    let log = log.to_string();
    assert!(
        log.contains("just testing") && !log.contains("long ago"),
        "{log}"
    );
    let refused = rpc("general_waiting").await;
    assert_eq!(refused.0, 403, "{}", refused.1);
}

#[tokio::test]
async fn one_general_for_both() {
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let mini_node = node("nMini", "mini", "100.64.0.1");
    let book_node = node("nBook", "macbook", "100.64.0.2");
    let mut mini = Machine::new(&base, "mini", &mini_node, std::slice::from_ref(&book_node));
    let mut book = Machine::new(&base, "book", &book_node, &[mini_node]);
    equip(&mut mini, "mini");
    equip(&mut book, "book");
    let net = routes(&[("100.64.0.1", mini.port), ("100.64.0.2", book.port)]);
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
    let project = base.join("project");
    std::fs::create_dir(&project).unwrap();
    pons_engine::PonsRepo::init(&project).await.unwrap();
    let project = project.to_str().unwrap().to_owned();
    std::fs::write(
        mini.home().join("repos.toml"),
        format!("[[repo]]\npath = {project:?}\nname = \"project\"\nadded_at = 1\n"),
    )
    .unwrap();

    // The mini's was used first, then the MacBook's. Neither knows the other.
    mini.start(&net, 200).await;
    say(&mini, "long ago").await;
    looks().await;
    assert_eq!(home_of(&mini), None, "a machine on its own settles nothing");
    mini.stop().await;

    // The mini has an older Pons: the MacBook has its own General, as ever.
    let older = older_ponsd(mini.port, "nMini").await;
    book.start(&net, 200).await;
    mini_is(machines::State::Connected).await;
    say(&book, "just testing").await;
    looks().await;
    assert_eq!((home_of(&book), app_home()), (None, None));
    let list = machines::list().unwrap();
    let old = list.iter().find(|m| m.id == "nMini").unwrap();
    assert_eq!((old.one_general, &old.error), (false, &None));
    let e = general::choose("nMini").unwrap_err();
    assert!(e.contains("older Pons"), "{e}");
    older.abort();
    let _ = older.await;

    // It's updated: both open the mini's, with nothing to set up.
    mini.start(&net, 200).await;
    wait_for("both to settle on the mini", || {
        lives_on(&mini, "nMini") && lives_on(&book, "nMini")
    })
    .await;
    mini_is(machines::State::Connected).await;
    assert_eq!(app_home().as_deref(), Some("nMini"));
    let settled = home_of(&book).unwrap();
    assert_eq!(
        (settled.version, home_of(&mini).unwrap()),
        (0, settled.clone())
    );

    it_works().await;
    what_waits(&mini, &project).await;
    not_for_agents().await;
    phones(&book).await;
    // The MacBook's own is as it was.
    let own = log_of(&book).await;
    assert!(own.contains("just testing"), "{own}");
    for not in ["long ago", "from the sofa", "SLOW", "it is mini"] {
        assert!(!own.contains(not), "{own}");
    }

    // Asleep: it still lives there. Nothing is kept to send later, or
    // started here, and using this one for now changes nothing.
    mini.stop().await;
    mini_is(machines::State::Offline).await;
    assert_eq!(app_home().as_deref(), Some("nMini"));
    let lost = ask(GENERAL, "chat_send", json!({"text": "lost"})).await;
    assert_eq!(lost.unwrap_err(), "mini is offline");
    say(&book, "for now").await;
    looks().await;
    book.stop().await;
    // Corrupt/unreadable routing metadata isn't an unset home. In
    // particular, an offline home must not silently open a local General.
    let home_path = book.home().join("general-home.toml");
    let saved_home = std::fs::read(&home_path).unwrap();
    std::fs::write(&home_path, "home = 7").unwrap();
    assert!(machines::list().is_err());
    assert!(general::choose("nBook").is_err());
    assert_eq!(std::fs::read_to_string(&home_path).unwrap(), "home = 7");
    std::fs::write(&home_path, saved_home).unwrap();
    let peers_path = book.home().join("peers.toml");
    let saved_peers = std::fs::read(&peers_path).ok();
    std::fs::write(&peers_path, "not valid toml").unwrap();
    assert!(machines::list().is_err());
    if let Some(saved) = saved_peers {
        std::fs::write(&peers_path, saved).unwrap();
    } else {
        std::fs::remove_file(&peers_path).unwrap();
    }
    assert_eq!(app_home().as_deref(), Some("nMini"));
    book.start(&net, 200).await;
    looks().await;
    assert_eq!(home_of(&book).as_ref(), Some(&settled));
    mini.start(&net, 200).await;
    mini_is(machines::State::Connected).await;
    looks().await;
    assert_eq!(home_of(&book).as_ref(), Some(&settled));
    assert_eq!(home_of(&mini).as_ref(), Some(&settled));
    assert!(!log_of(&mini).await.contains("lost"));
    assert!(!log_of(&book).await.contains("lost"));

    // The owner moves it, and back.
    assert!(general::choose("nobody").is_err());
    general::choose("nBook").unwrap();
    assert_eq!(app_home().as_deref(), Some("nBook"));
    wait_for("the mini to hear", || lives_on(&mini, "nBook")).await;
    mini.stop().await;
    mini.start(&net, 200).await;
    mini_is(machines::State::Connected).await;
    looks().await;
    assert!(lives_on(&mini, "nBook") && lives_on(&book, "nBook"));
    general::choose("MINI").unwrap();
    wait_for("the mini to hear", || lives_on(&mini, "nMini")).await;

    // It lost the file: the other one still knows.
    mini.stop().await;
    std::fs::remove_file(mini.home().join("general-home.toml")).unwrap();
    mini.start(&net, 200).await;
    wait_for("the mini to hear", || lives_on(&mini, "nMini")).await;
    assert_eq!(home_of(&mini), home_of(&book));

    // Removed here, it isn't this one's home; let back in, it is.
    peers::mark_removed("nMini", "mini").unwrap();
    looks().await;
    assert_eq!(app_home(), None);
    assert!(general::choose("nMini").is_err());
    machines::allow("nMini").unwrap();
    mini_is(machines::State::Connected).await;
    assert_eq!(app_home().as_deref(), Some("nMini"));

    // Labelled shared, it's nobody's.
    book.share("me@mini.tail1.ts.net");
    mini_is(machines::State::Excluded).await;
    assert_eq!(app_home(), None);

    // The agents that outlive their ponsd.
    book.stop().await;
    mini.stop().await;
}
