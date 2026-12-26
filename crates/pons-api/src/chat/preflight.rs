//! Read-only observations for the device handling a conversation request.
//! The caller has already authorized the registered checkout. Never run a
//! tool, contact a provider, read state contents, or infer a grant here.
mod candidates;
pub use candidates::Candidate;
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
pub(super) fn revision(root: &Path) -> io::Result<String> {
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
fn inspect(repo: Option<&Path>) -> Value {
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
        if !meta.is_dir()
            || !root.is_absolute()
            || pons_platform::paths::canonicalize(root)? != root
        {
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

// Keep selectors portable, bounded and outside hidden metadata trees.
// A denied or unreadable ancestor must not become "the state is absent".
fn module_dir(root: &Path, selector: Option<&str>) -> io::Result<std::path::PathBuf> {
    let mut current = root.to_owned();
    if let Some(relative) = selector {
        for part in relative.split('/') {
            current.push(part);
            if !fs::symlink_metadata(&current)?.is_dir()
                || pons_platform::paths::canonicalize(&current)? != current
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        fs::read_dir(&current)?;
    }
    Ok(current)
}

fn file_status(dir: &Path, name: &str, present: &'static str) -> &'static str {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(m) if m.is_file() => present,
        Ok(_) => "unknown",
        Err(e) => visibility(&e),
    }
}

fn valid_revision(hash: &str) -> bool {
    matches!(hash.len(), 40 | 64)
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && !hash.bytes().all(|b| b == b'0')
}

pub(super) fn reconcile(
    report: &mut Value,
    selector: Option<&str>,
    expected: Option<&str>,
    rows: Option<&[Candidate]>,
) -> Result<(), String> {
    // The module key identifies the relative selector only. Devices can
    // have different checkout paths. Destination identity is separate.
    let key =
        super::threads::fingerprint(&format!("pons-module-v1/{}", selector.unwrap_or_default()));
    if let Some(rows) = rows {
        if report["scope"] != "repository" {
            return Err("comparison requires a connected repository".into());
        }
        report["comparison"] = candidates::compare(rows, &key, expected)?;
    }
    report["module_key"] = json!(key);
    Ok(())
}

/// The caller's expected revision is a comparison, never proof of review.
/// Report module-local evidence even on a mismatched or held candidate.
pub(super) fn scoped(
    repo: Option<&Path>,
    selector: Option<&str>,
    expected: Option<&str>,
    held: Option<bool>,
) -> Result<Value, String> {
    if selector.is_some_and(|path| {
        path.len() > 512
            || path.split('/').count() > 16
            || path.split('/').any(|part| {
                part.is_empty()
                    || part.starts_with('.')
                    || part.ends_with('.')
                    || part.len() > 128
                    || !pons_platform::paths::usable_name(part)
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
    }) {
        return Err("invalid checkout-relative module directory".into());
    }
    if expected.is_some_and(|hash| !valid_revision(hash)) {
        return Err("expected a full Git revision".into());
    }
    let mut report = inspect(repo);
    report["held"] = json!(held);
    let comparison = match (expected, report["revision"].as_str()) {
        (None, _) => "not_requested",
        (Some(_), None) => "unknown",
        (Some(want), Some(actual)) if want.eq_ignore_ascii_case(actual) => "matches_head",
        _ => "mismatch",
    };
    report["revision_comparison"] = json!(comparison);
    report["state"]["scope"] = json!(if selector.is_some() {
        "module"
    } else {
        "checkout"
    });
    report["state"]["directory"] = json!("unknown");
    if let Some(root) = repo
        && report["checkout"] == "readable"
    {
        match module_dir(root, selector) {
            Err(e) => {
                report["state"]["directory"] = json!(visibility(&e));
                report["missing_capability"] = json!("module_read");
            }
            Ok(dir) => {
                let state = file_status(&dir, "terraform.tfstate", "local_candidate");
                let backup = file_status(&dir, "terraform.tfstate.backup", "present");
                let lock = file_status(&dir, ".terraform.tfstate.lock.info", "present");
                report["state"]["directory"] = json!("readable");
                report["state"]["root_file"] = json!(state);
                report["state"]["backup"] = json!(backup);
                report["state"]["lock_marker"] = json!(lock);
                if [state, backup, lock]
                    .iter()
                    .any(|v| matches!(*v, "denied" | "unknown"))
                {
                    report["missing_capability"] = json!("state_metadata_read");
                } else if lock == "present" {
                    report["missing_capability"] = json!("verify_state_lock");
                } else if state == "not_found" && backup == "present" {
                    report["missing_capability"] = json!("verify_state_recovery");
                }
            }
        }
    }
    if comparison == "mismatch" {
        report["missing_capability"] = json!("reviewed_revision");
    }
    match held {
        Some(true) => report["missing_capability"] = json!("owner_release"),
        None => report["missing_capability"] = json!("hold_visibility"),
        Some(false) => {}
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_and_packed_heads_are_observations_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        let git = root.join(".git");
        fs::create_dir(&git).unwrap();
        let hash = "a".repeat(40);
        fs::write(git.join("HEAD"), &hash).unwrap();
        let first = inspect(Some(&root));
        assert_eq!(first["revision"], hash);
        assert_eq!(first["changes_allowed"], false);
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("packed-refs"), format!("{hash} refs/heads/main\n")).unwrap();
        assert_eq!(inspect(Some(&root))["revision"], hash);
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        let newer = "f".repeat(64);
        fs::write(git.join("refs/heads/main"), &newer).unwrap();
        assert_eq!(inspect(Some(&root))["revision"], newer);
    }

    #[test]
    fn local_state_and_identical_code_do_not_establish_authority() {
        for serial in [5, 87] {
            let tmp = tempfile::tempdir().unwrap();
            let root = pons_platform::paths::canonicalize(tmp.path()).unwrap();
            fs::create_dir(root.join(".git")).unwrap();
            fs::write(root.join(".git/HEAD"), "f".repeat(40)).unwrap();
            let state =
                json!({"lineage": "private-marker", "serial": serial, "outputs": "never-return"});
            fs::write(root.join("terraform.tfstate"), state.to_string()).unwrap();
            let report = scoped(Some(&root), None, None, Some(false)).unwrap();
            assert_eq!(report["state"]["root_file"], "local_candidate");
            assert_eq!(report["state"]["authority"], "unknown");
            assert_eq!(report["permissions"]["resource_read"], "unknown");
            assert_eq!(report["changes_allowed"], false);
            for private in [
                "private-marker",
                "never-return",
                "serial",
                root.to_str().unwrap(),
            ] {
                assert!(!report.to_string().contains(private));
            }
        }
    }

    #[test]
    fn no_scope_missing_or_hostile_metadata_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        assert_eq!(inspect(None)["checkout"], "not_requested");
        assert_eq!(inspect(Some(&root.join("absent")))["checkout"], "not_found");
        assert_eq!(
            visibility(&io::ErrorKind::PermissionDenied.into()),
            "denied"
        );
        fs::create_dir(root.join(".git")).unwrap();
        for bad in [
            "ref: refs/heads/../../../outside",
            "private-marker",
            &"a".repeat(4096),
        ] {
            fs::write(root.join(".git/HEAD"), bad).unwrap();
            let report = scoped(Some(&root), None, None, Some(false)).unwrap();
            assert_eq!(report["revision"], Value::Null);
            assert_eq!(report["changes_allowed"], false);
            assert!(!report.to_string().contains("private-marker"));
        }
    }

    #[test]
    fn noncanonical_checkout_cannot_supply_evidence_even_with_matching_head() {
        let tmp = tempfile::tempdir().unwrap();
        let root = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        let path = root.join("nested").join("..");
        fs::create_dir(root.join("nested")).unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        let hash = "b".repeat(40);
        fs::write(root.join(".git/HEAD"), &hash).unwrap();
        fs::write(root.join("terraform.tfstate"), "private").unwrap();
        assert!(super::super::threads::has_checkout_marker(&root));
        assert!(!super::super::threads::has_checkout_marker(&path));
        let report = scoped(Some(&path), None, Some(&hash), Some(false)).unwrap();
        assert!(report["revision"].is_null());
        assert_eq!(report["revision_comparison"], "unknown");
        assert_eq!(report["state"]["root_file"], "unknown");
        assert_eq!(report["missing_capability"], "checkout_read");
    }

    #[test]
    fn nested_evidence_is_local_to_each_module_and_never_a_grant() {
        let tmp = tempfile::tempdir().unwrap();
        let root = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        let module = root.join("ops/blue");
        fs::create_dir_all(&module).unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        let hash = "a".repeat(40);
        fs::write(root.join(".git/HEAD"), &hash).unwrap();
        fs::write(root.join("terraform.tfstate"), "private-marker").unwrap();
        fs::write(module.join("terraform.tfstate.backup"), "private-backup").unwrap();
        let check = |revision: &str, held: Option<bool>| {
            scoped(Some(&root), Some("ops/blue"), Some(revision), held).unwrap()
        };
        let report = check(&hash.to_uppercase(), Some(false));
        assert_eq!(report["state"]["root_file"], "not_found");
        assert_eq!(report["state"]["backup"], "present");
        assert_eq!(report["revision_comparison"], "matches_head");
        assert_eq!(report["missing_capability"], "verify_state_recovery");
        assert_eq!(report["changes_allowed"], false);
        for marker in ["private", "blue", root.to_str().unwrap()] {
            assert!(!report.to_string().contains(marker));
        }
        fs::write(module.join(".terraform.tfstate.lock.info"), "private-lock").unwrap();
        assert_eq!(
            check(&hash, Some(false))["missing_capability"],
            "verify_state_lock"
        );
        let other = "b".repeat(40);
        assert_eq!(
            check(&other, Some(false))["missing_capability"],
            "reviewed_revision"
        );
        assert_eq!(
            check(&other, Some(true))["missing_capability"],
            "owner_release"
        );
        assert_eq!(check(&hash, None)["missing_capability"], "hold_visibility");
    }

    #[test]
    fn unsupported_selectors_and_inaccessible_modules_never_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let root = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        for path in [
            "",
            "/outside",
            "../private",
            "ops/../blue",
            "ops//blue",
            "ops/.terraform",
            "C:/ops",
            r"ops\blue",
            "x.",
        ] {
            assert!(scoped(Some(&root), Some(path), None, Some(false)).is_err());
        }
        assert!(scoped(Some(&root), None, Some("HEAD"), Some(false)).is_err());
        fs::write(root.join("terraform.tfstate"), "private-marker").unwrap();
        let missing = scoped(Some(&root), Some("missing"), None, Some(false)).unwrap();
        assert_eq!(missing["state"]["directory"], "not_found");
        assert_eq!(missing["state"]["root_file"], "unknown");
        assert_eq!(missing["missing_capability"], "module_read");
        fs::write(root.join("invalid"), "private-marker").unwrap();
        let invalid = scoped(Some(&root), Some("invalid"), None, Some(false)).unwrap();
        assert_eq!(invalid["state"]["directory"], "unknown");
        assert_eq!(invalid["changes_allowed"], false);
    }
}
