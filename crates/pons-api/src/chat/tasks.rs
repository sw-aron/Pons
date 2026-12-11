//! Stopping one of the chat's background commands (#247, L136 part 2b).
//!
//! A chat's long commands run as Claude Code background tasks (the Bash
//! hook, the 30 s net, `run_in_background`). The owner sees them in the
//! apps (the chat status's `background_tasks`) and can stop just one
//! without stopping the turn ([`stop`], `chat_task_stop`). Claude Code does
//! the stopping (decision 22): Pons writes its `stop_task` control request
//! to the live process, and Claude Code ends the command, reports it
//! (`task_updated` killed, then `task_notification` stopped) and, if a turn
//! runs, carries on with it. Pons never looks for or signals the command's
//! processes itself.
//!
//! Claude Code answers `success` even for a task id it doesn't know, so
//! Pons checks the id against the tasks it saw start, and a stop only counts
//! once the task's end comes. Until then the task shows as stopping. If
//! Claude Code answers with an error, or the task still runs after
//! [`NO_ANSWER`], the stop is given up with a notice and the task shows as
//! running again (the owner can try again, or stop all background tasks).
//!
//! Commands in the turn's foreground aren't stopped one by one: a Bash call
//! moves to the background after 30 s (the Bash hook), and stopping the
//! turn stops a shorter one.
//!
//! Each stop adds a notice saying who stopped what, the task's `task_end`
//! says `stopped` (so failure alerts don't count it, #244), and the chat is
//! told with the next message not to run it again.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::live::{BackgroundTask, LiveProcess};
use super::{ChatEntryKind, agents, now_ms, update};

/// How long Claude Code gets to end a task it was asked to stop before the
/// stop is given up. It normally takes a few milliseconds.
pub const NO_ANSWER: Duration = Duration::from_secs(20);
/// How long a stop is remembered after its task left the running set
/// without a `task_end` (the end can come a little after).
const FORGET_AFTER: Duration = Duration::from_secs(120);
/// `request_id` prefix of Pons's `stop_task` control requests.
const REQUEST_PREFIX: &str = "pons-task-stop-";

/// The owner asked Claude Code to stop one of the live process's tasks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskStop {
    /// Claude Code's task id.
    pub id: String,
    /// Who asked, `human:<name>`.
    pub by: String,
    /// What the task ran, for notices after it has left the running set.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub what: String,
    /// When, unix milliseconds.
    pub at: i64,
    /// The `request_id` of the `stop_task` request, to match its answer.
    #[serde(default)]
    pub request: String,
}

/// What [`stop`] stopped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoppedTask {
    pub task: BackgroundTask,
    /// A stop was already asked for; nothing new was sent.
    pub already: bool,
}

/// A new `request_id` for a `stop_task` request for task `id`.
pub(crate) fn request_id(id: &str) -> String {
    format!("{REQUEST_PREFIX}{id}-{}", now_ms())
}

/// Whether task `id` is still running in `p`.
fn running(p: &LiveProcess, id: &str) -> bool {
    p.tasks.iter().chain(&p.foreground).any(|t| t.id == id)
}

/// What a task runs, for people: its command, else Claude Code's
/// description, else its id.
pub fn label(task: &BackgroundTask) -> String {
    let text = task
        .command
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or(task.description.as_str())
        .trim();
    if text.is_empty() {
        task.id.clone()
    } else {
        text.to_owned()
    }
}

/// [`label`] cut to `max` bytes (with an ellipsis).
pub fn short_label(task: &BackgroundTask, max: usize) -> String {
    agents::clip(&label(task), max)
}

