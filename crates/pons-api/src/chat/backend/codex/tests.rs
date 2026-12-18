use super::*;
use serde_json::json;

#[test]
fn normalized_codex_events_drive_running_turn_progress() {
    let root = chat::tests::temp_home().join("codex-normalized-progress");
    let turn: RunningTurn = serde_json::from_value(json!({
        "backend":"codex", "turn":1, "pid":0, "started_at":1000,
        "messages":[1], "session_id":"thread-progress", "resumed":false,
        "task":"test progress"
    }))
    .unwrap();
    chat::update(&root, |chat| {
        chat.state.backend = ChatBackend::Codex;
        chat.state.running = Some(turn.clone());
        Ok(())
    })
    .unwrap();
    let mut parser = Parser::new(Some(turn.session_id.clone()), None);
    parser.native_turn = Some("native-turn".into());
    let settings = pons_core::agent_settings::ProgressSettings::default();
    for (line, (method, item, label)) in [
        ("item/started", json!({"id":"tool", "type":"mcpToolCall", "server":"pons", "tool":"pons_test", "arguments":{"secret":"private input"}}), "pons_test"),
        ("item/completed", json!({"id":"tool", "type":"mcpToolCall", "server":"pons", "tool":"pons_test", "status":"completed", "result":{"content":[{"text":"private output"}]}}), "pons_test"),
        ("item/completed", json!({"id":"answer", "type":"agentMessage", "text":"private assistant text"}), "assistant message"),
    ].into_iter().enumerate() {
        let event = json!({"method":method,"params":{"threadId":turn.session_id,"turnId":"native-turn","item":item}});
        publish(&root, &turn, &mut parser, &event.to_string(), line as u64, true, &|_| {}).unwrap();
        let state = chat::read_state(&chat::chat_dir(&root), &root);
        let at = chat::read_entries(&chat::chat_dir(&root)).last().unwrap().ts;
        for (idle, expected) in [
            (0, chat::progress::State::Active),
            (30_000, chat::progress::State::Quiet),
            (600_000, chat::progress::State::Stalled),
        ] {
            let progress = chat::progress::collect(&state, &settings, at + idle);
            assert_eq!(progress[0].kind, chat::progress::Kind::ChatTurn);
            assert_eq!(progress[0].last_activity_at, at);
            assert_eq!(progress[0].last_activity, label);
            assert_eq!(progress[0].state, expected);
            assert!(!serde_json::to_string(&progress).unwrap().contains("private"));
        }
    }
    let before = chat::status_of(&chat::read_state(&chat::chat_dir(&root), &root));
    for event in [
        json!({"method":"item/reasoning/textDelta","params":{"threadId":turn.session_id,"turnId":"native-turn","delta":"private reasoning"}}),
        json!({"method":"unknown","params":{"threadId":turn.session_id}}),
        json!({"method":"item/completed","params":{"threadId":"another-thread","item":{"id":"wrong-thread","type":"agentMessage","text":"ignore"}}}),
        json!({"method":"item/completed","params":{"threadId":turn.session_id,"turnId":"another-turn","item":{"id":"wrong-turn","type":"agentMessage","text":"ignore"}}}),
    ] {
        publish(
            &root,
            &turn,
            &mut parser,
            &event.to_string(),
            10,
            true,
            &|_| {},
        )
        .unwrap();
    }
    let after = chat::status_of(&chat::read_state(&chat::chat_dir(&root), &root));
    assert_eq!(after.backend, ChatBackend::Codex);
    assert_eq!(
        after.progress[0].last_activity_at,
        before.progress[0].last_activity_at
    );
    assert_eq!(
        after.progress[0].last_activity,
        before.progress[0].last_activity
    );
}

