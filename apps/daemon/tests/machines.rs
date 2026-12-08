//! Two of the owner's machines finding and using each other (L117): the
//! app's side of the MacBook (`pons_api::machines`, in this process) against
//! two real `ponsd`s on a made-up tailnet.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use pons_api::machines::{self, Machine as Listed, State};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes};

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Wait until the MacBook lists the mini like this.
async fn mini_is(state: State) -> Listed {
    let mut last = None;
    for _ in 0..400 {
        let list = machines::list().unwrap();
        assert!(list[0].this);
        if let Some(m) = list.into_iter().find(|m| m.id == "nMini") {
            if m.state == state {
                return m;
            }
            last = Some(m);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the mini isn't {state:?}: {last:?}");
}

#[tokio::test]
async fn machines_find_and_use_each_other() {
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    let tmp = tempfile::tempdir().unwrap();
    let mini_node = node("nMini", "mini", "100.64.0.1");
    let book_node = node("nBook", "macbook", "100.64.0.2");
    // Neither has Pons, so neither is listed.
    let mut phone = node("nPhone", "iphone", "100.64.0.3");
    phone["OS"] = json!("iOS");
    let bare = node("nBare", "bare", "100.64.0.4");
    let mut mini = Machine::new(
        tmp.path(),
        "mini",
        &mini_node,
        std::slice::from_ref(&book_node),
    );
    let mut book = Machine::new(tmp.path(), "book", &book_node, &[mini_node, phone, bare]);
    let net = routes(&[("100.64.0.1", mini.port), ("100.64.0.2", book.port)]);
    // SAFETY: as above.
    unsafe {
        for var in tailnet::RUN_ENV {
            std::env::remove_var(var);
        }
        std::env::set_var("PONS_HOME", book.home());
        std::env::set_var("PONS_TEST_TAILNET", &net);
        std::env::set_var("PONS_TAILSCALE_CLI", book.tailscale.cli());
        std::env::set_var(
            "PONS_SECRET_BACKEND",
            format!("file:{}", book.dir.join("keychain").display()),
        );
    }

    // A project on the mini.
    let root = tmp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = pons_engine::PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    drop(repo);
    let root = root.to_str().unwrap().to_owned();
    std::fs::write(
        mini.home().join("repos.toml"),
        format!("[[repo]]\npath = {root:?}\nname = \"project\"\nadded_at = 1\n"),
    )
    .unwrap();

    // They connect with nobody doing anything.
    mini.start(&net, 200).await;
    book.start(&net, 200).await;
    let m = mini_is(State::Connected).await;
    assert_eq!((m.name.as_str(), m.this, m.online), ("mini", false, true));
    assert_eq!(m.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(m.os.as_deref(), Some("macos"));
    assert!(m.last_seen.is_some());
    assert_eq!(m.repos[0]["name"], "project");
    assert_eq!(m.repos[0]["path"], json!(root));
    let list = machines::list().unwrap();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(
        (list[0].id.as_str(), list[0].name.as_str()),
        ("nBook", "macbook")
    );
    assert_eq!(machines::connected(), ["nMini"]);

    // The token is in the keychain only.
    let token = std::fs::read_dir(book.dir.join("keychain"))
        .unwrap()
        .find_map(|f| std::fs::read_to_string(f.unwrap().path()).ok())
        .unwrap();
    assert!(token.starts_with("pons_"));
    for file in std::fs::read_dir(book.home()).unwrap() {
        let path = file.unwrap().path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            assert!(!text.contains(token.trim()), "{}", path.display());
        }
    }

    // Requests, as the owner on this machine whoever they say they are.
    let new = json!({"method": "lane_new", "params": {
        "name": "from-afar", "intent": "try", "actor": "human:someone", "thread": null}});
    let seen: Mutex<Vec<Value>> = Mutex::default();
    let following = machines::follow_events("nMini", || {}, |e| seen.lock().unwrap().push(e));
    let asking = async {
        // Until it's listening, events are missed.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let lane = machines::rpc("nMini", &root, &new).await.unwrap();
        for _ in 0..100 {
            let heard = seen
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["type"] == "request" && e["method"] == "lane_new");
            if heard {
                return lane;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no event: {:?}", seen.lock().unwrap());
    };
    let lane = tokio::select! {
        lane = asking => lane,
        ended = following => panic!("the events ended: {ended:?}"),
    };
    let actor = &lane["provenance"]["actor"];
    assert_eq!(actor["kind"], "human", "{lane}");
    assert_eq!(actor["name"], "macbook", "{lane}");
    let status = json!({"method": "status", "params": {"lane": "from-afar"}});
    assert!(machines::rpc("nMini", &root, &status).await.is_ok());

    // With an owner's rights: what each of these says is wrong isn't that it
    // isn't permitted.
    let mode = json!({"method": "chat_mode", "params": {"mode": "ask"}});
    let set = machines::rpc("nMini", &root, &mode).await;
    assert!(set.is_ok(), "{set:?}");
    for request in [
        json!({"method": "chat_run_stop", "params": {"id": 999}}),
        json!({"method": "approve", "params": {"lane": "nope", "actor": "human:remote"}}),
    ] {
        let e = machines::rpc("nMini", &root, &request).await.unwrap_err();
        // The machine's name is put before what its ponsd refused.
        assert!(!e.starts_with("mini"), "{e}");
    }

    // A long poll is waited for.
    let poll = json!({"method": "chat_log", "params": {"since": 1_000_000, "wait_ms": 6000}});
    let asked = std::time::Instant::now();
    let polled = machines::rpc("nMini", &root, &poll).await;
    assert!(polled.is_ok(), "{polled:?}");
    assert!(asked.elapsed() > Duration::from_secs(5), "{polled:?}");

    // The app's name for a project elsewhere is never a project, here or there.
    let elsewhere = format!("@machine:nMini:{root}");
    let there = machines::rpc("nMini", &elsewhere, &status).await;
    let op = machines::op("nMini", "tasks", &json!({ "repo": elsewhere })).await;
    let status_here = serde_json::from_value(status.clone()).unwrap();
    let here = pons_api::dispatch(Path::new(&elsewhere), status_here).await;
    let mut socket = pons_api::Client::connect(&book.dir.join("sock"))
        .await
        .unwrap();
    let ponsd = socket
        .call(Path::new(&elsewhere), pons_api::Request::Lanes)
        .await;
    for refused in [there, op, here, ponsd] {
        let e = refused.unwrap_err();
        assert!(e.contains("on another machine"), "{e}");
    }
    assert!(pons_engine::find_root(Path::new(&elsewhere)).is_err());
    let tasks = machines::op("nMini", "tasks", &json!({ "repo": root })).await;
    assert!(tasks.is_ok(), "{tasks:?}");
    // What goes wrong there is said as it is.
    let missing = json!({"method": "status", "params": {"lane": "nope"}});
    let e = machines::rpc("nMini", &root, &missing).await.unwrap_err();
    assert!(e.contains("nope"), "{e}");
    assert!(machines::op("nMini", "../rpc", &json!({})).await.is_err());
    assert!(machines::rpc("nOther", &root, &status).await.is_err());

    // Not from a chat or an agent.
    for var in ["PONS_CHAT", "PONS_LANE"] {
        // SAFETY: single-threaded runtime; the tasks here don't read it.
        unsafe { std::env::set_var(var, "x") };
        let e = machines::rpc("nMini", &root, &status).await.unwrap_err();
        assert!(e.contains("owner's"), "{e}");
        assert!(machines::op("nMini", "repos", &json!({})).await.is_err());
        assert!(
            machines::follow_events("nMini", || {}, |_| {})
                .await
                .is_err()
        );
        assert!(machines::allow("nMini").is_err());
        // SAFETY: as above.
        unsafe { std::env::remove_var(var) };
    }

    // The other machine forgot this one: they sort it out.
    std::fs::remove_file(mini.home().join("remote-tokens.toml")).unwrap();
    let mut back = Err(String::new());
    for _ in 0..200 {
        back = machines::rpc("nMini", &root, &status).await;
        if back.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    back.unwrap();

    // Offline, it keeps its projects.
    mini.stop().await;
    let e = machines::rpc("nMini", &root, &status).await.unwrap_err();
    assert_eq!(e, "mini is offline");
    let m = mini_is(State::Offline).await;
    assert!(!m.online);
    assert_eq!(m.repos[0]["name"], "project");
    assert!(machines::connected().is_empty());

    // Removed here, it stays out, and is listed so the owner can allow it
    // again. The mini is off so that it doesn't keep asking meanwhile.
    let before = machines::list_version();
    pons_api::paired_devices::remove("mini").unwrap();
    assert_ne!(machines::list_version(), before);
    assert!(mini_is(State::Offline).await.removed);
    assert!(book.refused("100.64.0.1").await.contains("removed"));
    let allowed = machines::allow("nMini").unwrap();
    assert_eq!(allowed["note"], Value::Null, "{allowed}");
    assert!(!mini_is(State::Offline).await.removed);
    assert_eq!(book.enroll(Some("100.64.0.1"), &[]).await.0, 200);

    // Marked as shared, it's kept away from.
    mini.start(&net, 200).await;
    mini_is(State::Connected).await;
    book.share("me@mini.tail1.ts.net");
    let m = mini_is(State::Excluded).await;
    assert!(m.repos.is_empty());
    let e = machines::rpc("nMini", &root, &status).await.unwrap_err();
    assert!(e.contains("shared"), "{e}");
}
