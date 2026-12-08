//! `pons issue sync`: two-way sync of Pons issues with GitHub Issues.
//!
//! Runs in the caller's process, like `pons publish`: `gh` is called here
//! with the caller's login, and the repo is read and written through
//! [`dispatch`] (`IssueSyncStart`, `IssueSyncApply`).
//!
//! 1. Pull: every issue updated on GitHub since the cursor (all of them the
//!    first time), open and closed, with labels, milestone and comments.
//! 2. Merge each with its local copy, field by field (see
//!    [`pons_core::issues::merge_fields`]): changed on one side wins, changed
//!    on both goes to the later writer.
//! 3. Push: create local-only issues on GitHub, send local field edits,
//!    state changes and new comments.
//! 4. Store the results and move the cursor.
//!
//! Nothing is deleted on either side. One issue failing (say, a label that
//! doesn't exist on GitHub) is reported and the rest carry on; it's retried
//! on the next sync.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use pons_core::issues::{
    IssueFields, IssueState, IssueSyncRecord, RemoteComment, RemoteIssue, SyncedIssue, format_time,
    merge_fields, normalize_labels, parse_time,
};
use pons_engine::IssueSyncStart;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::publish::gh_for;
use crate::{Request, decode, dispatch};

/// An issue created on GitHub by this sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueCreated {
    pub id: i64,
    pub number: u64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueSyncOutcome {
    /// The GitHub repo synced with, as `owner/repo` (or `host/owner/repo`).
    pub github_repo: String,
    /// Issues new from GitHub.
    pub pulled_new: usize,
    /// Local issues that took changes (fields or comments) from GitHub.
    pub pulled_updated: usize,
    /// Local-only issues now on GitHub.
    pub created: Vec<IssueCreated>,
    /// Issues whose local edits (fields or state) were pushed.
    pub pushed_updated: usize,
    pub pushed_comments: usize,
    /// Per-issue failures; those issues are retried next time.
    pub errors: Vec<String>,
    /// Where the next sync starts pulling (GitHub `updatedAt`).
    pub cursor: Option<String>,
}

const PURPOSE: &str = "syncing issues with GitHub";

/// Sync the repo's issues with GitHub Issues, both ways.
pub async fn issue_sync(repo: &Path) -> Result<IssueSyncOutcome, String> {
    let start: IssueSyncStart = decode(dispatch(repo, Request::IssueSyncStart).await?)?;
    let url = start.remote_url.as_deref().ok_or_else(|| {
        "syncing issues needs a git remote on GitHub (none is set; add one with `git remote add origin ...`)"
            .to_owned()
    })?;
    let github_repo = github_repo(url)
        .ok_or_else(|| format!("can't tell the GitHub repo from the remote URL {url:?}"))?;
    let cursor: Option<String> = decode(
        dispatch(
            repo,
            Request::IssueSyncCursor {
                github_repo: github_repo.clone(),
            },
        )
        .await?,
    )?;
    let root = start.root.clone();
    let remote = pull(&root, &github_repo, cursor.as_deref()).await?;
    let next_cursor = remote
        .iter()
        .map(|r| r.updated_at)
        .max()
        .map(format_time)
        .or(cursor);

    let mut out = IssueSyncOutcome {
        github_repo: github_repo.clone(),
        pulled_new: 0,
        pulled_updated: 0,
        created: Vec::new(),
        pushed_updated: 0,
        pushed_comments: 0,
        errors: Vec::new(),
        cursor: next_cursor.clone(),
    };
    let mut by_number: BTreeMap<u64, RemoteIssue> =
        remote.into_iter().map(|r| (r.number, r)).collect();
    let mut synced = Vec::new();
    for record in &start.records {
        let remote = record.issue.number.and_then(|n| by_number.remove(&n));
        match sync_one(&root, &github_repo, record, remote, &mut out).await {
            Ok(Some(s)) => synced.push(s),
            Ok(None) => {}
            Err(e) => out.errors.push(format!(
                "{} ({}): {e}",
                record.issue.key, record.issue.title
            )),
        }
    }
    // What's left is new from GitHub.
    for remote in by_number.into_values() {
        out.pulled_new += 1;
        synced.push(SyncedIssue {
            id: None,
            expected_updated_at: None,
            number: Some(remote.number),
            url: Some(remote.url),
            fields: remote.fields.clone(),
            base: Some(remote.fields),
            author: remote.author,
            created_at: remote.created_at,
            updated_at: remote.updated_at,
            new_comments: remote.comments,
            pushed_comments: Vec::new(),
        });
    }
    // Keep the cursor where it was if anything failed, so nothing is skipped.
    let cursor = if out.errors.is_empty() {
        next_cursor
    } else {
        None
    };
    dispatch(
        repo,
        Request::IssueSyncApply {
            github_repo,
            cursor,
            issues: synced,
        },
    )
    .await?;
    Ok(out)
}