#[test]
fn exact_nested_isolation_map() {
    let inventory = json!({"config":{"mcp_servers":{"user.server":{"enabled":true}}},"layers":[{"config":{"mcp_servers":{"project":{"enabled":true}}}}]});
    let pons = json!({"enabled":true,"command":"/bin/pons","args":["mcp"],"env":{"PONS_CHAT":"/repo/sub"}});
    let config = isolation::isolation_config(
        &inventory,
        Path::new("/repo/sub"),
        Path::new("/repo"),
        pons.clone(),
    )
    .unwrap();
    assert_eq!(
        config["mcp_servers"],
        json!({"user.server":{"enabled":false},"project":{"enabled":false},"pons":pons})
    );
    assert_eq!(
        config["projects"],
        json!({"/repo/sub":{"trust_level":"untrusted"},"/repo":{"trust_level":"untrusted"}})
    );
    assert_eq!(config["notify"], json!([]));
    assert_eq!(config["features"]["hooks"], false);
    assert_eq!(config["features"]["codex_hooks"], false);
    assert_eq!(
        config["features"]["code_mode"],
        json!({"enabled":false,"direct_only_tool_namespaces":["mcp__pons"],"excluded_tool_namespaces":[]})
    );
    assert_eq!(
        config["features"]["code_mode_host"],
        json!({"enabled":false,"disable_in_process_fallback":false})
    );
    assert_eq!(config["features"]["non_prefixed_mcp_tool_names"], false);
    assert_eq!(config["otel"]["exporter"], "none");
    assert!(config.as_object().unwrap().keys().all(|k| !k.contains('.')));
    assert!(
        isolation::isolation_config(
            &json!({}),
            Path::new("/repo"),
            Path::new("/repo"),
            json!({})
        )
        .is_err()
    );
}

#[test]
fn only_enforced_pons_tools_bypass_codex_approval() {
    chat::tests::temp_home();
    let root = Path::new("/repo");
    let server = pons_server(root, Some("gpt-test"), "chat-binding");
    let config = isolation::isolation_config(
        &json!({"config":{"mcp_servers":{"other":{"enabled":true}}}}),
        root,
        root,
        server,
    )
    .unwrap();
    assert_eq!(
        config["mcp_servers"]["pons"]["default_tools_approval_mode"],
        "approve"
    );
    assert_eq!(
        config["mcp_servers"]["pons"]["args"],
        json!(["mcp", "--enforce", "chat-binding"])
    );
    assert_eq!(config["mcp_servers"]["other"], json!({"enabled":false}));
    let timeout = chat::approvals::mcp_tool_timeout().as_secs_f64();
    assert_eq!(config["mcp_servers"]["pons"]["tool_timeout_sec"], timeout);
    let inventory = json!({"config":config,"layers":[]});
    isolation::verify(&inventory, &config).unwrap();
    let mut normalized = inventory.clone();
    normalized["config"]["mcp_servers"]["pons"]
        .as_object_mut()
        .unwrap()
        .remove("env_vars");
    isolation::verify(&normalized, &config).unwrap();
    for value in [json!(300), json!("1920"), Value::Null, json!(timeout + 1.0)] {
        let mut bad = inventory.clone();
        bad["config"]["mcp_servers"]["pons"]["tool_timeout_sec"] = value;
        assert!(
            isolation::verify(&bad, &config)
                .unwrap_err()
                .contains("mcp_servers.pons.tool_timeout_sec")
        );
    }
}

