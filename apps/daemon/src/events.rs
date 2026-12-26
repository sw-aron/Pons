//! A process-wide event feed: what the daemon did, for `GET /v1/events`.
//!
//! Events are JSON objects with a `type` (`request`, `snapshot`, `chat`,
//! `notification`) and a `ts`
//! (unix seconds). Nobody listening is the normal case, so sending never
//! blocks or fails.

use std::sync::OnceLock;

use serde_json::Value;
use tokio::sync::broadcast;

static EVENTS: OnceLock<broadcast::Sender<String>> = OnceLock::new();

fn sender() -> &'static broadcast::Sender<String> {
    EVENTS.get_or_init(|| broadcast::channel(256).0)
}

pub fn emit(mut event: Value) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    event["ts"] = ts.into();
    crate::push::observe(&event);
    crate::chat_events::observe(&event);
    let _ = sender().send(event.to_string());
}

pub fn subscribe() -> broadcast::Receiver<String> {
    sender().subscribe()
}

/// Whether anyone is listening (an open `/v1/events` stream).
pub fn has_subscribers() -> bool {
    sender().receiver_count() > 0
}

/// While someone listens to `/v1/events`, a phone wants pushes
/// ([`crate::push`]), or a repo's main chat wants Pons events, poll the registered repos for notifications
/// (`pons_api::NotifyWatcher`). Listeners get each one `pons notify` lets
/// through as `{"type": "notification", ...}`; chats get theirs through
/// [`crate::chat_events`]. With nobody interested the watcher is reset, so a
/// new listener never gets a backlog.
pub async fn watch_notifications(interval: std::time::Duration, daemon: crate::Daemon) {
    let mut watcher = pons_api::NotifyWatcher::new();
    let mut chats = crate::chat_events::Batcher::from_env();
    // When the previous poll started (unix ms), for attributing events to
    // the chat; `None` after a reset (the next poll only records).
    let mut prev_start: Option<i64> = None;
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let deadline = chats.deadline();
        tokio::select! {
            _ = tick.tick() => {}
            _ = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => {
                chats.flush_due(&daemon);
                continue;
            }
        }
        chats.take_observed();
        let listening = has_subscribers();
        let pushing = crate::push::has_devices();
        let chat_repos = crate::chat_events::Batcher::wanted_repos();
        let general = crate::chat_events::general_wants();
        if !listening && !pushing && chat_repos.is_empty() && !general {
            chats.flush_due(&daemon);
            watcher.reset();
            prev_start = None;
            continue;
        }
        // Failure alerts (#244) from the running agents of repos whose
        // chat wants events.
        chats.follow_agents(&chat_repos);
        let started = now_ms();
        let all: Vec<_> = watcher
            .poll_all()
            .await
            .into_iter()
            // The file-only watcher owns completion delivery, including OS
            // notifications and General. Never emit a second, late copy here.
            .filter(|n| n.kind != pons_core::notify::NotifyKind::AgentFinished)
            .collect();
        if listening {
            let shown = match pons_core::notify::read_settings() {
                Ok(settings) => settings.filter(all.clone()),
                Err(_) => all.clone(),
            };
            for notification in shown {
                let mut event = serde_json::to_value(&notification).unwrap_or_default();
                event["type"] = "notification".into();
                emit(event);
            }
        }
        if pushing {
            // `push::notify` applies the same switches.
            for notification in &all {
                crate::push::notify(notification.clone());
            }
        }
        if let Some(window) = prev_start {
            chats.add(&chat_repos, &all, window);
        }
        prev_start = Some(started);
        chats.flush_due(&daemon);
    }
}

