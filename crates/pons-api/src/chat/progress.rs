//! Local progress facts (L159). Reading progress never advances a queue,
//! snapshots a repo, starts an agent, or sends a message. Only `poll` delivers
//! transitions; its cursor and event are committed in the same chat update.
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use pons_core::agent_settings::{ProgressNotify, ProgressSettings};
use serde::{Deserialize, Serialize};

use super::{ChatEntry, ChatEntryKind, ChatState, chat_dir, now_ms, read_state};
use crate::agents::AgentRun;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ChatTurn,
    LaneAgent,
    AgentQueue,
    ProjectReply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Quiet,
    Stalled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// Unix milliseconds, like chat entries.
    pub at: i64,
    pub description: String,
}

/// The identity and facts of one pending item. All clocks are supplied by
/// the caller; `compute` has no I/O or wall-clock dependency.
#[derive(Debug, Clone)]
pub struct Pending {
    pub id: String,
    pub kind: Kind,
    pub what: String,
    pub started_at: i64,
    pub lane: Option<String>,
    pub step: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub id: String,
    pub kind: Kind,
    pub what: String,
    /// Unix milliseconds.
    pub started_at: i64,
    /// Seconds, clamped at zero if the clock moved backwards.
    pub elapsed: u64,
    pub last_activity_at: i64,
    pub last_activity: String,
    pub state: State,
    pub observed_at: i64,
    pub show_after_secs: u32,
    pub stalled_after_secs: u32,
    pub lane: Option<String>,
    pub step: Option<String>,
}

/// Compute one record from Pons facts only. A boundary belongs to the new
/// state: idle >= refresh is quiet; idle >= stalled_after is stalled.
pub fn compute(
    item: Pending,
    activity: &[Activity],
    settings: &ProgressSettings,
    now: i64,
) -> Progress {
    let latest = activity
        .iter()
        .filter(|a| a.at >= item.started_at)
        .max_by_key(|a| a.at);
    let at = latest.map_or(item.started_at, |a| a.at).min(now);
    let idle = now.saturating_sub(at).max(0) as u64;
    Progress {
        id: item.id,
        kind: item.kind,
        what: item.what,
        started_at: item.started_at,
        elapsed: (now.saturating_sub(item.started_at).max(0) / 1000) as u64,
        last_activity_at: at,
        last_activity: latest.map_or("started".into(), |a| a.description.clone()),
        state: if idle >= u64::from(settings.stalled_after_secs) * 1000 {
            State::Stalled
        } else if idle >= u64::from(settings.refresh_secs) * 1000 {
            State::Quiet
        } else {
            State::Active
        },
        observed_at: now,
        show_after_secs: settings.show_after_secs,
        stalled_after_secs: settings.stalled_after_secs,
        lane: item.lane,
        step: item.step,
    }
}

pub fn settings() -> ProgressSettings {
    pons_core::agent_settings::load(None)
        .map(|s| s.progress)
        .unwrap_or_default()
}

