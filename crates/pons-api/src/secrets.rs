//! `pons secret`: the secrets broker's operations (see
//! [`pons_core::broker`]). They run in the caller's process, never the
//! daemon: values go straight between the keychain and the process that
//! needs them.
//!
//! Nothing here returns a value. The way to use one is
//! `pons secret run -- <cmd>`, which injects it into `<cmd>`'s environment.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::broker::{self, Injection, SecretMeta, SetScope};
use serde::{Deserialize, Serialize};

/// A secret as `pons secret list` shows it: metadata, never the value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretInfo {
    #[serde(flatten)]
    pub meta: SecretMeta,
    /// Whether it's available in the repo the list was made from (`null`
    /// when listed outside a repo).
    pub in_scope: Option<bool>,
    /// Agent runs still going that got an older version (started before the
    /// last rotation). Restart them to give them the new value.
    pub stale_runs: Vec<StaleRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaleRun {
    pub repo: String,
    pub lane: String,
    pub agent: String,
    pub pid: u32,
    /// The version the run got.
    pub version: u32,
}

/// Where `set` and `import-env` put a secret.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScopeArgs {
    /// Make it available in this repo (any path inside it).
    pub repo: Option<PathBuf>,
    /// Make it available everywhere.
    pub global: bool,
}

fn root_of(path: &Path) -> Option<PathBuf> {
    pons_engine::find_root(path).ok()
}

/// `--repo`/`--global`, else: an existing secret keeps its scope, a new one
/// is scoped to the repo `cwd` is in (global outside a repo).
fn resolve_scope(cwd: &Path, name: &str, args: &ScopeArgs) -> Result<SetScope, String> {
    if args.global && args.repo.is_some() {
        return Err("give --repo or --global, not both".into());
    }
    if args.global {
        return Ok(SetScope::Global);
    }
    if let Some(repo) = &args.repo {
        let path = cwd.join(repo);
        let root = pons_engine::find_root(&path).map_err(|e| e.to_string())?;
        return Ok(SetScope::Repo(root));
    }
    if broker::get_meta(name).is_ok() {
        return Ok(SetScope::Keep);
    }
    Ok(match root_of(cwd) {
        Some(root) => SetScope::Repo(root),
        None => SetScope::Global,
    })
}

/// Every secret's metadata, with which runs hold an outdated version.
pub fn secret_list(cwd: &Path) -> Result<Vec<SecretInfo>, String> {
    let root = root_of(cwd);
    let running = crate::agents::running_runs();
    Ok(broker::list()?
        .into_iter()
        .map(|meta| {
            let stale_runs = running
                .iter()
                .filter_map(|r| {
                    let got = r.secrets.iter().find(|s| s.name == meta.name)?;
                    (got.version < meta.version).then(|| StaleRun {
                        repo: r.repo.clone(),
                        lane: r.lane.clone(),
                        agent: r.agent.clone(),
                        pid: r.pid,
                        version: got.version,
                    })
                })
                .collect();
            SecretInfo {
                in_scope: root.as_ref().map(|r| meta.in_scope(Some(r))),
                meta,
                stale_runs,
            }
        })
        .collect())
}

/// Store a secret's value in the keychain (from stdin or an environment
/// variable; never from a command-line argument). Setting an existing
/// secret is a rotation.
pub fn secret_set(
    cwd: &Path,
    name: &str,
    value: &str,
    scope: &ScopeArgs,
    description: Option<&str>,
) -> Result<SecretMeta, String> {
    broker::check_name(name)?;
    let scope = resolve_scope(cwd, name, scope)?;
    if broker::get_meta(name).is_ok() {
        scrub_old_value(name)?;
    }
    broker::set(
        name,
        value.trim_end_matches(['\n', '\r']),
        &scope,
        description,
    )
}

/// Replace a secret's value. Runs started before show as stale.
pub fn secret_rotate(name: &str, value: &str) -> Result<SecretMeta, String> {
    broker::get_meta(name)?;
    scrub_old_value(name)?;
    broker::rotate(name, value.trim_end_matches(['\n', '\r']))
}

