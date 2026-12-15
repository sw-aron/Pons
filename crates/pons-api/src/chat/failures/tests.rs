use super::*;
use serde_json::json;

fn bash(command: &str) -> Value {
    json!({ "command": command })
}

fn shell(command: &str, is_error: bool, text: &str) -> Option<Failed> {
    classify("Bash", &bash(command), is_error, text)
}

#[test]
fn classifies_exits_errors_and_failure_text() {
    assert_eq!(
        shell("cargo test", true, "Exit code 101\nerror: test failed"),
        Some(Failed::Exit(101))
    );
    assert_eq!(
        shell("make", true, "Error: Exit code 2\nmake: *** [all] Error 2"),
        Some(Failed::Exit(2))
    );
    assert_eq!(
        shell("sleep 999", true, "Command timed out after 2m 0.0s"),
        Some(Failed::Error)
    );
    // Another server's MCP tool failing.
    assert_eq!(
        classify(
            "mcp__cloud__deploy_app",
            &json!({}),
            true,
            "502 bad gateway"
        ),
        Some(Failed::Error)
    );
    // Exit 0, but the output says it failed.
    assert_eq!(
        shell("./scripts/ship.sh", false, "step 3 FAILED\nstopping"),
        Some(Failed::Text("FAILED"))
    );
    assert_eq!(
        shell(
            "./scripts/ship.sh",
            false,
            "health check timed out\nDeployment rolled back to v12"
        ),
        Some(Failed::Text("rolled back"))
    );
    assert_eq!(
        shell("./run.sh", false, "Error: deployment failed (see above)"),
        Some(Failed::Text("deployment failed"))
    );
    // A non-zero count of failures is a failure.
    assert_eq!(
        shell("./check.sh", false, "10 FAILED"),
        Some(Failed::Text("FAILED"))
    );
    // `tee build.log` writes a log; it doesn't read one.
    assert_eq!(
        shell("make 2>&1 | tee build.log", false, "lint ... FAILED"),
        Some(Failed::Text("FAILED"))
    );
}

/// False positives: routine hiccups and failure text the command went
/// looking for aren't alerts.
#[test]
fn leaves_routine_results_alone() {
    // Denied, rejected or malformed shell calls (no exit code).
    for text in [
        "Permission to use Bash with command rm -rf build has been denied.",
        "The user doesn't want to proceed with this tool use. The tool use was rejected.",
        "<tool_use_error>InputValidationError: command is missing</tool_use_error>",
        "[Request interrupted by user for tool use]",
        "Edits to the main checkout are not allowed; work in a lane.",
    ] {
        assert_eq!(shell("anything", true, text), None, "{text}");
    }
    // Built-in file tools' errors are bookkeeping.
    assert_eq!(
        classify(
            "Edit",
            &json!({"file_path": "/x"}),
            true,
            "<tool_use_error>String to replace not found in file.</tool_use_error>"
        ),
        None
    );
    assert_eq!(
        classify("Read", &json!({}), true, "File does not exist."),
        None
    );
    // Pons's own tools report through Pons events already.
    assert_eq!(
        classify("mcp__pons__pons_lane_new", &json!({}), true, "lane exists"),
        None
    );
    // Another server's tool, denied.
    assert_eq!(
        classify(
            "mcp__cloud__deploy_app",
            &json!({}),
            true,
            "This tool was denied by the owner"
        ),
        None
    );
    // Searching or reading output that quotes failures.
    for (command, text) in [
        (
            "grep -rn FAILED ci-output.txt",
            "ci-output.txt:3: test a ... FAILED",
        ),
        (
            "rg 'rolled back' notes/",
            "notes/x.md: the deploy rolled back",
        ),
        ("cat ci-output.txt", "test a ... FAILED"),
        ("cd ci && tail -50 out.txt", "test a ... FAILED"),
        ("git -C repo log --oneline", "abc123 Deployment rolled back"),
        ("gh run view 123 --log-failed", "test a ... FAILED"),
        ("kubectl logs web-1", "Rolling back"),
        ("echo 'rolled back'", "rolled back"),
    ] {
        assert_eq!(shell(command, false, text), None, "{command}");
    }
    // Success summaries.
    for text in [
        "test result: ok. 12 passed; 0 failed",
        "Summary: FAILED: 0",
        "passed=12 FAILED=0",
        "0 FAILED, 12 passed",
        "3 tests failed earlier but were retried",
        "FAILEDTESTS.md written",
    ] {
        assert_eq!(shell("./check.sh", false, text), None, "{text}");
    }
}

