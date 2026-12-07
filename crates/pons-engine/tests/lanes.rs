//! End-to-end tests against real git repositories in temp directories.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, LaneStatus, Provenance};
use pons_engine::{Error, PonsRepo};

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

/// A git repo on `main` with one commit containing `README.md` and `app.txt`.
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let lanes = tmp.path().join("lanes");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    std::fs::write(root.join("app.txt"), "line one\nline two\nline three\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    Fixture {
        _tmp: tmp,
        root,
        lanes,
    }
}

async fn init(f: &Fixture) -> PonsRepo {
    let mut repo = PonsRepo::init(&f.root).await.unwrap();
    repo.set_lanes_dir(&f.lanes).unwrap();
    repo
}

fn agent(name: &str) -> Provenance {
    Provenance {
        actor: Actor::agent(name, Some("claude-opus-5-5".into())),
        thread: Some(format!("t3://thread/{name}")),
    }
}

#[tokio::test]
async fn init_detects_trunk_and_leaves_checkout_clean() {
    let f = fixture();
    let repo = init(&f).await;
    assert_eq!(repo.config().trunk, "main");
    assert!(repo.lanes().await.unwrap().is_empty());
    assert_eq!(
        git(&f.root, &["status", "--porcelain"]),
        "",
        "init must not dirty the checkout"
    );

    // Opening again, from a subdirectory, finds the same repo.
    std::fs::create_dir(f.root.join("sub")).unwrap();
    let reopened = PonsRepo::open(&f.root.join("sub")).unwrap();
    assert_eq!(reopened.root(), repo.root());

    assert!(matches!(
        PonsRepo::init(&f.root).await,
        Err(Error::AlreadyInitialized(_))
    ));
}

#[tokio::test]
async fn init_works_on_a_fresh_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = PonsRepo::init(tmp.path()).await.unwrap();
    assert!(tmp.path().join(".git").is_dir());
    // What git calls a new repo's branch (`init.defaultBranch`).
    let trunk = repo.config().trunk.clone();
    assert!(["main", "master"].contains(&trunk.as_str()), "{trunk}");
}

#[tokio::test]
async fn lane_lifecycle_new_edit_land() {
    let f = fixture();
    let repo = init(&f).await;
    let trunk_before = git(&f.root, &["rev-parse", "main"]);

    let view = repo
        .lane_new("feature", "add a changelog", agent("claude"))
        .await
        .unwrap();
    let lane_path = PathBuf::from(&view.lane.path);
    assert!(
        lane_path.join("README.md").is_file(),
        "lane starts with trunk's files"
    );
    assert!(view.files.is_empty());
    assert!(view.on_trunk_tip);

    // Commands run from inside the lane find the repo.
    assert_eq!(PonsRepo::open(&lane_path).unwrap().root(), repo.root());

    // The lane is a real git worktree: clean status, HEAD at trunk.
    assert_eq!(git(&lane_path, &["status", "--porcelain"]), "");
    assert_eq!(git(&lane_path, &["rev-parse", "HEAD"]), trunk_before);

    // Edit in the lane; status sees it without any `add` or `commit`.
    std::fs::write(lane_path.join("CHANGELOG.md"), "- first entry\n").unwrap();
    std::fs::write(lane_path.join("app.txt"), "line one\nline 2\nline three\n").unwrap();
    let view = repo.lane("feature").await.unwrap();
    let mut files: Vec<_> = view
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.kind.as_str()))
        .collect();
    files.sort();
    let git_status = git(&lane_path, &["status", "--porcelain"]);
    assert!(
        git_status.lines().any(|l| l.trim() == "M app.txt"),
        "{git_status}"
    );
    assert!(git_status.contains("?? CHANGELOG.md"), "{git_status}");
    assert_eq!(
        files,
        vec![("CHANGELOG.md", "added"), ("app.txt", "modified")]
    );

    let landed = repo.land("feature").await.unwrap();
    assert_eq!(landed.trunk, "main");

    // Git sees the new trunk, with provenance trailers on the commit.
    let trunk_after = git(&f.root, &["rev-parse", "main"]);
    assert_eq!(trunk_after, landed.commit_id);
    assert_eq!(git(&f.root, &["rev-parse", "main~1"]), trunk_before);
    let message = git(&f.root, &["log", "-1", "--format=%B", "main"]);
    assert!(message.starts_with("add a changelog"), "{message}");
    assert!(
        message.contains(&format!("Pons-Change: {}", landed.change_id)),
        "{message}"
    );
    assert!(message.contains("Pons-Lane: feature"), "{message}");
    assert!(
        message.contains("Pons-Actor: agent:claude@claude-opus-5-5"),
        "{message}"
    );
    assert!(
        message.contains("Pons-Thread: t3://thread/claude"),
        "{message}"
    );
    assert_eq!(
        git(&f.root, &["show", "main:CHANGELOG.md"]),
        "- first entry"
    );

    // The main checkout is untouched (git HEAD is detached, so moving `main`
    // doesn't make the checkout look dirty).
    assert_eq!(git(&f.root, &["status", "--porcelain"]), "");

    // The lane continues with a fresh, empty change on top of the new trunk.
    let view = repo.lane("feature").await.unwrap();
    assert_eq!(view.lane.status, LaneStatus::Landed);
    assert_eq!(view.lane.change_id, landed.next_change_id);
    assert!(view.files.is_empty());
    assert!(view.on_trunk_tip);
    // The lane's git HEAD followed trunk, and its git status is clean again.
    assert_eq!(git(&lane_path, &["rev-parse", "HEAD"]), trunk_after);
    assert_eq!(git(&lane_path, &["status", "--porcelain"]), "");
    assert!(matches!(
        repo.land("feature").await,
        Err(Error::NothingToLand { .. })
    ));

    let landings = repo.recent_landings(10).unwrap();
    assert_eq!(landings.len(), 1);
    assert_eq!(landings[0].commit_id, landed.commit_id);
}

