//! Lane scopes, exclusive scopes (locks) and protected paths, against real
//! git repos.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::scope::LaneScope;
use pons_core::{Actor, Provenance};
use pons_engine::{Error, PonsRepo};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repo with `app.txt`, `src/lib.rs` and the given `pons.toml` on trunk.
async fn fixture(pons_toml: &str) -> (tempfile::TempDir, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "// lib\n").unwrap();
    std::fs::write(root.join("pons.toml"), pons_toml).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    (tmp, repo)
}

fn agent(name: &str) -> Provenance {
    Provenance {
        actor: Actor::agent(name, Some("claude-opus-5-5".into())),
        thread: None,
    }
}

fn scope(globs: &[&str], exclusive: bool) -> Option<LaneScope> {
    let globs: Vec<String> = globs.iter().map(|g| (*g).to_owned()).collect();
    Some(LaneScope::new(&globs, exclusive).unwrap())
}

fn read_only(path: &Path) -> bool {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o222 == 0
}

#[tokio::test]
async fn out_of_scope_changes_are_kept_but_cannot_land() {
    let (_tmp, repo) = fixture("").await;
    let view = repo
        .lane_new_scoped("a", "auth work", agent("a"), scope(&["src/**"], false))
        .await
        .unwrap();
    assert_eq!(view.scope.as_ref().unwrap().globs, vec!["src/**"]);
    let dir = PathBuf::from(&view.lane.path);

    // Tracked files outside the scope are read-only; inside, writable.
    assert!(read_only(&dir.join("app.txt")));
    assert!(!read_only(&dir.join("src/lib.rs")));
    assert!(std::fs::write(dir.join("app.txt"), "nope\n").is_err());

    // New files can still be created anywhere; out-of-scope ones are
    // recorded (never lost) but block landing.
    std::fs::write(dir.join("src/auth.rs"), "// auth\n").unwrap();
    std::fs::write(dir.join("notes.txt"), "stray\n").unwrap();
    let review = repo.review("a").await.unwrap();
    assert_eq!(review.rules.out_of_scope, vec!["notes.txt"]);
    assert!(!review.ready);
    assert!(
        review.blockers.iter().any(|b| b.contains("out of scope")),
        "{:?}",
        review.blockers
    );
    match repo.land("a").await {
        Err(Error::OutOfScope { lane, files, scope }) => {
            assert_eq!(lane, "a");
            assert_eq!(files, vec!["notes.txt"]);
            assert_eq!(scope, vec!["src/**"]);
        }
        other => panic!("expected OutOfScope, got {other:?}"),
    }
    assert!(dir.join("notes.txt").is_file(), "the stray file is kept");

    std::fs::remove_file(dir.join("notes.txt")).unwrap();
    assert!(repo.review("a").await.unwrap().ready);
    repo.land("a").await.unwrap();
}

#[tokio::test]
async fn read_only_files_still_sync_and_land() {
    let (_tmp, repo) = fixture("").await;
    let a = repo
        .lane_new_scoped("a", "src only", agent("a"), scope(&["src/"], false))
        .await
        .unwrap();
    let a_dir = PathBuf::from(&a.lane.path);
    assert!(read_only(&a_dir.join("app.txt")));

    // Another lane changes the read-only file on trunk.
    let b = repo.lane_new("b", "edit app", agent("b")).await.unwrap();
    std::fs::write(PathBuf::from(&b.lane.path).join("app.txt"), "two\n").unwrap();
    repo.land("b").await.unwrap();

    // Syncing replaces the read-only file, and it stays read-only.
    std::fs::write(a_dir.join("src/lib.rs"), "// changed\n").unwrap();
    let sync = repo.sync(Some("a")).await.unwrap();
    assert!(sync.moved && !sync.has_conflict);
    assert_eq!(
        std::fs::read_to_string(a_dir.join("app.txt")).unwrap(),
        "two\n"
    );
    assert!(read_only(&a_dir.join("app.txt")));

    // Trunk moves again; landing rebases and rewrites the lane's files.
    let b_dir = PathBuf::from(&b.lane.path);
    repo.lane_describe("b", "edit app again").await.unwrap();
    std::fs::write(b_dir.join("app.txt"), "three\n").unwrap();
    repo.land("b").await.unwrap();
    repo.land("a").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(a_dir.join("app.txt")).unwrap(),
        "three\n"
    );
    assert!(read_only(&a_dir.join("app.txt")));
    assert!(!read_only(&a_dir.join("src/lib.rs")));

    // Clearing the scope gives the write bits back.
    let view = repo.lane_set_scope("a", None, true, None).await.unwrap();
    assert!(view.scope.is_none());
    assert!(!read_only(&a_dir.join("app.txt")));

    // Widening works the same way.
    repo.lane_set_scope("a", Some(vec!["src/**".into()]), false, None)
        .await
        .unwrap();
    assert!(read_only(&a_dir.join("app.txt")));
    repo.lane_set_scope(
        "a",
        Some(vec!["src/**".into(), "*.txt".into()]),
        false,
        None,
    )
    .await
    .unwrap();
    assert!(!read_only(&a_dir.join("app.txt")));

    // A scoped lane can still be removed (read-only files and all).
    repo.lane_set_scope("a", Some(vec!["src/**".into()]), false, None)
        .await
        .unwrap();
    repo.lane_remove("a").await.unwrap();
    assert!(!a_dir.exists());
}