/// Only entries inside a turn count, and a result is paired with its call.
#[test]
fn detector_pairs_calls_and_skips_entries_outside_turns() {
    let source = Source {
        repo: "/r".into(),
        lane: None,
    };
    let entry = |seq, turn, entry| ChatEntry {
        seq,
        ts: 0,
        turn,
        line: None,
        entry,
    };
    let call = |id: &str, command: &str| ChatEntryKind::ToolCall {
        id: id.into(),
        name: "Bash".into(),
        input: bash(command),
    };
    let result = |id: &str, text: &str| ChatEntryKind::ToolResult {
        id: id.into(),
        name: Some("Bash".into()),
        is_error: true,
        text: text.into(),
        truncated: false,
    };
    let mut d = Detector::default();
    // A person's `!` command (no turn) isn't the chat's.
    assert!(
        d.entry(&source, &entry(1, None, call("a", "false")))
            .is_none()
    );
    assert!(
        d.entry(&source, &entry(2, None, result("a", "Exit code 1")))
            .is_none()
    );
    assert!(
        d.entry(&source, &entry(3, Some(1), call("b", "ssh box uptime")))
            .is_none()
    );
    let f = d
        .entry(
            &source,
            &entry(
                4,
                Some(1),
                result("b", "Exit code 255\nssh: connect to host box: refused"),
            ),
        )
        .expect("a failure");
    assert_eq!(f.seq, 4);
    assert_eq!(f.command, "ssh box uptime");
    assert_eq!(f.failed, Failed::Exit(255));
    assert_eq!(excerpt(&f.excerpt), "ssh: connect to host box: refused");
    assert!(is_risky(&FailureSettings::default().risky, &f.words));
}

