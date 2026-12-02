//! Issues: the *why before the work*, stored in `.pons/pons.db` and synced
//! two ways with GitHub Issues.
//!
//! An issue made in Pons is local (`L3`) until a sync creates it on GitHub
//! and it gets a number (`#42`). Everything works offline; sync catches up
//! when GitHub is reachable.
//!
//! Sync is a three-way merge per field. Each issue keeps `base`: its fields
//! as last agreed with GitHub. A field changed only locally is pushed, one
//! changed only on GitHub is pulled, and one changed on both sides goes to
//! the later writer (the local edit time of that field against GitHub's
//! `updatedAt`). Nothing is ever deleted on either side; comments are only
//! added.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::meta::{MetaError, MetaStore};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueState {
    #[default]
    Open,
    Closed,
}

impl IssueState {
    pub fn as_str(self) -> &'static str {
        match self {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
        }
    }
}

impl std::str::FromStr for IssueState {
    type Err = crate::ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "open" => Ok(IssueState::Open),
            "closed" => Ok(IssueState::Closed),
            other => Err(crate::ParseError(format!(
                "issue state must be \"open\" or \"closed\", not {other:?}"
            ))),
        }
    }
}

/// The fields of an issue that sync with GitHub, merged one by one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueFields {
    pub title: String,
    pub body: String,
    pub state: IssueState,
    /// Sorted, no duplicates.
    pub labels: Vec<String>,
    pub milestone: Option<String>,
    pub assignee: Option<String>,
}

/// Names of the synced fields, as used in `field_times`.
pub const FIELDS: [&str; 6] = ["title", "body", "state", "labels", "milestone", "assignee"];

impl IssueFields {
    /// Sorts and dedups labels and turns empty optional strings into None.
    pub fn normalized(mut self) -> Self {
        self.labels = normalize_labels(self.labels);
        self.milestone = self.milestone.filter(|m| !m.trim().is_empty());
        self.assignee = self.assignee.filter(|a| !a.trim().is_empty());
        self
    }

    /// Whether one field is the same in both.
    pub fn same(&self, other: &IssueFields, field: &str) -> bool {
        match field {
            "title" => self.title == other.title,
            "body" => self.body == other.body,
            "state" => self.state == other.state,
            "labels" => self.labels == other.labels,
            "milestone" => self.milestone == other.milestone,
            "assignee" => self.assignee == other.assignee,
            _ => true,
        }
    }

    /// Copy one field from `other`.
    pub fn take(&mut self, other: &IssueFields, field: &str) {
        match field {
            "title" => self.title = other.title.clone(),
            "body" => self.body = other.body.clone(),
            "state" => self.state = other.state,
            "labels" => self.labels = other.labels.clone(),
            "milestone" => self.milestone = other.milestone.clone(),
            "assignee" => self.assignee = other.assignee.clone(),
            _ => {}
        }
    }

    /// Names of the fields that differ.
    pub fn diff(&self, other: &IssueFields) -> Vec<&'static str> {
        FIELDS
            .into_iter()
            .filter(|f| !self.same(other, f))
            .collect()
    }
}

pub fn normalize_labels(labels: Vec<String>) -> Vec<String> {
    let mut labels: Vec<String> = labels
        .into_iter()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueComment {
    /// Local id.
    pub id: i64,
    /// The comment on GitHub; None until a sync pushes it.
    pub url: Option<String>,
    pub author: String,
    pub body: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// Local id (`L<id>`), stable for the life of the repo.
    pub id: i64,
    /// The GitHub issue number, once synced.
    pub number: Option<u64>,
    pub url: Option<String>,
    /// How to refer to it: `#42` once on GitHub, `L3` before.
    pub key: String,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    pub labels: Vec<String>,
    pub milestone: Option<String>,
    pub assignee: Option<String>,
    /// Who opened it: a GitHub login, or a Pons actor for local issues.
    pub author: String,
    /// Unix seconds.
    pub created_at: i64,
    pub updated_at: i64,
    /// Local changes GitHub doesn't have yet (a new issue, edited fields or
    /// comments). `pons issue sync` sends them.
    pub pending_sync: bool,
    pub comments: Vec<IssueComment>,
}

impl Issue {
    pub fn fields(&self) -> IssueFields {
        IssueFields {
            title: self.title.clone(),
            body: self.body.clone(),
            state: self.state,
            labels: self.labels.clone(),
            milestone: self.milestone.clone(),
            assignee: self.assignee.clone(),
        }
    }

    pub fn issue_ref(&self) -> IssueRef {
        IssueRef {
            id: self.id,
            key: self.key.clone(),
            number: self.number,
            title: self.title.clone(),
            url: self.url.clone(),
            state: self.state,
            labels: self.labels.clone(),
        }
    }
}

/// The short form of an issue shown with a lane or review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRef {
    pub id: i64,
    pub key: String,
    pub number: Option<u64>,
    pub title: String,
    pub url: Option<String>,
    pub state: IssueState,
    pub labels: Vec<String>,
}

