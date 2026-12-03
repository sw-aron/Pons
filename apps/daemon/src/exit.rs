//! Queued exits (#129): every few seconds, each registered repo with an
//! active exit gets one step of `pons_api::exit::advance` (on its own task,
//! one at a time per repo: landing runs checks and deploying runs a
//! command, which take a while). Changes go out as `exit` events on
//! `/v1/events`; a wrap-up message queued in the main chat gets a runner.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{Daemon, events, log};

/// How often active exits are looked at. `$PONS_EXIT_INTERVAL_MS` overrides.
const INTERVAL: Duration = Duration::from_secs(3);

pub async fn watch(daemon: Daemon) {
    let every = std::env::var("PONS_EXIT_INTERVAL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(INTERVAL);
    let busy: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let repos = tokio::task::spawn_blocking(pons_api::exit::active_repos)
            .await
            .unwrap_or_default();
        for root in repos {
            if !busy
                .lock()
                .expect("exit registry poisoned")
                .insert(root.clone())
            {
                continue;
            }
            let busy = busy.clone();
            let daemon = daemon.clone();
            tokio::spawn(async move {
                if let Err(e) = pons_api::exit::advance(&root, &events::emit).await {
                    log(&format!("exit: {}: {e}", root.display()));
                }
                // The wrap-up message, if one was just queued.
                daemon.ensure_chat_runner(&tokio::runtime::Handle::current(), &root);
                busy.lock().expect("exit registry poisoned").remove(&root);
            });
        }
    }
}