#[test]
fn risky_patterns_and_their_settings() {
    let risky = FailureSettings::default().risky;
    let check = |command: &str| is_risky(&risky, &words(command));
    for command in [
        "./deploy.sh staging",
        "npm run deploy",
        "fly deployment list",
        "ssh box 'sudo systemctl restart app'",
        "aws ssm start-session --target i-0abc",
        "kubectl rollout status deploy/web",
        "terraform apply -auto-approve",
        "make migrate ENV=production",
        "mcp__cloud__deploy_app",
    ] {
        assert!(check(command), "{command}");
    }
    for command in [
        "cargo build --release",
        "cat src/service.rs",
        "ls products",
        "terraform plan",
        "git push origin main",
        "cat sshd_config",
    ] {
        assert!(!check(command), "{command}");
    }

    let mut file = FailureFile::default();
    file.apply(&FailureChange {
        risky_add: vec!["DB-Migrate*".into()],
        risky_remove: vec!["prod".into()],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(file.risky_add, vec!["db migrate*"]);
    let view = file.view();
    assert!(is_risky(&view.risky, &words("./bin/db_migrate_all up")));
    assert!(!view.risky.contains(&"prod".to_owned()));
    assert!(!is_risky(&view.risky, &words("make run ENV=prod")));
    // Undo both: back to the defaults, nothing stored.
    file.apply(&FailureChange {
        risky_add: vec!["prod".into()],
        risky_remove: vec!["db migrate*".into()],
        ..Default::default()
    })
    .unwrap();
    assert!(file.is_default(), "{file:?}");
    // Bad patterns and values.
    for bad in [
        FailureChange {
            risky_remove: vec!["not-a-pattern".into()],
            ..Default::default()
        },
        FailureChange {
            risky_add: vec!["de*ploy".into()],
            ..Default::default()
        },
        FailureChange {
            risky_add: vec!["--".into()],
            ..Default::default()
        },
        FailureChange {
            every_secs: Some(MAX_EVERY_SECS + 1),
            ..Default::default()
        },
    ] {
        assert!(file.clone().apply(&bad).is_err(), "{bad:?}");
    }
    file.apply(&FailureChange {
        every_secs: Some(60),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(file.view().every_secs, 60);
}

fn failure(repo: &str, seq: u64) -> Failure {
    Failure {
        source: Source {
            repo: repo.into(),
            lane: None,
        },
        seq,
        tool: "Bash".into(),
        command: "cargo test".into(),
        words: words("cargo test"),
        failed: Failed::Exit(101),
        excerpt: "error: test failed".into(),
    }
}

const MIN5: i64 = 300_000;

#[test]
fn rate_limit_holds_back_and_counts() {
    let mut l = Limiter::default();
    let first = l
        .admit(failure("/a", 1), false, MIN5, 0)
        .expect("the first goes");
    assert_eq!((first.held_back, first.trailing), (0, false));
    assert!(l.admit(failure("/a", 2), false, MIN5, 10_000).is_none());
    assert!(l.admit(failure("/a", 3), false, MIN5, 20_000).is_none());
    // Another project's main chat goes to the same watcher (the general
    // chat): same budget.
    assert!(l.admit(failure("/b", 1), false, MIN5, 20_000).is_none());
    // An agent's failure goes to its project's chat: that watcher's own.
    let mut agent = failure("/b", 1);
    agent.source.lane = Some("fix".into());
    assert!(l.admit(agent, false, MIN5, 20_000).is_some());
    // After the window: the next one, with the count.
    let next = l
        .admit(failure("/a", 4), false, MIN5, MIN5)
        .expect("window passed");
    assert_eq!((next.failure.seq, next.held_back), (4, 3));
    // Held back, then the window passes quietly: a trailing alert.
    assert!(
        l.admit(failure("/a", 5), false, MIN5, MIN5 + 1_000)
            .is_none()
    );
    assert!(
        l.admit(failure("/a", 6), false, MIN5, MIN5 + 2_000)
            .is_none()
    );
    assert!(l.due(MIN5 + 100_000, &|_| MIN5).is_empty(), "not yet");
    let trailing = l.due(2 * MIN5, &|_| MIN5);
    assert_eq!(trailing.len(), 1);
    let t = &trailing[0];
    assert_eq!((t.failure.seq, t.held_back, t.trailing), (6, 1, true));
    let line = render(t, &|s| s.to_owned());
    assert!(line.contains("held back, with 1 more"), "{line}");
    // Quiet since: forgotten, so the next failure goes at once.
    assert!(l.due(3 * MIN5, &|_| MIN5).is_empty());
    assert!(
        l.admit(failure("/a", 7), false, MIN5, 3 * MIN5 + 1)
            .is_some()
    );
}

#[test]
fn risky_failures_bypass_the_limit() {
    let mut l = Limiter::default();
    assert!(l.admit(failure("/a", 1), false, MIN5, 0).is_some());
    assert!(l.admit(failure("/a", 2), false, MIN5, 500).is_none());
    let risky = l
        .admit(failure("/a", 3), true, MIN5, 1_000)
        .expect("risky goes");
    assert!(risky.risky);
    assert_eq!(risky.held_back, 1, "carries what was held");
    // The window starts again from the risky one.
    assert!(l.admit(failure("/a", 4), false, MIN5, 2_000).is_none());
    let again = l
        .admit(failure("/a", 5), true, MIN5, 3_000)
        .expect("risky again");
    assert_eq!(again.held_back, 1);
    let line = render(&again, &|s| s.to_owned());
    assert!(line.contains("a risky command failed"), "{line}");
    assert!(line.contains("1 more held back"), "{line}");
}

#[test]
fn excerpts_and_commands_are_redacted() {
    // Secrets in scope are read from the (scratch) Pons home.
    crate::chat::tests::temp_home();
    let value = "s3cr3t-deploy-value-123456";
    // Built at run time so the repo's own secret scan doesn't see a token.
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let known = |t: &str| pons_core::broker::redact_with(t, [("DEPLOY_TOKEN", value)].into_iter());
    let mut f = failure("/repo", 42);
    f.command = format!("curl -H 'Authorization: Bearer {value}' https://api.example.com/deploy");
    f.excerpt = format!(
        "Exit code 22\nconnecting\nerror: 401 for token {value}\nretrying with {token}: error"
    );
    let alert = Alert {
        failure: f,
        held_back: 0,
        risky: true,
        trailing: false,
    };
    let line = render(&alert, &|t| redact_with(t, &known));
    assert!(!line.contains(value), "{line}");
    assert!(!line.contains(&token), "{line}");
    assert!(line.contains("[secret:DEPLOY_TOKEN]"), "{line}");
    assert!(line.contains("[secret:GitHub token]"), "{line}");
    assert!(line.contains("(seq 42)"), "{line}");
    assert!(line.contains("pons_chat_log repo=/repo since=41"), "{line}");
    assert!(
        !line.contains("Exit code"),
        "the exit line isn't excerpt: {line}"
    );
    assert!(
        !line.contains("connecting"),
        "error lines are preferred: {line}"
    );
    // Without secrets in scope, key formats still go.
    let plain = redact(Path::new("/definitely/not/a/repo"), &format!("x {token} y"));
    assert_eq!(plain, "x [secret:GitHub token] y");
}

#[test]
fn redaction_keeps_multiline_secrets_intact_and_fails_closed() {
    let value = "first-secret-line\nsecond-secret-line";
    let known = |t: &str| pons_core::broker::redact_with(t, [("MULTILINE", value)].into_iter());
    let mut f = failure("/repo", 42);
    f.excerpt = format!("Exit code 1\nerror: {value}");
    let alert = Alert {
        failure: f,
        held_back: 0,
        risky: false,
        trailing: false,
    };
    let line = render(&alert, &|t| redact_with(t, &known));
    assert!(line.contains("[secret:MULTILINE]"));
    assert!(!line.contains("first-secret-line"));
    assert!(!line.contains("second-secret-line"));
    let line = render(&alert, &|_| {
        redact_scoped(Err("keychain unavailable".into()))
    });
    assert!(line.contains("excerpt withheld"));
    assert!(!line.contains("secret-line"));

    let pem = [
        "-----BEGIN PRIVATE KEY-----",
        "private-key-body",
        "-----END PRIVATE KEY-----",
    ]
    .join("\n");
    let redacted = redact_formats(&format!("error:\n{pem}\nafter"));
    assert!(!redacted.contains("private-key-body"));
    assert!(redacted.ends_with("after"));
    let crowded = (0..25)
        .map(|i| format!("ghp_{}{:04}", "a1B2".repeat(9), i))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!redact_formats(&crowded).contains("ghp_"));
}

fn canonical(p: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(p).unwrap()
}

fn chat_event(repo: &str, seq: u64, turn: Option<u64>, entry: Value) -> Value {
    let mut e = entry;
    e["seq"] = seq.into();
    e["ts"] = 0.into();
    if let Some(turn) = turn {
        e["turn"] = turn.into();
    }
    json!({ "type": "chat", "event": "entry", "repo": repo, "entry": e })
}

fn failures_off(root: &Path, off: bool) {
    events::set(
        root,
        None,
        &[],
        &[],
        &FailureChange {
            on: Some(!off),
            ..Default::default()
        },
    )
    .unwrap();
}

/// A watched project's main chat: a failure in its turn reaches the general
/// chat with the source, seq and how to open the log; the limit, risky
/// commands and the general chat's off switches apply.
#[test]
fn main_chat_failures_reach_the_general_chat() {
    let _general = crate::chat::tests::general_lock();
    let home = crate::chat::tests::temp_home();
    let repo = home.join("failing-repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo = canonical(&repo);
    crate::chat::tests::register(&repo, "failing");
    let path = repo.to_string_lossy().into_owned();
    let ws = general::ensure().unwrap();
    crate::chat::open(&ws, None).unwrap();

    let mut alerts = Alerts::new(0);
    let mut seq = 0;
    let mut fail = |alerts: &mut Alerts, command: &str, now: i64| {
        seq += 2;
        let call = json!({ "kind": "tool_call", "id": format!("t{seq}"), "name": "Bash",
                           "input": { "command": command } });
        assert!(
            alerts
                .observe_event(&chat_event(&path, seq - 1, Some(1), call), now)
                .is_none()
        );
        let result = json!({ "kind": "tool_result", "id": format!("t{seq}"), "name": "Bash",
                             "is_error": true, "text": "Exit code 1\nerror: it broke", "truncated": false });
        alerts.observe_event(&chat_event(&path, seq, Some(1), result), now)
    };

    assert!(fail(&mut alerts, "cargo test", 0).is_none(), "not watched");
    let watch =
        general::watch(&ws, &["failing".into()], "keep it green", Some("human:me")).unwrap();

    let Some(Delivery::General(event)) = fail(&mut alerts, "cargo test", 1_000) else {
        panic!("a watched project's failure goes to the general chat");
    };
    assert_eq!(event.kind, KIND);
    assert_eq!(event.repo, path);
    assert!(
        event
            .text
            .contains("a command failed in its main chat (seq 4)"),
        "{}",
        event.text
    );
    assert!(
        event
            .text
            .contains("`cargo test` exited 1: error: it broke"),
        "{}",
        event.text
    );
    assert!(
        event
            .text
            .contains(&format!("pons_chat_log repo={path} since=3")),
        "{}",
        event.text
    );
    // Held back inside the window; a risky command goes anyway.
    assert!(fail(&mut alerts, "cargo test", 2_000).is_none());
    let Some(Delivery::General(risky)) = fail(&mut alerts, "./deploy.sh", 3_000) else {
        panic!("risky failures go past the limit");
    };
    assert!(
        risky.text.contains("a risky command failed"),
        "{}",
        risky.text
    );
    assert!(risky.text.contains("1 more held back"), "{}", risky.text);

    let (root, sent) = general::deliver(&[event, risky])
        .unwrap()
        .expect("delivered");
    assert_eq!(root, ws);
    let status = crate::chat::status(&ws);
    let message = status.queue.iter().find(|m| m.id == sent.id).unwrap();
    assert!(
        message.text.contains("- failing: a command failed"),
        "{}",
        message.text
    );
    assert!(message.text.contains("keep it green"), "{}", message.text);

    // The general chat's failure switch: nothing, risky included.
    let Some(Delivery::General(pending)) = fail(&mut alerts, "ssh box", 4_000) else {
        panic!("a risky alert to hold in the batch");
    };
    failures_off(&ws, true);
    assert!(
        general::deliver(std::slice::from_ref(&pending))
            .unwrap()
            .is_none()
    );
    assert!(fail(&mut alerts, "cargo test", 10 * MIN5).is_none());
    assert!(fail(&mut alerts, "ssh box", 10 * MIN5).is_none());
    failures_off(&ws, false);
    assert!(fail(&mut alerts, "ssh box", 10 * MIN5).is_some());
    // Its master switch too.
    events::set(&ws, Some(false), &[], &[], &FailureChange::default()).unwrap();
    assert!(general::deliver(&[pending]).unwrap().is_none());
    assert!(fail(&mut alerts, "ssh box", 20 * MIN5).is_none());
    events::set(&ws, Some(true), &[], &[], &FailureChange::default()).unwrap();

    // The general chat's own turns never alert.
    let own = chat_event(
        &ws.to_string_lossy(),
        1,
        Some(1),
        json!({ "kind": "tool_result", "id": "x", "name": "Bash", "is_error": true,
                "text": "Exit code 1", "truncated": false }),
    );
    assert!(alerts.observe_event(&own, 30 * MIN5).is_none());

    general::unwatch(&ws, Some(watch.id), &[], false).unwrap();
    assert!(
        fail(&mut alerts, "ssh box", 40 * MIN5).is_none(),
        "unwatched"
    );
}

/// Writes a fake running agent run (this test process is its live pid) with
/// `log` as its raw output, and starts its agent chat.
fn fake_agent(repo: &Path, lane: &str, log: &Path, started_at: i64) -> crate::agents::AgentRun {
    let repo_s = repo.to_string_lossy().into_owned();
    let run: crate::agents::AgentRun = serde_json::from_value(json!({
        "repo": repo_s, "lane": lane, "lane_path": repo.join(lane), "agent": "claude",
        "task": "fix it", "pid": std::process::id(), "log": log, "started_at": started_at,
        "id": format!("run-{lane}"), "kind": "task",
    }))
    .unwrap();
    let dir = pons_core::registry::pons_home().join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{}.json", crate::agents::key(&repo_s, lane))),
        serde_json::to_string(&run).unwrap(),
    )
    .unwrap();
    crate::agent_chat::started(&run, "fix it", true);
    run
}

fn stream_call(id: &str, command: &str) -> String {
    json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]}})
    .to_string()
}