/// After a landing that worked on an issue: try to send its landing comment
/// (and close, in push mode) to GitHub right away. None when the landing had
/// no issue. Failing (offline, no `gh`) leaves it for the next `pons issue
/// sync`.
pub async fn sync_landed_issue(
    repo: &Path,
    landed: &pons_engine::LandOutcome,
) -> Option<Result<IssueSyncOutcome, String>> {
    landed.issue.as_ref()?;
    Some(issue_sync(repo).await)
}

/// Merge and push one local issue. None: nothing to store.
async fn sync_one(
    root: &Path,
    github_repo: &str,
    record: &IssueSyncRecord,
    remote: Option<RemoteIssue>,
    out: &mut IssueSyncOutcome,
) -> Result<Option<SyncedIssue>, String> {
    let issue = &record.issue;
    let local = issue.fields();
    let mut synced = SyncedIssue {
        id: Some(issue.id),
        expected_updated_at: Some(issue.updated_at),
        number: issue.number,
        url: issue.url.clone(),
        fields: local.clone(),
        base: None,
        author: issue.author.clone(),
        created_at: issue.created_at,
        updated_at: issue.updated_at,
        new_comments: Vec::new(),
        pushed_comments: Vec::new(),
    };
    let number = match issue.number {
        None => {
            // Local-only: create it on GitHub.
            let (number, url) = gh_issue_create(root, github_repo, &local).await?;
            if local.state == IssueState::Closed {
                gh_state(root, github_repo, number, IssueState::Closed).await?;
            }
            out.created.push(IssueCreated {
                id: issue.id,
                number,
                url: url.clone(),
            });
            synced.number = Some(number);
            synced.url = Some(url);
            synced.base = Some(local.clone());
            number
        }
        Some(number) => {
            // Not pulled: unchanged on GitHub since the cursor, so it's the base.
            let (remote_fields, remote_updated) = match &remote {
                Some(r) => (r.fields.clone(), r.updated_at),
                None => match &record.base {
                    Some(base) => (base.clone(), 0),
                    None => (local.clone(), 0),
                },
            };
            let (merged, push) = merge_fields(
                &local,
                record.base.as_ref(),
                &record.field_times,
                &remote_fields,
                remote_updated,
            );
            if merged != local {
                out.pulled_updated += 1;
            }
            if !push.is_empty() {
                let before = record.base.clone().unwrap_or_else(|| remote_fields.clone());
                gh_issue_edit(root, github_repo, number, &before, &merged, &push).await?;
                out.pushed_updated += 1;
            }
            if let Some(r) = &remote {
                synced.updated_at = synced.updated_at.max(r.updated_at);
                let known: HashSet<&str> = issue
                    .comments
                    .iter()
                    .filter_map(|c| c.url.as_deref())
                    .collect();
                synced.new_comments = r
                    .comments
                    .iter()
                    .filter(|c| !known.contains(c.url.as_str()))
                    .cloned()
                    .collect();
                if !synced.new_comments.is_empty() && merged == local {
                    out.pulled_updated += 1;
                }
            }
            synced.fields = merged.clone();
            synced.base = Some(merged);
            number
        }
    };
    for comment in issue.comments.iter().filter(|c| c.url.is_none()) {
        let url = gh_comment(root, github_repo, number, &comment.body).await?;
        synced.pushed_comments.push((comment.id, url));
        out.pushed_comments += 1;
    }
    let changed = synced.base.as_ref() != record.base.as_ref()
        || synced.number != issue.number
        || !synced.new_comments.is_empty()
        || !synced.pushed_comments.is_empty();
    Ok(changed.then_some(synced))
}

