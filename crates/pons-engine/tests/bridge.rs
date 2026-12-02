//! The git bridge: plain git commits in the main checkout, and remotes
//! (a bare repo stands in for GitHub).

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::config::Authority;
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

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
    origin: Option<PathBuf>,
}

impl Fixture {
    /// Commit a file in another clone of the remote and push it, as a teammate would.
    fn teammate_pushes(&self, file: &str, text: &str) -> String {
        let origin = self.origin.as_ref().unwrap();
        let clone = self.tmp.path().join(format!("teammate-{file}"));
        git(
            self.tmp.path(),
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(clone.join(file), text).unwrap();
        git(&clone, &["add", "."]);
        git(
            &clone,
            &["commit", "--quiet", "-m", &format!("teammate adds {file}")],
        );
        git(&clone, &["push", "--quiet", "origin", "main"]);
        git(&clone, &["rev-parse", "HEAD"])
    }

    fn origin_main(&self) -> String {
        git(self.origin.as_ref().unwrap(), &["rev-parse", "main"])
    }
}

async fn fixture(with_remote: bool) -> (Fixture, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let origin = with_remote.then(|| {
        let origin = tmp.path().join("origin.git");
        git(
            tmp.path(),
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "--quiet", "-u", "origin", "main"]);
        origin
    });
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    (Fixture { tmp, root, origin }, repo)
}

fn me() -> Provenance {
    Provenance {
        actor: Actor::agent("claude", None),
        thread: None,
    }
}

async fn land_edit(
    repo: &PonsRepo,
    lane: &str,
    file: &str,
    text: &str,
) -> pons_engine::LandOutcome {
    let view = repo
        .lane_new(lane, &format!("edit {file}"), me())
        .await
        .unwrap();
    std::fs::write(Path::new(&view.lane.path).join(file), text).unwrap();
    repo.land(lane).await.unwrap()
}

