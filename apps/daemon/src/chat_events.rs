//! Pons events wake the main chat (#65): the notification watcher hands each
//! poll's notifications here; they're filtered per repo
//! (`pons_api::chat::events::select`: the chat's switches, nothing the chat
//! caused itself), collected for a short window so a burst becomes one turn,
//! then sent to the chat as one `event` message and a runner is started.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pons_api::chat::events;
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
    pub fn add(&mut self, repos: &[PathBuf], all: &[Notification], window_start: i64) {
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
        self.pending.values().map(|b| b.since + self.window).min()
    }

    /// Send every batch that's due to its chat.
    pub fn flush_due(&mut self, daemon: &Daemon) {
        let now = Instant::now();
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
