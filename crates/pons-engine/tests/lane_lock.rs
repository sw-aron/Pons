//! Everything that rewrites a lane's files holds the lane's lock (shared)
//! while it does, so a cleanup (which takes it alone for its last check and
//! moves) never runs in between: fetching, adopting git's changes, syncing,
//! landing, unlanding and undoing, including lanes those move along.

// Drives git in temp dirs with Unix paths, like the bridge tests.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, Once};
use std::time::Duration;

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

fn me() -> Provenance {
    Provenance {
        actor: Actor::agent("claude", None),
        thread: None,
    }
}

/// Every lane write seen: (repo root, lane, whether its lock was held).
static WRITES: Mutex<Vec<(PathBuf, String, bool)>> = Mutex::new(Vec::new());

fn watch_lane_writes() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        pons_engine::set_lane_write_probe(Some(Box::new(|root, lane| {
            // A cleanup could take the lock right now if nothing held it.
            let free = pons_engine::reserve_lane(root, lane, Duration::ZERO)
                .unwrap()
                .is_some();
            WRITES
                .lock()
                .unwrap()
                .push((root.to_path_buf(), lane.to_owned(), !free));
        })));
    });
}

/// The lane writes seen in `root` since the last call, as (lane, held).
fn writes(root: &Path) -> Vec<(String, bool)> {
    let mut all = WRITES.lock().unwrap();
    let (mine, rest): (Vec<_>, Vec<_>) = all.drain(..).partition(|(r, _, _)| r == root);
    *all = rest;
    mine.into_iter()
        .map(|(_, lane, held)| (lane, held))
        .collect()
}

fn assert_held(root: &Path, what: &str, lanes: &[&str]) {
    let seen = writes(root);
    for lane in lanes {
        assert!(
            seen.iter().any(|(l, _)| l == lane),
            "{what}: lane {lane} wasn't rewritten: {seen:?}"
        );
    }
    assert!(
        seen.iter().all(|(_, held)| *held),
        "{what} rewrote a lane without its lock: {seen:?}"
    );
}

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
}

async fn fixture(with_remote: bool) -> (Fixture, PonsRepo) {
    watch_lane_writes();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let origin = tmp.path().join("origin.git");
    if with_remote {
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
    }
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    let root = repo.root().to_path_buf();
    (Fixture { tmp, root, origin }, repo)
}

impl Fixture {
    fn teammate_pushes(&self, file: &str) {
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
        std::fs::write(clone.join(file), "theirs\n").unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", "teammate"]);
        git(&clone, &["push", "--quiet", "origin", "main"]);
    }
}

async fn lane_with(repo: &PonsRepo, name: &str, file: &str) -> PathBuf {
    let view = repo.lane_new(name, name, me()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    std::fs::write(path.join(file), format!("{name}\n")).unwrap();
    path
}

#[tokio::test]
async fn fetching_rebases_lanes_only_while_holding_their_locks() {
    let (f, repo) = fixture(true).await;
    repo.set_authority(Some(Authority::Local), None)
        .await
        .unwrap();
    // A finished lane (cleanup's kind) and an open one, both on our unpushed
    // landing, which the remote's new commit makes diverge.
    lane_with(&repo, "done", "done.txt").await;
    repo.land("done").await.unwrap();
    let open = lane_with(&repo, "open", "open.txt").await;
    f.teammate_pushes("theirs.txt");
    writes(&f.root);

    // Under git authority, fetching rebases our landing onto theirs and
    // moves both lanes along.
    repo.set_authority(Some(Authority::Git), None)
        .await
        .unwrap();
    let fetched = repo.fetch().await.unwrap();
    assert!(!fetched.diverged, "{fetched:?}");
    assert!(open.join("theirs.txt").is_file(), "the lane moved");
    assert_held(&f.root, "fetch", &["done", "open"]);
}

#[tokio::test]
async fn adopting_a_trunk_moved_outside_pons_holds_the_lanes_it_moves() {
    let (f, repo) = fixture(false).await;
    lane_with(&repo, "done", "done.txt").await;
    repo.land("done").await.unwrap();
    writes(&f.root);
    // Trunk's tip re-authored with plain git (same tree and parent) and
    // the branch moved there: Pons follows it, carrying the lane along.
    let old = git(&f.root, &["rev-parse", "main"]);
    let tree = git(&f.root, &["rev-parse", "main^{tree}"]);
    let new = git(
        &f.root,
        &[
            "commit-tree",
            &tree,
            "-p",
            &format!("{old}^"),
            "-m",
            "reworded",
        ],
    );
    git(&f.root, &["checkout", "--quiet", "--detach"]);
    git(&f.root, &["update-ref", "refs/heads/main", &new]);
    repo.adopt().await.unwrap();
    assert_held(&f.root, "adopt", &["done"]);
}

#[tokio::test]
async fn syncing_landing_unlanding_and_undoing_hold_the_lane() {
    let (f, repo) = fixture(false).await;
    let work = lane_with(&repo, "work", "work.txt").await;
    lane_with(&repo, "other", "other.txt").await;
    repo.land("other").await.unwrap();
    repo.sync(Some("work")).await.unwrap();
    assert!(work.join("other.txt").is_file());
    assert_held(&f.root, "sync", &["work"]);

    std::fs::write(work.join("work.txt"), "changed\n").unwrap();
    repo.lane("work").await.unwrap();
    repo.undo("work", None).await.unwrap();
    assert_held(&f.root, "undo", &["work"]);

    let landed = repo.land("work").await.unwrap();
    assert_held(&f.root, "land", &["work"]);
    repo.unland("work", &landed.change_id).await.unwrap();
    assert_held(&f.root, "unland", &["work"]);
}
