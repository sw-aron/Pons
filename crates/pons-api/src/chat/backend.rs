//! The main chat's small backend boundary. Scheduling, policy and durable
//! Pons records stay in `chat`; each backend owns its native protocol.
use std::collections::BTreeMap;
use std::path::Path;

use pons_core::runs::RunUsage;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ApprovalMode, Chat, ChatAttachment, ChatEntryKind, RunningTurn, live::LiveProcess};

pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) use claude::live::{Started, WriteError};
pub use codex::Durable as CodexState;

/// Persisted identity, never inferred from the model name. Missing fields in
/// existing sessions, turns and cost records mean Claude Code.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChatBackend {
    #[default]
    Claude,
    Codex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub live_input: bool,
    pub background_stop: bool,
    pub active_turn_settings: bool,
}

/// Completed turn data understood by Pons. Native call ids stay on the
/// normalized tool entries; `session_id` is the native session id.
#[derive(Debug, Default)]
pub struct TurnOutcome {
    pub answer: Option<String>,
    pub error: Option<String>,
    pub usage: RunUsage,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub exit_code: Option<i32>,
    pub created_lanes: Vec<String>,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
}

/// Pons decides the answer; the backend formats the native reply.
pub(crate) enum RequestAnswer<'a> {
    Permission {
        allow: bool,
        input: &'a Value,
        message: &'a str,
    },
    Question {
        input: &'a Value,
        answers: &'a BTreeMap<String, String>,
    },
}

/// Prepared under the chat lock before marking the batch sent, as before:
/// attachment bytes and the exact native message belong to this delivery.
pub(crate) enum Input {
    Claude(String),
}

pub(crate) struct Completion {
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub cumulative_cost: Option<f64>,
}

/// Protocol facts only. The runner decides when to consume queued messages,
/// start a self-woken turn, publish entries, or finish a turn.
pub(crate) struct Event {
    pub entries: Vec<ChatEntryKind>,
    pub is_json: bool,
    pub acknowledgement: Option<String>,
    pub completion: Option<Completion>,
    pub starts_turn: bool,
    native: Option<Value>,
}

pub(crate) enum EventParser {
    Claude(claude::StreamParser),
    Codex(codex::Parser),
}

impl ChatBackend {
    pub fn capabilities(self) -> Capabilities {
        match self {
            Self::Codex => Capabilities {
                live_input: !cfg!(windows),
                background_stop: false,
                active_turn_settings: false,
            },
            Self::Claude => Capabilities {
                live_input: !cfg!(windows),
                background_stop: true,
                active_turn_settings: false,
            },
        }
    }

    pub(crate) fn start_resume(self, root: &Path, chat: &mut Chat) -> Result<Started, String> {
        match self {
            Self::Claude => claude::live::spawn(root, chat),
            Self::Codex => Err("Codex stdio belongs to its drain runner".into()),
        }
    }

    /// Start a per-process turn. Live Claude starts and steers with the same
    /// user-message protocol, through `steer` after `start_resume`.
    pub(crate) fn start_turn(
        self,
        root: &Path,
        dir: &Path,
        turn: &RunningTurn,
        prompt: &str,
        mode: ApprovalMode,
    ) -> Result<(u32, bool), String> {
        match self {
            Self::Claude => claude::spawn_turn(root, dir, turn, prompt, mode),
            Self::Codex => codex::prepare(dir, turn, prompt),
        }
    }

    pub(crate) fn prepare_input(self, id: &str, text: &str, images: &[ChatAttachment]) -> Input {
        match self {
            Self::Claude => Input::Claude(claude::live::user_line(id, text, images)),
            Self::Codex => unreachable!("Codex prepares multimodal input in its drain runner"),
        }
    }

    pub(crate) fn steer(self, dir: &Path, process: u64, input: &Input) -> Result<(), WriteError> {
        match (self, input) {
            (Self::Codex, _) => Err(WriteError::Failed(
                "Codex steering is handled by its drain runner".into(),
            )),
            (Self::Claude, Input::Claude(line)) => claude::live::write_line(
                dir,
                process,
                line,
                claude::live::Patience::Progress(claude::live::write_timeout()),
            ),
        }
    }

