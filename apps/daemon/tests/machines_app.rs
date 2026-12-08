//! What the desktop app does with a project on another machine (L117),
//! request by request, against a real `ponsd` there, with a project at the
//! same path on both: everything must happen on the machine it's meant for.
//! Two machines on one computer can't have two folders at one path, so what
//! tells them apart is each one's own: its `$PONS_HOME` (chats), its
//! environment (commands, checks and agents) and which repos its `ponsd`
//! opened. The agents are fakes.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::Path;
use std::time::{Duration, Instant};

use pons_api::{Client, Request, machines};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes};

/// The ops the app sends and what it reads of the answers; the app's own test
/// (`machineRoute.test.mjs`) checks that these are what it sends.
const OPS: &str = include_str!("../../desktop/src/machineRoute.fixture.json");

const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

/// A 1x1 PNG, base64.
const DOT_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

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

/// Give a machine fake agents, and a `$MACHINE` that says which it is. A
/// lane's first agent takes its time, to be queued behind and stopped.
fn equip(m: &mut Machine, name: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = m.dir.join("bin");
    let out = m.dir.join("fake-out");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let fake = bin.join("fake-claude");
    std::fs::write(&fake, FAKE_CLAUDE).unwrap();
    std::fs::write(
        bin.join("claude"),
        format!(
            "#!/bin/sh\ncase \"$PWD\" in */lanes/*)\n  [ -e made-by.txt ] || slow=1\n  echo $MACHINE > made-by.txt\n  [ -z \"$slow\" ] || sleep 60;;\nesac\nexec sh '{}' \"$@\"\n",
            fake.display()
        ),
    )
    .unwrap();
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

/// The app, with a project on the mini open.
struct App {
    root: String,
}

impl App {
    async fn ask(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut request = json!({ "method": method });
        if !params.is_null() {
            request["params"] = params;
        }
        machines::rpc("nMini", &self.root, &request).await
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        match self.ask(method, params).await {
            Ok(v) => v,
            Err(e) => panic!("{method}: {e}"),
        }
    }

    async fn op(&self, name: &str, args: Value) -> Value {
        let mut args = args;
        args["repo"] = json!(self.root);
        match machines::op("nMini", name, &args).await {
            Ok(v) => v,
            Err(e) => panic!("{name}: {e}"),
        }
    }

    /// Ask until it answers like this.
    async fn until(&self, method: &str, params: Value, done: impl Fn(&Value) -> bool) -> Value {
        let mut last = Ok(Value::Null);
        for _ in 0..400 {
            last = self.ask(method, params.clone()).await;
            if let Ok(v) = &last
                && done(v)
            {
                return v.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{method} never got there: {last:?}");
    }

    async fn idle(&self) {
        let idle = |s: &Value| s["running"] == false && s["queued"] == 0;
        self.until("chat_status", Value::Null, idle).await;
    }

    async fn entry(&self, done: impl Fn(&Value) -> bool) -> Value {
        let log = self
            .until("chat_log", json!({"limit": 1000}), |l| {
                l["entries"].as_array().unwrap().iter().any(&done)
            })
            .await;
        let entries = log["entries"].as_array().unwrap();
        entries.iter().find(|e| done(e)).unwrap().clone()
    }
}

/// As an agent on the machine itself asks.
async fn there(m: &Machine, root: &str, request: Value) -> Value {
    let mut client = Client::connect(&m.dir.join("sock")).await.unwrap();
    let request: Request = serde_json::from_value(request).unwrap();
    client.call(Path::new(root), request).await.unwrap()
}

async fn mini_is(state: machines::State) {
    for _ in 0..400 {
        let list = machines::list().unwrap();
        if list.iter().any(|m| m.id == "nMini" && m.state == state) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the mini isn't {state:?}");
}

async fn chats(app: &App, mini: &Machine) {
    let dot = json!([{"name": "dot.png", "mime": "image/png", "data": DOT_PNG}]);
    let opened = app.rpc("chat_open", json!({"limit": 200})).await;
    assert!(opened["entries"].is_array() && opened["status"].is_object());
    // A long poll comes back when there's something, not when it's over.
    let since = opened["status"]["last_seq"].as_u64().unwrap();
    let asked = Instant::now();
    let (polled, sent) = tokio::join!(
        app.rpc("chat_log", json!({"since": since, "wait_ms": 25_000})),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let hello = json!({"text": "hello [Image #1]", "attachments": dot});
            app.rpc("chat_send", hello).await
        }
    );
    assert!(asked.elapsed() < Duration::from_secs(15));
    assert_eq!(polled["entries"][0]["kind"], "user", "{polled}");
    assert_eq!(polled["entries"][0]["from"], "human:macbook", "{polled}");
    app.entry(|e| e["kind"] == "turn_end").await;
    let file = json!({"message": sent["id"], "index": 0, "full": true});
    let file = app.rpc("chat_attachment", file).await;
    assert_eq!(
        (&file["data"], &file["mime"]),
        (&json!(DOT_PNG), &json!("image/png"))
    );
    // A path here is nothing there.
    let path = json!({"text": "x", "attachments": [{"path": "/etc/hosts"}]});
    assert!(app.ask("chat_send", path).await.is_err());

    // Queue, take back, stop.
    app.rpc("chat_send", json!({"text": "SLOW"})).await;
    app.entry(|e| e["kind"] == "assistant" && e["text"] == "thinking slowly")
        .await;
    let queued = json!({"text": "later [Image #1]", "attachments": dot});
    let id = app.rpc("chat_send", queued).await["id"].clone();
    let status = app
        .until("chat_status", Value::Null, |s| s["queued"] == 1)
        .await;
    assert_eq!(status["queue"][0]["id"], id);
    let file = json!({"message": id, "index": 0, "full": true});
    assert_eq!(app.rpc("chat_attachment", file).await["data"], DOT_PNG);
    let unsent = app.rpc("chat_unsend", json!({ "id": id })).await;
    assert_eq!(unsent["message"]["text"], "later [Image #1]");
    assert_eq!(unsent["status"]["queued"], 0);
    assert!(app.ask("chat_unsend", json!({ "id": id })).await.is_err());
    app.rpc("chat_send", json!({"text": "dropped"})).await;
    app.rpc(
        "chat_stop",
        json!({"clear_queue": true, "background": true}),
    )
    .await;
    app.idle().await;

    // A command, run there as the person.
    let run = json!({"command": "echo it is $MACHINE"});
    let run = app.rpc("chat_run", run).await;
    assert_eq!(run["by"], "human:macbook");
    app.until("chat_run_output", json!({"id": run["id"]}), |o| {
        o.to_string().contains("it is mini")
    })
    .await;
    let run = app.rpc("chat_run", json!({"command": "sleep 600"})).await;
    app.rpc("chat_run_stop", json!({"id": run["id"]})).await;
    app.until("chat_run_output", json!({"id": run["id"]}), |o| {
        o["command"]["running"] == false
    })
    .await;

    // Approvals, questions and decisions, as the person too.
    let ask = |category: &str, tool: &str, input: Value| {
        json!({"method": "chat_approval_request", "params": {
            "category": category, "tool": tool, "input": input, "summary": "may I",
            "requester": "chat", "waiter_pid": std::process::id()}})
    };
    let question = json!({"questions": [{"question": "Which?", "header": "Which", "multiSelect": false,
        "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]});
    for (request, answer, status) in [
        (
            ask("tool", "Bash", json!({"command": "npm i"})),
            json!({"allow": true}),
            "allowed",
        ),
        (
            ask("tool", "WebFetch", json!({})),
            json!({"allow": false}),
            "denied",
        ),
        (
            ask("question", "AskUserQuestion", question.clone()),
            json!({"allow": true, "answers": {"Which?": "A"}}),
            "allowed",
        ),
        (
            ask("question", "AskUserQuestion", question),
            json!({"allow": false}),
            "denied",
        ),
    ] {
        let id = there(mini, &app.root, request).await["id"].clone();
        let waiting = app.rpc("chat_approvals", json!({})).await;
        assert_eq!(waiting[0]["id"], id, "{waiting}");
        let mut answer = answer;
        answer["id"] = id;
        let answered = app.rpc("chat_answer", answer).await;
        assert_eq!(answered["status"], status, "{answered}");
        assert_eq!(answered["answered_by"], "human:macbook", "{answered}");
    }
    let options = json!([{"label": "Yes"}, {"label": "No"}]);
    let add = json!({"method": "chat_decision_add", "params": {"by": "agent:claude@x", "decisions": [
        {"question": "One?", "options": options}, {"question": "Two?", "options": options}]}});
    there(mini, &app.root, add).await;
    let open = app.rpc("chat_decisions", json!({})).await;
    let answer = json!({"id": open[0]["id"], "option": "Yes"});
    let answered = app.rpc("chat_decision_answer", answer).await;
    assert_eq!(answered["decision"]["state"], "answered", "{answered}");
    assert_eq!(answered["decision"]["closed_by"], "human:macbook");
    let dismissed = app
        .rpc("chat_decision_dismiss", json!({"id": open[1]["id"]}))
        .await;
    assert_eq!(dismissed["state"], "dismissed", "{dismissed}");
    assert_eq!(app.rpc("chat_decisions", json!({})).await, json!([]));

    // Sessions.
    app.idle().await;
    app.rpc("chat_reset", Value::Null).await;
    let sessions = app.rpc("chat_sessions", Value::Null).await;
    let old = app.rpc("chat_show", json!({"id": sessions[0]["id"]})).await;
    assert!(old.to_string().contains("hello [Image #1]"), "{old}");
}

async fn lanes(app: &App) {
    let new = json!({"name": "hand", "intent": "By hand", "actor": "human:me", "thread": null,
        "scope": [], "exclusive": false, "issue": null});
    let lane = app.rpc("lane_new", new).await;
    assert_eq!(lane["provenance"]["actor"]["name"], "macbook", "{lane}");
    let dir = lane["path"].as_str().unwrap().to_owned();
    std::fs::create_dir(format!("{dir}/safe")).unwrap();
    std::fs::write(format!("{dir}/safe/x.txt"), "x\n").unwrap();
    let hand = json!({"lane": "hand"});
    app.until("review", hand.clone(), |r| {
        r["protected_files"] == json!(["safe/x.txt"])
    })
    .await;
    let land = app
        .ask("land", json!({"lane": "hand", "allow_secrets": []}))
        .await;
    assert!(land.unwrap_err().contains("human must approve"));
    let approve = json!({"lane": "hand", "actor": "human:remote"});
    let approved = app.rpc("approve", approve).await;
    assert_eq!(approved["actor"]["name"], "macbook", "{approved}");

    // Every op the app sends.
    for step in serde_json::from_str::<Vec<Value>>(OPS).unwrap() {
        let name = step["op"].as_str().unwrap();
        let reply = app.op(name, step["sends"].clone()).await;
        for key in step["reply"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            assert!(reply.get(key).is_some(), "{name} has no {key}: {reply}");
        }
        match name {
            "test" => {
                assert_eq!(reply["passed"], true, "{reply}");
                assert!(reply.to_string().contains("checked on mini"), "{reply}");
            }
            "land_tested" => assert!(reply["land"]["commit_id"].is_string(), "{reply}"),
            "agent_stop" => assert_eq!(reply["running"], false, "{reply}"),
            _ => {}
        }
    }
    let log = app.rpc("log", json!({"limit": 100})).await;
    assert_eq!(log[0]["lane"], "hand", "{log}");
    let agents = machines::op("nMini", "agents", &json!({})).await.unwrap();
    assert_eq!(agents[0]["repo"], json!(app.root), "{agents}");
    let made = Path::new(agents[0]["lane_path"].as_str().unwrap()).join("made-by.txt");
    tailnet::wait_for("the agent", || {
        std::fs::read_to_string(&made).is_ok_and(|t| t == "mini\n")
    })
    .await;
}

#[tokio::test]
async fn the_app_works_on_the_machine_it_means() {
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

    let root = base.join("project");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(
        root.join("pons.toml"),
        "[[check]]\nname = \"tests\"\nrun = 'echo checked on $MACHINE'\n\n[protect]\npaths = [\"safe/**\"]\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = pons_engine::PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&base.join("lanes")).unwrap();
    drop(repo);
    let app = App {
        root: root.to_str().unwrap().to_owned(),
    };
    for m in [&mini, &book] {
        std::fs::write(
            m.home().join("repos.toml"),
            format!(
                "[[repo]]\npath = {:?}\nname = \"project\"\nadded_at = 1\n",
                app.root
            ),
        )
        .unwrap();
    }
    mini.start(&net, 200).await;
    book.start(&net, 200).await;
    mini_is(machines::State::Connected).await;

    chats(&app, &mini).await;
    lanes(&app).await;

    // None of it touched the project at the same path here.
    let ping = there(&mini, "/", json!({"method": "ping"})).await;
    assert_eq!(ping["repos"], json!([app.root]), "{ping}");
    let ping = there(&book, "/", json!({"method": "ping"})).await;
    assert_eq!(ping["repos"], json!([]), "{ping}");
    assert!(!book.home().join("chat").exists());
    assert_eq!(
        std::fs::read_dir(book.dir.join("fake-out"))
            .unwrap()
            .count(),
        0
    );

    // And what's meant for the one here doesn't reach the mini.
    let here = async |request: Value| {
        let request = serde_json::from_value(request).unwrap();
        pons_api::dispatch(&root, request).await.unwrap()
    };
    let run = json!({"method": "chat_run", "params": {"command": "echo it is $MACHINE"}});
    let id = here(run).await["id"].clone();
    let mut out = String::new();
    for _ in 0..200 {
        let read = json!({"method": "chat_run_output", "params": {"id": id}});
        out = here(read).await.to_string();
        if out.contains("it is book") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(out.contains("it is book"), "{out}");
    here(json!({"method": "chat_send", "params": {"text": "only here"}})).await;
    let log = json!({"limit": 1000});
    let texts = app.rpc("chat_log", log.clone()).await.to_string();
    assert!(!texts.contains("only here") && !texts.contains("it is book"));
    let texts = here(json!({"method": "chat_log", "params": log})).await;
    assert!(!texts.to_string().contains("it is mini"));

    // While the mini is away nothing is kept to send later, or sent here.
    app.idle().await;
    mini.stop().await;
    for _ in 0..2 {
        let e = app.ask("chat_send", json!({"text": "lost"})).await;
        assert_eq!(e.unwrap_err(), "mini is offline");
        mini_is(machines::State::Offline).await;
    }
    mini.start(&net, 200).await;
    mini_is(machines::State::Connected).await;
    app.rpc("chat_send", json!({"text": "back"})).await;
    app.entry(|e| e["kind"] == "user" && e["text"] == "back")
        .await;
    let log = json!({"limit": 1000});
    assert!(
        !app.rpc("chat_log", log.clone())
            .await
            .to_string()
            .contains("lost")
    );
    let texts = here(json!({"method": "chat_log", "params": log})).await;
    assert!(!texts.to_string().contains("lost"), "{texts}");

    // A chat's agent outlives its ponsd; a reset ends it.
    app.idle().await;
    app.rpc("chat_reset", Value::Null).await;
    for _ in 0..400 {
        if here(json!({"method": "chat_status"})).await["running"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    here(json!({"method": "chat_reset"})).await;
    let status = here(json!({"method": "chat_status"})).await;
    assert_eq!(status["live"], false, "{status}");
}