/// Delete a secret (value and metadata). False if there was none.
pub fn secret_remove(name: &str) -> Result<bool, String> {
    if broker::get_meta(name).is_err() {
        return Ok(false);
    }
    scrub_old_value(name)?;
    broker::remove(name)
}

/// Before a value leaves the keychain, scrub it from every agent log:
/// afterwards nothing could recognize it.
fn scrub_old_value(name: &str) -> Result<(), String> {
    let meta = broker::get_meta(name)?;
    let old = Injection::load(&[meta])?;
    crate::agents::scrub_all_logs(&old);
    Ok(())
}

/// Refuse grants from agents: an agent must not widen its own access.
fn check_not_agent(actor: Option<&str>) -> Result<(), String> {
    match actor {
        Some(a) if a.starts_with("agent:") => Err(format!(
            "secret grants are made by people; refused for {a} (unset PONS_ACTOR or run it yourself)"
        )),
        _ => Ok(()),
    }
}

/// Grant a secret to `agent:<name>[@model]`, `lane:<name>` or `all-agents`.
/// `actor` is who asks (`$PONS_ACTOR`); agents are refused.
pub fn secret_grant(name: &str, to: &str, actor: Option<&str>) -> Result<SecretMeta, String> {
    check_not_agent(actor)?;
    broker::grant(name, to)
}

/// Remove a grant; runs started from now on don't get the secret.
pub fn secret_revoke(name: &str, from: &str) -> Result<SecretMeta, String> {
    broker::revoke(name, from)
}

/// What `pons secret import-env` did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportOutcome {
    pub file: String,
    /// Names stored in the keychain.
    pub imported: Vec<String>,
    /// Names left alone, with why.
    pub skipped: Vec<ImportSkip>,
    /// Whether the file's values were replaced with references.
    pub replaced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportSkip {
    pub name: String,
    pub reason: String,
}

/// Move a `.env` file's values into the keychain. With `replace`, rewrite
/// the file with `pons-secret:<NAME>` references instead of the values;
/// without it, the file is untouched.
pub fn secret_import_env(
    cwd: &Path,
    file: &Path,
    scope: &ScopeArgs,
    replace: bool,
) -> Result<ImportOutcome, String> {
    let path = cwd.join(file);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    // Scope to the repo holding the file unless told otherwise.
    let scope = if scope.repo.is_none() && !scope.global {
        ScopeArgs {
            repo: path.parent().and_then(root_of),
            global: false,
        }
    } else {
        scope.clone()
    };
    let mut outcome = ImportOutcome {
        file: path.display().to_string(),
        ..Default::default()
    };
    let mut imported_lines = Vec::new();
    for line in broker::parse_env_file(&text) {
        let skip = if line.value.is_empty() {
            Some("empty value")
        } else if line.value == broker::env_reference(&line.key) {
            Some("already a reference")
        } else {
            None
        };
        if let Some(reason) = skip {
            outcome.skipped.push(ImportSkip {
                name: line.key,
                reason: reason.to_owned(),
            });
            continue;
        }
        secret_set(cwd, &line.key, &line.value, &scope, None)?;
        outcome.imported.push(line.key.clone());
        imported_lines.push(line);
    }
    if replace && !imported_lines.is_empty() {
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        for line in &imported_lines {
            let original = &lines[line.index];
            let prefix = if original.trim_start().starts_with("export ") {
                "export "
            } else {
                ""
            };
            lines[line.index] =
                format!("{prefix}{}={}", line.key, broker::env_reference(&line.key));
        }
        let mut new_text = lines.join("\n");
        if text.ends_with('\n') {
            new_text.push('\n');
        }
        std::fs::write(&path, new_text).map_err(|e| format!("writing {}: {e}", path.display()))?;
        outcome.replaced = true;
    }
    Ok(outcome)
}