#[tokio::test]
async fn parallel_lanes_rebase_onto_each_other() {
    let f = fixture();
    let repo = init(&f).await;
    let a = repo
        .lane_new("a", "add a.txt", agent("claude"))
        .await
        .unwrap();
    let b = repo
        .lane_new("b", "add b.txt", agent("codex"))
        .await
        .unwrap();
    std::fs::write(Path::new(&a.lane.path).join("a.txt"), "from a\n").unwrap();
    std::fs::write(Path::new(&b.lane.path).join("b.txt"), "from b\n").unwrap();

    repo.land("a").await.unwrap();
    let b_view = repo.lane("b").await.unwrap();
    assert!(!b_view.on_trunk_tip, "b is now behind trunk");

    let landed_b = repo.land("b").await.unwrap();
    assert_eq!(git(&f.root, &["rev-parse", "main"]), landed_b.commit_id);
    assert_eq!(git(&f.root, &["show", "main:a.txt"]), "from a");
    assert_eq!(git(&f.root, &["show", "main:b.txt"]), "from b");
    assert_eq!(
        git(&f.root, &["rev-list", "--count", "main"]),
        "3",
        "linear history"
    );

    // b's working copy was updated to include a's file after the rebase.
    assert!(Path::new(&b.lane.path).join("a.txt").is_file());
}