#[tokio::test]
async fn exclusive_scopes_are_locks() {
    let (_tmp, repo) = fixture("").await;
    repo.lane_new_scoped("a", "auth", agent("a"), scope(&["src/auth/**"], true))
        .await
        .unwrap();

    // Overlapping exclusive scope: refused, naming the other lane, and
    // nothing is created.
    match repo
        .lane_new_scoped("b", "all src", agent("b"), scope(&["src/**"], true))
        .await
    {
        Err(Error::ScopeLocked { other, .. }) => assert_eq!(other, "a"),
        other => panic!("expected ScopeLocked, got {:?}", other.map(|v| v.lane.name)),
    }
    assert!(matches!(repo.lane("b").await, Err(Error::NoSuchLane(_))));

    // A shared scope can overlap; non-overlapping exclusive ones are fine.
    repo.lane_new_scoped("b", "all src", agent("b"), scope(&["src/**"], false))
        .await
        .unwrap();
    repo.lane_new_scoped("c", "docs", agent("c"), scope(&["docs/*.md"], true))
        .await
        .unwrap();

    // Turning b's scope into a lock is refused while a holds one.
    let err = repo
        .lane_set_scope("b", None, false, Some(true))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("\"a\""), "{err}");

    // Landing doesn't release the lock.
    let a_dir = PathBuf::from(repo.lane("a").await.unwrap().lane.path);
    std::fs::create_dir_all(a_dir.join("src/auth")).unwrap();
    std::fs::write(a_dir.join("src/auth/token.rs"), "// t\n").unwrap();
    repo.land("a").await.unwrap();
    assert!(
        repo.lane_set_scope("b", None, false, Some(true))
            .await
            .is_err()
    );

    // Removing a releases it.
    repo.lane_remove("a").await.unwrap();
    let b = repo
        .lane_set_scope("b", None, false, Some(true))
        .await
        .unwrap();
    assert!(b.scope.unwrap().exclusive);

    // Clearing a scope releases it too.
    assert!(
        repo.lane_new_scoped("d", "docs too", agent("d"), scope(&["docs/**"], true))
            .await
            .is_err()
    );
    repo.lane_set_scope("c", None, true, None).await.unwrap();
    repo.lane_new_scoped("d", "docs too", agent("d"), scope(&["docs/**"], true))
        .await
        .unwrap();
}

const PROTECT: &str = "[protect]\npaths = [\"pons.toml\", \".github/**\", \"migrations/**\"]\n";

