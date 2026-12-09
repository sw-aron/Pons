//! General directs projects on the owner's other machines (L117, release B
//! part 2), from the machine it lives on.
//!
//! - [`intercept`]: on this daemon's socket, and only there, General's
//!   requests about another machine's project (its machines' overview, a
//!   message to a project's chat, a read of that chat) are sent from here,
//!   through `pons_api::machines`, with its checks. `/v1/rpc` refuses them
//!   (`remote.rs`), so nothing on another machine can reach a third through
//!   this one.
//! - [`follow`]: while General watches a project elsewhere or waits for an
//!   answer from one, that machine's `/v1/events` is followed. Its watched
//!   projects' events join General's batch like this machine's
//!   (`crate::chat_events`); answers are read from the project's log, on a
//!   turn ending there, on reconnecting, and every 15 s in case an event was
//!   missed.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pons_api::chat::general;
use pons_api::machines::{self, elsewhere};
use pons_api::{Envelope, Request};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{Daemon, log};

/// How often what to follow is looked at again (`$PONS_GENERAL_FOLLOW_MS`).
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How often answers are looked for anyway.
const CHECK_EVERY: Duration = Duration::from_secs(15);
const MAX_WAIT: Duration = Duration::from_secs(30);

/// A request on the socket that reaches another machine for General, sent
/// from here. None: it isn't one; it goes the usual way.
pub async fn intercept(daemon: &Daemon, envelope: &Envelope) -> Option<Result<Value, String>> {
    let request = &envelope.request;
    let sends = match request {
        Request::GeneralMachines | Request::GeneralRemote { .. } => true,
        Request::GeneralSend { repo, .. } => elsewhere::is_reference(repo),
        _ => false,
    };
    if !sends {
        return None;
    }
    let root = match pons_api::general_chat_root(&envelope.repo, request) {
        Ok(Some(root)) => root,
        Ok(None) => {
            return Some(Err(
                "that's the general chat's: ask it (repo \"@general\")".into()
            ));
        }
        Err(e) => return Some(Err(e)),
    };
    Some(match request {
        Request::GeneralMachines => elsewhere::overview().await.and_then(to_json),
        Request::GeneralRemote { repo, request } => read(repo, request).await,
        Request::GeneralSend { repo, text, from } => {
            send(daemon, &root, repo, text, from.as_deref()).await
        }
        _ => return None,
    })
}

fn to_json<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

async fn read(reference: &str, request: &Value) -> Result<Value, String> {
    let e = blocking_target(reference).await?;
    elsewhere::read(&e, request).await
}

async fn blocking_target(reference: &str) -> Result<elsewhere::Elsewhere, String> {
    let reference = reference.to_owned();
    tokio::task::spawn_blocking(move || elsewhere::reachable_target(&reference))
        .await
        .map_err(|e| e.to_string())?
}

async fn send(
    daemon: &Daemon,
    root: &Path,
    repo: &str,
    text: &str,
    from: Option<&str>,
) -> Result<Value, String> {
    let (from, message) = general::message(from, text)?;
    // The session that sends it, before anything waits on another machine:
    // its answer is this session's, not a later one's (L112).
    let session = {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || general::session(&root))
            .await
            .map_err(|e| e.to_string())??
    };
    let resolved = {
        let repo = repo.to_owned();
        tokio::task::spawn_blocking(move || elsewhere::resolve(&repo))
            .await
            .map_err(|e| e.to_string())??
    };
    let e = match resolved {
        // This machine's own, named the long way.
        elsewhere::Target::Here(path) => {
            let request = Request::GeneralSend {
                repo: path,
                text: text.to_owned(),
                from: Some(from),
            };
            return daemon.chat(root.to_owned(), request).await;
        }
        elsewhere::Target::Elsewhere(e) => e,
    };
    // Away, kept out or too old says so first; then the owner's say, before
    // anything is sent.
    elsewhere::reachable(&e)?;
    let grant = {
        let (root, target, text, from) = (
            root.to_owned(),
            e.watched_repo(),
            text.to_owned(),
            from.clone(),
        );
        tokio::task::spawn_blocking(move || general::authorize(&root, &target, &text, &from))
            .await
            .map_err(|e| e.to_string())??
    };
    let sent = match elsewhere::send_message(&e, &message, &from).await {
        Ok(sent) => sent,
        Err(why) => {
            let root = root.to_owned();
            let _ = tokio::task::spawn_blocking(move || general::release(&root, grant)).await;
            return Err(why);
        }
    };
    log(&format!(
        "general: message {} to {} on {}",
        sent.id, e.name, e.machine_name
    ));
    let root = root.to_owned();
    let target = e.watched_repo();
    let recorded = tokio::task::spawn_blocking(move || {
        let now = general::session(&root)?;
        if now != session {
            log(&format!(
                "general: message {} to {} was sent by an earlier session; its answer isn't awaited",
                sent.id, target.name
            ));
        }
        general::record_sent(&root, target, sent, session)
    })
    .await
    .map_err(|e| e.to_string())??;
    to_json(recorded)
}

