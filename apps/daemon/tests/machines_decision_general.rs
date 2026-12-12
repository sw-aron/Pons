//! A decision is the owner's to answer (L116), never General's (L117): when
//! another of the owner's machines asks, over its peer token, to answer or
//! dismiss a decision as its General, this machine keeps General's name and
//! refuses it, with nothing queued and the decision still open. The owner's
//! own answers still go: from the desktop app on another machine (the same
//! peer token, as the owner), from a phone's token, and on the machine
//! itself. Two `ponsd` on a made-up tailnet; the agent is a fake.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::Path;
use std::time::Duration;

use pons_api::{Client, Request, machines};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes};

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
}

fn equip(m: &mut Machine) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = m.dir.join("bin");
    let out = m.dir.join("fake-out");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
    std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), pons_testkit::base_path());
    m.env = vec![
        ("PATH".to_owned(), path),
        ("FAKE_OUT".to_owned(), out.to_str().unwrap().to_owned()),
    ];
}

/// As something on the machine itself asks.
async fn there(m: &Machine, root: &str, request: Value) -> Result<Value, String> {
    let mut client = Client::connect(&m.dir.join("sock")).await.unwrap();
    let request: Request = serde_json::from_value(request).unwrap();
    client.call(Path::new(root), request).await
}

/// As this machine's Pons asks the mini, over its peer token.
async fn peer(root: &str, method: &str, params: Value) -> Result<Value, String> {
    machines::rpc(
        "nMini",
        root,
        &json!({ "method": method, "params": params }),
    )
    .await
}

/// What a refused answer must leave alone: the open decisions, the queue and
/// the log's messages.
async fn snapshot(mini: &Machine, root: &str) -> (Value, Value, usize) {
    let decisions = there(
        mini,
        root,
        json!({"method": "chat_decisions", "params": {}}),
    )
    .await
    .unwrap();
    let status = there(mini, root, json!({"method": "chat_status"}))
        .await
        .unwrap();
    let log = there(
        mini,
        root,
        json!({"method": "chat_log", "params": {"limit": 1000}}),
    )
    .await
    .unwrap();
    let entries = log["entries"].as_array().map_or(0, Vec::len);
    (decisions, status["queue"].clone(), entries)
}

