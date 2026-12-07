//! Checks, the land gate, `why` and `review`, against real git repos.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, CheckStatus, Provenance};
use pons_engine::{Error, PonsRepo, run_checks};

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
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
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repo whose trunk has `pons.toml` with the given contents.
async fn fixture(pons_toml: &str) -> (Fixture, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\ntwo\n").unwrap();
    std::fs::write(root.join("pons.toml"), pons_toml).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    (Fixture { tmp, root }, repo)
}

fn agent(name: &str) -> Provenance {
    Provenance {
        actor: Actor::agent(name, Some("claude-opus-5-5".into())),
        thread: Some(format!("t3code:thread/{name}")),
    }
}

/// Plan, run and record in one go, like `pons test`.
async fn test(repo: &PonsRepo, lane: &str) -> pons_engine::TestOutcome {
    let plan = repo.check_plan(lane).await.unwrap();
    assert!(
        plan.workdir.join("app.txt").is_file(),
        "checks run in a checkout of the change"
    );
    let results = run_checks(&plan);
    let outcome = repo.record_checks(&plan, &results).unwrap();
    assert!(!plan.workdir.exists(), "checkout is cleaned up");
    outcome
}

const GATED: &str = "[land]\nrequire_checks = true\n\n[[check]]\nname = \"has-three\"\nrun = \"grep -q three app.txt && echo \\\"lane=$PONS_LANE\\\"\"\n";

#[tokio::test]
async fn gate_requires_passing_checks_on_the_exact_change() {
    let (f, repo) = fixture(GATED).await;
    let lane = repo
        .lane_new("a", "add line three", agent("a"))
        .await
        .unwrap();
    let lane_dir = PathBuf::from(&lane.lane.path);

    std::fs::write(lane_dir.join("app.txt"), "one\ntwo\nTHREE?\n").unwrap();
    assert!(matches!(
        repo.land("a").await,
        Err(Error::ChecksRequired(_))
    ));

    let outcome = test(&repo, "a").await;
    assert!(!outcome.passed);
    assert_eq!(outcome.results[0].status, CheckStatus::Fail);
    assert!(matches!(
        repo.land("a").await,
        Err(Error::ChecksRequired(_))
    ));

    std::fs::write(lane_dir.join("app.txt"), "one\ntwo\nthree\n").unwrap();
    let outcome = test(&repo, "a").await;
    assert!(outcome.passed, "{:?}", outcome.results);
    assert!(
        outcome.results[0].output.contains("lane=a"),
        "env reaches checks"
    );

    // Editing after testing invalidates the result.
    std::fs::write(lane_dir.join("app.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    assert!(matches!(
        repo.land("a").await,
        Err(Error::ChecksRequired(_))
    ));
    std::fs::write(lane_dir.join("app.txt"), "one\ntwo\nthree\n").unwrap();

    // Same tree on the same trunk: the earlier pass still counts.
    let review = repo.review("a").await.unwrap();
    assert!(review.ready, "{:?}", review.blockers);
    let landed = repo.land("a").await.unwrap();
    let message = git(&f.root, &["log", "-1", "--format=%B", &landed.commit_id]);
    assert!(message.contains("Pons-Check: has-three pass"), "{message}");
}

#[tokio::test]
async fn moving_trunk_invalidates_results() {
    let (_f, repo) = fixture(GATED).await;
    let a = repo.lane_new("a", "a", agent("a")).await.unwrap();
    let b = repo.lane_new("b", "b", agent("b")).await.unwrap();
    std::fs::write(
        PathBuf::from(&a.lane.path).join("app.txt"),
        "one\ntwo\nthree\n",
    )
    .unwrap();
    std::fs::write(PathBuf::from(&b.lane.path).join("b.txt"), "b\n").unwrap();
    assert!(test(&repo, "a").await.passed);
    // b's check needs app.txt to contain "three", which only a provides.
    assert!(!test(&repo, "b").await.passed);
    repo.land("a").await.unwrap();

    let review = repo.review("b").await.unwrap();
    assert!(!review.ready);
    assert!(
        review.blockers.iter().any(|b| b.contains("behind trunk")),
        "{:?}",
        review.blockers
    );
    let err = repo.land("b").await.unwrap_err();
    assert!(err.to_string().contains("behind trunk"), "{err}");

    repo.sync(Some("b")).await.unwrap();
    assert!(test(&repo, "b").await.passed);
    repo.land("b").await.unwrap();
}

