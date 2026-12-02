//! Change sets: lanes in several repos that are reviewed and landed
//! together, kept in `~/.pons/sets.toml` (or `$PONS_HOME/sets.toml`), next to
//! the repo registry, because a set spans repos.
//!
//! This module only stores sets. Creating their lanes, the combined review
//! and the all-or-nothing landing live in `pons-api` (`sets.rs`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::registry::{RegistryError, pons_home};

/// Where a set is in its life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetStatus {
    /// Being worked on.
    #[default]
    Open,
    /// Every member landed in one `pons set land`.
    Landed,
}

/// One lane of a set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMember {
    /// Absolute path of the repo root.
    pub repo: String,
    /// The repo's registered name.
    pub repo_name: String,
    pub lane: String,
    /// After landing: the change that landed and its trunk commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_id: Option<String>,
    /// PR mode: the landing's pull request, once opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSet {
    /// Stable id, `set-<8 hex>`. Recorded on every landing as `Pons-Set`.
    pub id: String,
    /// Short name; new sets use it as the lane name in every repo.
    pub name: String,
    pub intent: String,
    #[serde(default)]
    pub status: SetStatus,
    /// Unix seconds.
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_at: Option<i64>,
    #[serde(default)]
    pub members: Vec<SetMember>,
}

impl ChangeSet {
    pub fn member(&self, repo: &Path) -> Option<&SetMember> {
        let repo = repo.to_string_lossy();
        self.members.iter().find(|m| m.repo == repo)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SetsFile {
    #[serde(default, rename = "set")]
    sets: Vec<ChangeSet>,
}

fn sets_path() -> PathBuf {
    pons_home().join("sets.toml")
}

fn read() -> Result<SetsFile, RegistryError> {
    let path = sets_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| RegistryError::Parse {
            path: path.display().to_string(),
            message: e.to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SetsFile::default()),
        Err(source) => Err(RegistryError::Io {
            context: format!("reading {}", path.display()),
            source,
        }),
    }
}

fn write(file: &SetsFile) -> Result<(), RegistryError> {
    let path = sets_path();
    let io = |context: String| move |source| RegistryError::Io { context, source };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(format!("creating {}", dir.display())))?;
    }
    let text = toml::to_string(file).expect("sets serialize");
    // Write then rename, so a concurrent reader never sees half a file.
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(io(format!("writing {}", tmp.display())))?;
    std::fs::rename(&tmp, &path).map_err(io(format!("writing {}", path.display())))
}

/// Every set, newest first.
pub fn list() -> Result<Vec<ChangeSet>, RegistryError> {
    let mut sets = read()?.sets;
    sets.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    Ok(sets)
}

/// Find a set by id (or a unique id prefix of at least 4 characters after
/// `set-`) or by name. A name shared by several sets picks the open one, if
/// exactly one is open.
pub fn find(reference: &str) -> Result<ChangeSet, String> {
    let sets = list().map_err(|e| e.to_string())?;
    resolve(&sets, reference).cloned()
}

