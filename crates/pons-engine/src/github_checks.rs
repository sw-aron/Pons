//! Posting Pons check results to GitHub as check runs (#135).
//!
//! Only commits that are on GitHub can carry a check run, so results are
//! posted for what Pons pushes: trunk after a push, a landing's PR branch
//! after `publish`. The results posted are the ones recorded for a change
//! with the same tree and parent (a landing keeps both from the lane change
//! that was tested). Nothing happens unless the Pons GitHub App is set up
//! and installed on the repo's remote.

use pons_core::github_app::{self, CheckReport};
use serde::{Deserialize, Serialize};

use crate::checks::{git_output, tree_of};
use crate::{Error, PonsRepo, Result};

/// What [`PonsRepo::post_check_runs`] did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckRunsPosted {
    pub commit_id: String,
    /// Check results found for the commit.
    pub results: usize,
    /// Check runs created on GitHub (one per device).
    pub posted: usize,
    /// Whether the GitHub App covers the repo's remote.
    pub covered: bool,
}

impl PonsRepo {
    /// The check results recorded for `commit_id`, as reports from this
    /// machine.
    pub fn check_reports_for(&self, commit_id: &str) -> Result<Vec<CheckReport>> {
        let tree = tree_of(&self.root, commit_id)?;
        let parent = git_output(&self.root, &["rev-parse", &format!("{commit_id}^")])?;
        let device = github_app::local_device_name();
        Ok(self
            .meta
            .checks_for(&tree, parent.trim())?
            .iter()
            .map(|r| CheckReport::from_result(r, device.clone()))
            .collect())
    }

    /// Post the results recorded for `commit` (default: the remote's
    /// trunk) as GitHub check runs, when the app covers the remote.
    pub fn post_check_runs(&self, commit: Option<&str>) -> Result<CheckRunsPosted> {
        let remote = self
            .remote()
            .ok_or_else(|| Error::Invalid("this repo has no git remote".into()))?;
        let commit = match commit {
            Some(c) => c.to_owned(),
            None => format!("refs/remotes/{remote}/{}", self.config.borrow().trunk),
        };
        let commit_id = git_output(
            &self.root,
            &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
        )
        .map_err(|_| Error::Invalid(format!("no commit {commit:?}")))?
        .trim()
        .to_owned();
        let url = git_output(&self.root, &["remote", "get-url", &remote])?
            .trim()
            .to_owned();
        let http = pons_core::accounts::http();
        let covered = github_app::covers_remote(http, &url).is_some();
        let reports = self.check_reports_for(&commit_id)?;
        let posted = if covered {
            github_app::post_reports(http, &url, &commit_id, &reports).map_err(Error::Invalid)?
        } else {
            0
        };
        Ok(CheckRunsPosted {
            commit_id,
            results: reports.len(),
            posted,
            covered,
        })
    }

    /// [`Self::post_check_runs`] after a push: skipped unless the app is
    /// set up, never fails the push, and remembers how it went for
    /// `pons github-app status`.
    pub(crate) fn post_check_runs_after_push(&self, commit_id: &str) {
        if !matches!(github_app::load(), Ok(Some(_))) {
            return;
        }
        let outcome = self.post_check_runs(Some(commit_id));
        github_app::record_check_post(
            &self.root,
            commit_id,
            outcome
                .as_ref()
                .map(|o| o.posted)
                .map_err(|e| e.to_string()),
        );
    }
}