fn stream_result(id: &str, is_error: bool, text: &str) -> String {
    json!({"type": "user", "message": {"content": [
        {"type": "tool_result", "tool_use_id": id, "content": text, "is_error": is_error}]}})
    .to_string()
}

fn append(log: &Path, lines: &[String]) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

/// A Pons-started agent's run: `ponsd` follows its chat while it runs, and a
/// failure reaches the project's main chat with the lane, seq and how to
/// open the agent's log; the project chat's off switch stops it.
#[test]
fn agent_failures_reach_the_project_chat() {
    let home = crate::chat::tests::temp_home();
    let repo = home.join("agent-failing-repo");
    std::fs::create_dir_all(repo.join(pons_core::PONS_DIR)).unwrap();
    std::fs::write(repo.join(pons_core::PONS_DIR).join("config.toml"), "").unwrap();
    let repo = canonical(&repo);
    let path = repo.to_string_lossy().into_owned();
    let now_secs = super::super::now_ms() / 1000;
    let log = home.join("agent-failing.log");
    append(&log, &[]);
    fake_agent(&repo, "fix-it", &log, now_secs);
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo.clone()];

    // The project chat was never used: it wants nothing.
    append(
        &log,
        &[
            stream_call("t1", "cargo test"),
            stream_result("t1", true, "Exit code 101\nerror: 2 tests failed"),
        ],
    );
    assert!(alerts.follow_agents(&repos, 0).is_empty());
    // Once it's used, what failed before isn't news.
    crate::chat::open(&repo, None).unwrap();
    assert!(alerts.follow_agents(&repos, 500).is_empty());

    append(
        &log,
        &[
            stream_call("t2", "./deploy.sh prod"),
            stream_result(
                "t2",
                true,
                "Exit code 3\nrollout failed: health check\nrolled back",
            ),
        ],
    );
    let found = alerts.follow_agents(&repos, 1_000);
    let [Delivery::Project { root, text }] = found.as_slice() else {
        panic!("one alert for the project chat: {found:?}");
    };
    assert_eq!(root, &repo);
    assert!(
        text.contains("the agent in lane fix-it: a risky command failed (seq"),
        "{text}"
    );
    assert!(text.contains("`./deploy.sh prod` exited 3"), "{text}");
    assert!(text.contains("rollout failed: health check"), "{text}");
    assert!(
        text.contains(&format!(
            "pons_agent_chat_log repo={path} lane=fix-it since="
        )),
        "{text}"
    );
    // Seen once.
    assert!(alerts.follow_agents(&repos, 2_000).is_empty());

    // Delivered to the project chat as an event message.
    let sent = events::deliver(&repo, &[], std::slice::from_ref(text))
        .unwrap()
        .expect("delivered");
    let status = crate::chat::status(&repo);
    let message = status.queue.iter().find(|m| m.id == sent.id).unwrap();
    assert!(
        message.text.starts_with("The agent in lane fix-it"),
        "{}",
        message.text
    );
    assert_eq!(message.from, events::EVENT_SENDER);

    // An ordinary failure right after is held back.
    append(
        &log,
        &[
            stream_call("t3", "cargo clippy"),
            stream_result("t3", true, "Exit code 1\nerror: unused variable"),
        ],
    );
    assert!(alerts.follow_agents(&repos, 3_000).is_empty());
    // ...and comes out as a trailing alert once the window passes.
    let trailing = alerts.due(3_000 + MIN5);
    assert_eq!(trailing.len(), 1, "{trailing:?}");

    // The project chat's off switch.
    failures_off(&repo, true);
    append(
        &log,
        &[
            stream_call("t4", "ssh box"),
            stream_result("t4", true, "Exit code 255\nrefused"),
        ],
    );
    assert!(alerts.follow_agents(&repos, 10 * MIN5).is_empty());
    assert!(
        events::deliver(
            &repo,
            &[],
            &["the agent in lane x: a command failed".into()]
        )
        .unwrap()
        .is_none(),
        "nothing goes out with the switch off"
    );
    failures_off(&repo, false);

    // A run from before following started is caught up quietly.
    let old_log = home.join("agent-old.log");
    append(
        &old_log,
        &[
            stream_call("o1", "./deploy.sh"),
            stream_result("o1", true, "Exit code 1\nbroke before ponsd started"),
        ],
    );
    fake_agent(&repo, "old-run", &old_log, now_secs - 3_600);
    assert!(alerts.follow_agents(&repos, 20 * MIN5).is_empty());
    append(
        &old_log,
        &[
            stream_call("o2", "./deploy.sh"),
            stream_result("o2", true, "Exit code 1\nbroke again"),
        ],
    );
    let later = alerts.follow_agents(&repos, 21 * MIN5);
    assert_eq!(later.len(), 1, "new failures after priming: {later:?}");
}

