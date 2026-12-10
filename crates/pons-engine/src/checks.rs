//! Checks: shell commands and testing agents that judge one exact change.
//!
//! Running checks is split in three so that long checks never hold the repo:
//!
//! 1. [`PonsRepo::check_plan`] snapshots the lane, reads `pons.toml` and makes
//!    a throwaway git worktree of the change (quick, needs the repo).
//! 2. [`run_checks`] runs every check in that worktree (slow, needs nothing
//!    but the plan, so it can run in any process or thread).
//! 3. [`PonsRepo::record_checks`] stores the results and deletes the worktree.
//!
//! Results are keyed on the change's (tree, parent). Landing requires that
//! exact pair, so editing the lane or moving trunk invalidates old results.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jj_lib::commit::Commit;
use jj_lib::object_id::ObjectId as _;
use pons_core::broker::{self, Injection};
use pons_core::project::{CheckSpec, PROJECT_FILE, ProjectConfig};
use pons_core::{CheckResult, CheckStatus};
use pons_platform::confine::Sandbox;
use pons_platform::process::Tree;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, io_err};
use crate::repo::{PonsRepo, now};

/// How much of a check's output is kept.
const OUTPUT_TAIL: usize = 8 * 1024;
/// How much of the diff a testing agent is given inline.
const AGENT_DIFF_LIMIT: usize = 50 * 1024;

/// Everything [`run_checks`] needs, with no reference to the repo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckPlan {
    pub lane: String,
    pub change_id: String,
    pub commit_id: String,
    pub tree_id: String,
    pub parent_id: String,
    pub intent: String,
    /// The throwaway checkout the checks run in.
    pub workdir: PathBuf,
    /// The repo root, for cleaning up the worktree.
    pub root: PathBuf,
    /// Where the checks came from: "trunk" or "lane" (when trunk has no
    /// `pons.toml` yet).
    pub config_source: String,
    pub checks: Vec<CheckSpec>,
    /// `git diff parent commit`, capped for agent prompts.
    pub diff: String,
    pub diff_truncated: bool,
    /// Secret names from trunk's `[secrets] needs`: command checks get
    /// them injected (values are read when the checks run, never stored).
    #[serde(default)]
    pub secrets_needed: Vec<String>,
    /// The compiler cache's environment for its commands (sccache, when
    /// the build cache is on; see [`crate::build_cache::prepare_checks`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cache_env: Vec<(String, String)>,
}

/// Result of `pons test`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestOutcome {
    pub lane: String,
    pub commit_id: String,
    pub config_source: String,
    pub results: Vec<CheckResult>,
    pub passed: bool,
    /// The device the command checks ran on (#134); absent when they ran here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Whether the checks ran in the sandbox (Settings › Agents). A testing
    /// agent on Codex keeps Codex's own sandbox instead.
    #[serde(default)]
    pub sandboxed: bool,
    /// How the checks were routed: the rule that picked the device, or why
    /// they ran here instead (absent with no rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<String>,
}

impl PonsRepo {
    /// `pons.toml` as of a commit; empty config if the file isn't there.
    pub fn project_config_at(&self, commit: &str) -> Result<ProjectConfig> {
        match self.project_text_at(commit)? {
            Some(text) => ProjectConfig::parse(&text).map_err(|e| Error::Invalid(e.0)),
            None => Ok(ProjectConfig::default()),
        }
    }

    fn project_text_at(&self, commit: &str) -> Result<Option<String>> {
        let spec = format!("{commit}:{PROJECT_FILE}");
        if !git_ok(&self.root, &["cat-file", "-e", &spec]) {
            return Ok(None);
        }
        git_output(&self.root, &["show", &spec]).map(Some)
    }

