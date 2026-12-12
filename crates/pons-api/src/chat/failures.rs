//! Failure alerts (#244): a command or tool call that fails inside a running
//! turn sends a Pons event up to the chat watching it, without waiting for
//! the turn to end. Design: `docs/design/turn-failure-alerts.md`.
//!
//! - **Sources.** A project's main chat (its entries reach `ponsd` as
//!   `chat` `entry` events from the live turn, see [`Alerts::observe_event`])
//!   and a Pons-started lane agent's run (`ponsd` brings its chat up to date
//!   while it runs and reads each finished run's last lines once, see
//!   [`Alerts::follow_agents`]). Only entries inside a turn count, and a
//!   backgrounded command's `task_end` (#247), which often comes after its
//!   turn.
//! - **Watchers.** A main chat's failures go to the general chat while a
//!   watch includes its project; an agent's go to its project's main chat
//!   while that chat wants events. Each watcher's switch, window and risky
//!   patterns are in its `events.json` ([`FailureFile`]).
//! - **What counts** ([`classify`]): a shell command's non-zero exit, an
//!   error from an MCP tool other than Pons's own, failure text in a
//!   shell command's output, or a background command failing. Routine hiccups (denials, rejected or malformed
//!   calls, the built-in file tools) and text the command went looking for
//!   don't.
//! - **Rate limit** ([`Limiter`]), per receiving watcher (one budget for
//!   all the chats it watches): the first failure, then at most one per
//!   window with a count of what was held back, and a trailing alert when
//!   the window passes with failures held. A risky command's failure
//!   ([`is_risky`]) always goes through.
//! - **Excerpts** are redacted ([`redact`]): secret values in the repo's
//!   scope and anything that looks like a known key format.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::general::{self, WatchEvent};
use super::{ChatEntry, ChatEntryKind, events};

/// The event kind (an event message's `source` includes it).
pub const KIND: &str = "command_failed";
/// The default window: at most one alert per watcher per this many seconds
/// (risky commands aside).
pub const DEFAULT_EVERY_SECS: u64 = 300;
/// The longest window that can be set (a day).
pub const MAX_EVERY_SECS: u64 = 86_400;
/// Commands that look risky, as patterns (see [`is_risky`]): deploys,
/// remote shells and session managers, clusters and infrastructure, service
/// control, production targets.
pub const DEFAULT_RISKY: &[&str] = &[
    "deploy*",
    "rollout",
    "ssh",
    "scp",
    "mosh",
    "ssm",
    "start session",
    "kubectl",
    "helm",
    "terraform apply",
    "terraform destroy",
    "pulumi up",
    "systemctl",
    "launchctl",
    "prod",
    "production",
];
/// How long the command in an alert may be.
const COMMAND_MAX: usize = 160;
/// How long the excerpt of the output may be.
const EXCERPT_MAX: usize = 300;
/// Tool calls remembered per source while waiting for their results.
const CALLS_MAX: usize = 256;

// ---------- settings ----------

fn yes() -> bool {
    true
}

/// A watcher's failure alert settings as stored in its `events.json`
/// (`failures`): only what differs from the defaults.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FailureFile {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_secs: Option<u64>,
    /// Patterns added to [`DEFAULT_RISKY`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risky_add: Vec<String>,
    /// Default patterns taken out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risky_remove: Vec<String>,
}

impl Default for FailureFile {
    fn default() -> Self {
        Self {
            enabled: true,
            every_secs: None,
            risky_add: Vec::new(),
            risky_remove: Vec::new(),
        }
    }
}

/// A watcher's failure alert settings, as `pons chat events` shows them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FailureSettings {
    /// Whether failures inside a watched chat's running turn alert this
    /// chat.
    pub enabled: bool,
    /// At most one alert to this chat per this many seconds, whichever
    /// chat it watches failed; risky commands always go through.
    pub every_secs: u64,
    /// The risky patterns in effect (the defaults, changed by `risky_add`
    /// and `risky_remove`).
    pub risky: Vec<String>,
    pub risky_add: Vec<String>,
    pub risky_remove: Vec<String>,
}

impl Default for FailureSettings {
    fn default() -> Self {
        FailureFile::default().view()
    }
}

