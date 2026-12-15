//! Another of the owner's machines asking, over its peer token, as its
//! General is never taken for the owner (L117), whatever it asks. Every
//! remote request that records who acts is tried with a peer General's
//! identity: what General may do is recorded as General's, and what only a
//! person does (approve, answer an approval or a decision, run a `!`
//! command, stop one of the chat's commands, change the approval mode,
//! queue an exit, unsend another's message) is refused with nothing changed. The owner's own controls still
//! go from the desktop app on the machine (its socket), from a phone's token
//! and from another of their machines. Two `ponsd` on a made-up tailnet;
//! agents are fakes.
//!
//! [`every_request_that_records_who_acts_is_tried`] keeps the list honest: a
//! new request with an actor field fails it until it's tried here.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use pons_api::{Client, Request, machines};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes, wait_for};

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

const GENERAL: &str = "@general";
/// The MacBook's General, as its Pons would name it.
const PEER_GENERAL: &str = "agent:general-chat@opus";

/// Every remote request that records who acts (`/v1/rpc` methods, then
/// `/v1/op` names), each tried below with [`PEER_GENERAL`].
const TRIED: [&str; 31] = [
    "lane_new",
    "approve",
    "note",
    "issue_new",
    "issue_comment",
    "chat_send",
    "chat_unsend",
    "chat_answer",
    "chat_approval_request",
    "exit_queue",
    "chat_run",
    "chat_task_stop",
    "chat_mode",
    "chat_decision_add",
    "chat_decision_withdraw",
    "chat_decision_mark",
    "chat_decision_answer",
    "chat_decision_dismiss",
    "chat_secret_ask",
    "chat_secret_fill",
    "chat_secret_decline",
    "chat_secret_delete",
    "connector_sign_in",
    "connector_sign_in_cancel",
    "connector_sign_out",
    "chat_connector_ask",
    "chat_connector_decline",
    "general_watch",
    "general_send",
    "op:task_new",
    "op:agent_send",
];
/// `/v1/op` names that take an actor but aren't in [`TRIED`]: their actor is
/// converted the same way as `task_new`'s (one place in `remote.rs`).
const SAME_AS_TASK_NEW: [&str; 5] = [
    "op:task_split",
    "op:task_step",
    "op:task_retry",
    "op:task_land",
    "op:task_rm",
];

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
    m.env = [
        ("PATH", path.as_str()),
        ("FAKE_OUT", out.to_str().unwrap()),
        // A queued exit stays queued until it's cancelled here.
        ("PONS_EXIT_INTERVAL_MS", "600000"),
        ("PONS_CHAT_EVENT_BATCH_MS", "200"),
        ("PONS_NOTIFY_INTERVAL_MS", "200"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec();
}

/// As the desktop app (or anything) on the machine itself asks.
async fn there(m: &Machine, repo: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut client = Client::connect(&m.dir.join("sock")).await.unwrap();
    let mut request = json!({ "method": method });
    if !params.is_null() {
        request["params"] = params;
    }
    let request: Request = serde_json::from_value(request).unwrap();
    client.call(Path::new(repo), request).await
}

async fn ok(m: &Machine, repo: &str, method: &str, params: Value) -> Value {
    there(m, repo, method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

/// As this machine (the MacBook) asks the mini, over its peer token.
async fn peer(repo: &str, method: &str, params: Value) -> Result<Value, String> {
    machines::rpc(
        "nMini",
        repo,
        &json!({ "method": method, "params": params }),
    )
    .await
}

async fn peer_op(name: &str, args: Value) -> Result<Value, String> {
    machines::op("nMini", name, &args).await
}

/// As the phone paired with the mini asks.
async fn phone(mini: &Machine, token: &str, repo: &str, method: &str, params: Value) -> Value {
    let envelope = json!({"id": 1, "repo": repo, "method": method, "params": params});
    let (status, reply) = mini
        .request(None, "POST", "/v1/rpc", Some(token), &[], &envelope)
        .await;
    assert_eq!(status, 200, "{method}: {reply}");
    assert!(reply["error"].is_null(), "{method}: {reply}");
    reply["result"].clone()
}

/// A refusal of General: says why, and names it rather than the owner.
fn refused(what: &str, result: Result<Value, String>, why: &str) {
    let e = result.expect_err(what);
    assert!(e.contains(why), "{what}: {e}");
    assert!(!e.contains("human:macbook"), "{what}: {e}");
}

/// What a refused request must leave alone in the project's chat.
async fn chat_state(mini: &Machine, project: &str) -> Value {
    let status = ok(mini, project, "chat_status", Value::Null).await;
    let approvals = ok(mini, project, "chat_approvals", json!({})).await;
    let decisions = ok(mini, project, "chat_decisions", json!({})).await;
    let exit = ok(mini, project, "exit_status", Value::Null).await;
    let log = ok(mini, project, "chat_log", json!({"limit": 1000})).await;
    json!({
        "queue": status["queue"],
        "mode": status["approval_mode_chosen"],
        "approvals": approvals,
        "decisions": decisions,
        "exit": exit,
        // What people (or agents) said and Pons's notices: the chat's own
        // replies, and the notices its turns write as they start (like
        // "session 1 starts with a briefing"), may still be arriving.
        "said": log["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| matches!(e["kind"].as_str(), Some("user" | "notice" | "message_unsent")))
            .filter(|e| !(e["kind"] == "notice" && e["turn"].is_u64()))
            .cloned()
            .collect::<Vec<_>>(),
    })
}

/// A lane's approval, from its review.
async fn approval_of(mini: &Machine, project: &str, lane: &str) -> Value {
    let review = ok(mini, project, "review", json!({ "lane": lane })).await;
    review["approval"].clone()
}

fn snake(camel: &str) -> String {
    let mut out = String::new();
    for (i, c) in camel.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The requests whose fields say who acts, read from the protocol's source:
/// an `actor`, `by`, `from` or `author` field, or a flattened struct that
/// has one.
fn requests_that_record_who_acts() -> BTreeSet<String> {
    let source = include_str!("../../../crates/pons-api/src/lib.rs");
    let start = source.find("pub enum Request {").unwrap();
    let body = &source[start..];
    let body = &body[..body.find("\n}\n").unwrap()];
    let mut found = BTreeSet::new();
    let mut variant: Option<String> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") || trimmed.starts_with("#[") {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 4 {
            variant = trimmed
                .split(|c: char| !c.is_ascii_alphanumeric())
                .next()
                .filter(|n| !n.is_empty())
                .map(snake);
            continue;
        }
        let names_actor = ["actor:", "by:", "from:", "author:"]
            .iter()
            .any(|f| trimmed.starts_with(f));
        let has_one = ["ApprovalAnswer", "ApprovalRequest", "DecisionAnswer"]
            .iter()
            .any(|t| trimmed.ends_with(&format!("{t},")));
        if (names_actor || has_one)
            && let Some(v) = &variant
        {
            found.insert(v.clone());
        }
    }
    found
}

/// The `/v1/op` names whose arguments say who acts: what `remote.rs` sets.
fn ops_that_record_who_acts() -> BTreeSet<String> {
    let source = include_str!("../src/remote.rs");
    let mut found = BTreeSet::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed
            .strip_prefix('"')
            .and_then(|r| r.split_once("\" => {"))
            .map(|(name, _)| name)
            && name.starts_with("task_")
            && name != "task_status"
        {
            found.insert(format!("op:{name}"));
        }
    }
    found.insert("op:agent_send".into());
    found
}

#[test]
fn every_request_that_records_who_acts_is_tried() {
    let tried: BTreeSet<String> = TRIED
        .iter()
        .chain(SAME_AS_TASK_NEW.iter())
        .map(|s| s.to_string())
        .collect();
    let mut wanted = requests_that_record_who_acts();
    assert!(wanted.contains("chat_decision_answer"), "{wanted:?}");
    wanted.extend(ops_that_record_who_acts());
    assert_eq!(
        tried, wanted,
        "every remote request that records who acts is tried with a peer's General"
    );
}

#[tokio::test]
async fn a_peers_general_is_never_the_owner() {
    // SAFETY: the only async test in this binary, and nothing else runs yet;
    // the other test reads only sources compiled in.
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
    let phone_token = pons_core::remote::create_token("phone", pons_core::remote::Scope::Admin)
        .unwrap()
        .token;
    // This process is the MacBook's app from here on.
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
    // General is used on the mini first, so it lives there: the MacBook
    // isn't its home, so nothing it sends as General is taken as checked.
    ok(&mini, GENERAL, "chat_send", json!({"text": "hello"})).await;
    wait_for("General to live on the mini", || {
        std::fs::read_to_string(mini.home().join("general-home.toml"))
            .is_ok_and(|t| t.contains("node = \"nMini\""))
    })
    .await;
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

    // The project: its chat in use, a lane with a change to approve, four
    // approvals (its agent's, so the chat's turns ending leaves them) and
    // decisions waiting for the owner.
    ok(
        &mini,
        &project,
        "chat_send",
        json!({"text": "the owner's first message"}),
    )
    .await;
    // A command running in the background of the chat (the fake's BGTASK),
    // for `chat_task_stop` to leave alone.
    ok(
        &mini,
        &project,
        "chat_send",
        json!({"text": "start BGTASK"}),
    )
    .await;
    let lane = ok(
        &mini,
        &project,
        "lane_new",
        json!({"name": "work", "intent": "a change", "actor": "agent:claude@x", "thread": null}),
    )
    .await;
    let lane_path = lane["path"].as_str().unwrap().to_owned();
    std::fs::write(Path::new(&lane_path).join("change.txt"), "changed\n").unwrap();
    ok(&mini, &project, "snapshot", json!({"lane": "work"})).await;
    let mut asked = Vec::new();
    for n in 0..4 {
        let ask = json!({"category": "tool", "tool": "Bash",
            "input": {"command": format!("echo {n}")}, "summary": format!("run echo {n}"),
            "requester": "agent", "lane": "work", "actor": "agent:claude@x",
            "waiter_pid": std::process::id()});
        asked.push(ok(&mini, &project, "chat_approval_request", ask).await);
    }
    let options = json!([{"label": "Yes"}, {"label": "No"}]);
    let questions: Vec<Value> = ["One?", "Two?"]
        .iter()
        .map(|q| json!({"question": q, "options": options}))
        .collect();
    let decisions = ok(
        &mini,
        &project,
        "chat_decision_add",
        json!({"by": "agent:claude@x", "decisions": questions}),
    )
    .await;
    let decision = decisions[0]["id"].as_u64().unwrap();
    // A secret request (L120), asked by a run on the mini.
    let secret = ok(
        &mini,
        &project,
        "chat_secret_ask",
        json!({"name": "API_TOKEN", "reason": "call the staging API", "by": "agent:claude@x"}),
    )
    .await;
    let secret = secret["request"]["id"].as_u64().unwrap();
    let issue = ok(
        &mini,
        &project,
        "issue_new",
        json!({"title": "an issue", "author": "human:me"}),
    )
    .await;
    let issue_id = issue["key"].as_str().unwrap().to_owned();

    // What only a person does: refused, as General, with nothing changed
    // (once the owner's first message has had its turn).
    for _ in 0..200 {
        let status = ok(&mini, &project, "chat_status", Value::Null).await;
        if status["running"] == false && status["queue"].as_array().is_some_and(|q| q.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let bgtask_runs = |status: &Value| {
        status["background_tasks"].as_array().is_some_and(|t| {
            t.iter()
                .any(|t| t["id"] == "bgtask1" && t["stopping"] != true)
        })
    };
    let status = ok(&mini, &project, "chat_status", Value::Null).await;
    assert!(bgtask_runs(&status), "{status}");
    let bgtask_pid: u32 = std::fs::read_to_string(mini.dir.join("fake-out").join("bgtask.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pons_platform::process::pid_alive(bgtask_pid));
    let before = chat_state(&mini, &project).await;
    let approval_before = approval_of(&mini, &project, "work").await;
    assert!(approval_before.is_null(), "{approval_before}");
    refused(
        "approve",
        peer(
            &project,
            "approve",
            json!({"lane": "work", "actor": PEER_GENERAL}),
        )
        .await,
        "is an agent",
    );
    let approval = asked[0]["id"].as_u64().unwrap();
    for allow in [true, false] {
        refused(
            "chat_answer",
            peer(
                &project,
                "chat_answer",
                json!({"id": approval, "allow": allow, "by": PEER_GENERAL}),
            )
            .await,
            "only a person can answer an approval",
        );
    }
    refused(
        "chat_approval_request",
        peer(
            &project,
            "chat_approval_request",
            json!({"category": "tool", "tool": "Bash", "input": {}, "summary": "x",
                "requester": "chat", "actor": PEER_GENERAL, "waiter_pid": 1}),
        )
        .await,
        "only from runs on the host",
    );
    refused(
        "exit_queue",
        peer(&project, "exit_queue", json!({"from": PEER_GENERAL})).await,
        "only a person can queue an exit",
    );
    // Secret requests (L120): asked only by runs on the host; filled in,
    // declined and deleted only by a person. Refused before any keychain.
    refused(
        "chat_secret_ask",
        peer(
            &project,
            "chat_secret_ask",
            json!({"name": "OTHER", "reason": "x", "by": PEER_GENERAL}),
        )
        .await,
        "only from runs on the host",
    );
    refused(
        "chat_secret_fill",
        peer(
            &project,
            "chat_secret_fill",
            json!({"id": secret, "value": "synthetic-not-a-secret", "by": PEER_GENERAL}),
        )
        .await,
        "only the owner",
    );
    for method in ["chat_secret_decline", "chat_secret_delete"] {
        refused(
            method,
            peer(&project, method, json!({"id": secret, "by": PEER_GENERAL})).await,
            "only the owner",
        );
    }
    // Connectors (L143): the owner's Claude Code and Codex on the host. No
    // sign-in, cancel, sign-out or sign-in card over remote access, whoever
    // asks.
    refused(
        "connector_sign_in",
        peer(
            &project,
            "connector_sign_in",
            json!({"name": "linear", "client": "claude", "by": PEER_GENERAL}),
        )
        .await,
        "not over remote access",
    );
    refused(
        "connector_sign_in_cancel",
        peer(
            &project,
            "connector_sign_in_cancel",
            json!({"name": "linear", "client": "claude", "by": PEER_GENERAL}),
        )
        .await,
        "not over remote access",
    );
    refused(
        "connector_sign_out",
        peer(
            &project,
            "connector_sign_out",
            json!({"name": "linear", "client": "claude", "by": PEER_GENERAL}),
        )
        .await,
        "not over remote access",
    );
    refused(
        "chat_connector_ask",
        peer(
            &project,
            "chat_connector_ask",
            json!({"name": "linear", "reason": "x", "by": PEER_GENERAL}),
        )
        .await,
        "not over remote access",
    );
    refused(
        "chat_connector_decline",
        peer(
            &project,
            "chat_connector_decline",
            json!({"id": 1, "by": PEER_GENERAL}),
        )
        .await,
        "not over remote access",
    );
    let marker = base.join("ran-by-general");
    refused(
        "chat_run",
        peer(
            &project,
            "chat_run",
            json!({"command": format!("touch {}", marker.display()), "by": PEER_GENERAL}),
        )
        .await,
        "only a person runs ! commands",
    );
    refused(
        "chat_task_stop",
        peer(
            &project,
            "chat_task_stop",
            json!({"id": "bgtask1", "by": PEER_GENERAL}),
        )
        .await,
        "only a person stops the chat's commands",
    );
    refused(
        "chat_mode",
        peer(
            &project,
            "chat_mode",
            json!({"mode": "full", "by": PEER_GENERAL}),
        )
        .await,
        "only a person can change the approval mode",
    );
    refused(
        "chat_decision_answer",
        peer(
            &project,
            "chat_decision_answer",
            json!({"id": decision, "option": "Yes", "by": PEER_GENERAL}),
        )
        .await,
        "only a person",
    );
    refused(
        "chat_decision_dismiss",
        peer(
            &project,
            "chat_decision_dismiss",
            json!({"id": decision, "by": PEER_GENERAL}),
        )
        .await,
        "only a person",
    );
    // The owner's message isn't General's to take back (or it's already
    // been taken in): refused either way.
    let log = ok(&mini, &project, "chat_log", json!({"limit": 1000})).await;
    let owners = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == "the owner's first message")
        .unwrap_or_else(|| panic!("{log}"))["seq"]
        .as_u64()
        .unwrap();
    let e = peer(
        &project,
        "chat_unsend",
        json!({"id": owners, "by": PEER_GENERAL}),
    )
    .await
    .unwrap_err();
    assert!(!e.contains("human:macbook"), "chat_unsend: {e}");
    // General's message to a project it doesn't watch: checked here like
    // one sent here (the MacBook isn't where General lives), so refused.
    refused(
        "chat_send",
        peer(
            &project,
            "chat_send",
            json!({"text": "unwatched chat_send", "from": PEER_GENERAL}),
        )
        .await,
        "isn't watched",
    );
    refused(
        "general_send",
        peer(
            GENERAL,
            "general_send",
            json!({"repo": project, "text": "unwatched general_send", "from": PEER_GENERAL}),
        )
        .await,
        "isn't watched",
    );
    assert_eq!(chat_state(&mini, &project).await, before);
    assert!(approval_of(&mini, &project, "work").await.is_null());
    assert!(!marker.exists(), "General's ! command ran");
    // The command General tried to stop runs on, with no stop pending.
    let status = ok(&mini, &project, "chat_status", Value::Null).await;
    assert!(bgtask_runs(&status), "{status}");
    assert!(
        pons_platform::process::pid_alive(bgtask_pid),
        "General stopped the chat's command"
    );
    let log = ok(&mini, &project, "chat_log", json!({"limit": 1000})).await;
    assert!(!log.to_string().contains("unwatched"), "{log}");

    // What General may do: recorded as General's, never the owner's.
    let general_lane = peer(
        &project,
        "lane_new",
        json!({"name": "by-general", "intent": "x", "actor": PEER_GENERAL, "thread": null}),
    )
    .await
    .unwrap();
    let actor = &general_lane["provenance"]["actor"];
    assert_eq!(
        (actor["kind"].as_str(), actor["name"].as_str()),
        (Some("agent"), Some("general-chat")),
        "{general_lane}"
    );
    let note = peer(
        &project,
        "note",
        json!({"lane": "by-general", "text": "a note", "actor": PEER_GENERAL}),
    )
    .await
    .unwrap();
    assert_eq!(note["actor"], PEER_GENERAL, "{note}");
    let issue = peer(
        &project,
        "issue_new",
        json!({"title": "from General", "author": PEER_GENERAL}),
    )
    .await
    .unwrap();
    assert_eq!(issue["author"], PEER_GENERAL, "{issue}");
    let commented = peer(
        &project,
        "issue_comment",
        json!({"issue": issue_id, "body": "a comment", "author": PEER_GENERAL}),
    )
    .await
    .unwrap();
    let comment = commented["comments"].as_array().unwrap().last().unwrap();
    assert_eq!(comment["author"], PEER_GENERAL, "{commented}");
    let added = peer(
        &project,
        "chat_decision_add",
        json!({"decisions": [{"question": "Three?", "options": options}], "by": PEER_GENERAL}),
    )
    .await
    .unwrap();
    assert_eq!(added[0]["asked_by"], PEER_GENERAL, "{added}");
    let withdrawn = peer(
        &project,
        "chat_decision_withdraw",
        json!({"ids": [added[0]["id"]], "by": PEER_GENERAL}),
    )
    .await
    .unwrap();
    assert_eq!(withdrawn[0]["closed_by"], PEER_GENERAL, "{withdrawn}");
    // Marking a decision answered by what a person wrote: General's name
    // stays on it (the person's message is the owner's).
    let marked = peer(
        &project,
        "chat_decision_mark",
        json!({"id": decisions[1]["id"], "answer": "Yes", "by": PEER_GENERAL}),
    )
    .await;
    match marked {
        Ok(d) => assert_eq!(d["closed_by"], PEER_GENERAL, "{d}"),
        Err(e) => assert!(
            e.contains("no person has written"),
            "chat_decision_mark: {e}"
        ),
    }
    // A watch made on the owner's request, as General's.
    let watch = peer(
        GENERAL,
        "general_watch",
        json!({"repos": [project], "instructions": "keep an eye", "by": PEER_GENERAL}),
    )
    .await
    .unwrap();
    assert_eq!(watch["by"], PEER_GENERAL, "{watch}");
    // Watched now, so General's message goes, as General's.
    peer(
        &project,
        "chat_send",
        json!({"text": "watched chat_send", "from": PEER_GENERAL}),
    )
    .await
    .unwrap();
    let log = ok(&mini, &project, "chat_log", json!({"limit": 1000})).await;
    let sent = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            e["text"]
                .as_str()
                .is_some_and(|t| t.contains("watched chat_send"))
        })
        .unwrap_or_else(|| panic!("{log}"))
        .clone();
    assert_eq!(sent["from"], PEER_GENERAL, "{sent}");
    // `/v1/op`: a task and a message to a lane agent, as General's.
    let task = peer_op(
        "task_new",
        json!({"repo": project, "goal": "a task", "actor": PEER_GENERAL}),
    )
    .await
    .unwrap();
    assert_eq!(task["created_by"], PEER_GENERAL, "{task}");
    peer_op(
        "agent_start",
        json!({"repo": project, "lane": "agent-lane", "task": "work", "agent": "claude"}),
    )
    .await
    .unwrap();
    let sent = peer_op(
        "agent_send",
        json!({"repo": project, "lane": "agent-lane", "message": "from General",
            "from": PEER_GENERAL}),
    )
    .await
    .unwrap();
    let id = sent["id"].as_u64().unwrap();
    let log = peer_op(
        "agent_chat_log",
        json!({"repo": project, "lane": "agent-lane", "since": id - 1}),
    )
    .await
    .unwrap();
    let entry = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["seq"] == id)
        .unwrap_or_else(|| panic!("{log}"))
        .clone();
    assert_eq!(entry["from"], PEER_GENERAL, "{entry}");

    // The owner's own controls: from another of their machines (any person
    // it names is the machine's owner), from the phone and on the machine.
    let book_said = peer(
        &project,
        "approve",
        json!({"lane": "work", "actor": "human:someone-else"}),
    )
    .await
    .unwrap();
    assert_eq!(book_said["actor"]["name"], "macbook", "{book_said}");
    let phone_said = phone(
        &mini,
        &phone_token,
        &project,
        "approve",
        json!({"lane": "work", "actor": "human:x"}),
    )
    .await;
    assert_eq!(phone_said["actor"]["name"], "phone", "{phone_said}");
    let here = ok(
        &mini,
        &project,
        "approve",
        json!({"lane": "work", "actor": "human:owner"}),
    )
    .await;
    assert_eq!(here["actor"]["kind"], "human", "{here}");

    let answer = |n: usize| json!({"id": asked[n]["id"], "allow": false});
    let a = peer(&project, "chat_answer", answer(1)).await.unwrap();
    assert_eq!(a["answered_by"], "human:macbook", "{a}");
    let a = phone(&mini, &phone_token, &project, "chat_answer", answer(2)).await;
    assert_eq!(a["answered_by"], "human:phone", "{a}");
    let a = ok(&mini, &project, "chat_answer", answer(3)).await;
    assert!(
        a["answered_by"].as_str().unwrap().starts_with("human:"),
        "{a}"
    );

    let run = json!({"command": "true"});
    let r = peer(&project, "chat_run", run.clone()).await.unwrap();
    assert_eq!(r["by"], "human:macbook", "{r}");
    let r = phone(&mini, &phone_token, &project, "chat_run", run.clone()).await;
    assert_eq!(r["by"], "human:phone", "{r}");
    let r = ok(&mini, &project, "chat_run", run).await;
    assert!(r["by"].as_str().unwrap().starts_with("human:"), "{r}");

    let s = peer(&project, "chat_mode", json!({"mode": "ask"}))
        .await
        .unwrap();
    assert_eq!(s["approval_mode_chosen"], "ask", "{s}");
    let s = phone(
        &mini,
        &phone_token,
        &project,
        "chat_mode",
        json!({"mode": "auto"}),
    )
    .await;
    assert_eq!(s["approval_mode_chosen"], "auto", "{s}");
    let s = ok(&mini, &project, "chat_mode", json!({"mode": "ask"})).await;
    assert_eq!(s["approval_mode_chosen"], "ask", "{s}");
    let log = ok(&mini, &project, "chat_log", json!({"limit": 1000})).await;
    let log = log.to_string();
    for who in ["set by macbook", "set by phone"] {
        assert!(log.contains(who), "{who}: {log}");
    }

    let e = peer(&project, "exit_queue", json!({})).await.unwrap();
    assert_eq!(e["queued_by"], "human:macbook", "{e}");
    ok(&mini, &project, "exit_cancel", Value::Null).await;
    let e = phone(&mini, &phone_token, &project, "exit_queue", json!({})).await;
    assert_eq!(e["queued_by"], "human:phone", "{e}");
    ok(&mini, &project, "exit_cancel", Value::Null).await;
    let e = ok(&mini, &project, "exit_queue", json!({})).await;
    assert!(
        e["queued_by"].as_str().unwrap().starts_with("human:"),
        "{e}"
    );
    ok(&mini, &project, "exit_cancel", Value::Null).await;

    let d = peer(
        &project,
        "chat_decision_answer",
        json!({"id": decision, "option": "No"}),
    )
    .await
    .unwrap();
    assert_eq!(d["decision"]["closed_by"], "human:macbook", "{d}");

    mini.stop().await;
    book.stop().await;
}
