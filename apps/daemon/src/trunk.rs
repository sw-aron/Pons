//! Red trunk (#166): after `pons publish` merges, the repo's trunk is
//! watched (`pons_core::trunk`). Every minute, each watched repo gets one
//! `pons_api::trunk_check` (GitHub's checks on the remote trunk's tip). When
//! trunk goes red the check puts the alert in the inbox, where the
//! notification watchers find it, and sends it to every paired device;
//! this also emits a `trunk` event on `/v1/events` straight away.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::{events, log};

/// How often watched trunks are checked. `$PONS_TRUNK_INTERVAL_MS` overrides.
const INTERVAL: Duration = Duration::from_secs(60);

pub async fn watch() {
    let every = std::env::var("PONS_TRUNK_INTERVAL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(INTERVAL);
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let roots =
            tokio::task::spawn_blocking(|| pons_core::trunk::watched(pons_core::trunk::now()))
                .await
                .unwrap_or_default();
        for root in roots {
            let root = PathBuf::from(root);
            match pons_api::trunk_check(&root).await {
                Ok(status) if status.new_alert => {
                    let alert = status.state.alert.clone();
                    let told: Vec<String> = status
                        .sent
                        .iter()
                        .map(|s| {
                            if s.ok {
                                s.device.clone()
                            } else {
                                format!(
                                    "{} (failed: {})",
                                    s.device,
                                    s.error.as_deref().unwrap_or("")
                                )
                            }
                        })
                        .collect();
                    log(&format!(
                        "trunk: {} is red ({}); told {}",
                        root.display(),
                        status.state.failed_checks.join(", "),
                        if told.is_empty() {
                            "no paired devices".to_owned()
                        } else {
                            told.join(", ")
                        }
                    ));
                    events::emit(json!({ "type": "trunk", "repo": status.repo, "alert": alert }));
                }
                Ok(_) => {}
                Err(e) => log(&format!("trunk: checking {}: {e}", root.display())),
            }
        }
    }
}
