//! Per-repo configuration, stored at `.pons/config.toml`.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Which side owns trunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    /// A git remote (e.g. GitHub) is the source of truth. Pons mirrors it and
    /// exports landed changes as ordinary git commits.
    #[default]
    Git,
    /// Pons is the source of truth; git remotes are downstream mirrors.
    Local,
}

/// How a landing reaches the remote under git authority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LandVia {
    /// Landing pushes trunk to the remote directly.
    #[default]
    Push,
    /// Landing stays local; `pons publish` sends each landing through a
    /// pull request with a squash merge (for protected branches).
    Pr,
}

impl LandVia {
    pub fn as_str(self) -> &'static str {
        match self {
            LandVia::Push => "push",
            LandVia::Pr => "pr",
        }
    }
}

impl std::str::FromStr for LandVia {
    type Err = crate::ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "push" => Ok(LandVia::Push),
            "pr" => Ok(LandVia::Pr),
            other => Err(crate::ParseError(format!(
                "land_via must be \"push\" or \"pr\", not {other:?}"
            ))),
        }
    }
}

fn is_push(v: &LandVia) -> bool {
    *v == LandVia::Push
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfig {
    /// Config format version.
    pub version: u32,
    pub authority: Authority,
    /// The bookmark (git branch) that lanes start from and land onto.
    pub trunk: String,
    /// Where lane working copies live. Defaults to `~/.pons/lanes/<repo id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes_dir: Option<String>,
    /// Stable random id for this repo, used for default paths.
    pub repo_id: String,
    /// The git remote trunk syncs with. Defaults to `origin` when it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Create lanes as copy-on-write clones of the main checkout where the
    /// filesystem supports it (APFS, btrfs, XFS). `PONS_COW=off` overrides.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub lane_clone: bool,
    /// Top-level folders of the main checkout not to clone into new lanes
    /// (e.g. a huge `target`). Everything else, ignored build output
    /// included, is cloned copy-on-write so lanes start warm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_clone_skip: Vec<String>,
    /// Delete a lane's build output (see `lane_clean`) automatically once
    /// it's finished: landed with nothing unlanded left and no agent running
    /// or queued. `pons lane clean` works either way.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub lane_clean_auto: bool,
    /// What counts as build output in finished lanes, as `<folder>/<entry>`
    /// rules (see [`DEFAULT_LANE_CLEAN`]): only entries the tool creates
    /// inside a build folder, never the folder. Only git-ignored entries
    /// holding no tracked files are deleted. Unset: the default; empty:
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_clean: Option<Vec<String>>,
    /// Share Cargo build output between lanes (the build cache): finished
    /// lanes leave theirs as a seed for new lanes and checks, and agent
    /// runs, checks and previews use sccache when it's installed. Off
    /// unless the owner turns it on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub build_cache: bool,
    /// The most each part of the build cache (the seed, sccache's folder)
    /// may hold, in GB. Unset: [`DEFAULT_BUILD_CACHE_GB`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cache_max_gb: Option<u64>,
    /// Under git authority: push trunk on every land (`push`), or land
    /// locally and publish through pull requests (`pr`, see `pons publish`).
    #[serde(default, skip_serializing_if = "is_push")]
    pub land_via: LandVia,
    /// Close a lane's linked issue when the lane lands (push mode; in PR
    /// mode the pull request's `Closes #N` closes it on merge).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub close_issues_on_land: bool,
    /// The git account (`~/.pons/accounts.toml`) this repo pushes, fetches,
    /// publishes and commits as. Unset: the default account, if any.
    /// `"system"`: the global git and gh setup, ignoring the default.
    /// Lives here (not in the registry) because `.pons/` is per checkout and
    /// never committed, and the engine already reads this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The repo's deploy step (#129): a shell command a queued exit runs in
    /// the main checkout after it finishes and pushes trunk. Unset: exits
    /// skip deploying. Only a person sets it (a host setting, never an
    /// agent), and it lives here because `.pons/` is never committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Parse {
        path: String,
        source: toml::de::Error,
    },
    #[error("serializing config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// A lane's private folder: git-ignored, never cleaned, and archived to
/// `~/.pons/private/<repo id>/` when the lane is removed. Agents keep
/// reports and notes there instead of `target/`.
pub const LANE_PRIVATE_DIR: &str = ".pons-private";

/// Build output deleted from finished lanes unless the repo sets its own
/// list (`pons lane-cleanup --paths`). Each entry is `<folder>/<entry>`:
/// the folder name matches at any depth, and only the entries the tool
/// itself creates inside it go, never the folder, so anything else kept
/// there (notes, reports) stays. `*` and `?` match within a name; a final
/// `[file]` keeps only folders containing `file`.
pub const DEFAULT_LANE_CLEAN: &[&str] = &[
    // Cargo: profiles, per-target profiles, incremental, docs, scratch.
    "target/debug",
    "target/release",
    "target/*-*/debug",
    "target/*-*/release",
    "target/*/incremental",
    "target/doc",
    "target/tmp",
    "target/package",
    "target/.rustc_info.json",
    "target/.future-incompat-report.json",
    "target/CACHEDIR.TAG",
    // npm, pnpm, yarn: installed packages and the managers' own files.
    "node_modules/*[package.json]",
    "node_modules/@*",
    "node_modules/.bin",
    "node_modules/.pnpm",
    "node_modules/.cache",
    "node_modules/.vite",
    "node_modules/.package-lock.json",
    "node_modules/.modules.yaml",
    "node_modules/.yarn-state.yml",
    "node_modules/.yarn-integrity",
    // Next.js.
    ".next/cache",
    ".next/server",
    ".next/static",
    ".next/standalone",
    ".next/types",
    ".next/trace",
    ".next/BUILD_ID",
    ".next/*-manifest.json",
    ".next/package.json",
    // SvelteKit.
    ".svelte-kit/generated",
    ".svelte-kit/output",
    ".svelte-kit/types",
    ".svelte-kit/ambient.d.ts",
    ".svelte-kit/non-ambient.d.ts",
    ".svelte-kit/tsconfig.json",
    // Turborepo.
    ".turbo/cache",
    ".turbo/cookies",
    ".turbo/daemon",
    // Python.
    "__pycache__/*.pyc",
    ".pytest_cache/v",
    ".pytest_cache/CACHEDIR.TAG",
    ".pytest_cache/README.md",
    ".pytest_cache/.gitignore",
    ".mypy_cache/3.*",
    ".mypy_cache/missing_stubs",
    ".mypy_cache/CACHEDIR.TAG",
    ".mypy_cache/.gitignore",
    ".ruff_cache/0.*",
    ".ruff_cache/CACHEDIR.TAG",
    ".ruff_cache/.gitignore",
];

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The build cache's cap per part when the repo hasn't set one, in GB.
pub const DEFAULT_BUILD_CACHE_GB: u64 = 20;

impl RepoConfig {
    pub fn new(repo_id: String, trunk: String) -> Self {
        Self {
            version: 1,
            authority: Authority::default(),
            trunk,
            lanes_dir: None,
            repo_id,
            remote: None,
            lane_clone: true,
            lane_clone_skip: Vec::new(),
            lane_clean_auto: true,
            lane_clean: None,
            build_cache: false,
            build_cache_max_gb: None,
            land_via: LandVia::Push,
            close_issues_on_land: true,
            account: None,
            deploy: None,
        }
    }

    /// The build output list in effect (the repo's, else the default).
    pub fn lane_clean_paths(&self) -> Vec<String> {
        match &self.lane_clean {
            Some(list) => list.clone(),
            None => DEFAULT_LANE_CLEAN.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// The build cache's cap per part, in bytes.
    pub fn build_cache_max_bytes(&self) -> u64 {
        self.build_cache_max_gb
            .unwrap_or(DEFAULT_BUILD_CACHE_GB)
            .saturating_mul(1_000_000_000)
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.display().to_string(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.display().to_string(),
            source,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let text = toml::to_string_pretty(self)?;
        std::fs::write(path, text).map_err(|source| ConfigError::Io {
            path: path.display().to_string(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let config = RepoConfig::new("abc123".into(), "main".into());
        config.save(&path).unwrap();
        assert_eq!(RepoConfig::load(&path).unwrap(), config);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("authority = \"git\""), "{text}");
        assert!(
            !text.contains("land_via"),
            "the default is left out: {text}"
        );

        let mut pr = config.clone();
        pr.land_via = LandVia::Pr;
        pr.save(&path).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("land_via = \"pr\"")
        );
        assert_eq!(RepoConfig::load(&path).unwrap(), pr);
    }

    #[test]
    fn lane_clean_defaults_until_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut config = RepoConfig::new("abc123".into(), "main".into());
        assert!(config.lane_clean_auto);
        assert!(
            config
                .lane_clean_paths()
                .contains(&"target/debug".to_owned())
        );
        config.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("lane_clean"),
            "defaults are left out: {text}"
        );
        config.lane_clean = Some(Vec::new());
        config.lane_clean_auto = false;
        config.save(&path).unwrap();
        let loaded = RepoConfig::load(&path).unwrap();
        assert!(loaded.lane_clean_paths().is_empty());
        assert!(!loaded.lane_clean_auto);
    }
}