    /// Prepare to test a lane's current change.
    pub async fn check_plan(&self, lane_name: &str) -> Result<CheckPlan> {
        let (repo, commit, lane) = self.lane_commit(lane_name).await?;
        if commit.tree().has_conflict() {
            return Err(Error::Invalid(format!(
                "lane {lane_name:?} has conflicts; resolve them before testing"
            )));
        }
        let trunk = self.trunk_commit(&repo).await?;
        let commit_id = commit.id().hex();
        let parent_id = first_parent(&commit)?;
        let tree_id = tree_of(&self.root, &commit_id)?;
        if tree_id == tree_of(&self.root, &parent_id)? {
            return Err(Error::Invalid(format!(
                "lane {lane_name:?} has no changes to test (its change is empty; edit files in the lane first)"
            )));
        }
        let mut config_source = "trunk";
        let mut project = self.project_config_at(&trunk.id().hex())?;
        // Only trunk decides which secrets checks get; a lane can't ask for more.
        let secrets_needed = project.secrets.needs.clone();
        if project.checks.is_empty() {
            // Bootstrapping: a lane that adds the first pons.toml can test
            // with it. Landing still goes by trunk's.
            let lane_config = self.project_config_at(&commit_id)?;
            if !lane_config.checks.is_empty() {
                project = lane_config;
                config_source = "lane";
            }
        }
        if project.checks.is_empty() {
            return Err(Error::Invalid(format!(
                "no checks configured: add [[check]] entries to {PROJECT_FILE} (see `pons help test`)"
            )));
        }
        let (diff, diff_truncated) = capped(
            git_output(&self.root, &["diff", &parent_id, &commit_id])?,
            AGENT_DIFF_LIMIT,
        );

        let workdir = std::env::temp_dir()
            .join("pons-checks")
            .join(&self.config.borrow().repo_id)
            .join(format!("{lane_name}-{}-{}", std::process::id(), nanos()));
        if let Some(parent) = workdir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(io_err(format!("creating {}", parent.display())))?;
        }
        let workdir_str = workdir.to_string_lossy().into_owned();
        git_output(
            &self.root,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &workdir_str,
                &commit_id,
            ],
        )?;

        Ok(CheckPlan {
            lane: lane_name.to_owned(),
            change_id: commit.change_id().reverse_hex(),
            commit_id,
            tree_id,
            parent_id,
            intent: lane.intent,
            workdir,
            root: self.root.clone(),
            config_source: config_source.to_owned(),
            checks: project.checks,
            diff,
            diff_truncated,
            secrets_needed,
            cache_env: Vec::new(),
        })
    }

    /// Store results from [`run_checks`] and delete the plan's checkout.
    pub fn record_checks(&self, plan: &CheckPlan, results: &[CheckResult]) -> Result<TestOutcome> {
        discard_plan(plan);
        for result in results {
            self.meta.insert_check(result)?;
        }
        Ok(TestOutcome {
            lane: plan.lane.clone(),
            commit_id: plan.commit_id.clone(),
            config_source: plan.config_source.clone(),
            passed: !results.is_empty() && results.iter().all(|r| r.status == CheckStatus::Pass),
            results: results.to_vec(),
            device: None,
            routing: None,
            sandboxed: false,
        })
    }

    /// The latest result of each check for exactly this commit's tree and parent.
    pub fn checks_for_commit(&self, commit: &Commit) -> Result<Vec<CheckResult>> {
        let parent = first_parent(commit)?;
        let tree = tree_of(&self.root, &commit.id().hex())?;
        Ok(self.meta.checks_for(&tree, &parent)?)
    }

    pub(crate) fn passing_checks_for(&self, commit: &Commit) -> Result<Vec<CheckResult>> {
        Ok(self
            .checks_for_commit(commit)?
            .into_iter()
            .filter(|c| c.status == CheckStatus::Pass)
            .collect())
    }

    /// Which configured checks lack a pass on this commit, with why.
    pub(crate) fn unmet_checks(
        &self,
        project: &ProjectConfig,
        commit: &Commit,
    ) -> Result<Vec<String>> {
        let results = self.checks_for_commit(commit)?;
        Ok(project
            .checks
            .iter()
            .filter_map(|spec| match results.iter().find(|r| r.name == spec.name) {
                Some(r) if r.status == CheckStatus::Pass => None,
                Some(r) => Some(format!("{} ({})", spec.name, r.status.as_str())),
                None => Some(format!("{} (not run)", spec.name)),
            })
            .collect())
    }

    /// Refuse to land unless every check passed on this change, on trunk's tip.
    pub(crate) fn enforce_check_gate(
        &self,
        project: &ProjectConfig,
        lane: &str,
        commit: &Commit,
        trunk: &Commit,
    ) -> Result<()> {
        if commit.parent_ids() != [trunk.id().clone()] {
            return Err(Error::ChecksRequired(format!(
                "lane {lane:?} is behind trunk, so its results don't cover what would land; run `pons sync {lane}` then `pons test {lane}` (or `pons land --test {lane}`)"
            )));
        }
        let unmet = self.unmet_checks(project, commit)?;
        if unmet.is_empty() {
            Ok(())
        } else {
            Err(Error::ChecksRequired(format!(
                "{} for lane {lane:?}; run `pons test {lane}` (or `pons land --test {lane}`)",
                unmet.join(", ")
            )))
        }
    }
}

