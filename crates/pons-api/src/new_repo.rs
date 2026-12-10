//! Getting a repo into Pons from nothing: clone one (`pons clone`) or make a
//! new one (`pons create`). Both end the way `pons init` does: Pons starts in
//! the folder and it's added to this machine's list.

use std::path::Path;

use serde_json::Value;

use crate::{Request, run_local};

/// The folder name `git clone` would choose for a URL or path
/// (`git@host:me/app.git` → `app`).
pub fn clone_dir_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches(['/', '\\']);
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let trimmed = trimmed.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or("").trim();
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_owned())
}

/// Fail unless `dest` is free: missing, or an empty folder.
fn ensure_free(dest: &Path) -> Result<(), String> {
    if !dest.exists() {
        return Ok(());
    }
    let empty = dest.is_dir()
        && std::fs::read_dir(dest)
            .map_err(|e| format!("reading {}: {e}", dest.display()))?
            .next()
            .is_none();
    if empty {
        Ok(())
    } else {
        Err(format!(
            "{} already exists. Pick another folder or name.",
            dest.display()
        ))
    }
}

/// `git clone <url> <dest>`, then start Pons there and add it to the list.
/// `dest` must not exist yet (or be an empty folder); missing parents are
/// made. Never prompts: a URL that needs a password fails with git's message.
pub async fn repo_clone(url: &str, dest: &Path) -> Result<Value, String> {
    repo_clone_with(url, dest, &[], Vec::new(), None).await
}

/// A step run in a fresh clone before Pons starts there.
pub(crate) type AfterClone = fn(&Path) -> Result<(), String>;

/// [`repo_clone`] with extra `git clone` flags, extra environment for git
/// (a cloud host's headers, see `pons_core::cloud`), and an optional branch
/// to check out before Pons starts (so it becomes trunk).
pub(crate) async fn repo_clone_with(
    url: &str,
    dest: &Path,
    extra_args: &[&str],
    env: Vec<(String, String)>,
    checkout: Option<AfterClone>,
) -> Result<Value, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("give the URL of a git repository to clone".into());
    }
    ensure_free(dest)?;
    // Before git runs there.
    crate::sandbox::check_new_repo(dest)?;
    let existed = dest.exists();
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("making {}: {e}", parent.display()))?;
    }
    let (url_owned, dest_owned) = (url.to_owned(), dest.to_owned());
    let extra: Vec<String> = extra_args.iter().map(|a| (*a).to_owned()).collect();
    let output = tokio::task::spawn_blocking(move || {
        let mut git = pons_platform::git::command();
        git.arg("clone")
            .arg("--quiet")
            .args(&extra)
            .envs(env)
            .arg("--")
            .arg(&url_owned)
            .arg(&dest_owned)
            // No password prompts: there's no terminal to answer them.
            .env("GIT_TERMINAL_PROMPT", "0");
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            git.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        git.output()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("running git: {e}"))?;
    if !output.status.success() {
        if !existed {
            let _ = std::fs::remove_dir_all(dest);
        }
        return Err(clone_error(url, &String::from_utf8_lossy(&output.stderr)));
    }
    if let Some(checkout) = checkout
        && let Err(e) = checkout(dest)
    {
        if !existed {
            let _ = std::fs::remove_dir_all(dest);
        }
        return Err(e);
    }
    let mut info = run_local(dest.to_owned(), Request::Init { lanes_dir: None })
        .await
        .map_err(|e| {
            format!(
                "cloned into {}, but Pons couldn't start there: {e}",
                dest.display()
            )
        })?;
    info["cloned_from"] = Value::String(url.to_owned());
    Ok(info)
}

fn clone_error(url: &str, stderr: &str) -> String {
    let detail = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.strip_prefix("fatal: ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n");
    let lower = stderr.to_lowercase();
    let auth = [
        "authentication failed",
        "could not read username",
        "could not read password",
        "permission denied",
        "terminal prompts disabled",
        "host key verification failed",
    ]
    .iter()
    .any(|s| lower.contains(s));
    if auth {
        format!(
            "couldn't sign in to clone {url}. Set up git credentials (an SSH key or a credential helper) and try again.\n{detail}"
        )
    } else if detail.is_empty() {
        format!("git clone {url} failed")
    } else {
        format!("git clone failed: {detail}")
    }
}

/// Make a new folder, `git init` it, start Pons there and add it to the list.
/// `path` must not exist yet (or be an empty folder).
pub async fn repo_create(path: &Path) -> Result<Value, String> {
    ensure_free(path)?;
    crate::sandbox::check_new_repo(path)?;
    std::fs::create_dir_all(path).map_err(|e| format!("making {}: {e}", path.display()))?;
    run_local(path.to_owned(), Request::Init { lanes_dir: None }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_names() {
        assert_eq!(
            clone_dir_name("https://github.com/me/app.git").as_deref(),
            Some("app")
        );
        assert_eq!(
            clone_dir_name("https://github.com/me/app/").as_deref(),
            Some("app")
        );
        assert_eq!(
            clone_dir_name("git@github.com:me/app.git").as_deref(),
            Some("app")
        );
        assert_eq!(clone_dir_name("host:app").as_deref(), Some("app"));
        assert_eq!(
            clone_dir_name("/srv/git/bare.git/").as_deref(),
            Some("bare")
        );
        assert_eq!(clone_dir_name(""), None);
        assert_eq!(clone_dir_name("https://"), None);
    }

    #[test]
    fn busy_destination() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(ensure_free(&tmp.path().join("missing")).is_ok());
        assert!(ensure_free(tmp.path()).is_ok(), "empty folder is fine");
        std::fs::write(tmp.path().join("f"), "x").unwrap();
        let err = ensure_free(tmp.path()).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
    }

    #[test]
    fn auth_errors_say_so() {
        let e = clone_error(
            "https://example.com/x.git",
            "fatal: could not read Username for 'https://example.com': terminal prompts disabled\n",
        );
        assert!(e.starts_with("couldn't sign in"), "{e}");
        let e = clone_error("/nope", "fatal: repository '/nope' does not exist\n");
        assert_eq!(e, "git clone failed: repository '/nope' does not exist");
    }
}
