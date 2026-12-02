//! PR mode (`land_via = "pr"`): landing stays local, landings go to the
//! remote as squash-merged pull requests, and fetch swaps each squash commit
//! in for its local landing. A bare repo stands in for GitHub; merging a pull
//! request is simulated with `git commit-tree` there, as GitHub's squash
//! merge would do.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::config::LandVia;
use pons_core::{Actor, Provenance};
use pons_engine::{PonsRepo, PrRecord, PublishState};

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
    origin: PathBuf,
}

impl Fixture {
    fn origin_main(&self) -> String {
        git(&self.origin, &["rev-parse", "main"])
    }

    /// What GitHub does on "squash and merge": one commit on main with the
    /// branch's tree (`main` must not have moved) and the given message.
    fn squash_merge(&self, branch: &str, message: &str) -> String {
        let tree = git(&self.origin, &["rev-parse", &format!("{branch}^{{tree}}")]);
        let squash = git(
            &self.origin,
            &["commit-tree", &tree, "-p", "main", "-m", message],
        );
        git(&self.origin, &["update-ref", "refs/heads/main", &squash]);
        squash
    }

    /// A teammate's commit straight onto the remote's main.
    fn teammate_pushes(&self, file: &str, text: &str) {
        let clone = self.tmp.path().join(format!("teammate-{file}"));
        git(
            self.tmp.path(),
            &[
                "clone",
                "--quiet",
                self.origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(clone.join(file), text).unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", &format!("add {file}")]);
        git(&clone, &["push", "--quiet", "origin", "main"]);
    }
}

async fn fixture() -> (Fixture, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\ntwo\nthree\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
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
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    let status = repo
        .set_authority_with(None, None, Some(LandVia::Pr))
        .await
        .unwrap();
    assert_eq!(status.land_via, LandVia::Pr);
    (Fixture { tmp, root, origin }, repo)
}

fn me() -> Provenance {
    Provenance {
        actor: Actor::agent("claude", Some("claude-opus-5-5".into())),
        thread: Some("https://example.com/thread/1".into()),
    }
}

async fn land_new(repo: &PonsRepo, lane: &str, file: &str, text: &str) -> pons_engine::LandOutcome {
    let view = repo
        .lane_new(lane, &format!("edit {file}"), me())
        .await
        .unwrap();
    std::fs::write(Path::new(&view.lane.path).join(file), text).unwrap();
    repo.land(lane).await.unwrap()
}

/// Push the next landing's branch and squash-merge it "on GitHub", the way
/// `pons publish` would ask `gh` to. Returns the squash commit.
async fn publish_next(f: &Fixture, repo: &PonsRepo, number: u64) -> String {
    let status = repo.publish_status(false).await.unwrap();
    let next = status.landings.first().expect("something to publish");
    let pushed = repo.publish_branch(&next.change_id).await.unwrap();
    assert_eq!(
        git(&f.origin, &["rev-parse", &pushed.branch]),
        next.commit_id,
        "the PR branch holds exactly the landing"
    );
    repo.record_pr(
        &next.change_id,
        Some(PrRecord {
            number,
            url: format!("https://github.com/o/r/pull/{number}"),
            branch: pushed.branch.clone(),
            head_commit: pushed.commit_id.clone(),
            state: PublishState::ChecksPending,
            detail: None,
            merged_commit: None,
            updated_at: 0,
        }),
    )
    .unwrap();
    let (subject, body) = next.message.split_once("\n\n").unwrap();
    f.squash_merge(&pushed.branch, &format!("{subject} (#{number})\n\n{body}"))
}

#[tokio::test]
async fn landing_in_pr_mode_stays_local() {
    let (f, repo) = fixture().await;
    let before = f.origin_main();
    let landed = land_new(&repo, "a", "a.txt", "a\n").await;
    assert!(landed.publish_pending);
    assert!(landed.pushed_to.is_none() && landed.push_error.is_none());
    assert_eq!(f.origin_main(), before, "main on the remote is untouched");
    assert_eq!(git(&f.root, &["rev-parse", "main"]), landed.commit_id);

    let status = repo.publish_status(false).await.unwrap();
    assert_eq!(status.landings.len(), 1);
    assert_eq!(status.landings[0].change_id, landed.change_id);
    assert_eq!(status.landings[0].state, PublishState::Unpublished);
    assert!(status.landings[0].message.contains("Pons-Change: "));

    let log = repo.log(5).await.unwrap();
    assert_eq!(log[0].published, Some(false));
    assert_eq!(log[0].publish_state, Some(PublishState::Unpublished));

    // Only the oldest landing can be published.
    assert!(repo.publish_branch("nope").await.is_err());
}

#[tokio::test]
async fn a_squash_merged_landing_is_adopted_with_its_provenance() {
    let (f, repo) = fixture().await;
    let landed = land_new(&repo, "a", "a.txt", "a\n").await;
    let squash = publish_next(&f, &repo, 1).await;

    let fetched = repo.fetch().await.unwrap();
    assert_eq!(fetched.adopted.len(), 1, "{fetched:?}");
    assert_eq!(fetched.adopted[0].change_id, landed.change_id);
    assert_eq!(fetched.adopted[0].commit_id, squash);
    assert_eq!(fetched.rebased, 0);
    assert_eq!(
        git(&f.root, &["rev-parse", "main"]),
        squash,
        "trunk is the squash commit"
    );
    assert_eq!(fetched.status.ahead, 0);
    assert_eq!(fetched.status.behind, 0);

    // Same landing (change id, lane, actor), new commit.
    let log = repo.log(5).await.unwrap();
    assert_eq!(log[0].landing.change_id, landed.change_id);
    assert_eq!(log[0].landing.commit_id, squash);
    assert_eq!(log[0].landing.lane, "a");
    assert_eq!(log[0].published, Some(true));
    assert_eq!(log[0].publish_state, Some(PublishState::Merged));
    assert_eq!(log[0].pr_number, Some(1));
    assert_eq!(
        log.iter()
            .filter(|l| l.landing.change_id == landed.change_id)
            .count(),
        1,
        "not recorded twice"
    );
    let why = repo.why("a.txt", Some(1), None).await.unwrap();
    let hunk = &why.hunks[0];
    assert_eq!(hunk.commit_id, squash);
    assert_eq!(hunk.change_id.as_deref(), Some(landed.change_id.as_str()));
    assert_eq!(hunk.lane.as_deref(), Some("a"));
    assert_eq!(hunk.actor.as_deref(), Some("agent:claude@claude-opus-5-5"));
    assert!(
        repo.publish_status(false)
            .await
            .unwrap()
            .landings
            .is_empty()
    );
    assert_eq!(
        repo.pr_record(&landed.change_id)
            .unwrap()
            .unwrap()
            .merged_commit,
        Some(squash)
    );

    // The lane continues on the squash commit, with nothing stray in it.
    let lane = repo.lane("a").await.unwrap();
    assert!(lane.on_trunk_tip);
    assert!(lane.files.is_empty(), "{:?}", lane.files);
}

#[tokio::test]
async fn landings_publish_serially_and_lanes_come_along() {
    let (f, repo) = fixture().await;
    let first = land_new(&repo, "a", "a.txt", "a\n").await;
    let second = land_new(&repo, "b", "b.txt", "b\n").await;
    // Unlanded work in lane a, on the old first landing.
    let a = repo.lane("a").await.unwrap();
    std::fs::write(Path::new(&a.lane.path).join("wip.txt"), "wip\n").unwrap();

    let status = repo.publish_status(false).await.unwrap();
    let order: Vec<&str> = status
        .landings
        .iter()
        .map(|l| l.change_id.as_str())
        .collect();
    assert_eq!(order, [first.change_id.as_str(), second.change_id.as_str()]);

    let s1 = publish_next(&f, &repo, 1).await;
    let fetched = repo.fetch().await.unwrap();
    assert_eq!(fetched.adopted.len(), 1);
    assert_eq!(
        fetched.rebased, 1,
        "the second landing moves onto the squash commit"
    );
    let trunk = git(&f.root, &["rev-parse", "main"]);
    assert_eq!(git(&f.root, &["rev-parse", "main^"]), s1);
    let status = repo.publish_status(false).await.unwrap();
    assert_eq!(status.landings.len(), 1);
    assert_eq!(status.landings[0].change_id, second.change_id);
    assert_eq!(status.landings[0].commit_id, trunk);
    assert_eq!(
        git(
            &f.root,
            &[
                "show",
                "-s",
                "--format=%(trailers:key=Pons-Change,valueonly)",
                &trunk
            ]
        ),
        second.change_id
    );

    // Lane a's unlanded work now sits on the squash commit.
    let a = repo.lane("a").await.unwrap();
    assert_eq!(a.files.len(), 1);
    assert_eq!(a.files[0].path, "wip.txt");
    assert_eq!(
        git(Path::new(&a.lane.path), &["rev-parse", "HEAD"]),
        s1,
        "the lane's git HEAD follows"
    );
    // Lane b sits on trunk (its landing, rebased).
    assert!(repo.lane("b").await.unwrap().on_trunk_tip);

    let s2 = publish_next(&f, &repo, 2).await;
    let fetched = repo.fetch().await.unwrap();
    assert_eq!(fetched.adopted.len(), 1);
    assert_eq!(git(&f.root, &["rev-parse", "main"]), s2);
    assert!(
        repo.publish_status(false)
            .await
            .unwrap()
            .landings
            .is_empty()
    );
    let log = repo.log(10).await.unwrap();
    let commits: Vec<(&str, &str)> = log
        .iter()
        .map(|l| (l.landing.change_id.as_str(), l.landing.commit_id.as_str()))
        .collect();
    assert!(commits.contains(&(first.change_id.as_str(), s1.as_str())));
    assert!(commits.contains(&(second.change_id.as_str(), s2.as_str())));
    assert!(repo.lane("b").await.unwrap().on_trunk_tip);
}

#[tokio::test]
async fn squash_commits_are_recognized_by_tree_without_trailers() {
    let (f, repo) = fixture().await;
    let landed = land_new(&repo, "a", "a.txt", "a\n").await;
    let status = repo.publish_status(false).await.unwrap();
    let pushed = repo
        .publish_branch(&status.landings[0].change_id)
        .await
        .unwrap();
    // Someone edited the message on GitHub and dropped the trailers.
    let squash = f.squash_merge(&pushed.branch, "edit a.txt (#7)");
    let fetched = repo.fetch().await.unwrap();
    assert_eq!(fetched.adopted.len(), 1, "{fetched:?}");
    assert_eq!(git(&f.root, &["rev-parse", "main"]), squash);
    assert_eq!(
        repo.log(5).await.unwrap()[0].landing.change_id,
        landed.change_id
    );
}

#[tokio::test]
async fn a_merge_after_the_remote_moved_is_still_adopted() {
    let (f, repo) = fixture().await;
    let landed = land_new(&repo, "a", "a.txt", "a\n").await;
    let status = repo.publish_status(false).await.unwrap();
    let next = &status.landings[0];
    let pushed = repo.publish_branch(&next.change_id).await.unwrap();
    // A teammate's PR merges first; GitHub squashes ours on top of it.
    f.teammate_pushes("t.txt", "t\n");
    let (subject, body) = next.message.split_once("\n\n").unwrap();
    let squash = {
        let work = f.tmp.path().join("merge");
        git(
            f.tmp.path(),
            &[
                "clone",
                "--quiet",
                f.origin.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        git(&work, &["fetch", "--quiet", "origin", &pushed.branch]);
        git(&work, &["cherry-pick", "--no-commit", "FETCH_HEAD"]);
        git(
            &work,
            &[
                "commit",
                "--quiet",
                "-m",
                &format!("{subject} (#3)\n\n{body}"),
            ],
        );
        git(&work, &["push", "--quiet", "origin", "HEAD:main"]);
        git(&work, &["rev-parse", "HEAD"])
    };

    let fetched = repo.fetch().await.unwrap();
    assert_eq!(fetched.adopted.len(), 1, "{fetched:?}");
    assert_eq!(git(&f.root, &["rev-parse", "main"]), squash);
    assert!(
        repo.publish_status(false)
            .await
            .unwrap()
            .landings
            .is_empty()
    );
    let log = repo.log(10).await.unwrap();
    assert!(
        log.iter().any(|l| l.landing.lane == "(remote)"),
        "the teammate's commit is recorded"
    );
    assert_eq!(
        log.iter()
            .find(|l| l.landing.change_id == landed.change_id)
            .unwrap()
            .landing
            .commit_id,
        squash
    );
    let lane = repo.lane("a").await.unwrap();
    assert!(lane.on_trunk_tip);
    assert!(lane.files.is_empty(), "{:?}", lane.files);
}
