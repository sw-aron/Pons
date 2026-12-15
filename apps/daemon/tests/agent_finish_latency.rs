//! L162: a blocked repository review must not delay detached completions,
//! including queued handoffs and the last step, in idle and live chats.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_api::{AgentStartOptions, Client, Request};
use pons_engine::PonsRepo;
use serde_json::Value;

// Echo input immediately, while HOLD_CHAT keeps a turn open across inputs.
// This checks both FIFO delivery and the runner's turn_input acknowledgement.
const CHAT: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$FAKE_OUT/received"
  u=$(printf '%s\n' "$line" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')
  echo '{"type":"user","message":{"role":"user","content":"replayed"},"uuid":"'"$u"'","isReplay":true}'
  case "$line" in *HOLD_CHAT*) touch "$FAKE_OUT/holding";; esac
  echo '{"type":"assistant","message":{"content":[{"type":"text","text":"noted"}]},"parent_tool_use_id":null}'
  if [ ! -e "$FAKE_OUT/holding" ]; then
    echo '{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1}}'
  fi
done
"#;

const AGENT: &str = r#"#!/bin/sh
for last; do :; done
step=$(printf '%s' "$last" | sed -n 's/.*MARK_\([a-z]*[0-9]\).*/\1/p')
[ -n "$step" ] || exit 99
touch "$FAKE_OUT/started-$step"
while [ -d "$FAKE_OUT" ] && [ ! -e "$FAKE_OUT/release-$step" ]; do sleep 0.05; done
echo '{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1}}'
"#;

// `review` invokes git diff; leave it pending throughout the assertions.
const SLOW_DIFF: &str = r#"#!/bin/sh
touch "$FAKE_OUT/review-blocked"
while [ -d "$FAKE_OUT" ] && [ ! -e "$FAKE_OUT/release-review" ]; do sleep 0.1; done
"#;

fn script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    assert!(
        Command::new("chmod")
            .arg("+x")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn repo(path: &Path) -> PonsRepo {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "--quiet", "-b", "main"]);
    std::fs::write(path.join("a.txt"), "before\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(path).await.unwrap();
    repo.set_lanes_dir(&path.with_extension("lanes")).unwrap();
    repo
}