/// Delete a plan's throwaway checkout. Safe to call more than once.
pub fn discard_plan(plan: &CheckPlan) {
    let workdir = plan.workdir.to_string_lossy().into_owned();
    let _ = git_output(&plan.root, &["worktree", "remove", "--force", &workdir]);
    let _ = std::fs::remove_dir_all(&plan.workdir);
    let _ = git_output(&plan.root, &["worktree", "prune"]);
}

/// Run every check in the plan, one after another. Never fails: a check
/// that can't run is recorded as [`CheckStatus::Error`].
pub fn run_checks(plan: &CheckPlan) -> Vec<CheckResult> {
    run_checks_in(plan, None)
}

/// [`run_checks`], in `sandbox` when there is one (checked, for the plan's
/// checkout). A testing agent on Codex runs in Codex's own sandbox instead:
/// one doesn't start inside another.
pub fn run_checks_in(plan: &CheckPlan, sandbox: Option<&Sandbox>) -> Vec<CheckResult> {
    plan.checks
        .iter()
        .map(|spec| run_one(plan, spec, sandbox.filter(|_| !keeps_its_own(spec))))
        .collect()
}

/// Whether a check's agent has a sandbox of its own (Codex's).
fn keeps_its_own(spec: &CheckSpec) -> bool {
    spec.agent_command.is_none() && spec.agent.as_deref() == Some("codex")
}

/// The secrets a check gets: a command check the names in trunk's
/// `[secrets] needs`, a testing agent what was granted to it (or its lane).
fn check_injection(plan: &CheckPlan, spec: &CheckSpec) -> std::result::Result<Injection, String> {
    let repo = Some(plan.root.as_path());
    let secrets = match &spec.run {
        Some(_) => broker::select_named(repo, &plan.secrets_needed)?,
        None => {
            let actor = agent_tester(spec);
            broker::select(
                repo,
                &broker::Who {
                    actor: &actor,
                    lane: Some(&plan.lane),
                },
            )?
        }
    };
    Injection::load(&secrets)
}

/// `agent:<name>` for a testing agent check.
fn agent_tester(spec: &CheckSpec) -> String {
    let argv = spec.agent_argv().unwrap_or_default();
    format!(
        "agent:{}",
        spec.agent
            .clone()
            .or_else(|| argv.first().cloned())
            .unwrap_or_else(|| "custom".to_owned())
    )
}