/// Stop one of the chat's background commands: `id` is Claude Code's task
/// id or the `tool_use` id of the call that started it. Only a person may
/// (`by`, default the local user). Asks Claude Code to stop it (see the
/// module docs); the turn keeps going.
pub fn stop(root: &Path, id: &str, by: Option<&str>) -> Result<StoppedTask, String> {
    let by = match by {
        Some(by) => by.to_owned(),
        None => pons_core::Actor::human(pons_platform::user_name()).to_string(),
    };
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only a person stops the chat's commands (not {by}); the chat stops its own with its tools"
        ));
    }
    let id = id.trim();
    update(root, |chat| {
        let dir = chat.dir.clone();
        let Some(p) = chat.state.live.as_mut().filter(|p| p.closing.is_none()) else {
            return Err("the chat isn't running any commands (its agent isn't running)".into());
        };
        let is = |t: &&BackgroundTask| t.id == id || t.tool_use_id.as_deref() == Some(id);
        if let Some(t) = p.foreground.iter().find(is) {
            return Err(format!(
                "{} runs in the turn's foreground: it can be stopped on its own once it moves to the background (after 30 s), or stop the turn",
                t.id
            ));
        }
        let Some(task) = p.tasks.iter().find(is).cloned() else {
            let ids: Vec<&str> = p.tasks.iter().map(|t| t.id.as_str()).collect();
            return Err(if ids.is_empty() {
                format!("no background command {id}: the chat isn't running any")
            } else {
                format!(
                    "no background command {id} in this chat (running: {})",
                    ids.join(", ")
                )
            });
        };
        if p.stopping.iter().any(|s| s.id == task.id) {
            return Ok(StoppedTask {
                task,
                already: true,
            });
        }
        let request = request_id(&task.id);
        super::live::stop_task(&dir, p, &task.id, &request)
            .map_err(|e| format!("couldn't ask Claude Code to stop {}: {e}", task.id))?;
        let what = agents::clip(&label(&task), 200);
        p.stopping.push(TaskStop {
            id: task.id.clone(),
            by: by.clone(),
            what: what.clone(),
            at: now_ms(),
            request,
        });
        chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: format!("{} stopped the background command: {what}", actor.name),
            },
        );
        let note = format!(
            "[The person stopped your background command `{what}` (task {}) on purpose. Don't run it again unless they ask.]",
            task.id
        );
        chat.state.held_context = super::join_context(chat.state.held_context.take(), Some(note));
        Ok(StoppedTask {
            task,
            already: false,
        })
    })
    .map(|(stopped, _)| stopped)
}

/// A stream line seen by the runner: Claude Code refusing a `stop_task`
/// gives the stop up with a notice, a stopped task's `task_end` says
/// `stopped` and who did it, and stops of tasks that left a while ago are
/// forgotten. Notices go in `kinds`, after the line's own entries.
pub(crate) fn line_in(p: &mut LiveProcess, event: &Value, kinds: &mut Vec<ChatEntryKind>) {
    if p.stopping.is_empty() {
        return;
    }
    if event.get("type").and_then(Value::as_str) == Some("control_response") {
        let response = &event["response"];
        let request = response.get("request_id").and_then(Value::as_str);
        if response.get("subtype").and_then(Value::as_str) == Some("error")
            && let Some(i) = p
                .stopping
                .iter()
                .position(|s| Some(s.request.as_str()) == request)
        {
            let stop = p.stopping.remove(i);
            let error = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("no reason given");
            kinds.push(ChatEntryKind::Notice {
                text: format!(
                    "Couldn't stop {}: Claude Code said {}. It's still running.",
                    what(&stop),
                    agents::clip(error, 300)
                ),
            });
        }
    }
    for kind in kinds.iter_mut() {
        if let ChatEntryKind::TaskEnd {
            task_id,
            status,
            text,
            ..
        } = kind
            && let Some(i) = p.stopping.iter().position(|s| &s.id == task_id)
        {
            let stop = p.stopping.remove(i);
            if !matches!(status.as_str(), "killed" | "stopped") {
                *status = "stopped".to_owned();
            }
            text.push_str(&format!(" (stopped by {})", stop.by));
        }
    }
    let now = now_ms();
    let gone: Vec<bool> = p
        .stopping
        .iter()
        .map(|s| !running(p, &s.id) && now - s.at >= FORGET_AFTER.as_millis() as i64)
        .collect();
    let mut gone = gone.into_iter();
    p.stopping.retain(|_| !gone.next().unwrap_or(false));
}

