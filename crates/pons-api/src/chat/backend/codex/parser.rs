use std::collections::{HashMap, HashSet};

use pons_core::runs::RunUsage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::super::{Completion, Event, TurnOutcome};
use crate::chat::ChatEntryKind;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_write_input_tokens: u64,
    pub output_tokens: u64,
}

impl Totals {
    fn difference(&self, base: &Self) -> Option<RunUsage> {
        let input = self.input_tokens.checked_sub(base.input_tokens)?;
        let cached = self
            .cached_input_tokens
            .checked_sub(base.cached_input_tokens)?;
        let written = self
            .cache_write_input_tokens
            .checked_sub(base.cache_write_input_tokens)?;
        Some(RunUsage {
            input_tokens: Some(input.checked_sub(cached)?.checked_sub(written)?),
            cache_read_tokens: Some(cached),
            cache_write_tokens: Some(written),
            output_tokens: Some(self.output_tokens.checked_sub(base.output_tokens)?),
            // Subscription usage has no dollar price. Never turn it into $0.
            cost_usd: None,
            num_turns: Some(1),
        })
    }
}

#[derive(Default)]
pub(crate) struct Parser {
    pub(super) baseline: Option<Totals>,
    pub(super) total: Option<Totals>,
    pub(super) complete: bool,
    pub(super) native_turn: Option<String>,
    pub(super) thread: Option<String>,
    answer: Option<String>,
    error: Option<String>,
    exit_code: Option<i32>,
    context: Option<u64>,
    window: Option<u64>,
    calls: HashMap<String, (String, Value)>,
    started: HashSet<String>,
    completed: HashSet<String>,
    lanes: Vec<String>,
    usage_incomplete: bool,
    steps: Vec<RunUsage>,
}

impl Parser {
    pub(super) fn new(thread: Option<String>, baseline: Option<Totals>) -> Self {
        Self {
            thread,
            baseline,
            ..Self::default()
        }
    }

