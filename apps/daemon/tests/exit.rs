//! Queued exits (#129) driven by `ponsd`: an exit with a clean agent lane
//! finishes (tests and lands the lane, removes it, gives the main chat one
//! wrap-up turn, pushes trunk, runs the deploy command), and one whose
//! lane fails its checks pauses (no landing, no deploy, the lane saved to
//! `pons/wip/<lane>` on the remote, never forced). Uses a fake `claude` on
//! ponsd's PATH (no real model calls) and a bare git repo as the remote.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process (to register the repo) and for ponsd.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{Client, Request};
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

/// The CLI tests' fake `claude` (live stream-json mode).
const FAKE_CLAUDE: &str = include_str!("../../cli/tests/fixtures/fake_claude.sh");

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

/// Poll the exit until it has ended.
async fn wait_for_end(client: &mut Client, root: &Path) -> Value {
    let mut last = Value::Null;
    for _ in 0..1800 {
        last = client.call(root, Request::ExitStatus).await.unwrap();
        if matches!(
            last["phase"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the exit didn't end: {last:#}");
}

async fn agent_lane(client: &mut Client, root: &Path, name: &str, file: &str) -> String {
    let lane = client
        .call(
            root,
            Request::LaneNew {
                name: name.into(),
                intent: format!("add {file}"),
                actor: "agent:claude@claude-fake".into(),
                thread: None,
                scope: Vec::new(),
                exclusive: false,
                issue: None,
            },
        )
        .await
        .unwrap();
    let path = lane["path"].as_str().unwrap().to_owned();
    std::fs::write(Path::new(&path).join(file), format!("{file}\n")).unwrap();
    path
}

#[tokio::test]
async fn ponsd_finishes_a_clean_exit_and_pauses_a_failing_one() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };

    let remote = tmp.path().join("remote.git");
    std::fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--quiet", "--bare", "-b", "main"]);
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    // The check fails once a lane adds `broken.txt`.
    std::fs::write(
        root.join("pons.toml"),
        "[[check]]\nname = \"not-broken\"\nrun = \"test ! -f broken.txt\"\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&root, &["push", "--quiet", "origin", "main"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    drop(repo);
    let root = std::fs::canonicalize(&root).unwrap();
    pons_core::registry::add(&root, None).unwrap();

    let bin = tmp.path().join("bin");
    let out = tmp.path().join("fake-out");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(bin.join("claude"))
        .status()
        .unwrap();
    let socket = tmp.path().join("ponsd.sock");
    let mut cmd = tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    cmd.arg("--socket")
        .arg(&socket)
        .env("PONS_HOME", &home)
        .env(
            "PATH",
            format!("{}:{}", bin.display(), pons_testkit::base_path()),
        )
        .env("FAKE_OUT", &out)
        .env("PONS_EXIT_SETTLE_MS", "0")
        .env("PONS_EXIT_INTERVAL_MS", "200")
        .env("PONS_CHAT_IDLE_SECS", "600")
        .env_remove("PONS_CHAT_LIVE")
        .env_remove("PONS_CLAUDE")
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut daemon = cmd.spawn().expect("start ponsd");
    let mut log = BufReader::new(daemon.stderr.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(line) = log.next_line().await.unwrap() {
            if line.contains("listening on") {
                return;
            }
        }
        panic!("ponsd exited early");
    })
    .await
    .expect("ponsd starts");
    tokio::spawn(async move {
        while let Ok(Some(line)) = log.next_line().await {
            eprintln!("{line}");
        }
    });
    let mut client = Client::connect(&socket).await.unwrap();

    // --- Finish: one clean agent lane and a deploy command. ---
    agent_lane(&mut client, &root, "feature", "feature.txt").await;
    let deployed = tmp.path().join("deployed.txt");
    let set = client
        .call(
            &root,
            Request::Deploy {
                set: Some(format!("echo deployed > {}", deployed.display())),
                clear: false,
            },
        )
        .await
        .unwrap();
    assert!(
        set["command"]
            .as_str()
            .unwrap()
            .starts_with("echo deployed")
    );
    let queued = client
        .call(&root, Request::ExitQueue { from: None })
        .await
        .unwrap();
    assert_eq!(queued["phase"], "queued");
    // One at a time.
    assert!(
        client
            .call(&root, Request::ExitQueue { from: None })
            .await
            .is_err()
    );
    let done = wait_for_end(&mut client, &root).await;
    assert_eq!(done["phase"], "done", "{done:#}");
    assert_eq!(done["outcome"], "finish", "{done:#}");
    assert_eq!(done["lanes"][0]["lane"], "feature");
    assert_eq!(done["lanes"][0]["state"], "landed", "{done:#}");
    assert!(
        done["deploy"]
            .as_str()
            .unwrap()
            .starts_with("ran `echo deployed"),
        "{done:#}"
    );
    assert_eq!(std::fs::read_to_string(&deployed).unwrap(), "deployed\n");
    // Trunk (with the landing) is on the remote.
    let trunk = git(&root, &["rev-parse", "main"]);
    assert_eq!(git(&remote, &["rev-parse", "main"]), trunk);
    assert!(git(&remote, &["ls-tree", "--name-only", "main"]).contains("feature.txt"));
    // The landed lane is gone.
    let lanes = client.call(&root, Request::Lanes).await.unwrap();
    assert!(lanes.as_array().unwrap().is_empty(), "{lanes:#}");
    // The chat got one wrap-up turn, told to finish, and the outcome is in
    // its transcript and status.
    let prompt = std::fs::read_to_string(out.join("prompt-0.txt")).unwrap();
    assert!(
        prompt.contains("[Pons exit] Queued exit: finish"),
        "{prompt}"
    );
    assert!(prompt.contains("Landed `feature`"), "{prompt}");
    assert!(prompt.contains("pushes trunk to origin"), "{prompt}");
    let chat = client
        .call(
            &root,
            Request::ChatLog {
                since: None,
                limit: Some(200),
                wait_ms: None,
                decisions_rev: None,
            },
        )
        .await
        .unwrap();
    assert!(
        chat["entries"].as_array().unwrap().iter().any(|e| {
            e["kind"] == "notice"
                && e["text"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("Queued exit: Finished."))
        }),
        "{chat:#}"
    );
    assert_eq!(chat["status"]["exit"]["phase"], "done");
    // Dismissed: gone from the status.
    let dismissed = client.call(&root, Request::ExitCancel).await.unwrap();
    assert!(dismissed.is_null());

    // --- Cancel while waiting. ---
    let _ = client
        .call(&root, Request::ExitQueue { from: None })
        .await
        .unwrap();
    let cancelled = client.call(&root, Request::ExitCancel).await.unwrap();
    assert_eq!(cancelled["phase"], "cancelled");
    let _ = client.call(&root, Request::ExitCancel).await.unwrap();

    // --- Pause: the lane fails its checks. ---
    agent_lane(&mut client, &root, "wip", "broken.txt").await;
    let _ = client
        .call(&root, Request::ExitQueue { from: None })
        .await
        .unwrap();
    let paused = wait_for_end(&mut client, &root).await;
    assert_eq!(paused["phase"], "done", "{paused:#}");
    assert_eq!(paused["outcome"], "pause", "{paused:#}");
    assert_eq!(paused["lanes"][0]["state"], "saved", "{paused:#}");
    assert!(
        paused["reasons"][0]
            .as_str()
            .unwrap()
            .contains("not-broken"),
        "{paused:#}"
    );
    assert_eq!(paused["deploy"], "skipped: a paused exit never deploys");
    // Nothing landed: trunk and the remote's trunk didn't move.
    assert_eq!(git(&root, &["rev-parse", "main"]), trunk);
    assert_eq!(git(&remote, &["rev-parse", "main"]), trunk);
    // The lane is on its own branch, and still here.
    assert!(git(&remote, &["ls-tree", "--name-only", "pons/wip/wip"]).contains("broken.txt"));
    let lanes = client.call(&root, Request::Lanes).await.unwrap();
    assert_eq!(lanes[0]["name"], "wip");
    let prompt = std::fs::read_to_string(out.join("prompt-1.txt")).unwrap();
    assert!(
        prompt.contains("[Pons exit] Queued exit: pause"),
        "{prompt}"
    );
    assert!(prompt.contains("pons/wip/<lane>"), "{prompt}");

    // Saving again after the lane changed moves the branch forward without
    // forcing: a checkpoint commit on top of what's there.
    let before = git(&remote, &["rev-parse", "pons/wip/wip"]);
    let wip = lanes[0]["path"].as_str().unwrap();
    std::fs::write(Path::new(wip).join("more.txt"), "more\n").unwrap();
    let pushed = client
        .call(&root, Request::PushLane { lane: "wip".into() })
        .await
        .unwrap();
    assert_eq!(pushed["pushed"], json!(true), "{pushed:#}");
    let after = git(&remote, &["rev-parse", "pons/wip/wip"]);
    assert_ne!(after, before);
    git(&remote, &["merge-base", "--is-ancestor", &before, &after]);
    assert!(git(&remote, &["ls-tree", "--name-only", "pons/wip/wip"]).contains("more.txt"));

    daemon.kill().await.unwrap();
}
