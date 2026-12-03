//! `pons github-app`: the Pons GitHub App (see `pons_core::github_app`).
//!
//! The app's config and keychain items are per user, so these run in the
//! caller's process. Creating, removing and trusting senders are owner
//! actions on the host (no MCP tool, no remote op); status, installations
//! and posting check results are safe for agents and the phone. Nothing
//! here returns a secret or a token.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pons_core::accounts::{self, remote_repo};
use pons_core::github_app::{
    self, AppConfig, AppStatus, Installation, SetupOptions, SetupPoll, SetupStart,
};
use serde::{Deserialize, Serialize};

use crate::{Request, decode, dispatch};

pub fn github_app_status() -> Result<AppStatus, String> {
    github_app::status()
}

/// Start creating the app (GitHub's manifest flow): returns a loopback URL
/// to open in the browser. Poll [`github_app_create_poll`] in the same
/// process until it's done.
pub fn github_app_create_start(opts: SetupOptions) -> Result<SetupStart, String> {
    github_app::setup_start(Arc::new(accounts::UreqHttp::default()), opts)
}

pub fn github_app_create_poll(setup_id: &str) -> Result<SetupPoll, String> {
    github_app::setup_poll(setup_id)
}

/// Forget the app here (config and keychain items). It stays on GitHub
/// until deleted at `settings_url`, which is returned.
pub fn github_app_remove() -> Result<Option<String>, String> {
    let url = github_app::load()?.map(|a| a.settings_url());
    github_app::remove()?;
    Ok(url)
}

/// Point the app's webhook at a public URL, or back to polling (`None`).
pub fn github_app_webhook(url: Option<&str>) -> Result<AppConfig, String> {
    github_app::set_webhook_url(accounts::http(), url)
}

pub fn github_app_trust(login: &str) -> Result<AppConfig, String> {
    github_app::trust(accounts::http(), login)
}

pub fn github_app_untrust(login: &str) -> Result<AppConfig, String> {
    github_app::untrust(login)
}

/// A registered repo and the installation that covers it, if any.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GithubAppRepo {
    pub name: String,
    pub path: PathBuf,
    /// `owner/name` on GitHub (`None`: no GitHub remote).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    /// The installation that reaches it (`None`: install the app there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GithubAppInstallations {
    pub installations: Vec<Installation>,
    /// Registered repos mapped to installations by their GitHub remote.
    pub repos: Vec<GithubAppRepo>,
}

/// The app's installations with the repos each reaches, and which of this
/// machine's repos are covered.
pub fn github_app_installations() -> Result<GithubAppInstallations, String> {
    let app = github_app::require()?;
    let installations = github_app::installations(accounts::http())?;
    let repos = crate::registered_repos()?
        .into_iter()
        .map(|entry| {
            let github_repo = pons_engine::git_remote(Path::new(&entry.path))
                .and_then(|(_, url)| remote_repo(&url))
                .filter(|(host, _, _)| *host == app.host)
                .map(|(_, owner, name)| format!("{owner}/{name}"));
            let installation = github_repo.as_ref().and_then(|full| {
                installations
                    .iter()
                    .find(|i| i.repos.iter().any(|r| r.eq_ignore_ascii_case(full)))
                    .map(|i| i.id)
            });
            GithubAppRepo {
                name: entry.name.clone(),
                path: PathBuf::from(&entry.path),
                github_repo,
                installation,
            }
        })
        .collect();
    Ok(GithubAppInstallations {
        installations,
        repos,
    })
}

/// Post the check results recorded for `commit` (default: the remote's
/// trunk) as check runs.
pub async fn github_app_post_checks(
    repo: &Path,
    commit: Option<String>,
) -> Result<pons_engine::CheckRunsPosted, String> {
    decode(dispatch(repo, Request::CheckRunsPost { commit }).await?)
}
