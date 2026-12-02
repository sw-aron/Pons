//! Secret scanning: before a change lands, look at the lines it adds for
//! things that look like credentials (cloud keys, tokens, private keys,
//! `password = "..."`).
//!
//! Matchers are hand-written (no regex dependency) and deliberately
//! conservative: a false positive costs a `--allow-secret` waiver, a false
//! negative can cost a leaked key. Findings never carry the secret itself,
//! only a redacted prefix.

use jj_lib::commit::Commit;
use jj_lib::object_id::ObjectId as _;
use pons_core::project::ProjectConfig;
use serde::{Deserialize, Serialize};

use crate::checks::{first_parent, git_output};
use crate::error::{Error, Result};
use crate::repo::PonsRepo;

/// One added line that looks like it holds a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    /// Repo-relative path.
    pub path: String,
    /// 1-based line in the lane's version of the file.
    pub line: usize,
    /// What it looks like, e.g. "AWS access key".
    pub kind: String,
    /// The first few characters and the length; never the secret.
    pub redacted: String,
}

impl SecretFinding {
    /// `path:line`, the form `--allow-secret` takes.
    pub fn location(&self) -> String {
        format!("{}:{}", self.path, self.line)
    }
}

/// Result of `pons scan`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanOutcome {
    pub lane: String,
    pub commit_id: String,
    /// Findings that would block landing.
    pub findings: Vec<SecretFinding>,
    /// Findings waived by `[secrets] allow` in trunk's `pons.toml`.
    pub allowed: Vec<SecretFinding>,
}

impl PonsRepo {
    /// Scan the lines a lane's change adds for likely secrets.
    pub async fn scan_secrets(&self, lane: &str) -> Result<ScanOutcome> {
        let (repo, commit, _) = self.lane_commit(lane).await?;
        let trunk = self.trunk_commit(&repo).await?;
        let project = self.project_config_at(&trunk.id().hex())?;
        let (findings, allowed) = self.secret_findings(&commit, &project, &[])?;
        Ok(ScanOutcome {
            lane: lane.to_owned(),
            commit_id: commit.id().hex(),
            findings,
            allowed,
        })
    }

    /// Findings in `commit`'s added lines, split into (blocking, waived).
    /// `waivers` are `path:line` or `path` entries from `--allow-secret`.
    pub(crate) fn secret_findings(
        &self,
        commit: &Commit,
        project: &ProjectConfig,
        waivers: &[String],
    ) -> Result<(Vec<SecretFinding>, Vec<SecretFinding>)> {
        let base = first_parent(commit)?;
        let diff = git_output(
            &self.root,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--unified=0",
                &base,
                &commit.id().hex(),
            ],
        )?;
        let mut blocking = Vec::new();
        let mut allowed = Vec::new();
        for finding in scan_diff(&diff) {
            let waived = waivers.iter().any(|w| waiver_matches(w, &finding))
                || project
                    .secrets
                    .allow
                    .iter()
                    .any(|g| glob_match(g, &finding.path));
            if waived {
                allowed.push(finding);
            } else {
                blocking.push(finding);
            }
        }
        // The exact value of a brokered secret is the strongest signal there
        // is. Path globs in `[secrets] allow` don't waive it (a fixture never
        // needs a real key); an explicit `--allow-secret file:line` does.
        let brokered = brokered_values(&self.root)?;
        if !brokered.is_empty() {
            for (path, line, text) in added_lines(&diff) {
                let Some(name) = brokered.find_in(text) else {
                    continue;
                };
                let finding = SecretFinding {
                    path,
                    line,
                    kind: format!("Pons secret {name}"),
                    redacted: format!("[secret:{name}]"),
                };
                // Replace a pattern finding for the same line: this one says more.
                blocking.retain(|f: &SecretFinding| f.location() != finding.location());
                allowed.retain(|f: &SecretFinding| f.location() != finding.location());
                if waivers.iter().any(|w| waiver_matches(w, &finding)) {
                    allowed.push(finding);
                } else {
                    blocking.push(finding);
                }
            }
        }
        Ok((blocking, allowed))
    }

    /// Refuse to land when the change adds unwaived secrets.
    pub(crate) fn enforce_secret_scan(
        &self,
        lane: &str,
        commit: &Commit,
        project: &ProjectConfig,
        waivers: &[String],
    ) -> Result<()> {
        let (findings, _) = self.secret_findings(commit, project, waivers)?;
        if findings.is_empty() {
            return Ok(());
        }
        Err(Error::SecretsFound {
            lane: lane.to_owned(),
            found: describe(&findings),
            first: findings[0].location(),
        })
    }
}

