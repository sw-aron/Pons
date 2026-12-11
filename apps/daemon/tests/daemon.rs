//! Runs the real `ponsd` binary on a private socket and drives it with the
//! `pons-api` client.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{Client, Request};
use pons_engine::PonsRepo;
use tokio::io::{AsyncBufReadExt, BufReader};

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

struct Daemon {
    child: tokio::process::Child,
    log: tokio::io::Lines<BufReader<tokio::process::ChildStderr>>,
    socket: PathBuf,
}

impl Daemon {
    async fn start(socket: &Path) -> Self {
        Self::start_with(socket, 100, &[]).await
    }

    async fn start_with(socket: &Path, debounce_ms: u64, envs: &[(&str, &str)]) -> Self {
        let mut child =
            tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")))
                // Never read the user's ~/.pons (registry, remote.toml).
                .env("PONS_HOME", socket.parent().unwrap().join("pons-home"))
                .envs(envs.iter().copied())
                .arg("--socket")
                .arg(socket)
                .arg("--debounce-ms")
                .arg(debounce_ms.to_string())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("start ponsd");
        let log = BufReader::new(child.stderr.take().unwrap()).lines();
        let mut daemon = Self {
            child,
            log,
            socket: socket.to_owned(),
        };
        daemon.wait_for_log("listening on").await;
        daemon
    }

    /// Wait until ponsd logs a line containing `needle`.
    async fn wait_for_log(&mut self, needle: &str) -> String {
        let wait = async {
            while let Some(line) = self.log.next_line().await.unwrap() {
                if line.contains(needle) {
                    return line;
                }
            }
            panic!("ponsd exited before logging {needle:?}");
        };
        tokio::time::timeout(Duration::from_secs(15), wait)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for ponsd to log {needle:?}"))
    }

    async fn client(&self) -> Client {
        Client::connect(&self.socket)
            .await
            .expect("connect to ponsd")
    }
}

async fn fixture(tmp: &Path) -> PathBuf {
    let root = tmp.join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    // Git for Windows checks files out with CRLF unless told not to.
    git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.join("lanes")).unwrap();
    root
}

