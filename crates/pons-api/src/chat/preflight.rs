//! Read-only observations for the device handling a conversation request.
//! The caller has already authorized the registered checkout. Never run a
//! tool, contact a provider, read state contents, or infer a grant here.
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read};
use std::path::Path;

fn visibility(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "denied",
        io::ErrorKind::NotFound => "not_found",
        _ => "unknown",
    }
}

/// Read only small regular Git metadata files below this checkout. Worktree
/// pointers, links, oversized files and unsupported ref formats stay unknown.
fn git_text(root: &Path, relative: &str, limit: u64) -> io::Result<String> {
    let mut path = root.join(".git");
    for part in relative.split('/') {
        if !fs::symlink_metadata(&path)?.is_dir()
            || part.is_empty()
            || matches!(part, "." | "..")
            || !pons_platform::paths::usable_name(part)
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        path.push(part);
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

/// A ref observation only. It does not establish a clean tree, a reviewed
/// revision, a provider's deployed version, or the existence of its object.
fn revision(root: &Path) -> io::Result<String> {
    let head = git_text(root, "HEAD", 1024)?;
    let value = if let Some(name) = head.trim().strip_prefix("ref: ") {
        if !name.starts_with("refs/heads/") || name.split('/').count() > 16 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match git_text(root, name, 128) {
            Ok(value) => value,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let packed = git_text(root, "packed-refs", 256 * 1024)?;
                let mut hits = packed.lines().filter_map(|line| {
                    let (hash, reference) = line.split_once(' ')?;
                    (reference == name).then_some(hash)
                });
                let hash = hits.next().ok_or(io::ErrorKind::NotFound)?;
                if hits.next().is_some() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                hash.to_owned()
            }
            Err(e) => return Err(e),
        }
    } else {
        head
    };
    let hash = value.trim();
    if !matches!(hash.len(), 40 | 64)
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
        || hash.bytes().all(|c| c == b'0')
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(hash.to_ascii_lowercase())
}

/// Unverified candidates must never route a write. Missing local files say
/// nothing about remote state, nested roots, resources, or permission to act.
pub fn inspect(repo: Option<&Path>) -> Value {
    let path = std::env::var_os("PATH").and_then(|paths| {
        std::env::join_paths(
            std::env::split_paths(&paths)
                .filter(|p| p.is_absolute())
                .take(64),
        )
        .ok()
    });
    let mut tools = json!({});
    for name in ["git", "pons", "terraform", "tofu"] {
        tools[name] = json!(
            if crate::cli_tools::which(name, path.as_deref()).is_some() {
                "found_on_path"
            } else {
                "unknown"
            }
        );
    }

    let mut report = json!({
        "scope": if repo.is_some() { "repository" } else { "standalone" },
        "tools": tools,
        "checkout": "not_requested",
        "revision": null,
        "revision_status": "unknown",
        "execution_identity": {"local": "pons_process", "provider": "unknown"},
        "target_reachability": "unknown",
        "permissions": {"resource_read": "unknown", "resource_write": "unknown"},
        "state": {"root_file": "unknown", "authority": "unknown"},
        "changes_allowed": false,
        "missing_capability": "authorized_repository",
    });
    let Some(root) = repo else { return report };
    report["missing_capability"] = json!("checkout_read");
    match fs::symlink_metadata(root).and_then(|meta| {
        if !meta.is_dir() || !root.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::read_dir(root)
    }) {
        Ok(_) => report["checkout"] = json!("readable"),
        Err(e) => {
            report["checkout"] = json!(visibility(&e));
            return report;
        }
    }
    report["execution_identity"]["owns_checkout"] = json!(pons_platform::fs::is_mine(root).ok());
    report["state"]["root_file"] =
        json!(match fs::symlink_metadata(root.join("terraform.tfstate")) {
            Ok(m) if m.is_file() => "local_candidate",
            Ok(_) => "unknown",
            Err(e) => visibility(&e),
        });
    match revision(root) {
        Ok(hash) => {
            report["revision"] = json!(hash);
            report["revision_status"] = json!("observed_git_head");
            report["missing_capability"] = json!("verified_target_read");
        }
        Err(e) => {
            report["revision_status"] = json!(visibility(&e));
            report["missing_capability"] = json!("checkout_revision");
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_and_packed_heads_are_observations_only() {
        let tmp = tempfile::tempdir().unwrap();
        let git = tmp.path().join(".git");
        fs::create_dir(&git).unwrap();
        let hash = "a".repeat(40);
        fs::write(git.join("HEAD"), &hash).unwrap();
        let first = inspect(Some(tmp.path()));
        assert_eq!(first["revision"], hash);
        assert_eq!(first["changes_allowed"], false);
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("packed-refs"), format!("{hash} refs/heads/main\n")).unwrap();
        assert_eq!(inspect(Some(tmp.path()))["revision"], hash);
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        let newer = "f".repeat(64);
        fs::write(git.join("refs/heads/main"), &newer).unwrap();
        assert_eq!(inspect(Some(tmp.path()))["revision"], newer);
    }

    #[test]
    fn local_state_and_identical_code_do_not_establish_authority() {
        for serial in [5, 87] {
            let tmp = tempfile::tempdir().unwrap();
            fs::create_dir(tmp.path().join(".git")).unwrap();
            fs::write(tmp.path().join(".git/HEAD"), "f".repeat(40)).unwrap();
            let state =
                json!({"lineage": "private-marker", "serial": serial, "outputs": "never-return"});
            fs::write(tmp.path().join("terraform.tfstate"), state.to_string()).unwrap();
            let report = inspect(Some(tmp.path()));
            assert_eq!(report["state"]["root_file"], "local_candidate");
            assert_eq!(report["state"]["authority"], "unknown");
            assert_eq!(report["permissions"]["resource_read"], "unknown");
            assert_eq!(report["changes_allowed"], false);
            for private in [
                "private-marker",
                "never-return",
                "serial",
                tmp.path().to_str().unwrap(),
            ] {
                assert!(!report.to_string().contains(private));
            }
        }
    }

    #[test]
    fn no_scope_missing_or_hostile_metadata_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(inspect(None)["checkout"], "not_requested");
        assert_eq!(
            inspect(Some(&tmp.path().join("absent")))["checkout"],
            "not_found"
        );
        assert_eq!(
            visibility(&io::ErrorKind::PermissionDenied.into()),
            "denied"
        );
        fs::create_dir(tmp.path().join(".git")).unwrap();
        for bad in [
            "ref: refs/heads/../../../outside",
            "private-marker",
            &"a".repeat(4096),
        ] {
            fs::write(tmp.path().join(".git/HEAD"), bad).unwrap();
            let report = inspect(Some(tmp.path()));
            assert_eq!(report["revision"], Value::Null);
            assert_eq!(report["changes_allowed"], false);
            assert!(!report.to_string().contains("private-marker"));
        }
    }
}
