//! Landing conflicts (#197): union merges for add-only files, early
//! overlap warnings between open lanes, and the context a conflict fixer gets.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, Provenance};
use pons_engine::{Error, LineRange, PonsRepo};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    lanes: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repo whose `pons.toml` lists `CHANGELOG.md` as add-only and whose
/// `.gitattributes` marks `notes.md` `merge=union`.
async fn fixture() -> (Fixture, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let lanes = tmp.path().join("lanes");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    // Git for Windows checks files out with CRLF unless told not to.
    git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("app.txt"), "line one\nline two\nline three\n").unwrap();
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    std::fs::write(root.join("CHANGELOG.md"), "# Changes\n\n- first\n").unwrap();
    std::fs::write(root.join("notes.md"), "notes\n").unwrap();
    std::fs::write(
        root.join("pons.toml"),
        "[merge]\nunion = [\"CHANGELOG.md\"]\n",
    )
    .unwrap();
    std::fs::write(root.join(".gitattributes"), "notes.md merge=union\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&lanes).unwrap();
    (
        Fixture {
            _tmp: tmp,
            root,
            lanes,
        },
        repo,
    )
}

fn agent(name: &str) -> Provenance {
    Provenance {
        actor: Actor::agent(name, Some("claude-opus-5-5".into())),
        thread: None,
    }
}

async fn lane(repo: &PonsRepo, name: &str, intent: &str) -> PathBuf {
    let view = repo.lane_new(name, intent, agent(name)).await.unwrap();
    PathBuf::from(view.lane.path)
}

fn write(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
}

#[tokio::test]
async fn add_only_files_keep_both_sides() {
    let (f, repo) = fixture().await;
    let a = lane(&repo, "a", "note a").await;
    let b = lane(&repo, "b", "note b").await;
    let c = lane(&repo, "c", "note c").await;
    write(&a, "CHANGELOG.md", "# Changes\n\n- first\n- from a\n");
    write(&a, "notes.md", "notes\na\n");
    write(&b, "CHANGELOG.md", "# Changes\n\n- first\n- from b\n");
    write(&c, "notes.md", "notes\nc\n");

    // Both lanes append at the same spot: neither shows as an overlap.
    assert!(repo.overlaps(None).await.unwrap().is_empty());

    repo.land("a").await.unwrap();
    let landed = repo.land("b").await.unwrap();
    assert_eq!(landed.union_merged, vec!["CHANGELOG.md".to_owned()]);
    assert_eq!(
        git(&f.root, &["show", "main:CHANGELOG.md"]),
        "# Changes\n\n- first\n- from a\n- from b"
    );

    // `.gitattributes merge=union` counts too, and sync uses it.
    let synced = repo.sync(Some("c")).await.unwrap();
    assert!(!synced.has_conflict);
    assert_eq!(synced.union_merged, vec!["notes.md".to_owned()]);
    assert_eq!(
        std::fs::read_to_string(c.join("notes.md")).unwrap(),
        "notes\na\nc\n"
    );
    let _ = f.lanes;
}

#[tokio::test]
async fn other_files_still_conflict_and_explain_themselves() {
    let (_f, repo) = fixture().await;
    let a = lane(&repo, "a", "say A").await;
    let b = lane(&repo, "b", "say B").await;
    let c = lane(&repo, "c", "touch the readme").await;
    write(&a, "app.txt", "line one\nA\nline three\n");
    write(&b, "app.txt", "line one\nB\nline three\n");
    // Union files still merge alongside a real conflict.
    write(&a, "CHANGELOG.md", "# Changes\n\n- first\n- from a\n");
    write(&b, "CHANGELOG.md", "# Changes\n\n- first\n- from b\n");
    write(&c, "README.md", "# demo, edited\n");

    // Warned before either lands, with the lines in trunk's version.
    let overlaps = repo.overlaps(None).await.unwrap();
    assert_eq!(overlaps.len(), 1, "{overlaps:?}");
    assert_eq!(overlaps[0].lanes, vec!["a", "b"]);
    assert_eq!(overlaps[0].files.len(), 1);
    assert_eq!(overlaps[0].files[0].path, "app.txt");
    assert_eq!(
        overlaps[0].files[0].lines,
        vec![LineRange { start: 2, end: 2 }]
    );
    assert_eq!(overlaps[0].describe_files(), "app.txt:2");
    assert_eq!(repo.overlaps(Some("a")).await.unwrap(), overlaps);
    assert!(repo.overlaps(Some("c")).await.unwrap().is_empty());
    // The lanes' reviews show it too.
    let review = repo.review("b").await.unwrap();
    assert_eq!(review.overlaps, overlaps);

    // A lane without conflicts has no conflict context.
    let calm = repo.conflict_context("a").await.unwrap();
    assert!(calm.files.is_empty() && calm.other.is_empty());

    repo.land("a").await.unwrap();
    // Landed: the lanes no longer overlap (b now conflicts with trunk).
    assert!(repo.overlaps(None).await.unwrap().is_empty());
    // A landed lane that keeps going with a new change still counts.
    write(&a, "README.md", "# demo, from a\n");
    let again = repo.overlaps(Some("a")).await.unwrap();
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!(again[0].lanes, vec!["a", "c"]);
    assert_eq!(again[0].describe_files(), "README.md:1");
    match repo.land("b").await {
        Err(Error::LandConflict { lane, .. }) => assert_eq!(lane, "b"),
        other => panic!("expected a conflict, got {other:?}"),
    }
    let on_disk = std::fs::read_to_string(b.join("CHANGELOG.md")).unwrap();
    assert_eq!(on_disk, "# Changes\n\n- first\n- from a\n- from b\n");

    let context = repo.conflict_context("b").await.unwrap();
    assert_eq!(context.intent, "say B");
    assert!(context.other.is_empty());
    assert_eq!(context.files.len(), 1, "{:?}", context.files);
    let file = &context.files[0];
    assert_eq!(file.path, "app.txt");
    assert_eq!(file.hunks.len(), 1);
    assert_eq!(file.hunks[0].base, "line two\n");
    assert_eq!(file.hunks[0].trunk, "A\n");
    assert_eq!(file.hunks[0].lane, "B\n");
    assert!(
        file.trunk_diff.contains("-line two\n+A\n"),
        "{}",
        file.trunk_diff
    );
    assert!(
        file.lane_diff.contains("-line two\n+B\n"),
        "{}",
        file.lane_diff
    );
    assert_eq!(file.trunk_changes.len(), 1);
    assert_eq!(file.trunk_changes[0].lane.as_deref(), Some("a"));
    assert_eq!(file.trunk_changes[0].intent, "say A");
}
