//! Pons events wake the main chat (#65): the notification watcher hands each
//! poll's notifications here; they're filtered per repo
//! (`pons_api::chat::events::select`: the chat's switches, nothing the chat
//! caused itself), collected for a short window so a burst becomes one turn,
//! then sent to the chat as one `event` message and a runner is started.
//!
//! The general chat (L112) gets nothing from repos by default. While it
//! watches some, their notable notifications, and the ponsd events where
//! their chats or agents ask the owner something or a queued exit ends
//! ([`observe`]), go into one batch for it; so does a repo chat's answer to
//! a message the general chat sent.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pons_api::chat::events;
use pons_api::chat::general::{self, WatchEvent};
use pons_core::notify::Notification;

use crate::{Daemon, log};

/// How long events are collected before they wake the chat.
/// `$PONS_CHAT_EVENT_BATCH_MS` overrides.
const BATCH: Duration = Duration::from_secs(5);

struct Batch {
    /// When the first event came in.
    since: Instant,
    /// Each event with the start of the poll window that saw it.
    events: Vec<(Notification, i64)>,
}

pub struct Batcher {
    window: Duration,
    pending: HashMap<PathBuf, Batch>,
    /// The general chat's batch: when it started, and its events.
    general: Option<(Instant, Vec<WatchEvent>)>,
}

/// Watch events seen in `/v1/events` since the watcher last looked.
static OBSERVED: Mutex<Vec<WatchEvent>> = Mutex::new(Vec::new());

/// Look at a daemon event for the general chat (a watched repo's approval
/// request or exit, a repo chat answering it).
pub fn observe(event: &serde_json::Value) {
    if !matches!(event["type"].as_str(), Some("chat" | "exit")) {
        return;
    }
    if let Some(e) = general::daemon_event(event) {
        OBSERVED.lock().expect("observed events poisoned").push(e);
    }
}

/// An event from another machine for the general chat (L117: a project it
/// watches there, or an answer to its message), from [`crate::elsewhere`].
pub fn observe_elsewhere(event: WatchEvent) {
    OBSERVED
        .lock()
        .expect("observed events poisoned")
        .push(event);
}

/// Whether the general chat wants anything (a watch, or an answer it's
/// waiting for).
pub fn general_wants() -> bool {
    !general::watches().is_empty()
        || !OBSERVED
            .lock()
            .expect("observed events poisoned")
            .is_empty()
}

impl Batcher {
    pub fn from_env() -> Self {
        let window = std::env::var("PONS_CHAT_EVENT_BATCH_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(BATCH);
        Self {
            window,
            pending: HashMap::new(),
            general: None,
        }
    }

    /// Registered repos whose chat wants events.
    pub fn wanted_repos() -> Vec<PathBuf> {
        pons_api::registered_repos()
            .unwrap_or_default()
            .into_iter()
            .map(|r| PathBuf::from(r.path))
            .filter(|root| events::wanted(root))
            .collect()
    }

    /// Take one poll's notifications. `window_start` is when the previous
    /// poll started (unix ms).
    /// Take the watch events [`observe`] collected.
    pub fn take_observed(&mut self) {
        let taken = std::mem::take(&mut *OBSERVED.lock().expect("observed events poisoned"));
        self.add_general(taken);
    }

    fn add_general(&mut self, events: Vec<WatchEvent>) {
        if events.is_empty() {
            return;
        }
        self.general
            .get_or_insert_with(|| (Instant::now(), Vec::new()))
            .1
            .extend(events);
    }

    pub fn add(&mut self, repos: &[PathBuf], all: &[Notification], window_start: i64) {
        self.add_general(all.iter().filter_map(general::notification_event).collect());
        for root in repos {
            // A finishing or pausing exit (#129) lands, tests and pushes on
            // its own and then gives the chat one wrap-up turn; what it
            // causes mustn't wake the chat as events too.
            if pons_api::exit::suppresses_events(root) {
                continue;
            }
            let mine: Vec<Notification> = all
                .iter()
                .filter(|n| Path::new(&n.repo) == root)
                .cloned()
                .collect();
            let selected = events::select(root, mine, window_start);
            if selected.is_empty() {
                continue;
            }
            self.pending
                .entry(root.clone())
                .or_insert_with(|| Batch {
                    since: Instant::now(),
                    events: Vec::new(),
                })
                .events
                .extend(selected.into_iter().map(|n| (n, window_start)));
        }
    }

    /// When the oldest batch is due.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending
            .values()
            .map(|b| b.since + self.window)
            .chain(self.general.as_ref().map(|(since, _)| *since + self.window))
            .min()
    }

    /// Send every batch that's due to its chat.
    pub fn flush_due(&mut self, daemon: &Daemon) {
        let now = Instant::now();
        if self
            .general
            .as_ref()
            .is_some_and(|(since, _)| *since + self.window <= now)
            && let Some((_, batch)) = self.general.take()
        {
            match general::deliver(&batch) {
                Ok(Some((root, sent))) => {
                    log(&format!(
                        "chat: {} watch event(s) woke the general chat (message {})",
                        batch.len(),
                        sent.id
                    ));
                    daemon.ensure_chat_runner(&tokio::runtime::Handle::current(), &root);
                }
                Ok(None) => {}
                Err(e) => log(&format!("chat: watch events for the general chat: {e}")),
            }
        }
        let due: Vec<PathBuf> = self
            .pending
            .iter()
            .filter(|(_, b)| b.since + self.window <= now)
            .map(|(root, _)| root.clone())
            .collect();
        for root in due {
            let Some(batch) = self.pending.remove(&root) else {
                continue;
            };
            // Look again: the chat's record of a tool call can land in its
            // transcript just after the poll that saw the call's effect.
            let events: Vec<Notification> = batch
                .events
                .into_iter()
                .filter(|(n, window)| {
                    !events::caused_by_chat(&root, window - events::ATTRIBUTION_SLACK_MS, n)
                })
                .map(|(n, _)| n)
                .collect();
            if events.is_empty() {
                continue;
            }
            match events::deliver(&root, &events) {
                Ok(Some(sent)) => {
                    log(&format!(
                        "chat: {} event(s) woke {} (message {})",
                        events.len(),
                        root.display(),
                        sent.id
                    ));
                    daemon.ensure_chat_runner(&tokio::runtime::Handle::current(), &root);
                }
                Ok(None) => {}
                Err(e) => log(&format!("chat: events for {}: {e}", root.display())),
            }
        }
    }
}