fn run_one(plan: &CheckPlan, spec: &CheckSpec, sandbox: Option<&Sandbox>) -> CheckResult {
    let started = Instant::now();
    let injection = check_injection(plan, spec);
    let (status, summary, output, tester) = match (&injection, &spec.run) {
        (Err(e), _) => (
            CheckStatus::Error,
            format!("could not read secrets for this check: {e}"),
            String::new(),
            if spec.run.is_some() {
                "command".to_owned()
            } else {
                agent_tester(spec)
            },
        ),
        (Ok(injection), Some(cmd)) => {
            let finished = shell_command(cmd)
                .and_then(|command| run_captured(plan, spec, command, injection, sandbox));
            let (status, summary, output) = match finished {
                Ok(Finished::Exited(Some(0), output)) => {
                    (CheckStatus::Pass, "exit 0".to_owned(), output)
                }
                Ok(Finished::Exited(code, output)) => (
                    CheckStatus::Fail,
                    match code {
                        Some(code) => format!("exit {code}"),
                        None => "killed by a signal".to_owned(),
                    },
                    output,
                ),
                Ok(Finished::TimedOut(output)) => (
                    CheckStatus::Error,
                    format!("timed out after {}s", spec.timeout().as_secs()),
                    output,
                ),
                Err(err) => (CheckStatus::Error, err, String::new()),
            };
            (status, summary, output, "command".to_owned())
        }
        (Ok(injection), None) => run_agent(plan, spec, injection, sandbox),
    };
    // Whatever a check prints is stored; injected values never are.
    let (summary, output) = match &injection {
        Ok(i) => (i.redact(&summary), i.redact(&output)),
        Err(_) => (summary, output),
    };
    CheckResult {
        lane: plan.lane.clone(),
        change_id: plan.change_id.clone(),
        commit_id: plan.commit_id.clone(),
        tree_id: plan.tree_id.clone(),
        parent_id: plan.parent_id.clone(),
        name: spec.name.clone(),
        kind: spec.kind().to_owned(),
        status,
        summary,
        output,
        tester,
        duration_ms: started.elapsed().as_millis() as u64,
        created_at: now(),
    }
}

fn run_agent(
    plan: &CheckPlan,
    spec: &CheckSpec,
    injection: &Injection,
    sandbox: Option<&Sandbox>,
) -> (CheckStatus, String, String, String) {
    let argv = spec.agent_argv().unwrap_or_default();
    let tester = agent_tester(spec);
    let Some((program, args)) = argv.split_first() else {
        return (
            CheckStatus::Error,
            "no agent command".into(),
            String::new(),
            tester,
        );
    };
    let mut prompt = agent_prompt(plan, spec);
    if !injection.is_empty() {
        prompt.push_str(&broker_prompt(&injection.names()));
    }
    let mut command = Command::new(pons_platform::process::program(program));
    command.args(args.iter().map(|a| a.replace("{prompt}", &prompt)));
    match run_captured(plan, spec, command, injection, sandbox) {
        Ok(Finished::Exited(code, output)) => match parse_verdict(&output) {
            Some((status, summary)) => (status, summary, output, tester),
            None => (
                CheckStatus::Error,
                match code {
                    Some(0) => "agent finished without a PONS-VERDICT line".to_owned(),
                    Some(code) => format!("agent exited {code} without a PONS-VERDICT line"),
                    None => "agent was killed without a PONS-VERDICT line".to_owned(),
                },
                output,
                tester,
            ),
        },
        Ok(Finished::TimedOut(output)) => (
            CheckStatus::Error,
            format!("agent timed out after {}s", spec.timeout().as_secs()),
            output,
            tester,
        ),
        Err(err) => (CheckStatus::Error, err, String::new(), tester),
    }
}

fn agent_prompt(plan: &CheckPlan, spec: &CheckSpec) -> String {
    let mut prompt = format!(
        "You are a testing agent for Pons. Your job is to find out whether one change works, not to improve it.\n\
         \n\
         The current directory is a throwaway checkout of the change. You may run commands, build, run tests, \
         write scratch tests or drive the program headlessly. Nothing you do here is kept. Don't push or touch \
         anything outside this directory.\n\
         \n\
         The change's intent (what it is supposed to do):\n{}\n\
         \n\
         The change (git diff against its parent){}:\n```diff\n{}\n```\n",
        if plan.intent.trim().is_empty() {
            "(none given; infer it from the diff)"
        } else {
            plan.intent.trim()
        },
        if plan.diff_truncated {
            ", cut short; run `git diff HEAD~1` for all of it"
        } else {
            ""
        },
        plan.diff
    );
    if let Some(extra) = &spec.prompt {
        prompt.push_str(&format!(
            "\nInstructions for this check:\n{}\n",
            extra.trim()
        ));
    }
    prompt.push_str(
        "\nCheck that the change does what its intent says and doesn't break anything nearby. \
         End your reply with exactly one line in this form, and nothing after it:\n\
         PONS-VERDICT: pass - <one-sentence summary>\n\
         or\n\
         PONS-VERDICT: fail - <one-sentence reason>\n",
    );
    prompt
}