/// `owner/repo` from a git remote URL (`host/owner/repo` for hosts other
/// than github.com, which `gh --repo` accepts). A local path gives its last
/// two components.
pub fn github_repo(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let (host, path) = if let Some(rest) = url.split_once("://").map(|(_, r)| r) {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        match rest.split_once('/') {
            Some((host, path)) => (Some(host.split(':').next().unwrap_or(host)), path),
            None => return None,
        }
    } else if cfg!(windows) && pons_platform::paths::is_drive_path(url) {
        (None, &url[2..])
    } else if let Some((user_host, path)) = url.split_once(':').filter(|(h, _)| !h.contains('/')) {
        // scp-like: git@github.com:owner/repo.git
        (
            Some(user_host.rsplit('@').next().unwrap_or(user_host)),
            path,
        )
    } else {
        (None, url)
    };
    let backslash = cfg!(windows) && pons_platform::paths::is_drive_path(url);
    let mut parts: Vec<&str> = path
        .split(|c| c == '/' || (backslash && c == '\\'))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 2 {
        return None;
    }
    let name = parts.pop()?.trim_end_matches(".git");
    let owner = parts.pop()?;
    if name.is_empty() {
        return None;
    }
    Some(match host {
        Some(h) if h != "github.com" && h != "www.github.com" => format!("{h}/{owner}/{name}"),
        _ => format!("{owner}/{name}"),
    })
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

async fn pull(
    root: &Path,
    github_repo: &str,
    cursor: Option<&str>,
) -> Result<Vec<RemoteIssue>, String> {
    let mut a = args(&[
        "issue",
        "list",
        "--repo",
        github_repo,
        "--state",
        "all",
        "--limit",
        "5000",
        "--json",
        "number,title,body,state,labels,milestone,assignees,author,createdAt,updatedAt,url,comments",
    ]);
    if let Some(c) = cursor {
        a.push("--search".into());
        a.push(format!("updated:>={c}"));
    }
    let out = gh_for(root, a, PURPOSE).await?;
    let items: Vec<Value> =
        serde_json::from_str(&out).map_err(|e| format!("reading `gh issue list` output: {e}"))?;
    items.iter().map(remote_issue).collect()
}

fn remote_issue(v: &Value) -> Result<RemoteIssue, String> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let login = |v: Option<&Value>| {
        v.and_then(|a| a.get("login"))
            .and_then(Value::as_str)
            .unwrap_or("ghost")
            .to_owned()
    };
    let number = v
        .get("number")
        .and_then(Value::as_u64)
        .ok_or("`gh issue list` returned an issue without a number")?;
    let labels = v
        .get("labels")
        .and_then(Value::as_array)
        .map(|ls| {
            ls.iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let comments = v
        .get("comments")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .filter_map(|c| {
                    let url = c
                        .get("url")
                        .or_else(|| c.get("id"))
                        .and_then(Value::as_str)?
                        .to_owned();
                    Some(RemoteComment {
                        url,
                        author: login(c.get("author")),
                        body: c
                            .get("body")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        created_at: c
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .and_then(parse_time)
                            .unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(RemoteIssue {
        number,
        url: s("url"),
        fields: IssueFields {
            title: s("title"),
            body: s("body"),
            state: if s("state").eq_ignore_ascii_case("closed") {
                IssueState::Closed
            } else {
                IssueState::Open
            },
            labels: normalize_labels(labels),
            milestone: v
                .get("milestone")
                .and_then(|m| m.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            assignee: v
                .get("assignees")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|a| a.get("login"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
        .normalized(),
        author: login(v.get("author")),
        created_at: parse_time(&s("createdAt")).unwrap_or(0),
        updated_at: parse_time(&s("updatedAt")).unwrap_or(0),
        comments,
    })
}

fn last_url(out: &str, what: &str) -> Result<String, String> {
    out.lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("http"))
        .map(str::to_owned)
        .ok_or_else(|| format!("`gh {what}` didn't print a URL: {out}"))
}

async fn gh_issue_create(
    root: &Path,
    github_repo: &str,
    f: &IssueFields,
) -> Result<(u64, String), String> {
    let mut a = args(&[
        "issue",
        "create",
        "--repo",
        github_repo,
        "--title",
        &f.title,
        "--body",
        &f.body,
    ]);
    for label in &f.labels {
        a.extend(["--label".into(), label.clone()]);
    }
    if let Some(m) = &f.milestone {
        a.extend(["--milestone".into(), m.clone()]);
    }
    if let Some(who) = &f.assignee {
        a.extend(["--assignee".into(), who.clone()]);
    }
    let url = last_url(&gh_for(root, a, PURPOSE).await?, "issue create")?;
    let number = url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("`gh issue create` printed {url:?}, not an issue URL"))?;
    Ok((number, url))
}

async fn gh_state(
    root: &Path,
    github_repo: &str,
    number: u64,
    state: IssueState,
) -> Result<(), String> {
    let verb = match state {
        IssueState::Closed => "close",
        IssueState::Open => "reopen",
    };
    gh_for(
        root,
        args(&["issue", verb, &number.to_string(), "--repo", github_repo]),
        PURPOSE,
    )
    .await
    .map(|_| ())
}

/// Send the `fields` of `after` that differ from what GitHub has (`before`).
async fn gh_issue_edit(
    root: &Path,
    github_repo: &str,
    number: u64,
    before: &IssueFields,
    after: &IssueFields,
    fields: &[&str],
) -> Result<(), String> {
    let mut a = args(&["issue", "edit", &number.to_string(), "--repo", github_repo]);
    let mut edit = false;
    for field in fields {
        match *field {
            "title" => a.extend(["--title".into(), after.title.clone()]),
            "body" => a.extend(["--body".into(), after.body.clone()]),
            "labels" => {
                for l in after.labels.iter().filter(|l| !before.labels.contains(l)) {
                    a.extend(["--add-label".into(), l.clone()]);
                }
                for l in before.labels.iter().filter(|l| !after.labels.contains(l)) {
                    a.extend(["--remove-label".into(), l.clone()]);
                }
            }
            "milestone" => match &after.milestone {
                Some(m) => a.extend(["--milestone".into(), m.clone()]),
                None => a.push("--remove-milestone".into()),
            },
            "assignee" => {
                if let Some(old) = &before.assignee {
                    a.extend(["--remove-assignee".into(), old.clone()]);
                }
                if let Some(new) = &after.assignee {
                    a.extend(["--add-assignee".into(), new.clone()]);
                }
            }
            _ => continue,
        }
        edit = true;
    }
    if edit {
        gh_for(root, a, PURPOSE).await?;
    }
    if fields.contains(&"state") {
        gh_state(root, github_repo, number, after.state).await?;
    }
    Ok(())
}

async fn gh_comment(
    root: &Path,
    github_repo: &str,
    number: u64,
    body: &str,
) -> Result<String, String> {
    let out = gh_for(
        root,
        args(&[
            "issue",
            "comment",
            &number.to_string(),
            "--repo",
            github_repo,
            "--body",
            body,
        ]),
        PURPOSE,
    )
    .await?;
    last_url(&out, "issue comment")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_repo_from_remote_urls() {
        assert_eq!(
            github_repo("https://github.com/sw-aron/Pons.git").as_deref(),
            Some("sw-aron/Pons")
        );
        assert_eq!(
            github_repo("git@github.com:sw-aron/Pons.git").as_deref(),
            Some("sw-aron/Pons")
        );
        assert_eq!(
            github_repo("ssh://git@github.com/sw-aron/Pons").as_deref(),
            Some("sw-aron/Pons")
        );
        assert_eq!(
            github_repo("https://ghe.example.com/team/app.git").as_deref(),
            Some("ghe.example.com/team/app")
        );
        assert_eq!(
            github_repo("/tmp/x/origin.git").as_deref(),
            Some("x/origin")
        );
        assert_eq!(github_repo("nope"), None);
        #[cfg(unix)]
        assert_eq!(
            github_repo("c:/team/app.git").as_deref(),
            Some("c/team/app")
        );
        #[cfg(windows)]
        assert_eq!(github_repo("c:/team/app.git").as_deref(), Some("team/app"));
    }

    #[test]
    fn reads_gh_issue_json() {
        let v: Value = serde_json::from_str(
            r#"{"number":4,"title":"Crash","body":"b","state":"CLOSED",
                "labels":[{"name":"type: bug"},{"name":"P1: high"}],
                "milestone":{"title":"M5"},"assignees":[{"login":"octo"}],
                "author":{"login":"aron"},"createdAt":"2026-11-01T00:00:00Z",
                "updatedAt":"2026-11-02T00:00:00Z","url":"https://github.com/o/r/issues/4",
                "comments":[{"author":{"login":"octo"},"body":"hi","createdAt":"2026-11-01T01:00:00Z",
                             "url":"https://github.com/o/r/issues/4#issuecomment-9"}]}"#,
        )
        .unwrap();
        let r = remote_issue(&v).unwrap();
        assert_eq!(r.fields.state, IssueState::Closed);
        assert_eq!(r.fields.labels, vec!["P1: high", "type: bug"]);
        assert_eq!(r.fields.milestone.as_deref(), Some("M5"));
        assert_eq!(r.fields.assignee.as_deref(), Some("octo"));
        assert_eq!(r.comments[0].author, "octo");
        assert_eq!(r.updated_at, parse_time("2026-11-02T00:00:00Z").unwrap());
    }
}