/// A change to a watcher's failure alert settings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FailureChange {
    pub on: Option<bool>,
    pub every_secs: Option<u64>,
    pub risky_add: Vec<String>,
    pub risky_remove: Vec<String>,
}

impl FailureChange {
    pub fn is_empty(&self) -> bool {
        self.on.is_none()
            && self.every_secs.is_none()
            && self.risky_add.is_empty()
            && self.risky_remove.is_empty()
    }
}

impl FailureFile {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn view(&self) -> FailureSettings {
        let mut risky: Vec<String> = DEFAULT_RISKY
            .iter()
            .map(|p| p.to_string())
            .filter(|p| !self.risky_remove.contains(p))
            .collect();
        for p in &self.risky_add {
            if !risky.contains(p) {
                risky.push(p.clone());
            }
        }
        FailureSettings {
            enabled: self.enabled,
            every_secs: self.every_secs.unwrap_or(DEFAULT_EVERY_SECS),
            risky,
            risky_add: self.risky_add.clone(),
            risky_remove: self.risky_remove.clone(),
        }
    }

    pub fn apply(&mut self, change: &FailureChange) -> Result<(), String> {
        if let Some(on) = change.on {
            self.enabled = on;
        }
        if let Some(secs) = change.every_secs {
            if secs > MAX_EVERY_SECS {
                return Err(format!(
                    "the failure alert window is at most {MAX_EVERY_SECS} seconds (a day)"
                ));
            }
            self.every_secs = (secs != DEFAULT_EVERY_SECS).then_some(secs);
        }
        for raw in &change.risky_add {
            let p = normalize_pattern(raw)?;
            if let Some(i) = self.risky_remove.iter().position(|x| *x == p) {
                self.risky_remove.remove(i);
            } else if !DEFAULT_RISKY.contains(&p.as_str()) && !self.risky_add.contains(&p) {
                self.risky_add.push(p);
            }
        }
        for raw in &change.risky_remove {
            let p = normalize_pattern(raw)?;
            if let Some(i) = self.risky_add.iter().position(|x| *x == p) {
                self.risky_add.remove(i);
            } else if DEFAULT_RISKY.contains(&p.as_str()) {
                if !self.risky_remove.contains(&p) {
                    self.risky_remove.push(p);
                }
            } else {
                return Err(format!("{raw:?} isn't one of the risky patterns"));
            }
        }
        Ok(())
    }
}

// ---------- risky commands ----------

/// Lower-cased runs of letters and digits.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// A pattern as stored: its words, lower-cased and joined by one space, with
/// a trailing `*` kept (`Start-Session` → `start session`).
pub fn normalize_pattern(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let (body, star) = match raw.strip_suffix('*') {
        Some(body) => (body, true),
        None => (raw, false),
    };
    if body.contains('*') {
        return Err(format!(
            "{raw:?}: a risky pattern may only end with * (a word prefix)"
        ));
    }
    let w = words(body);
    if w.is_empty() {
        return Err(format!("{raw:?} has no words to match"));
    }
    Ok(format!("{}{}", w.join(" "), if star { "*" } else { "" }))
}

fn pattern_matches(pattern: &str, words: &[String]) -> bool {
    let (body, star) = match pattern.strip_suffix('*') {
        Some(body) => (body, true),
        None => (pattern, false),
    };
    let want: Vec<&str> = body.split(' ').filter(|w| !w.is_empty()).collect();
    if want.is_empty() || want.len() > words.len() {
        return false;
    }
    words.windows(want.len()).any(|window| {
        window
            .iter()
            .zip(&want)
            .enumerate()
            .all(|(i, (have, want))| {
                if star && i + 1 == window.len() {
                    have.starts_with(want)
                } else {
                    have == want
                }
            })
    })
}

/// Whether the command (or tool) whose words are `words` matches one of
/// `patterns`: a pattern's words appear next to each other, the last one as
/// a prefix when it ends with `*`.
pub fn is_risky(patterns: &[String], words: &[String]) -> bool {
    patterns.iter().any(|p| pattern_matches(p, words))
}

// ---------- classification ----------

