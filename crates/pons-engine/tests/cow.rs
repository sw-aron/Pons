//! Copy-on-write lanes: a new lane is a clone of the main checkout, fixed up
//! to be exactly trunk. These run on any filesystem; where clones aren't
//! supported (ext4, tmpfs) the full-checkout fallback must give the same
//! result.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, Provenance};
use pons_engine::PonsRepo;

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

fn human() -> Provenance {
    Provenance {
        actor: Actor::human("tester"),
        thread: None,
    }
}

/// A repo with tracked files, an ignored build folder, and edits in the main
/// checkout that aren't on trunk.
async fn fixture() -> (tempfile::TempDir, PathBuf, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    // Git for Windows checks files out with CRLF unless told not to.
    git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join(".gitignore"), "build/\n").unwrap();
    std::fs::write(root.join("app.txt"), "trunk\n").unwrap();
    std::fs::write(root.join("src/deep/lib.txt"), "lib\n").unwrap();
    std::fs::write(root.join("gone.txt"), "deleted in main checkout\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();

    // Warm build output (ignored) and unlanded edits in the main checkout.
    std::fs::create_dir_all(root.join("build")).unwrap();
    std::fs::write(root.join("build/cache.bin"), "warm").unwrap();
    std::fs::write(root.join("app.txt"), "main checkout edit\n").unwrap();
    std::fs::write(root.join("scratch.txt"), "untracked in main\n").unwrap();
    std::fs::remove_file(root.join("gone.txt")).unwrap();
    (tmp, root, repo)
}

fn clones_supported(dir: &Path) -> bool {
    // Probe the same way Pons does: a lane that kept the ignored build
    // folder came from a clone.
    dir.join("build/cache.bin").is_file()
}

async fn assert_lane_is_trunk(repo: &PonsRepo, lane: &str, path: &Path) {
    assert_eq!(
        std::fs::read_to_string(path.join("app.txt")).unwrap(),
        "trunk\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/deep/lib.txt")).unwrap(),
        "lib\n"
    );
    assert!(
        path.join("gone.txt").is_file(),
        "deleted-in-main file is restored"
    );
    assert!(
        !path.join("scratch.txt").exists(),
        "main's untracked file stays out"
    );
    assert!(!path.join(".pons").exists(), "Pons metadata isn't cloned");
    // The lane's git index already has stat data for files that match
    // trunk (checked before any `git status`, which would fill it), so git
    // doesn't hash every file. (Files the lane had to fix up may go
    // without; git checks those few by content.)
    let debug = git(path, &["ls-files", "--debug", "--", "src/deep/lib.txt"]);
    assert!(
        !debug.is_empty() && !debug.contains("mtime: 0:0"),
        "no stat data in the lane's git index:\n{debug}"
    );
    // ...and git agrees the lane is exactly trunk.
    assert_eq!(git(path, &["status", "--porcelain"]), "");
    assert_eq!(git(path, &["diff", "HEAD", "--stat"]), "");
    let view = repo.lane(lane).await.unwrap();
    assert!(
        view.files.is_empty(),
        "new lane has no changes: {:?}",
        view.files
    );
    assert!(view.on_trunk_tip);
}

#[tokio::test]
async fn cloned_lane_is_exactly_trunk_and_keeps_build_output() {
    let (_tmp, root, repo) = fixture().await;
    let view = repo.lane_new("a", "clone me", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert_lane_is_trunk(&repo, "a", &path).await;
    if clones_supported(&path) {
        assert_eq!(
            std::fs::read_to_string(path.join("build/cache.bin")).unwrap(),
            "warm"
        );
    } else {
        eprintln!("filesystem has no reflinks; checked the fallback instead");
    }

    // The main checkout is untouched.
    assert_eq!(
        std::fs::read_to_string(root.join("app.txt")).unwrap(),
        "main checkout edit\n"
    );
    assert!(root.join("scratch.txt").is_file());

    // Writing in the lane doesn't affect the main checkout (copy-on-write).
    std::fs::write(path.join("src/deep/lib.txt"), "lane edit\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("src/deep/lib.txt")).unwrap(),
        "lib\n"
    );
    let view = repo.lane("a").await.unwrap();
    assert_eq!(view.files.len(), 1);
    assert_eq!(view.files[0].path, "src/deep/lib.txt");

    // And it lands like any lane.
    let landed = repo.land("a").await.unwrap();
    assert_eq!(landed.trunk, "main");
    assert_eq!(git(&root, &["show", "main:src/deep/lib.txt"]), "lane edit");
}

#[tokio::test]
async fn clone_off_and_skip_list_are_respected() {
    let (_tmp, _root, repo) = fixture().await;

    repo.set_lane_clone(Some(false), None).unwrap();
    let view = repo
        .lane_new("plain", "full checkout", human())
        .await
        .unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert_lane_is_trunk(&repo, "plain", &path).await;
    assert!(
        !path.join("build").exists(),
        "a full checkout has no ignored files"
    );

    let config = repo
        .set_lane_clone(Some(true), Some(vec!["build".into()]))
        .unwrap();
    assert!(config.lane_clone);
    let view = repo
        .lane_new("skip", "clone without build", human())
        .await
        .unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert_lane_is_trunk(&repo, "skip", &path).await;
    assert!(!path.join("build").exists(), "skipped folder isn't cloned");
}

#[tokio::test]
async fn lanes_dir_inside_the_repo_is_not_cloned_into_itself() {
    let (_tmp, root, mut repo) = fixture().await;
    repo.set_lanes_dir(&root.join("build/lanes")).unwrap();
    let view = repo
        .lane_new("inner", "nested lanes dir", human())
        .await
        .unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert_lane_is_trunk(&repo, "inner", &path).await;
    assert!(!path.join("build/lanes").exists());
}
