//! Project configuration: `pons.toml` at the repo root, tracked in git.
//!
//! Unlike `.pons/config.toml` (local to one machine), this file is part of
//! the repo, so everyone working on it (people and agents) shares the same
//! checks. When gating landings, Pons reads it from trunk, not from the lane
//! being landed, so a lane can't loosen the checks it's judged by.
//!
//! ```toml
//! [land]
//! require_checks = true
//!
//! [[check]]
//! name = "tests"
//! run = "cargo test"
//!
//! [[check]]
//! name = "tester"
//! agent = "claude"        # or "codex", or agent_command = ["my-agent", "{prompt}"]
//! prompt = "Focus on edge cases in the parser."
//! timeout_secs = 900
//!
//! [protect]
//! paths = ["pons.toml", ".github/**"]   # landing needs `pons approve` by a human
//! [secrets]
//! allow = ["tests/fixtures/**"]   # never flag secrets added under these paths
//! needs = ["STRIPE_KEY"]          # brokered secrets the checks get injected
//! [merge]
//! union = ["CHANGELOG.md", "docs/decisions/**"]   # add-only files: keep both sides
//! [fix]                   # optional: defaults for `pons test --fix`
//! agent = "claude"
//! max_attempts = 1
//! [preview]               # optional: `pons preview start` (lane dev servers)
//! run = "npm run dev -- --port $PORT"
//! port_env = "PORT"       # default
//! ready_path = "/"        # wait for HTTP 2xx/3xx here (default: port open)
//! timeout_secs = 60
//! env = { NODE_ENV = "development" }
//! ```

use serde::{Deserialize, Serialize};

pub const PROJECT_FILE: &str = "pons.toml";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(default)]
    pub land: LandPolicy,
    #[serde(default, rename = "check")]
    pub checks: Vec<CheckSpec>,
    /// Paths whose changes need a human's approval before landing.
    #[serde(default)]
    pub protect: ProtectPolicy,
    #[serde(default)]
    pub secrets: SecretsPolicy,
    /// Auto-fix lanes: the agent `pons test --fix` starts on failing checks.
    #[serde(default)]
    pub fix: FixPolicy,
    /// Lane previews: the dev server `pons preview start` runs in a lane.
    #[serde(default)]
    pub preview: PreviewPolicy,
    /// How landing merges files that conflict (#197).
    #[serde(default)]
    pub merge: MergePolicy,
}

/// `[merge]`: how a lane's change is merged onto trunk when both changed
/// the same lines (#197).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergePolicy {
    /// Add-only files (path globs, see [`crate::scope`]): changelogs,
    /// decision logs, index lists. When both sides add lines at the same
    /// spot, keep both (trunk's first, then the lane's) instead of
    /// conflicting, like git's `merge=union`. `.gitattributes` entries with
    /// `merge=union` count too (see [`gitattributes_union`]).
    #[serde(default)]
    pub union: Vec<String>,
}

impl MergePolicy {
    /// The normalized union globs, plus any from `.gitattributes` text.
    pub fn union_globs(&self, gitattributes: Option<&str>) -> Vec<String> {
        let mut globs: Vec<String> = self
            .union
            .iter()
            .filter_map(|g| crate::scope::normalize_glob(g).ok())
            .collect();
        if let Some(text) = gitattributes {
            for glob in gitattributes_union(text) {
                if !globs.contains(&glob) {
                    globs.push(glob);
                }
            }
        }
        globs
    }
}

/// The patterns in a `.gitattributes` file that set `merge=union`, as
/// normalized globs. A pattern without a `/` matches the name in any
/// folder (`CHANGELOG.md` becomes `**/CHANGELOG.md`); one with a `/` is
/// relative to the root. Later lines that unset the attribute (`-merge`,
/// `!merge`, another `merge=` value) remove an identical pattern again.
pub fn gitattributes_union(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(pattern) = parts.next() else {
            continue;
        };
        // Quoted patterns and macros are rare here; leave them to git.
        if pattern.starts_with('"') || pattern.starts_with('[') {
            continue;
        }
        let mut union = None;
        for attr in parts {
            if attr == "merge=union" {
                union = Some(true);
            } else if attr == "-merge" || attr == "!merge" || attr.starts_with("merge=") {
                union = Some(false);
            }
        }
        let Some(union) = union else {
            continue;
        };
        let glob = if pattern.trim_end_matches('/').contains('/') {
            pattern.to_owned()
        } else {
            format!("**/{pattern}")
        };
        let Ok(glob) = crate::scope::normalize_glob(&glob) else {
            continue;
        };
        out.retain(|g| *g != glob);
        if union {
            out.push(glob);
        }
    }
    out
}