#[test]
fn a_followed_agents_final_failure_survives_turn_end_without_duplicates() {
    let home = crate::chat::tests::temp_home();
    let repo = home.join("agent-final-failure-repo");
    std::fs::create_dir_all(repo.join(pons_core::PONS_DIR)).unwrap();
    std::fs::write(repo.join(pons_core::PONS_DIR).join("config.toml"), "").unwrap();
    let repo = canonical(&repo);
    crate::chat::open(&repo, None).unwrap();
    let now_secs = super::super::now_ms() / 1000;
    let log = home.join("agent-final-failure.log");
    append(
        &log,
        &[
            stream_call("first", "cargo test"),
            stream_result("first", true, "Exit code 101\nerror: test failed"),
        ],
    );
    fake_agent(&repo, "final-failure", &log, now_secs);
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo];
    assert_eq!(alerts.follow_agents(&repos, 0).len(), 1);
    append(
        &log,
        &[
            stream_call("last", "cargo clippy"),
            stream_result("last", true, "Exit code 1\nerror: lint failed"),
        ],
    );
    std::fs::write(log.with_extension("exit"), "0").unwrap();
    assert!(
        alerts.follow_agents(&repos, 1_000).is_empty(),
        "held inside the window"
    );
    assert!(
        alerts.follow_agents(&repos, 2_000).is_empty(),
        "turn end does not duplicate the failure"
    );
    let trailing = alerts.due(MIN5);
    let [Delivery::Project { text, .. }] = trailing.as_slice() else {
        panic!("the last failure still alerts after the turn ended: {trailing:?}");
    };
    assert!(text.contains("cargo clippy"));
    assert!(alerts.due(2 * MIN5).is_empty());
}

