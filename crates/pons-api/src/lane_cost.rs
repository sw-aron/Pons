//! `pons lane cost`: what lanes cost on disk (lane storage, stage 5,
//! measurement). The engine measures one lane ([`PonsRepo::lane_cost`]);
//! this adds every lane and the totals, and runs the walk off the repo's
//! thread in `ponsd` ([`serve`]).

use std::path::Path;

use pons_engine::{CostTally, LaneCost, PonsRepo};
use serde::{Deserialize, Serialize};

/// Result of [`crate::Request::LaneCost`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaneCostReport {
    pub lanes: Vec<LaneCost>,
    /// Every lane's `total` added up. A size some lane lacks is absent.
    pub total: CostTally,
    /// Every lane's `build_output` added up, likewise.
    pub build_output: CostTally,
    pub tree_state_bytes: u64,
    pub git_index_bytes: u64,
    /// Lanes that couldn't be measured, with why.
    #[serde(default)]
    pub errors: Vec<String>,
    /// The totals leave something out: a lane couldn't be measured, had
    /// entries that couldn't be read, or its build output couldn't be told
    /// apart.
    #[serde(default)]
    pub incomplete: bool,
}

impl LaneCostReport {
    fn new() -> Self {
        LaneCostReport {
            lanes: Vec::new(),
            total: CostTally::empty(),
            build_output: CostTally::empty(),
            tree_state_bytes: 0,
            git_index_bytes: 0,
            errors: Vec::new(),
            incomplete: false,
        }
    }

    fn push(&mut self, cost: LaneCost) {
        self.total.add(&cost.total);
        self.build_output.add(&cost.build_output);
        self.tree_state_bytes += cost.tree_state_bytes.unwrap_or(0);
        self.git_index_bytes += cost.git_index_bytes.unwrap_or(0);
        self.incomplete |= cost.unreadable > 0 || cost.build_output_unknown.is_some();
        self.lanes.push(cost);
    }

    fn failed(&mut self, error: String) {
        self.errors.push(error);
        self.incomplete = true;
    }
}

/// Measure `lane`, or every lane of the repo.
pub fn cost(repo: &PonsRepo, lane: Option<String>) -> Result<LaneCostReport, String> {
    let names: Vec<String> = match lane {
        Some(lane) => vec![lane],
        None => repo
            .lane_records()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|l| l.name)
            .collect(),
    };
    let one = names.len() == 1;
    let mut report = LaneCostReport::new();
    for name in names {
        match repo.lane_cost(&name) {
            Ok(cost) => report.push(cost),
            Err(e) if one => return Err(e.to_string()),
            Err(e) => report.failed(format!("{name}: {e}")),
        }
    }
    Ok(report)
}

/// Run a `lane_cost` request for `ponsd` on a thread of its own with its
/// own repo handle: walking big lanes takes a while, and every other
/// request for the repo waits on the repo's thread.
pub async fn serve(root: &Path, request: crate::Request) -> Result<serde_json::Value, String> {
    let crate::Request::LaneCost { lane } = request else {
        return Err("not a lane_cost request".into());
    };
    let root = root.to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pons-lane-cost".into())
        .spawn(move || {
            let run = || {
                let repo = PonsRepo::open(&root).map_err(|e| e.to_string())?;
                cost(&repo, lane)
            };
            let _ = tx.send(run());
        })
        .map_err(|e| e.to_string())?;
    let report = rx
        .await
        .map_err(|_| "the lane cost thread vanished".to_owned())??;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pons_engine::BlocksShared;

    fn lane(name: &str, private: Option<u64>) -> LaneCost {
        let tally = CostTally {
            files: 1,
            allocated_bytes: Some(4096),
            private_bytes: private,
            ..CostTally::empty()
        };
        LaneCost {
            lane: name.into(),
            path: format!("/l/{name}"),
            filesystem: None,
            blocks_shared: BlocksShared::Unknown,
            total: tally.clone(),
            build_output: tally,
            build_output_paths: Vec::new(),
            build_output_unknown: None,
            tree_state_bytes: None,
            git_index_bytes: None,
            unreadable: 0,
            other_filesystems: 0,
        }
    }

    /// A lane without private sizes leaves the totals' absent, first or
    /// last; measured zero stays zero.
    #[test]
    fn totals_omit_sizes_some_lane_lacks() {
        for unmeasured_first in [true, false] {
            let mut lanes = vec![lane("a", Some(0)), lane("b", None)];
            if unmeasured_first {
                lanes.reverse();
            }
            let mut report = LaneCostReport::new();
            for l in lanes {
                report.push(l);
            }
            assert_eq!(report.total.private_bytes, None, "{unmeasured_first}");
            assert_eq!(report.build_output.private_bytes, None);
            assert_eq!(report.total.allocated_bytes, Some(8192));
            assert_eq!(report.total.files, 2);
        }
        let mut report = LaneCostReport::new();
        report.push(lane("a", Some(0)));
        report.push(lane("b", Some(0)));
        assert_eq!(report.total.private_bytes, Some(0));
        assert!(!report.incomplete);
    }

    /// A lane that couldn't be measured, or whose build output couldn't
    /// be told apart, marks the totals incomplete.
    #[test]
    fn totals_missing_a_lane_are_incomplete() {
        let mut report = LaneCostReport::new();
        report.push(lane("a", Some(1)));
        report.failed("b: gone".into());
        assert!(report.incomplete);

        let mut report = LaneCostReport::new();
        let mut l = lane("a", Some(1));
        l.build_output_unknown = Some("windows".into());
        l.build_output = CostTally::default();
        report.push(l);
        assert!(report.incomplete);
        assert_eq!(report.build_output.allocated_bytes, None);
    }
}
