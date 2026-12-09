//! Auto-fix lanes: when a lane's checks fail, start a fixer agent in that
//! same lane with the failures in its prompt. It never lands anything; the
//! human (or `pons land --test` again) lands after review.
//!
//! The same goes for conflicts (#197): when landing or syncing leaves a lane
//! conflicted, `--fix` starts a fixer with both sides' intents, both diffs
//! and the conflicted regions ([`fix_conflicts`]). It only resolves.

use std::path::Path;

use pons_core::CheckStatus;
use pons_core::project::{PROJECT_FILE, ProjectConfig};
use pons_engine::TestOutcome;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentRun, SpawnSpec, lane_prompt, lane_runs, lane_scope, spawn_in_lane};
use crate::{Request, decode, dispatch};

/// The task of every conflict-fixer run. They're `kind: "fix"` runs too,
/// but `max_attempts` counts them apart from check fixers.
pub const CONFLICT_TASK: &str = "resolve conflicts with trunk";
/// Cap on the conflict context in a conflict fixer's prompt.
const CONFLICT_TOTAL: usize = 48 * 1024;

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
    let (agent, model) = fixer_agent(&project, options);
    let view = lane_view(repo, lane).await?;
    if let Some(skipped) = attempts_used(repo, &project, &view, false)? {
        return Ok(skipped);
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
            without_sandbox: false,
        },
    )
    .await?;
    Ok(FixStart {
        fix: Some(run),
        fix_skipped: None,
    })
}