#[tokio::test]
async fn plain_git_commits_in_the_main_checkout_reach_trunk() {
    let (f, repo) = fixture(false).await;
    std::fs::write(f.root.join("app.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    git(&f.root, &["commit", "--quiet", "-am", "add four"]);
    let head = git(&f.root, &["rev-parse", "HEAD"]);

    let adopted = repo.adopt().await.unwrap();
    assert_eq!(adopted.adopted, std::slice::from_ref(&head));
    assert!(adopted.pending.is_none());
    assert_eq!(
        git(&f.root, &["rev-parse", "main"]),
        head,
        "git's trunk branch moves too"
    );
    assert_eq!(git(&f.root, &["status", "--porcelain"]), "");

    let log = repo.recent_landings(5).unwrap();
    assert_eq!(log[0].commit_id, head);
    assert_eq!(log[0].lane, "(git)");
    assert_eq!(log[0].intent, "add four");
    assert_eq!(log[0].provenance.actor.name, "Test");

    // New lanes start from it, and nothing is adopted twice.
    let lane = repo.lane_new("next", "next", me()).await.unwrap();
    assert!(
        std::fs::read_to_string(Path::new(&lane.lane.path).join("app.txt"))
            .unwrap()
            .contains("four")
    );
    assert!(repo.adopt().await.unwrap().adopted.is_empty());
}

#[tokio::test]
async fn git_commits_on_an_old_trunk_are_rebased() {
    let (f, repo) = fixture(false).await;
    land_edit(&repo, "docs", "README.md", "# demo\n\nmore docs\n").await;
    // The main checkout is still on the old trunk; commit there with plain git.
    std::fs::write(f.root.join("app.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    std::fs::write(f.root.join("scratch.txt"), "not committed\n").unwrap();
    git(&f.root, &["commit", "--quiet", "-m", "add four", "app.txt"]);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.rebased, "{adopted:?}");
    assert_eq!(adopted.adopted.len(), 1);
    let main = git(&f.root, &["rev-parse", "main"]);
    assert_eq!(adopted.trunk_commit_id, main);
    assert_eq!(
        git(&f.root, &["log", "--format=%s", "-3", "main"]),
        "add four\nedit README.md\ninitial"
    );
    // The main checkout now shows both changes, keeps the uncommitted file, and is clean otherwise.
    assert!(
        std::fs::read_to_string(f.root.join("README.md"))
            .unwrap()
            .contains("more docs")
    );
    assert!(
        std::fs::read_to_string(f.root.join("app.txt"))
            .unwrap()
            .contains("four")
    );
    // (jj shows files it tracks to git as added.)
    let status = git(&f.root, &["status", "--porcelain"]);
    assert!(
        status.lines().count() == 1 && status.ends_with("scratch.txt"),
        "{status}"
    );
}

#[tokio::test]
async fn conflicting_or_branched_git_commits_are_left_alone() {
    let (f, repo) = fixture(false).await;
    land_edit(&repo, "a", "app.txt", "ONE\ntwo\nthree\n").await;
    let trunk = git(&f.root, &["rev-parse", "main"]);
    std::fs::write(f.root.join("app.txt"), "uno\ntwo\nthree\n").unwrap();
    git(&f.root, &["commit", "--quiet", "-am", "spanish"]);

    let adopted = repo.adopt().await.unwrap();
    assert!(
        adopted.pending.as_deref().unwrap().contains("conflict"),
        "{adopted:?}"
    );
    assert_eq!(
        git(&f.root, &["rev-parse", "main"]),
        trunk,
        "trunk untouched"
    );
    let err = repo.sync(None).await.unwrap_err();
    assert!(err.to_string().contains("conflict"), "{err}");

    // After the user rebases with git and resolves, Pons picks it up.
    let rebase = Command::new("git")
        .args(["rebase", "main"])
        .current_dir(&f.root)
        .output()
        .unwrap();
    assert!(!rebase.status.success(), "the rebase conflicts as expected");
    std::fs::write(f.root.join("app.txt"), "ONE uno\ntwo\nthree\n").unwrap();
    git(&f.root, &["add", "app.txt"]);
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@e",
            "-c",
            "core.editor=true",
            "rebase",
            "--continue",
        ])
        .current_dir(&f.root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let adopted = repo.adopt().await.unwrap();
    assert_eq!(adopted.adopted.len(), 1, "{adopted:?}");
    assert!(adopted.pending.is_none());

    // Commits on another branch are the user's business.
    git(&f.root, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(f.root.join("feature.txt"), "x\n").unwrap();
    git(&f.root, &["add", "."]);
    git(&f.root, &["commit", "--quiet", "-m", "feature work"]);
    let before = git(&f.root, &["rev-parse", "main"]);
    let adopted = repo.adopt().await.unwrap();
    assert!(
        adopted.pending.as_deref().unwrap().contains("feature"),
        "{adopted:?}"
    );
    assert_eq!(git(&f.root, &["rev-parse", "main"]), before);
}

#[tokio::test]
async fn git_authority_fetches_before_and_pushes_after_landing() {
    let (f, repo) = fixture(true).await;
    assert_eq!(repo.remote().as_deref(), Some("origin"));

    let landed = land_edit(&repo, "a", "a.txt", "a\n").await;
    assert_eq!(landed.pushed_to.as_deref(), Some("origin"), "{landed:?}");
    assert_eq!(f.origin_main(), landed.commit_id);

    // A teammate pushes; the next landing goes on top of their commit.
    let theirs = f.teammate_pushes("t.txt", "t\n");
    let landed = land_edit(&repo, "b", "b.txt", "b\n").await;
    assert!(landed.push_error.is_none(), "{landed:?}");
    assert_eq!(f.origin_main(), landed.commit_id);
    assert_eq!(
        git(&f.root, &["rev-parse", &format!("{}^", landed.commit_id)]),
        theirs
    );
    let log = repo.recent_landings(10).unwrap();
    assert!(
        log.iter()
            .any(|l| l.lane == "(remote)" && l.commit_id == theirs)
    );

    let status = repo.remote_status().await.unwrap();
    assert_eq!((status.ahead, status.behind), (0, 0));
}

#[tokio::test]
async fn local_authority_keeps_the_remote_as_a_mirror_and_flipping_reconciles() {
    let (f, repo) = fixture(true).await;
    let start = f.origin_main();
    repo.set_authority(Some(Authority::Local), None)
        .await
        .unwrap();

    let landed = land_edit(&repo, "a", "a.txt", "a\n").await;
    assert!(landed.pushed_to.is_none());
    assert_eq!(
        f.origin_main(),
        start,
        "local authority doesn't push on land"
    );
    assert_eq!(repo.remote_status().await.unwrap().ahead, 1);

    // Meanwhile a teammate pushes, and a lane is open on top of our landing.
    f.teammate_pushes("t.txt", "t\n");
    let open = repo
        .lane_new("open", "work in progress", me())
        .await
        .unwrap();
    std::fs::write(Path::new(&open.lane.path).join("wip.txt"), "wip\n").unwrap();
    let fetched = repo.fetch().await.unwrap();
    assert!(
        fetched.diverged && fetched.rebased == 0,
        "local authority never rewrites: {fetched:?}"
    );

    // Flip to git authority: our landing is rebased onto theirs and pushed.
    let status = repo
        .set_authority(Some(Authority::Git), None)
        .await
        .unwrap();
    assert_eq!(status.authority, Authority::Git);
    assert_eq!((status.ahead, status.behind), (0, 0), "{status:?}");
    assert_eq!(f.origin_main(), status.trunk_commit_id);
    assert_eq!(
        git(&f.root, &["log", "--format=%s", "-3", "main"])
            .lines()
            .count(),
        3
    );
    let log = repo.recent_landings(10).unwrap();
    let ours = log.iter().find(|l| l.lane == "a").unwrap();
    assert_eq!(
        ours.commit_id, status.trunk_commit_id,
        "landing record follows the rebase"
    );

    // The open lane came along: its files and unlanded work are intact.
    let view = repo.lane("open").await.unwrap();
    assert!(view.on_trunk_tip, "{view:?}");
    assert_eq!(view.files.len(), 1);
    let lane_dir = Path::new(&open.lane.path);
    assert!(lane_dir.join("t.txt").is_file() && lane_dir.join("wip.txt").is_file());
    assert_eq!(
        git(lane_dir, &["rev-parse", "HEAD"]),
        status.trunk_commit_id,
        "lane's git HEAD follows"
    );

    // And back to local: nothing to reconcile, push mirrors on demand.
    repo.set_authority(Some(Authority::Local), None)
        .await
        .unwrap();
    land_edit(&repo, "c", "c.txt", "c\n").await;
    let pushed = repo.push().await.unwrap();
    assert!(pushed.pushed);
    assert_eq!(f.origin_main(), pushed.commit_id);
}

// ---------- merge commits made with plain git ----------

/// Commit `files` on a new branch `name` starting at `base`, then put the
/// main checkout back on a detached `back`, as a user switching branches would.
fn branch_with(root: &Path, name: &str, base: &str, files: &[(&str, &str)], back: &str) -> String {
    git(root, &["checkout", "--quiet", "-b", name, base]);
    for (file, text) in files {
        std::fs::write(root.join(file), text).unwrap();
        git(root, &["add", file]);
        git(
            root,
            &["commit", "--quiet", "-m", &format!("{name}: {file}")],
        );
    }
    let tip = git(root, &["rev-parse", "HEAD"]);
    git(root, &["checkout", "--quiet", "--detach", back]);
    tip
}

fn parents(root: &Path, rev: &str) -> Vec<String> {
    git(root, &["rev-list", "--parents", "-n1", rev])
        .split_whitespace()
        .skip(1)
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_merge_on_top_of_trunk_is_adopted_with_both_parents() {
    let (f, repo) = fixture(false).await;
    let trunk0 = git(&f.root, &["rev-parse", "main"]);
    let open = repo.lane_new("open", "open work", me()).await.unwrap();
    std::fs::write(Path::new(&open.lane.path).join("wip.txt"), "wip\n").unwrap();
    let feature = branch_with(
        &f.root,
        "feature",
        "main",
        &[("f1.txt", "1\n"), ("f2.txt", "2\n")],
        "main",
    );
    git(
        &f.root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge feature",
            "feature",
        ],
    );
    let merge = git(&f.root, &["rev-parse", "HEAD"]);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert!(!adopted.rebased);
    assert_eq!(
        adopted.adopted,
        std::slice::from_ref(&merge),
        "first parents only"
    );
    assert_eq!(adopted.trunk_commit_id, merge);
    assert_eq!(git(&f.root, &["rev-parse", "main"]), merge);
    assert_eq!(parents(&f.root, "main"), vec![trunk0, feature.clone()]);

    // History shows the merge as one landing; the branch's commits ride along.
    let log = repo.recent_landings(10).unwrap();
    assert_eq!(log[0].commit_id, merge);
    assert_eq!(log[0].lane, "(git)");
    assert_eq!(log[0].intent, "Merge feature");
    assert!(!log.iter().any(|l| l.commit_id == feature));
    assert!(repo.adopt().await.unwrap().adopted.is_empty());

    // Lanes open before the merge sync onto it; new landings go on top.
    repo.sync(Some("open")).await.unwrap();
    let lane_dir = Path::new(&open.lane.path);
    assert!(lane_dir.join("f1.txt").is_file() && lane_dir.join("wip.txt").is_file());
    let landed = repo.land("open").await.unwrap();
    assert_eq!(parents(&f.root, &landed.commit_id), vec![merge]);
}

#[tokio::test]
async fn a_merge_on_an_old_trunk_is_rebased_keeping_the_merged_branch() {
    let (f, repo) = fixture(false).await;
    let feature = branch_with(&f.root, "feature", "main", &[("f.txt", "f\n")], "main");
    let landed = land_edit(&repo, "docs", "README.md", "# demo\n\nmore docs\n").await;
    // The main checkout is still on the old trunk; merge there with plain git.
    git(
        &f.root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge feature",
            "feature",
        ],
    );

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert!(adopted.rebased, "{adopted:?}");
    assert_eq!(adopted.adopted.len(), 1, "{adopted:?}");
    let main = git(&f.root, &["rev-parse", "main"]);
    assert_eq!(adopted.trunk_commit_id, main);
    assert_eq!(parents(&f.root, "main"), vec![landed.commit_id, feature]);
    assert_eq!(
        git(&f.root, &["log", "-1", "--format=%s", "main"]),
        "Merge feature"
    );
    assert!(f.root.join("f.txt").is_file());
    assert!(
        std::fs::read_to_string(f.root.join("README.md"))
            .unwrap()
            .contains("more docs")
    );
    assert_eq!(git(&f.root, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn a_merge_whose_conflicts_the_user_resolved_is_adopted() {
    let (f, repo) = fixture(false).await;
    let feature = branch_with(
        &f.root,
        "feature",
        "main",
        &[("app.txt", "uno\ntwo\nthree\n")],
        "main",
    );
    let landed = land_edit(&repo, "docs", "README.md", "# demo\n\nmore docs\n").await;
    std::fs::write(f.root.join("app.txt"), "ONE\ntwo\nthree\n").unwrap();
    git(&f.root, &["commit", "--quiet", "-am", "shout"]);
    let merge = Command::new("git")
        .args(["merge", "--no-ff", "feature"])
        .current_dir(&f.root)
        .output()
        .unwrap();
    assert!(!merge.status.success(), "the merge conflicts as expected");
    std::fs::write(f.root.join("app.txt"), "ONE uno\ntwo\nthree\n").unwrap();
    git(&f.root, &["add", "app.txt"]);
    git(&f.root, &["commit", "--quiet", "--no-edit"]);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert!(adopted.rebased);
    assert_eq!(adopted.adopted.len(), 2, "shout and the merge: {adopted:?}");
    assert_eq!(
        git(
            &f.root,
            &["log", "--first-parent", "--format=%s", "-3", "main"]
        ),
        "Merge branch 'feature' into HEAD\nshout\nedit README.md"
    );
    assert_eq!(parents(&f.root, "main")[1], feature);
    assert_eq!(git(&f.root, &["rev-parse", "main~2"]), landed.commit_id);
    assert_eq!(
        git(&f.root, &["show", "main:app.txt"]),
        "ONE uno\ntwo\nthree"
    );
    assert!(git(&f.root, &["show", "main:README.md"]).contains("more docs"));
}

#[tokio::test]
async fn an_octopus_merge_is_adopted() {
    let (f, repo) = fixture(false).await;
    let a = branch_with(&f.root, "a", "main", &[("a.txt", "a\n")], "main");
    let b = branch_with(&f.root, "b", "main", &[("b.txt", "b\n")], "main");
    git(
        &f.root,
        &["merge", "--quiet", "--no-ff", "--no-edit", "a", "b"],
    );
    let merge = git(&f.root, &["rev-parse", "HEAD"]);
    assert_eq!(parents(&f.root, &merge).len(), 3);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert_eq!(adopted.adopted, std::slice::from_ref(&merge));
    assert_eq!(parents(&f.root, "main")[1..], [a, b]);
    let landed = land_edit(&repo, "next", "c.txt", "c\n").await;
    assert_eq!(parents(&f.root, &landed.commit_id), vec![merge]);
}

#[tokio::test]
async fn a_merge_on_a_checked_out_trunk_is_picked_up() {
    let (f, repo) = fixture(false).await;
    let feature = branch_with(&f.root, "feature", "main", &[("f.txt", "f\n")], "main");
    git(&f.root, &["checkout", "--quiet", "main"]);
    git(
        &f.root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge feature",
            "feature",
        ],
    );
    let merge = git(&f.root, &["rev-parse", "main"]);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert_eq!(adopted.adopted, std::slice::from_ref(&merge));
    let log = repo.recent_landings(10).unwrap();
    assert!(!log.iter().any(|l| l.commit_id == feature));
}

#[tokio::test]
async fn git_pull_with_a_merge_is_adopted_and_landing_pushes_on_top() {
    let (f, repo) = fixture(true).await;
    let theirs = f.teammate_pushes("t.txt", "t\n");
    std::fs::write(f.root.join("app.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    git(&f.root, &["commit", "--quiet", "-am", "add four"]);
    git(
        &f.root,
        &[
            "pull",
            "--quiet",
            "--no-rebase",
            "--no-edit",
            "origin",
            "main",
        ],
    );
    let merge = git(&f.root, &["rev-parse", "HEAD"]);
    assert_eq!(parents(&f.root, &merge)[1], theirs);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert_eq!(
        adopted.adopted.len(),
        2,
        "add four and the merge: {adopted:?}"
    );
    assert_eq!(adopted.trunk_commit_id, merge);

    let landed = land_edit(&repo, "a", "a.txt", "a\n").await;
    assert!(landed.push_error.is_none(), "{landed:?}");
    assert_eq!(f.origin_main(), landed.commit_id);
    assert_eq!(parents(&f.root, &landed.commit_id), vec![merge]);
}

#[tokio::test]
async fn git_pull_rebase_is_adopted() {
    let (f, repo) = fixture(true).await;
    let theirs = f.teammate_pushes("t.txt", "t\n");
    std::fs::write(f.root.join("app.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    git(&f.root, &["commit", "--quiet", "-am", "add four"]);
    git(&f.root, &["pull", "--quiet", "--rebase", "origin", "main"]);
    let head = git(&f.root, &["rev-parse", "HEAD"]);

    let adopted = repo.adopt().await.unwrap();
    assert!(adopted.pending.is_none(), "{adopted:?}");
    assert_eq!(adopted.adopted, vec![theirs.clone(), head.clone()]);
    assert_eq!(git(&f.root, &["rev-parse", "main"]), head);

    let landed = land_edit(&repo, "a", "a.txt", "a\n").await;
    assert!(landed.push_error.is_none(), "{landed:?}");
    assert_eq!(f.origin_main(), landed.commit_id);
    assert_eq!(parents(&f.root, &landed.commit_id), vec![head]);
}

#[tokio::test]
async fn an_unpushed_merge_is_rebased_onto_the_remote_when_landing() {
    let (f, repo) = fixture(true).await;
    let feature = branch_with(&f.root, "feature", "main", &[("f.txt", "f\n")], "main");
    git(
        &f.root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge feature",
            "feature",
        ],
    );
    let adopted = repo.adopt().await.unwrap();
    assert_eq!(adopted.adopted.len(), 1, "{adopted:?}");
    // A teammate pushes before our merge reaches the remote.
    let theirs = f.teammate_pushes("t.txt", "t\n");

    let landed = land_edit(&repo, "a", "a.txt", "a\n").await;
    assert!(landed.push_error.is_none(), "{landed:?}");
    assert_eq!(f.origin_main(), landed.commit_id);
    let merge = parents(&f.root, &landed.commit_id);
    assert_eq!(merge.len(), 1);
    assert_eq!(parents(&f.root, &merge[0]), vec![theirs, feature]);
    let log = repo.recent_landings(10).unwrap();
    let recorded = log.iter().find(|l| l.intent == "Merge feature").unwrap();
    assert_eq!(
        recorded.commit_id, merge[0],
        "landing record follows the rebase"
    );
    for file in ["f.txt", "t.txt", "a.txt"] {
        git(&f.root, &["cat-file", "-e", &format!("main:{file}")]);
    }
}

#[tokio::test]
async fn adding_a_remote_makes_fetch_and_push_work() {
    let (f, repo) = fixture(false).await;
    assert!(repo.remote_status().await.unwrap().remote.is_none());
    assert!(repo.push().await.is_err(), "no remote to push to yet");

    let origin = f.tmp.path().join("new-origin.git");
    git(
        f.tmp.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    let status = repo
        .add_remote(None, origin.to_str().unwrap())
        .await
        .unwrap();
    assert_eq!(status.remote.as_deref(), Some("origin"));
    assert!(status.remote_commit_id.is_none(), "nothing pushed yet");

    // A second remote with the same name is refused; bad names too.
    assert!(
        repo.add_remote(None, origin.to_str().unwrap())
            .await
            .is_err()
    );
    assert!(repo.add_remote(Some("-x".into()), "url").await.is_err());
    assert!(repo.add_remote(Some("up".into()), "  ").await.is_err());

    let pushed = repo.push().await.unwrap();
    assert!(pushed.pushed);
    assert_eq!(git(&origin, &["rev-parse", "main"]), pushed.commit_id);
}
