//! Agent runs recorded against changes (cost per lane). The runs themselves
//! are started and parsed by `pons-api`; the engine only stores and reads them.

use pons_core::runs::{AgentRunRecord, RunTotals};

use crate::error::Result;
use crate::repo::{PonsRepo, now};

impl PonsRepo {
    /// Store a finished agent run (idempotent: same id replaces).
    pub fn record_run(&self, run: &AgentRunRecord) -> Result<()> {
        Ok(self.meta.upsert_run(run)?)
    }

    /// Runs that worked on a change.
    pub fn runs_for_change(&self, change_id: &str) -> Result<Vec<AgentRunRecord>> {
        Ok(self.meta.runs_for_change(change_id)?)
    }

    /// Runs on a change, added up; `None` when there were none.
    pub fn run_totals(&self, change_id: &str) -> Result<Option<RunTotals>> {
        let runs = self.runs_for_change(change_id)?;
        Ok((!runs.is_empty()).then(|| RunTotals::of(&runs)))
    }

    /// Runs started in the last `days` days (all of them if `None`),
    /// optionally in one lane.
    pub fn runs_since(&self, days: Option<u32>, lane: Option<&str>) -> Result<Vec<AgentRunRecord>> {
        let since = days.map_or(0, |d| now() - i64::from(d) * 86_400);
        Ok(self.meta.runs_since(since, lane)?)
    }
}