fn resolve<'a>(sets: &'a [ChangeSet], reference: &str) -> Result<&'a ChangeSet, String> {
    let reference = reference.trim();
    if let Some(set) = sets.iter().find(|s| s.id == reference) {
        return Ok(set);
    }
    let by_name: Vec<&ChangeSet> = sets.iter().filter(|s| s.name == reference).collect();
    match by_name.as_slice() {
        [one] => return Ok(one),
        [] => {}
        many => {
            let open: Vec<&&ChangeSet> = many
                .iter()
                .filter(|s| s.status == SetStatus::Open)
                .collect();
            if let [one] = open.as_slice() {
                return Ok(one);
            }
            return Err(format!(
                "{} sets are named {reference:?} ({}); use the id",
                many.len(),
                many.iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if reference.len() >= 8 && reference.starts_with("set-") {
        let by_prefix: Vec<&ChangeSet> = sets
            .iter()
            .filter(|s| s.id.starts_with(reference))
            .collect();
        if let [one] = by_prefix.as_slice() {
            return Ok(one);
        }
    }
    Err(format!(
        "no change set {reference:?}; `pons set list` shows them"
    ))
}

/// Store a new set. Fails if an open set already has this name.
pub fn create(set: ChangeSet) -> Result<ChangeSet, String> {
    let mut file = read().map_err(|e| e.to_string())?;
    if file
        .sets
        .iter()
        .any(|s| s.name == set.name && s.status == SetStatus::Open)
    {
        return Err(format!(
            "an open change set is already named {:?}; pick another name or land/remove it first",
            set.name
        ));
    }
    file.sets.push(set.clone());
    write(&file).map_err(|e| e.to_string())?;
    Ok(set)
}

/// Change a stored set in place (re-read under the same rename-based write,
/// so edits from other processes in between aren't lost).
pub fn update(id: &str, edit: impl FnOnce(&mut ChangeSet)) -> Result<ChangeSet, String> {
    let mut file = read().map_err(|e| e.to_string())?;
    let set = file
        .sets
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or_else(|| format!("change set {id} disappeared"))?;
    edit(set);
    let out = set.clone();
    write(&file).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Forget a set. Its lanes are untouched. Returns whether it existed.
pub fn remove(id: &str) -> Result<bool, String> {
    let mut file = read().map_err(|e| e.to_string())?;
    let before = file.sets.len();
    file.sets.retain(|s| s.id != id);
    let removed = file.sets.len() != before;
    if removed {
        write(&file).map_err(|e| e.to_string())?;
    }
    Ok(removed)
}

/// The set a lane belongs to, among open sets.
pub fn set_of_lane(repo: &Path, lane: &str) -> Option<ChangeSet> {
    let repo = repo.to_string_lossy();
    list().ok()?.into_iter().find(|s| {
        s.status == SetStatus::Open && s.members.iter().any(|m| m.repo == repo && m.lane == lane)
    })
}

/// A fresh set id: `set-` and 8 hex digits.
pub fn new_id() -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut h);
    std::process::id().hash(&mut h);
    // Distinct ids for sets made in the same nanosecond by one process.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    COUNTER
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .hash(&mut h);
    format!("set-{:08x}", h.finish() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(id: &str, name: &str, status: SetStatus) -> ChangeSet {
        ChangeSet {
            id: id.into(),
            name: name.into(),
            intent: "x".into(),
            status,
            created_at: 0,
            landed_at: None,
            members: Vec::new(),
        }
    }

    #[test]
    fn resolves_by_id_name_and_prefix() {
        let sets = vec![
            set("set-aaaa1111", "auth", SetStatus::Landed),
            set("set-bbbb2222", "auth", SetStatus::Open),
            set("set-cccc3333", "docs", SetStatus::Open),
        ];
        assert_eq!(resolve(&sets, "set-aaaa1111").unwrap().id, "set-aaaa1111");
        // The open one wins among sets sharing a name.
        assert_eq!(resolve(&sets, "auth").unwrap().id, "set-bbbb2222");
        assert_eq!(resolve(&sets, "docs").unwrap().id, "set-cccc3333");
        assert_eq!(resolve(&sets, "set-cccc").unwrap().id, "set-cccc3333");
        assert!(resolve(&sets, "nope").is_err());
        let both_landed = vec![
            set("set-aaaa1111", "auth", SetStatus::Landed),
            set("set-bbbb2222", "auth", SetStatus::Landed),
        ];
        assert!(
            resolve(&both_landed, "auth")
                .unwrap_err()
                .contains("use the id")
        );
    }

    #[test]
    fn ids_are_distinct() {
        let a = new_id();
        let b = new_id();
        assert_ne!(a, b);
        assert!(a.starts_with("set-") && a.len() == 12, "{a}");
    }

    #[test]
    fn round_trips_through_toml() {
        let mut s = set("set-aaaa1111", "auth", SetStatus::Open);
        s.members.push(SetMember {
            repo: "/r/a".into(),
            repo_name: "a".into(),
            lane: "auth".into(),
            change_id: None,
            commit_id: Some("abc".into()),
            pr_url: None,
        });
        let file = SetsFile { sets: vec![s] };
        let text = toml::to_string(&file).unwrap();
        let back: SetsFile = toml::from_str(&text).unwrap();
        assert_eq!(back.sets, file.sets);
    }
}