fn short(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

// Bounded reads, even for years-old chats and very large tool output. Never
// expose tool inputs/output, stderr or raw logs in a status line.
fn tail(dir: &Path) -> Vec<ChatEntry> {
    let Ok(mut f) = std::fs::File::open(dir.join("transcript.jsonl")) else {
        return vec![];
    };
    let start = f
        .metadata()
        .map(|m| m.len())
        .unwrap_or(0)
        .saturating_sub(256 * 1024);
    let mut bytes = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut bytes).is_err() {
        return vec![];
    }
    let text = String::from_utf8_lossy(&bytes);
    let text = if start > 0 {
        text.split_once('\n').map_or("", |(_, t)| t)
    } else {
        &text
    };
    text.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn activity(entries: &[ChatEntry], turn: Option<u64>) -> Vec<Activity> {
    entries
        .iter()
        .filter(|e| turn.is_none_or(|t| e.turn == Some(t)))
        .filter_map(|e| {
            let description = match &e.entry {
                ChatEntryKind::ToolCall { name, .. }
                | ChatEntryKind::ToolResult {
                    name: Some(name), ..
                } => short(name.strip_prefix("mcp__pons__").unwrap_or(name)),
                ChatEntryKind::Assistant { .. } => "assistant message".into(),
                ChatEntryKind::TurnStart { .. } => "turn started".into(),
                ChatEntryKind::TurnEnd { .. } => "turn finished".into(),
                // A progress notice must never reset its own inactivity clock.
                _ => return None,
            };
            Some(Activity {
                at: e.ts,
                description,
            })
        })
        .collect()
}

fn modified(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// One lane's current run and every queued step. No queue advancement.
pub(crate) fn for_run(run: &AgentRun, settings: &ProgressSettings, now: i64) -> Vec<Progress> {
    let queue = crate::agent_queue::read(&run.repo, &run.lane);
    if !run.running && queue.items.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut acts = activity(
        &tail(&crate::agent_chat::agent_chat_dir(
            Path::new(&run.repo),
            &run.lane,
        )),
        None,
    );
    if let Some(at) = modified(Path::new(&run.log)) {
        // Ingest timestamps are observation times, possibly after a daemon
        // restart. The log's own mtime bounds them by actual output activity.
        for a in &mut acts {
            a.at = a.at.min(at);
        }
        if acts.iter().all(|a| a.at < at) {
            acts.push(Activity {
                at,
                description: "agent log updated".into(),
            });
        }
    }
    if run.running {
        out.push(compute(
            Pending {
                id: format!("run:{}", run.id),
                kind: Kind::LaneAgent,
                what: format!(
                    "{} in lane {} · {}",
                    run.role.as_deref().unwrap_or("Worker"),
                    run.lane,
                    short(&run.task)
                ),
                started_at: run.started_at.saturating_mul(1000),
                lane: Some(run.lane.clone()),
                step: run.queue_id.clone(),
            },
            &acts,
            settings,
            now,
        ));
    }
    if let Some(pause) = &queue.paused {
        acts.push(Activity {
            at: pause.at,
            description: "agent queue paused".into(),
        });
    } else if let Some(ended) = run.ended_at {
        acts.push(Activity {
            at: ended.saturating_mul(1000),
            description: "previous step finished".into(),
        });
    }
    for (i, item) in queue.items.iter().enumerate() {
        let mut acts = acts.clone();
        acts.push(Activity {
            at: item.queued_at,
            description: "queued".into(),
        });
        out.push(compute(
            Pending {
                id: format!("queue:{}:{}:{}", run.lane, item.id, item.queued_at),
                kind: Kind::AgentQueue,
                what: format!(
                    "Queued {} in lane {} · position {} · {}",
                    item.role.as_deref().unwrap_or(&item.agent),
                    run.lane,
                    i + 1,
                    short(&item.task)
                ),
                started_at: item.queued_at,
                lane: Some(run.lane.clone()),
                step: Some(item.id.clone()),
            },
            &acts,
            settings,
            now,
        ));
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Awaited {
    pub id: u64,
    pub at: i64,
    pub what: String,
    #[serde(default)]
    pub activity: Option<Activity>,
    #[serde(default)]
    pub source_activity_at: Option<i64>,
}

/// Collect local facts. In particular, General follows the exact message
/// it sent, even while it waits in a project's queue. Watches with no work
/// pending are subscriptions, not progress items.
pub(super) fn collect(state: &ChatState, settings: &ProgressSettings, now: i64) -> Vec<Progress> {
    let root = Path::new(&state.repo);
    let mut out = Vec::new();
    if let Some(turn) = &state.running {
        let mut entries = tail(&chat_dir(root));
        entries.extend(state.unflushed.clone());
        out.push(compute(
            Pending {
                id: format!("turn:{}", turn.turn),
                kind: Kind::ChatTurn,
                what: format!("Chat turn · {}", short(&turn.task)),
                started_at: turn.started_at,
                lane: None,
                step: None,
            },
            &activity(&entries, Some(turn.turn)),
            settings,
            now,
        ));
    }
    if !super::general::is_general(root) {
        if let Ok(runs) = crate::agents::agent_list_facts(Some(root)) {
            for run in runs {
                out.extend(for_run(&run, settings, now));
            }
        }
        return out;
    }
    for (project, id) in &state.awaiting {
        let saved = state.progress_awaited.get(project).filter(|s| s.id == *id);
        let remote = crate::machines::elsewhere::is_reference(project);
        let target =
            (!remote).then(|| read_state(&chat_dir(Path::new(project)), Path::new(project)));
        let entries = if remote {
            vec![]
        } else {
            tail(&chat_dir(Path::new(project)))
        };
        let finished_turn = entries.iter().find_map(|e| match &e.entry {
            ChatEntryKind::TurnStart { messages, .. } | ChatEntryKind::TurnInput { messages }
                if messages.contains(id) =>
            {
                e.turn
            }
            _ => None,
        });
        if entries.iter().any(|e| match &e.entry {
            ChatEntryKind::MessageUnsent { id: dropped, .. } => dropped == id,
            ChatEntryKind::TurnEnd { .. } => finished_turn.is_some() && e.turn == finished_turn,
            _ => false,
        }) {
            continue;
        }
        let message = target
            .as_ref()
            .and_then(|s| s.queue.iter().find(|q| q.id == *id));
        let at = saved
            .map(|s| s.at)
            .or_else(|| message.map(|m| m.at))
            .or_else(|| entries.iter().find(|e| e.seq == *id).map(|e| e.ts))
            .unwrap_or(state.session_started_at);
        let mut acts: Vec<Activity> = saved.and_then(|s| s.activity.clone()).into_iter().collect();
        if let Some(turn) = target
            .as_ref()
            .and_then(|s| s.running.as_ref())
            .filter(|t| t.messages.contains(id))
        {
            acts.push(Activity {
                at: turn.started_at,
                description: "project turn started".into(),
            });
            acts.extend(activity(&entries, Some(turn.turn)));
        }
        let what = saved
            .map(|s| s.what.clone())
            .unwrap_or_else(|| format!("{} · message {}", project, id));
        out.push(compute(
            Pending {
                id: format!("reply:{}:{}:{}", state.session_number(), project, id),
                kind: Kind::ProjectReply,
                what,
                started_at: at,
                lane: None,
                step: None,
            },
            &acts,
            settings,
            now,
        ));
    }
    out
}

/// Reuse the reply watcher’s existing read on another machine. No extra
/// network request. Normalize that machine's timestamps by its host_now;
/// receiving the same log twice must never count as fresh activity.
pub(crate) fn remember_remote_reply(
    reference: &str,
    id: u64,
    log: &serde_json::Value,
) -> Result<(), String> {
    let root = pons_platform::paths::canonicalize(super::general::dir())
        .unwrap_or_else(|_| super::general::dir());
    let state = read_state(&chat_dir(&root), &root);
    if state.awaiting.get(reference) != Some(&id) {
        return Ok(());
    }
    let Some(host_now) = log["status"]["host_now"].as_i64() else {
        return Ok(());
    };
    let entries: Vec<ChatEntry> = log["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| serde_json::from_value(e.clone()).ok())
        .collect();
    let turn = entries.iter().find_map(|e| match &e.entry {
        ChatEntryKind::TurnStart { messages, .. } | ChatEntryKind::TurnInput { messages }
            if messages.contains(&id) =>
        {
            e.turn
        }
        _ => None,
    });
    let Some(turn) = turn else {
        return Ok(());
    };
    let Some(mut latest) = activity(&entries, Some(turn))
        .into_iter()
        .max_by_key(|a| a.at)
    else {
        return Ok(());
    };
    let source_at = latest.at;
    latest.at = now_ms().saturating_sub(host_now.saturating_sub(source_at).max(0));
    super::update(&root, |chat| {
        if chat.state.awaiting.get(reference) == Some(&id)
            && let Some(saved) = chat.state.progress_awaited.get_mut(reference)
            && saved.id == id
            && saved.source_activity_at.is_none_or(|at| at < source_at)
        {
            saved.source_activity_at = Some(source_at);
            saved.activity = Some(latest);
        }
        Ok(())
    })?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    state: State,
    #[serde(default)]
    last_activity_at: i64,
    /// Preserve the stalled state through quiet until actual activity returns.
    stalled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneStep {
    id: String,
    started_at: i64,
    step: Option<String>,
}

/// What one [`poll`] did.
#[derive(Debug, Default)]
pub struct Polled {
    /// An event was queued: the existing chat runner should wake.
    pub wake: bool,
    /// Entries written (notices, the event), for live clients.
    pub entries: Vec<ChatEntry>,
    /// Whether this chat has pending work with progress right now.
    pub pending: bool,
}

/// Persisted atomically with delivery, not in a daemon-local cache.
pub fn poll(root: &Path) -> Result<Polled, String> {
    if !chat_dir(root).join("chat.json").exists() {
        return Ok(Polled::default());
    }
    let settings = settings();
    let state = read_state(&chat_dir(root), root);
    // No-change polls are common while workers run. They must not take
    // the write lock ahead of owner input or read the event-chain tail.
    // A pending transcript repair still goes through update().
    let snapshot = collect(&state, &settings, now_ms());
    if state.unflushed.is_empty() && unchanged(&state, &snapshot) {
        return Ok(Polled {
            pending: !snapshot.is_empty(),
            ..Default::default()
        });
    }
    let wake = super::events::wanted(root)
        && !super::events::chain_paused(root)?
        && !crate::exit::suppresses_events(root);
    deliver(root, &settings, state.session_number(), wake, |state| {
        collect(state, &settings, now_ms())
    })
}

/// A heartbeat can arrive both live and through replay. Prefer the newest
/// underlying activity. At the same activity time use the latest sample.
/// The order of unrelated runs is the order in which they first appeared.
fn coalesce(items: Vec<Progress>) -> Vec<Progress> {
    let mut positions = BTreeMap::new();
    let mut result: Vec<Progress> = Vec::new();
    for p in items {
        let index = *positions.entry(p.id.clone()).or_insert(result.len());
        if let Some(previous) = result.get_mut(index) {
            if (p.last_activity_at, p.observed_at)
                > (previous.last_activity_at, previous.observed_at)
            {
                *previous = p;
            }
        } else {
            result.push(p);
        }
    }
    result
}

fn unchanged(state: &ChatState, items: &[Progress]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    for p in items.iter().filter(|p| p.kind != Kind::ChatTurn) {
        if !seen.insert(&p.id)
            || !state.progress_marks.get(&p.id).is_some_and(|m| {
                m.last_activity_at == p.last_activity_at
                    && m.state == p.state
                    && (p.state != State::Stalled || m.stalled)
            })
        {
            return false;
        }
        if p.kind == Kind::LaneAgent
            && let Some(lane) = &p.lane
            && !state
                .progress_steps
                .get(lane)
                .is_some_and(|m| m.id == p.id && m.started_at == p.started_at && m.step == p.step)
        {
            return false;
        }
    }
    seen.len() == state.progress_marks.len()
        && state
            .progress_steps
            .keys()
            .all(|lane| items.iter().any(|p| p.lane.as_ref() == Some(lane)))
}

fn deliver(
    root: &Path,
    settings: &ProgressSettings,
    session: u64,
    wake: bool,
    facts: impl FnOnce(&ChatState) -> Vec<Progress>,
) -> Result<Polled, String> {
    let ((wake, pending), entries) = super::update(root, |chat| {
        // A reset/end during collection invalidates General's old pending work.
        if chat.state.session_number() != session {
            return Ok((false, false));
        }
        let progress = coalesce(facts(&chat.state));
        let mut notices = Vec::new();
        let mut marks = BTreeMap::new();
        for p in progress.iter().filter(|p| p.kind != Kind::ChatTurn) {
            let previous = chat.state.progress_marks.get(&p.id);
            let stalled = previous.is_some_and(|m| m.stalled);
            // New activity ends a stall even when it is first seen after
            // `refresh_secs` (quiet): otherwise the next real stall of the
            // same item would never be announced. A quiet item with no new
            // activity (e.g. stalled_after raised) is still stalled.
            let recovered = p.state != State::Stalled
                && stalled
                && previous.is_some_and(|m| p.last_activity_at > m.last_activity_at);
            if p.state == State::Stalled && !stalled {
                notices.push((
                    true,
                    format!(
                        "{} looks stalled: no activity for {} min (last: {}).",
                        p.what,
                        (p.observed_at - p.last_activity_at).max(0) / 60_000,
                        p.last_activity
                    ),
                ));
            } else if recovered {
                notices.push((
                    false,
                    format!("{} is active again · last: {}.", p.what, p.last_activity),
                ));
            }
            marks.insert(
                p.id.clone(),
                Mark {
                    state: p.state,
                    last_activity_at: previous.map_or(p.last_activity_at, |m| {
                        m.last_activity_at.max(p.last_activity_at)
                    }),
                    stalled: p.state == State::Stalled || (stalled && !recovered),
                },
            );
            if p.kind == Kind::LaneAgent
                && let Some(lane) = &p.lane
            {
                let next = LaneStep {
                    id: p.id.clone(),
                    started_at: p.started_at,
                    step: p.step.clone(),
                };
                if let Some(old) = chat.state.progress_steps.get(lane)
                    && old.id != next.id
                    && old.step != next.step
                    && next.step.is_some()
                    && old.started_at <= next.started_at
                {
                    notices.push((
                        false,
                        format!("Queue step finished in lane {lane}; {} started.", p.what),
                    ));
                }
                chat.state.progress_steps.insert(lane.clone(), next);
            }
        }
        chat.state.progress_marks = marks;
        // Keep step history only for lanes still pending, so a reused lane
        // does not announce a transition from a long-finished pipeline.
        chat.state
            .progress_steps
            .retain(|lane, _| progress.iter().any(|p| p.lane.as_ref() == Some(lane)));
        let mut stalled = Vec::new();
        for (stall, text) in notices {
            if settings.notify == ProgressNotify::Off {
                continue;
            }
            if stall && wake {
                stalled.push(text);
            } else if settings.notify == ProgressNotify::Changes || stall {
                chat.push(None, None, ChatEntryKind::Notice { text });
            }
        }
        let queued = !stalled.is_empty();
        if queued {
            // One Pons event per poll, like existing event batches: many
            // pending steps must not consume the event-chain budget at once.
            super::send_in(
                chat,
                &super::ChatSendOptions {
                    text: stalled.join("\n"),
                    from: Some(super::events::EVENT_SENDER.into()),
                    event: Some("progress_stalled".into()),
                    ..Default::default()
                },
                super::events::EVENT_SENDER,
                Vec::new(),
            )?;
        }
        Ok((queued, !progress.is_empty()))
    })?;
    Ok(Polled {
        wake,
        entries,
        pending,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn apply(
        root: &Path,
        progress: &[Progress],
        settings: &ProgressSettings,
        session: u64,
        wake: bool,
    ) -> Result<bool, String> {
        deliver(root, settings, session, wake, |_| progress.to_vec()).map(|p| p.wake)
    }

    fn item() -> Pending {
        Pending {
            id: "run:one".into(),
            kind: Kind::LaneAgent,
            what: "Worker in lane x".into(),
            started_at: 1000,
            lane: Some("x".into()),
            step: None,
        }
    }
    fn record(now: i64, at: i64) -> Progress {
        compute(
            item(),
            &[Activity {
                at,
                description: "pons_test".into(),
            }],
            &ProgressSettings::default(),
            now,
        )
    }
    fn root(name: &str) -> std::path::PathBuf {
        let root = super::super::tests::temp_home().join(name);
        std::fs::create_dir_all(&root).unwrap();
        let root = pons_platform::paths::canonicalize(&root).unwrap();
        super::super::open(&root, None).unwrap();
        root
    }

    #[test]
    fn progress_boundaries_and_clock_rollback() {
        for (idle, expected) in [
            (0, State::Active),
            (29_999, State::Active),
            (30_000, State::Quiet),
            (599_999, State::Quiet),
            (600_000, State::Stalled),
        ] {
            let p = record(10_000 + idle, 10_000);
            assert_eq!(p.state, expected);
            assert_eq!(p.last_activity, "pons_test");
            assert_eq!(p.elapsed, ((9000 + idle) / 1000) as u64);
        }
        let backwards = record(0, 10_000);
        assert_eq!(backwards.elapsed, 0);
        assert_eq!(backwards.state, State::Active);
        let early = Activity {
            at: 0,
            description: "old turn".into(),
        };
        assert_eq!(
            compute(item(), &[early], &ProgressSettings::default(), 1001).last_activity,
            "started"
        );
    }

    #[test]
    fn progress_ignores_its_own_notices_and_other_turns() {
        let entries: Vec<ChatEntry> = serde_json::from_value(json!([
            {"seq":1,"ts":2000,"turn":1,"kind":"tool_call","id":"t","name":"mcp__pons__pons_test","input":{"secret":"never in status"}},
            {"seq":2,"ts":5000,"kind":"notice","text":"still stalled"},
            {"seq":3,"ts":6000,"kind":"event","text":"stall", "source":"progress_stalled"},
            {"seq":4,"ts":7000,"turn":2,"kind":"assistant","text":"other turn"}
        ])).unwrap();
        let p = compute(
            item(),
            &activity(&entries, Some(1)),
            &ProgressSettings::default(),
            602_000,
        );
        assert_eq!(p.state, State::Stalled);
        assert_eq!(p.last_activity_at, 2000);
        assert_eq!(p.last_activity, "pons_test");
        assert!(!serde_json::to_string(&p).unwrap().contains("secret"));
    }

    #[test]
    fn repeated_facts_do_not_queue_duplicate_stalls_or_replay_stale_progress() {
        let root = root("progress-replay-burst");
        let settings = ProgressSettings {
            notify: ProgressNotify::Changes,
            ..Default::default()
        };
        let active = record(10_000, 10_000);
        let stalled = record(610_000, 10_000);
        let recovered = record(620_000, 619_000);
        let active_batch = vec![active.clone(); 128];
        assert!(!apply(&root, &active_batch, &settings, 1, true).unwrap());
        let state = read_state(&chat_dir(&root), &root);
        assert!(unchanged(&state, std::slice::from_ref(&active)));
        assert!(!unchanged(&state, std::slice::from_ref(&stalled)));
        assert!(state.queue.is_empty());
        assert!(apply(&root, &vec![stalled.clone(); 128], &settings, 1, true).unwrap());
        let state = read_state(&chat_dir(&root), &root);
        assert_eq!(state.queue.len(), 1);
        assert_eq!(state.queue[0].text.matches("looks stalled").count(), 1);
        assert!(!apply(&root, &[recovered.clone(), stalled], &settings, 1, true).unwrap());
        let state = read_state(&chat_dir(&root), &root);
        assert_eq!(state.queue.len(), 1);
        assert!(unchanged(&state, &[recovered]));
        assert!(!unchanged(&state, &[]));
    }

    #[test]
    fn progress_notices_are_atomic_and_once_across_restart() {
        let root = root("progress-once");
        let settings = ProgressSettings {
            notify: ProgressNotify::Changes,
            ..Default::default()
        };
        let active = record(10_000, 10_000);
        assert!(!apply(&root, std::slice::from_ref(&active), &settings, 1, true).unwrap());
        assert!(super::super::read_entries(&chat_dir(&root)).is_empty());
        let stalled = record(610_000, 10_000);
        assert!(apply(&root, std::slice::from_ref(&stalled), &settings, 1, true).unwrap());
        let path = chat_dir(&root).join("chat.json");
        let saved: ChatState = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.queue.len(), 1);
        assert_eq!(saved.queue[0].source, "event");
        assert!(saved.progress_marks[&stalled.id].stalled);
        // Simulate dying after the atomic state write but before transcript
        // append. The next process repairs it from unflushed, once.
        std::fs::write(chat_dir(&root).join("transcript.jsonl"), "").unwrap();
        assert!(!apply(&root, std::slice::from_ref(&stalled), &settings, 1, true).unwrap());
        assert_eq!(super::super::read_entries(&chat_dir(&root)).len(), 1);
        assert_eq!(read_state(&chat_dir(&root), &root).queue.len(), 1);
        // Moving the clock back cannot masquerade as fresh output.
        apply(&root, &[record(9000, 10_000)], &settings, 1, true).unwrap();
        assert_eq!(super::super::read_entries(&chat_dir(&root)).len(), 1);
        // Quiet without new activity (a raised stalled_after) isn't recovery.
        let longer = ProgressSettings {
            stalled_after_secs: 1200,
            ..settings.clone()
        };
        let still = compute(
            item(),
            &[Activity {
                at: 10_000,
                description: "pons_test".into(),
            }],
            &longer,
            620_000,
        );
        assert_eq!(still.state, State::Quiet);
        apply(&root, &[still], &longer, 1, true).unwrap();
        assert_eq!(super::super::read_entries(&chat_dir(&root)).len(), 1);
        // New activity is recovery, even when first seen while already quiet
        // (a poll can miss the active window). It is UI-only, never a turn.
        let quiet = record(620_000, 580_000);
        apply(&root, std::slice::from_ref(&quiet), &settings, 1, true).unwrap();
        apply(&root, &[quiet], &settings, 1, true).unwrap();
        let entries = super::super::read_entries(&chat_dir(&root));
        assert_eq!(entries.len(), 2);
        assert!(
            matches!(&entries[1].entry, ChatEntryKind::Notice { text } if text.contains("active again"))
        );
        assert_eq!(read_state(&chat_dir(&root), &root).queue.len(), 1);
        // A genuinely new stall after recovery is a second transition, even
        // though no poll ever saw that activity as `active`.
        assert!(apply(&root, &[record(1_180_000, 580_000)], &settings, 1, true).unwrap());
        assert_eq!(read_state(&chat_dir(&root), &root).queue.len(), 2);
    }

    #[test]
    fn progress_notify_modes_and_queue_steps() {
        for mode in [
            ProgressNotify::Off,
            ProgressNotify::Stalled,
            ProgressNotify::Changes,
        ] {
            let root = root(&format!("progress-mode-{mode:?}"));
            let settings = ProgressSettings {
                notify: mode,
                ..Default::default()
            };
            let first = record(10_000, 10_000);
            apply(&root, &[first], &settings, 1, true).unwrap();
            let mut second = record(20_000, 20_000);
            second.id = "run:two".into();
            second.started_at = 20_000;
            second.step = Some("q1".into());
            apply(&root, std::slice::from_ref(&second), &settings, 1, true).unwrap();
            apply(&root, &[second], &settings, 1, true).unwrap();
            let entries = super::super::read_entries(&chat_dir(&root));
            assert_eq!(entries.len(), usize::from(mode == ProgressNotify::Changes));
            assert!(read_state(&chat_dir(&root), &root).queue.is_empty());
            let stalled = record(610_000, 10_000);
            let queued = apply(&root, &[stalled], &settings, 1, true).unwrap();
            assert_eq!(queued, mode != ProgressNotify::Off);
        }
    }

    #[test]
    fn progress_general_pending_reply_follows_its_message() {
        let _general = super::super::tests::general_lock();
        super::super::tests::temp_home();
        let root = super::super::general::ensure().unwrap();
        let project = root.join("progress-project");
        std::fs::create_dir_all(&project).unwrap();
        let mut state = ChatState {
            repo: root.to_string_lossy().into(),
            session: 42,
            session_started_at: 1000,
            ..Default::default()
        };
        let key = project.to_string_lossy().into_owned();
        state.awaiting.insert(key.clone(), 8);
        state.progress_awaited.insert(
            key.clone(),
            Awaited {
                id: 8,
                at: 1000,
                what: "Project A · message 8 · run tests".into(),
                activity: None,
                source_activity_at: None,
            },
        );
        let dir = chat_dir(&project);
        std::fs::create_dir_all(&dir).unwrap();
        let mut target: ChatState = serde_json::from_value(json!({"repo":key, "running": {
            "turn":3,"pid":0,"started_at":2000,"messages":[8],"session_id":"fake","resumed":false
        }}))
        .unwrap();
        super::super::write_state(&dir, &target).unwrap();
        let entry: ChatEntry = serde_json::from_value(json!({"seq":9,"ts":600_000,"turn":3,"kind":"tool_call","id":"test","name":"pons_test","input":{}})).unwrap();
        super::super::append_entries(&dir, &[entry]).unwrap();
        let items = collect(&state, &ProgressSettings::default(), 610_000);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::ProjectReply);
        assert_eq!(items[0].state, State::Active);
        assert_eq!(items[0].started_at, 1000);
        assert!(items[0].what.contains("message 8"));
        // The same project doing unrelated work doesn't revive this request.
        target.running.as_mut().unwrap().messages = vec![7];
        super::super::write_state(&dir, &target).unwrap();
        assert_eq!(
            collect(&state, &ProgressSettings::default(), 610_000)[0].state,
            State::Stalled
        );
        state.awaiting.clear();
        assert!(collect(&state, &ProgressSettings::default(), 610_000).is_empty());
    }

    #[test]
    fn progress_status_log_agents_and_paused_queue_survive_a_poll_restart() {
        let root = root("progress-surfaces");
        std::fs::create_dir_all(root.join(pons_core::PONS_DIR)).unwrap();
        std::fs::write(root.join(pons_core::PONS_DIR).join("config.toml"), "").unwrap();
        let root = pons_platform::paths::canonicalize(&root).unwrap();
        let now = now_ms();
        let log = root.join("fake.log");
        std::fs::write(&log, "fake output").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&log)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis((now - 700_000) as u64),
            ))
            .unwrap();
        let run: AgentRun = serde_json::from_value(json!({"repo":root,"lane":"progress-lane","lane_path":root,"agent":"codex","task":"test","pid":std::process::id(),"log":log,"started_at":(now - 800_000)/1000,"id":"progress-surfaces"})).unwrap();
        let home = pons_core::registry::pons_home();
        std::fs::create_dir_all(home.join("agents/queues")).unwrap();
        crate::agents::save_run(&run).unwrap();
        let key = crate::agents::key(&run.repo, &run.lane);
        let queue = home.join("agents/queues").join(format!("{key}.json"));
        std::fs::write(&queue, json!({"repo":root,"lane":run.lane,"items":[{"id":"q1","task":"review","agent":"claude","queued_at":now-700_000}],"paused":{"run_id":run.id,"reason":"failed","at":now-650_000}}).to_string()).unwrap();
        let statuses = [
            super::super::status(&root),
            super::super::log(&root, None, None, None, None).status,
        ];
        for status in statuses {
            assert_eq!(status.progress.len(), 2);
            assert!(status.progress.iter().all(|p| p.state == State::Stalled));
            let queued = status
                .progress
                .iter()
                .find(|p| p.kind == Kind::AgentQueue)
                .unwrap();
            assert_eq!(queued.last_activity, "agent queue paused");
        }
        assert_eq!(
            crate::agents::agent_list(Some(&root)).unwrap()[0]
                .progress
                .len(),
            2
        );
        let Polled {
            wake,
            entries,
            pending,
        } = poll(&root).unwrap();
        assert!(wake && pending);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0].entry, ChatEntryKind::Event { text, .. } if text.lines().count() == 2)
        );
        let Polled { wake, entries, .. } = poll(&root).unwrap();
        assert!(!wake);
        assert!(entries.is_empty());
        assert_eq!(read_state(&chat_dir(&root), &root).queue.len(), 1);
        // Finishing clears the running item; unqueueing clears the rest.
        std::fs::write(log.with_extension("exit"), "0").unwrap();
        std::fs::remove_file(queue).unwrap();
        assert!(super::super::status(&root).progress.is_empty());
        assert!(!poll(&root).unwrap().pending);
        assert!(
            read_state(&chat_dir(&root), &root)
                .progress_marks
                .is_empty()
        );
        std::fs::remove_file(home.join("agents").join(format!("{key}.json"))).unwrap();
    }

    #[test]
    fn progress_remote_reply_uses_the_senders_clock_and_does_not_refresh_on_replay() {
        let _general = super::super::tests::general_lock();
        super::super::tests::temp_home();
        let root = super::super::general::ensure().unwrap();
        let reference = "@machine:fake:/repo";
        let at = now_ms() - 10_000;
        super::super::update(&root, |chat| {
            chat.state.awaiting.insert(reference.into(), 17);
            chat.state.progress_awaited.insert(
                reference.into(),
                Awaited {
                    id: 17,
                    at,
                    what: "Remote project · message 17".into(),
                    activity: None,
                    source_activity_at: None,
                },
            );
            Ok(())
        })
        .unwrap();
        let log = json!({"status":{"host_now":100_000},"entries":[
            {"seq":18,"ts":90_000,"turn":2,"kind":"turn_input","messages":[17]},
            {"seq":19,"ts":99_000,"turn":2,"kind":"assistant","text":"working"}
        ]});
        remember_remote_reply(reference, 17, &log).unwrap();
        let before = read_state(&chat_dir(&root), &root).progress_awaited[reference]
            .activity
            .clone()
            .unwrap();
        assert!((now_ms() - before.at - 1000).abs() < 500);
        remember_remote_reply(reference, 17, &log).unwrap();
        assert_eq!(
            read_state(&chat_dir(&root), &root).progress_awaited[reference]
                .activity
                .as_ref(),
            Some(&before)
        );
        super::super::update(&root, |chat| {
            chat.state.awaiting.remove(reference);
            chat.state.progress_awaited.remove(reference);
            Ok(())
        })
        .unwrap();
        remember_remote_reply(reference, 17, &log).unwrap();
        assert!(
            !read_state(&chat_dir(&root), &root)
                .progress_awaited
                .contains_key(reference)
        );
    }

    #[test]
    fn progress_running_turn_and_raw_agent_log_are_local_facts() {
        let root = root("progress-turn");
        let mut state: ChatState = serde_json::from_value(json!({"repo":root,"running": {
            "turn":1,"pid":0,"started_at":1000,"messages":[1],"session_id":"fake","resumed":false,"task":"test"
        }})).unwrap();
        state.unflushed = serde_json::from_value(
            json!([{"seq":2,"ts":5000,"turn":1,"kind":"assistant","text":"working"}]),
        )
        .unwrap();
        let p = collect(&state, &ProgressSettings::default(), 6000);
        assert_eq!(p[0].kind, Kind::ChatTurn);
        assert_eq!(p[0].last_activity_at, 5000);
        let log = root.join("agent.log");
        std::fs::write(&log, "fake output, never an agent").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&log)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(10)),
            )
            .unwrap();
        let run: AgentRun = serde_json::from_value(json!({"repo":root,"lane":"x","lane_path":root,"agent":"codex","task":"test","pid":0,"log":log,"started_at":1,"running":true,"id":"fake-progress"})).unwrap();
        let p = for_run(&run, &ProgressSettings::default(), 11_000);
        assert_eq!(p[0].state, State::Active);
        assert_eq!(p[0].last_activity_at, 10_000);
        assert_eq!(p[0].last_activity, "agent log updated");
    }
}