/// One watcher, many chats: twenty lanes' agents failing share their
/// project chat's budget, trailing alerts included; a risky one still goes.
#[test]
fn many_agents_share_their_watchers_budget() {
    let mut limiter = Limiter::default();
    let lane = |i: u64| {
        let mut f = failure("/one-project", i);
        f.source.lane = Some(format!("lane-{i}"));
        f
    };
    let admitted = (0..20)
        .filter(|i| {
            limiter
                .admit(lane(*i), false, MIN5, *i as i64 * 1_000)
                .is_some()
        })
        .count();
    assert_eq!(admitted, 1, "one watcher doesn't get 20 alerts in a window");
    // Staggered over later batches, still inside the window: held.
    assert!(limiter.admit(lane(30), false, MIN5, MIN5 / 2).is_none());
    // Risky goes past it, carrying the count, and starts a new window.
    let risky = limiter.admit(lane(31), true, MIN5, MIN5 / 2 + 1).unwrap();
    assert_eq!(risky.held_back, 20);
    assert!(limiter.admit(lane(32), false, MIN5, MIN5 / 2 + 2).is_none());
    // The trailing alert is the watcher's one for the next window.
    assert!(limiter.due(MIN5, &|_| MIN5).is_empty(), "not yet");
    let trailing = limiter.due(MIN5 / 2 + 1 + MIN5, &|_| MIN5);
    assert_eq!(trailing.len(), 1);
    assert_eq!(trailing[0].failure.source.lane.as_deref(), Some("lane-32"));
    let after = MIN5 / 2 + 1 + MIN5;
    assert!(
        limiter.admit(lane(33), false, MIN5, after + 1).is_none(),
        "the trailing alert used the budget"
    );
}

fn agent_repo(name: &str) -> (PathBuf, i64) {
    let repo = crate::chat::tests::temp_home().join(name);
    std::fs::create_dir_all(repo.join(pons_core::PONS_DIR)).unwrap();
    std::fs::write(repo.join(pons_core::PONS_DIR).join("config.toml"), "").unwrap();
    let repo = canonical(&repo);
    crate::chat::open(&repo, None).unwrap();
    (repo, super::super::now_ms() / 1000)
}

/// A run that starts and finishes between two looks is still read, once.
#[test]
fn a_run_that_ends_before_the_first_look_still_alerts_once() {
    let (repo, now_secs) = agent_repo("quick-agent-repo");
    let log = repo.join("quick.log");
    append(
        &log,
        &[
            stream_call("f", "./deploy.sh"),
            stream_result("f", true, "Exit code 1\nerror: deploy failed"),
        ],
    );
    fake_agent(&repo, "quick", &log, now_secs);
    std::fs::write(log.with_extension("exit"), "0").unwrap();
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo];
    assert_eq!(alerts.follow_agents(&repos, 0).len(), 1);
    assert!(alerts.follow_agents(&repos, 1_000).is_empty(), "read once");

    // A finished run from before following started isn't news.
    let old_log = repos[0].join("old.log");
    append(
        &old_log,
        &[
            stream_call("o", "./deploy.sh"),
            stream_result("o", true, "Exit code 1\nold"),
        ],
    );
    fake_agent(&repos[0], "old", &old_log, now_secs - 3_600);
    std::fs::write(old_log.with_extension("exit"), "1").unwrap();
    assert!(alerts.follow_agents(&repos, 2_000).is_empty());
}