/// How a tool call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// A shell command exited with this code.
    Exit(i32),
    /// The tool returned an error.
    Error,
    /// A shell command exited 0 but printed this failure text.
    Text(&'static str),
    /// A command that went to the background (#247) failed there, with its
    /// exit code when Claude Code said.
    Background(Option<i32>),
}

impl Failed {
    fn describe(&self) -> String {
        match self {
            Failed::Exit(code) => format!("exited {code}"),
            Failed::Background(Some(code)) => format!("exited {code} in the background"),
            Failed::Background(None) => "failed in the background".to_owned(),
            Failed::Error => "returned an error".to_owned(),
            Failed::Text(signal) => format!("exited 0 but printed \"{signal}\""),
        }
    }
}

fn is_shell(tool: &str) -> bool {
    matches!(tool, "Bash" | "shell")
}

/// An MCP tool's server, if `tool` is one (`mcp__<server>__<tool>`).
fn mcp_server(tool: &str) -> Option<&str> {
    tool.strip_prefix("mcp__")?.split("__").next()
}

/// `Exit code N` (optionally after `Error: `) at the start of a shell
/// tool's error result.
fn exit_code(text: &str) -> Option<i32> {
    let t = text.trim_start();
    let t = t.strip_prefix("Error: ").unwrap_or(t);
    let rest = t.strip_prefix("Exit code ")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().filter(|c| *c != 0)
}

/// An error result that's a denial, a rejection or a malformed call rather
/// than something failing.
fn routine_error(text: &str) -> bool {
    let t = text.trim_start();
    let lower = t.to_lowercase();
    t.starts_with("<tool_use_error>")
        || t.starts_with("[Request interrupted")
        || (lower.contains("permission to use") && lower.contains("denied"))
        || lower.contains("doesn't want to proceed")
        || lower.contains("tool use was rejected")
        || lower.contains("was denied")
        || lower.contains("not allowed")
        || lower.contains("isn't allowed")
}

/// Commands that only read or search, whose output may quote failure text
/// from elsewhere.
const READERS: &[&str] = &[
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "ack",
    "cat",
    "bat",
    "head",
    "tail",
    "less",
    "more",
    "sed",
    "awk",
    "jq",
    "yq",
    "find",
    "fd",
    "ls",
    "wc",
    "diff",
    "journalctl",
];
const GIT_READERS: &[&str] = &["log", "show", "diff", "blame", "grep", "reflog"];
/// Words that only prefix the real command.
const PREFIXES: &[&str] = &["sudo", "env", "time", "nice", "command", "exec", "nohup"];

/// Whether any part of the shell command reads or searches rather than
/// runs something, or reads a log (`--log`, `logs`).
fn only_reads(command: &str) -> bool {
    let shell_words: Vec<&str> = command.split_whitespace().collect();
    if shell_words.iter().any(|w| {
        let w = w.trim_start_matches('-');
        w.starts_with("log") && !w.contains('.') && !w.contains('/') && !w.contains('=')
    }) {
        return true;
    }
    command.split(['\n', ';', '|', '&']).any(|segment| {
        let mut it = segment
            .split_whitespace()
            .skip_while(|w| w.contains('=') || PREFIXES.contains(w) || w.starts_with('('));
        let Some(first) = it.next() else {
            return false;
        };
        let name = first.rsplit('/').next().unwrap_or(first);
        if READERS.contains(&name) {
            return true;
        }
        if name == "git" {
            let mut skip_next = false;
            for arg in it {
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if arg == "-C" || arg == "-c" {
                    skip_next = true;
                    continue;
                }
                if arg.starts_with('-') {
                    continue;
                }
                return GIT_READERS.contains(&arg);
            }
        }
        false
    })
}

/// Whether `word` appears in `line` as a whole word (not next to a letter,
/// digit or `_`).
fn whole_word_at(line: &str, word: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find(word) {
        let at = from + i;
        let end = at + word.len();
        let before = line[..at].chars().next_back();
        let after = line[end..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if boundary(before) && boundary(after) {
            out.push(at);
        }
        from = end;
    }
    out
}

/// A capitalized `FAILED` that isn't a zero count (`0 FAILED`, `FAILED: 0`).
fn says_failed(line: &str) -> bool {
    whole_word_at(line, "FAILED").into_iter().any(|at| {
        let before = line[..at].trim_end();
        let zero_before = before.ends_with('0')
            && before[..before.len() - 1]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_digit());
        let after = line[at + "FAILED".len()..].trim_start_matches([':', '=', ' ', '\t']);
        let zero_after = after.starts_with('0')
            && after[1..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_digit());
        !zero_before && !zero_after
    })
}