/// Options for [`secret_run`].
#[derive(Debug, Clone, Default)]
pub struct SecretRunOptions {
    /// The lane the command runs for (matches `lane:` grants).
    pub lane: Option<String>,
    /// Who runs it (`$PONS_ACTOR`); default a person. People get every
    /// secret in scope, agents only what was granted.
    pub actor: Option<String>,
    /// Capture output (redacted) instead of sharing the terminal.
    pub capture: bool,
    /// With `capture`: stop the command after this long.
    pub timeout: Option<std::time::Duration>,
    /// Secrets the owner saved from this chat's request cards (L120) to
    /// give the command, by name. Each must have been saved for where the
    /// caller runs (see [`crate::chat::secrets::take`]); a one-use secret is
    /// spent. Naming any captures the output.
    pub pasted: Vec<String>,
}

/// What `pons secret run` did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretRunOutcome {
    pub exit_code: Option<i32>,
    /// Names injected (never values).
    pub secrets: Vec<String>,
    /// Selected secrets with no value in the keychain.
    pub missing: Vec<String>,
    /// Chat-saved secrets it got (L120), `NAME (#request)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pasted: Vec<String>,
    /// With capture: output with injected values replaced by `[secret:NAME]`.
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

/// Run a command with the caller's secrets as environment variables.
pub fn secret_run(
    cwd: &Path,
    argv: &[String],
    options: &SecretRunOptions,
) -> Result<SecretRunOutcome, String> {
    let (program, args) = argv
        .split_first()
        .ok_or("give a command to run: pons secret run -- <cmd> [args...]")?;
    let root = root_of(cwd);
    let actor = options
        .actor
        .clone()
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| format!("human:{}", pons_platform::user_name()));
    let secrets = broker::select(
        root.as_deref(),
        &broker::Who {
            actor: &actor,
            lane: options.lane.as_deref(),
        },
    )?;
    let mut injection = Injection::load(&secrets)?;
    // Chat-saved secrets go only into a command that names them, and only
    // for the chat, lane or project they were saved for.
    let taken = crate::chat::secrets::take(
        &crate::chat::secrets::Caller::from_env(cwd),
        &options.pasted,
    )?;
    injection.extend(taken.injection);
    let capture = options.capture || !options.pasted.is_empty();
    let mut command = Command::new(pons_platform::process::program(program));
    command.args(args).current_dir(cwd);
    injection.apply(&mut command);
    // A chat's or an agent's: in the sandbox, when their runs are.
    if let Some(sandbox) = crate::sandbox::for_caller(cwd)? {
        command = sandbox.contain(&command)?;
        if !capture {
            // Its output is the caller's; its input isn't for it.
            command.stdout(std::process::Stdio::inherit());
            command.stderr(std::process::Stdio::inherit());
        }
    }
    if !capture {
        let status = command
            .status()
            .map_err(|e| format!("could not run {program}: {e}"))?;
        return Ok(SecretRunOutcome {
            exit_code: status.code(),
            secrets: injection.names(),
            missing: injection.missing.clone(),
            pasted: taken.used,
            stdout: None,
            stderr: None,
        });
    }
    let timeout = options
        .timeout
        .unwrap_or(std::time::Duration::from_secs(600));
    let (code, stdout, stderr) = crate::ask::run_command_with_timeout(command, timeout)?;
    Ok(SecretRunOutcome {
        exit_code: code,
        secrets: injection.names(),
        missing: injection.missing.clone(),
        pasted: taken.used,
        stdout: Some(injection.redact(&stdout)),
        stderr: Some(injection.redact(&stderr)),
    })
}

/// Redact every secret value in scope for `repo` from `text`.
pub(crate) fn redact_in_scope(repo: &Path, text: &str) -> Result<String, String> {
    let root = root_of(repo);
    let secrets = broker::select_in_scope(root.as_deref())?;
    Ok(Injection::load(&secrets)?.redact(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_cannot_grant() {
        assert!(check_not_agent(Some("agent:claude")).is_err());
        assert!(check_not_agent(Some("human:aron")).is_ok());
        assert!(check_not_agent(None).is_ok());
    }
}
