//! Auto-fix lanes: when a lane's checks fail, start a fixer agent in that
//! same lane with the failures in its prompt. It never lands anything; the
//! human (or `pons land --test` again) lands after review.

use std::path::Path;
use std::process::Command;

use pons_core::CheckStatus;
use pons_core::project::{PROJECT_FILE, ProjectConfig};
use pons_engine::TestOutcome;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentRun, SpawnSpec, lane_prompt, lane_runs, lane_scope, spawn_in_lane};
use crate::{Request, decode, dispatch};

/// How much of each failing check's output goes into the prompt.
const OUTPUT_PER_CHECK: usize = 6 * 1024;
/// Cap on all failure output in the prompt.
const OUTPUT_TOTAL: usize = 24 * 1024;

/// Overrides for the fixer; unset fields come from `[fix]` in trunk's
/// `pons.toml`, then the defaults (claude, one attempt per change).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FixOptions {
    pub agent: Option<String>,
    pub model: Option<String>,
}

/// What `--fix` did after the checks ran.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FixStart {
    /// The fixer agent, when one was started.
    pub fix: Option<AgentRun>,
    /// Why no fixer was started although checks failed.
    pub fix_skipped: Option<String>,
}

/// `pons test --fix`: the checks, plus the fixer it started.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestedFix {
    #[serde(flatten)]
    pub test: TestOutcome,
    #[serde(flatten)]
    pub fix: FixStart,
}

/// Run a lane's checks; if any fail, start a fixer agent in the lane.
pub async fn test_fix(repo: &Path, lane: &str, options: &FixOptions) -> Result<TestedFix, String> {
    let test = crate::test(repo, lane).await?;
    let fix = fix_lane(repo, &test, options).await?;
    Ok(TestedFix { test, fix })
}

