//! Agent settings at runtime (#90): what's installed and signed in, what's
//! running, and the resolver every agent start goes through.
//!
//! The settings model and the pure resolution live in
//! `pons_core::agent_settings`; this module adds the machine's state:
//!
//! - [`detect`]: whether each CLI is on `PATH` and signed in (`claude auth
//!   status`, `codex login status`; both local, no network), plus Codex's
//!   cached model list.
//! - [`current_load`]: running agents per subscription, and subscriptions
//!   whose run failed with a usage or rate limit in the last
//!   [`LIMIT_BACKOFF_SECS`].
//! - [`resolve_agent`]: fill in and check a start request (callers: `pons
//!   agent start`, coordinators, the per-lane queue).
//! - [`agent_options`]: everything above for `pons agent config show`, the
//!   `pons_agent_options` MCP tool and Settings › Agents.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use pons_core::agent_settings::{self as settings, Layer};
pub use pons_core::agent_settings::{
    AgentChoice, AgentRequest, AgentSettings, EFFORTS, Load, Preset, ROLES, SUBSCRIPTIONS,
    Subscription,
};
use serde::{Deserialize, Serialize};

use crate::agents::{AgentRun, agent_list};

/// How long a subscription is avoided after a run hit a usage limit.
pub const LIMIT_BACKOFF_SECS: i64 = 15 * 60;

/// One subscription's state on this machine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubscriptionStatus {
    pub name: String,
    /// The CLI (`claude` / `codex`) is on PATH.
    pub installed: bool,
    /// Where it was found.
    pub path: Option<String>,
    /// Signed in, when that could be checked (None: unknown).
    pub signed_in: Option<bool>,
    /// How it's signed in: "claude.ai", "ChatGPT", "API key", ...
    pub auth: Option<String>,
    /// The plan, when the CLI says (Claude: pro, max, ...).
    pub plan: Option<String>,
    /// Models the CLI itself lists (Codex's model cache), for suggestions.
    #[serde(default)]
    pub detected_models: Vec<String>,
    /// Agents running on it now.
    pub running: u32,
    /// A run failed with a usage or rate limit recently: balancing avoids it.
    pub limited: bool,
    /// Unix seconds of that failure.
    pub limited_at: Option<i64>,
}

/// The settings in effect plus each subscription's state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentOptions {
    pub settings: AgentSettings,
    pub status: Vec<SubscriptionStatus>,
    /// Running agents across Pons.
    pub running: u32,
    /// The settings files, global and (when a repo was given) the repo's.
    pub global_file: String,
    pub repo_file: Option<String>,
    /// Valid effort levels and roles, for pickers.
    pub efforts: Vec<String>,
    pub roles: Vec<String>,
    /// How each effort reaches the CLIs.
    pub effort_flags: Vec<String>,
    /// Whether agents can run in a sandbox on this machine (macOS); the
    /// `sandbox` setting does nothing elsewhere.
    pub sandbox_supported: bool,
}

fn which(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    #[cfg(windows)]
    {
        pons_platform::process::find_on_path(bin.as_ref(), Some(&path))
    }
    #[cfg(not(windows))]
    std::env::split_paths(&path)
        .map(|dir| dir.join(bin))
        .find(|p| p.is_file())
}

/// Run a short local status command, giving up after `timeout`. When
/// agents run in a sandbox, so does this: agents can change what these
/// programs read. Nothing, if that can't start.
fn quick(bin: &Path, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    let mut command = match crate::sandbox::for_program(crate::sandbox::Work::Nothing).ok()? {
        Some(sandbox) => sandbox.command(bin).ok()?,
        None => Command::new(bin),
    };
    let mut child = command
        .args(args)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Some((out.status.success(), text))
}

fn codex_models() -> Vec<String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| pons_platform::home_dir().map(|h| h.join(".codex")));
    let Some(home) = home else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(home.join("models_cache.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"].as_str().is_none_or(|v| v == "list"))
        .filter_map(|m| m["slug"].as_str().map(str::to_owned))
        .collect()
}

/// Whether each subscription's CLI is installed and signed in. Runs `claude
/// auth status` and `codex login status` (local only) unless `PONS_AGENT_DETECT=off`.
pub fn detect() -> Vec<SubscriptionStatus> {
    SUBSCRIPTIONS.iter().map(|name| detect_one(name)).collect()
}

/// Where a subscription's CLI is. Under the test guard (#111) a real one
/// counts as not installed.
pub(crate) fn find(name: &str) -> Option<PathBuf> {
    which(name).filter(|p| crate::agent_guard::check(p.as_os_str(), None, None).is_ok())
}