/// A fresh agent chat in the same lane starts its seqs again: the cursor
/// follows the new chat instead of waiting for it to pass the old one.
#[test]
fn a_fresh_agent_chat_resets_the_cursor() {
    let (repo, now_secs) = agent_repo("fresh-agent-repo");
    let log = repo.join("old.log");
    append(&log, &[]);
    fake_agent(&repo, "fresh", &log, now_secs);
    for i in 0..10 {
        append(
            &log,
            &[
                stream_call(&format!("ok{i}"), "true"),
                stream_result(&format!("ok{i}"), false, "ok"),
            ],
        );
    }
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo.clone()];
    assert!(alerts.follow_agents(&repos, 0).is_empty());
    let next_log = repo.join("next.log");
    append(&next_log, &[]);
    fake_agent(&repo, "fresh", &next_log, now_secs);
    append(
        &next_log,
        &[
            stream_call("f", "./deploy.sh"),
            stream_result("f", true, "Exit code 1\nerror: deploy failed"),
        ],
    );
    let found = alerts.follow_agents(&repos, 1_000);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(alerts.follow_agents(&repos, 2_000).is_empty(), "read once");
}

/// Archive `first` as `pons agent start` does and make a run `id` with an
/// empty log the lane's current one.
fn next_run(first: &crate::agents::AgentRun, id: &str) -> crate::agents::AgentRun {
    let agents = pons_core::registry::pons_home().join("agents");
    let history = agents.join("history");
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(
        history.join(format!("{}.json", first.id)),
        serde_json::to_string(first).unwrap(),
    )
    .unwrap();
    let mut next = first.clone();
    next.id = id.into();
    next.log = Path::new(&first.log)
        .with_file_name(format!("{id}.log"))
        .to_string_lossy()
        .into_owned();
    append(Path::new(&next.log), &[]);
    std::fs::write(
        agents.join(format!(
            "{}.json",
            crate::agents::key(&next.repo, &next.lane)
        )),
        serde_json::to_string(&next).unwrap(),
    )
    .unwrap();
    next
}

/// The cursor outlives a finished run: a follow-up joining its chat soon
/// after doesn't alert the previous turn's failure again.
#[test]
fn a_followup_after_a_finished_run_does_not_alert_it_again() {
    let (repo, now_secs) = agent_repo("followup-agent-repo");
    let log = repo.join("first.log");
    append(
        &log,
        &[
            stream_call("deploy", "./deploy.sh prod"),
            stream_result("deploy", true, "Exit code 1\ndeploy failed"),
        ],
    );
    let first = fake_agent(&repo, "same", &log, now_secs);
    std::fs::write(log.with_extension("exit"), "0").unwrap();
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo.clone()];
    assert_eq!(alerts.follow_agents(&repos, 0).len(), 1);
    assert!(alerts.follow_agents(&repos, 100).is_empty());

    let next = next_run(&first, "followup-second");
    crate::agent_chat::started(&next, "continue", false);
    let found = alerts.follow_agents(&repos, 1_000);
    assert!(
        found.is_empty(),
        "the new turn has no failure; the previous one must not alert twice: {found:?}"
    );
}

/// A fresh start that moves a finished run's chat aside between two looks
/// doesn't lose that run's unread final failure.
#[test]
fn a_fresh_start_between_looks_keeps_the_previous_runs_tail() {
    let (repo, now_secs) = agent_repo("fresh-tail-agent-repo");
    let log = repo.join("first.log");
    append(&log, &[]);
    let first = fake_agent(&repo, "fresh-tail", &log, now_secs);
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo.clone()];
    assert!(alerts.follow_agents(&repos, 0).is_empty());
    append(
        &log,
        &[
            stream_call("deploy", "./deploy.sh prod"),
            stream_result("deploy", true, "Exit code 1\ndeploy failed"),
        ],
    );
    std::fs::write(log.with_extension("exit"), "0").unwrap();
    let next = next_run(&first, "fresh-tail-second");
    crate::agent_chat::started(&next, "next step", true);
    let found = alerts.follow_agents(&repos, 1_000);
    assert_eq!(
        found.len(),
        1,
        "a finished run's unseen failure survives the next fresh step"
    );
    assert!(alerts.follow_agents(&repos, 2_000).is_empty(), "read once");
}

fn task_notification(task: &str, tool: &str, status: &str, summary: &str) -> String {
    json!({"type": "system", "subtype": "task_notification", "task_id": task,
           "tool_use_id": tool, "status": status, "summary": summary,
           "output_file": format!("/tmp/{task}.output")})
    .to_string()
}

/// Feeds stream lines through the parser and the detector; `turn` gives
/// each line's turn (`None`: no turn running).
fn detect(lines: &[(String, Option<u64>)]) -> Vec<Failure> {
    let mut parser = super::super::StreamParser::default();
    let source = Source {
        repo: "/r".into(),
        lane: None,
    };
    let mut detector = Detector::default();
    let mut seq = 0;
    let mut found = Vec::new();
    for (line, turn) in lines {
        for entry in parser.line(line) {
            seq += 1;
            let entry = ChatEntry {
                seq,
                ts: 0,
                turn: *turn,
                line: None,
                entry,
            };
            found.extend(detector.entry(&source, &entry));
        }
    }
    found
}

