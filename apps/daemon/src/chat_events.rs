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
//!
//! Failure alerts (#244, `pons_api::chat::failures`): a command failing
//! inside a watched project's main chat turn ([`observe`] sees its entries)
//! goes into the general chat's batch; one failing in a running lane agent
//! ([`Batcher::follow_agents`], each poll) goes into its project chat's
//! batch beside that repo's notifications. Both are rate-limited per
//! receiving watcher (one budget for all the chats it watches); trailing
//! alerts for held-back failures go out on later polls.

mod completions;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pons_api::chat::events;
use pons_api::chat::failures::{self, Alerts, Delivery};
use pons_api::chat::general::{self, WatchEvent};
use pons_core::notify::Notification;

use crate::{Daemon, log};

/// How long events are collected before they wake the chat.
/// `$PONS_CHAT_EVENT_BATCH_MS` overrides.
const BATCH: Duration = Duration::from_secs(5);

struct Batch {
    /// Retain the previous active identities until this batch is durable
    /// or delivered, even when saving the pending file fails.
    unsaved: bool,
    /// When the first event came in.
    since: Instant,
    /// Each event with the start of the poll window that saw it.
    events: Vec<(Notification, i64)>,
    /// Failure alerts from the repo's agents, as lines.
    alerts: Vec<String>,
}

impl Batch {
    fn new() -> Self {
        Self {
            unsaved: false,
            since: Instant::now(),
            events: Vec::new(),
            alerts: Vec::new(),
        }
    }
}

pub struct Batcher {
    worker_batches: bool,
    offline: HashMap<PathBuf, completions::Active>,
    tracked: HashMap<PathBuf, Vec<String>>,
    window: Duration,
    pending: HashMap<PathBuf, Batch>,
    /// The general chat's batch: when it started, and its events.
    general: Option<(Instant, Vec<WatchEvent>)>,
    /// Failure alerts from running lane agents (#244).
    agents: Alerts,
}

/// Watch events seen in `/v1/events` since the watcher last looked.
static OBSERVED: Mutex<Vec<WatchEvent>> = Mutex::new(Vec::new());

/// Failure alerts from main chats' turns (#244), fed by [`observe`]. Agents
/// have their own ([`Batcher::follow_agents`]): the sources never overlap,
/// and following agents reads logs that this lock shouldn't wait on.
static MAIN_FAILURES: Mutex<Option<Alerts>> = Mutex::new(None);

