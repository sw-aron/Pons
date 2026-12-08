//! The test guard against running a real agent CLI (#111).
//!
//! With `PONS_TEST_FORBID_REAL_AGENTS` set (the test kit sets it for every
//! command it isolates), Pons refuses to start an agent (`claude`, `codex`,
//! `$PONS_CLAUDE`) whose resolved file isn't a test fake: it must live under
//! the temp directory or one of the `PONS_TEST_AGENT_ROOTS` (a PATH-style
//! list). Unset, nothing changes.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Set (to anything but empty or `0`) to refuse real agent CLIs.
pub const FORBID_ENV: &str = "PONS_TEST_FORBID_REAL_AGENTS";
/// Extra directories whose files count as test fakes.
pub const ROOTS_ENV: &str = "PONS_TEST_AGENT_ROOTS";

pub(crate) fn active() -> bool {
    std::env::var_os(FORBID_ENV).is_some_and(|v| !v.is_empty() && v != "0")
}

fn canonical(path: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn allowed_roots() -> Vec<PathBuf> {
    let mut roots = vec![canonical(&std::env::temp_dir())];
    if let Some(extra) = std::env::var_os(ROOTS_ENV) {
        roots.extend(
            std::env::split_paths(&extra)
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| canonical(&d)),
        );
    }
    roots
}

/// Where `program` resolves to, given the PATH and working directory the
/// child will get. None if it isn't found (the spawn fails on its own).
fn resolve(program: &OsStr, path_env: Option<&OsStr>, cwd: Option<&Path>) -> Option<PathBuf> {
    let as_path = Path::new(program);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        let full = match cwd {
            Some(dir) if as_path.is_relative() => dir.join(as_path),
            _ => as_path.to_path_buf(),
        };
        return Some(full);
    }
    crate::cli_tools::which(&program.to_string_lossy(), path_env)
}

/// Err when the guard is on and `program` (run with `path_env`) isn't a fake.
pub fn check(program: &OsStr, path_env: Option<&OsStr>, cwd: Option<&Path>) -> Result<(), String> {
    if !active() {
        return Ok(());
    }
    verdict(program, path_env, cwd, &allowed_roots())
}

fn verdict(
    program: &OsStr,
    path_env: Option<&OsStr>,
    cwd: Option<&Path>,
    roots: &[PathBuf],
) -> Result<(), String> {
    let Some(found) = resolve(program, path_env, cwd) else {
        return Ok(());
    };
    let real = canonical(&found);
    if roots.iter().any(|root| real.starts_with(root)) {
        return Ok(());
    }
    Err(format!(
        "{FORBID_ENV} is set: refusing to run {} ({}), which is not a test fake under {}",
        program.to_string_lossy(),
        real.display(),
        roots
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// [`check`] for `program` as `command` will run it: with the command's own
/// PATH and working directory when it sets them.
pub fn check_command(command: &Command, program: &OsStr) -> Result<(), String> {
    if !active() {
        return Ok(());
    }
    let mut path_env: Option<OsString> = std::env::var_os("PATH");
    for (key, value) in command.get_envs() {
        if key == "PATH" {
            path_env = value.map(OsStr::to_os_string);
        }
    }
    let cwd = command.get_current_dir();
    check(program, path_env.as_deref(), cwd)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_real_binary_is_refused_and_a_temp_fake_is_allowed() {
        // Calls the verdict directly (not through the env var), so it
        // doesn't race other tests in the crate.
        let roots = allowed_roots();
        let refused = verdict(OsStr::new("sh"), Some(OsStr::new("/bin")), None, &roots);
        assert!(refused.unwrap_err().contains("refusing to run sh"));
        let refused = verdict(OsStr::new("/bin/sh"), None, None, &roots);
        assert!(refused.is_err());

        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("claude");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths([tmp.path(), Path::new("/bin")]).unwrap();
        assert_eq!(
            verdict(OsStr::new("claude"), Some(&path), None, &roots),
            Ok(())
        );
        assert_eq!(verdict(fake.as_os_str(), None, None, &roots), Ok(()));
        // An extra root lets a fake outside the temp dir through.
        let extra = vec![canonical(Path::new("/bin"))];
        assert_eq!(verdict(OsStr::new("/bin/sh"), None, None, &extra), Ok(()));
    }
}
