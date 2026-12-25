//! Evidence of protected local landing attempts, never reusable grants.
//! Claims and receipt updates use the owning chat's existing atomic writer.
use super::{
    ChatState, approvals::Approval, new_session_id, now_ms, root_string, threads::fingerprint,
    update,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

const KEEP: usize = 16;
const UNKNOWN: &str = "Landing outcome uncertain. Check the recorded change before retrying.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub(super) enum Outcome {
    Unverified,
    RecordedLocally { commit_id: String, verified_ms: i64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    attempt: String,
    conversation: String,
    target: String,
    lane: String,
    change: String,
    plan: String,
    approval_ids: Vec<u64>,
    claimed_ms: i64,
    outcome: Outcome,
}

fn valid_hash(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && value.bytes().any(|b| b != b'0')
}

impl Receipt {
    pub(super) fn prepare(
        root: &Path,
        repo: &Path,
        card: &Approval,
        prior: Option<&Self>,
    ) -> Result<Self, String> {
        let input = &card.input;
        let project =
            pons_engine::find_root(repo).map_err(|_| "Cannot verify landing repository")?;
        let lane = input["lane"].as_str().ok_or("Missing landing lane")?;
        let change = input["change_id"]
            .as_str()
            .ok_or("Missing landing change")?;
        let mut next = Self {
            attempt: prior
                .map_or_else(|| fingerprint(&new_session_id()), |old| old.attempt.clone()),
            conversation: fingerprint(&root_string(root)),
            target: fingerprint(&root_string(&project)),
            lane: fingerprint(lane),
            change: fingerprint(change),
            plan: fingerprint(
                &serde_json::json!([input["version"], input["trunk_commit_id"]]).to_string(),
            ),
            approval_ids: prior.map_or_else(Vec::new, |old| old.approval_ids.clone()),
            claimed_ms: prior.map_or_else(now_ms, |old| old.claimed_ms),
            outcome: Outcome::Unverified,
        };
        if prior.is_some_and(|old| old != &next)
            || next.approval_ids.contains(&card.id)
            || next.approval_ids.len() >= 2
        {
            return Err("Landing target or plan changed. Review the operation again.".into());
        }
        next.approval_ids.push(card.id);
        Ok(next)
    }

    pub(super) fn record(&self, state: &mut ChatState, prior: Option<&Self>) -> Result<(), String> {
        if self.conversation != fingerprint(&state.repo) {
            return Err(UNKNOWN.into());
        }
        let rows = &mut state.landing_receipts;
        if let Some(old) = prior {
            let row = rows.iter_mut().find(|r| *r == old).ok_or(UNKNOWN)?;
            *row = self.clone();
        } else {
            if rows.iter().any(|r| r.attempt == self.attempt) {
                return Err(UNKNOWN.into());
            }
            rows.insert(0, self.clone());
            if rows.len() > KEEP {
                state.landing_history_truncated = true;
                rows.truncate(KEEP);
            }
        }
        Ok(())
    }

    pub(super) fn check_target(&self, repo: &Path, lane: &str) -> Result<(), String> {
        let project = pons_engine::find_root(repo).map_err(|_| "Cannot verify landing target")?;
        if self.target != fingerprint(&root_string(&project)) || self.lane != fingerprint(lane) {
            return Err("Landing target changed. Review the operation again.".into());
        }
        Ok(())
    }

    pub(super) fn confirm(
        &self,
        root: &Path,
        repo: &Path,
        result: &pons_engine::LandOutcome,
    ) -> Result<(), String> {
        let project = pons_engine::find_root(repo).map_err(|_| UNKNOWN)?;
        if self.conversation != fingerprint(&root_string(root))
            || self.target != fingerprint(&root_string(&project))
            || self.change != fingerprint(&result.change_id)
            || self.lane != fingerprint(&result.lane)
            || !valid_hash(&result.commit_id)
            || !pons_core::meta::MetaStore::recorded_landing(
                &project.join(pons_core::PONS_DIR).join("pons.db"),
                &result.commit_id,
                &result.change_id,
                &result.lane,
            )
            .map_err(|_| UNKNOWN)?
        {
            return Err(UNKNOWN.into());
        }
        let mut completed = self.clone();
        completed.outcome = Outcome::RecordedLocally {
            commit_id: result.commit_id.clone(),
            verified_ms: now_ms(),
        };
        update(root, |chat| completed.record(&mut chat.state, Some(self))).map_err(|_| UNKNOWN)?;
        Ok(())
    }

    pub(super) fn unverified(&self) -> bool {
        matches!(self.outcome, Outcome::Unverified)
    }

    pub(super) fn valid(&self, scope: &str) -> bool {
        self.conversation == scope
            && (1..=2).contains(&self.approval_ids.len())
            && [
                &self.attempt,
                &self.lane,
                &self.target,
                &self.change,
                &self.plan,
            ]
            .iter()
            .all(|s| s.len() == 64 && valid_hash(s))
            && match &self.outcome {
                Outcome::Unverified => true,
                Outcome::RecordedLocally { commit_id, .. } => valid_hash(commit_id),
            }
    }
}

/// Only the project owner's snapshot has access to this projection. Do not
/// expose receipt internals (plans, lane fingerprints, approval handles).
#[derive(Serialize)]
pub(super) struct Summary<'a> {
    retained: usize,
    pub(super) unverified: usize,
    pub(super) history_truncated: bool,
    #[serde(skip)]
    pub(super) latest: Option<&'a Outcome>,
}

