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
        let all = watcher.poll_all().await;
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

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