/// What a followed machine said.
enum Heard {
    /// Its events are followed (again).
    Open(String),
    Event(String, Value),
}

/// Follow the machines General wants to hear from, for as long as it does.
pub async fn follow() {
    let look_every = std::env::var("PONS_GENERAL_FOLLOW_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(LOOK_EVERY);
    let (tx, mut rx) = mpsc::unbounded_channel::<Heard>();
    tokio::spawn(async move {
        while let Some(heard) = rx.recv().await {
            hear(heard).await;
        }
    });
    let mut following: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut checked: Option<Instant> = None;
    loop {
        let wanted = tokio::task::spawn_blocking(elsewhere::wanted)
            .await
            .unwrap_or_default();
        following.retain(|machine, task| {
            let keep = wanted.contains(machine) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for machine in wanted {
            following
                .entry(machine.clone())
                .or_insert_with(|| tokio::spawn(follow_one(machine, tx.clone())));
        }
        if !following.is_empty() && checked.is_none_or(|at| at.elapsed() >= CHECK_EVERY) {
            checked = Some(Instant::now());
            tokio::spawn(check_replies(None));
        }
        tokio::time::sleep(look_every).await;
    }
}

async fn follow_one(machine: String, tx: mpsc::UnboundedSender<Heard>) {
    let mut wait = Duration::from_secs(1);
    let mut said: Option<String> = None;
    loop {
        let opened = Arc::new(AtomicBool::new(false));
        let ended = machines::follow_events(
            &machine,
            {
                let (opened, tx, machine) = (opened.clone(), tx.clone(), machine.clone());
                move || {
                    opened.store(true, Ordering::Relaxed);
                    let _ = tx.send(Heard::Open(machine.clone()));
                }
            },
            {
                let (tx, machine) = (tx.clone(), machine.clone());
                move |event| {
                    let _ = tx.send(Heard::Event(machine.clone(), event));
                }
            },
        )
        .await;
        if opened.load(Ordering::Relaxed) {
            wait = Duration::from_secs(1);
        }
        let why = ended.err().unwrap_or_else(|| "the connection ended".into());
        if said.as_deref() != Some(why.as_str()) {
            log(&format!("general: following {machine} for General: {why}"));
            said = Some(why);
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(MAX_WAIT);
    }
}

async fn hear(heard: Heard) {
    match heard {
        Heard::Open(machine) => {
            tokio::spawn(check_replies(Some(machine)));
        }
        Heard::Event(machine, event) => {
            let turn_ended = event["type"] == "chat"
                && event["event"] == "entry"
                && event["entry"]["kind"] == "turn_end";
            if turn_ended {
                tokio::spawn(check_replies(Some(machine)));
                return;
            }
            let found =
                tokio::task::spawn_blocking(move || general::machine_event(&machine, &event)).await;
            if let Ok(Some(e)) = found {
                crate::chat_events::observe_elsewhere(e);
            }
        }
    }
}

/// Look for answers to General's messages on `machine` (or every machine).
async fn check_replies(machine: Option<String>) {
    let awaiting =
        tokio::task::spawn_blocking(move || general::awaiting_elsewhere(machine.as_deref()))
            .await
            .unwrap_or_default();
    for (reference, id) in awaiting {
        // Not answering is the usual case while a machine is away; the
        // follower says so.
        if let Ok(Some(e)) = elsewhere::check_reply(&reference, id).await {
            crate::chat_events::observe_elsewhere(e);
        }
    }
}