/// Attempts are stored in claim order. Parallel landings can finish in
/// another order, so use confirmation time for the last verified result.
pub(super) fn summary(state: &ChatState) -> Result<Summary<'_>, String> {
    let scope = fingerprint(&state.repo);
    let rows = &state.landing_receipts;
    let mut attempts = std::collections::HashSet::new();
    if rows.len() > KEEP
        || rows
            .iter()
            .any(|r| !r.valid(&scope) || r.target != scope || !attempts.insert(&r.attempt))
    {
        return Err("Cannot verify project landing evidence".into());
    }
    let latest = rows
        .iter()
        .rev()
        .filter_map(|r| match &r.outcome {
            Outcome::RecordedLocally { verified_ms, .. } => Some((*verified_ms, &r.outcome)),
            Outcome::Unverified => None,
        })
        .max_by_key(|(time, _)| *time)
        .map(|(_, result)| result);
    Ok(Summary {
        retained: rows.len(),
        unverified: rows.iter().filter(|r| r.unverified()).count(),
        history_truncated: state.landing_history_truncated,
        latest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt(id: u64) -> Receipt {
        Receipt {
            attempt: fingerprint(&id.to_string()),
            conversation: fingerprint("origin"),
            target: fingerprint("target"),
            lane: fingerprint("lane"),
            change: fingerprint("change"),
            plan: fingerprint("plan"),
            approval_ids: vec![id],
            claimed_ms: 1,
            outcome: Outcome::Unverified,
        }
    }

    #[test]
    fn each_gate_updates_only_its_own_attempt_and_history_is_bounded() {
        let mut state = ChatState {
            repo: "origin".into(),
            ..Default::default()
        };
        let first = receipt(1);
        first.record(&mut state, None).unwrap();
        assert!(first.record(&mut state, None).is_err());
        let mut second = first.clone();
        second.approval_ids.push(2);
        second.record(&mut state, Some(&first)).unwrap();
        assert_eq!(state.landing_receipts, vec![second.clone()]);
        assert!(first.record(&mut state, Some(&first)).is_err());
        let mut wrong = second.clone();
        wrong.conversation = fingerprint("another");
        assert!(wrong.record(&mut state, Some(&second)).is_err());
        for id in 3..=18 {
            receipt(id).record(&mut state, None).unwrap();
        }
        assert!(state.landing_history_truncated);
        assert_eq!(state.landing_receipts.len(), KEEP);
        assert_eq!(state.landing_receipts[0], receipt(18));
        assert!(second.record(&mut state, Some(&second)).is_err());
    }

    #[test]
    fn summary_uses_completion_order_and_retains_uncertainty() {
        let mut state = ChatState {
            repo: "origin".into(),
            ..Default::default()
        };
        let mut first = receipt(1);
        first.target = first.conversation.clone();
        let mut second = receipt(2);
        second.target = first.target.clone();
        let mut third = receipt(3);
        third.target = first.target.clone();
        first.outcome = Outcome::RecordedLocally {
            commit_id: "a".repeat(40),
            verified_ms: 10,
        };
        second.outcome = Outcome::RecordedLocally {
            commit_id: "b".repeat(40),
            verified_ms: 9,
        };
        state.landing_receipts = vec![third, second, first.clone()];
        let view = summary(&state).unwrap();
        assert_eq!(view.latest, Some(&first.outcome));
        assert_eq!(view.unverified, 1);
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            serde_json::json!({
                "retained":3,"unverified":1,"history_truncated":false
            })
        );
        state.landing_receipts.push(first);
        assert!(summary(&state).is_err());
        state.landing_receipts.pop();
        state.landing_receipts[0].target = fingerprint("elsewhere");
        assert!(summary(&state).is_err());
        state.landing_receipts[0] = receipt(4);
        state.landing_receipts[0].target = fingerprint("origin");
        state.landing_receipts[0].conversation = fingerprint("different");
        assert!(summary(&state).is_err());
    }

    #[test]
    fn checkpoint_rejects_misbound_or_free_text_evidence() {
        let mut r = receipt(1);
        assert!(r.valid(&fingerprint("origin")));
        assert!(!r.valid(&fingerprint("another")));
        r.outcome = Outcome::RecordedLocally {
            commit_id: "unexpected-text".into(),
            verified_ms: 1,
        };
        assert!(!r.valid(&fingerprint("origin")));
    }
}
