//! Coding agents started by Pons: each gets its own lane and runs in the
//! background (Claude Code or Codex, non-interactive), so you can review and
//! land its work later like any other lane.
//!
//! Runs are tracked as JSON files in `~/.pons/agents/`, with the agent's
//! output in a log file next to them. Agents are ordinary processes, not
//! children of the daemon, so they keep running if the CLI or app exits.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::{Request, dispatch};

/// A coding agent run, as recorded when it started plus its live state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    /// The repo root.
    pub repo: String,
    pub lane: String,
    pub lane_path: String,
    /// "claude" or "codex".
    pub agent: String,
    pub model: Option<String>,
    pub task: String,
    pub pid: u32,
    pub log: String,
    /// Unix seconds.
    pub started_at: i64,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// The lane's scope when the agent started; empty means unrestricted.
    #[serde(default)]
    pub scope: Vec<String>,
}

fn agents_dir() -> PathBuf {
    pons_core::registry::pons_home().join("agents")
}

fn key(repo: &str, lane: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    repo.hash(&mut h);
    format!("{:012x}-{lane}", h.finish() & 0xffff_ffff_ffff)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn prompt(task: &str, lane_path: &str, scope: &[String]) -> String {
    let mut text = format!(
        "{task}\n\n\
         You are working in a Pons lane: an isolated checkout at {lane_path}. Make your changes there only. \
         Your edits are recorded automatically; don't commit, push or switch branches. Someone will review \
         and land the change after you finish, so end with a short summary of what you changed and how you \
         checked it. Before you finish, leave a handoff note for whoever picks this lane up next (what's done, \
         what's next, gotchas) with the `pons_note` MCP tool or `pons note <lane> \"...\"`."
    );
    if !scope.is_empty() {
        text.push_str(&format!(
            "\n\nThis lane's scope is: {}. Only change files matching these paths (relative to the lane). \
             Files outside the scope are read-only, and a change that touches them can't land.",
            scope.join(", ")
        ));
    }
    text
}

/// Claude Code settings that allow file edits only inside the scope. With
/// `--permission-mode default` in print mode, any edit not allowed here is
/// refused instead of asked about.
fn claude_scope_settings(scope: &[String]) -> String {
    let allow: Vec<String> = scope
        .iter()
        .flat_map(|glob| {
            ["Edit", "Write", "MultiEdit", "NotebookEdit"]
                .iter()
                .map(move |tool| format!("{tool}({glob})"))
        })
        .collect();
    serde_json::json!({ "permissions": { "allow": allow } }).to_string()
}

/// Create a lane for `task` and start an agent working in it.
pub async fn agent_start(
    repo: &Path,
    lane: &str,
    task: &str,
    agent: &str,
    model: Option<&str>,
) -> Result<AgentRun, String> {
    agent_start_scoped(repo, lane, task, agent, model, &[], false).await
}

/// [`agent_start`] with the lane limited to `scope` (path globs; empty means
/// anything). Claude Code gets permission rules allowing edits only there;
/// both agents are told the scope in their prompt, and files outside it are
/// read-only in the lane either way.
pub async fn agent_start_scoped(
    repo: &Path,
    lane: &str,
    task: &str,
    agent: &str,
    model: Option<&str>,
    scope: &[String],
    exclusive: bool,
) -> Result<AgentRun, String> {
    if task.trim().is_empty() {
        return Err("give the agent a task".into());
    }
    let base: Vec<&str> = match agent {
        "claude" => vec!["claude", "--permission-mode", "acceptEdits"],
        "codex" => vec!["codex", "exec", "--full-auto"],
        other => {
            return Err(format!(
                "unknown agent {other:?} (use \"claude\" or \"codex\")"
            ));
        }
    };
    let actor = match model {
        Some(m) => format!("agent:{agent}@{m}"),
        None => format!("agent:{agent}"),
    };
    let view: pons_engine::LaneView = serde_json::from_value(
        dispatch(
            repo,
            Request::LaneNew {
                name: lane.to_owned(),
                intent: task.trim().to_owned(),
                actor: actor.clone(),
                thread: Some(format!("pons:agent/{lane}")),
                scope: scope.to_vec(),
                exclusive,
            },
        )
        .await?,
    )
    .map_err(|e| e.to_string())?;
    let root = pons_engine::find_root(Path::new(&view.lane.path)).map_err(|e| e.to_string())?;
    let repo_str = root.to_string_lossy().into_owned();

    let dir = agents_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let key = key(&repo_str, lane);
    let log = dir.join(format!("{key}.log"));
    let exit_file = dir.join(format!("{key}.exit"));
    let _ = std::fs::remove_file(&exit_file);
    let log_file = std::fs::File::create(&log).map_err(|e| format!("creating log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

    // The lane's normalized globs, as the engine stored them.
    let scope: Vec<String> = view
        .scope
        .as_ref()
        .map(|s| s.globs.clone())
        .unwrap_or_default();
    let mut argv: Vec<String> = base.iter().map(|s| (*s).to_owned()).collect();
    if agent == "claude" && !scope.is_empty() {
        // Edits outside the scope must be refused, not auto-accepted.
        argv[2] = "default".to_owned();
        argv.push("--settings".to_owned());
        argv.push(claude_scope_settings(&scope));
    }
    if let Some(m) = model {
        argv.push(if agent == "claude" { "--model" } else { "-m" }.to_owned());
        argv.push(m.to_owned());
    }
    if agent == "claude" {
        argv.push("-p".to_owned());
    }
    argv.push(prompt(task.trim(), &view.lane.path, &scope));

    // `sh` waits for the agent and writes its exit code, so status survives
    // this process exiting. Arguments pass through "$@" unquoted-safe.
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg("\"$@\"; echo $? > \"$PONS_AGENT_EXIT\"")
        .arg("sh")
        .args(&argv)
        .current_dir(&view.lane.path)
        .env("PONS_AGENT_EXIT", &exit_file)
        .env("PONS_ACTOR", &actor)
        .env("PONS_THREAD", format!("pons:agent/{lane}"))
        .stdin(Stdio::null())
        .stdout(log_file)
        .stderr(log_err);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let child = command
        .spawn()
        .map_err(|e| format!("could not start {agent}: {e}"))?;

    let run = AgentRun {
        repo: repo_str,
        lane: lane.to_owned(),
        lane_path: view.lane.path,
        agent: agent.to_owned(),
        model: model.map(str::to_owned),
        task: task.trim().to_owned(),
        pid: child.id(),
        log: log.to_string_lossy().into_owned(),
        started_at: now(),
        running: true,
        exit_code: None,
        scope,
    };
    let state = dir.join(format!("{key}.json"));
    std::fs::write(&state, serde_json::to_string_pretty(&run).unwrap())
        .map_err(|e| format!("writing {}: {e}", state.display()))?;
    Ok(run)
}

fn with_live_state(mut run: AgentRun) -> AgentRun {
    let exit_file = Path::new(&run.log).with_extension("exit");
    match std::fs::read_to_string(&exit_file) {
        Ok(code) => {
            run.running = false;
            run.exit_code = code.trim().parse().ok();
        }
        Err(_) => {
            run.running = pid_alive(run.pid);
        }
    }
    run
}

pub(crate) fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Agent runs, newest first; only for one repo if given.
pub fn agent_list(repo: Option<&Path>) -> Result<Vec<AgentRun>, String> {
    let root = match repo {
        Some(p) => Some(
            pons_engine::find_root(p)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned(),
        ),
        None => None,
    };
    let Ok(entries) = std::fs::read_dir(agents_dir()) else {
        return Ok(Vec::new());
    };
    let mut runs: Vec<AgentRun> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| serde_json::from_str::<AgentRun>(&text).ok())
        .filter(|r| root.as_ref().is_none_or(|root| &r.repo == root))
        .map(with_live_state)
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r.started_at));
    Ok(runs)
}