#[tokio::test]
async fn daemon_serves_requests_and_snapshots_automatically() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let mut daemon = Daemon::start(&socket).await;
    let mut client = daemon.client().await;

    let ping = client.call(Path::new("/"), Request::Ping).await.unwrap();
    assert_eq!(ping["name"], "ponsd");
    let version = client.daemon_version().await.unwrap();
    assert!(version.handshake);
    assert_eq!(version.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert!(
        version
            .binary
            .as_ref()
            .is_some_and(|b| b.file_stem() == Some("ponsd".as_ref())),
        "{version:?}"
    );

    let lane = client
        .call(
            &root,
            Request::LaneNew {
                name: "auto".into(),
                intent: "add notes".into(),
                actor: "agent:claude@claude-opus-5-5".into(),
                thread: Some("t3://thread/daemon".into()),
                scope: Vec::new(),
                exclusive: false,
                issue: None,
            },
        )
        .await
        .unwrap();
    let lane_path = PathBuf::from(lane["path"].as_str().unwrap());
    daemon.wait_for_log("serving").await;

    // Write in the lane and let the watcher pick it up: no pons command runs.
    std::fs::write(lane_path.join("notes.md"), "captured automatically\n").unwrap();
    let line = daemon.wait_for_log("snapshotted").await;
    assert!(line.contains("auto"), "{line}");

    // The daemon knows about the repo now.
    let ping = client.call(Path::new("/"), Request::Ping).await.unwrap();
    let canonical_root = pons_platform::paths::canonicalize(&root).unwrap();
    assert_eq!(ping["repos"][0], canonical_root.display().to_string());

    // Requests can address the repo through the lane's path too.
    let status = client
        .call(
            &lane_path,
            Request::Status {
                lane: "auto".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(status["files"][0]["path"], "notes.md");

    let landed = client
        .call(
            &root,
            Request::Land {
                lane: "auto".into(),
                allow_secrets: Vec::new(),
                drop_frozen_edits: false,
                waived_version: None,
                set: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        git(&root, &["rev-parse", "main"]),
        landed["commit_id"].as_str().unwrap()
    );

    // Errors come back as errors, and the connection stays usable.
    let err = client
        .call(
            &root,
            Request::Land {
                lane: "nope".into(),
                allow_secrets: Vec::new(),
                drop_frozen_edits: false,
                waived_version: None,
                set: None,
            },
        )
        .await
        .unwrap_err();
    assert!(err.contains("no lane named"), "{err}");
    let lanes = client.call(&root, Request::Lanes).await.unwrap();
    assert_eq!(lanes.as_array().unwrap().len(), 1);

    // A second daemon refuses to take over the same socket.
    let second = pons_testkit::command(env!("CARGO_BIN_EXE_ponsd"))
        .env("PONS_HOME", socket.parent().unwrap().join("pons-home"))
        .arg("--socket")
        .arg(&socket)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already listening"));

    daemon.child.kill().await.unwrap();
}

#[tokio::test]
async fn concurrent_clients_are_serialized_per_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let daemon = Daemon::start(&socket).await;

    // Several "agents" create lanes and land at the same time.
    let mut tasks = Vec::new();
    for i in 0..4 {
        let socket = socket.clone();
        let root = root.clone();
        tasks.push(tokio::spawn(async move {
            let mut client = Client::connect(&socket).await.unwrap();
            let name = format!("agent{i}");
            let lane = client
                .call(
                    &root,
                    Request::LaneNew {
                        name: name.clone(),
                        intent: format!("add file {i}"),
                        actor: format!("agent:bot{i}"),
                        thread: None,
                        scope: Vec::new(),
                        exclusive: false,
                        issue: None,
                    },
                )
                .await
                .unwrap();
            let path = PathBuf::from(lane["path"].as_str().unwrap());
            std::fs::write(path.join(format!("file{i}.txt")), format!("{i}\n")).unwrap();
            client
                .call(
                    &root,
                    Request::Land {
                        lane: name,
                        allow_secrets: Vec::new(),
                        drop_frozen_edits: false,
                        waived_version: None,
                        set: None,
                    },
                )
                .await
                .unwrap()
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    for i in 0..4 {
        assert_eq!(
            git(&root, &["show", &format!("main:file{i}.txt")]),
            i.to_string()
        );
    }
    assert_eq!(
        git(&root, &["rev-list", "--count", "main"]),
        "5",
        "linear: initial + 4 landings"
    );
    drop(daemon);
}

/// A plain `git commit` in the main checkout reaches trunk with no pons command.
#[tokio::test]
async fn daemon_adopts_plain_git_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let mut daemon = Daemon::start(&socket).await;
    let mut client = daemon.client().await;
    // Opening the repo starts its watcher.
    client.call(&root, Request::Lanes).await.unwrap();
    daemon.wait_for_log("serving").await;

    std::fs::write(root.join("README.md"), "# demo\n\nedited with plain git\n").unwrap();
    git(&root, &["commit", "--quiet", "-am", "plain git edit"]);
    wait_for_adoption(&mut client, &root, "plain git edit").await;
    assert_eq!(
        git(&root, &["rev-parse", "main"]),
        git(&root, &["rev-parse", "HEAD"])
    );
    let log = client.call(&root, Request::Log { limit: 5 }).await.unwrap();
    assert_eq!(log[0]["intent"], "plain git edit");
}

/// Wait until the daemon has put the main checkout's HEAD onto trunk. (Not
/// by its log: the main checkout's snapshot adopts too, without logging, and
/// may get there first when git moves HEAD mid-way.)
async fn wait_for_adoption(client: &mut Client, root: &Path, intent: &str) {
    for _ in 0..150 {
        let log = client.call(root, Request::Log { limit: 1 }).await.unwrap();
        if log[0]["intent"] == intent {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("ponsd never adopted {intent:?} onto trunk");
}

/// A `git merge` in the main checkout reaches trunk as one landing with both parents.
#[tokio::test]
async fn daemon_adopts_plain_git_merges() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let mut daemon = Daemon::start(&socket).await;
    let mut client = daemon.client().await;
    client.call(&root, Request::Lanes).await.unwrap();
    daemon.wait_for_log("serving").await;

    let trunk = git(&root, &["rev-parse", "main"]);
    git(&root, &["branch", "feature", "main"]);
    git(&root, &["checkout", "--quiet", "feature"]);
    std::fs::write(root.join("feature.txt"), "feature\n").unwrap();
    git(&root, &["add", "feature.txt"]);
    git(&root, &["commit", "--quiet", "-m", "feature work"]);
    let feature = git(&root, &["rev-parse", "HEAD"]);
    git(&root, &["checkout", "--quiet", "--detach", "main"]);
    git(
        &root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge feature",
            "feature",
        ],
    );
    wait_for_adoption(&mut client, &root, "Merge feature").await;
    assert_eq!(
        git(&root, &["rev-list", "--parents", "-n1", "main"]),
        format!("{} {trunk} {feature}", git(&root, &["rev-parse", "HEAD"]))
    );
    let log = client.call(&root, Request::Log { limit: 5 }).await.unwrap();
    assert_eq!(log[0]["intent"], "Merge feature");
}

/// Undo and handoff notes are plain requests, so they work through ponsd
/// (which keeps the repo open and watches the lane while files change).
#[tokio::test]
async fn undo_and_notes_through_the_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let daemon = Daemon::start(&socket).await;
    let mut client = daemon.client().await;
    let lane = client
        .call(
            &root,
            Request::LaneNew {
                name: "u".into(),
                intent: "try undo".into(),
                actor: "agent:claude".into(),
                thread: None,
                scope: Vec::new(),
                exclusive: false,
                issue: None,
            },
        )
        .await
        .unwrap();
    let lane_path = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(lane_path.join("f.txt"), "good\n").unwrap();
    snapshot_lane(&mut client, &root, "u").await;
    std::fs::write(lane_path.join("f.txt"), "bad\n").unwrap();
    snapshot_lane(&mut client, &root, "u").await;

    let undone = client
        .call(
            &root,
            Request::Undo {
                lane: "u".into(),
                to: None,
            },
        )
        .await
        .unwrap();
    assert!(undone["restored"].is_string(), "{undone}");
    assert_eq!(
        std::fs::read_to_string(lane_path.join("f.txt")).unwrap(),
        "good\n"
    );
    // The daemon's own snapshots after the undo see a clean lane.
    let after = snapshot_lane(&mut client, &root, "u").await;
    assert_eq!(after["changed"], false, "{after}");

    client
        .call(
            &root,
            Request::Note {
                lane: "u".into(),
                text: Some("next: land it".into()),
                clear: false,
                actor: Some("agent:claude".into()),
            },
        )
        .await
        .unwrap();
    let status = client
        .call(&root, Request::Status { lane: "u".into() })
        .await
        .unwrap();
    assert_eq!(status["note"]["text"], "next: land it");
}

async fn snapshot_lane(client: &mut Client, root: &Path, lane: &str) -> serde_json::Value {
    client
        .call(
            root,
            Request::Snapshot {
                lane: Some(lane.into()),
            },
        )
        .await
        .unwrap()
}

/// A full scan, without the daemon's watcher, of lane `lane`: it must find
/// nothing the watched snapshot before it missed.
#[cfg(unix)]
async fn assert_nothing_missed(root: &Path, lane: &str, step: &str) {
    let repo = PonsRepo::open(root).unwrap();
    let full = repo.snapshot(Some(lane)).await.unwrap();
    assert!(
        !full.changed,
        "{step}: the watched snapshot missed a change"
    );
}

/// Snapshots of watched workspaces only look at the paths the watcher saw
/// change, and still catch everything (issue #12).
#[cfg(unix)]
#[tokio::test]
async fn watched_snapshots_only_look_at_changed_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    std::fs::create_dir(root.join("dir")).unwrap();
    std::fs::write(root.join("dir/one.txt"), "1\n").unwrap();
    std::fs::write(root.join("dir/two.txt"), "2\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "more files"]);
    let socket = tmp.path().join("ponsd.sock");
    // No auto-snapshots during this test (they'd race the requests below for
    // each change); `auto_snapshots_use_watched_paths` covers those.
    let daemon = Daemon::start_with(&socket, 600_000, &[("PONS_WATCH_TEST_HOOKS", "1")]).await;
    let mut client = daemon.client().await;
    let lane = client
        .call(
            &root,
            Request::LaneNew {
                name: "w".into(),
                intent: "watched".into(),
                actor: "human:test".into(),
                thread: None,
                scope: Vec::new(),
                exclusive: false,
                issue: None,
            },
        )
        .await
        .unwrap();
    let lane = PathBuf::from(lane["path"].as_str().unwrap());

    // The first snapshot since watching scans everything.
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert!(snap.get("watched_paths").is_none(), "{snap}");

    // Nothing changed: an empty list, nothing scanned.
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert_eq!(snap["changed"], false, "{snap}");
    assert_eq!(snap["watched_paths"], 0, "{snap}");

    // Each step changes files and snapshots right away (no waiting for the
    // watcher: the snapshot syncs with it), then checks a full scan agrees.
    type Step = (&'static str, Box<dyn Fn(&Path)>);
    let steps: Vec<Step> = vec![
        (
            "edit",
            Box::new(|l| std::fs::write(l.join("a.txt"), "edited\n").unwrap()),
        ),
        (
            "new file in a new directory",
            Box::new(|l| {
                std::fs::create_dir_all(l.join("new/deeper")).unwrap();
                std::fs::write(l.join("new/deeper/n.txt"), "n\n").unwrap();
            }),
        ),
        (
            "delete",
            Box::new(|l| std::fs::remove_file(l.join("README.md")).unwrap()),
        ),
        (
            "rename",
            Box::new(|l| std::fs::rename(l.join("a.txt"), l.join("b.txt")).unwrap()),
        ),
        (
            "directory move",
            Box::new(|l| std::fs::rename(l.join("dir"), l.join("moved")).unwrap()),
        ),
        (
            "symlink",
            Box::new(|l| std::os::unix::fs::symlink("b.txt", l.join("link")).unwrap()),
        ),
        (
            "symlink retarget",
            Box::new(|l| {
                std::fs::remove_file(l.join("link")).unwrap();
                std::os::unix::fs::symlink("moved/one.txt", l.join("link")).unwrap();
            }),
        ),
        (
            "directory removed",
            Box::new(|l| std::fs::remove_dir_all(l.join("new")).unwrap()),
        ),
    ];
    for (step, change) in &steps {
        change(&lane);
        let snap = snapshot_lane(&mut client, &root, "w").await;
        assert_eq!(snap["changed"], true, "{step}: {snap}");
        assert!(
            snap["watched_paths"].as_u64().unwrap() >= 1,
            "{step}: {snap}"
        );
        assert_nothing_missed(&root, "w", step).await;
    }

    // Ignored files stay ignored, and a .gitignore change scans everything,
    // so files it stops ignoring are picked up.
    std::fs::write(lane.join(".gitignore"), "*.log\n").unwrap();
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert!(snap.get("watched_paths").is_none(), "{snap}");
    std::fs::write(lane.join("build.log"), "noise\n").unwrap();
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert_eq!(snap["changed"], false, "ignored file: {snap}");
    assert_eq!(snap["watched_paths"], 1, "{snap}");
    std::fs::write(lane.join(".gitignore"), "").unwrap();
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert_eq!(snap["changed"], true, "unignored file: {snap}");
    assert!(snap.get("watched_paths").is_none(), "{snap}");
    assert_nothing_missed(&root, "w", "unignore").await;

    // Changes the watcher never reports aren't seen by a watched snapshot...
    std::fs::write(lane.join(".jj/pons-test-pause"), "").unwrap();
    std::fs::write(lane.join("unseen.txt"), "the OS dropped this event\n").unwrap();
    std::fs::write(lane.join(".jj/pons-test-resume"), "").unwrap();
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert_eq!(snap["changed"], false, "{snap}");
    // ...which is why a rescan notice (queue overflow, dropped events) makes
    // the next snapshot a full scan, and that one finds them.
    std::fs::write(lane.join(".jj/pons-test-rescan"), "").unwrap();
    let snap = snapshot_lane(&mut client, &root, "w").await;
    assert_eq!(snap["changed"], true, "{snap}");
    assert!(snap.get("watched_paths").is_none(), "{snap}");
    assert_nothing_missed(&root, "w", "rescan").await;
}

#[tokio::test]
async fn auto_snapshots_use_watched_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let mut daemon = Daemon::start(&socket).await;
    let mut client = daemon.client().await;
    let lane = client
        .call(
            &root,
            Request::LaneNew {
                name: "w".into(),
                intent: "watched".into(),
                actor: "human:test".into(),
                thread: None,
                scope: Vec::new(),
                exclusive: false,
                issue: None,
            },
        )
        .await
        .unwrap();
    let lane = PathBuf::from(lane["path"].as_str().unwrap());
    // The first one since watching scans everything...
    std::fs::write(lane.join("one.txt"), "1\n").unwrap();
    let line = daemon.wait_for_log("snapshotted w").await;
    assert!(line.contains("full scan"), "{line}");
    // ...later ones look at what changed.
    std::fs::write(lane.join("two.txt"), "2\n").unwrap();
    let line = daemon.wait_for_log("snapshotted w").await;
    assert!(line.contains("1 watched path"), "{line}");
    let status = client
        .call(&root, Request::Status { lane: "w".into() })
        .await
        .unwrap();
    assert_eq!(status["files"].as_array().unwrap().len(), 2, "{status}");
}

/// L138: over the local socket, closing a decision needs a person named and
/// a person's client, and ponsd records the process on the other end as the
/// OS reports it, whatever the client says about itself.
#[tokio::test]
async fn decisions_record_the_local_process_that_closed_them() {
    use pons_api::chat::decisions::{DecisionAnswer, DecisionOption, NewDecision};
    use pons_api::via::{ClientKind, Via};
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(tmp.path()).await;
    let socket = tmp.path().join("ponsd.sock");
    let daemon = Daemon::start(&socket).await;
    let mut client = daemon.client().await;
    let option = |label: &str| DecisionOption {
        label: label.into(),
        description: None,
    };
    let ask = |question: &str| NewDecision {
        question: question.into(),
        options: vec![option("Yes"), option("No")],
        ..Default::default()
    };
    client
        .call(
            &root,
            Request::ChatDecisionAdd {
                decisions: vec![ask("Pay?"), ask("Rename?")],
                by: Some("agent:main-chat".into()),
            },
        )
        .await
        .unwrap();

    let answer = |by: Option<&str>, via: Option<Via>| Request::ChatDecisionAnswer {
        answer: DecisionAnswer {
            id: 1,
            option: Some("Yes".into()),
            by: by.map(str::to_owned),
            via,
            ..Default::default()
        },
    };
    let phone = Via {
        device: Some("iPhone".into()),
        token: Some("t".into()),
        checked: true,
        ..Via::said(ClientKind::Phone)
    };
    for (request, why) in [
        // No silent owner default.
        (answer(None, Some(Via::said(ClientKind::Cli))), "say who"),
        // A program that doesn't say what it is.
        (answer(Some("human:me"), None), "unnamed program"),
        // Nor can it pass for a phone: only remote access says that.
        (answer(Some("human:me"), Some(phone)), "unnamed program"),
        (
            Request::ChatDecisionDismiss {
                id: 1,
                by: None,
                via: Some(Via::said(ClientKind::Desktop)),
            },
            "say who",
        ),
    ] {
        let err = client.call(&root, request).await.unwrap_err();
        assert!(err.contains(why), "{err}");
    }

    let dismissed = client
        .call(
            &root,
            Request::ChatDecisionDismiss {
                id: 2,
                by: Some("human:me".into()),
                via: Some(Via::said(ClientKind::Desktop)),
            },
        )
        .await
        .unwrap();
    let via = &dismissed["closed_via"];
    assert_eq!(via["client"], "desktop", "{dismissed}");
    assert_eq!(via["pid"], std::process::id(), "{dismissed}");
    let program = std::path::Path::new(via["program"].as_str().unwrap());
    assert_eq!(
        program.canonicalize().unwrap(),
        std::env::current_exe().unwrap().canonicalize().unwrap()
    );
    assert!(via.get("checked").is_none(), "the client's own word: {via}");
    let all = client
        .call(&root, Request::ChatDecisions { all: true })
        .await
        .unwrap();
    assert_eq!(all[0]["state"], "open", "{all}");
    assert_eq!(all[1]["closed_via"], *via, "{all}");
}
