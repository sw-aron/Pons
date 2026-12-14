use super::*;
use serde_json::json;

#[test]
fn exact_nested_isolation_map() {
    let inventory = json!({"config":{"mcp_servers":{"user.server":{"enabled":true}}},"layers":[{"config":{"mcp_servers":{"project":{"enabled":true}}}}]});
    let pons = json!({"enabled":true,"command":"/bin/pons","args":["mcp"],"env":{"PONS_CHAT":"/repo/sub"}});
    assert_eq!(
        client::isolation_config(
            &inventory,
            Path::new("/repo/sub"),
            Path::new("/repo"),
            pons.clone()
        )
        .unwrap(),
        json!({
            "mcp_servers":{"user.server":{"enabled":false},"project":{"enabled":false},"pons":pons},
            "features":{"apps":false,"plugins":false},
            "projects":{"/repo/sub":{"trust_level":"untrusted"},"/repo":{"trust_level":"untrusted"}}
        })
    );
    assert!(
        client::isolation_config(
            &json!({}),
            Path::new("/repo"),
            Path::new("/repo"),
            json!({})
        )
        .is_err()
    );
}

#[test]
fn usage_differences_and_reset_are_not_lifetime_costs() {
    let mut parser = Parser::new(
        Some("t".into()),
        Some(Totals {
            input_tokens: 100,
            cached_input_tokens: 20,
            output_tokens: 30,
            ..Default::default()
        }),
    );
    let usage = |input, cached, output, window| {
        json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a","tokenUsage":{"total":{"inputTokens":input,"cachedInputTokens":cached,"outputTokens":output},"last":{"inputTokens":40},"modelContextWindow":window}}}).to_string()
    };
    parser.line(&usage(160, 30, 55, Some(1000)));
    parser.line(&usage(220, 50, 80, Some(1000)));
    parser.line(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}).to_string());
    let out = parser.outcome(None);
    assert_eq!(out.usage.input_tokens, Some(90));
    assert_eq!(out.usage.cache_read_tokens, Some(30));
    assert_eq!(out.usage.output_tokens, Some(50));
    assert_eq!(out.usage.cost_usd, None);
    assert_eq!(out.context_tokens, Some(40));
    assert_eq!(out.context_window, Some(1000));
    parser.line(&usage(10, 0, 1, None::<u64>));
    assert!(parser.outcome(None).usage.is_empty());
    assert_eq!(parser.outcome(None).context_window, None);
    assert!(parser.line("bad JSON").entries.is_empty());
    assert!(parser.line(&json!({"method":"item/reasoning/textDelta","params":{"threadId":"t","delta":"private"}}).to_string()).entries.is_empty());
}

