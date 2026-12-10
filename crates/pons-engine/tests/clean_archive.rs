//! A removed lane's private folder moves to the repo's archive under
//! `~/.pons/private/`. Its own test binary because it points `$PONS_HOME`
//! at a temp dir.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, Provenance};
use pons_engine::{LANE_PRIVATE_DIR, PonsRepo};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

#[tokio::test]
async fn removing_a_lane_archives_its_private_folder() {
    let tmp = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary.
    unsafe { std::env::set_var("PONS_HOME", tmp.path().join("pons-home")) };
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    let who = Provenance {
        actor: Actor::agent("claude", None),
        thread: None,
    };

    // A private folder that can't be read stops the removal: the lane stays.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let view = repo
            .lane_new("locked", "locked", who.clone())
            .await
            .unwrap();
        let private = PathBuf::from(&view.lane.path).join(LANE_PRIVATE_DIR);
        std::fs::write(private.join("a.md"), "a\n").unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&private).is_ok();
        let removed = repo.lane_remove("locked").await;
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert!(removed.is_err(), "{removed:?}");
            assert!(private.join("a.md").exists());
        }
        if repo.lane("locked").await.is_ok() {
            repo.lane_remove("locked").await.unwrap();
        }
        // Not counted below.
        let archive = repo.private_archive_dir();
        if archive.exists() {
            std::fs::remove_dir_all(&archive).unwrap();
        }
    }

    let view = repo.lane_new("notes", "notes", who.clone()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    let private = lane.join(LANE_PRIVATE_DIR);
    std::fs::create_dir_all(private.join("security-review")).unwrap();
    std::fs::write(private.join("security-review/findings.md"), "keep me\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("security-review/findings.md", private.join("latest")).unwrap();
    repo.lane_remove("notes").await.unwrap();
    assert!(!lane.exists());

    let archive = repo.private_archive_dir();
    assert!(archive.starts_with(tmp.path().join("pons-home").join("private")));
    let kept: Vec<PathBuf> = std::fs::read_dir(&archive)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let name = kept[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("notes-"), "{name}");
    assert_eq!(
        std::fs::read_to_string(kept[0].join("security-review/findings.md")).unwrap(),
        "keep me\n"
    );
    // Links in it are kept as links.
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_link(kept[0].join("latest")).unwrap(),
        PathBuf::from("security-review/findings.md")
    );

    // A lane with nothing private leaves no archive entry, and the same
    // name again gets its own entry.
    repo.lane_new("empty", "nothing private", who.clone())
        .await
        .unwrap();
    repo.lane_remove("empty").await.unwrap();
    repo.lane_new("notes", "again", who).await.unwrap();
    std::fs::write(
        tmp.path()
            .join("lanes/notes")
            .join(LANE_PRIVATE_DIR)
            .join("b.md"),
        "second\n",
    )
    .unwrap();
    repo.lane_remove("notes").await.unwrap();
    let names: Vec<String> = std::fs::read_dir(&archive)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.iter().all(|n| n.starts_with("notes-")), "{names:?}");
}
