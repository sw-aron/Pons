//! A process-wide event feed: what the daemon did, for `GET /v1/events`.
//!
//! Events are JSON objects with a `type` (`request`, `snapshot`) and a `ts`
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