pub fn issue_key(id: i64, number: Option<u64>) -> String {
    match number {
        Some(n) => format!("#{n}"),
        None => format!("L{id}"),
    }
}

/// What sync needs to know about a local issue.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IssueSyncRecord {
    pub issue: Issue,
    /// The fields as last agreed with GitHub; None for a local-only issue.
    pub base: Option<IssueFields>,
    /// When each field was last edited locally (unix seconds).
    pub field_times: BTreeMap<String, i64>,
}

/// A comment as GitHub has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteComment {
    pub url: String,
    pub author: String,
    pub body: String,
    pub created_at: i64,
}

/// An issue as GitHub has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteIssue {
    pub number: u64,
    pub url: String,
    pub fields: IssueFields,
    pub author: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub comments: Vec<RemoteComment>,
}

/// The result of syncing one issue, to store.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedIssue {
    /// The local issue; None for one new from GitHub.
    pub id: Option<i64>,
    /// The local issue's `updated_at` when sync read it. If it changed since
    /// (edited during the sync), its fields and base are left alone and the
    /// next sync merges again.
    pub expected_updated_at: Option<i64>,
    pub number: Option<u64>,
    pub url: Option<String>,
    /// The merged fields, to keep locally.
    pub fields: IssueFields,
    /// The new base (what GitHub now has), or None to keep the old one
    /// (e.g. pushing failed).
    pub base: Option<IssueFields>,
    pub author: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Comments from GitHub not stored yet.
    pub new_comments: Vec<RemoteComment>,
    /// Local comments now on GitHub: (local id, url).
    pub pushed_comments: Vec<(i64, String)>,
}

/// Three-way merge of one issue's fields. Returns the merged fields and the
/// fields whose local value must be pushed to GitHub.
///
/// Per field: unchanged locally takes GitHub's value; unchanged on GitHub
/// keeps (and pushes) the local one; changed on both sides goes to whichever
/// was written last, by the field's local edit time against GitHub's
/// `updatedAt` (a tie goes to GitHub).
pub fn merge_fields(
    local: &IssueFields,
    base: Option<&IssueFields>,
    field_times: &BTreeMap<String, i64>,
    remote: &IssueFields,
    remote_updated_at: i64,
) -> (IssueFields, Vec<&'static str>) {
    let mut merged = local.clone();
    let mut push = Vec::new();
    for field in FIELDS {
        if local.same(remote, field) {
            continue;
        }
        let local_changed = base.is_some_and(|b| !local.same(b, field));
        let remote_changed = base.is_none_or(|b| !remote.same(b, field));
        let local_wins = match (local_changed, remote_changed) {
            (false, _) => false,
            (true, false) => true,
            (true, true) => field_times.get(field).copied().unwrap_or(0) > remote_updated_at,
        };
        if local_wins {
            push.push(field);
        } else {
            merged.take(remote, field);
        }
    }
    (merged, push)
}