/// `a.txt:3 (AWS access key, AKIA…20 chars), ...` for messages.
pub(crate) fn describe(findings: &[SecretFinding]) -> String {
    findings
        .iter()
        .map(|f| format!("{} ({}, {})", f.location(), f.kind, f.redacted))
        .collect::<Vec<_>>()
        .join("; ")
}

fn waiver_matches(waiver: &str, finding: &SecretFinding) -> bool {
    let waiver = waiver.trim().trim_start_matches("./");
    match waiver.rsplit_once(':') {
        Some((path, line)) if line.parse::<usize>().is_ok() => {
            path == finding.path && line.parse::<usize>().ok() == Some(finding.line)
        }
        _ => waiver == finding.path,
    }
}

/// The values of every brokered secret in scope for this repo (none, and no
/// keychain access, when the user has no secrets).
fn brokered_values(root: &std::path::Path) -> Result<pons_core::broker::Injection> {
    let secrets = pons_core::broker::select_in_scope(Some(root)).map_err(Error::Invalid)?;
    pons_core::broker::Injection::load(&secrets)
        .map_err(|e| Error::Invalid(format!("secret scan: {e}")))
}

/// Added lines of a `git diff --unified=0`: (path, 1-based line, text).
pub fn added_lines(diff: &str) -> Vec<(String, usize, &str)> {
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    let mut line_no = 0usize;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            path = rest.strip_prefix("b/").map(str::to_owned);
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("diff --git ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            line_no = rest
                .split_whitespace()
                .find_map(|w| w.strip_prefix('+'))
                .and_then(|w| w.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            continue;
        }
        if let Some(added) = line.strip_prefix('+') {
            if let Some(p) = &path {
                out.push((p.clone(), line_no, added));
            }
            line_no += 1;
        }
    }
    out
}

/// Scan a `git diff --unified=0` for secrets on added lines.
pub fn scan_diff(diff: &str) -> Vec<SecretFinding> {
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    let mut line_no = 0usize;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            path = rest.strip_prefix("b/").map(str::to_owned);
            if rest == "/dev/null" {
                path = None;
            }
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("diff --git ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@
            line_no = rest
                .split_whitespace()
                .find_map(|w| w.strip_prefix('+'))
                .and_then(|w| w.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            continue;
        }
        if let Some(added) = line.strip_prefix('+') {
            if let Some(p) = &path
                && let Some((kind, secret)) = detect(added)
            {
                out.push(SecretFinding {
                    path: p.clone(),
                    line: line_no,
                    kind: kind.to_owned(),
                    redacted: redact(kind, &secret),
                });
            }
            line_no += 1;
        }
    }
    out
}

fn redact(kind: &str, secret: &str) -> String {
    let len = secret.chars().count();
    // Known prefixes (AKIA, ghp_, sk-ant-) are public; show them. For
    // generic assignments show only two characters.
    let shown = if kind == "secret assignment" {
        2
    } else {
        4.min(len / 3)
    };
    let prefix: String = secret.chars().take(shown).collect();
    format!("{prefix}…{len} chars")
}

/// A known key format: prefix, kind, minimum body length, body characters.
type Prefixed = (&'static str, &'static str, usize, fn(u8) -> bool);

