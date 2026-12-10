//! jj-lib needs `UserSettings` for everything (author, op metadata, defaults).
//! Pons builds them from jj's defaults plus the repo's commit identity.
//!
//! The identity is the repo's Pons git account when one is in effect, else
//! what git itself would use in the repo (`git -C <root> config`: the
//! repo's `.git/config`, `includeIf`, global and system config). ponsd keeps
//! repos open for days, so [`IdentityCache`] remembers which files that
//! answer came from and the engine re-reads it when any of them changes
//! (#179).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use jj_lib::config::{ConfigLayer, ConfigSource, StackedConfig};
use jj_lib::settings::UserSettings;
use pons_core::accounts::CommitIdentity;

use crate::error::{Context, Result};

const FALLBACK_NAME: &str = "Pons";
const FALLBACK_EMAIL: &str = "pons@localhost";

/// The identity a repo commits as, plus what to watch to know it's still
/// current.
#[derive(Debug, Clone)]
pub(crate) struct IdentityCache {
    pub(crate) identity: CommitIdentity,
    /// jj's `working-copy.eol-conversion`, where it isn't the default.
    eol: Option<&'static str>,
    stamp: Stamp,
}

impl IdentityCache {
    /// Work out the identity of the repo at `root`, whose config assigns
    /// `account` (see `pons_core::accounts`): the account's name and email,
    /// else git's identity in `root`, else a fallback.
    pub(crate) fn resolve(root: &Path, account: Option<&str>) -> Self {
        let mut watched = vec![pons_core::accounts::path()];
        let account = pons_core::accounts::resolve(account)
            .ok()
            .and_then(|r| r.account);
        let identity = match account {
            Some(a) => CommitIdentity {
                name: a.name,
                email: a.email,
                source: "account".to_owned(),
                origin: Some(a.id),
            },
            None => {
                let (identity, files) = git_identity(root);
                watched.extend(files);
                identity
            }
        };
        Self {
            identity,
            eol: if cfg!(windows) {
                eol_conversion(&git_config(root, "core.autocrlf"))
            } else {
                None
            },
            stamp: Stamp::of(watched),
        }
    }

    /// Whether none of the files the identity was read from changed since.
    pub(crate) fn is_current(&self) -> bool {
        self.stamp.is_current()
    }

    pub(crate) fn user_settings(&self) -> Result<UserSettings> {
        user_settings_as(&self.identity.name, &self.identity.email, self.eol)
    }
}

/// Modification time and size of each file an answer depends on (`None`:
/// it didn't exist). Creating, editing or deleting any of them makes the
/// stamp stale.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp(Vec<(PathBuf, Option<(SystemTime, u64)>)>);

impl Stamp {
    fn of(mut paths: Vec<PathBuf>) -> Self {
        paths.sort();
        paths.dedup();
        Self(
            paths
                .into_iter()
                .map(|p| {
                    let state = file_state(&p);
                    (p, state)
                })
                .collect(),
        )
    }

    fn is_current(&self) -> bool {
        self.0.iter().all(|(p, state)| file_state(p) == *state)
    }
}

fn file_state(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// What `git config user.name` / `user.email` say in `root`, and every
/// config file git read to answer (plus the usual ones that don't exist
/// yet, so creating one is noticed).
fn git_identity(root: &Path) -> (CommitIdentity, Vec<PathBuf>) {
    let mut files = candidate_files(root);
    let mut name: Option<(String, &'static str, Option<String>)> = None;
    let mut email: Option<(String, &'static str, Option<String>)> = None;
    let out = pons_platform::git::command()
        .args(["config", "--list", "--show-origin", "--show-scope", "-z"])
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success());
    if let Some(out) = out {
        // Entries are `scope\0origin\0key\nvalue\0`; later ones win, as
        // with `git config --get`.
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split('\0');
        while let (Some(scope), Some(origin), Some(entry)) =
            (parts.next(), parts.next(), parts.next())
        {
            let origin_file = origin.strip_prefix("file:").map(|f| root.join(f));
            if let Some(file) = &origin_file {
                files.push(file.clone());
            }
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            let slot = match key {
                "user.name" => &mut name,
                "user.email" => &mut email,
                _ => continue,
            };
            let value = value.trim();
            *slot = (!value.is_empty()).then(|| {
                (
                    value.to_owned(),
                    scope_source(scope),
                    origin_file.map(|f| f.display().to_string()),
                )
            });
        }
    }
    // Report where the email came from (it is what GitHub attributes
    // commits by), else the name.
    let (source, origin) = match (&email, &name) {
        (Some((_, s, o)), _) | (None, Some((_, s, o))) => (*s, o.clone()),
        (None, None) => ("fallback", None),
    };
    let identity = CommitIdentity {
        name: name.map_or_else(|| FALLBACK_NAME.to_owned(), |n| n.0),
        email: email.map_or_else(|| FALLBACK_EMAIL.to_owned(), |e| e.0),
        source: source.to_owned(),
        origin,
    };
    (identity, files)
}

fn scope_source(scope: &str) -> &'static str {
    match scope {
        "local" | "worktree" => "repo-config",
        "global" => "global-config",
        "command" => "command",
        // "system", and "unknown" for the installation's own config (e.g.
        // Xcode's git on macOS).
        _ => "system-config",
    }
}

/// Where git looks for `.gitconfig`: `$HOME`, which on Windows it makes up
/// from the profile directory if it isn't set.
fn git_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(pons_platform::home_dir)
}