/// Agent exits must be observed and delivered independently of repository
/// actors, failure-log ingestion, and the full notification poll. Idle chats
/// count as interested too. File reads run off the async executor.
pub async fn watch_agent_notifications(interval: std::time::Duration, daemon: crate::Daemon) {
    let mut watcher = pons_api::AgentNotifyWatcher::default();
    let mut returns = pons_api::chat::threads::ReturnScheduler::default();
    let mut chats = tokio::task::spawn_blocking(crate::chat_events::Batcher::for_agents)
        .await
        .expect("worker batch recovery panicked");
    let mut previous = now_ms();
    let mut tick = tokio::time::interval(interval.min(std::time::Duration::from_secs(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let deadline = chats.deadline();
        let poll = tokio::select! {
            _ = tick.tick() => true,
            _ = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => false,
        };
        let daemon = daemon.clone();
        (watcher, chats, previous, returns) = tokio::task::spawn_blocking(move || {
            let started = if poll { now_ms() } else { previous };
            if poll {
                returns.poll();
                let listening = has_subscribers();
                let pushing = crate::push::has_devices();
                let repos = crate::chat_events::Batcher::wanted_repos();
                let general = crate::chat_events::general_wants();
                if !listening && !pushing && repos.is_empty() && !general {
                    watcher.reset();
                } else {
                    let all = watcher.poll();
                    if listening {
                        let shown = pons_core::notify::read_settings()
                            .map(|settings| settings.filter(all.clone()))
                            .unwrap_or_else(|_| all.clone());
                        for notification in shown {
                            let mut event = serde_json::to_value(&notification).unwrap_or_default();
                            event["type"] = "notification".into();
                            emit(event);
                        }
                    }
                    if pushing {
                        for notification in &all {
                            crate::push::notify(notification.clone());
                        }
                    }
                    chats.add(&repos, &all, previous);
                }
                chats.reconcile_workers(&watcher, &repos, started);
            }
            chats.flush_due(&daemon);
            (watcher, chats, started, returns)
        })
        .await
        .expect("agent notification watcher panicked");
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Heartbeats are status events, never periodic chat messages. Keep this
/// independent of notification subscribers: the waiting chat may be closed
/// in every client and must still hear a stall once.
pub async fn watch_progress(daemon: crate::Daemon) {
    // Chats that showed progress last tick: one more status event after
    // their work ends clears the line; idle chats get no periodic events.
    let mut shown = std::collections::BTreeSet::<std::path::PathBuf>::new();
    loop {
        let refresh = pons_api::progress::settings().refresh_secs;
        let runtime = tokio::runtime::Handle::current();
        let daemon = daemon.clone();
        let before = std::mem::take(&mut shown);
        shown = tokio::task::spawn_blocking(move || {
            let mut now_shown = std::collections::BTreeSet::new();
            let mut roots: Vec<std::path::PathBuf> = pons_api::registered_repos()
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.path.into())
                .collect();
            roots.push(pons_api::chat::general::dir());
            for root in roots {
                let root = pons_platform::paths::canonicalize(&root).unwrap_or(root);
                if !pons_api::chat::chat_dir(&root).join("chat.json").exists() {
                    continue;
                }
                let polled = pons_api::progress::poll(&root).unwrap_or_else(|e| {
                    crate::log(&format!("progress for {}: {e}", root.display()));
                    Default::default()
                });
                let changed = !polled.entries.is_empty();
                for entry in polled.entries {
                    emit(serde_json::json!({ "type": "chat", "event": "entry", "repo": root, "entry": entry }));
                }
                if polled.wake {
                    daemon.ensure_chat_runner(&runtime, &root);
                }
                // Idle chats (the common case) cost one cheap check and no event.
                if polled.pending || changed || before.contains(&root) {
                    emit(serde_json::json!({
                        "type": "chat", "event": "status", "repo": root,
                        "status": pons_api::chat::status(&root),
                    }));
                }
                if polled.pending {
                    now_shown.insert(root);
                }
            }
            now_shown
        })
        .await
        .unwrap_or_default();
        tokio::time::sleep(std::time::Duration::from_secs(u64::from(refresh))).await;
    }
}