/// [`detect`] for one subscription.
pub(crate) fn detect_one(name: &str) -> SubscriptionStatus {
    let probe = std::env::var("PONS_AGENT_DETECT").map_or(true, |v| v != "off");
    let timeout = Duration::from_secs(5);
    let path = find(name);
    let mut status = SubscriptionStatus {
        name: name.to_owned(),
        installed: path.is_some(),
        path: path.as_ref().map(|p| p.display().to_string()),
        ..Default::default()
    };
    let Some(path) = path.filter(|_| probe) else {
        return status;
    };
    match name {
        "claude" => {
            if let Some((_, text)) = quick(&path, &["auth", "status"], timeout)
                && let Some(json) = text
                    .find('{')
                    .and_then(|i| serde_json::from_str::<serde_json::Value>(text[i..].trim()).ok())
            {
                status.signed_in = json["loggedIn"].as_bool();
                status.auth = json["authMethod"].as_str().map(str::to_owned);
                status.plan = json["subscriptionType"].as_str().map(str::to_owned);
            }
        }
        _ => {
            if let Some((ok, text)) = quick(&path, &["login", "status"], timeout) {
                let signed = ok && text.contains("Logged in");
                status.signed_in = Some(signed);
                if signed {
                    status.auth = Some(if text.contains("ChatGPT") {
                        "ChatGPT".to_owned()
                    } else if text.to_ascii_lowercase().contains("api key") {
                        "API key".to_owned()
                    } else {
                        text.trim().to_owned()
                    });
                }
            }
            status.detected_models = codex_models();
        }
    }
    status
}

/// Text in an agent's output that means it hit a usage or rate limit.
const LIMIT_MARKERS: [&str; 7] = [
    "usage limit",
    "rate limit",
    "rate_limit",
    "ratelimit",
    "you've hit your limit",
    "too many requests",
    "\"429\"",
];

