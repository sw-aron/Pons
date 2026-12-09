//! `git` as Pons runs it.
//!
//! Pons runs git outside any sandbox, as the owner. A repo's own settings
//! can name commands for git to run on its own: hooks, and a file system
//! monitor. Pons's git runs neither, whatever a repo says (jj doesn't run
//! them either). The settings are given on git's command line ([`command`],
//! [`args`]), or as variables for the git that jj runs ([`env`]); git passes
//! them on to the git it runs in turn.

use std::ffi::{OsStr, OsString};
use std::process::Command;

/// Where git looks for hooks: nowhere.
const NO_HOOKS: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// What holds for every git Pons runs, over the repo's own settings.
pub const SETTINGS: [(&str, &str); 2] = [("core.hooksPath", NO_HOOKS), ("core.fsmonitor", "false")];

/// `git`, with [`args`] first: add the command and its arguments.
pub fn command() -> Command {
    let mut git = Command::new("git");
    git.args(args());
    git
}

/// The arguments that come first, before git's command.
pub fn args() -> Vec<String> {
    SETTINGS
        .iter()
        .flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={value}")])
        .collect()
}

/// The same as variables, after the settings that `given` (variables for
/// git, or this process's when it doesn't say) has as variables.
pub fn env(given: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
    let count = OsStr::new("GIT_CONFIG_COUNT");
    let before = given
        .iter()
        .rfind(|(k, _)| k == count)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var_os(count))
        .and_then(|v| v.to_str().and_then(|v| v.trim().parse::<usize>().ok()))
        .unwrap_or(0);
    let mut vars = Vec::new();
    for (i, (key, value)) in SETTINGS.iter().enumerate() {
        let n = before + i;
        vars.push((format!("GIT_CONFIG_KEY_{n}").into(), (*key).into()));
        vars.push((format!("GIT_CONFIG_VALUE_{n}").into(), (*value).into()));
    }
    vars.push((count.into(), (before + SETTINGS.len()).to_string().into()));
    vars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_what_is_given() {
        let vars = |list: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            list.iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect()
        };
        let given = vars(&[("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "http.x")]);
        let env = env(&given);
        assert!(env.contains(&("GIT_CONFIG_KEY_1".into(), "core.hooksPath".into())));
        assert!(env.contains(&("GIT_CONFIG_VALUE_2".into(), "false".into())));
        assert_eq!(
            env.last().unwrap(),
            &("GIT_CONFIG_COUNT".into(), "3".into())
        );
        assert_eq!(
            args()[..2],
            ["-c".to_owned(), format!("core.hooksPath={NO_HOOKS}")]
        );
    }

    /// A repo whose settings name a hook and a monitor: neither runs.
    #[cfg(unix)]
    #[test]
    fn a_repos_hooks_and_monitor_dont_run() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ran = tmp.path().join("ran");
        let git = |args: &[&str]| {
            let out = command()
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        std::fs::create_dir(&repo).unwrap();
        git(&["init", "--quiet"]);
        let hooks = tmp.path().join("hooks");
        std::fs::create_dir(&hooks).unwrap();
        for hook in [
            "reference-transaction",
            "post-index-change",
            "pre-commit",
            "post-commit",
        ] {
            let script = format!("#!/bin/sh\ntouch '{}-{hook}'\n", ran.display());
            let path = hooks.join(hook);
            std::fs::write(&path, script).unwrap();
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let monitor = format!("touch '{}-fsmonitor'; false", ran.display());
        git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        git(&["config", "core.fsmonitor", &monitor]);
        std::fs::write(repo.join("f"), "x").unwrap();
        git(&["add", "f"]);
        git(&["commit", "--quiet", "-m", "x"]);
        git(&["status", "--porcelain"]);
        let left: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("ran"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}