#[tokio::test]
async fn protected_paths_need_a_fresh_human_approval() {
    let (_tmp, repo) = fixture(PROTECT).await;
    let view = repo.lane_new("a", "ci tweak", agent("a")).await.unwrap();
    let dir = PathBuf::from(&view.lane.path);
    std::fs::create_dir_all(dir.join(".github")).unwrap();
    std::fs::write(dir.join(".github/ci.yml"), "on: push\n").unwrap();
    std::fs::write(dir.join("app.txt"), "two\n").unwrap();

    let review = repo.review("a").await.unwrap();
    assert_eq!(review.rules.protected_files, vec![".github/ci.yml"]);
    assert!(review.rules.approval.is_none());
    assert!(
        review
            .blockers
            .iter()
            .any(|b| b.contains("needs human approval: .github/ci.yml")),
        "{:?}",
        review.blockers
    );
    match repo.land("a").await {
        Err(Error::ApprovalRequired { files, .. }) => assert_eq!(files, vec![".github/ci.yml"]),
        other => panic!("expected ApprovalRequired, got {other:?}"),
    }

    // Agents can't approve.
    let err = repo
        .approve("a", Actor::agent("claude", None))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::HumanRequired(_)), "{err}");

    // A human approves; then another edit invalidates the approval.
    let approval = repo.approve("a", Actor::human("aron")).await.unwrap();
    assert_eq!(approval.files, vec![".github/ci.yml"]);
    assert!(repo.review("a").await.unwrap().ready);
    std::fs::write(dir.join(".github/ci.yml"), "on: [push, pull_request]\n").unwrap();
    assert!(matches!(
        repo.land("a").await,
        Err(Error::ApprovalRequired { .. })
    ));

    repo.approve("a", Actor::human("aron")).await.unwrap();
    let review = repo.review("a").await.unwrap();
    assert!(review.ready, "{:?}", review.blockers);
    assert_eq!(review.rules.approval.unwrap().actor, Actor::human("aron"));
    repo.land("a").await.unwrap();

    // Unprotected changes need no approval.
    std::fs::write(dir.join("app.txt"), "three\n").unwrap();
    repo.lane_describe("a", "plain edit").await.unwrap();
    repo.land("a").await.unwrap();
}

#[tokio::test]
async fn reviewed_approvals_and_waivers_reject_content_and_parent_changes() {
    let (_tmp, repo) = fixture(PROTECT).await;
    let view = repo
        .lane_new("reviewed", "reviewed work", agent("a"))
        .await
        .unwrap();
    let dir = PathBuf::from(&view.lane.path);
    std::fs::create_dir_all(dir.join(".github")).unwrap();
    std::fs::write(dir.join(".github/ci.yml"), "on: push\n").unwrap();
    let secret = |tail: &str| format!("key = AKIA{tail}\n");
    std::fs::write(dir.join("config.env"), secret("Q3EGRTYUIOP2SDFG")).unwrap();
    let shown = repo.review("reviewed").await.unwrap().version().unwrap();
    std::fs::write(dir.join("config.env"), secret("Q3EGRTYUIOP2SDFH")).unwrap();
    assert!(matches!(
        repo.approve_version("reviewed", Actor::human("owner"), Some(&shown))
            .await,
        Err(Error::LaneChanged { .. })
    ));
    let current = repo.review("reviewed").await.unwrap().version().unwrap();
    repo.approve_version("reviewed", Actor::human("owner"), Some(&current))
        .await
        .unwrap();
    let mut options = pons_engine::LandOptions {
        allow_secrets: vec!["config.env:1".into()],
        waived_version: Some(shown),
        ..Default::default()
    };
    assert!(matches!(
        repo.land_with("reviewed", &options).await,
        Err(Error::LaneChanged { .. })
    ));

    // A new parent invalidates the review even if its tree is unchanged.
    let other = repo
        .lane_new("other", "another change", agent("b"))
        .await
        .unwrap();
    std::fs::write(Path::new(&other.lane.path).join("app.txt"), "new trunk\n").unwrap();
    repo.land("other").await.unwrap();
    repo.sync(Some("reviewed")).await.unwrap();
    let synced = repo.review("reviewed").await.unwrap().version().unwrap();
    let previous_parent = pons_engine::LaneVersion {
        tree_id: synced.tree_id.clone(),
        parent_id: current.parent_id,
    };
    assert!(matches!(
        repo.approve_version("reviewed", Actor::human("owner"), Some(&previous_parent))
            .await,
        Err(Error::LaneChanged { .. })
    ));
    repo.approve_version("reviewed", Actor::human("owner"), Some(&synced))
        .await
        .unwrap();
    options.waived_version = Some(previous_parent);
    assert!(matches!(
        repo.land_with("reviewed", &options).await,
        Err(Error::LaneChanged { .. })
    ));
    options.waived_version = Some(synced);
    repo.land_with("reviewed", &options).await.unwrap();
}

#[tokio::test]
async fn trunk_protection_counts_not_the_lanes() {
    let (_tmp, repo) = fixture(PROTECT).await;
    let view = repo.lane_new("a", "loosen", agent("a")).await.unwrap();
    let dir = PathBuf::from(&view.lane.path);
    // Removing protection in the lane still touches the protected pons.toml.
    std::fs::write(dir.join("pons.toml"), "").unwrap();
    assert!(matches!(
        repo.land("a").await,
        Err(Error::ApprovalRequired { .. })
    ));
}
