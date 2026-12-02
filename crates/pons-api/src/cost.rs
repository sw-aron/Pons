//! Cost per lane: what agent runs cost, attached to landings, reviews and
//! `why`, and summarized by `pons cost`.

use std::collections::BTreeMap;

use pons_core::Landing;
use pons_core::runs::{AgentRunRecord, RunTotals};
use pons_engine::{PonsRepo, Review, WhyOutcome};
use serde::{Deserialize, Serialize};

/// A landing plus what the agent runs on its change cost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandingRuns {
    #[serde(flatten)]
    pub landing: Landing,
    /// `null` when no agent run Pons started worked on this change.
    #[serde(default)]
    pub runs: Option<RunTotals>,
}

/// A review plus what the agent runs on the change cost so far.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewRuns {
    #[serde(flatten)]
    pub review: Review,
    #[serde(default)]
    pub runs: Option<RunTotals>,
}

/// `why` plus agent-run totals for each change it mentions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhyRuns {
    #[serde(flatten)]
    pub why: WhyOutcome,
    /// Change id -> totals, for changes that had agent runs.
    #[serde(default)]
    pub runs: BTreeMap<String, RunTotals>,
}

/// One row of `pons cost`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostGroup {
    /// The lane name, or `agent@model`.
    pub key: String,
    #[serde(flatten)]
    pub totals: RunTotals,
}

/// Result of `pons cost`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostReport {
    pub lane: Option<String>,
    pub since_days: Option<u32>,
    pub total: RunTotals,
    pub by_lane: Vec<CostGroup>,
    pub by_agent: Vec<CostGroup>,
    /// Every run counted, oldest first.
    pub runs: Vec<AgentRunRecord>,
}

fn group(runs: &[AgentRunRecord], key: impl Fn(&AgentRunRecord) -> String) -> Vec<CostGroup> {
    let mut groups: BTreeMap<String, RunTotals> = BTreeMap::new();
    for r in runs {
        groups.entry(key(r)).or_default().add(r);
    }
    let mut out: Vec<CostGroup> = groups
        .into_iter()
        .map(|(key, totals)| CostGroup { key, totals })
        .collect();
    out.sort_by(|a, b| {
        b.totals
            .cost_usd
            .unwrap_or(0.0)
            .total_cmp(&a.totals.cost_usd.unwrap_or(0.0))
            .then(b.totals.total_tokens.cmp(&a.totals.total_tokens))
    });
    out
}

pub(crate) fn report(
    repo: &PonsRepo,
    lane: Option<String>,
    since_days: Option<u32>,
) -> pons_engine::Result<CostReport> {
    let runs = repo.runs_since(since_days, lane.as_deref())?;
    Ok(CostReport {
        total: RunTotals::of(&runs),
        by_lane: group(&runs, |r| r.lane.clone()),
        by_agent: group(&runs, AgentRunRecord::label),
        lane,
        since_days,
        runs,
    })
}