#[cfg(unix)]
#[test]
fn fake_app_server_contract() {
    for case in [
        "normal",
        "queue",
        "requests",
        "extra_start",
        "extra_resume",
        "extra_resume_status",
        "version",
        "extra_status",
        "api_key",
        "active",
        "unsafe",
        "crash",
        "stop",
        "runner_recovery",
        "completed_recovery",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let _reaper = pons_testkit::Reaper::new(tmp.path());
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("codex");
        std::fs::write(&fake, include_str!("fake.py")).unwrap();
        assert!(
            std::process::Command::new("chmod")
                .arg("755")
                .arg(&fake)
                .status()
                .unwrap()
                .success()
        );
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        assert!(
            pons_testkit::command("git")
                .arg("init")
                .arg(&root)
                .output()
                .unwrap()
                .status
                .success()
        );
        let mut cmd = pons_testkit::command(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "chat::backend::codex::tests::fake_driver",
            "--nocapture",
        ])
        .env("PATH", pons_testkit::path_with(&[&bin]))
        .env("HOME", tmp.path().join("home"))
        .env("CODEX_HOME", tmp.path().join("home/.codex"))
        .env("PONS_HOME", tmp.path().join("pons"))
        .env("PONS_CODEX_CASE", case)
        .env("PONS_CODEX_RECORD", tmp.path().join("rpc.jsonl"))
        .env("PONS_CODEX_TEST_ROOT", &root);
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{case}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

// Each scenario has a separate environment/process; no unsafe env mutation
// races and no chance to reach a real codex when a fake fails to start.
#[test]
fn fake_driver() {
    let Ok(root) = std::env::var("PONS_CODEX_TEST_ROOT") else {
        return;
    };
    assert_eq!(std::env::var("PONS_TEST_FORBID_REAL_AGENTS").unwrap(), "1");
    let root = Path::new(&root);
    let case = std::env::var("PONS_CODEX_CASE").unwrap();
    chat::update(root, |chat| {
        chat.state.backend = ChatBackend::Codex;
        chat.state.approval_mode = Some(chat::ApprovalMode::Ask);
        Ok(())
    })
    .unwrap();
    // A plain temp git repo (no .pons) avoids briefing VCS/network work.
    let send = || {
        chat::send(
            root,
            &chat::ChatSendOptions {
                text: "Please orchestrate".into(),
                ..Default::default()
            },
        )
        .unwrap()
    };
    send();
    if matches!(case.as_str(), "runner_recovery" | "completed_recovery") {
        let turn = chat::start_turn(root, None, &|_| {}).unwrap().unwrap();
        chat::update(root, |chat| {
            chat.state.session_id = Some("thread-pons-test".into());
            chat.state.session_started = true;
            chat.state.running.as_mut().unwrap().session_id = "thread-pons-test".into();
            chat.state.codex = Some(Durable {
                delivery: Delivery::Sending,
                usage_total: Some(Totals::default()),
                ..Default::default()
            });
            Ok(())
        })
        .unwrap();
        if case == "completed_recovery" {
            pons_platform::private::write(&chat::turn_file(&chat::chat_dir(root),turn.turn,"log"),
                json!({"method":"turn/completed","params":{"threadId":"thread-pons-test","turn":{"id":"saved","status":"completed"}}}).to_string()+"\n").unwrap();
        }
    }
    let queued = std::sync::atomic::AtomicBool::new(false);
    chat::drain(root, &|v| {
        if v["event"] == "entry"
            && v["entry"]["kind"] == "tool_call"
            && !queued.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            if case == "queue" {
                send();
            }
            if case == "stop" {
                chat::stop(root, false, false).unwrap();
            }
        }
    })
    .unwrap();
    if matches!(
        case.as_str(),
        "normal"
            | "extra_resume"
            | "extra_resume_status"
            | "crash"
            | "runner_recovery"
            | "completed_recovery"
    ) {
        send();
        chat::drain(root, &|_| {}).unwrap();
    }
    let dir = chat::chat_dir(root);
    let state = chat::read_state(&dir, root);
    assert!(state.running.is_none());
    let entries = chat::read_entries(&dir);
    let ended: Vec<_> = entries
        .iter()
        .filter_map(|e| {
            if let ChatEntryKind::TurnEnd {
                error,
                usage,
                stopped,
                ..
            } = &e.entry
            {
                Some((error, usage, stopped))
            } else {
                None
            }
        })
        .collect();
    let calls: Vec<Value> = std::fs::read_to_string(std::env::var("PONS_CODEX_RECORD").unwrap())
        .unwrap_or_default()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let starts = calls.iter().filter(|c| c["method"] == "turn/start").count();
    let pid_file = format!("{}.pids", std::env::var("PONS_CODEX_RECORD").unwrap());
    for pid in std::fs::read_to_string(pid_file)
        .unwrap_or_default()
        .lines()
    {
        assert!(
            !pons_platform::process::pid_alive(pid.parse().unwrap()),
            "app-server must be shut down"
        );
    }

    for (_, usage, _) in &ended {
        assert_eq!(usage.cost_usd, None);
    }
    match case.as_str() {
        "extra_start" | "extra_status" | "api_key" | "active" | "unsafe" | "version" => {
            assert_eq!(starts, 0);
            let error = ended[0].0.as_ref().expect("expected refusal");
            // Refused before input: say so, rather than "delivery uncertain".
            assert!(error.contains("did not receive"), "{error}");
            assert!(matches!(
                state.codex.as_ref().unwrap().delivery,
                Delivery::Queued
            ));
        }
        "extra_resume" | "extra_resume_status" => {
            assert_eq!(starts, 1);
            assert!(ended[0].0.is_none());
            assert!(ended[1].0.as_ref().unwrap().contains("isolation"));
        }
        "crash" | "runner_recovery" => {
            assert!(ended[0].0.as_ref().unwrap().contains("interrupted"));
            assert!(ended[1].0.is_none(), "{:?}", ended[1].0);
            assert!(calls.iter().any(|c| c["method"] == "thread/resume"));
        }
        "stop" => {
            assert!(*ended[0].2);
            assert!(calls.iter().any(|c| c["method"] == "turn/interrupt"));
        }
        _ => {
            assert!(ended.iter().all(|e| e.0.is_none()), "{ended:?}");
            if case != "completed_recovery" {
                for (_, usage, _) in &ended {
                    assert_eq!(usage.input_tokens, Some(80));
                    assert_eq!(usage.output_tokens, Some(50));
                }
                assert_eq!(state.context_tokens, 70);
                assert_eq!(state.context_limit, Some(2000));
                assert!(state.session_lanes.contains(&"test-lane".into()));
            }
            if matches!(case.as_str(), "normal" | "queue") {
                assert_eq!(starts, 2);
            }
        }
    }
    let records: Vec<Value> = std::fs::read_to_string(dir.join("turns.jsonl"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records.len(), ended.len());
    assert!(
        records
            .iter()
            .all(|r| r["backend"] == "codex" && r["cost_usd"].is_null())
    );
    assert_eq!(chat::current_session(&state).backend, ChatBackend::Codex);
    assert_eq!(state.cost_unknown_turns, ended.len() as u64);
    // A second drain neither repeats delivery nor adds another cost row.
    let before = std::fs::read(dir.join("turns.jsonl")).unwrap();
    chat::drain(root, &|_| {}).unwrap();
    assert_eq!(before, std::fs::read(dir.join("turns.jsonl")).unwrap());
}

#[test]
fn cost_completion_replay_and_torn_append_are_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("turns.jsonl");
    let record = chat::ChatCostRecord {
        backend: ChatBackend::Codex,
        run: pons_core::runs::AgentRunRecord {
            id: "one".into(),
            ..Default::default()
        },
    };
    append_cost(&path, &record).unwrap();
    append_cost(&path, &record).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
    let mut file = pons_platform::private::append(&path).unwrap();
    file.write_all(b"{\"id\":").unwrap();
    append_cost(&path, &record).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
}