fn main_failures<T>(f: impl FnOnce(&mut Alerts) -> T) -> T {
    let mut alerts = MAIN_FAILURES.lock().expect("failure alerts poisoned");
    f(alerts.get_or_insert_with(|| Alerts::new(now_ms())))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Look at a daemon event for the general chat (a watched repo's approval
/// request or exit, a repo chat answering it, a command failing in its
/// turn).
pub fn observe(event: &serde_json::Value) {
    if !matches!(event["type"].as_str(), Some("chat" | "exit")) {
        return;
    }
    if let Some(Delivery::General(e)) = main_failures(|a| a.observe_event(event, now_ms())) {
        OBSERVED.lock().expect("observed events poisoned").push(e);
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
            worker_batches: false,
            offline: HashMap::new(),
            tracked: HashMap::new(),
            window,
            pending: HashMap::new(),
            general: None,
            agents: Alerts::new(now_ms()),
        }
    }

    /// Completions have their own bounded batch so a slow repository poll
    /// cannot hold either detection or delivery hostage (L162).
    pub fn for_agents() -> Self {
        let mut batcher = Self::from_env();
        batcher.window = batcher.window.min(Duration::from_secs(1));
        batcher.worker_batches = true;
        // Rebuild only the local project batches. Never replay to General,
        // OS notifications, push devices or event stream subscribers.
        match pons_api::registered_repos() {
            Ok(repos) => {
                for repo in repos {
                    let root = PathBuf::from(repo.path);
                    match completions::active(&root) {
                        Ok(Some(active)) => {
                            batcher.tracked.insert(root.clone(), active.ids.clone());
                            batcher.offline.insert(root.clone(), active);
                        }
                        Ok(None) => {}
                        Err(e) => log(&format!("chat: reading active worker identities: {e}")),
                    }
                    match completions::load(&root) {
                        Ok(events) if !events.is_empty() => {
                            if events::wanted(&root)
                                && !pons_api::exit::suppresses_events(&root)
                                && events::settings(&root)
                                    .wakes(pons_core::notify::NotifyKind::AgentFinished)
                            {
                                batcher.pending.insert(
                                    root,
                                    Batch {
                                        events,
                                        ..Batch::new()
                                    },
                                );
                            } else {
                                completions::clear(&root);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => log(&format!(
                            "chat: reading worker batch for {}: {e}",
                            root.display()
                        )),
                    }
                }
            }
            Err(e) => log(&format!("chat: recovering worker batches: {e}")),
        }
        batcher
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
    /// Take the watch events [`observe`] collected, and trailing failure
    /// alerts that are due.
    pub fn take_observed(&mut self) {
        let now = now_ms();
        let trailing = main_failures(|a| a.due(now));
        self.route(trailing);
        let due = self.agents.due(now);
        self.route(due);
        let taken = std::mem::take(&mut *OBSERVED.lock().expect("observed events poisoned"));
        self.add_general(taken);
    }

    /// Follow the running lane agents of `repos` (repos whose chat wants
    /// events) for failure alerts.
    pub fn follow_agents(&mut self, repos: &[PathBuf]) {
        if repos.is_empty() {
            return;
        }
        let found = self.agents.follow_agents(repos, now_ms());
        self.route(found);
    }

    fn route(&mut self, deliveries: Vec<Delivery>) {
        for d in deliveries {
            match d {
                Delivery::General(e) => self.add_general(vec![e]),
                Delivery::Project { root, text } => {
                    log(&format!(
                        "chat: a {} alert for {}",
                        failures::KIND,
                        root.display()
                    ));
                    self.pending
                        .entry(root)
                        .or_insert_with(Batch::new)
                        .alerts
                        .push(text);
                }
            }
        }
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
        self.add_projects(repos, all, window_start);
    }

    /// Run after the first baseline and each normal poll. Persist the
    /// selected batch before retiring its active identities. A crash between
    /// those writes is safe because delivery deduplicates by run.
    pub fn reconcile_workers(
        &mut self,
        watcher: &pons_api::AgentNotifyWatcher,
        repos: &[PathBuf],
        now: i64,
    ) {
        for (root, active) in std::mem::take(&mut self.offline) {
            if repos.contains(&root) {
                let results = watcher.offline_results(&root, &active.ids);
                self.add_projects(&[root], &results, active.window);
            }
        }
        let mut current = HashMap::new();
        for (repo, ids) in watcher.running_chats() {
            let root = PathBuf::from(repo);
            if repos.contains(&root)
                && !pons_api::exit::suppresses_events(&root)
                && events::settings(&root).wakes(pons_core::notify::NotifyKind::AgentFinished)
            {
                current.insert(root, ids.clone());
            }
        }
        for (root, ids) in &current {
            if self.pending.get(root).is_some_and(|b| b.unsaved) {
                continue;
            }
            if self.tracked.get(root) != Some(ids) {
                match completions::track(root, ids, now) {
                    Ok(()) => {
                        self.tracked.insert(root.clone(), ids.clone());
                    }
                    Err(e) => log(&format!("chat: saving active worker identities: {e}")),
                }
            }
        }
        self.tracked.retain(|root, _| {
            if current.contains_key(root) || self.pending.get(root).is_some_and(|b| b.unsaved) {
                return true;
            }
            if let Err(e) = completions::track(root, &[], now) {
                log(&format!("chat: clearing active worker identities: {e}"));
                return true;
            }
            false
        });
    }

    fn add_projects(&mut self, repos: &[PathBuf], all: &[Notification], window_start: i64) {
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
            let batch = self.pending.entry(root.clone()).or_insert_with(Batch::new);
            batch
                .events
                .extend(selected.into_iter().map(|n| (n, window_start)));
            batch.unsaved = false;
            if self.worker_batches
                && let Err(e) = completions::save(root, &batch.events)
            {
                batch.unsaved = true;
                log(&format!(
                    "chat: saving worker batch for {}: {e}",
                    root.display()
                ));
            }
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
            let Some(mut batch) = self.pending.remove(&root) else {
                continue;
            };
            if self.worker_batches && pons_api::exit::suppresses_events(&root) {
                completions::clear(&root);
                continue;
            }
            // Look again: the chat's record of a tool call can land in its
            // transcript just after the poll that saw the call's effect.
            let events: Vec<Notification> = batch
                .events
                .iter()
                .filter(|(n, window)| {
                    !events::caused_by_chat(&root, window - events::ATTRIBUTION_SLACK_MS, n)
                })
                .map(|(n, _)| n.clone())
                .collect();
            if events.is_empty() && batch.alerts.is_empty() {
                if self.worker_batches {
                    completions::clear(&root);
                }
                continue;
            }
            match events::deliver(&root, &events, &batch.alerts) {
                Ok(Some(sent)) => {
                    log(&format!(
                        "chat: {} event(s) woke {} (message {})",
                        events.len() + batch.alerts.len(),
                        root.display(),
                        sent.id
                    ));
                    daemon.ensure_chat_runner(&tokio::runtime::Handle::current(), &root);
                }
                Ok(None) => {}
                Err(e) => {
                    log(&format!("chat: events for {}: {e}", root.display()));
                    if self.worker_batches {
                        batch.since = Instant::now() + Duration::from_secs(5);
                        self.pending.insert(root, batch);
                    }
                    continue;
                }
            }
            if self.worker_batches {
                completions::clear(&root);
            }
        }
    }
}