/// `[preview]`: how to run a lane's dev server (`pons preview start`). Read
/// from the lane's own `pons.toml`, since the preview runs the lane's code
/// anyway and a lane may be trying a new preview setup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewPolicy {
    /// Shell command (`sh -c`), run in the lane directory with the port in
    /// `$PORT` (or `port_env`). Unset: detected from package.json.
    #[serde(default)]
    pub run: Option<String>,
    /// The environment variable that carries the port (default `PORT`).
    #[serde(default)]
    pub port_env: Option<String>,
    /// HTTP path that must answer 2xx/3xx before the preview counts as
    /// ready. Unset: ready once the port accepts connections.
    #[serde(default)]
    pub ready_path: Option<String>,
    /// Seconds to wait for readiness (default 60).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Extra environment variables.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

/// `[protect]`: paths (globs, see [`crate::scope`]) that a change can only
/// land through after a human runs `pons approve`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtectPolicy {
    #[serde(default)]
    pub paths: Vec<String>,
}

impl ProtectPolicy {
    /// Which of `files` match a protected glob.
    pub fn protected<'a>(&self, files: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let globs: Vec<String> = self
            .paths
            .iter()
            .filter_map(|g| crate::scope::normalize_glob(g).ok())
            .collect();
        files
            .into_iter()
            .filter(|f| globs.iter().any(|g| crate::scope::glob_matches(g, f)))
            .map(str::to_owned)
            .collect()
    }
}

/// `[secrets]`: the secret scan that runs before landing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsPolicy {
    /// Path globs (`*`, `**`, `?`) whose added lines are never flagged,
    /// e.g. test fixtures with fake keys.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Secrets broker: names of secrets (see `pons secret`) this project's
    /// processes need. Command checks get these injected; agents still
    /// need a grant, and are told which needed names they lack.
    #[serde(default)]
    pub needs: Vec<String>,
}

/// `[fix]`: defaults for auto-fix runs (`pons test --fix`, `pons land --test --fix`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixPolicy {
    /// "claude" (default) or "codex".
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// How many auto-fix runs one change may get (default 1).
    #[serde(default)]
    pub max_attempts: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandPolicy {
    /// Refuse to land a change unless every check passed on exactly that
    /// change, based on the current trunk tip.
    #[serde(default)]
    pub require_checks: bool,
}

/// One check: either a shell command or a testing agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    pub name: String,
    /// Shell command, run with `sh -c` in a throwaway checkout of the change.
    /// Passes when it exits 0.
    #[serde(default)]
    pub run: Option<String>,
    /// Testing agent preset: "claude" or "codex".
    #[serde(default)]
    pub agent: Option<String>,
    /// Custom agent command; `{prompt}` is replaced by the testing prompt.
    #[serde(default)]
    pub agent_command: Option<Vec<String>>,
    /// Extra instructions for a testing agent.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Seconds before the check is stopped and counted as an error.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ProjectConfigError(pub String);

impl CheckSpec {
    pub fn kind(&self) -> &'static str {
        if self.run.is_some() {
            "command"
        } else {
            "agent"
        }
    }

    /// Default timeout: 10 minutes for commands, 20 for agents.
    pub fn timeout(&self) -> std::time::Duration {
        let default = if self.run.is_some() { 600 } else { 1200 };
        std::time::Duration::from_secs(self.timeout_secs.unwrap_or(default))
    }

    /// The agent command line with `{prompt}` still in it.
    pub fn agent_argv(&self) -> Option<Vec<String>> {
        if let Some(argv) = &self.agent_command {
            return Some(argv.clone());
        }
        let argv: &[&str] = match self.agent.as_deref()? {
            // Testing agents run in a throwaway checkout, so they're allowed
            // to edit files and run commands without asking.
            "claude" => &[
                "claude",
                "-p",
                "{prompt}",
                "--permission-mode",
                "bypassPermissions",
            ],
            "codex" => &[
                "codex",
                "exec",
                "--ephemeral",
                "--sandbox",
                "workspace-write",
                "{prompt}",
            ],
            _ => return None,
        };
        Some(argv.iter().map(|s| (*s).to_owned()).collect())
    }
}