/// Failure text in a shell command's successful output, if any.
const TEXT_SIGNALS: &[&str] = &[
    "rolled back",
    "rolling back",
    "deploy failed",
    "deployment failed",
];

fn failure_text(command: &str, text: &str) -> Option<&'static str> {
    let command_lower = command.to_lowercase();
    if !command.contains("FAILED") && text.lines().any(says_failed) {
        return Some("FAILED");
    }
    let lower = text.to_lowercase();
    TEXT_SIGNALS
        .iter()
        .find(|s| lower.contains(*s) && !command_lower.contains(*s))
        .copied()
}

/// Whether a tool result is a failure worth an alert, and how it failed.
/// `tool` and `input` are its call's (Claude Code's names).
pub fn classify(tool: &str, input: &Value, is_error: bool, text: &str) -> Option<Failed> {
    if is_shell(tool) {
        if is_error {
            if let Some(code) = exit_code(text) {
                return Some(Failed::Exit(code));
            }
            // No exit code: a denial, a rejection or a malformed call,
            // unless it timed out.
            if !routine_error(text) && text.to_lowercase().contains("timed out") {
                return Some(Failed::Error);
            }
            return None;
        }
        let command = input["command"].as_str().unwrap_or_default();
        if only_reads(command) {
            return None;
        }
        return failure_text(command, text).map(Failed::Text);
    }
    // Pons's own tools report what matters as Pons events already (checks
    // failing, the queue failing); the built-in file tools' errors are the
    // model's bookkeeping.
    match mcp_server(tool) {
        Some(server) if server != "pons" && is_error && !routine_error(text) => Some(Failed::Error),
        _ => None,
    }
}

// ---------- redaction and excerpts ----------

/// Replace anything on a line that looks like a known key format with
/// `[secret:<kind>]`.
fn redact_formats(text: &str) -> String {
    let mut private_key = false;
    text.lines()
        .map(|line| {
            if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY") {
                private_key = true;
            }
            if private_key {
                if line.contains("-----END ") && line.contains("PRIVATE KEY") {
                    private_key = false;
                }
                return "[secret:private key]".to_owned();
            }
            let mut line = line.to_owned();
            for _ in 0..20 {
                let Some((kind, secret)) = pons_engine::detect_secret(&line) else {
                    break;
                };
                if secret.is_empty() || !line.contains(&secret) {
                    break;
                }
                line = line.replace(&secret, &format!("[secret:{kind}]"));
            }
            if pons_engine::detect_secret(&line).is_some() {
                "[secret:excerpt withheld]".to_owned()
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Redact `text` for an alert: `known` replaces the secret values Pons knows
/// (those in the repo's scope, as [`redact`] does), then anything that looks
/// like a known key format goes.
pub fn redact_with(text: &str, known: &dyn Fn(&str) -> String) -> String {
    redact_formats(&known(text))
}

/// Redact `text` for an alert about `repo`: the values of secrets in its
/// scope become `[secret:NAME]` (as in agent logs and `pons secret run`
/// output), and key formats `[secret:<kind>]`.
pub fn redact(repo: &Path, text: &str) -> String {
    redact_scoped(crate::secrets::redact_in_scope(repo, text))
}

fn redact_scoped(result: Result<String, String>) -> String {
    match result {
        Ok(text) => redact_formats(&text),
        Err(_) => "[excerpt withheld: secret redaction unavailable]".to_owned(),
    }
}

/// One line, whitespace collapsed, at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

const NOTABLE: &[&str] = &[
    "error",
    "fail",
    "fatal",
    "rolled back",
    "rolling back",
    "denied",
    "panic",
    "exception",
];

/// The interesting part of a failed result: its lines that mention an
/// error (else its first lines), without the `Exit code N` line, on one
/// line. Not clipped: [`render`] redacts before it clips, so a clip can't
/// cut a secret in half.
fn excerpt(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && exit_code(l).is_none())
        .collect();
    let notable: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let lower = l.to_lowercase();
            NOTABLE.iter().any(|n| lower.contains(n))
        })
        .take(3)
        .collect();
    let picked = if notable.is_empty() {
        lines.into_iter().take(3).collect()
    } else {
        notable
    };
    picked.join(" / ")
}