/// Start a fixer agent that resolves a conflicted lane (#197): its prompt
/// has the lane's intent, the intents of the trunk changes it collides
/// with, each conflicted region (base, trunk, lane) and both sides' diffs.
/// It resolves only; landing still goes through checks and review. Nothing
/// is started when the lane has no conflicts or used its attempts.
pub async fn fix_conflicts(
    repo: &Path,
    lane: &str,
    options: &FixOptions,
) -> Result<FixStart, String> {
    let context: pons_engine::ConflictContext = decode(
        dispatch(
            repo,
            Request::ConflictContext {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    if context.files.is_empty() && context.other.is_empty() {
        return Ok(FixStart {
            fix: None,
            fix_skipped: Some(format!("lane {lane:?} has no conflicts to resolve")),
        });
    }
    let project = trunk_project(repo).await;
    let (agent, model) = fixer_agent(&project, options);
    let view = lane_view(repo, lane).await?;
    if let Some(skipped) = attempts_used(repo, &project, &view, true)? {
        return Ok(skipped);
    }
    let paths: Vec<&str> = context
        .files
        .iter()
        .map(|f| f.path.as_str())
        .chain(context.other.iter().map(String::as_str))
        .collect();
    let body = conflict_prompt(&context);
    let run = spawn_in_lane(
        repo,
        lane,
        SpawnSpec {
            prompt: lane_prompt(&body, &view.lane.path, &lane_scope(&view)),
            task: format!("{CONFLICT_TASK}: {}", paths.join(", ")),
            agent,
            model,
            kind: "fix".to_owned(),
            effort: None,
            step: Default::default(),
            without_sandbox: false,
        },
    )
    .await?;
    Ok(FixStart {
        fix: Some(run),
        fix_skipped: None,
    })
}

/// `pons conflicts`: a lane's conflict context, plus the fixer started
/// for it with `fix`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictsReport {
    #[serde(flatten)]
    pub context: pons_engine::ConflictContext,
    #[serde(flatten)]
    pub fix: FixStart,
}

/// A lane's conflicts (see [`pons_engine::ConflictContext`]); with `fix`,
/// also start a fixer agent that resolves them ([`fix_conflicts`]).
pub async fn conflicts(
    repo: &Path,
    lane: &str,
    fix: Option<&FixOptions>,
) -> Result<ConflictsReport, String> {
    let context: pons_engine::ConflictContext = decode(
        dispatch(
            repo,
            Request::ConflictContext {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    let conflicted = !context.files.is_empty() || !context.other.is_empty();
    let fix = match fix {
        Some(options) if conflicted => fix_conflicts(repo, lane, options).await?,
        _ => FixStart::default(),
    };
    Ok(ConflictsReport { context, fix })
}

/// The fixer agent and model: options first, then `[fix]` in trunk's
/// `pons.toml`, then claude.
fn fixer_agent(project: &ProjectConfig, options: &FixOptions) -> (String, Option<String>) {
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
    (agent, model)
}

async fn lane_view(repo: &Path, lane: &str) -> Result<pons_engine::LaneView, String> {
    decode(
        dispatch(
            repo,
            Request::Status {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )
}

/// `Some(skipped)` when this change already had `max_attempts` fixer runs
/// of the kind (conflict fixers and check fixers are counted apart).
fn attempts_used(
    repo: &Path,
    project: &ProjectConfig,
    view: &pons_engine::LaneView,
    conflicts: bool,
) -> Result<Option<FixStart>, String> {
    let max_attempts = project.fix.max_attempts.unwrap_or(1);
    let attempts = lane_runs(repo, &view.lane.name)?
        .iter()
        .filter(|r| {
            r.kind == "fix"
                && r.change_id.as_deref() == Some(&view.lane.change_id)
                && r.task.starts_with(CONFLICT_TASK) == conflicts
        })
        .count();
    if attempts < max_attempts as usize {
        return Ok(None);
    }
    let what = if conflicts { "conflict" } else { "auto-fix" };
    Ok(Some(FixStart {
        fix: None,
        fix_skipped: Some(format!(
            "this change already had {attempts} {what} run(s) (max_attempts = {max_attempts} in [fix] of {PROJECT_FILE}); fix it by hand or raise the limit"
        )),
    }))
}

/// The conflict fixer's instructions and context (see [`fix_conflicts`]).
pub(crate) fn conflict_prompt(context: &pons_engine::ConflictContext) -> String {
    let intent = |text: &str| {
        if text.trim().is_empty() {
            "(none given)".to_owned()
        } else {
            text.trim().to_owned()
        }
    };
    let mut text = format!(
        "Pons lane {:?} conflicts with trunk (now at {}): both changed the same lines. \
         Resolve the conflicts so the result does what both sides meant.\n\n\
         This lane's intent: {}\n",
        context.lane,
        &context.trunk_commit_id[..12.min(context.trunk_commit_id.len())],
        intent(&context.intent),
    );
    let mut changes: Vec<String> = Vec::new();
    for file in &context.files {
        for change in &file.trunk_changes {
            let line = format!(
                "- {}{} ({})",
                change
                    .lane
                    .as_ref()
                    .map(|l| format!("lane {l}: "))
                    .unwrap_or_default(),
                intent(&change.intent),
                &change.commit_id[..12.min(change.commit_id.len())]
            );
            if !changes.contains(&line) {
                changes.push(line);
            }
        }
    }
    if changes.is_empty() {
        text.push_str("Trunk's side: changes that landed after this lane started.\n");
    } else {
        text.push_str("Trunk's side, the changes this lane collides with (newest first):\n");
        text.push_str(&changes.join("\n"));
        text.push('\n');
    }
    let mut budget = CONFLICT_TOTAL;
    for file in &context.files {
        let mut part = format!("\n## {}\n", file.path);
        for (i, hunk) in file.hunks.iter().enumerate() {
            part.push_str(&format!(
                "\nConflict {} of {}:\n- base (before either change):\n```\n{}```\n- trunk:\n```\n{}```\n- this lane:\n```\n{}```\n",
                i + 1,
                file.hunks.len(),
                fenced(&hunk.base),
                fenced(&hunk.trunk),
                fenced(&hunk.lane),
            ));
        }
        if !file.trunk_diff.is_empty() {
            part.push_str(&format!(
                "\nTrunk's diff of this file since the base:\n```diff\n{}```\n",
                fenced(&file.trunk_diff)
            ));
        }
        if !file.lane_diff.is_empty() {
            part.push_str(&format!(
                "\nThis lane's diff of this file since the base:\n```diff\n{}```\n",
                fenced(&file.lane_diff)
            ));
        }
        if part.len() > budget {
            text.push_str(&format!(
                "\n## {}\n(context left out for length; read the file and `pons review {}`)\n",
                file.path, context.lane
            ));
            budget = 0;
            continue;
        }
        budget -= part.len();
        text.push_str(&part);
    }
    if !context.other.is_empty() {
        text.push_str(&format!(
            "\nAlso conflicted (not plain text, or more than two sides): {}\n",
            context.other.join(", ")
        ));
    }
    text.push_str(
        "\nThe files in the lane contain git-style markers (<<<<<<< ======= >>>>>>>) where the sides \
         differ. Edit each conflicted region so it keeps both intents (or the right one, when they \
         truly exclude each other, and say why), and remove every marker. Only resolve the conflicts: \
         no unrelated changes, no refactoring, and don't edit pons.toml. Build or test what you \
         touched if you can. Don't land anything; landing still goes through checks and review. \
         Finish with a short handoff note: how you resolved each conflict and anything you weren't sure of.",
    );
    text
}

/// Text for a fenced block: always ends with a newline.
fn fenced(text: &str) -> String {
    if text.is_empty() || text.ends_with('\n') {
        text.to_owned()
    } else {
        format!("{text}\n")
    }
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
    pons_platform::git::command()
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
            sandboxed: false,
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

    #[test]
    fn conflict_prompt_has_both_sides() {
        let context = pons_engine::ConflictContext {
            lane: "b".into(),
            intent: "say B".into(),
            lane_path: "/tmp/b".into(),
            trunk_commit_id: "0123456789abcdef".into(),
            files: vec![pons_engine::ConflictFile {
                path: "app.txt".into(),
                hunks: vec![pons_engine::ConflictHunk {
                    base: "line two\n".into(),
                    trunk: "A\n".into(),
                    lane: "B".into(),
                }],
                trunk_diff: "-line two\n+A\n".into(),
                lane_diff: "-line two\n+B\n".into(),
                trunk_changes: vec![pons_engine::TrunkChange {
                    commit_id: "fedcba9876543210".into(),
                    lane: Some("a".into()),
                    intent: "say A".into(),
                }],
            }],
            other: vec!["logo.png".into()],
        };
        let p = conflict_prompt(&context);
        assert!(p.contains("This lane's intent: say B"));
        assert!(p.contains("- lane a: say A (fedcba987654)"));
        assert!(p.contains("## app.txt"));
        assert!(p.contains("- trunk:\n```\nA\n```"));
        assert!(p.contains("- this lane:\n```\nB\n```"), "{p}");
        assert!(p.contains("+B"));
        assert!(p.contains("Also conflicted (not plain text, or more than two sides): logo.png"));
        assert!(p.contains("Only resolve the conflicts"));
    }
}
