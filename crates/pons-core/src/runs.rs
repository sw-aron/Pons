//! Agent runs: what each coding agent Pons started cost (tokens, USD, time).
//!
//! Runs are keyed on the change they worked on, not the lane, so a landing's
//! runs are simply the runs recorded against its change id: no bookkeeping
//! at land time, and reusing a lane name never mixes up two changes.

use serde::{Deserialize, Serialize};

/// One finished agent run, as stored in the metadata database.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRunRecord {
    /// Unique per run (`<repo key>-<lane>-<started_at>`).
    pub id: String,
    pub lane: String,
    /// The lane's change when the run started.
    pub change_id: String,
    /// "claude", "codex", ...
    pub agent: String,
    pub model: Option<String>,
    /// "task" (`pons agent start`) or "fix" (auto-fix after failing checks).
    pub kind: String,
    pub task: String,
    /// Unix seconds.
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    #[serde(flatten)]
    pub usage: RunUsage,
}

/// Token and cost figures reported by the agent. Missing figures are `None`
/// (Codex reports tokens but no cost; plain-text output reports nothing).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// Prompt tokens served from the cache.
    pub cache_read_tokens: Option<u64>,
    /// Prompt tokens written to the cache.
    pub cache_write_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub num_turns: Option<u64>,
}

impl RunUsage {
    /// Every token the run consumed or produced.
    pub fn total_tokens(&self) -> Option<u64> {
        let parts = [
            self.input_tokens,
            self.output_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
        ];
        if parts.iter().all(Option::is_none) {
            None
        } else {
            Some(parts.iter().flatten().sum())
        }
    }

    pub fn is_empty(&self) -> bool {
        self == &RunUsage::default()
    }
}

/// Runs added up, e.g. for one landing or one lane.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunTotals {
    pub runs: usize,
    /// Runs started to fix failing checks.
    pub fix_runs: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    /// Sum of known costs; `None` when no run reported a cost.
    pub cost_usd: Option<f64>,
    /// Runs with tokens but no cost (Codex), so the cost is a lower bound.
    pub runs_without_cost: usize,
    pub duration_ms: u64,
    /// Distinct `agent@model` (or `agent`) labels, in first-seen order.
    pub agents: Vec<String>,
}

impl RunTotals {
    pub fn of<'a>(runs: impl IntoIterator<Item = &'a AgentRunRecord>) -> Self {
        let mut t = RunTotals::default();
        for r in runs {
            t.add(r);
        }
        t
    }

    pub fn add(&mut self, r: &AgentRunRecord) {
        let u = &r.usage;
        self.runs += 1;
        if r.kind == "fix" {
            self.fix_runs += 1;
        }
        self.input_tokens += u.input_tokens.unwrap_or(0);
        self.output_tokens += u.output_tokens.unwrap_or(0);
        self.cache_read_tokens += u.cache_read_tokens.unwrap_or(0);
        self.cache_write_tokens += u.cache_write_tokens.unwrap_or(0);
        self.total_tokens += u.total_tokens().unwrap_or(0);
        match u.cost_usd {
            Some(c) => self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + c),
            None => self.runs_without_cost += 1,
        }
        self.duration_ms += r.duration_ms.unwrap_or(0);
        let label = r.label();
        if !self.agents.contains(&label) {
            self.agents.push(label);
        }
    }

    /// e.g. "cost $0.42, 38k tokens, 6 min (2 runs: claude@opus)".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        match self.cost_usd {
            Some(c) if self.runs_without_cost > 0 => parts.push(format!("est. ${c:.2}+ API cost")),
            Some(c) => parts.push(format!("est. ${c:.2} API cost")),
            None => parts.push("cost unknown".to_owned()),
        }
        parts.push(format!("{} tokens", human_count(self.total_tokens)));
        parts.push(human_duration(self.duration_ms));
        let runs = if self.runs == 1 {
            "1 run".to_owned()
        } else {
            format!("{} runs", self.runs)
        };
        let fixes = if self.fix_runs > 0 {
            format!(", {} auto-fix", self.fix_runs)
        } else {
            String::new()
        };
        format!(
            "{} ({runs}{fixes}: {})",
            parts.join(", "),
            self.agents.join(", ")
        )
    }
}

impl AgentRunRecord {
    /// `agent@model`, or just the agent.
    pub fn label(&self) -> String {
        match &self.model {
            Some(m) => format!("{}@{m}", self.agent),
            None => self.agent.clone(),
        }
    }
}

/// 38412 -> "38k", 1_200_000 -> "1.2M".
pub fn human_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", (n + 500) / 1_000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// 360_000 -> "6 min", 42_000 -> "42 s".
pub fn human_duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..=89 => format!("{secs} s"),
        90..=5399 => format!("{} min", (secs + 30) / 60),
        _ => format!("{:.1} h", secs as f64 / 3600.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_add_up() {
        let a = AgentRunRecord {
            agent: "claude".into(),
            model: Some("opus".into()),
            kind: "task".into(),
            duration_ms: Some(300_000),
            usage: RunUsage {
                input_tokens: Some(30_000),
                output_tokens: Some(8_000),
                cost_usd: Some(0.40),
                ..Default::default()
            },
            ..Default::default()
        };
        let b = AgentRunRecord {
            agent: "codex".into(),
            kind: "fix".into(),
            duration_ms: Some(60_000),
            usage: RunUsage {
                input_tokens: Some(400),
                ..Default::default()
            },
            ..Default::default()
        };
        let t = RunTotals::of([&a, &b]);
        assert_eq!(t.runs, 2);
        assert_eq!(t.fix_runs, 1);
        assert_eq!(t.total_tokens, 38_400);
        assert_eq!(t.runs_without_cost, 1);
        assert_eq!(t.agents, vec!["claude@opus", "codex"]);
        assert_eq!(
            t.summary(),
            "est. $0.40+ API cost, 38k tokens, 6 min (2 runs, 1 auto-fix: claude@opus, codex)"
        );
    }
}