#[test]
fn launch_pins_do_not_hide_inherited_pons_fields() {
    chat::tests::temp_home();
    let root = Path::new("/repo");
    let pons = pons_server(root, None, "session");
    let own = json!({"mcp_servers":{"pons":pons}});
    let mut inventory = json!({"config":own,"layers":[
        {"name":{"type":"sessionFlags"},"config":own}
    ]});
    isolation::isolation_config(&inventory, root, root, pons.clone()).unwrap();
    // Even an identical timeout in the owner's original entry is refused:
    // only the exact server supplied in our launch layer gets the exception.
    inventory["layers"].as_array_mut().unwrap().push(json!({
        "name":{"type":"user"}, "config":{"mcp_servers":{"pons":{
            "tool_timeout_sec":pons["tool_timeout_sec"]
        }}}
    }));
    assert!(
        isolation::isolation_config(&inventory, root, root, pons)
            .unwrap_err()
            .contains("inherited pons")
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
        "persistent",
        "notify_start",
        "hooks_start",
        "notify_resume",
        "hooks_resume",
        "managed_layer",
        "managed_requirements",
        "missing_layers",
        "shell_set",
        "provider_route",
        "code_mode_start",
        "tool_timeout_start",
        "tool_timeout_resume",
        "tool_timeout_missing_resume",
        "code_mode_resume",
        "code_mode_nested",
        "inherited_pons",
        "orphan",
        "question",
        "question_expired",
        "question_resolved",
        "queue",
        "steer",
        "stale",
        "lost_steer",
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
        .env("PONS_DOOR", "/hostile/door")
        .env("PONS_SOCKET", tmp.path().join("custom-ponsd.sock"))
        .env(
            "PONS_CODEX_EXPECT_SOCKET",
            tmp.path().join("custom-ponsd.sock"),
        )
        .env("PONS_DAEMON", "off")
        .env("PONS_CODEX_CASE", case)
        .env("OPENAI_BASE_URL", "https://must-not-inherit.invalid")
        .env("HTTPS_PROXY", "https://must-not-inherit.invalid")
        .env(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "https://must-not-inherit.invalid",
        )
        .env("CODEX_SQLITE_HOME", "/must-not-inherit")
        .env("BASH_ENV", "/must-not-inherit")
        .env("CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED", "0")
        .env("PONS_CODEX_RECORD", tmp.path().join("rpc.jsonl"))
        .env("PONS_CODEX_TEST_ROOT", &root);
        let out = cmd.output().unwrap();
        if !out.status.success() {
            for dir in std::fs::read_dir(tmp.path().join("pons/chat"))
                .into_iter()
                .flatten()
                .flatten()
            {
                if let Ok(files) = std::fs::read_dir(dir.path().join("turns")) {
                    for file in files
                        .flatten()
                        .filter(|f| f.path().extension().is_some_and(|e| e == "stderr"))
                    {
                        eprintln!(
                            "fake {case}: {}",
                            std::fs::read_to_string(file.path()).unwrap_or_default()
                        );
                    }
                }
            }
        }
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
        chat.state.subscription = Some("codex".into());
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
    let question_thread = if matches!(case.as_str(), "question" | "question_expired") {
        let root = root.to_owned();
        let case = case.clone();
        Some(std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if let Some(a) = chat::approvals::list(&root, false)
                    .into_iter()
                    .find(|a| a.category == "question")
                {
                    if case == "question_expired" {
                        chat::approvals::expire(&root, a.id, "test expiry");
                    } else {
                        chat::approvals::answer(
                            &root,
                            &chat::approvals::ApprovalAnswer {
                                id: a.id,
                                allow: true,
                                by: Some("human:tester".into()),
                                answers: Some(std::collections::BTreeMap::from([
                                    ("one".into(), "A".into()),
                                    ("two".into(), "free text".into()),
                                ])),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    }
                    break;
                }
                assert!(Instant::now() < deadline, "question card missing");
                std::thread::sleep(Duration::from_millis(20));
            }
        }))
    } else {
        None
    };
    let orphan = if case == "orphan" {
        let mut child =
            pons_platform::process::Tree::spawn(std::process::Command::new("sleep").arg("30"))
                .unwrap();
        let pid = child.child_mut().id();
        std::fs::write(
            format!("{}.orphan", std::env::var("PONS_CODEX_RECORD").unwrap()),
            pid.to_string(),
        )
        .unwrap();
        chat::update(root, |chat| {
            chat.state.session_id = Some("thread-pons-test".into());
            chat.state.session_started = true;
            chat.state.codex = Some(Durable {
                generation: 40,
                child_pid: Some(pid),
                child_token: pons_platform::process::birth_token(pid),
                ..Default::default()
            });
            Ok(())
        })
        .unwrap();
        Some(std::thread::spawn(move || {
            child.child_mut().wait().unwrap()
        }))
    } else {
        None
    };
    let queued = std::sync::atomic::AtomicBool::new(false);
    chat::drain(root, &|v| {
        if v["event"] == "entry"
            && v["entry"]["kind"] == "tool_call"
            && !queued.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            if case == "queue" {
                chat::send(
                    root,
                    &chat::ChatSendOptions {
                        text: "event".into(),
                        event: Some("checks".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            if matches!(case.as_str(), "steer" | "stale" | "lost_steer") {
                chat::send(
                    root,
                    &chat::ChatSendOptions {
                        text: "Change direction".into(),
                        attachments: vec![chat::AttachmentInput {
                            name: Some("blue.png".into()),
                            data: Some(chat::attachments::base64_encode(b"test")),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            if case == "stop" {
                chat::stop(root, false, false).unwrap();
            }
        }
    })
    .unwrap();
    if case == "runner_recovery" {
        let recovered = chat::status_of(&chat::read_state(&chat::chat_dir(root), root));
        assert!(recovered.agent_started);
        assert_eq!(recovered.context_tokens, 0); // unknown, not an empty session
        assert_eq!(
            chat::read_state(&chat::chat_dir(root), root).session_turns,
            1
        );
    }
    if matches!(
        case.as_str(),
        "normal"
            | "extra_resume"
            | "extra_resume_status"
            | "notify_resume"
            | "hooks_resume"
            | "code_mode_resume"
            | "tool_timeout_resume"
            | "tool_timeout_missing_resume"
            | "crash"
            | "runner_recovery"
            | "completed_recovery"
    ) {
        send();
        chat::drain(root, &|_| {}).unwrap();
    }
    if let Some(thread) = question_thread {
        thread.join().unwrap();
    }
    if let Some(thread) = orphan {
        thread.join().unwrap();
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
    assert!(!calls.iter().any(|c| c["method"] == "thread/resume"));
    if case == "normal" {
        let injected = calls
            .iter()
            .find(|c| c["method"] == "thread/inject_items")
            .unwrap();
        let items = &injected["params"]["items"];
        assert_eq!(items[0]["content"][0]["text"], "Please orchestrate");
        assert_eq!(items[0]["role"], "user");
        assert!(
            items
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["role"] == "assistant" && i["content"][0]["text"] == "Done.")
        );
    }
    let starts = calls.iter().filter(|c| c["method"] == "turn/start").count();
    if matches!(case.as_str(), "steer" | "stale" | "lost_steer") {
        assert_eq!(starts, if case == "stale" { 2 } else { 1 });
        assert_eq!(
            calls.iter().filter(|c| c["method"] == "turn/steer").count(),
            1
        );
        assert!(state.queue.is_empty());
        assert_eq!(
            entries
                .iter()
                .filter(|e| matches!(e.entry, ChatEntryKind::TurnInput { .. }))
                .count(),
            usize::from(case == "steer")
        );
    }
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

    assert!(
        !Path::new(&format!(
            "{}.escaped",
            std::env::var("PONS_CODEX_RECORD").unwrap()
        ))
        .exists(),
        "inherited program/exporter ran"
    );
    for (_, usage, _) in &ended {
        assert_eq!(usage.cost_usd, None);
    }
    match case.as_str() {
        "inherited_pons"
        | "extra_start"
        | "extra_status"
        | "api_key"
        | "active"
        | "persistent"
        | "unsafe"
        | "version"
        | "notify_start"
        | "hooks_start"
        | "managed_layer"
        | "managed_requirements"
        | "missing_layers"
        | "shell_set"
        | "provider_route"
        | "code_mode_start"
        | "tool_timeout_start" => {
            assert_eq!(starts, 0);
            let error = ended[0].0.as_ref().expect("expected refusal");
            // Refused before input: say so, rather than "delivery uncertain".
            assert!(error.contains("did not receive"), "{error}");
            assert!(matches!(
                state.codex.as_ref().unwrap().delivery,
                Delivery::Queued
            ));
        }
        "extra_resume"
        | "extra_resume_status"
        | "notify_resume"
        | "hooks_resume"
        | "code_mode_resume"
        | "tool_timeout_resume"
        | "tool_timeout_missing_resume" => {
            assert_eq!(starts, 1);
            assert!(ended[0].0.is_none());
            assert!(ended[1].0.as_ref().unwrap().contains("isolation"));
        }
        "lost_steer" => {
            assert!(ended[0].0.as_ref().unwrap().contains("interrupted"));
            assert!(entries.iter().any(|e|matches!(&e.entry,ChatEntryKind::Notice{text} if text.contains("steering message"))));
        }
        "crash" | "runner_recovery" => {
            let notice = ended[0].0.as_ref().unwrap();
            assert!(notice.contains("interrupted"));
            assert!(notice.contains("excludes interrupted turns"));

            assert!(ended[1].0.is_none(), "{:?}", ended[1].0);
            assert!(!calls.iter().any(|c| c["method"] == "thread/inject_items"));
        }
        "stop" => {
            assert!(*ended[0].2);
            assert!(calls.iter().any(|c| c["method"] == "turn/interrupt"));
        }
        "code_mode_nested" => {
            assert_eq!(starts, 1);
            assert!(ended[0].0.is_none());
            assert!(state.session_lanes.is_empty());
            assert!(entries.iter().any(|e| matches!(
                &e.entry,
                ChatEntryKind::Assistant { text } if text.contains("code-mode host is disabled")
            )));
        }
        _ => {
            assert!(ended.iter().all(|e| e.0.is_none()), "{ended:?}");
            if case != "completed_recovery" && case != "orphan" {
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
                assert_eq!(
                    entries
                        .iter()
                        .filter(|entry| matches!(
                            &entry.entry,
                            ChatEntryKind::ToolResult { name: Some(name), is_error: false, .. }
                                if name == "mcp__pons__pons_lane_new"
                        ))
                        .count(),
                    2,
                    "Pons tools must work on successive ephemeral threads"
                );
            }
        }
    }
    let setting = match case.as_str() {
        "notify_start" | "notify_resume" | "managed_layer" => Some("notify"),
        "hooks_start" | "hooks_resume" => Some("features.hooks"),
        "managed_requirements" => Some("featureRequirements"),
        "missing_layers" => Some("config/read.layers"),
        "shell_set" => Some("shell_environment_policy.set"),
        "provider_route" => Some("openai_base_url"),
        "tool_timeout_start" | "tool_timeout_resume" | "tool_timeout_missing_resume" => {
            Some("mcp_servers.pons.tool_timeout_sec")
        }
        "code_mode_start" | "code_mode_resume" => {
            Some("features.code_mode.direct_only_tool_namespaces")
        }
        _ => None,
    };
    if let Some(setting) = setting {
        let error = ended.last().unwrap().0.as_ref().unwrap();
        assert!(error.contains(setting), "{error}");
        assert!(
            !error.contains("private-value"),
            "diagnostics must not expose config values"
        );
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
    if let Some(binding) = state
        .codex
        .as_ref()
        .and_then(|d| d.policy_session.as_deref())
    {
        assert!(chat::tool_policy::check(root, binding, "pons_status", &json!({})).is_ok());
        chat::reset(root).unwrap();
        assert!(chat::tool_policy::check(root, binding, "pons_status", &json!({})).is_err());
    }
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

#[test]
fn inherited_pons_fields_are_never_merged() {
    for field in [
        "env",
        "env_vars",
        "cwd",
        "url",
        "enabled_tools",
        "disabled_tools",
        "startup_timeout_sec",
        "tool_timeout_sec",
        "default_tools_approval_mode",
        "tools",
        "type",
    ] {
        for layered in [false, true] {
            let entry = json!({"mcp_servers":{"pons":{field:"untrusted"}}});
            let inventory = if layered {
                json!({"config":{}, "layers":[{"config":entry}]})
            } else {
                json!({"config":entry})
            };
            assert!(
                isolation::isolation_config(
                    &inventory,
                    Path::new("/repo"),
                    Path::new("/repo"),
                    json!({})
                )
                .unwrap_err()
                .contains("inherited pons")
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_reused_pid_is_not_killed() {
    chat::tests::temp_home();
    let tmp = tempfile::tempdir().unwrap();
    let mut child =
        pons_platform::process::Tree::spawn(std::process::Command::new("sleep").arg("30")).unwrap();
    let pid = child.child_mut().id();
    chat::update(tmp.path(), |chat| {
        chat.state.codex = Some(Durable {
            generation: 1,
            child_pid: Some(pid),
            child_token: Some("different-process".into()),
            ..Default::default()
        });
        Ok(())
    })
    .unwrap();
    let result = reap_orphan(tmp.path());
    let alive = pons_platform::process::pid_alive(pid);
    child.kill().unwrap();
    result.unwrap();
    assert!(alive, "a reused PID must not be signalled");
}

#[test]
fn execution_and_export_config_refuses_unsafe_effective_values_and_layers() {
    let safe = isolation::baseline(Path::new("/repo"), Path::new("/repo")).unwrap();
    let inventory = json!({"config":safe,"layers":[
        {"name":{"type":"user"},"config":{"notify":["owner-program"],"hooks":{"Stop":[{"hooks":[{"type":"command","command":"owner-hook"}]}]}}},
        {"name":{"type":"sessionFlags"},"config":safe}
    ]});
    isolation::verify(&inventory, &safe).unwrap();
    for (pointer, bad) in [
        ("/notify", json!(["program"])),
        ("/features/hooks", json!(true)),
        ("/features/codex_hooks", json!(true)),
        ("/features/plugin_hooks", json!(true)),
        ("/features/code_mode/enabled", json!(true)),
        ("/features/code_mode/direct_only_tool_namespaces", json!([])),
        (
            "/features/code_mode/excluded_tool_namespaces",
            json!(["mcp__pons"]),
        ),
        ("/features/code_mode_host/enabled", json!(true)),
        (
            "/features/code_mode_host/disable_in_process_fallback",
            json!(true),
        ),
        ("/features/non_prefixed_mcp_tool_names", json!(true)),
        (
            "/otel/exporter",
            json!({"otlp-http":{"endpoint":"https://private.invalid"}}),
        ),
        ("/otel/trace_exporter", json!("statsig")),
        ("/otel/metrics_exporter", json!("statsig")),
        ("/analytics/enabled", json!(true)),
        ("/feedback/enabled", json!(true)),
        ("/history/persistence", json!("save-all")),
        ("/openai_base_url", json!("https://private.invalid")),
        ("/chatgpt_base_url", json!("https://private.invalid")),
        ("/model_provider", json!("custom")),
        ("/allow_login_shell", json!(true)),
        ("/features/shell_snapshot", json!(true)),
        (
            "/shell_environment_policy/experimental_use_profile",
            json!(true),
        ),
        ("/tui/notifications", json!(true)),
        ("/sqlite_home", json!("/private")),
        ("/log_dir", json!("/private")),
        ("/experimental_thread_store/type", json!("remote")),
    ] {
        let mut bad_inventory = inventory.clone();
        *bad_inventory["config"].pointer_mut(pointer).unwrap() = bad;
        let error = isolation::verify(&bad_inventory, &safe).unwrap_err();
        assert!(error.contains(&pointer[1..].replace('/', ".")), "{error}");
        assert!(!error.contains("private"));
        // Missing/omitted values fail closed too.
        *bad_inventory["config"].pointer_mut(pointer).unwrap() = Value::Null;
        assert!(isolation::verify(&bad_inventory, &safe).is_err());
    }
    for config in [
        json!({"shell_environment_policy":{"set":{"BASH_ENV":"private"}}}),
        json!({"model_providers":{"openai":{"base_url":"https://private.invalid"}}}),
        json!({"model_providers":{"openai":{"auth":{"command":"private"}}}}),
        json!({"model_catalog_json":"/private"}),
        json!({"experimental_thread_store_endpoint":"https://private.invalid"}),
        json!({"experimental_realtime_ws_base_url":"https://private.invalid"}),
        json!({"zsh_path":"/private"}),
    ] {
        let mut bad = inventory.clone();
        bad["layers"][0]["config"] = config;
        assert!(isolation::verify(&bad, &safe).is_err());
    }
    let mut structured = inventory;
    structured["config"]["features"]["network_proxy"] =
        json!({"enabled":false,"proxy_url":"unused"});
    isolation::verify(&structured, &safe).unwrap();
}

#[test]
fn launch_map_round_trips_without_dotted_keys_or_shell_interpretation() {
    let map = json!({"notify":[],"features":{"hooks":false},"projects":{"/repo/with.dot and \"quote\"":{"trust_level":"untrusted"}}});
    let mut command = std::process::Command::new("unused-fake");
    isolation::configure_launch(&mut command, &map).unwrap();
    let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
    let mut restored = serde_json::Map::new();
    for pair in args.as_chunks::<2>().0 {
        assert_eq!(pair[0], "-c");
        let table: toml::Table = toml::from_str(pair[1]).unwrap();
        assert_eq!(table.len(), 1);
        restored.extend(
            serde_json::to_value(table)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
        );
    }
    assert_eq!(Value::Object(restored), map);
    let remote_control = command
        .get_envs()
        .find(|(k, _)| *k == isolation::REMOTE_CONTROL_DISABLED_ENV)
        .and_then(|(_, v)| v);
    assert_eq!(remote_control, Some(std::ffi::OsStr::new("1")));
}

#[test]
fn restores_only_delivered_messages_from_successful_turns() {
    let entries: Vec<chat::ChatEntry> = serde_json::from_value(json!([
        {"seq":1,"ts":1,"kind":"user","text":"first","from":"human:a"},
        {"seq":2,"ts":2,"kind":"turn_start","turn":1,"messages":[1],"session_id":"old","resumed":false},
        {"seq":3,"ts":3,"kind":"user","text":"withdrawn","from":"human:a"},
        {"seq":4,"ts":4,"kind":"user","text":"correction","from":"human:a"},
        {"seq":5,"ts":5,"kind":"turn_input","turn":1,"messages":[4]},
        {"seq":6,"ts":6,"kind":"assistant","turn":1,"text":"done"},
        {"seq":7,"ts":7,"kind":"turn_end","turn":1,"stopped":false,"exit_code":0,"duration_ms":5,"usage":{}},
        {"seq":8,"ts":8,"kind":"assistant","turn":2,"text":"partial"},
        {"seq":9,"ts":9,"kind":"turn_end","turn":2,"stopped":true,"exit_code":0,"duration_ms":5,"usage":{}},
        {"seq":10,"ts":10,"kind":"user","text":"queued","from":"human:a"}
    ])).unwrap();
    let restored = history(&entries, 3);
    let texts: Vec<_> = restored
        .iter()
        .map(|v| v["content"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["first", "correction", "done"]);
    assert!(history(&entries, 1).is_empty());
}
