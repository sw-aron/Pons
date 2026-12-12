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

/// #248: a binary file both lanes change is named without lines (and
/// isn't line-diffed), and asking again with unchanged lanes is answered
/// from the cache until a lane changes.
#[tokio::test]
async fn binary_overlaps_skip_lines_and_repeats_are_cached() {
    let (_f, repo) = fixture().await;
    let a = lane(&repo, "a", "logo A").await;
    let b = lane(&repo, "b", "logo B").await;
    std::fs::write(a.join("logo.png"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR from a").unwrap();
    std::fs::write(b.join("logo.png"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR from b").unwrap();
    write(&a, "app.txt", "line one\nA\nline three\n");
    write(&b, "app.txt", "line one\nB\nline three\n");
    assert_eq!(repo.overlap_cache_stats(), Default::default());

    let overlaps = repo.overlaps(None).await.unwrap();
    assert_eq!(overlaps.len(), 1, "{overlaps:?}");
    assert_eq!(overlaps[0].describe_files(), "app.txt:2, logo.png");
    assert!(overlaps[0].files[1].lines.is_empty());
    let stats = repo.overlap_cache_stats();
    assert_eq!((stats.hits, stats.misses), (0, 1));
    // Only app.txt was line-diffed.
    assert_eq!(stats.line_diffs, 1);

    // Same lanes, same trunk: from the cache, reviews included.
    assert_eq!(repo.overlaps(None).await.unwrap(), overlaps);
    assert_eq!(repo.review("a").await.unwrap().overlaps, overlaps);
    let stats = repo.overlap_cache_stats();
    assert_eq!((stats.hits, stats.misses, stats.line_diffs), (2, 1, 1));

    // A lane changes: worked out again.
    write(&b, "app.txt", "line one\nB, again\nline three\n");
    assert_eq!(repo.overlaps(None).await.unwrap(), overlaps);
    let stats = repo.overlap_cache_stats();
    assert_eq!((stats.hits, stats.misses, stats.line_diffs), (2, 2, 2));
}

#[tokio::test]
async fn overlap_cache_follows_either_lane_and_trunk() {
    let (f, repo) = fixture().await;
    let a = lane(&repo, "a", "say A").await;
    let b = lane(&repo, "b", "say B").await;
    write(&a, "app.txt", "line one\nA\nline three\n");
    write(&b, "app.txt", "line one\nB\nline three\n");
    let overlaps = repo.overlaps(None).await.unwrap();
    assert_eq!(overlaps[0].describe_files(), "app.txt:2");

    // The process cache survives opening another PonsRepo for a request.
    let reopened = PonsRepo::open(&f.root).unwrap();
    assert_eq!(reopened.overlaps(Some("b")).await.unwrap(), overlaps);
    assert_eq!(repo.overlap_cache_stats().hits, 1);

    // Changing the first lane removes the overlap despite shared paths.
    write(&a, "app.txt", "line one\nB\nline three\n");
    assert!(repo.overlaps(None).await.unwrap().is_empty());
    assert_eq!(repo.overlap_cache_stats().misses, 2);
    // Empty results are cached too.
    assert!(repo.overlaps(None).await.unwrap().is_empty());
    assert_eq!(repo.overlap_cache_stats().hits, 2);

    // Changing the second lane restores the overlap.
    write(&b, "app.txt", "line one\nB again\nline three\n");
    assert_eq!(repo.overlaps(None).await.unwrap(), overlaps);
    assert_eq!(repo.overlap_cache_stats().misses, 3);

    // Trunk moves without either lane commit changing. The overlap now
    // refers to line 3 of trunk, so a hit on the old pair would be stale.
    let a_commit = repo.lane("a").await.unwrap().commit_id;
    let b_commit = repo.lane("b").await.unwrap().commit_id;
    let c = lane(&repo, "c", "prepend a heading").await;
    write(&c, "app.txt", "heading\nline one\nline two\nline three\n");
    repo.land("c").await.unwrap();
    assert_eq!(repo.lane("a").await.unwrap().commit_id, a_commit);
    assert_eq!(repo.lane("b").await.unwrap().commit_id, b_commit);
    let before = repo.overlap_cache_stats();
    let moved = repo.overlaps(None).await.unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].lanes, vec!["a", "b"]);
    assert_eq!(moved[0].describe_files(), "app.txt:3");
    assert_eq!(repo.overlap_cache_stats().misses, before.misses + 1);
    assert_eq!(repo.overlap_cache_stats().hits, before.hits);
}

#[tokio::test]
async fn big_and_binary_overlaps_still_report_files() {
    let (_f, repo) = fixture().await;
    let seed = lane(&repo, "seed", "add a large base file").await;
    // Pons doesn't automatically start tracking new files over 1 MiB.
    // Track them while small, then grow an already tracked file.
    write(&seed, "big-base.txt", "base\n");
    write(&seed, "big.txt", "base\n");
    repo.snapshot(Some("seed")).await.unwrap();
    write(&seed, "big-base.txt", &"x".repeat(1024 * 1024 + 1));
    repo.land("seed").await.unwrap();
    let a = lane(&repo, "a", "add files A").await;
    let b = lane(&repo, "b", "add files B").await;
    for (path, a_text, b_text) in [
        // Valid UTF-8 containing NUL, and invalid UTF-8 without NUL.
        ("nul.bin", b"a\0".as_slice(), b"b\0".as_slice()),
        ("latin1.txt", b"a\xe9".as_slice(), b"b\xe9".as_slice()),
    ] {
        std::fs::write(a.join(path), a_text).unwrap();
        std::fs::write(b.join(path), b_text).unwrap();
    }
    // Only one side exceeds the limit; ordinary UTF-8 still gets a
    // file-level warning. A long line also guards against word refinement.
    write(&a, "big.txt", &"a".repeat(1024 * 1024 + 1));
    write(&b, "big.txt", "b\n");
    // A large trunk version also suppresses ranges when both lanes are small.
    write(&a, "big-base.txt", "a\n");
    write(&b, "big-base.txt", "b\n");
    let overlaps = repo.overlaps(None).await.unwrap();
    assert_eq!(overlaps.len(), 1);
    assert_eq!(
        overlaps[0].describe_files(),
        "big-base.txt, big.txt, latin1.txt, nul.bin"
    );
    assert!(overlaps[0].files.iter().all(|file| file.lines.is_empty()));
    assert_eq!(repo.overlap_cache_stats().line_diffs, 0);
    assert_eq!(repo.overlaps(None).await.unwrap(), overlaps);
    assert_eq!(repo.overlap_cache_stats().hits, 1);
}
