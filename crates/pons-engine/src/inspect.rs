//! Read-only questions about changes: `why` (who wrote this line, and why)
//! and `review` (a change, intent first).
//!
//! For now both shell out to the git CLI (`git blame`, `git diff`), which is
//! fast and correct on large repos. They can move onto the engine's own
//! store later without changing their output.

use std::collections::HashMap;
use std::path::Path;

use jj_lib::object_id::ObjectId as _;
use pons_core::CheckResult;
use serde::{Deserialize, Serialize};

use crate::checks::git_output;
use crate::error::{Error, Result};
use crate::repo::{LaneView, PonsRepo};

/// How much diff `review` returns.
const REVIEW_DIFF_LIMIT: usize = 200 * 1024;

/// A run of consecutive lines written by the same change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhyHunk {
    /// First and last line, 1-based, in the file as of the revision asked about.
    pub start_line: usize,
    pub end_line: usize,
    pub commit_id: String,
    /// "landed" (Pons landed it), "unlanded" (still in a lane) or "git"
    /// (made outside Pons; only git's author is known).
    pub source: String,
    pub change_id: Option<String>,
    pub lane: Option<String>,
    /// The change's intent, or the commit subject for plain git commits.
    pub intent: String,
    /// e.g. `agent:claude@claude-opus-5-5`.
    pub actor: Option<String>,
    pub thread: Option<String>,
    /// Checks recorded as passing when it landed.
    pub checks: Vec<String>,
    /// Git author name and time (Unix seconds).
    pub author: String,
    pub author_time: i64,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhyOutcome {
    pub path: String,
    /// "trunk" or the lane name.
    pub revision: String,
    pub commit_id: String,
    pub hunks: Vec<WhyHunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileList {
    /// "trunk" or the lane name.
    pub revision: String,
    pub commit_id: String,
    /// Repo-relative paths, sorted.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileStat {
    pub path: String,
    /// None for binary files.
    pub added: Option<u64>,
    pub deleted: Option<u64>,
}

/// A lane's change, intent first, with everything needed to decide whether
/// to land it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    #[serde(flatten)]
    pub view: LaneView,
    pub base_commit_id: String,
    /// The change's git tree; with `base_commit_id`, the version reviewed.
    #[serde(default)]
    pub tree_id: String,
    pub trunk_commit_id: String,
    pub stats: Vec<FileStat>,
    pub diff: String,
    pub diff_truncated: bool,
    /// Latest result of each check on exactly this change (output omitted).
    pub checks: Vec<CheckResult>,
    /// Checks configured in trunk's `pons.toml`.
    pub configured_checks: Vec<String>,
    pub require_checks: bool,
    /// Whether `pons land` would go through right now.
    pub ready: bool,
    /// Why it wouldn't, in plain words.
    pub blockers: Vec<String>,
    /// Out-of-scope files, protected files and approval.
    #[serde(flatten)]
    pub rules: crate::scope::LaneRules,
    /// Added lines that look like secrets (not waived by `[secrets] allow`).
    #[serde(default)]
    pub secrets: Vec<crate::SecretFinding>,
    /// Other open lanes that change the same lines as this one, so
    /// whichever lands second conflicts (#197). A warning, not a blocker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlaps: Vec<crate::LaneOverlap>,
}

impl Review {
    /// The version this is a review of (`None` from an older ponsd).
    pub fn version(&self) -> Option<crate::LaneVersion> {
        (!self.tree_id.is_empty()).then(|| crate::LaneVersion {
            tree_id: self.tree_id.clone(),
            parent_id: self.base_commit_id.clone(),
        })
    }
}