/// The first thing on the line that looks like a secret: (kind, the secret).
pub fn detect(line: &str) -> Option<(&'static str, String)> {
    if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY") {
        let start = line.find("-----BEGIN ").unwrap_or(0);
        return Some(("private key", line[start..].trim().to_owned()));
    }
    let prefixed: &[Prefixed] = &[
        ("AKIA", "AWS access key", 16, is_upper_alnum),
        ("ASIA", "AWS access key", 16, is_upper_alnum),
        ("github_pat_", "GitHub token", 22, is_token_char),
        ("ghp_", "GitHub token", 36, is_alnum),
        ("gho_", "GitHub token", 36, is_alnum),
        ("ghu_", "GitHub token", 36, is_alnum),
        ("ghs_", "GitHub token", 36, is_alnum),
        ("ghr_", "GitHub token", 36, is_alnum),
        ("sk-ant-", "Anthropic API key", 24, is_key_char),
        ("xoxb-", "Slack token", 10, is_key_char),
        ("xoxa-", "Slack token", 10, is_key_char),
        ("xoxp-", "Slack token", 10, is_key_char),
        ("xoxr-", "Slack token", 10, is_key_char),
        ("xoxs-", "Slack token", 10, is_key_char),
        ("sk-", "OpenAI API key", 20, is_key_char),
    ];
    let bytes = line.as_bytes();
    for &(prefix, kind, min_len, allowed) in prefixed {
        let mut from = 0;
        while let Some(found) = line[from..].find(prefix) {
            let start = from + found;
            from = start + prefix.len();
            // Must start a token: `xsk-...` or `mask-...` aren't keys.
            if start > 0 && is_key_char(bytes[start - 1]) {
                continue;
            }
            if prefix == "sk-" && line[start..].starts_with("sk-ant-") {
                continue;
            }
            let body_len = bytes[from..].iter().take_while(|b| allowed(**b)).count();
            if body_len < min_len {
                continue;
            }
            let body = &line[from..from + body_len];
            // Real keys mix letters and digits; `sk-this-is-not-a-key` doesn't.
            if !body.bytes().any(|b| b.is_ascii_digit())
                || !body.bytes().any(|b| b.is_ascii_alphabetic())
            {
                continue;
            }
            return Some((kind, line[start..from + body_len].to_owned()));
        }
    }
    generic_assignment(line).map(|s| ("secret assignment", s))
}

/// `password = "..."`, `api_key: '...'`, `"token": "..."` with a long,
/// random-looking value.
fn generic_assignment(line: &str) -> Option<String> {
    const NAMES: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "access_key",
        "private_key",
    ];
    let lower = line.to_ascii_lowercase();
    for name in NAMES {
        let mut from = 0;
        while let Some(found) = lower[from..].find(name) {
            let after_name = from + found + name.len();
            from = after_name;
            // Rest of the identifier (e.g. `secret_key`), closing quote, then `=` or `:`.
            let rest = &line[after_name..];
            let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
            let rest = rest.trim_start_matches(['"', '\'']).trim_start();
            let rest = if let Some(r) = rest.strip_prefix(":=") {
                r
            } else if let Some(r) = rest.strip_prefix("=") {
                r
            } else if let Some(r) = rest.strip_prefix(':') {
                r
            } else {
                continue;
            };
            let rest = rest.trim_start();
            let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                continue;
            };
            let value: String = rest[1..].chars().take_while(|c| *c != quote).collect();
            if looks_random(&value) {
                return Some(value);
            }
        }
    }
    None
}

fn looks_random(value: &str) -> bool {
    if value.len() < 16 || value.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    const PLACEHOLDERS: &[&str] = &[
        "${",
        "{{",
        "<",
        "xxxx",
        "example",
        "changeme",
        "your",
        "placeholder",
        "dummy",
        "redacted",
        "****",
    ];
    if PLACEHOLDERS.iter().any(|p| lower.contains(p)) {
        return false;
    }
    let has_digit = value.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = value.bytes().any(|b| b.is_ascii_alphabetic());
    has_digit && has_alpha && entropy(value) >= 3.5
}

/// Shannon entropy in bits per character.
fn entropy(value: &str) -> f64 {
    let mut counts = [0usize; 256];
    for b in value.bytes() {
        counts[b as usize] += 1;
    }
    let len = value.len() as f64;
    counts
        .iter()
        .filter(|c| **c > 0)
        .map(|c| {
            let p = *c as f64 / len;
            -p * p.log2()
        })
        .sum()
}