/// The sentence telling an agent which secrets it has (names only).
pub fn broker_prompt(names: &[String]) -> String {
    format!(
        "\n\nThese secrets are set as environment variables for you: {}. Use them by name (e.g. $NAME); \
         never print, log, echo or write their values into files, since anything you output is recorded.",
        names.join(", ")
    )
}

/// The last `PONS-VERDICT: pass|fail` line, with its summary.
pub(crate) fn parse_verdict(output: &str) -> Option<(CheckStatus, String)> {
    output.lines().rev().find_map(|line| {
        let line = line.trim().trim_matches(|c| c == '*' || c == '`').trim();
        let rest = line.strip_prefix("PONS-VERDICT:")?.trim_start();
        let (word, summary) = rest.split_at(
            rest.find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(rest.len()),
        );
        let status = match word.to_ascii_lowercase().as_str() {
            "pass" => CheckStatus::Pass,
            "fail" => CheckStatus::Fail,
            _ => return None,
        };
        let summary = summary
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | ':' | '—' | '–'))
            .trim()
            .to_owned();
        Some((
            status,
            if summary.is_empty() {
                word.to_ascii_lowercase()
            } else {
                summary
            },
        ))
    })
}

enum Finished {
    /// Exit code (None if killed by a signal) and output tail.
    Exited(Option<i32>, String),
    TimedOut(String),
}

/// Run a command in the plan's checkout with stdout and stderr going to one
/// file, stopping it (and anything it started) at the check's timeout.
fn run_captured(
    plan: &CheckPlan,
    spec: &CheckSpec,
    mut command: Command,
    injection: &Injection,
    sandbox: Option<&Sandbox>,
) -> Result<Finished, String> {
    injection.apply(&mut command);
    crate::build_cache::apply_compiler_cache(&mut command, &plan.cache_env);
    let log_path = plan
        .workdir
        .with_extension(format!("{}.log", sanitize(&spec.name)));
    let env = [
        ("PONS_CHECK".to_owned(), spec.name.clone()),
        ("PONS_LANE".to_owned(), plan.lane.clone()),
        ("PONS_CHANGE".to_owned(), plan.change_id.clone()),
        ("PONS_INTENT".to_owned(), plan.intent.clone()),
    ];
    let finished = run_logged(
        &plan.workdir,
        spec,
        command,
        &env,
        &log_path,
        false,
        sandbox,
    );
    let _ = std::fs::remove_file(&log_path);
    finished
}

/// A check's command line in this machine's shell (`sh -c` but on Windows).
fn shell_command(run: &str) -> Result<Command, String> {
    pons_core::shell::configured()?.command(run)
}

/// Run one command check (`sh -c <run>`) in `workdir` with `env`, writing
/// its output to `log_path` as it goes (appended, and left there, so a
/// caller can stream it). Used by devices (#134), which run a host's
/// command checks in their own checkout. Returns the status, a summary and
/// the output's tail. In `sandbox` when there is one.
pub fn run_command_check(
    workdir: &Path,
    spec: &CheckSpec,
    env: &[(String, String)],
    log_path: &Path,
    sandbox: Option<&Sandbox>,
) -> (CheckStatus, String, String) {
    let Some(cmd) = &spec.run else {
        return (
            CheckStatus::Error,
            "only command checks run on devices".into(),
            String::new(),
        );
    };
    let finished = shell_command(cmd)
        .and_then(|command| run_logged(workdir, spec, command, env, log_path, true, sandbox));
    match finished {
        Ok(Finished::Exited(Some(0), output)) => (CheckStatus::Pass, "exit 0".to_owned(), output),
        Ok(Finished::Exited(code, output)) => (
            CheckStatus::Fail,
            match code {
                Some(code) => format!("exit {code}"),
                None => "killed by a signal".to_owned(),
            },
            output,
        ),
        Ok(Finished::TimedOut(output)) => (
            CheckStatus::Error,
            format!("timed out after {}s", spec.timeout().as_secs()),
            output,
        ),
        Err(err) => (CheckStatus::Error, err, String::new()),
    }
}