// ---------- detection ----------

/// A chat whose failures can alert a watcher.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Source {
    /// The repo root.
    pub repo: String,
    /// The lane of the agent; `None` for the project's main chat.
    pub lane: Option<String>,
}

/// A failed tool call in a source chat's running turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub source: Source,
    /// The `tool_result` entry's seq in the source chat's transcript.
    pub seq: u64,
    pub tool: String,
    /// The shell command, or the tool's name (not redacted yet).
    pub command: String,
    /// The words risky patterns are matched against.
    pub words: Vec<String>,
    pub failed: Failed,
    /// The result before redaction and excerpt selection. Keep its line
    /// boundaries so multiline secret values can be redacted intact.
    pub excerpt: String,
}

/// Pairs each source's tool results with their calls.
#[derive(Default)]
pub struct Detector {
    calls: HashMap<Source, Vec<(String, String, Value)>>,
}

impl Detector {
    /// Look at one transcript entry of `source`; a failed tool call inside
    /// a turn comes back.
    pub fn entry(&mut self, source: &Source, entry: &ChatEntry) -> Option<Failure> {
        // A background command the chat ran (never a person's `!` command)
        // ending: it counts in or out of a turn, since it often ends after
        // the turn that started it. The parser makes one per task.
        if let ChatEntryKind::TaskEnd {
            command,
            status,
            exit_code,
            text,
            ..
        } = &entry.entry
        {
            let failed = status == "failed" || exit_code.is_some_and(|c| c != 0);
            if !failed {
                return None;
            }
            return Some(Failure {
                source: source.clone(),
                seq: entry.seq,
                tool: "Bash".to_owned(),
                words: words(command),
                command: command.clone(),
                failed: Failed::Background(exit_code.filter(|c| *c != 0)),
                excerpt: text.clone(),
            });
        }
        entry.turn?;
        match &entry.entry {
            ChatEntryKind::ToolCall { id, name, input } => {
                let calls = self.calls.entry(source.clone()).or_default();
                if calls.len() >= CALLS_MAX {
                    calls.remove(0);
                }
                calls.push((id.clone(), name.clone(), input.clone()));
                None
            }
            ChatEntryKind::ToolResult {
                id,
                name,
                is_error,
                text,
                ..
            } => {
                let call = self.calls.get_mut(source).and_then(|calls| {
                    let i = calls.iter().position(|(i, _, _)| i == id)?;
                    Some(calls.remove(i))
                });
                let (tool, input) = match call {
                    Some((_, name, input)) => (name, input),
                    None => (name.clone()?, Value::Null),
                };
                let failed = classify(&tool, &input, *is_error, text)?;
                let command = match input["command"].as_str() {
                    Some(c) if is_shell(&tool) => c.to_owned(),
                    _ => tool.clone(),
                };
                Some(Failure {
                    source: source.clone(),
                    seq: entry.seq,
                    words: words(&command),
                    command,
                    tool,
                    failed,
                    excerpt: text.clone(),
                })
            }
            ChatEntryKind::TurnEnd { .. } => {
                self.calls.remove(source);
                None
            }
            _ => None,
        }
    }
}

// ---------- rate limit ----------

/// A failure to send, with how many were held back before it.
#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub failure: Failure,
    /// Failures held back for the same watcher (from any chat it watches)
    /// since its last alert.
    pub held_back: u32,
    pub risky: bool,
    /// Sent because the window passed with failures held, not because a
    /// new one came in.
    pub trailing: bool,
}

/// The watcher a source's alerts go to, as the rate limit counts them: a
/// main chat's go to the general chat, an agent's to its project's chat.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WatcherKey {
    General,
    Project(String),
}

impl Source {
    pub fn watcher_key(&self) -> WatcherKey {
        match self.lane {
            None => WatcherKey::General,
            Some(_) => WatcherKey::Project(self.repo.clone()),
        }
    }
}