fn is_upper_alnum(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Match a repo-relative path against a glob: `*` and `?` stay within one
/// path segment, `**` spans any number of segments. A glob without `/`
/// also matches the file name anywhere (like `.gitignore`).
pub fn glob_match(glob: &str, path: &str) -> bool {
    let glob = glob.trim().trim_start_matches("./");
    if !glob.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        if segment_match(glob.as_bytes(), name.as_bytes()) {
            return true;
        }
    }
    let globs: Vec<&str> = glob.split('/').collect();
    let parts: Vec<&str> = path.split('/').collect();
    match_segments(&globs, &parts)
}

fn match_segments(globs: &[&str], parts: &[&str]) -> bool {
    match globs.split_first() {
        None => parts.is_empty(),
        Some((&"**", rest)) => (0..=parts.len()).any(|i| match_segments(rest, &parts[i..])),
        Some((g, rest)) => match parts.split_first() {
            Some((p, parts)) => {
                segment_match(g.as_bytes(), p.as_bytes()) && match_segments(rest, parts)
            }
            None => false,
        },
    }
}

fn segment_match(glob: &[u8], name: &[u8]) -> bool {
    match glob.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|i| segment_match(rest, &name[i..])),
        Some((b'?', rest)) => !name.is_empty() && segment_match(rest, &name[1..]),
        Some((c, rest)) => name.first() == Some(c) && segment_match(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_secrets() {
        let cases = [
            ("aws = AKIAIOSFODNN7EXAMPLE1", "AWS access key"),
            (
                "token: ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
                "GitHub token",
            ),
            (
                "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
                "GitHub token",
            ),
            (
                "ANTHROPIC_API_KEY=sk-ant-api03-abcDEF123456ghiJKL789mnoPQR",
                "Anthropic API key",
            ),
            (
                "OPENAI_API_KEY=sk-proj-abc123DEF456ghi789JKL012",
                "OpenAI API key",
            ),
            ("slack: xoxb-1234567890-abcdefghij", "Slack token"),
            ("-----BEGIN RSA PRIVATE KEY-----", "private key"),
            (
                r#"db_password = "q8Zr2LmX9vTk4WpN7sYb""#,
                "secret assignment",
            ),
            (
                r#"  "api_key": 'Hf83kLq0ZpX72mNvBc41'"#,
                "secret assignment",
            ),
        ];
        for (line, kind) in cases {
            assert_eq!(detect(line).map(|d| d.0), Some(kind), "{line}");
        }
    }

    #[test]
    fn ignores_lookalikes() {
        for line in [
            "let task = sk-learn;",
            "mask-abcdefghijklmnopqrstuvwxyz0123",
            "sk-this-is-definitely-not-a-key-at-all",
            r#"password = "changeme-changeme-123""#,
            r#"password = "${DB_PASSWORD_FROM_ENV_1}""#,
            r#"token = "short1""#,
            r#"secret = "aaaaaaaaaaaaaaaaaaaaaaaa1""#,
            "fn get_token(&self) -> String {",
            "-----BEGIN PUBLIC KEY-----",
        ] {
            assert_eq!(detect(line), None, "{line}");
        }
    }

    #[test]
    fn scans_only_added_lines_with_line_numbers() {
        let diff = "diff --git a/a.env b/a.env\n--- a/a.env\n+++ b/a.env\n@@ -1,0 +2,2 @@\n+ok=1\n+KEY=AKIAIOSFODNN7EXAMPLE\n@@ -9 +10,0 @@\n-old=AKIAIOSFODNN7EXAMPLE2\n";
        let found = scan_diff(diff);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].location(), "a.env:3");
        assert_eq!(found[0].redacted, "AKIA…20 chars");
        assert!(!found[0].redacted.contains("IOSFODNN"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("tests/fixtures/**", "tests/fixtures/a/b.pem"));
        assert!(glob_match("*.pem", "deep/dir/key.pem"));
        assert!(glob_match("src/*.rs", "src/a.rs"));
        assert!(!glob_match("src/*.rs", "src/x/a.rs"));
        assert!(glob_match("**/fake_*", "a/b/fake_keys.txt"));
        assert!(!glob_match("tests/**", "src/tests.rs"));
    }
}