/// Config files git reads in `root` whether or not they exist yet.
fn candidate_files(root: &Path) -> Vec<PathBuf> {
    let mut files = vec![
        root.join(".git").join("config"),
        root.join(".git").join("config.worktree"),
    ];
    let home = git_home();
    match std::env::var_os("GIT_CONFIG_GLOBAL") {
        Some(global) => files.push(global.into()),
        None => {
            if let Some(home) = &home {
                files.push(home.join(".gitconfig"));
            }
            match std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
                Some(xdg) => files.push(PathBuf::from(xdg).join("git").join("config")),
                None => {
                    if let Some(home) = &home {
                        files.push(home.join(".config").join("git").join("config"));
                    }
                }
            }
        }
    }
    files
}

/// One git setting in `root`, empty if it isn't set.
fn git_config(root: &Path, key: &str) -> String {
    pons_platform::git::command()
        .args(["config", "--get", key])
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// jj's line ending setting that does what git's `core.autocrlf` does. Git
/// for Windows turns that on, so files are checked out with CRLF; without
/// this every one of them would look edited.
fn eol_conversion(autocrlf: &str) -> Option<&'static str> {
    match autocrlf.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some("input-output"),
        "input" => Some("input"),
        _ => None,
    }
}

fn user_settings_as(name: &str, email: &str, eol: Option<&str>) -> Result<UserSettings> {
    let hostname = Command::new("hostname")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default();
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();

    let mut user = toml::Table::new();
    user.insert("name".into(), name.into());
    user.insert("email".into(), email.into());
    let mut operation = toml::Table::new();
    operation.insert("hostname".into(), hostname.into());
    operation.insert("username".into(), username.into());
    // Pons records provenance itself; synthetic predecessors would only add noise.
    let mut git = toml::Table::new();
    git.insert("record-synthetic-predecessors".into(), false.into());
    // Git-style conflict markers (<<<<<<< ======= >>>>>>>) are what editors,
    // merge tools and agents understand.
    let mut ui = toml::Table::new();
    ui.insert("conflict-marker-style".into(), "git".into());
    let mut root = toml::Table::new();
    root.insert("ui".into(), ui.into());
    root.insert("user".into(), user.into());
    root.insert("operation".into(), operation.into());
    root.insert("git".into(), git.into());
    if let Some(eol) = eol {
        let mut working_copy = toml::Table::new();
        working_copy.insert("eol-conversion".into(), eol.into());
        root.insert("working-copy".into(), working_copy.into());
    }

    let mut config = StackedConfig::with_defaults();
    let layer =
        ConfigLayer::parse(ConfigSource::User, &root.to_string()).ctx("building jj config")?;
    config.add_layer(layer);
    let home = pons_platform::home_dir();
    UserSettings::from_config_and_home_dir(config, home).ctx("loading jj settings")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_follow_gits_setting() {
        let mode = |autocrlf: &str| {
            let settings = user_settings_as("N", "n@x", eol_conversion(autocrlf)).unwrap();
            settings
                .get::<String>("working-copy.eol-conversion")
                .unwrap()
        };
        assert_eq!(mode("true"), "input-output");
        assert_eq!(mode("input"), "input");
        assert_eq!(mode("false"), "none");
        assert_eq!(mode(""), "none");
    }
}