#[tokio::test]
async fn conflicting_lanes_report_conflict_and_keep_trunk() {
    let f = fixture();
    let repo = init(&f).await;
    let a = repo
        .lane_new("a", "edit line two", agent("claude"))
        .await
        .unwrap();
    let b = repo
        .lane_new("b", "also edit line two", agent("codex"))
        .await
        .unwrap();
    std::fs::write(
        Path::new(&a.lane.path).join("app.txt"),
        "line one\nA\nline three\n",
    )
    .unwrap();
    std::fs::write(
        Path::new(&b.lane.path).join("app.txt"),
        "line one\nB\nline three\n",
    )
    .unwrap();

    let landed_a = repo.land("a").await.unwrap();
    match repo.land("b").await {
        Err(Error::LandConflict { lane, .. }) => assert_eq!(lane, "b"),
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert_eq!(
        git(&f.root, &["rev-parse", "main"]),
        landed_a.commit_id,
        "trunk unchanged"
    );

    let b_view = repo.lane("b").await.unwrap();
    assert!(b_view.has_conflict);
    assert!(
        b_view.on_trunk_tip,
        "b was rebased onto trunk to resolve in place"
    );
    let on_disk = std::fs::read_to_string(Path::new(&b.lane.path).join("app.txt")).unwrap();
    assert!(
        on_disk.contains("<<<<<<<") && on_disk.contains("=======") && on_disk.contains(">>>>>>>"),
        "git-style conflict markers written to the lane: {on_disk}"
    );
    assert!(
        !on_disk.contains("%%%%%%%"),
        "no jj diff-style markers: {on_disk}"
    );

    // Resolve by writing the merged content, then land.
    std::fs::write(
        Path::new(&b.lane.path).join("app.txt"),
        "line one\nA and B\nline three\n",
    )
    .unwrap();
    let landed_b = repo.land("b").await.unwrap();
    assert_eq!(
        git(&f.root, &["show", "main:app.txt"]),
        "line one\nA and B\nline three"
    );
    assert_eq!(git(&f.root, &["rev-parse", "main~1"]), landed_a.commit_id);
    assert_eq!(git(&f.root, &["rev-parse", "main"]), landed_b.commit_id);
}

#[tokio::test]
async fn remove_lane_deletes_workspace() {
    let f = fixture();
    let repo = init(&f).await;
    let view = repo
        .lane_new("tmp", "experiment", agent("claude"))
        .await
        .unwrap();
    assert!(Path::new(&view.lane.path).exists());
    assert!(git(&f.root, &["worktree", "list"]).contains("/tmp"));
    repo.lane_remove("tmp").await.unwrap();
    assert!(!Path::new(&view.lane.path).exists());
    assert!(
        !git(&f.root, &["worktree", "list"]).contains("lanes/tmp"),
        "git worktree unlinked"
    );
    assert!(repo.lanes().await.unwrap().is_empty());
    assert!(matches!(repo.lane("tmp").await, Err(Error::NoSuchLane(_))));
    // The name can be reused.
    repo.lane_new("tmp", "second try", agent("claude"))
        .await
        .unwrap();
}

#[tokio::test]
async fn rejects_bad_lane_input() {
    let f = fixture();
    let repo = init(&f).await;
    assert!(matches!(
        repo.lane_new("bad name", "x", agent("c")).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        repo.lane_new("ok", "  ", agent("c")).await,
        Err(Error::Invalid(_))
    ));
    repo.lane_new("ok", "x", agent("c")).await.unwrap();
    assert!(matches!(
        repo.lane_new("ok", "y", agent("c")).await,
        Err(Error::LaneExists(_))
    ));
}

#[tokio::test]
async fn sync_moves_main_checkout_and_lanes_to_trunk() {
    let f = fixture();
    let repo = init(&f).await;
    let a = repo
        .lane_new("a", "add a.txt", agent("claude"))
        .await
        .unwrap();
    let b = repo
        .lane_new("b", "edit readme", agent("codex"))
        .await
        .unwrap();
    std::fs::write(Path::new(&a.lane.path).join("a.txt"), "from a\n").unwrap();
    std::fs::write(
        Path::new(&b.lane.path).join("README.md"),
        "# demo, edited\n",
    )
    .unwrap();
    let landed = repo.land("a").await.unwrap();

    // The main checkout is still on the old commit until synced.
    assert!(!f.root.join("a.txt").exists());
    let synced = repo.sync(None).await.unwrap();
    assert!(synced.moved);
    assert!(!synced.has_conflict);
    assert!(f.root.join("a.txt").is_file());
    assert_eq!(git(&f.root, &["rev-parse", "HEAD"]), landed.commit_id);
    assert_eq!(git(&f.root, &["status", "--porcelain"]), "");
    assert!(!repo.sync(None).await.unwrap().moved, "already up to date");

    // A lane with unlanded work is rebased and keeps its edit.
    let synced = repo.sync(Some("b")).await.unwrap();
    assert!(synced.moved);
    let b_path = Path::new(&b.lane.path);
    assert!(b_path.join("a.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(b_path.join("README.md")).unwrap(),
        "# demo, edited\n"
    );
    assert_eq!(git(b_path, &["rev-parse", "HEAD"]), landed.commit_id);
    let view = repo.lane("b").await.unwrap();
    assert!(view.on_trunk_tip);
    assert_eq!(view.files.len(), 1);
}