#[derive(Debug, Default)]
struct Slot {
    last_sent: Option<i64>,
    held: u32,
    latest: Option<(Failure, bool)>,
}

/// The rate limit, one budget per receiving watcher however many chats it
/// watches (times are unix milliseconds).
#[derive(Debug, Default)]
pub struct Limiter {
    slots: HashMap<WatcherKey, Slot>,
}

impl Limiter {
    /// A failure came in: send it now (the watcher's first one, one after
    /// its window, or a risky one), or hold it back and count it.
    pub fn admit(
        &mut self,
        failure: Failure,
        risky: bool,
        every_ms: i64,
        now: i64,
    ) -> Option<Alert> {
        let slot = self.slots.entry(failure.source.watcher_key()).or_default();
        let open = slot.last_sent.is_none_or(|at| now - at >= every_ms);
        if risky || open {
            let held_back = std::mem::take(&mut slot.held);
            slot.latest = None;
            slot.last_sent = Some(now);
            return Some(Alert {
                failure,
                held_back,
                risky,
                trailing: false,
            });
        }
        slot.held += 1;
        slot.latest = Some((failure, risky));
        None
    }

    /// Watchers whose window passed with failures held: their latest held
    /// failure, with the count of the others. A trailing alert uses the
    /// watcher's budget like any other. Quiet watchers are forgotten.
    pub fn due(&mut self, now: i64, every_ms: &dyn Fn(&WatcherKey) -> i64) -> Vec<Alert> {
        let mut out = Vec::new();
        self.slots.retain(|key, slot| {
            let passed = slot.last_sent.is_none_or(|at| now - at >= every_ms(key));
            if !passed {
                return true;
            }
            match slot.latest.take() {
                Some((failure, risky)) if slot.held > 0 => {
                    out.push(Alert {
                        failure,
                        held_back: slot.held - 1,
                        risky,
                        trailing: true,
                    });
                    slot.held = 0;
                    slot.last_sent = Some(now);
                    true
                }
                _ => false,
            }
        });
        out
    }
}

// ---------- watchers and delivery ----------

/// Who an alert goes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Watcher {
    /// The general chat (a watch includes the source's project), in its
    /// current session.
    General { session: u64 },
    /// The project's main chat (the source is one of its agents).
    Project(PathBuf),
}

/// Who watches `source` and its settings there, if it wants failure alerts
/// at all: the watcher's master switch and its failure switch are on (and,
/// for a project chat, it has been used and no wrap-up of a queued exit is
/// going on).
pub fn watcher(source: &Source) -> Option<(Watcher, FailureSettings)> {
    let repo = Path::new(&source.repo);
    match &source.lane {
        None => {
            if general::is_general(repo) {
                return None;
            }
            let (root, session) = general::watching_session(&source.repo)?;
            let settings = events::settings(&root);
            (settings.enabled && settings.failures.enabled)
                .then_some((Watcher::General { session }, settings.failures))
        }
        Some(_) => {
            if !events::wanted(repo) || crate::exit::suppresses_events(repo) {
                return None;
            }
            let settings = events::settings(repo);
            settings
                .failures
                .enabled
                .then(|| (Watcher::Project(repo.to_owned()), settings.failures))
        }
    }
}

/// The alert as one line for its watcher, redacted.
pub fn render(alert: &Alert, redact: &dyn Fn(&str) -> String) -> String {
    let f = &alert.failure;
    let what = if alert.risky {
        "a risky command failed"
    } else {
        "a command failed"
    };
    let command = one_line(&redact(&f.command), COMMAND_MAX);
    let excerpt = one_line(&excerpt(&redact(&f.excerpt)), EXCERPT_MAX);
    let mut text = match &f.source.lane {
        None => format!("{what} in its main chat (seq {})", f.seq),
        Some(lane) => format!(
            "the agent in lane {lane}: {what} (seq {} of its chat)",
            f.seq
        ),
    };
    text.push_str(&format!(": `{command}` {}", f.failed.describe()));
    if !excerpt.is_empty() {
        text.push_str(&format!(": {excerpt}"));
    }
    match (alert.trailing, alert.held_back) {
        (false, 0) => {}
        (false, n) => text.push_str(&format!(" ({n} more held back since the last alert)")),
        (true, 0) => text.push_str(" (held back since the last alert)"),
        (true, n) => text.push_str(&format!(
            " (held back, with {n} more, since the last alert)"
        )),
    }
    let since = f.seq.saturating_sub(1);
    match &f.source.lane {
        None => text.push_str(&format!(
            ". Read it there: pons_chat_log repo={} since={since}",
            f.source.repo
        )),
        Some(lane) => text.push_str(&format!(
            ". Read it there: pons_agent_chat_log repo={} lane={lane} since={since}",
            f.source.repo
        )),
    }
    text
}