impl PonsRepo {
    /// Which change wrote each line of `path` (relative to the repo root),
    /// as of a lane's current change or trunk. `line` limits it to one line.
    pub async fn why(
        &self,
        path: &str,
        line: Option<usize>,
        lane: Option<&str>,
    ) -> Result<WhyOutcome> {
        let path = normalize_path(path)?;
        let (revision, commit_id, lane_record) = match lane {
            Some(name) => {
                let (_, commit, lane) = self.lane_commit(name).await?;
                (name.to_owned(), commit.id().hex(), Some(lane))
            }
            None => {
                let repo = self.load_repo().await?;
                let trunk = self.trunk_commit(&repo).await?;
                ("trunk".to_owned(), trunk.id().hex(), None)
            }
        };
        let mut args = vec!["blame".to_owned(), "--porcelain".to_owned()];
        if let Some(line) = line {
            if line == 0 {
                return Err(Error::Invalid("line numbers start at 1".into()));
            }
            args.push(format!("-L{line},{line}"));
        }
        args.extend([commit_id.clone(), "--".to_owned(), path.clone()]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let porcelain = git_output(&self.root, &args).map_err(|err| match err {
            Error::Backend { message, .. } => {
                Error::Invalid(format!("can't blame {path} in {revision}: {message}"))
            }
            other => other,
        })?;

        let mut infos: HashMap<String, WhyHunk> = HashMap::new();
        let mut hunks: Vec<WhyHunk> = Vec::new();
        for entry in parse_porcelain(&porcelain) {
            if !infos.contains_key(&entry.sha) {
                let info = self.attribute(&entry, &commit_id, lane_record.as_ref())?;
                infos.insert(entry.sha.clone(), info);
            }
            match hunks.last_mut() {
                Some(last) if last.commit_id == entry.sha && last.end_line + 1 == entry.line => {
                    last.end_line = entry.line;
                    last.lines.push(entry.text);
                }
                _ => {
                    let mut hunk = infos[&entry.sha].clone();
                    hunk.start_line = entry.line;
                    hunk.end_line = entry.line;
                    hunk.lines = vec![entry.text];
                    hunks.push(hunk);
                }
            }
        }
        Ok(WhyOutcome {
            path,
            revision,
            commit_id,
            hunks,
        })
    }

    fn attribute(
        &self,
        entry: &BlameEntry,
        revision_commit: &str,
        lane: Option<&pons_core::Lane>,
    ) -> Result<WhyHunk> {
        let mut hunk = WhyHunk {
            start_line: 0,
            end_line: 0,
            commit_id: entry.sha.clone(),
            source: "git".into(),
            change_id: None,
            lane: None,
            intent: clean_intent(&entry.summary),
            actor: None,
            thread: None,
            checks: Vec::new(),
            author: entry.author.clone(),
            author_time: entry.author_time,
            lines: Vec::new(),
        };
        if let Some(lane) = lane
            && entry.sha == revision_commit
        {
            hunk.source = "unlanded".into();
            hunk.change_id = Some(lane.change_id.clone());
            hunk.lane = Some(lane.name.clone());
            hunk.intent = clean_intent(&lane.intent);
            hunk.actor = Some(lane.provenance.actor.to_string());
            hunk.thread = lane.provenance.thread.clone();
            return Ok(hunk);
        }
        let message =
            git_output(&self.root, &["show", "-s", "--format=%B", &entry.sha]).unwrap_or_default();
        if let Some(subject) = commit_subject(&message) {
            hunk.intent = subject;
        }
        let trailers = parse_trailers(&message);
        hunk.checks = trailers
            .iter()
            .filter(|(k, _)| k == "Pons-Check")
            .map(|(_, v)| v.split_whitespace().next().unwrap_or("").to_owned())
            .collect();
        let trailer = |key: &str| {
            trailers
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        if let Some(landing) = self.meta.landing_for_commit(&entry.sha)? {
            hunk.source = "landed".into();
            hunk.change_id = Some(landing.change_id);
            hunk.lane = Some(landing.lane);
            let intent = clean_intent(&landing.intent);
            if !intent.is_empty() {
                hunk.intent = intent;
            }
            hunk.actor = Some(landing.provenance.actor.to_string());
            hunk.thread = landing.provenance.thread;
        } else if let Some(change) = trailer("Pons-Change") {
            // Landed by Pons elsewhere (another machine, or .pons was reset):
            // the trailers in the commit still say who and why.
            hunk.source = "landed".into();
            hunk.change_id = Some(change);
            hunk.lane = trailer("Pons-Lane");
            hunk.actor = trailer("Pons-Actor");
            hunk.thread = trailer("Pons-Thread");
        }
        if hunk.intent.is_empty() {
            // The commit message was nothing but trailers: use the intent
            // Pons recorded for the change or its lane, if it still knows it.
            hunk.intent = self.recorded_intent(hunk.change_id.as_deref(), hunk.lane.as_deref());
        }
        Ok(hunk)
    }

    fn recorded_intent(&self, change_id: Option<&str>, lane: Option<&str>) -> String {
        let from_landing = change_id
            .and_then(|c| self.meta.landing_for_change(c).ok().flatten())
            .map(|l| clean_intent(&l.intent))
            .filter(|i| !i.is_empty());
        let from_lane = || {
            lane.and_then(|l| self.meta.get_lane(l).ok().flatten())
                .map(|l| clean_intent(&l.intent))
                .filter(|i| !i.is_empty())
        };
        from_landing.or_else(from_lane).unwrap_or_default()
    }

    /// Every tracked file as of a lane's current change, or trunk.
    pub async fn files(&self, lane: Option<&str>) -> Result<FileList> {
        let (revision, commit_id) = match lane {
            Some(name) => {
                let (_, commit, _) = self.lane_commit(name).await?;
                (name.to_owned(), commit.id().hex())
            }
            None => {
                let repo = self.load_repo().await?;
                (
                    "trunk".to_owned(),
                    self.trunk_commit(&repo).await?.id().hex(),
                )
            }
        };
        let listing = git_output(
            &self.root,
            &["ls-tree", "-r", "-z", "--name-only", &commit_id],
        )?;
        let files = listing
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(FileList {
            revision,
            commit_id,
            files,
        })
    }

    /// A lane's change, intent first, and whether it's ready to land.
    pub async fn review(&self, lane_name: &str) -> Result<Review> {
        let (repo, commit, lane) = self.lane_commit(lane_name).await?;
        let view = self.view_lane(&repo, lane).await?;
        let trunk = self.trunk_commit(&repo).await?;
        let commit_id = commit.id().hex();
        let crate::LaneVersion {
            tree_id,
            parent_id: base,
        } = self.version_of(&commit)?;

        let mut stats = Vec::new();
        for line in git_output(&self.root, &["diff", "--numstat", &base, &commit_id])?.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(added), Some(deleted), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            stats.push(FileStat {
                path: path.to_owned(),
                added: added.parse().ok(),
                deleted: deleted.parse().ok(),
            });
        }
        let mut diff = git_output(&self.root, &["diff", &base, &commit_id])?;
        let diff_truncated = diff.len() > REVIEW_DIFF_LIMIT;
        if diff_truncated {
            let mut cut = REVIEW_DIFF_LIMIT;
            while !diff.is_char_boundary(cut) {
                cut -= 1;
            }
            diff.truncate(cut);
        }

        let project = self.project_config_at(&trunk.id().hex())?;
        let checks: Vec<CheckResult> = self
            .checks_for_commit(&commit)?
            .into_iter()
            .map(|c| CheckResult {
                output: String::new(),
                ..c
            })
            .collect();

        let mut blockers = Vec::new();
        if view.files.is_empty() {
            blockers.push("no changes yet".to_owned());
        }
        if view.has_conflict {
            blockers.push("has conflicts to resolve".to_owned());
        }
        let gated = project.land.require_checks && !project.checks.is_empty();
        if gated {
            if !view.on_trunk_tip {
                blockers.push(format!(
                    "behind trunk; run `pons sync {lane_name}` then `pons test {lane_name}`"
                ));
            } else {
                let unmet = self.unmet_checks(&project, &commit)?;
                if !unmet.is_empty() {
                    blockers.push(format!("checks not passed: {}", unmet.join(", ")));
                }
            }
        }
        let changed: Vec<String> = view.files.iter().map(|f| f.path.clone()).collect();
        let rules = self.lane_rules(lane_name, &changed, &project, &commit)?;
        blockers.extend(rules.blockers(lane_name, view.scope.as_ref()));
        let (secrets, _) = self.secret_findings(&commit, &project, &[])?;
        if !secrets.is_empty() {
            blockers.push(format!(
                "possible secrets: {} (waive false positives with `pons land {lane_name} --allow-secret <file:line>`)",
                crate::secrets::describe(&secrets)
            ));
        }
        // Other lanes are compared as last snapshotted: cheap, and a
        // warning doesn't need their very latest keystroke. Best effort.
        let overlaps = if view.files.is_empty() {
            Vec::new()
        } else {
            self.overlaps_in(&repo, Some(lane_name))
                .await
                .unwrap_or_default()
        };
        Ok(Review {
            rules,
            secrets,
            overlaps,
            ready: blockers.is_empty(),
            blockers,
            base_commit_id: base,
            tree_id,
            trunk_commit_id: trunk.id().hex(),
            stats,
            diff,
            diff_truncated,
            checks,
            configured_checks: project.checks.iter().map(|c| c.name.clone()).collect(),
            require_checks: project.land.require_checks,
            view,
        })
    }
}

/// Repo-relative path with `/` separators, refusing anything that escapes
/// the repo.
fn normalize_path(path: &str) -> Result<String> {
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        match part {
            std::path::Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
            std::path::Component::CurDir => {}
            _ => {
                return Err(Error::Invalid(format!(
                    "{path:?} must be a path inside the repo, relative to its root"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(Error::Invalid("no file given".into()));
    }
    Ok(parts.join("/"))
}

struct BlameEntry {
    sha: String,
    line: usize,
    text: String,
    author: String,
    author_time: i64,
    summary: String,
}

/// Parse `git blame --porcelain`. Commit details appear only the first time
/// a commit shows up, so they're remembered and copied to later lines.
fn parse_porcelain(text: &str) -> Vec<BlameEntry> {
    let mut known: HashMap<String, (String, i64, String)> = HashMap::new();
    let mut out = Vec::new();
    let mut current: Option<(String, usize)> = None;
    let mut author = String::new();
    let mut author_time = 0;
    let mut summary = String::new();
    for line in text.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            if let Some((sha, final_line)) = current.take() {
                let entry = known
                    .entry(sha.clone())
                    .or_insert_with(|| (author.clone(), author_time, summary.clone()));
                out.push(BlameEntry {
                    sha,
                    line: final_line,
                    text: content.to_owned(),
                    author: entry.0.clone(),
                    author_time: entry.1,
                    summary: entry.2.clone(),
                });
            }
            continue;
        }
        let mut words = line.split(' ');
        let first = words.next().unwrap_or("");
        if current.is_none() && first.len() >= 40 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
            let final_line = words.nth(1).and_then(|w| w.parse().ok()).unwrap_or(0);
            current = Some((first.to_owned(), final_line));
            author.clear();
            author_time = 0;
            summary.clear();
            continue;
        }
        let rest = line.split_once(' ').map(|(_, r)| r).unwrap_or("");
        match first {
            "author" => author = rest.to_owned(),
            "author-time" => author_time = rest.parse().unwrap_or(0),
            "summary" => summary = rest.to_owned(),
            _ => {}
        }
    }
    out
}

/// Whether a line is a Pons trailer (`Pons-Change: abc`), which never
/// belongs in an intent or summary.
fn is_pons_trailer(line: &str) -> bool {
    let Some((key, _)) = line.trim().split_once(':') else {
        return false;
    };
    key.starts_with("Pons-") && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// An intent with any `Pons-*:` trailer lines removed.
fn clean_intent(text: &str) -> String {
    text.lines()
        .filter(|l| !is_pons_trailer(l))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// The first line of a commit message that is neither blank nor a Pons
/// trailer; None when the message is only trailers.
fn commit_subject(message: &str) -> Option<String> {
    message
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !is_pons_trailer(l))
        .map(str::to_owned)
}

/// `Key: value` lines in the last paragraph of a commit message.
fn parse_trailers(message: &str) -> Vec<(String, String)> {
    let last = message.trim_end().rsplit("\n\n").next().unwrap_or("");
    last.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(": ")?;
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return None;
            }
            Some((key.to_owned(), value.trim().to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain() {
        let sha_a = "a".repeat(40);
        let sha_b = "b".repeat(40);
        let text = format!(
            "{sha_a} 1 1 2\nauthor Ann\nauthor-time 100\nsummary first\nfilename f\n\tone\n\
             {sha_a} 2 2\n\ttwo\n\
             {sha_b} 1 3 1\nauthor Bob\nauthor-time 200\nsummary second\nfilename f\n\tthree\n"
        );
        let entries = parse_porcelain(&text);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].author, "Ann");
        assert_eq!(entries[1].line, 2);
        assert_eq!(entries[2].summary, "second");
        assert_eq!(entries[2].text, "three");
    }

    #[test]
    fn trailers_and_paths() {
        let t = parse_trailers("Fix it\n\nbody\n\nPons-Change: abc\nPons-Actor: agent:claude\n");
        assert_eq!(t[0], ("Pons-Change".into(), "abc".into()));
        assert_eq!(normalize_path("./src//a.rs").unwrap(), "src/a.rs");
        assert!(normalize_path("../x").is_err());
        assert!(normalize_path("/etc/passwd").is_err());
    }

    #[test]
    fn subjects_skip_pons_trailers() {
        assert_eq!(
            commit_subject("Fix it\n\nbody\n\nPons-Change: abc\n").as_deref(),
            Some("Fix it")
        );
        // A message that is only trailers has no subject (the bug in #92).
        assert_eq!(
            commit_subject("Pons-Change: Iskzny\nPons-Lane: l\nPons-Actor: agent:claude\n"),
            None
        );
        assert_eq!(
            commit_subject("\nPons-Change: abc\n\nReal subject\n").as_deref(),
            Some("Real subject")
        );
        assert_eq!(clean_intent("Pons-Change: Iskzny"), "");
        assert_eq!(clean_intent("Cache lookups\nPons-Lane: l"), "Cache lookups");
        assert_eq!(clean_intent("Note: not a trailer"), "Note: not a trailer");
    }
}