fn run_logged(
    workdir: &Path,
    spec: &CheckSpec,
    mut command: Command,
    env: &[(String, String)],
    log_path: &Path,
    append: bool,
    sandbox: Option<&Sandbox>,
) -> Result<Finished, String> {
    let start = if append {
        std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    let log = if append {
        pons_platform::private::append(log_path)
    } else {
        pons_platform::private::create(log_path)
    }
    .map_err(|e| format!("creating log file: {e}"))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("creating log file: {e}"))?;
    command.current_dir(workdir);
    for (k, v) in env {
        command.env(k, v);
    }
    pons_platform::run_env::clear(&mut command);
    let program = command.get_program().to_string_lossy().into_owned();
    if let Some(sandbox) = sandbox {
        command = sandbox.contain(&command)?;
    }
    command.stdin(Stdio::null()).stdout(log).stderr(log_err);
    let mut tree =
        Tree::spawn(&mut command).map_err(|e| format!("could not start {program:?}: {e}"))?;
    let deadline = Instant::now() + spec.timeout();
    let finished = loop {
        match tree.try_wait() {
            Ok(Some(status)) => break Some(status.code()),
            Ok(None) if Instant::now() >= deadline => {
                tree.kill().map_err(|e| {
                    format!(
                        "timed out after {}s and couldn't be stopped, so it may still be running: {e}",
                        spec.timeout().as_secs()
                    )
                })?;
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let left = match tree.kill() {
                    Ok(()) => String::new(),
                    Err(e) => format!(" (and it couldn't be stopped: {e})"),
                };
                return Err(format!("waiting for {program:?}: {e}{left}"));
            }
        }
    };
    let output = read_tail(log_path, start);
    Ok(match finished {
        Some(code) => Finished::Exited(code, output),
        None => Finished::TimedOut(output),
    })
}

/// The last [`OUTPUT_TAIL`] bytes of a file, from `from` on.
fn read_tail(path: &Path, from: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(OUTPUT_TAIL as u64).max(from);
    let _ = file.seek(SeekFrom::Start(start));
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if start > from {
        format!("[... earlier output cut ...]\n{text}")
    } else {
        text
    }
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn capped(mut text: String, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut cut = limit;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    (text, true)
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub(crate) fn first_parent(commit: &Commit) -> Result<String> {
    commit
        .parent_ids()
        .first()
        .map(|id| id.hex())
        .ok_or_else(|| Error::Invalid("change has no parent".into()))
}

/// The git tree id of a commit.
pub(crate) fn tree_of(root: &Path, commit: &str) -> Result<String> {
    git_output(root, &["rev-parse", &format!("{commit}^{{tree}}")]).map(|s| s.trim().to_owned())
}

/// Whether a git command succeeds. Like every command Pons runs, it doesn't
/// get Pons's own input: under `pons mcp` that's the agent's messages, and on
/// Windows git hangs looking at a pipe that's being read.
pub(crate) fn git_ok(dir: &Path, args: &[&str]) -> bool {
    pons_platform::git::command()
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Run git and return stdout, or an error carrying stderr.
pub(crate) fn git_output(dir: &Path, args: &[&str]) -> Result<String> {
    let out = pons_platform::git::command()
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(io_err("running git"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Error::Backend {
            context: "running git",
            message: format!(
                "`git {}` failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        assert_eq!(
            parse_verdict("lots of text\nPONS-VERDICT: pass - all good\n"),
            Some((CheckStatus::Pass, "all good".into()))
        );
        assert_eq!(
            parse_verdict(
                "PONS-VERDICT: pass\n**PONS-VERDICT: FAIL — parser crashes on empty input**"
            ),
            Some((CheckStatus::Fail, "parser crashes on empty input".into()))
        );
        assert_eq!(parse_verdict("PONS-VERDICT: maybe"), None);
        assert_eq!(parse_verdict("no verdict here"), None);
    }
}
