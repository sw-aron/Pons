//! Provider selection is an owner action. A switch settles the old provider
//! before any message can reach the new one; vendor transcripts stay separate.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Selection {
    pub backend: ChatBackend,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub subscription: Option<String>,
}
impl Selection {
    pub(super) fn apply(self, state: &mut ChatState) {
        state.backend = self.backend;
        state.model = self.model;
        state.effort = self.effort;
        state.subscription = self.subscription;
        if self.backend == ChatBackend::Codex {
            state.approval_mode = Some(ApprovalMode::Ask);
        }
    }
}

pub(super) fn select(
    chat: &mut Chat,
    root: &Path,
    options: &ChatSendOptions,
    from: &str,
    loaded: &[attachments::Loaded],
) -> Result<(), String> {
    let explicit =
        options.subscription.is_some() || options.model.is_some() || options.effort.is_some();
    if explicit {
        approvals::refuse_owner_only_in_runs("the main chat provider, model or effort")?;
        let actor: pons_core::Actor = from.parse().map_err(|e: pons_core::ParseError| e.0)?;
        if actor.kind != pons_core::ActorKind::Human {
            return Err("Only the owner can select the chat provider, model or effort".into());
        }
    }
    let (default_sub, default_model, default_effort) = crate::orchestrator_default(root);
    let pending = chat.state.pending_selection.as_ref();
    let selected = options
        .subscription
        .clone()
        .or_else(|| pending.and_then(|s| s.subscription.clone()))
        .or_else(|| chat.state.subscription.clone());
    let subscription = selected.as_deref().unwrap_or(&default_sub);
    let backend = match subscription {
        "claude" => ChatBackend::Claude,
        "codex" if !general::is_general(root) => ChatBackend::Codex,
        "codex" => {
            return Err(
                "General stays on Claude; Codex is available only for repo main chats".into(),
            );
        }
        _ => {
            return Err(format!(
                "Unknown orchestrator subscription {subscription:?}"
            ));
        }
    };
    let switched = backend != chat.state.backend;
    // An ordinary message to a Claude chat changes nothing: keep trunk's
    // behaviour (no settings load, so a broken agents.toml or a disabled
    // subscription can't block a chat that already runs).
    if !explicit && !switched && backend == ChatBackend::Claude && pending.is_none() {
        return Ok(());
    }
    let settings = pons_core::agent_settings::load(Some(root))?;
    let sub = settings.subscription(subscription)?;
    if !sub.enabled || !sub.roles.iter().any(|r| r == "orchestrator") {
        return Err(format!(
            "{subscription} must be enabled and allowed the orchestrator role in Settings > Agents"
        ));
    }
    let defaults_match = subscription == default_sub;
    let clean = |s: Option<String>| s.filter(|v| !v.is_empty());
    let model = match &options.model {
        Some(m) => clean(Some(m.clone())),
        None => pending
            .and_then(|s| s.model.clone())
            .or_else(|| (!switched).then(|| chat.state.model.clone()).flatten()),
    };
    let effort = match &options.effort {
        Some(e) => clean(check_effort(Some(e))?),
        None => pending
            .and_then(|s| s.effort.clone())
            .or_else(|| (!switched).then(|| chat.state.effort.clone()).flatten()),
    };
    // Claude keeps its existing late-bound orchestrator defaults in claude_args.
    // Validate those defaults without turning them into permanent chat overrides.
    if let Some(model) = model
        .as_ref()
        .or(default_model.as_ref().filter(|_| defaults_match))
    {
        pons_core::agent_settings::check_chat_model(subscription, model)?;
        if explicit || switched {
            settings.check_model(subscription, model)?;
        }
    }
    if let Some(effort) = effort
        .as_ref()
        .or(default_effort.as_ref().filter(|_| defaults_match))
    {
        pons_core::agent_settings::check_chat_effort(subscription, effort)?;
    }
    if backend == ChatBackend::Codex && loaded.iter().any(attachments::Loaded::is_image) {
        return Err(
            "Codex release 1 does not support images; other attachments are passed as paths".into(),
        );
    }
    let choice = Selection {
        backend,
        model,
        effort,
        subscription: selected,
    };
    if switched {
        if chat.state.pending_selection.is_none() {
            if chat.state.running.is_none()
                && chat.state.queue.is_empty()
                && !chat.state.session_started
            {
                archive_session(chat, "provider_switch", None)?;
                choice.apply(&mut chat.state);
                return Ok(());
            }
            if chat.state.ending.is_none() && chat.state.handoff_end.is_none() {
                let id = chat.push(None, None, ChatEntryKind::Notice { text: "Switching provider: settling the old session first. The new session starts with a briefing.".into() });
                chat.state.queue.push(QueuedMessage {
                    id,
                    text: "End the session before switching provider".into(),
                    from: "pons".into(),
                    source: END_SOURCE.into(),
                    at: now_ms(),
                    sent: None,
                    attachments: Vec::new(),
                    context: None,
                    next_step: false,
                });
                chat.state.ending = Some(id);
            }
        }
        chat.state.pending_selection = Some(choice);
    } else if chat.state.pending_selection.is_some() {
        return Err(
            "A provider switch is already settling; wait for it to finish or reset the session"
                .into(),
        );
    } else {
        choice.apply(&mut chat.state);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(
        subscription: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> ChatSendOptions {
        ChatSendOptions {
            text: "new work".into(),
            from: Some("human:owner".into()),
            subscription: subscription.map(str::to_owned),
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn selection_validates_general_models_efforts_and_owner() {
        crate::chat::tests::temp_home();
        let _general = crate::chat::tests::general_lock();
        // No General state is written on a refusal.
        assert!(
            send(&general::dir(), &message(Some("codex"), None, None))
                .unwrap_err()
                .contains("General")
        );
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for options in [
            message(Some("codex"), Some("opus"), None),
            message(Some("claude"), Some("gpt-6-sol"), None),
            message(Some("codex"), None, Some("max")),
        ] {
            assert!(send(root, &options).is_err());
        }
        let mut options = message(Some("codex"), None, None);
        options.from = Some("agent:worker".into());
        assert!(send(root, &options).unwrap_err().contains("owner"));
        let sent = send(
            root,
            &message(Some("codex"), Some("gpt-6-sol"), Some("xhigh")),
        )
        .unwrap();
        let mut with_file = message(None, None, None);
        with_file.attachments = vec![AttachmentInput {
            name: Some("note.txt".into()),
            data: Some(attachments::base64_encode(b"Read this note")),
            ..Default::default()
        }];
        assert!(send(root, &with_file).is_ok());
        with_file.attachments[0].name = Some("photo.png".into());
        assert!(send(root, &with_file).unwrap_err().contains("images"));
        assert_eq!(sent.status.backend, ChatBackend::Codex);
        assert_eq!(sent.status.approval_mode, ApprovalMode::Ask);
        assert!(set_approval_mode(root, Some(ApprovalMode::Auto), Some("human:owner")).is_err());
        assert!(set_approval_mode(root, Some(ApprovalMode::Full), Some("human:owner")).is_err());
    }

    // Finish a scripted settle turn. No process, CLI, or model is launched.
    fn settle(root: &Path, failed: bool) {
        update(root, |chat| {
            let messages = take_turn_messages(&mut chat.state.queue);
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].source, END_SOURCE);
            chat.state.turns += 1;
            let turn: RunningTurn = serde_json::from_value(json!({
                "backend":chat.state.backend, "turn":chat.state.turns, "pid":0,
                "started_at":now_ms(), "messages":[messages[0].id], "session_id":"old-claude", "resumed":true,
                "model":chat.state.model, "effort":chat.state.effort, "stop_requested":false
            })).unwrap();
            chat.state.running = Some(turn.clone());
            finish_in(chat, &turn, TurnOutcome { answer:Some("Carry this summary forward".into()), exit_code:Some(if failed {1} else {0}), error:failed.then(|| "scripted failure".into()), ..Default::default() })
        }).unwrap();
    }

    #[test]
    fn switch_settles_old_provider_then_starts_fresh_with_briefing() {
        crate::chat::tests::temp_home();
        for failed_first in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            update(root, |chat| {
                chat.state.session_id = Some("old-claude".into());
                chat.state.session_started = true;
                chat.state.model = Some("opus".into());
                chat.state.effort = Some("max".into());
                Ok(())
            })
            .unwrap();
            let sent = send(root, &message(Some("codex"), None, None)).unwrap();
            assert_eq!(sent.status.backend, ChatBackend::Claude);
            assert_eq!(sent.status.model.as_deref(), Some("opus"));
            assert_eq!(sent.status.effort.as_deref(), Some("max"));
            assert!(sent.status.ending);
            if failed_first {
                settle(root, true);
                assert!(!needs_runner(root));
                assert!(start_turn(root, None, &|_| {}).unwrap().is_none());
                end(root).unwrap();
            }
            settle(root, false);
            let status = status(root);
            assert_eq!(status.backend, ChatBackend::Codex);
            assert_eq!(status.session, 2);
            assert_eq!(status.model, None);
            assert_eq!(status.effort, None);
            assert_eq!(status.session_id, None);
            assert_eq!(status.queue.len(), 1);
            let archived = show(root, 1).unwrap();
            assert_eq!(archived.session.backend, ChatBackend::Claude);
            assert_eq!(
                archived.session.summary.as_deref(),
                Some("Carry this summary forward")
            );
            let turn = start_turn(
                root,
                Some("Pons briefing: Carry this summary forward".into()),
                &|_| {},
            )
            .unwrap()
            .unwrap();
            assert!(!turn.resumed);
            assert_eq!(turn.backend, ChatBackend::Codex);
            let prompt =
                std::fs::read_to_string(turn_file(&chat_dir(root), turn.turn, "prompt")).unwrap();
            assert!(prompt.contains("Pons briefing:"));
            assert!(prompt.contains("new work"));
            assert!(!prompt.contains("old-claude"));
        }
    }

    #[test]
    fn claude_defaults_are_not_saved_as_chat_overrides() {
        crate::chat::tests::temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join(".pons")).unwrap();
        std::fs::write(root.join(".pons/agents.toml"), "[orchestrator]\nmodel = \"haiku\"\neffort = \"high\"\n[subscriptions.claude]\ndefault_model = \"opus\"\n").unwrap();
        let sent = send(root, &message(None, None, None)).unwrap();
        assert!(sent.status.model.is_none());
        assert!(sent.status.effort.is_none());
        assert_eq!(
            crate::orchestrator_default(root),
            ("claude".into(), Some("haiku".into()), Some("high".into()))
        );
    }

    #[test]
    fn codex_default_choice_resolves_for_each_turn() {
        // The provider default is global-only, and the shared test home's
        // global file must stay Claude: run in a child with its own home.
        let Ok(home) = std::env::var("PONS_SELECTION_TEST_HOME") else {
            let home = tempfile::tempdir().unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "chat::selection::tests::codex_default_choice_resolves_for_each_turn",
                    "--nocapture",
                ])
                .env("PONS_SELECTION_TEST_HOME", home.path())
                .env("PONS_HOME", home.path())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        };
        assert_eq!(std::env::var("PONS_HOME").as_deref(), Ok(home.as_str()));
        let global =
            "[orchestrator]\nsubscription = \"codex\"\nmodel = \"gpt-6-sol\"\neffort = \"high\"\n";
        std::fs::write(Path::new(&home).join("agents.toml"), global).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // A repo file can't switch the provider back (or anywhere).
        std::fs::create_dir(root.join(".pons")).unwrap();
        std::fs::write(
            root.join(".pons/agents.toml"),
            "[orchestrator]\nsubscription = \"claude\"\n",
        )
        .unwrap();
        let sent = send(root, &message(None, Some(""), Some(""))).unwrap();
        assert_eq!(sent.status.backend, ChatBackend::Codex);
        assert!(sent.status.model.is_none());
        assert!(sent.status.effort.is_none());
        // Preparing a Codex turn only writes its prompt; no child is spawned.
        let turn = start_turn(root, None, &|_| {}).unwrap().unwrap();
        assert_eq!(turn.model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(turn.effort.as_deref(), Some("high"));
    }

    #[test]
    fn ordinary_claude_messages_keep_the_same_session_and_choices() {
        crate::chat::tests::temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        update(root, |chat| {
            chat.state.session_id = Some("same".into());
            chat.state.session_started = true;
            chat.state.model = Some("sonnet".into());
            chat.state.effort = Some("max".into());
            Ok(())
        })
        .unwrap();
        let sent = send(root, &message(None, None, None)).unwrap();
        assert_eq!(sent.status.backend, ChatBackend::Claude);
        assert_eq!(sent.status.session_id.as_deref(), Some("same"));
        assert_eq!(sent.status.effort.as_deref(), Some("max"));
        assert!(!sent.status.ending);
    }
}