/// An alert ready for the batches in `ponsd`.
#[derive(Debug, Clone, PartialEq)]
pub enum Delivery {
    /// For the general chat's batch.
    General(WatchEvent),
    /// One line for a project chat's batch.
    Project { root: PathBuf, text: String },
}

fn delivery(watcher: Watcher, alert: &Alert) -> Delivery {
    let repo = PathBuf::from(&alert.failure.source.repo);
    let text = render(alert, &|t| redact(&repo, t));
    match watcher {
        Watcher::General { session } => Delivery::General(WatchEvent {
            session,
            repo: alert.failure.source.repo.clone(),
            kind: KIND.to_owned(),
            text,
        }),
        Watcher::Project(root) => Delivery::Project { root, text },
    }
}

/// Where `ponsd` is in a followed agent chat.
#[derive(Debug, Clone, PartialEq)]
struct Follow {
    /// The chat's identity (its `created_at`): a fresh chat in the lane
    /// starts its seqs again.
    chat: i64,
    /// The last seq looked at; `None`: catch up quietly next time (its
    /// watcher didn't want alerts, so what happened meanwhile isn't news).
    seq: Option<u64>,
}

/// What `ponsd` keeps between looks: the detector, the rate limit and
/// where it is in each agent's chat.
pub struct Alerts {
    detector: Detector,
    limiter: Limiter,
    /// When following started (unix ms): agent runs older than this are
    /// only primed, so a restart doesn't alert what it already missed.
    started: i64,
    /// Each followed agent chat, by (repo, lane).
    following: HashMap<(String, String), Follow>,
    /// The finished run whose final log was read, by (repo, lane): a run
    /// that started and ended between two looks is still read, once.
    consumed: HashMap<(String, String), String>,
    /// Each watcher's window, as of its last failure.
    every: HashMap<WatcherKey, i64>,
}

impl Alerts {
    pub fn new(now: i64) -> Self {
        Self {
            detector: Detector::default(),
            limiter: Limiter::default(),
            started: now,
            following: HashMap::new(),
            consumed: HashMap::new(),
            every: HashMap::new(),
        }
    }

    /// A failure seen: who wants it, risky or not, and through the limit.
    fn failure(&mut self, failure: Failure, now: i64) -> Option<Delivery> {
        let (watcher, settings) = watcher(&failure.source)?;
        let every_ms = (settings.every_secs as i64).saturating_mul(1000);
        self.every.insert(failure.source.watcher_key(), every_ms);
        let risky = is_risky(&settings.risky, &failure.words);
        let alert = self.limiter.admit(failure, risky, every_ms, now)?;
        Some(delivery(watcher, &alert))
    }

    /// Look at a `ponsd` event: a main chat's transcript entry
    /// (`{"type": "chat", "event": "entry", "repo", "entry"}`).
    pub fn observe_event(&mut self, event: &Value, now: i64) -> Option<Delivery> {
        if event["type"] != "chat" || event["event"] != "entry" {
            return None;
        }
        if !matches!(
            event["entry"]["kind"].as_str(),
            Some("tool_call" | "tool_result" | "turn_end" | "task_end")
        ) {
            return None;
        }
        let repo = event["repo"].as_str()?;
        let entry: ChatEntry = serde_json::from_value(event["entry"].clone()).ok()?;
        let source = Source {
            repo: repo.to_owned(),
            lane: None,
        };
        let failure = self.detector.entry(&source, &entry)?;
        self.failure(failure, now)
    }

