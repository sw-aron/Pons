//! Your machines (L117): the owner's other computers, in the app. The list
//! comes from what ponsd last found (`pons_api::machines`); requests and
//! events go straight to the other machine's ponsd.
//!
//! - `pons://machines-changed` (no payload): the list is different, or a
//!   machine's events were interrupted, so what's shown may be out of date.
//! - `pons://machine-event` `{machine, event}`: one of a machine's
//!   `/v1/events`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Runtime};

use crate::{Reply, blocking, json as to_json};

/// How often to look whether the list changed.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// Between tries at a machine's events.
const MAX_WAIT: Duration = Duration::from_secs(60);

#[tauri::command]
pub async fn machines() -> Reply {
    blocking(pons_api::machines::list).await
}

/// Any repo request, as `pons` but on another machine. `repo` is a path
/// there.
#[tauri::command]
pub async fn machine_pons(machine: String, repo: String, request: Value) -> Reply {
    pons_api::machines::rpc(&machine, &repo, &request).await
}

/// One of another machine's `/v1/op/<name>` helpers.
#[tauri::command]
pub async fn machine_op(machine: String, name: String, args: Value) -> Reply {
    pons_api::machines::op(&machine, &name, &args).await
}

/// Let a machine back in that was removed here. Only sent on a person's
/// click, after a confirmation.
#[tauri::command(rename_all = "snake_case")]
pub async fn machine_allow(machine: String, confirm_human: bool) -> Reply {
    if !confirm_human {
        return Err("letting a machine in needs confirm_human, set on a person's click".into());
    }
    to_json(pons_api::machines::allow(&machine)?)
}

/// Have the one General chat live on a machine. Only sent on a person's
/// click, after a confirmation.
#[tauri::command(rename_all = "snake_case")]
pub async fn machine_general(machine: String, confirm_human: bool) -> Reply {
    if !confirm_human {
        return Err("moving General needs confirm_human, set on a person's click".into());
    }
    blocking(move || pons_api::machines::general::choose(&machine)).await
}

/// Watch the list and follow every connected machine's events. Call once
/// from `setup`.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let following: Arc<Mutex<HashSet<String>>> = Arc::default();
        let mut shown: Option<String> = None;
        loop {
            let found = tauri::async_runtime::spawn_blocking(|| {
                (
                    pons_api::machines::list_version(),
                    pons_api::machines::connected(),
                )
            })
            .await;
            if let Ok((version, connected)) = found {
                if shown.as_ref().is_some_and(|s| *s != version) {
                    let _ = app.emit("pons://machines-changed", ());
                }
                shown = Some(version);
                for machine in connected {
                    let new = following
                        .lock()
                        .expect("following poisoned")
                        .insert(machine.clone());
                    if new {
                        let (app, following) = (app.clone(), following.clone());
                        tauri::async_runtime::spawn(async move {
                            follow(&app, &machine).await;
                            following
                                .lock()
                                .expect("following poisoned")
                                .remove(&machine);
                        });
                    }
                }
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    });
}

/// Follow a machine's events for as long as it's connected.
async fn follow<R: Runtime>(app: &AppHandle<R>, machine: &str) {
    let mut wait = Duration::from_secs(1);
    let mut again = false;
    loop {
        let opened = AtomicBool::new(false);
        let result = pons_api::machines::follow_events(
            machine,
            || {
                opened.store(true, Ordering::Relaxed);
                // Events may have been missed in between.
                if again {
                    let _ = app.emit("pons://machines-changed", ());
                }
            },
            |event| {
                let payload = json!({ "machine": machine, "event": event });
                let _ = app.emit("pons://machine-event", payload);
            },
        )
        .await;
        if let Err(e) = result {
            eprintln!("pons: following events: {e}");
        }
        if opened.into_inner() {
            wait = Duration::from_secs(1);
            again = true;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(MAX_WAIT);
        if !pons_api::machines::connected().iter().any(|m| m == machine) {
            return;
        }
    }
}