/// A command that went to the background (#247) and failed there alerts
/// once, with its own command, also when it ends after its turn; one that
/// completes, a foreground task and a killed one don't.
#[test]
fn background_failures_are_detected_once() {
    let bg = |s: &str| (s.to_owned(), Some(1));
    let found = detect(&[
        bg(&stream_call("bg", "./deploy.sh prod")),
        bg(&stream_result(
            "bg",
            false,
            "Command running in background with ID: task1. Output is being written to: /tmp/task1.output",
        )),
        // Its end comes after the turn, while no turn runs.
        (
            json!({"type":"system","subtype":"task_updated","task_id":"task1","patch":{"status":"failed","end_time":1}}).to_string(),
            None,
        ),
        (
            task_notification(
                "task1",
                "bg",
                "failed",
                "Background command \"Deploy\" failed with exit code 3",
            ),
            None,
        ),
        // Seen again (a replay): no second alert.
        (task_notification("task1", "bg", "failed", "again"), None),
    ]);
    let [f] = found.as_slice() else {
        panic!("one failure: {found:?}");
    };
    assert_eq!(f.command, "./deploy.sh prod");
    assert_eq!(f.failed, Failed::Background(Some(3)));
    assert!(is_risky(&FailureSettings::default().risky, &f.words));
    let line = render(
        &Alert {
            failure: f.clone(),
            held_back: 0,
            risky: true,
            trailing: false,
        },
        &|t| t.to_owned(),
    );
    assert!(
        line.contains("`./deploy.sh prod` exited 3 in the background"),
        "{line}"
    );

    // Moved to the background after its timeout (task_started, then the
    // patch), completing fine: nothing.
    let started = json!({"type":"system","subtype":"task_started","task_id":"t2","tool_use_id":"c2",
                         "description":"Wait for CI","is_backgrounded":false,"task_type":"local_bash"});
    let moved = json!({"type":"system","subtype":"task_updated","task_id":"t2","patch":{"is_backgrounded":true}});
    assert!(
        detect(&[
            bg(&stream_call("c2", "gh run watch")),
            bg(&started.to_string()),
            bg(&moved.to_string()),
            bg(&stream_result(
                "c2",
                false,
                "Command did not complete within its 600s timeout and was moved to the background (ID: t2)."
            )),
            (
                task_notification(
                    "t2",
                    "c2",
                    "completed",
                    "Background command \"Wait for CI\" completed (exit code 0)"
                ),
                None
            ),
        ])
        .is_empty()
    );
    // ...and failing: the command from its call.
    let found = detect(&[
        bg(&stream_call("c2", "gh run watch")),
        bg(&started.to_string()),
        bg(&moved.to_string()),
        (
            task_notification("t2", "c2", "failed", "failed with exit code 1"),
            None,
        ),
    ]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].command, "gh run watch");

    // A foreground task's failure is its tool result's, not a second one.
    let foreground = json!({"type":"system","subtype":"task_started","task_id":"t3","tool_use_id":"c3",
                            "description":"build","is_backgrounded":false,"task_type":"local_bash"});
    let found = detect(&[
        bg(&stream_call("c3", "make")),
        bg(&foreground.to_string()),
        bg(&task_notification("t3", "c3", "failed", "make")),
        bg(&stream_result("c3", true, "Exit code 2\nmake: *** Error 2")),
    ]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].failed, Failed::Exit(2));

    // Killed by someone (the owner stopping it): not a failure.
    assert!(
        detect(&[
            bg(&stream_call("c4", "npm run dev")),
            bg(&stream_result(
                "c4",
                false,
                "Command running in background with ID: t4."
            )),
            (
                task_notification(
                    "t4",
                    "c4",
                    "killed",
                    "Background command \"dev\" was stopped"
                ),
                None
            ),
        ])
        .is_empty()
    );
}

/// A followed agent's background command failing reaches its project chat.
#[test]
fn an_agents_background_failure_reaches_the_project_chat() {
    let (repo, now_secs) = agent_repo("agent-background-repo");
    let log = repo.join("bg.log");
    append(&log, &[]);
    fake_agent(&repo, "bg", &log, now_secs);
    let mut alerts = Alerts::new((now_secs - 60) * 1000);
    let repos = vec![repo];
    append(
        &log,
        &[
            stream_call("d", "./deploy.sh staging"),
            stream_result("d", false, "Command running in background with ID: bgd."),
        ],
    );
    assert!(alerts.follow_agents(&repos, 0).is_empty());
    append(
        &log,
        &[task_notification(
            "bgd",
            "d",
            "failed",
            "Background command \"Deploy\" failed with exit code 1",
        )],
    );
    let found = alerts.follow_agents(&repos, 1_000);
    let [Delivery::Project { text, .. }] = found.as_slice() else {
        panic!("one alert: {found:?}");
    };
    assert!(
        text.contains("`./deploy.sh staging` exited 1 in the background"),
        "{text}"
    );
    assert!(alerts.follow_agents(&repos, 2_000).is_empty());
}