/// What a stop stops, for notices.
fn what(stop: &TaskStop) -> String {
    if stop.what.is_empty() {
        stop.id.clone()
    } else {
        stop.what.clone()
    }
}

/// The runner's timer: a stop whose task still runs [`NO_ANSWER`] after it
/// was asked for is given up with a notice. `p` is a snapshot; the change
/// is made under the lock.
pub(crate) fn overdue(root: &Path, p: &LiveProcess) -> Result<(), String> {
    let now = now_ms();
    let late = |p: &LiveProcess, s: &TaskStop| {
        now - s.at >= NO_ANSWER.as_millis() as i64 && running(p, &s.id)
    };
    if !p.stopping.iter().any(|s| late(p, s)) {
        return Ok(());
    }
    update(root, |chat| {
        let Some(live) = chat.state.live.as_mut().filter(|l| l.n == p.n) else {
            return Ok(());
        };
        let (late_ones, keep): (Vec<TaskStop>, Vec<TaskStop>) = std::mem::take(&mut live.stopping)
            .into_iter()
            .partition(|s| late(live, s));
        live.stopping = keep;
        for stop in late_ones {
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: format!(
                        "Couldn't stop {}: Claude Code didn't end it within {} s. It's still running.",
                        what(&stop),
                        NO_ANSWER.as_secs()
                    ),
                },
            );
        }
        Ok(())
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::super::{ChatEntry, chat_dir, read_entries, read_state};
    use super::*;
    use serde_json::json;

    fn task(id: &str, command: &str, tool: &str) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            description: format!("about {command}"),
            command: Some(command.into()),
            task_type: "local_bash".into(),
            started_at: 0,
            tool_use_id: Some(tool.into()),
            stopping: false,
        }
    }

    fn live(tasks: Vec<BackgroundTask>, fg: Vec<BackgroundTask>) -> LiveProcess {
        LiveProcess {
            tasks,
            foreground: fg,
            ..serde_json::from_value(json!({
                "n": 1, "pid": 999_999, "started_at": 0, "session_id": "s", "resumed": false,
                "idle_since": 0
            }))
            .unwrap()
        }
    }

    /// A chat whose live process runs `tasks` (and `fg` in the foreground).
    /// With `reading`, its FIFO has a reader standing in for Claude Code
    /// (returned, to read what Pons wrote); without, nothing reads it.
    fn chat_with(
        root: &Path,
        tasks: Vec<BackgroundTask>,
        fg: Vec<BackgroundTask>,
        reading: bool,
    ) -> Option<std::fs::File> {
        update(root, |chat| {
            chat.state.live = Some(live(tasks, fg));
            Ok(())
        })
        .unwrap();
        if !reading {
            return None;
        }
        let dir = chat_dir(root);
        let fifo = super::super::live::fifo_path(&dir, 1);
        std::fs::create_dir_all(fifo.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&fifo);
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        Some(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .unwrap(),
        )
    }

    /// The lines written to the FIFO so far.
    fn written(reader: &mut std::fs::File) -> Vec<Value> {
        let mut buf = vec![0u8; 65536];
        let n = reader.read(&mut buf).unwrap();
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn notices(root: &Path) -> Vec<String> {
        read_entries(&chat_dir(root))
            .into_iter()
            .filter_map(|e: ChatEntry| match e.entry {
                ChatEntryKind::Notice { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn live_of(root: &Path) -> LiveProcess {
        read_state(&chat_dir(root), root).live.unwrap()
    }

    #[test]
    fn only_a_person_stops_a_running_background_task() {
        let root = super::super::tests::temp_home().join("task-stop-refused");
        let mut reader = chat_with(
            &root,
            vec![task("b1", "sleep 300", "toolu_1")],
            vec![task("f1", "cargo build", "toolu_2")],
            true,
        )
        .unwrap();
        let err = stop(&root, "b1", Some("agent:main-chat@opus")).unwrap_err();
        assert!(err.contains("only a person"), "{err}");
        let err = stop(&root, "nope", Some("human:me")).unwrap_err();
        assert!(err.contains("running: b1"), "{err}");
        // A foreground call isn't stopped on its own (it moves to the
        // background after 30 s), by task or call id.
        for id in ["f1", "toolu_2"] {
            let err = stop(&root, id, Some("human:me")).unwrap_err();
            assert!(err.contains("foreground"), "{err}");
        }
        assert!(notices(&root).is_empty());
        assert!(live_of(&root).stopping.is_empty());
        // Nothing went to Claude Code.
        stop(&root, "b1", Some("human:me")).unwrap();
        let lines = written(&mut reader);
        assert_eq!(lines.len(), 1, "{lines:?}");

        // No live process: nothing runs.
        let quiet = super::super::tests::temp_home().join("task-stop-no-live");
        let err = stop(&quiet, "b1", Some("human:me")).unwrap_err();
        assert!(err.contains("isn't running"), "{err}");
    }

    #[test]
    fn a_stop_goes_to_claude_code_once_and_the_chat_is_told() {
        let root = super::super::tests::temp_home().join("task-stop-once");
        let mut reader = chat_with(
            &root,
            vec![
                task("b1", "while sleep 5; do gh run view; done", "toolu_1"),
                task("b2", "npm run dev", "toolu_3"),
            ],
            vec![],
            true,
        )
        .unwrap();
        // By the call's id.
        let stopped = stop(&root, "toolu_1", Some("human:aron")).unwrap();
        assert_eq!(stopped.task.id, "b1");
        assert!(!stopped.already);
        assert!(stop(&root, "b1", Some("human:aron")).unwrap().already);
        let lines = written(&mut reader);
        assert_eq!(lines.len(), 1, "sent once: {lines:?}");
        assert_eq!(lines[0]["type"], "control_request");
        assert_eq!(
            lines[0]["request"],
            json!({"subtype": "stop_task", "task_id": "b1"})
        );
        let p = live_of(&root);
        assert_eq!(p.stopping.len(), 1);
        assert_eq!(lines[0]["request_id"], p.stopping[0].request.as_str());
        assert_eq!(
            notices(&root),
            vec![
                "aron stopped the background command: while sleep 5; do gh run view; done"
                    .to_owned()
            ]
        );
        let state = read_state(&chat_dir(&root), &root);
        let held = state.held_context.unwrap();
        assert!(held.contains("(task b1) on purpose"), "{held}");
        let status = super::super::status(&root);
        assert!(status.background_tasks[0].stopping, "b1 shows Stopping…");
        assert!(!status.background_tasks[1].stopping, "b2 doesn't");
        assert!(
            status.host_now.is_some(),
            "the apps tick elapsed time by it"
        );
    }

    /// Claude Code not reading: the stop isn't recorded and the owner hears why.
    #[test]
    fn a_stop_that_cant_be_sent_is_an_error() {
        let root = super::super::tests::temp_home().join("task-stop-unsent");
        chat_with(
            &root,
            vec![task("b1", "sleep 300", "toolu_1")],
            vec![],
            false,
        );
        let err = stop(&root, "b1", Some("human:aron")).unwrap_err();
        assert!(err.contains("couldn't ask Claude Code to stop b1"), "{err}");
        assert!(live_of(&root).stopping.is_empty());
        assert!(notices(&root).is_empty());
    }

    fn a_stop(id: &str, at: i64) -> TaskStop {
        TaskStop {
            id: id.into(),
            by: "human:aron".into(),
            what: "sleep 300".into(),
            at,
            request: format!("{REQUEST_PREFIX}{id}-1"),
        }
    }

    fn task_end(id: &str, status: &str) -> Vec<ChatEntryKind> {
        vec![ChatEntryKind::TaskEnd {
            task_id: id.into(),
            tool_use_id: None,
            command: "sleep 300".into(),
            status: status.into(),
            exit_code: Some(143),
            text: "Background command \"sleep 300\" was stopped".into(),
        }]
    }

    #[test]
    fn claude_codes_refusal_gives_the_stop_up_and_the_tasks_end_ends_it() {
        let mut p = LiveProcess {
            stopping: vec![a_stop("b1", now_ms()), a_stop("b12", now_ms())],
            ..live(
                vec![
                    task("b1", "sleep 300", "t1"),
                    task("b12", "sleep 300", "t2"),
                ],
                vec![],
            )
        };
        // Success says nothing (Claude Code says it even for unknown ids).
        let ok = json!({"type":"control_response","response":{"subtype":"success","request_id":format!("{REQUEST_PREFIX}b1-1"),"response":{}}});
        let mut kinds = Vec::new();
        line_in(&mut p, &ok, &mut kinds);
        assert!(kinds.is_empty() && p.stopping.len() == 2);
        let refusal = json!({"type":"control_response","response":{"subtype":"error","request_id":format!("{REQUEST_PREFIX}b12-1"),"error":"StopTask: not_running"}});
        line_in(&mut p, &refusal, &mut kinds);
        assert_eq!(p.stopping.len(), 1);
        assert_eq!(p.stopping[0].id, "b1", "only b12's stop was given up");
        let [ChatEntryKind::Notice { text }] = kinds.as_slice() else {
            panic!("{kinds:?}")
        };
        assert_eq!(
            text,
            "Couldn't stop sleep 300: Claude Code said StopTask: not_running. It's still running."
        );

        // Claude Code reports b1 stopped: its end says who, the stop is done.
        let mut kinds = task_end("b1", "failed");
        line_in(&mut p, &json!({"type":"system"}), &mut kinds);
        let ChatEntryKind::TaskEnd { status, text, .. } = &kinds[0] else {
            unreachable!()
        };
        assert_eq!(status, "stopped", "not a failure (#244)");
        assert!(text.ends_with("(stopped by human:aron)"), "{text}");
        assert!(p.stopping.is_empty());
        // Another end for it isn't touched.
        let mut again = task_end("b1", "failed");
        line_in(&mut p, &json!({"type":"system"}), &mut again);
        assert!(matches!(&again[0], ChatEntryKind::TaskEnd { status, .. } if status == "failed"));
    }

    #[test]
    fn a_stop_whose_task_left_without_an_end_is_forgotten_later() {
        let long_ago = now_ms() - FORGET_AFTER.as_millis() as i64 - 1;
        let mut p = LiveProcess {
            stopping: vec![a_stop("b1", now_ms()), a_stop("b2", long_ago)],
            ..live(vec![], vec![])
        };
        line_in(&mut p, &json!({"type":"system"}), &mut Vec::new());
        assert_eq!(p.stopping.len(), 1);
        assert_eq!(p.stopping[0].id, "b1", "its end may still come");
    }

    /// Claude Code took the request but the task still runs after
    /// [`NO_ANSWER`]: the stop is given up, once, and the row is a Stop
    /// button again.
    #[test]
    fn a_stop_claude_code_doesnt_carry_out_is_given_up() {
        let root = super::super::tests::temp_home().join("task-stop-overdue");
        let _reader = chat_with(
            &root,
            vec![
                task("b1", "sleep 300", "t1"),
                task("b2", "npm run dev", "t2"),
            ],
            vec![],
            true,
        );
        stop(&root, "b1", Some("human:aron")).unwrap();
        stop(&root, "b2", Some("human:aron")).unwrap();
        // Not late yet.
        overdue(&root, &live_of(&root)).unwrap();
        assert_eq!(live_of(&root).stopping.len(), 2);
        update(&root, |chat| {
            let p = chat.state.live.as_mut().unwrap();
            p.stopping[0].at -= NO_ANSWER.as_millis() as i64 + 1;
            Ok(())
        })
        .unwrap();
        overdue(&root, &live_of(&root)).unwrap();
        overdue(&root, &live_of(&root)).unwrap();
        let p = live_of(&root);
        assert_eq!(p.stopping.len(), 1);
        assert_eq!(p.stopping[0].id, "b2");
        let given_up: Vec<String> = notices(&root)
            .into_iter()
            .filter(|n| n.starts_with("Couldn't stop"))
            .collect();
        assert_eq!(
            given_up,
            vec![
                "Couldn't stop sleep 300: Claude Code didn't end it within 20 s. It's still running."
            ]
        );
        assert!(!super::super::status(&root).background_tasks[0].stopping);
    }
}