    pub(crate) fn interrupt(self, dir: &Path, process: &LiveProcess) -> Result<(), String> {
        match self {
            Self::Claude => claude::live::interrupt(dir, process),
            Self::Codex => Err("Codex interrupts are handled by its drain runner".into()),
        }
    }

    pub(crate) fn answer_request(self, answer: RequestAnswer<'_>) -> Value {
        match self {
            Self::Claude => claude::answer_request(answer),
            Self::Codex => {
                serde_json::json!({"error":{"code":-32601,"message":"Codex native cards are not supported"}})
            }
        }
    }

    pub(crate) fn close(
        self,
        dir: &Path,
        process: &mut LiveProcess,
        why: &str,
    ) -> Result<(), String> {
        match self {
            Self::Claude => claude::live::close(dir, process, why),
            Self::Codex => Err("Codex stdio belongs to its drain runner".into()),
        }
    }

    pub(crate) fn kill(self, process: &LiveProcess) -> Result<(), String> {
        match self {
            Self::Claude => claude::live::kill(process),
            Self::Codex => Err("Codex stdio belongs to its drain runner".into()),
        }
    }

    pub(crate) fn stop_task(
        self,
        dir: &Path,
        process: &LiveProcess,
        id: &str,
        request: &str,
    ) -> Result<(), String> {
        match self {
            Self::Claude => claude::live::stop_task(dir, process, id, request),
            Self::Codex => Err("Codex background task controls are not supported".into()),
        }
    }

    pub(crate) fn normalize_event(self, parser: &mut EventParser, line: &str) -> Event {
        match (self, parser) {
            (Self::Claude, EventParser::Claude(parser)) => claude::normalize_event(parser, line),
            (Self::Codex, EventParser::Codex(parser)) => parser.line(line),
            _ => unreachable!("parser and backend must agree"),
        }
    }

    pub(crate) fn tail_error(self, stderr: &[String], exit_code: Option<i32>) -> String {
        match self {
            Self::Claude => claude::live::tail_error(stderr, exit_code),
            Self::Codex => "Codex app-server disconnected; turn interrupted".into(),
        }
    }

    pub(crate) fn unsupported(
        self,
        any_json: bool,
        stderr: &[String],
        exit_code: Option<i32>,
    ) -> Option<String> {
        match self {
            Self::Claude => claude::live::unsupported(any_json, stderr, exit_code),
            Self::Codex => None,
        }
    }

    pub(crate) fn context_limit(self, model: Option<&str>) -> u64 {
        match self {
            Self::Claude if model.is_some_and(|m| m.contains("[1m]")) => 1_000_000,
            Self::Claude => super::DEFAULT_CONTEXT_LIMIT,
            Self::Codex => 0, // Unknown, never a Claude window.
        }
    }
}

impl EventParser {
    pub(crate) fn new(backend: ChatBackend) -> Self {
        match backend {
            ChatBackend::Claude => Self::Claude(claude::StreamParser::default()),
            ChatBackend::Codex => Self::Codex(codex::Parser::default()),
        }
    }

    pub(crate) fn outcome(
        &self,
        raw: &str,
        exit_code: Option<i32>,
        error: Option<String>,
        cost_base: Option<f64>,
    ) -> TurnOutcome {
        match self {
            Self::Claude(parser) => claude::outcome(parser, raw, exit_code, error, cost_base),
            Self::Codex(parser) => parser.outcome(error),
        }
    }

    pub(crate) fn update_tasks(&self, process: &mut LiveProcess, event: &mut Event) -> bool {
        match self {
            Self::Claude(parser) => claude::update_tasks(parser, process, event),
            Self::Codex(_) => false,
        }
    }

    pub(crate) fn end_turn(&mut self) {
        match self {
            Self::Codex(parser) => *parser = codex::Parser::default(),
            Self::Claude(parser) => {
                parser.created_lanes.clear();
                parser.context_tokens = None;
                parser.context_window = None;
            }
        }
    }
}