impl ProjectConfig {
    pub fn parse(text: &str) -> Result<Self, ProjectConfigError> {
        let config: ProjectConfig = toml::from_str(text)
            .map_err(|e| ProjectConfigError(format!("invalid {PROJECT_FILE}: {e}")))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ProjectConfigError> {
        for path in &self.protect.paths {
            crate::scope::normalize_glob(path)
                .map_err(|e| ProjectConfigError(format!("{PROJECT_FILE}: [protect] {e}")))?;
        }
        for path in &self.merge.union {
            crate::scope::normalize_glob(path)
                .map_err(|e| ProjectConfigError(format!("{PROJECT_FILE}: [merge] union: {e}")))?;
        }
        let mut seen = std::collections::HashSet::new();
        for check in &self.checks {
            if check.name.trim().is_empty() {
                return Err(ProjectConfigError(format!(
                    "{PROJECT_FILE}: a check has an empty name"
                )));
            }
            if !seen.insert(check.name.as_str()) {
                return Err(ProjectConfigError(format!(
                    "{PROJECT_FILE}: two checks are named {:?}",
                    check.name
                )));
            }
            let kinds = [
                check.run.is_some(),
                check.agent.is_some() || check.agent_command.is_some(),
            ];
            match kinds {
                [true, false] => {}
                [false, true] => {
                    if check.agent_argv().is_none() {
                        return Err(ProjectConfigError(format!(
                            "{PROJECT_FILE}: check {:?} has unknown agent {:?} (use \"claude\", \"codex\" or agent_command)",
                            check.name,
                            check.agent.as_deref().unwrap_or("")
                        )));
                    }
                    if let Some(argv) = &check.agent_command
                        && !argv.iter().any(|a| a.contains("{prompt}"))
                    {
                        return Err(ProjectConfigError(format!(
                            "{PROJECT_FILE}: check {:?}: agent_command must contain {{prompt}}",
                            check.name
                        )));
                    }
                }
                _ => {
                    return Err(ProjectConfigError(format!(
                        "{PROJECT_FILE}: check {:?} needs exactly one of `run` or `agent`/`agent_command`",
                        check.name
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_and_agents() {
        let config = ProjectConfig::parse(
            r#"
            [land]
            require_checks = true

            [[check]]
            name = "tests"
            run = "cargo test"

            [[check]]
            name = "tester"
            agent = "claude"
            prompt = "edge cases"
            "#,
        )
        .unwrap();
        assert!(config.land.require_checks);
        assert_eq!(config.checks.len(), 2);
        assert_eq!(config.checks[0].kind(), "command");
        assert_eq!(config.checks[1].kind(), "agent");
        assert_eq!(config.checks[1].agent_argv().unwrap()[0], "claude");
        let mut check = config.checks[1].clone();
        check.agent = Some("codex".into());
        assert_eq!(
            &check.agent_argv().unwrap()[..3],
            ["codex", "exec", "--ephemeral"]
        );
        assert_eq!(config.fix, FixPolicy::default());
        let fix = ProjectConfig::parse("[fix]\nagent = \"codex\"\nmax_attempts = 2\n").unwrap();
        assert_eq!(fix.fix.agent.as_deref(), Some("codex"));
        assert_eq!(fix.fix.max_attempts, Some(2));
    }

    #[test]
    fn protected_paths() {
        let config = ProjectConfig::parse(
            "[protect]\npaths = [\"pons.toml\", \".github/**\", \"migrations/\"]\n",
        )
        .unwrap();
        assert_eq!(
            config.protect.protected([
                "pons.toml",
                "src/a.rs",
                ".github/ci.yml",
                "migrations/1.sql"
            ]),
            vec!["pons.toml", ".github/ci.yml", "migrations/1.sql"]
        );
        assert!(ProjectConfig::parse("[protect]\npaths = [\"../x\"]").is_err());
    }

    #[test]
    fn union_merge_globs() {
        let config =
            ProjectConfig::parse("[merge]\nunion = [\"CHANGELOG.md\", \"docs/log/\"]\n").unwrap();
        let attrs = "# comment\n\
                     *.md text\n\
                     whatsnew.ts merge=union\n\
                     /apps/index.ts merge=union\n\
                     docs/x.md merge=union\n\
                     docs/x.md -merge\n";
        assert_eq!(
            config.merge.union_globs(Some(attrs)),
            vec![
                "CHANGELOG.md",
                "docs/log/**",
                "**/whatsnew.ts",
                "apps/index.ts"
            ]
        );
        assert!(crate::scope::glob_matches("**/whatsnew.ts", "whatsnew.ts"));
        assert!(crate::scope::glob_matches(
            "**/whatsnew.ts",
            "a/b/whatsnew.ts"
        ));
        assert!(ProjectConfig::parse("[merge]\nunion = [\"../x\"]").is_err());
        assert!(ProjectConfig::parse("[merge]\nours = [\"x\"]").is_err());
    }

    #[test]
    fn empty_file_is_valid() {
        assert_eq!(ProjectConfig::parse("").unwrap(), ProjectConfig::default());
    }

    #[test]
    fn rejects_bad_checks() {
        for bad in [
            "[[check]]\nname = \"x\"",
            "[[check]]\nname = \"x\"\nrun = \"a\"\nagent = \"claude\"",
            "[[check]]\nname = \"x\"\nagent = \"gemini-cli-9000\"",
            "[[check]]\nname = \"x\"\nagent_command = [\"bot\"]",
            "[[check]]\nname = \"x\"\nrun = \"a\"\n[[check]]\nname = \"x\"\nrun = \"b\"",
            "[[check]]\nname = \"x\"\nrun = \"a\"\ntypo = 1",
        ] {
            assert!(ProjectConfig::parse(bad).is_err(), "should reject: {bad}");
        }
    }
}