#[tokio::test]
async fn a_peers_general_cannot_answer_the_owners_decisions() {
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
    // SAFETY: as above.
    unsafe {
        for var in tailnet::RUN_ENV {
            std::env::remove_var(var);
        }
        // A phone paired with the mini: its token is in the mini's home.
        std::env::set_var("PONS_HOME", mini.home());
    }
    let phone = pons_core::remote::create_token("phone", pons_core::remote::Scope::Admin)
        .unwrap()
        .token;
    // SAFETY: as above.
    unsafe {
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

    let root = base.join("project");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = pons_engine::PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&base.join("lanes")).unwrap();
    drop(repo);
    let project = root.to_str().unwrap().to_owned();
    std::fs::write(
        mini.home().join("repos.toml"),
        format!("[[repo]]\npath = {project:?}\nname = \"project\"\nadded_at = 1\n"),
    )
    .unwrap();
    mini.start(&net, 200).await;
    book.start(&net, 200).await;
    for _ in 0..400 {
        let list = machines::list().unwrap();
        if list
            .iter()
            .any(|m| m.id == "nMini" && m.state == machines::State::Connected)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The project's chat asks the owner four things.
    there(
        &mini,
        &project,
        json!({"method": "chat_open", "params": {}}),
    )
    .await
    .unwrap();
    let options = json!([{"label": "Yes"}, {"label": "No"}]);
    let questions: Vec<Value> = ["One?", "Two?", "Three?", "Four?"]
        .iter()
        .map(|q| json!({"question": q, "options": options}))
        .collect();
    let add = json!({"method": "chat_decision_add",
        "params": {"by": "agent:claude@x", "decisions": questions}});
    there(&mini, &project, add).await.unwrap();
    let before = snapshot(&mini, &project).await;
    let open: Vec<u64> = before
        .0
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_u64().unwrap())
        .collect();
    assert_eq!(open.len(), 4, "{}", before.0);

    // The macbook's General, over the macbook's peer token: refused, as
    // General, and nothing changes.
    for by in ["agent:general-chat", "agent:general-chat@opus"] {
        let answer = json!({"id": open[0], "option": "Yes", "by": by});
        let e = peer(&project, "chat_decision_answer", answer)
            .await
            .unwrap_err();
        assert!(
            e.contains("only a person") && e.contains("general-chat"),
            "{by} answer: {e}"
        );
        let text = json!({"id": open[0], "text": "do it", "by": by});
        let e = peer(&project, "chat_decision_answer", text)
            .await
            .unwrap_err();
        assert!(e.contains("only a person"), "{by} answer text: {e}");
        let dismiss = json!({"id": open[0], "by": by});
        let e = peer(&project, "chat_decision_dismiss", dismiss)
            .await
            .unwrap_err();
        assert!(e.contains("only a person"), "{by} dismiss: {e}");
        assert_eq!(snapshot(&mini, &project).await, before, "{by}");
    }
    let log = there(
        &mini,
        &project,
        json!({"method": "chat_log", "params": {"limit": 1000}}),
    )
    .await
    .unwrap();
    assert!(!log.to_string().contains("My answer"), "{log}");

    // The owner's answers go: from the app on the macbook (any other claim on
    // the peer token is the macbook's owner) ...
    for (id, by) in [(open[0], None), (open[1], Some("human:someone-else"))] {
        let mut answer = json!({"id": id, "option": "Yes"});
        if let Some(by) = by {
            answer["by"] = by.into();
        }
        let answered = peer(&project, "chat_decision_answer", answer)
            .await
            .unwrap();
        assert_eq!(answered["decision"]["state"], "answered", "{answered}");
        assert_eq!(answered["decision"]["closed_by"], "human:macbook");
        // Which client (L138): the peer token's machine, whatever it claims.
        let via = &answered["decision"]["closed_via"];
        assert_eq!(via["client"], "peer", "{answered}");
        assert_eq!(via["checked"], true, "{answered}");
    }
    // ... from the phone ...
    let envelope = json!({"id": 1, "repo": project, "method": "chat_decision_answer",
        "params": {"id": open[2], "option": "No"}});
    let (status, reply) = mini
        .request(None, "POST", "/v1/rpc", Some(&phone), &[], &envelope)
        .await;
    assert_eq!(status, 200, "{reply}");
    let answered = &reply["result"];
    assert_eq!(answered["decision"]["state"], "answered", "{reply}");
    assert_eq!(answered["decision"]["closed_by"], "human:phone", "{reply}");
    // A token not made by "Pair a phone" is just a remote token, by name.
    let via = &answered["decision"]["closed_via"];
    assert_eq!(
        (&via["client"], &via["device"]),
        (&json!("remote"), &json!("phone"))
    );
    // ... and on the mini itself, from its app, which names the person and
    // itself; a local request that names neither isn't the owner's (L138).
    let bare = json!({"method": "chat_decision_answer",
        "params": {"id": open[3], "text": "Something else"}});
    let e = there(&mini, &project, bare).await.unwrap_err();
    assert!(e.contains("say who"), "{e}");
    let answer = json!({"method": "chat_decision_answer",
        "params": {"id": open[3], "text": "Something else", "by": "human:owner",
            "via": {"client": "desktop"}}});
    let answered = there(&mini, &project, answer).await.unwrap();
    assert_eq!(answered["decision"]["state"], "answered", "{answered}");
    assert_eq!(
        answered["decision"]["closed_by"], "human:owner",
        "{answered}"
    );
    let via = &answered["decision"]["closed_via"];
    assert_eq!(via["client"], "desktop", "{answered}");
    assert_eq!(via["pid"], std::process::id(), "{answered}");
    let left = there(
        &mini,
        &project,
        json!({"method": "chat_decisions", "params": {}}),
    )
    .await
    .unwrap();
    assert_eq!(left, json!([]));

    mini.stop().await;
    book.stop().await;
}