async fn until(what: &str, limit: Duration, check: impl Fn() -> bool) {
    tokio::time::timeout(limit, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out after {limit:?}: {what}"));
}

fn entries(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(pons_api::chat::chat_dir(root).join("transcript.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

async fn send(client: &mut Client, root: &Path, text: &str) -> u64 {
    client
        .call(
            root,
            Request::ChatSend {
                subscription: None,
                text: text.into(),
                from: None,
                model: None,
                effort: None,
                attachments: vec![],
                general_relay: false,
            },
        )
        .await
        .unwrap()["id"]
        .as_u64()
        .unwrap()
}

fn taken_in(root: &Path, id: u64, kind: &str) -> bool {
    entries(root).iter().any(|e| {
        e["kind"] == kind
            && e["messages"]
                .as_array()
                .is_some_and(|ids| ids.contains(&Value::from(id)))
    })
}

#[tokio::test]
async fn queued_finishes_arrive_within_five_seconds_despite_a_blocked_review() {
    let tmp = tempfile::tempdir().unwrap();
    let _reaper = pons_testkit::Reaper::new(tmp.path());
    let home = tmp.path().join("home");
    let socket = tmp.path().join("ponsd.sock");
    let out = tmp.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let agent_bin = tmp.path().join("agent-bin");
    let chat_bin = tmp.path().join("chat-bin");
    script(&agent_bin.join("claude"), AGENT);
    script(&chat_bin.join("claude"), CHAT);
    let worker = tmp.path().join("pons-stub");
    script(&worker, "#!/bin/sh\nexit 0\n");
    let slow_diff = tmp.path().join("slow-diff");
    script(&slow_diff, SLOW_DIFF);
    let path = pons_testkit::base_path();
    // SAFETY: the sole test in this process, before starting other work.
    unsafe {
        pons_testkit::isolate_process();
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_SOCKET", &socket);
        std::env::set_var("PONS_DAEMON", "require");
        std::env::set_var("PONS_BIN", &worker);
        std::env::set_var("PATH", format!("{}:{path}", agent_bin.display()));
        std::env::set_var("FAKE_OUT", &out);
    }
    let root = tmp.path().join("repo");
    drop(repo(&root).await);
    let root = std::fs::canonicalize(root).unwrap();
    pons_core::registry::add(&root, Some("Z receiving repo")).unwrap();
    let slow_root = tmp.path().join("slow-repo");
    let slow = repo(&slow_root).await;
    let lane = slow
        .lane_new(
            "slow",
            "block a review",
            pons_core::Provenance {
                actor: pons_core::Actor::agent("test", None),
                thread: None,
            },
        )
        .await
        .unwrap();
    std::fs::write(Path::new(&lane.lane.path).join("a.txt"), "after\n").unwrap();
    slow.snapshot(Some("slow")).await.unwrap();
    drop(slow);
    git(
        &slow_root,
        &["config", "diff.external", slow_diff.to_str().unwrap()],
    );
    pons_core::registry::add(
        &std::fs::canonicalize(slow_root).unwrap(),
        Some("A slow repo"),
    )
    .unwrap();

    let mut daemon =
        tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    daemon
        .arg("--socket")
        .arg(&socket)
        .env("PONS_HOME", &home)
        .env("PONS_SOCKET", &socket)
        .env("PATH", format!("{}:{path}", chat_bin.display()))
        .env("FAKE_OUT", &out)
        .env("PONS_BIN", &worker)
        // Short clocks, with a deliberately long full-review wait.
        .env("PONS_NOTIFY_INTERVAL_MS", "100")
        .env("PONS_CHAT_EVENT_BATCH_MS", "100")
        .env("PONS_CHAT_IDLE_SECS", "600")
        .env_remove("PONS_CHAT_LIVE")
        .stderr(Stdio::from(
            std::fs::File::create(tmp.path().join("daemon.log")).unwrap(),
        ))
        .kill_on_drop(true);
    let mut daemon = daemon.spawn().unwrap();
    let mut client = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(client) = Client::connect(&socket).await {
                break client;
            }
            assert!(
                daemon.try_wait().unwrap().is_none(),
                "test daemon exited: {}",
                std::fs::read_to_string(tmp.path().join("daemon.log")).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("test daemon starts");
    send(&mut client, &root, "hello").await;
    until("first chat turn", Duration::from_secs(30), || {
        entries(&root).iter().any(|e| e["kind"] == "turn_end")
    })
    .await;
    until(
        "full notification watcher blocked in git diff",
        Duration::from_secs(30),
        || out.join("review-blocked").exists(),
    )
    .await;
    // The fast watcher's first sample establishes its baseline.
    tokio::time::sleep(Duration::from_millis(300)).await;

    for mode in ["idle", "live"] {
        let lane = format!("{mode}-lane");
        if mode == "live" {
            let id = send(&mut client, &root, "HOLD_CHAT").await;
            until("held live turn", Duration::from_secs(10), || {
                taken_in(&root, id, "turn_start") && out.join("holding").exists()
            })
            .await;
        }
        for step in 0..3 {
            let options = AgentStartOptions {
                lane: lane.clone(),
                task: format!("MARK_{mode}{step}"),
                agent: "claude".into(),
                role: Some(format!("{mode}{step}")),
                queue: step != 0,
                ..Default::default()
            };
            let started = pons_api::agent_start_queued(&root, &options).await.unwrap();
            assert_eq!(started.queued, step != 0);
        }
        // Run the real queue worker loop in this test, instead of depending
        // on an installed pons executable. It polls the same wrapper exits.
        let worker_root = root.clone();
        let worker_lane = lane.clone();
        let worker = tokio::spawn(async move {
            pons_api::agent_chat_drain(&worker_root, &worker_lane)
                .await
                .unwrap()
        });
        for step in 0..3 {
            let role = format!("{mode}{step}");
            until("queued agent started", Duration::from_secs(15), || {
                out.join(format!("started-{role}")).exists()
            })
            .await;
            std::fs::write(out.join(format!("release-{role}")), "").unwrap();
            // Includes wrapper exit, detection, batching, FIFO write and replay.
            until(
                &format!("{role} finish delivered"),
                Duration::from_secs(5),
                || {
                    let log = entries(&root);
                    let event = log.iter().find(|e| {
                        e["kind"] == "event"
                            && e["source"] == "agent_finished"
                            && e["text"]
                                .as_str()
                                .is_some_and(|s| s.contains(&format!("{role}:")))
                    });
                    event.is_some_and(|e| {
                        taken_in(
                            &root,
                            e["seq"].as_u64().unwrap(),
                            if mode == "live" {
                                "turn_input"
                            } else {
                                "turn_start"
                            },
                        )
                    })
                },
            )
            .await;
            if mode == "live" {
                assert!(out.join("holding").exists());
                assert!(pons_api::chat::status(&root).running);
            } else {
                until("idle event turn ended", Duration::from_secs(5), || {
                    !pons_api::chat::status(&root).running
                })
                .await;
            }
        }
        tokio::time::timeout(Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap();
    }
    std::fs::remove_file(out.join("holding")).unwrap();
    send(&mut client, &root, "finish").await;
    // Let the slow poll complete: it must not deliver late duplicates.
    std::fs::write(out.join("release-review"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let events: Vec<_> = entries(&root)
        .into_iter()
        .filter(|e| e["kind"] == "event" && e["source"] == "agent_finished")
        .collect();
    assert_eq!(
        events.len(),
        6,
        "one event per normal/queued run: {events:?}"
    );
    daemon.kill().await.unwrap();
}
