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

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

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
        }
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
    }
}