/// Whether a finished run's output ends with a usage or rate limit error.
pub fn hit_limit(run: &AgentRun) -> bool {
    if run.running || run.exit_code == Some(0) {
        return false;
    }
    let Ok(bytes) = std::fs::read(&run.log) else {
        return false;
    };
    let tail = &bytes[bytes.len().saturating_sub(8192)..];
    let text = String::from_utf8_lossy(tail).to_ascii_lowercase();
    LIMIT_MARKERS.iter().any(|m| text.contains(m))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Running agents per subscription, and those limited recently (with when).
fn load_with_times() -> (Load, Vec<(String, i64)>) {
    let mut load = Load::default();
    let mut limited_at: Vec<(String, i64)> = Vec::new();
    let cutoff = now() - LIMIT_BACKOFF_SECS;
    for run in agent_list(None).unwrap_or_default() {
        if run.running {
            *load.running.entry(run.agent.clone()).or_default() += 1;
        } else if let Some(ended) = run.ended_at.filter(|t| *t >= cutoff)
            && hit_limit(&run)
        {
            load.limited.insert(run.agent.clone());
            match limited_at.iter_mut().find(|(s, _)| *s == run.agent) {
                Some((_, t)) => *t = (*t).max(ended),
                None => limited_at.push((run.agent.clone(), ended)),
            }
        }
    }
    for sub in SUBSCRIPTIONS {
        if which(sub).is_none() {
            load.missing.insert(sub.to_owned());
        }
    }
    (load, limited_at)
}

/// What's running now and which subscriptions to avoid, for [`resolve_agent`].
pub fn current_load() -> Load {
    load_with_times().0
}

/// The settings in effect for a repo (its override over the global file),
/// or the global ones.
pub fn agent_settings(repo: Option<&Path>) -> Result<AgentSettings, String> {
    let root = repo.map(pons_engine::find_root).transpose().ok().flatten();
    settings::load(root.as_deref())
}

/// Resolve a start request against the settings and the current load: the
/// subscription, model and effort to use. Call it before starting any agent
/// (`pons agent start`, coordinators, the queue). Errors are meant for
/// people: a disabled subscription, a role it may not serve, an unknown
/// model, effort or preset.
pub fn resolve_agent(repo: Option<&Path>, request: &AgentRequest) -> Result<AgentChoice, String> {
    let s = agent_settings(repo)?;
    settings::resolve(&s, request, &current_load())
}

/// [`resolve_agent`] with the current load adjusted first (the agent
/// queue leaves out the lane's running agent, which a queued one follows).
pub(crate) fn resolve_agent_with(
    repo: Option<&Path>,
    request: &AgentRequest,
    adjust: impl FnOnce(&mut Load),
) -> Result<AgentChoice, String> {
    let s = agent_settings(repo)?;
    let mut load = current_load();
    adjust(&mut load);
    settings::resolve(&s, request, &load)
}

/// The configured subscription, model and effort. General always uses Claude.
pub fn orchestrator_default(root: &Path) -> (String, Option<String>, Option<String>) {
    let s = settings::load(Some(root)).unwrap_or_default();
    if crate::chat::general::is_general(root) && s.orchestrator.subscription != "claude" {
        let sub = s.subscriptions.get("claude");
        return (
            "claude".into(),
            sub.and_then(|s| s.default_model.clone()),
            sub.and_then(|s| s.default_effort.clone()),
        );
    }
    (
        s.orchestrator.subscription,
        s.orchestrator.model,
        s.orchestrator.effort,
    )
}

/// Settings, availability and load: `pons agent config show`, the
/// `pons_agent_options` MCP tool and Settings › Agents.
pub fn agent_options(repo: Option<&Path>) -> Result<AgentOptions, String> {
    let root = repo.map(pons_engine::find_root).transpose().ok().flatten();
    let s = settings::load(root.as_deref())?;
    let (load, limited_at) = load_with_times();
    let status = detect()
        .into_iter()
        .map(|mut st| {
            st.running = load.running.get(&st.name).copied().unwrap_or(0);
            st.limited = load.limited.contains(&st.name);
            st.limited_at = limited_at
                .iter()
                .find(|(n, _)| *n == st.name)
                .map(|(_, t)| *t);
            st
        })
        .collect();
    Ok(AgentOptions {
        settings: s,
        status,
        running: load.total(),
        global_file: settings::global_path().display().to_string(),
        repo_file: root.map(|r| settings::repo_path(&r).display().to_string()),
        efforts: EFFORTS.iter().map(|e| (*e).to_owned()).collect(),
        roles: ROLES.iter().map(|r| (*r).to_owned()).collect(),
        effort_flags: vec![
            "claude: --effort <level>".to_owned(),
            "codex: -c model_reasoning_effort=\"<level>\"".to_owned(),
        ],
        sandbox_supported: pons_platform::confine::SUPPORTED,
    })
}

fn layer_root(repo: Option<&Path>) -> Result<Option<PathBuf>, String> {
    repo.map(|r| pons_engine::find_root(r).map_err(|e| e.to_string()))
        .transpose()
}

/// Set one key (`subscriptions.codex.enabled`, `orchestrator.model`,
/// `presets.quick.effort`, ...) in the global file, or in the repo's
/// override when `repo` is given.
pub fn agent_config_set(
    repo: Option<&Path>,
    key: &str,
    value: &str,
) -> Result<AgentSettings, String> {
    if settings::is_owner_only_key(key) {
        crate::chat::approvals::refuse_owner_only_in_runs(settings::owner_only_key_name(key))?;
    }
    let root = layer_root(repo)?;
    settings::set(
        root.as_deref().map_or(Layer::Global, Layer::Repo),
        key,
        value,
    )
}

/// Remove a key (back to the default); `presets.<name>` removes a preset.
pub fn agent_config_unset(repo: Option<&Path>, key: &str) -> Result<AgentSettings, String> {
    if settings::is_owner_only_key(key) {
        crate::chat::approvals::refuse_owner_only_in_runs(settings::owner_only_key_name(key))?;
    }
    let root = layer_root(repo)?;
    settings::unset(root.as_deref().map_or(Layer::Global, Layer::Repo), key)
}

/// Replace the global settings (Settings › Agents saves the whole form).
pub fn agent_config_save(new: &AgentSettings) -> Result<AgentSettings, String> {
    if new.progress != settings::load(None)?.progress {
        crate::chat::approvals::refuse_owner_only_in_runs("progress heartbeats")?;
    }
    settings::save(new)
}

/// The CLI arguments for an effort level: Claude Code's `--effort`, Codex's
/// `model_reasoning_effort` config override.
pub(crate) fn effort_args(agent: &str, effort: &str) -> Vec<String> {
    match agent {
        "claude" => vec!["--effort".to_owned(), effort.to_owned()],
        "codex" => vec![
            "-c".to_owned(),
            format!("model_reasoning_effort=\"{effort}\""),
        ],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_flags_per_cli() {
        assert_eq!(effort_args("claude", "high"), ["--effort", "high"]);
        assert_eq!(
            effort_args("codex", "max"),
            ["-c", "model_reasoning_effort=\"max\""]
        );
    }

    #[test]
    fn limit_errors_are_recognised() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("run.log");
        std::fs::write(
            &log,
            "{\"type\":\"result\",\"is_error\":true,\"result\":\"You've hit your usage limit · resets 5pm\"}\n",
        )
        .unwrap();
        let mut run: AgentRun = serde_json::from_value(serde_json::json!({
            "repo": "/r", "lane": "l", "lane_path": "/r", "agent": "claude", "model": null,
            "task": "t", "pid": 1, "log": log.display().to_string(), "started_at": 0,
            "running": false, "exit_code": 1
        }))
        .unwrap();
        assert!(hit_limit(&run));
        run.exit_code = Some(0);
        assert!(!hit_limit(&run));
        run.exit_code = Some(1);
        std::fs::write(&log, "compile error\n").unwrap();
        assert!(!hit_limit(&run));
    }
}