fn find(repo: &Path, lane: &str) -> Result<AgentRun, String> {
    agent_list(Some(repo))?
        .into_iter()
        .find(|r| r.lane == lane)
        .ok_or_else(|| format!("no agent was started in lane {lane:?}"))
}

/// The end of an agent's output (up to `max_bytes`).
pub fn agent_log(repo: &Path, lane: &str, max_bytes: usize) -> Result<AgentLog, String> {
    let run = find(repo, lane)?;
    let bytes = std::fs::read(&run.log).unwrap_or_default();
    let start = bytes.len().saturating_sub(max_bytes);
    Ok(AgentLog {
        output: String::from_utf8_lossy(&bytes[start..]).into_owned(),
        truncated: start > 0,
        run,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLog {
    #[serde(flatten)]
    pub run: AgentRun,
    pub output: String,
    pub truncated: bool,
}

/// Stop a running agent (and anything it started). Its lane and edits stay.
pub fn agent_stop(repo: &Path, lane: &str) -> Result<AgentRun, String> {
    let run = find(repo, lane)?;
    if run.running {
        let _ = Command::new("kill")
            .args(["-TERM", &format!("-{}", run.pid)])
            .stderr(Stdio::null())
            .status();
        let exit_file = Path::new(&run.log).with_extension("exit");
        if !exit_file.exists() {
            let _ = std::fs::write(&exit_file, "143\n");
        }
    }
    Ok(with_live_state(run))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_settings_allow_edits_only_in_scope() {
        let settings: serde_json::Value =
            serde_json::from_str(&claude_scope_settings(&["src/auth/**".to_owned()])).unwrap();
        let allow = settings["permissions"]["allow"].as_array().unwrap();
        assert!(allow.contains(&serde_json::json!("Edit(src/auth/**)")));
        assert!(allow.contains(&serde_json::json!("Write(src/auth/**)")));
        assert!(prompt("t", "/l", &["docs/*.md".to_owned()]).contains("scope is: docs/*.md"));
        assert!(!prompt("t", "/l", &[]).contains("scope"));
    }
}