/// Start a fixer agent for a failed test outcome (nothing if it passed).
pub async fn fix_lane(
    repo: &Path,
    test: &TestOutcome,
    options: &FixOptions,
) -> Result<FixStart, String> {
    if test.passed {
        return Ok(FixStart::default());
    }
    let lane = test.lane.as_str();
    let project = trunk_project(repo).await;
    let policy = &project.fix;
    let agent = options
        .agent
        .clone()
        .or_else(|| policy.agent.clone())
        .unwrap_or_else(|| "claude".to_owned());
    // A model from pons.toml only applies to the agent it was written for.
    let model = options.model.clone().or_else(|| {
        let policy_agent = policy.agent.as_deref().unwrap_or("claude");
        (policy_agent == agent)
            .then(|| policy.model.clone())
            .flatten()
    });
    let max_attempts = policy.max_attempts.unwrap_or(1);

    let view: pons_engine::LaneView = decode(
        dispatch(
            repo,
            Request::Status {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    let attempts = lane_runs(repo, lane)?
        .iter()
        .filter(|r| r.kind == "fix" && r.change_id.as_deref() == Some(&view.lane.change_id))
        .count();
    if attempts >= max_attempts as usize {
        return Ok(FixStart {
            fix: None,
            fix_skipped: Some(format!(
                "this change already had {attempts} auto-fix run(s) (max_attempts = {max_attempts} in [fix] of {PROJECT_FILE}); fix it by hand or raise the limit"
            )),
        });
    }

    let failing: Vec<&str> = test
        .results
        .iter()
        .filter(|r| r.status != CheckStatus::Pass)
        .map(|r| r.name.as_str())
        .collect();
    let body = fix_prompt(&view.lane.intent, test, &project);
    let run = spawn_in_lane(
        repo,
        lane,
        SpawnSpec {
            prompt: lane_prompt(&body, &view.lane.path, &lane_scope(&view)),
            task: format!("fix failing checks: {}", failing.join(", ")),
            agent,
            model,
            kind: "fix".to_owned(),
            effort: None,
            step: Default::default(),
        },
    )
    .await?;
    Ok(FixStart {
        fix: Some(run),
        fix_skipped: None,
    })
}

/// Trunk's `pons.toml` (empty if missing or invalid).
pub(crate) async fn trunk_project(repo: &Path) -> ProjectConfig {
    let Ok(value) = dispatch(repo, Request::Files { lane: None }).await else {
        return ProjectConfig::default();
    };
    let Ok(list) = decode::<pons_engine::FileList>(value) else {
        return ProjectConfig::default();
    };
    let Ok(root) = pons_engine::find_root(repo) else {
        return ProjectConfig::default();
    };
    Command::new("git")
        .args(["show", &format!("{}:{PROJECT_FILE}", list.commit_id)])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| ProjectConfig::parse(&String::from_utf8_lossy(&o.stdout)).ok())
        .unwrap_or_default()
}

fn tail(s: &str, max: usize) -> (&str, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    (&s[start..], true)
}

pub(crate) fn fix_prompt(intent: &str, test: &TestOutcome, project: &ProjectConfig) -> String {
    let mut text = format!(
        "Checks failed on Pons lane {:?} (commit {}). Fix the code so they pass.\n\n\
         The change's intent: {}\n\nFailing checks:\n",
        test.lane,
        &test.commit_id[..12.min(test.commit_id.len())],
        if intent.trim().is_empty() {
            "(none given)"
        } else {
            intent.trim()
        }
    );
    let mut budget = OUTPUT_TOTAL;
    for r in test
        .results
        .iter()
        .filter(|r| r.status != CheckStatus::Pass)
    {
        text.push_str(&format!(
            "\n### {} ({}: {})\n",
            r.name,
            r.status.as_str(),
            r.summary.lines().next().unwrap_or("")
        ));
        if let Some(cmd) = project
            .checks
            .iter()
            .find(|c| c.name == r.name)
            .and_then(|c| c.run.as_deref())
        {
            text.push_str(&format!("Command: `{cmd}`\n"));
        }
        let (out, cut) = tail(r.output.trim_end(), OUTPUT_PER_CHECK.min(budget));
        budget = budget.saturating_sub(out.len());
        if !out.is_empty() {
            text.push_str(&format!(
                "Output{}:\n```\n{out}\n```\n",
                if cut { " (end)" } else { "" }
            ));
        }
    }
    text.push_str(
        "\nFix the code, not the checks: don't edit pons.toml, and don't weaken, skip or delete tests \
         to make them pass. Re-run the failing commands yourself to confirm. Don't land anything. \
         Finish with a short handoff note: what was wrong, what you changed, and anything still failing.",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use pons_core::CheckResult;

    #[test]
    fn prompt_has_failures_and_rules() {
        let result = |name: &str, status, output: &str| CheckResult {
            lane: "l".into(),
            change_id: "c".into(),
            commit_id: "k".into(),
            tree_id: "t".into(),
            parent_id: "p".into(),
            name: name.into(),
            kind: "command".into(),
            status,
            summary: "exit 1".into(),
            output: output.into(),
            tester: "command".into(),
            duration_ms: 1,
            created_at: 1,
        };
        let test = TestOutcome {
            lane: "feat".into(),
            commit_id: "0123456789abcdef".into(),
            config_source: "trunk".into(),
            results: vec![
                result("lint", CheckStatus::Pass, "fine"),
                result("tests", CheckStatus::Fail, &"x".repeat(10_000)),
            ],
            passed: false,
            device: None,
            routing: None,
        };
        let project =
            ProjectConfig::parse("[[check]]\nname = \"tests\"\nrun = \"cargo test\"\n").unwrap();
        let p = fix_prompt("add notes", &test, &project);
        assert!(p.contains("intent: add notes"));
        assert!(p.contains("### tests (fail: exit 1)"));
        assert!(p.contains("Command: `cargo test`"));
        assert!(!p.contains("### lint"));
        assert!(p.contains("Output (end)"));
        assert!(p.len() < 8 * 1024, "output is truncated");
        assert!(p.contains("not the checks"));
    }
}
