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
    let _ = sender().send(event.to_string());
}

pub fn subscribe() -> broadcast::Receiver<String> {
    sender().subscribe()
}

/// Whether anyone is listening (an open `/v1/events` stream).
pub fn has_subscribers() -> bool {
    sender().receiver_count() > 0
}

/// While someone listens to `/v1/events`, poll the registered repos for
/// notifications (`pons_api::NotifyWatcher`, filtered by `pons notify`
/// settings) and emit each as `{"type": "notification", ...}`. With nobody
/// listening the watcher is reset, so a new listener never gets a backlog.
pub async fn watch_notifications(interval: std::time::Duration) {
    let mut watcher = pons_api::NotifyWatcher::new();
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if !has_subscribers() {
            watcher.reset();
            continue;
        }
        for notification in watcher.poll().await {
            let mut event = serde_json::to_value(&notification).unwrap_or_default();
            event["type"] = "notification".into();
            emit(event);
        }
    }
}
