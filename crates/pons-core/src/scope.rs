//! Lane scopes and approvals: which paths a lane may change, and the human
//! sign-off a change to a protected path needs.
//!
//! Globs are repo-relative paths with `/` separators:
//!
//! - `*` matches any characters within one path segment, `?` one character;
//! - `**` as a whole segment matches any number of segments (including none);
//! - a glob also matches everything below a directory it matches, so
//!   `src/auth` means the same as `src/auth/**`;
//! - a leading `./` or `/` is ignored, and a trailing `/` means the folder.
//!
//! Character classes (`[abc]`) aren't supported; `[` is matched literally.

use serde::{Deserialize, Serialize};

use crate::{Actor, ParseError};

/// The paths a lane may change. A lane without a scope may change anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneScope {
    /// Normalized globs (see the module docs).
    pub globs: Vec<String>,
    /// An exclusive scope is a lock: no other open lane may hold an
    /// exclusive scope that overlaps it.
    pub exclusive: bool,
}

/// A human's sign-off on one exact version of a lane's change (its tree on
/// its parent), required to land changes to protected paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub lane: String,
    pub change_id: String,
    pub commit_id: String,
    pub tree_id: String,
    pub parent_id: String,
    pub actor: Actor,
    /// The protected files the change touched when it was approved.
    pub files: Vec<String>,
    /// Unix seconds.
    pub created_at: i64,
}

impl LaneScope {
    /// Validate and normalize globs. Fails on an empty list, an empty glob,
    /// or one that leaves the repo (`..`).
    pub fn new(globs: &[String], exclusive: bool) -> Result<Self, ParseError> {
        let mut out: Vec<String> = Vec::new();
        for glob in globs {
            let glob = normalize_glob(glob)?;
            if !out.contains(&glob) {
                out.push(glob);
            }
        }
        if out.is_empty() {
            return Err(ParseError(
                "a scope needs at least one path glob (use --clear to remove the scope)".into(),
            ));
        }
        Ok(Self {
            globs: out,
            exclusive,
        })
    }

    /// Whether the lane may change `path` (repo-relative).
    pub fn allows(&self, path: &str) -> bool {
        self.globs.iter().any(|g| glob_matches(g, path))
    }

    /// A pair of globs (ours, theirs) that might both match some path, if any.
    pub fn overlap(&self, other: &LaneScope) -> Option<(String, String)> {
        for a in &self.globs {
            for b in &other.globs {
                if globs_may_overlap(a, b) {
                    return Some((a.clone(), b.clone()));
                }
            }
        }
        None
    }
}

/// Clean up a glob: trim, drop a leading `./` or `/`, turn a trailing `/`
/// into `/**`, and refuse empty globs and `..`.
pub fn normalize_glob(glob: &str) -> Result<String, ParseError> {
    let mut g = glob.trim().replace('\\', "/");
    while let Some(rest) = g.strip_prefix("./") {
        g = rest.to_owned();
    }
    let g = g.trim_start_matches('/');
    let dir = g.ends_with('/');
    let segments: Vec<&str> = g
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if segments.is_empty() {
        return Err(ParseError(format!(
            "empty path glob {glob:?} (use \"**\" for everything)"
        )));
    }
    if segments.contains(&"..") {
        return Err(ParseError(format!(
            "path glob {glob:?} leaves the repo (\"..\")"
        )));
    }
    let mut out = segments.join("/");
    if dir && !out.ends_with("**") {
        out.push_str("/**");
    }
    Ok(out)
}

fn has_wildcard(segment: &str) -> bool {
    segment.contains(['*', '?'])
}

/// Whether a normalized glob matches a repo-relative path (or one of its
/// parent directories).
pub fn glob_matches(glob: &str, path: &str) -> bool {
    let g: Vec<&str> = glob.split('/').collect();
    let p: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&g, &p)
}

fn match_segments(g: &[&str], p: &[&str]) -> bool {
    match g.split_first() {
        // Every glob segment matched: the path is it or something below it.
        None => true,
        Some((&"**", rest)) => {
            match_segments(rest, p) || (!p.is_empty() && match_segments(g, &p[1..]))
        }
        Some((seg, rest)) => match p.split_first() {
            Some((first, prest)) => segment_matches(seg, first) && match_segments(rest, prest),
            None => false,
        },
    }
}

/// `*` and `?` within one segment.
fn segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// The segments before the first one with a wildcard.
fn literal_prefix(glob: &str) -> Vec<&str> {
    glob.split('/').take_while(|s| !has_wildcard(s)).collect()
}

/// Conservative overlap test: two globs may overlap when one's literal
/// prefix (the folders before the first wildcard) is a prefix of the
/// other's. It never misses a real overlap, but can report one that isn't
/// there (`src/*.rs` and `src/auth/**` are reported as overlapping).
pub fn globs_may_overlap(a: &str, b: &str) -> bool {
    let (pa, pb) = (literal_prefix(a), literal_prefix(b));
    let n = pa.len().min(pb.len());
    pa[..n] == pb[..n]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(globs: &[&str]) -> Vec<String> {
        globs.iter().map(|g| (*g).to_owned()).collect()
    }

    #[test]
    fn normalizes() {
        assert_eq!(normalize_glob("./src/auth/").unwrap(), "src/auth/**");
        assert_eq!(normalize_glob("/docs/*.md").unwrap(), "docs/*.md");
        assert_eq!(normalize_glob("**").unwrap(), "**");
        assert!(normalize_glob("").is_err());
        assert!(normalize_glob("../x").is_err());
        assert!(LaneScope::new(&[], false).is_err());
    }

    #[test]
    fn matches() {
        let cases = [
            ("src/auth/**", "src/auth/token.rs", true),
            ("src/auth/**", "src/auth/deep/x.rs", true),
            ("src/auth/**", "src/authx/a.rs", false),
            ("src/auth", "src/auth/a.rs", true),
            ("src/auth", "src/auth", true),
            ("docs/*.md", "docs/a.md", true),
            ("docs/*.md", "docs/sub/a.md", false),
            ("docs/*.md", "docs/a.txt", false),
            ("**/*.md", "a/b/c.md", true),
            ("**/*.md", "c.md", true),
            ("src/**/mod.rs", "src/mod.rs", true),
            ("src/**/mod.rs", "src/a/b/mod.rs", true),
            ("pons.toml", "pons.toml", true),
            ("pons.toml", "pons.toml.bak", false),
            (".github/**", ".github/workflows/ci.yml", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("*", "anything/at/all", true),
        ];
        for (glob, path, want) in cases {
            assert_eq!(glob_matches(glob, path), want, "{glob} vs {path}");
        }
    }

    #[test]
    fn overlaps() {
        let auth = LaneScope::new(&s(&["src/auth/**"]), true).unwrap();
        let docs = LaneScope::new(&s(&["docs/*.md"]), true).unwrap();
        let src = LaneScope::new(&s(&["src/*.rs"]), true).unwrap();
        let token = LaneScope::new(&s(&["src/auth/token.rs"]), true).unwrap();
        assert!(auth.overlap(&docs).is_none());
        assert!(auth.overlap(&src).is_some(), "conservative");
        assert!(auth.overlap(&token).is_some());
        assert!(token.overlap(&auth).is_some());
        let all = LaneScope::new(&s(&["**/*.md"]), true).unwrap();
        assert!(all.overlap(&auth).is_some());
    }
}
