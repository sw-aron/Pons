//! Issues (see `pons_core::issues`): local edits, lane links, and what
//! landing does to a lane's issue. Talking to GitHub happens in the caller's
//! process (`pons_api::issue_sync`); this side only reads and stores.

use std::path::PathBuf;

use pons_core::issues::{
    Issue, IssueFields, IssueFilter, IssueRef, IssueState, IssueSyncRecord, SyncedIssue,
};
use serde::{Deserialize, Serialize};

use crate::LandOutcome;
use crate::error::{Error, Result};
use crate::repo::{PonsRepo, now};

/// A local edit to an issue; None leaves a field as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct IssueEdit {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub add_labels: Vec<String>,
    #[serde(default)]
    pub remove_labels: Vec<String>,
    /// Some("") removes the milestone.
    #[serde(default)]
    pub milestone: Option<String>,
    /// Some("") removes the assignee.
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub state: Option<IssueState>,
}

/// What `pons_api::issue_sync` starts from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueSyncStart {
    /// Where `gh` runs.
    pub root: PathBuf,
    pub remote: Option<String>,
    /// The remote's URL, from which the GitHub repo is derived.
    pub remote_url: Option<String>,
    pub records: Vec<IssueSyncRecord>,
}

impl PonsRepo {
    /// Find an issue by `#42` / `42` (GitHub number, else local id) or `L3`
    /// (local id).
    pub fn issue(&self, selector: &str) -> Result<Issue> {
        let s = selector.trim();
        let missing = || Error::Invalid(format!("no issue {s:?} (see `pons issue list`)"));
        if let Some(local) = s.strip_prefix(['L', 'l']) {
            let id: i64 = local.parse().map_err(|_| missing())?;
            return self.meta.get_issue(id)?.ok_or_else(missing);
        }
        let n: u64 = s.trim_start_matches('#').parse().map_err(|_| missing())?;
        if let Some(issue) = self.meta.issue_by_number(n)? {
            return Ok(issue);
        }
        match self.meta.get_issue(n as i64)? {
            Some(issue) if issue.number.is_none() => Ok(issue),
            _ => Err(missing()),
        }
    }

    pub fn issue_new(
        &self,
        title: &str,
        body: &str,
        labels: Vec<String>,
        milestone: Option<String>,
        assignee: Option<String>,
        author: &str,
    ) -> Result<Issue> {
        if title.trim().is_empty() {
            return Err(Error::Invalid("an issue needs a title".into()));
        }
        let fields = IssueFields {
            title: title.trim().to_owned(),
            body: body.trim().to_owned(),
            state: IssueState::Open,
            labels,
            milestone,
            assignee,
        };
        let id = self.meta.insert_issue(&fields, author, now())?;
        self.issue(&format!("L{id}"))
    }

    pub fn issue_list(&self, filter: &IssueFilter) -> Result<Vec<Issue>> {
        Ok(self.meta.list_issues(filter)?)
    }

    pub fn issue_edit(&self, selector: &str, edit: &IssueEdit) -> Result<Issue> {
        let issue = self.issue(selector)?;
        let mut fields = issue.fields();
        if let Some(t) = &edit.title {
            if t.trim().is_empty() {
                return Err(Error::Invalid("an issue needs a title".into()));
            }
            fields.title = t.trim().to_owned();
        }
        if let Some(b) = &edit.body {
            fields.body = b.trim().to_owned();
        }
        fields.labels.extend(edit.add_labels.iter().cloned());
        fields
            .labels
            .retain(|l| !edit.remove_labels.iter().any(|r| r.trim() == l));
        if let Some(m) = &edit.milestone {
            fields.milestone = Some(m.trim().to_owned());
        }
        if let Some(a) = &edit.assignee {
            fields.assignee = Some(a.trim().to_owned());
        }
        if let Some(s) = edit.state {
            fields.state = s;
        }
        self.meta.update_issue_fields(issue.id, &fields, now())?;
        self.issue(&format!("L{}", issue.id))
    }

    pub fn issue_comment(&self, selector: &str, body: &str, author: &str) -> Result<Issue> {
        let issue = self.issue(selector)?;
        if body.trim().is_empty() {
            return Err(Error::Invalid("a comment needs a body".into()));
        }
        self.meta
            .add_issue_comment(issue.id, author, body.trim(), now())?;
        self.issue(&format!("L{}", issue.id))
    }

    pub fn issue_sync_start(&self) -> Result<IssueSyncStart> {
        let remote = self.remote();
        let remote_url = remote.as_ref().and_then(|r| {
            crate::checks::git_output(&self.root, &["remote", "get-url", r])
                .ok()
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty())
        });
        Ok(IssueSyncStart {
            root: self.root.clone(),
            remote,
            remote_url,
            records: self.meta.issue_sync_records()?,
        })
    }

    /// Store a sync's results and, with `cursor`, where the next one starts.
    pub fn issue_sync_apply(
        &self,
        repo_key: &str,
        cursor: Option<&str>,
        issues: &[SyncedIssue],
    ) -> Result<()> {
        for synced in issues {
            self.meta.save_synced_issue(synced)?;
        }
        if let Some(cursor) = cursor {
            self.meta
                .set_issue_sync_value(&format!("cursor:{repo_key}"), cursor)?;
        }
        Ok(())
    }

    pub fn issue_sync_cursor(&self, repo_key: &str) -> Result<Option<String>> {
        Ok(self.meta.issue_sync_value(&format!("cursor:{repo_key}"))?)
    }

    /// Link a lane to an issue.
    pub fn link_lane_issue(&self, lane: &str, selector: &str) -> Result<Issue> {
        self.require_lane(lane)?;
        let issue = self.issue(selector)?;
        self.meta.link_lane_issue(lane, issue.id)?;
        Ok(issue)
    }

    /// The issue a lane works on, if linked.
    pub fn lane_issue(&self, lane: &str) -> Result<Option<IssueRef>> {
        let Some(id) = self.meta.lane_issue(lane)? else {
            return Ok(None);
        };
        Ok(self.meta.get_issue(id)?.map(|i| i.issue_ref()))
    }

    /// The GitHub number of the issue a landed change worked on.
    pub fn landing_issue_number(&self, change_id: &str) -> Result<Option<u64>> {
        let Some(id) = self.meta.landing_issue(change_id)? else {
            return Ok(None);
        };
        Ok(self.meta.get_issue(id)?.and_then(|i| i.number))
    }

    /// After a lane lands: comment on its issue, close it unless the landing
    /// waits on a pull request (whose `Closes #N` closes it), and move the
    /// link from the lane to the landing. Local only; the next `pons issue
    /// sync` sends it to GitHub.
    pub(crate) fn issue_after_land(
        &self,
        outcome: &LandOutcome,
        actor: &str,
    ) -> Result<Option<IssueRef>> {
        let Some(id) = self.meta.lane_issue(&outcome.lane)? else {
            return Ok(None);
        };
        self.meta.link_landing_issue(&outcome.change_id, id)?;
        self.meta.unlink_lane_issue(&outcome.lane)?;
        let Some(issue) = self.meta.get_issue(id)? else {
            return Ok(None);
        };
        let short = &outcome.commit_id[..outcome.commit_id.len().min(12)];
        self.meta
            .add_issue_comment(id, actor, &format!("Landed in {short} by {actor}"), now())?;
        if !outcome.publish_pending && self.config.borrow().close_issues_on_land {
            let mut fields = issue.fields();
            fields.state = IssueState::Closed;
            self.meta.update_issue_fields(id, &fields, now())?;
        }
        Ok(self.meta.get_issue(id)?.map(|i| i.issue_ref()))
    }
}