/// Parse an RFC 3339 UTC time like GitHub's `2026-11-30T12:34:56Z` to unix
/// seconds. Offsets other than `Z` are honored; fractions are dropped.
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = s.split_once(['T', ' '])?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    let (clock, offset) = if let Some(c) = time.strip_suffix('Z') {
        (c, 0)
    } else if let Some(i) = time.rfind(['+', '-']) {
        let (c, off) = time.split_at(i);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let mut parts = off[1..].split(':');
        let h: i64 = parts.next()?.parse().ok()?;
        let m: i64 = parts.next().unwrap_or("0").parse().ok()?;
        (c, sign * (h * 3600 + m * 60))
    } else {
        (time, 0)
    };
    let clock = clock.split('.').next()?;
    let mut t = clock.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let m: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next().unwrap_or("0").parse().ok()?;
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + m * 60 + sec - offset)
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_time(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn corrupt(e: impl std::fmt::Display) -> MetaError {
    MetaError::Corrupt(e.to_string())
}

const ISSUE_COLUMNS: &str =
    "id, number, url, title, body, state, labels, milestone, assignee, author,
                             created_at, updated_at, field_times, base";

struct IssueRow {
    issue: Issue,
    field_times: BTreeMap<String, i64>,
    base: Option<IssueFields>,
}

fn issue_from_row(row: &Row<'_>) -> rusqlite::Result<Result<IssueRow, MetaError>> {
    let id: i64 = row.get(0)?;
    let number: Option<i64> = row.get(1)?;
    let url: Option<String> = row.get(2)?;
    let title: String = row.get(3)?;
    let body: String = row.get(4)?;
    let state: String = row.get(5)?;
    let labels: String = row.get(6)?;
    let milestone: Option<String> = row.get(7)?;
    let assignee: Option<String> = row.get(8)?;
    let author: String = row.get(9)?;
    let created_at: i64 = row.get(10)?;
    let updated_at: i64 = row.get(11)?;
    let field_times: String = row.get(12)?;
    let base: Option<String> = row.get(13)?;
    Ok((|| {
        let number = number.map(|n| n as u64);
        let base: Option<IssueFields> = base
            .map(|b| serde_json::from_str(&b))
            .transpose()
            .map_err(corrupt)?;
        Ok(IssueRow {
            issue: Issue {
                id,
                number,
                url,
                key: issue_key(id, number),
                title,
                body,
                state: state.parse().map_err(|e: crate::ParseError| corrupt(e.0))?,
                labels: serde_json::from_str(&labels).map_err(corrupt)?,
                milestone,
                assignee,
                author,
                created_at,
                updated_at,
                pending_sync: false,
                comments: Vec::new(),
            },
            field_times: serde_json::from_str(&field_times).map_err(corrupt)?,
            base,
        })
    })())
}

/// Filters for [`MetaStore::list_issues`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IssueFilter {
    pub state: Option<IssueState>,
    pub label: Option<String>,
    pub milestone: Option<String>,
}