    /// Entries from an agent's chat (`source.lane` set), in order.
    pub fn agent_entries(
        &mut self,
        source: &Source,
        entries: &[ChatEntry],
        now: i64,
    ) -> Vec<Delivery> {
        entries
            .iter()
            .filter_map(|e| self.detector.entry(source, e))
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|f| self.failure(f, now))
            .collect()
    }

    /// Follow the agents of `repos` (repo roots whose chat wants events):
    /// bring each running one's chat up to date and look at what's new,
    /// and read the final log of each run that finished since the last
    /// look (also one that started and ended in between).
    pub fn follow_agents(&mut self, repos: &[PathBuf], now: i64) -> Vec<Delivery> {
        use crate::agent_chat::{Since, new_entries, replaced_entries};
        let runs = crate::agents::agent_list(None).unwrap_or_default();
        let mut out = Vec::new();
        let mut looked: Vec<(String, String)> = Vec::new();
        for run in runs {
            let key = (run.repo.clone(), run.lane.clone());
            looked.push(key.clone());
            let followed = self.following.get(&key).cloned();
            let started_ms = run.started_at.saturating_mul(1000);
            // Started since following did: read from its start.
            let new_run = started_ms >= self.started;
            if !run.running {
                let read = self.consumed.get(&key) == Some(&run.id);
                if read || (followed.is_none() && !new_run) {
                    self.consumed.insert(key, run.id.clone());
                    continue;
                }
            }
            let source = Source {
                repo: run.repo.clone(),
                lane: Some(run.lane.clone()),
            };
            let wanted = repos.iter().any(|r| Path::new(&run.repo) == r);
            if !wanted || watcher(&source).is_none() {
                // What happens while nobody wants alerts isn't news later.
                if run.running {
                    let chat = followed.map_or(0, |f| f.chat);
                    self.following.insert(key, Follow { chat, seq: None });
                } else {
                    self.following.remove(&key);
                    self.consumed.insert(key, run.id.clone());
                }
                continue;
            }
            let since = match &followed {
                Some(Follow {
                    chat,
                    seq: Some(seq),
                }) => Since::After {
                    chat: *chat,
                    seq: *seq,
                },
                // A run from before following started, or one whose watcher
                // just started wanting alerts: catch up quietly.
                Some(Follow { seq: None, .. }) => Since::Nothing,
                None if !new_run => Since::Nothing,
                // A new run: what was recorded since it started.
                None => Since::All,
            };
            let Ok(news) = new_entries(&run.repo, &run.lane, since) else {
                // Try again next time from the same place.
                continue;
            };
            let mut entries = news.entries;
            if since == Since::All || news.replaced {
                // A whole chat: only what this run recorded, and nothing
                // from a run older than the follower.
                if new_run {
                    let from = started_ms - events::ATTRIBUTION_SLACK_MS;
                    entries.retain(|e| e.ts >= from);
                } else {
                    entries.clear();
                }
            }
            // A fresh chat replaced the followed one between looks: first
            // what's unread there (its run's final turn) and in any chat
            // that came and went since.
            if news.replaced
                && let Some(Follow {
                    chat,
                    seq: Some(seq),
                }) = &followed
            {
                let mut earlier = replaced_entries(&run.repo, &run.lane, *chat, *seq);
                earlier.append(&mut entries);
                entries = earlier;
            }
            out.extend(self.agent_entries(&source, &entries, now));
            // The cursor outlives the run: a follow-up joining this chat
            // reads on from here, never what was already looked at.
            self.following.insert(
                key.clone(),
                Follow {
                    chat: news.chat,
                    seq: Some(news.last),
                },
            );
            if !run.running {
                self.consumed.insert(key, run.id.clone());
            }
        }
        // Lanes whose agent record went away.
        self.following.retain(|k, _| looked.contains(k));
        self.consumed.retain(|k, _| looked.contains(k));
        out
    }

    /// Trailing alerts for watchers whose window passed with failures held.
    pub fn due(&mut self, now: i64) -> Vec<Delivery> {
        let every = self.every.clone();
        let alerts = self
            .limiter
            .due(now, &|k| every.get(k).copied().unwrap_or(0));
        self.every.retain(|k, _| self.limiter.slots.contains_key(k));
        alerts
            .into_iter()
            .filter_map(|alert| {
                let (watcher, _) = watcher(&alert.failure.source)?;
                Some(delivery(watcher, &alert))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
