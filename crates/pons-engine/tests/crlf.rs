//! Line endings on Windows, where git usually checks files out with CRLF and
//! commits LF (`core.autocrlf = true`): lanes look the same, and nothing
//! looks edited because of it.
#![cfg(windows)]

use std::path::Path;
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn lanes_use_gits_line_endings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "true"]);
    std::fs::write(root.join("app.txt"), "one\r\ntwo\r\n").unwrap();
    std::fs::write(root.join("data.bin"), b"\0\r\n\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    assert_eq!(git(&root, &["show", "main:app.txt"]), "one\ntwo\n");

    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    let prov = Provenance {
        actor: Actor::agent("claude", None),
        thread: None,
    };
    let view = repo.lane_new("edit", "edit app", prov).await.unwrap();
    let lane = Path::new(&view.lane.path);

    // Checked out with CRLF, and not edited by that, to Pons or to git.
    let read = |name: &str| std::fs::read(lane.join(name)).unwrap();
    assert_eq!(read("app.txt"), b"one\r\ntwo\r\n");
    assert_eq!(read("data.bin"), b"\0\r\n\n");
    let files = repo.lane("edit").await.unwrap().files;
    assert!(files.is_empty(), "{files:?}");
    assert_eq!(git(lane, &["status", "--porcelain"]), "");

    // One new line is one new line, and lands as LF.
    std::fs::write(lane.join("app.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
    let review = repo.review("edit").await.unwrap();
    assert!(!review.diff.contains('\r'), "{}", review.diff);
    assert_eq!(review.diff.matches("\n+").count(), 2, "{}", review.diff);
    repo.land("edit").await.unwrap();
    assert_eq!(git(&root, &["show", "main:app.txt"]), "one\ntwo\nthree\n");
    repo.sync(None).await.unwrap();
    assert_eq!(
        std::fs::read(root.join("app.txt")).unwrap(),
        b"one\r\ntwo\r\nthree\r\n"
    );
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
}