#[tokio::test]
async fn agent_checks_need_a_verdict() {
    let tmp_scripts = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let path = tmp_scripts.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        path.to_string_lossy().into_owned()
    };
    // A fake testing agent: reads the prompt, looks at the checkout, gives a verdict.
    let good = script(
        "good-agent",
        "case \"$1\" in *'add line three'*) ;; *) echo 'no intent in prompt'; exit 1;; esac\n\
         grep -q three app.txt && echo 'PONS-VERDICT: pass - line three is there' || echo 'PONS-VERDICT: fail - missing'",
    );
    let silent = script("silent-agent", "echo 'looks fine to me'");
    let slow = script("slow-agent", "sleep 30");
    let toml = format!(
        "[[check]]\nname = \"tester\"\nagent_command = [\"{good}\", \"{{prompt}}\"]\n\n\
         [[check]]\nname = \"silent\"\nagent_command = [\"{silent}\", \"{{prompt}}\"]\n\n\
         [[check]]\nname = \"slow\"\nagent_command = [\"{slow}\", \"{{prompt}}\"]\ntimeout_secs = 1\n\n\
         [[check]]\nname = \"missing-tool\"\nrun = \"definitely-not-a-command-pons\"\n"
    );
    let (_f, repo) = fixture(&toml).await;
    let lane = repo
        .lane_new("a", "add line three", agent("a"))
        .await
        .unwrap();
    std::fs::write(
        PathBuf::from(&lane.lane.path).join("app.txt"),
        "one\ntwo\nthree\n",
    )
    .unwrap();

    let started = std::time::Instant::now();
    let outcome = test(&repo, "a").await;
    assert!(
        started.elapsed().as_secs() < 20,
        "timeout must stop the slow agent"
    );
    let by_name = |n: &str| outcome.results.iter().find(|r| r.name == n).unwrap();
    assert_eq!(
        by_name("tester").status,
        CheckStatus::Pass,
        "{:?}",
        by_name("tester")
    );
    assert_eq!(by_name("tester").summary, "line three is there");
    assert_eq!(by_name("silent").status, CheckStatus::Error);
    assert!(by_name("silent").summary.contains("PONS-VERDICT"));
    assert_eq!(by_name("slow").status, CheckStatus::Error);
    assert!(by_name("slow").summary.contains("timed out"));
    assert_eq!(by_name("missing-tool").status, CheckStatus::Fail);
    assert!(!outcome.passed);

    // Not gated (no require_checks), so landing still works.
    repo.land("a").await.unwrap();
}

#[tokio::test]
async fn why_attributes_landed_unlanded_and_plain_git_lines() {
    let (f, repo) = fixture("").await;
    let lane = repo
        .lane_new("a", "add line three", agent("a"))
        .await
        .unwrap();
    let lane_dir = PathBuf::from(&lane.lane.path);
    std::fs::write(lane_dir.join("app.txt"), "one\ntwo\nthree\n").unwrap();
    repo.land("a").await.unwrap();

    let why = repo.why("app.txt", None, None).await.unwrap();
    assert_eq!(why.hunks.len(), 2, "{:?}", why.hunks);
    assert_eq!(why.hunks[0].source, "git");
    assert_eq!(why.hunks[0].intent, "initial");
    assert_eq!((why.hunks[0].start_line, why.hunks[0].end_line), (1, 2));
    assert_eq!(why.hunks[1].source, "landed");
    assert_eq!(why.hunks[1].intent, "add line three");
    assert_eq!(
        why.hunks[1].actor.as_deref(),
        Some("agent:a@claude-opus-5-5")
    );
    assert_eq!(why.hunks[1].thread.as_deref(), Some("t3code:thread/a"));

    // Unlanded edits in a lane are attributed to the lane.
    repo.lane_describe("a", "add line four").await.unwrap();
    std::fs::write(lane_dir.join("app.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    let why = repo.why("app.txt", Some(4), Some("a")).await.unwrap();
    assert_eq!(why.hunks.len(), 1);
    assert_eq!(why.hunks[0].source, "unlanded");
    assert_eq!(why.hunks[0].intent, "add line four");
    assert_eq!(why.hunks[0].lines, ["four"]);

    // Provenance survives losing .pons: trailers in the commit still say who.
    drop(repo);
    std::fs::remove_dir_all(f.root.join(".pons")).unwrap();
    std::fs::remove_dir_all(f.root.join(".jj")).unwrap();
    let repo = PonsRepo::init(&f.root).await.unwrap();
    let why = repo.why("app.txt", Some(3), None).await.unwrap();
    assert_eq!(why.hunks[0].source, "landed");
    assert_eq!(
        why.hunks[0].actor.as_deref(),
        Some("agent:a@claude-opus-5-5")
    );
    assert_eq!(why.hunks[0].lane.as_deref(), Some("a"));

    assert!(repo.why("../etc/passwd", None, None).await.is_err());
    assert!(repo.why("nope.txt", None, None).await.is_err());
    let _ = &f.tmp;
}

#[tokio::test]
async fn testing_needs_checks_and_no_conflicts() {
    let (_f, repo) = fixture("").await;
    let a = repo.lane_new("a", "a", agent("a")).await.unwrap();
    let err = repo.check_plan("a").await.unwrap_err();
    assert!(err.to_string().contains("no changes to test"), "{err}");
    std::fs::write(PathBuf::from(&a.lane.path).join("x.txt"), "x\n").unwrap();
    let err = repo.check_plan("a").await.unwrap_err();
    assert!(err.to_string().contains("no checks configured"), "{err}");

    // A lane that adds the first pons.toml can test with it.
    let lane = repo.lane_new("b", "b", agent("b")).await.unwrap();
    std::fs::write(
        PathBuf::from(&lane.lane.path).join("pons.toml"),
        "[[check]]\nname = \"ok\"\nrun = \"true\"\n",
    )
    .unwrap();
    let outcome = test(&repo, "b").await;
    assert!(outcome.passed);
    assert_eq!(outcome.config_source, "lane");
}
