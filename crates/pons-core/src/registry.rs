//! The repo registry: every repo this machine's Pons knows about, in
//! `~/.pons/repos.toml` (or `$PONS_HOME/repos.toml`).
//!
//! `pons init` registers repos automatically. The client's sidebar, the
//! cross-project asset inventory and (later) cross-repo changes read it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoEntry {
    /// Absolute path of the repo root.
    pub path: String,
    /// Display name; defaults to the directory name.
    pub name: String,
    /// Unix seconds.
    pub added_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryFile {
    #[serde(default, rename = "repo")]
    repos: Vec<RepoEntry>,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("invalid {path}: {message}")]
    Parse { path: String, message: String },
}

/// Pons's per-user directory: `$PONS_HOME`, else `~/.pons`.
pub fn pons_home() -> PathBuf {
    if let Some(dir) = std::env::var_os("PONS_HOME") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".pons")
}

fn registry_path() -> PathBuf {
    pons_home().join("repos.toml")
}

fn read() -> Result<RegistryFile, RegistryError> {
    let path = registry_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| RegistryError::Parse {
            path: path.display().to_string(),
            message: e.to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RegistryFile::default()),
        Err(source) => Err(RegistryError::Io {
            context: format!("reading {}", path.display()),
            source,
        }),
    }
}

fn write(file: &RegistryFile) -> Result<(), RegistryError> {
    let path = registry_path();
    let io = |context: String| move |source| RegistryError::Io { context, source };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(format!("creating {}", dir.display())))?;
    }
    let text = toml::to_string(file).expect("registry serializes");
    // Write then rename, so a concurrent reader never sees half a file.
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(io(format!("writing {}", tmp.display())))?;
    std::fs::rename(&tmp, &path).map_err(io(format!("writing {}", path.display())))
}

/// Registered repos, sorted by name. Entries whose directory is gone are kept
/// (the drive may be unplugged) and can be removed explicitly.
pub fn list() -> Result<Vec<RepoEntry>, RegistryError> {
    let mut repos = read()?.repos;
    repos.sort_by_key(|r| r.name.to_lowercase());
    Ok(repos)
}

/// Register a repo root. Re-adding updates the name if one is given.
pub fn add(root: &Path, name: Option<&str>) -> Result<RepoEntry, RegistryError> {
    let mut file = read()?;
    let path = root.to_string_lossy().into_owned();
    let default_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    if let Some(existing) = file.repos.iter_mut().find(|r| r.path == path) {
        if let Some(name) = name {
            existing.name = name.to_owned();
        }
        let entry = existing.clone();
        write(&file)?;
        return Ok(entry);
    }
    let entry = RepoEntry {
        path,
        name: name.map(str::to_owned).unwrap_or(default_name),
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    };
    file.repos.push(entry.clone());
    write(&file)?;
    Ok(entry)
}

/// Forget a repo. Its files are untouched. Returns whether it was registered.
pub fn remove(root: &Path) -> Result<bool, RegistryError> {
    let mut file = read()?;
    let path = root.to_string_lossy();
    let before = file.repos.len();
    file.repos.retain(|r| r.path != path);
    let removed = file.repos.len() != before;
    if removed {
        write(&file)?;
    }
    Ok(removed)
}