impl MetaStore {
    /// Store a new local-only issue; returns its id.
    pub fn insert_issue(
        &self,
        fields: &IssueFields,
        author: &str,
        now: i64,
    ) -> Result<i64, MetaError> {
        let fields = fields.clone().normalized();
        let times: BTreeMap<String, i64> = FIELDS.iter().map(|f| (f.to_string(), now)).collect();
        self.conn.execute(
            "INSERT INTO issues (title, body, state, labels, milestone, assignee, author,
                                 created_at, updated_at, field_times)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
            params![
                fields.title,
                fields.body,
                fields.state.as_str(),
                serde_json::to_string(&fields.labels).map_err(corrupt)?,
                fields.milestone,
                fields.assignee,
                author,
                now,
                serde_json::to_string(&times).map_err(corrupt)?,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    fn issue_rows(
        &self,
        filter: &str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<IssueRow>, MetaError> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {ISSUE_COLUMNS} FROM issues {filter}"))?;
        let rows = stmt.query_map(args, issue_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            let mut row = row??;
            row.issue.comments = self.issue_comments(row.issue.id)?;
            row.issue.pending_sync = row.issue.number.is_none()
                || row.base.as_ref() != Some(&row.issue.fields())
                || row.issue.comments.iter().any(|c| c.url.is_none());
            out.push(row);
        }
        Ok(out)
    }

    fn issue_comments(&self, issue_id: i64) -> Result<Vec<IssueComment>, MetaError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, author, body, created_at FROM issue_comments
             WHERE issue_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![issue_id], |row| {
            Ok(IssueComment {
                id: row.get(0)?,
                url: row.get(1)?,
                author: row.get(2)?,
                body: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get_issue(&self, id: i64) -> Result<Option<Issue>, MetaError> {
        Ok(self
            .issue_rows("WHERE id = ?1", params![id])?
            .pop()
            .map(|r| r.issue))
    }

    pub fn issue_by_number(&self, number: u64) -> Result<Option<Issue>, MetaError> {
        Ok(self
            .issue_rows("WHERE number = ?1", params![number as i64])?
            .pop()
            .map(|r| r.issue))
    }

    /// Issues matching the filter: open first, then newest first.
    pub fn list_issues(&self, filter: &IssueFilter) -> Result<Vec<Issue>, MetaError> {
        let rows = self.issue_rows(
            "ORDER BY state = 'closed', number IS NOT NULL, number DESC, id DESC",
            [],
        )?;
        Ok(rows
            .into_iter()
            .map(|r| r.issue)
            .filter(|i| filter.state.is_none_or(|s| i.state == s))
            .filter(|i| {
                filter
                    .label
                    .as_ref()
                    .is_none_or(|l| i.labels.iter().any(|x| x.eq_ignore_ascii_case(l)))
            })
            .filter(|i| {
                filter
                    .milestone
                    .as_ref()
                    .is_none_or(|m| i.milestone.as_deref() == Some(m.as_str()))
            })
            .collect())
    }

    /// Change an issue's fields locally, stamping the edit time of each field
    /// that changed. Returns whether anything changed.
    pub fn update_issue_fields(
        &self,
        id: i64,
        fields: &IssueFields,
        now: i64,
    ) -> Result<bool, MetaError> {
        let Some(row) = self.issue_rows("WHERE id = ?1", params![id])?.pop() else {
            return Err(MetaError::Corrupt(format!("issue L{id} disappeared")));
        };
        let fields = fields.clone().normalized();
        let changed = row.issue.fields().diff(&fields);
        if changed.is_empty() {
            return Ok(false);
        }
        let mut times = row.field_times;
        for f in changed {
            times.insert(f.to_owned(), now);
        }
        self.conn.execute(
            "UPDATE issues SET title = ?2, body = ?3, state = ?4, labels = ?5, milestone = ?6,
                               assignee = ?7, updated_at = ?8, field_times = ?9
             WHERE id = ?1",
            params![
                id,
                fields.title,
                fields.body,
                fields.state.as_str(),
                serde_json::to_string(&fields.labels).map_err(corrupt)?,
                fields.milestone,
                fields.assignee,
                now,
                serde_json::to_string(&times).map_err(corrupt)?,
            ],
        )?;
        Ok(true)
    }

    /// Add a local comment (not on GitHub until a sync pushes it).
    pub fn add_issue_comment(
        &self,
        issue_id: i64,
        author: &str,
        body: &str,
        now: i64,
    ) -> Result<i64, MetaError> {
        self.conn.execute(
            "INSERT INTO issue_comments (issue_id, author, body, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![issue_id, author, body, now],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "UPDATE issues SET updated_at = MAX(updated_at, ?2) WHERE id = ?1",
            params![issue_id, now],
        )?;
        Ok(id)
    }

    /// Every issue with what sync needs (base and field edit times).
    pub fn issue_sync_records(&self) -> Result<Vec<IssueSyncRecord>, MetaError> {
        Ok(self
            .issue_rows("ORDER BY id", [])?
            .into_iter()
            .map(|r| IssueSyncRecord {
                issue: r.issue,
                base: r.base,
                field_times: r.field_times,
            })
            .collect())
    }

    /// Store the outcome of syncing one issue; returns its local id.
    pub fn save_synced_issue(&self, synced: &SyncedIssue) -> Result<i64, MetaError> {
        let tx = self.conn.unchecked_transaction()?;
        let fields = synced.fields.clone().normalized();
        let labels = serde_json::to_string(&fields.labels).map_err(corrupt)?;
        let base = synced
            .base
            .as_ref()
            .map(|b| serde_json::to_string(&b.clone().normalized()))
            .transpose()
            .map_err(corrupt)?;
        let id = match synced.id {
            None => {
                tx.execute(
                    "INSERT INTO issues (number, url, title, body, state, labels, milestone, assignee,
                                         author, created_at, updated_at, field_times, base)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '{}', ?12)",
                    params![
                        synced.number.map(|n| n as i64),
                        synced.url,
                        fields.title,
                        fields.body,
                        fields.state.as_str(),
                        labels,
                        fields.milestone,
                        fields.assignee,
                        synced.author,
                        synced.created_at,
                        synced.updated_at,
                        base,
                    ],
                )?;
                tx.last_insert_rowid()
            }
            Some(id) => {
                let current: Option<i64> = tx
                    .query_row(
                        "SELECT updated_at FROM issues WHERE id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(current) = current else {
                    return Err(MetaError::Corrupt(format!("issue L{id} disappeared")));
                };
                tx.execute(
                    "UPDATE issues SET number = COALESCE(?2, number), url = COALESCE(?3, url)
                     WHERE id = ?1",
                    params![id, synced.number.map(|n| n as i64), synced.url],
                )?;
                if synced.expected_updated_at.is_none_or(|t| t == current) {
                    tx.execute(
                        "UPDATE issues SET title = ?2, body = ?3, state = ?4, labels = ?5,
                                           milestone = ?6, assignee = ?7,
                                           updated_at = MAX(updated_at, ?8),
                                           base = COALESCE(?9, base)
                         WHERE id = ?1",
                        params![
                            id,
                            fields.title,
                            fields.body,
                            fields.state.as_str(),
                            labels,
                            fields.milestone,
                            fields.assignee,
                            synced.updated_at,
                            base,
                        ],
                    )?;
                }
                id
            }
        };
        for c in &synced.new_comments {
            tx.execute(
                "INSERT OR IGNORE INTO issue_comments (issue_id, url, author, body, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, c.url, c.author, c.body, c.created_at],
            )?;
        }
        for (comment, url) in &synced.pushed_comments {
            tx.execute(
                "UPDATE issue_comments SET url = ?2 WHERE id = ?1 AND issue_id = ?3",
                params![comment, url, id],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn issue_sync_value(&self, key: &str) -> Result<Option<String>, MetaError> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM issue_sync WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_issue_sync_value(&self, key: &str, value: &str) -> Result<(), MetaError> {
        self.conn.execute(
            "INSERT INTO issue_sync (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// Link a lane to the issue it works on (replacing any earlier link).
    pub fn link_lane_issue(&self, lane: &str, issue_id: i64) -> Result<(), MetaError> {
        self.conn.execute(
            "INSERT INTO lane_issues (lane, issue_id) VALUES (?1, ?2)
             ON CONFLICT(lane) DO UPDATE SET issue_id = ?2",
            params![lane, issue_id],
        )?;
        Ok(())
    }

    pub fn lane_issue(&self, lane: &str) -> Result<Option<i64>, MetaError> {
        Ok(self
            .conn
            .query_row(
                "SELECT issue_id FROM lane_issues WHERE lane = ?1",
                params![lane],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn unlink_lane_issue(&self, lane: &str) -> Result<(), MetaError> {
        self.conn
            .execute("DELETE FROM lane_issues WHERE lane = ?1", params![lane])?;
        Ok(())
    }

    /// Remember which issue a landed change worked on.
    pub fn link_landing_issue(&self, change_id: &str, issue_id: i64) -> Result<(), MetaError> {
        self.conn.execute(
            "INSERT INTO landing_issues (change_id, issue_id) VALUES (?1, ?2)
             ON CONFLICT(change_id) DO UPDATE SET issue_id = ?2",
            params![change_id, issue_id],
        )?;
        Ok(())
    }

    pub fn unlink_landing_issue(&self, change_id: &str) -> Result<(), MetaError> {
        self.conn.execute(
            "DELETE FROM landing_issues WHERE change_id = ?1",
            params![change_id],
        )?;
        Ok(())
    }

    pub fn landing_issue(&self, change_id: &str) -> Result<Option<i64>, MetaError> {
        Ok(self
            .conn
            .query_row(
                "SELECT issue_id FROM landing_issues WHERE change_id = ?1",
                params![change_id],
                |r| r.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(title: &str) -> IssueFields {
        IssueFields {
            title: title.into(),
            body: "body".into(),
            labels: vec!["P1: high".into(), "area: engine".into()],
            ..Default::default()
        }
    }

    #[test]
    fn times_round_trip() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-11-30T12:34:56Z"), Some(1796042096));
        assert_eq!(parse_time("2026-11-30T13:34:56+01:00"), Some(1796042096));
        assert_eq!(parse_time("2026-11-30T12:34:56.123Z"), Some(1796042096));
        assert_eq!(format_time(1796042096), "2026-11-30T12:34:56Z");
        assert_eq!(parse_time("nope"), None);
    }

    #[test]
    fn merge_is_three_way_with_last_writer_wins() {
        let base = fields("base");
        let mut local = base.clone();
        let mut remote = base.clone();
        // Only local changed the title, only GitHub changed the body.
        local.title = "local title".into();
        remote.body = "remote body".into();
        let times = BTreeMap::from([("title".to_owned(), 100)]);
        let (merged, push) = merge_fields(&local, Some(&base), &times, &remote, 50);
        assert_eq!(merged.title, "local title");
        assert_eq!(merged.body, "remote body");
        assert_eq!(push, vec!["title"]);

        // Both changed the title: the later writer wins.
        remote.title = "remote title".into();
        let (merged, push) = merge_fields(&local, Some(&base), &times, &remote, 50);
        assert_eq!(merged.title, "local title");
        assert_eq!(push, vec!["title"]);
        let (merged, push) = merge_fields(&local, Some(&base), &times, &remote, 200);
        assert_eq!(merged.title, "remote title");
        assert!(push.is_empty());
        // A tie goes to GitHub.
        let (merged, _) = merge_fields(&local, Some(&base), &times, &remote, 100);
        assert_eq!(merged.title, "remote title");
    }

    #[test]
    fn store_round_trip_and_sync() {
        let dir = tempfile::tempdir().unwrap();
        let store = MetaStore::open(&dir.path().join("pons.db")).unwrap();
        let id = store
            .insert_issue(&fields("Add login"), "human:aron", 10)
            .unwrap();
        let issue = store.get_issue(id).unwrap().unwrap();
        assert_eq!(issue.key, format!("L{id}"));
        assert_eq!(issue.labels, vec!["P1: high", "area: engine"]);
        assert!(issue.pending_sync);

        store
            .add_issue_comment(id, "human:aron", "started", 11)
            .unwrap();
        let mut edit = issue.fields();
        edit.state = IssueState::Closed;
        assert!(store.update_issue_fields(id, &edit, 12).unwrap());
        assert!(!store.update_issue_fields(id, &edit, 13).unwrap());
        let records = store.issue_sync_records().unwrap();
        assert_eq!(records[0].field_times["state"], 12);
        assert_eq!(records[0].field_times["title"], 10);

        // Sync created it on GitHub as #7 and pushed the comment.
        let comment = records[0].issue.comments[0].id;
        store
            .save_synced_issue(&SyncedIssue {
                id: Some(id),
                expected_updated_at: Some(12),
                number: Some(7),
                url: Some("https://github.com/o/r/issues/7".into()),
                fields: edit.clone(),
                base: Some(edit.clone()),
                author: "human:aron".into(),
                created_at: 10,
                updated_at: 20,
                new_comments: vec![RemoteComment {
                    url: "https://github.com/o/r/issues/7#issuecomment-2".into(),
                    author: "octo".into(),
                    body: "thanks".into(),
                    created_at: 19,
                }],
                pushed_comments: vec![(
                    comment,
                    "https://github.com/o/r/issues/7#issuecomment-1".into(),
                )],
            })
            .unwrap();
        let issue = store.issue_by_number(7).unwrap().unwrap();
        assert_eq!(issue.key, "#7");
        assert!(!issue.pending_sync, "{issue:?}");
        assert_eq!(issue.comments.len(), 2);
        assert_eq!(issue.state, IssueState::Closed);

        // A new issue from GitHub.
        store
            .save_synced_issue(&SyncedIssue {
                number: Some(8),
                fields: fields("From GitHub"),
                base: Some(fields("From GitHub")),
                author: "octo".into(),
                ..Default::default()
            })
            .unwrap();
        let open = store
            .list_issues(&IssueFilter {
                state: Some(IssueState::Open),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].key, "#8");
        let labeled = store
            .list_issues(&IssueFilter {
                label: Some("area: engine".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(labeled.len(), 2);

        store.link_lane_issue("a", id).unwrap();
        assert_eq!(store.lane_issue("a").unwrap(), Some(id));
        store.link_landing_issue("chg", id).unwrap();
        store.unlink_lane_issue("a").unwrap();
        assert_eq!(store.lane_issue("a").unwrap(), None);
        assert_eq!(store.landing_issue("chg").unwrap(), Some(id));
        store.set_issue_sync_value("cursor:o/r", "x").unwrap();
        assert_eq!(
            store.issue_sync_value("cursor:o/r").unwrap().as_deref(),
            Some("x")
        );
    }
}