    pub(crate) fn line(&mut self, line: &str) -> Event {
        let value = serde_json::from_str::<Value>(line).ok();
        let mut event = Event {
            entries: vec![],
            is_json: value.is_some(),
            acknowledgement: None,
            completion: None,
            starts_turn: false,
            native: None,
        };
        let Some(value) = value else {
            return event;
        };
        let p = &value["params"];
        if self
            .thread
            .as_deref()
            .is_some_and(|id| p["threadId"].as_str() != Some(id))
        {
            return event;
        }
        // Never interpret response bodies, arbitrary strings or reasoning as
        // assistant text. Ignore events belonging to another native turn.
        if self
            .native_turn
            .as_deref()
            .is_some_and(|id| p["turnId"].as_str().is_some_and(|other| other != id))
        {
            return event;
        }
        match value["method"].as_str().unwrap_or("") {
            "turn/started" => {
                if self.native_turn.is_none() {
                    self.native_turn = p["turn"]["id"].as_str().map(str::to_owned);
                }
            }
            "thread/tokenUsage/updated" => {
                let usage = &p["tokenUsage"];
                let totals = serde_json::from_value::<Totals>(usage["total"].clone()).ok();
                if totals
                    .as_ref()
                    .zip(self.total.as_ref().or(self.baseline.as_ref()))
                    .is_some_and(|(next, previous)| next.difference(previous).is_none())
                {
                    self.usage_incomplete = true;
                }
                // Price each request separately. A long conversation is not
                // necessarily a long-context request. Ignore repeated totals.
                if let Some(step) = totals
                    .as_ref()
                    .zip(self.total.as_ref().or(self.baseline.as_ref()))
                    .and_then(|(next, prev)| next.difference(prev))
                    && step.total_tokens().unwrap_or(0) > 0
                {
                    self.steps.push(step);
                }
                self.total = totals;
                self.context = usage["last"]["inputTokens"].as_u64();
                self.window = usage["modelContextWindow"].as_u64().filter(|n| *n > 0);
            }
            "thread/compacted" => {
                self.context = None;
                self.window = None;
            }
            "item/started" | "item/completed" => {
                let item = &p["item"];
                let Some(id) = item["id"].as_str() else {
                    return event;
                };
                let done = value["method"] == "item/completed";
                let kind = item["type"].as_str().unwrap_or("");
                if kind == "agentMessage" && done && self.completed.insert(id.into()) {
                    if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                        self.answer = Some(text.into());
                        event
                            .entries
                            .push(ChatEntryKind::Assistant { text: text.into() });
                    }
                } else if matches!(kind, "mcpToolCall" | "commandExecution") {
                    let (name, input) = if kind == "mcpToolCall" {
                        let tool = item["tool"].as_str().unwrap_or("unknown");
                        let name = if item["server"] == "pons" {
                            format!(
                                "mcp__pons__{}",
                                tool.strip_prefix("mcp__pons__").unwrap_or(tool)
                            )
                        } else {
                            format!(
                                "mcp__{}__{tool}",
                                item["server"].as_str().unwrap_or("unknown")
                            )
                        };
                        (name, item["arguments"].clone())
                    } else {
                        (
                            "Bash".into(),
                            json!({"command":item["command"],"cwd":item["cwd"]}),
                        )
                    };
                    if self.started.insert(id.into()) {
                        self.calls.insert(id.into(), (name.clone(), input.clone()));
                        let serialized = input.to_string();
                        let input = if serialized.len() > 4096 {
                            json!({"_truncated":clip(&serialized,4096)})
                        } else {
                            input
                        };
                        event.entries.push(ChatEntryKind::ToolCall {
                            id: id.into(),
                            name: name.clone(),
                            input,
                        });
                    }
                    if done && self.completed.insert(id.into()) {
                        let result = &item["result"];
                        let is_error = item["status"] != "completed"
                            || !item["error"].is_null()
                            || result["isError"] == true
                            || item["exitCode"].as_i64().is_some_and(|code| code != 0);
                        let text = if kind == "commandExecution" {
                            item["aggregatedOutput"].as_str().unwrap_or("").to_owned()
                        } else if !item["error"].is_null() {
                            item["error"].to_string()
                        } else {
                            result["content"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|c| c["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        };
                        if !is_error && let Some((name, input)) = self.calls.get(id) {
                            let key = match name.as_str() {
                                "mcp__pons__pons_lane_new" => Some("name"),
                                "mcp__pons__pons_agent_start" => Some("lane"),
                                _ => None,
                            };
                            if let Some(lane) = key.and_then(|key| input[key].as_str())
                                && !self.lanes.iter().any(|l| l == lane)
                            {
                                self.lanes.push(lane.into());
                            }
                        }
                        event.entries.push(ChatEntryKind::ToolResult {
                            id: id.into(),
                            name: Some(name),
                            is_error,
                            truncated: text.len() > 2000,
                            text: clip(&text, 2000),
                        });
                    }
                }
            }
            "error" => {
                let text = p["error"]["message"]
                    .as_str()
                    .unwrap_or("Codex reported an error")
                    .to_owned();
                if p["willRetry"] != true {
                    self.error = Some(text.clone());
                }
                event.entries.push(ChatEntryKind::Notice { text });
            }
            "turn/completed" => {
                if self
                    .native_turn
                    .as_deref()
                    .is_some_and(|id| p["turn"]["id"].as_str() != Some(id))
                    || self.complete
                {
                    return event;
                }
                self.complete = true;
                self.native_turn = p["turn"]["id"].as_str().map(str::to_owned);
                let status = p["turn"]["status"].as_str().unwrap_or("unknown");
                self.exit_code = Some(if status == "completed" { 0 } else { 1 });
                if status != "completed" {
                    self.error = Some(
                        p["turn"]["error"]["message"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Codex turn {status}")),
                    );
                }
                event.completion = Some(Completion {
                    exit_code: self.exit_code,
                    error: self.error.clone(),
                    cumulative_cost: None,
                });
            }
            _ => {}
        }
        event
    }

    pub(super) fn estimate(&self, model: &str) -> Option<f64> {
        if !self.complete || self.usage_incomplete || self.total.is_none() || self.steps.is_empty()
        {
            return None;
        }
        self.steps.iter().map(|step| price(model, step)).sum()
    }

    pub(crate) fn outcome(&self, error: Option<String>) -> TurnOutcome {
        let usage = if self.complete && !self.usage_incomplete {
            self.total
                .as_ref()
                .zip(self.baseline.as_ref())
                .and_then(|(total, base)| total.difference(base))
                .unwrap_or_default()
        } else {
            RunUsage::default()
        };
        TurnOutcome {
            answer: self.answer.clone(),
            error: error.or(self.error.clone()),
            usage,
            session_id: self.thread.clone(),
            exit_code: self.exit_code,
            created_lanes: self.lanes.clone(),
            context_tokens: self.context,
            context_window: self.window,
            ..Default::default()
        }
    }
}

fn clip(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].into()
}

// Standard API-equivalent USD per million tokens, 30-minute cache writes.
// https://developers.openai.com/api/docs/models/ (checked 2026-12-17).
// app-server input includes cache hits and writes, difference() removes both.
fn price(model: &str, step: &RunUsage) -> Option<f64> {
    let (input, read, write, output) = match model {
        "gpt-6-sol" => (2., 0.2, 2.5, 10.),
        "gpt-6-astra" => (10., 1., 12.5, 50.),
        "gpt-6-luna" => (0.1, 0.01, 0.125, 0.5),
        "gpt-6.1-sol" => (2., 0.1, 2.5, 10.),
        "gpt-6.1-terra" => (1., 0.05, 1.25, 5.),
        "gpt-5.6-luna" if step.cache_write_tokens == Some(0) => (0.2, 0.02, 0., 1.2),
        _ => return None,
    };
    let i = step.input_tokens?;
    let r = step.cache_read_tokens?;
    let w = step.cache_write_tokens?;
    let long = i.checked_add(r)?.checked_add(w)? > 272_000;
    let incoming = i as f64 * input + r as f64 * read + w as f64 * write;
    let outgoing = step.output_tokens? as f64 * output;
    Some(
        (if long {
            incoming * 2. + outgoing * 1.5
        } else {
            incoming + outgoing
        }) / 1_000_000.,
    )
}

#[test]
fn prices_per_request_and_preserves_unknowns() {
    let mut step = RunUsage {
        input_tokens: Some(1000),
        cache_read_tokens: Some(2000),
        cache_write_tokens: Some(100),
        output_tokens: Some(50),
        ..Default::default()
    };
    assert_eq!(price("gpt-6-sol", &step), Some(3150. / 1_000_000.));
    assert_eq!(price("unlisted", &step), None);
    step.input_tokens = Some(270000);
    assert_eq!(price("gpt-6-sol", &step), Some(1082050. / 1_000_000.));
}
