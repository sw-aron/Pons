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
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ponsd"))
            // Never read the user's ~/.pons (registry, remote.toml).
            .env("PONS_HOME", socket.parent().unwrap().join("pons-home"))
            .arg("--socket")
            .arg(socket)
            .arg("--debounce-ms")
            .arg("100")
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
    let canonical_root = std::fs::canonicalize(&root).unwrap();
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
                set: None,
            },
        )
        .await
        .unwrap_err();
    assert!(err.contains("no lane named"), "{err}");
    let lanes = client.call(&root, Request::Lanes).await.unwrap();
    assert_eq!(lanes.as_array().unwrap().len(), 1);

    // A second daemon refuses to take over the same socket.
    let second = Command::new(env!("CARGO_BIN_EXE_ponsd"))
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
    daemon.wait_for_log("adopted 1 git commit").await;
    assert_eq!(
        git(&root, &["rev-parse", "main"]),
        git(&root, &["rev-parse", "HEAD"])
    );
    let log = client.call(&root, Request::Log { limit: 5 }).await.unwrap();
    assert_eq!(log[0]["intent"], "plain git edit");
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
    daemon.wait_for_log("adopted 1 git commit").await;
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
