//! `publish` end to end against a fake `gh` that plays GitHub: pull requests
//! on a bare origin, a check rollup the test controls, branch rules that
//! require a check, and squash merges done with `git commit-tree` the way
//! GitHub does them. Covers #196 (never merge before required checks pass;
//! a refusal for pending checks is waiting, not blocked) and #165 (a batch
//! of landings in one pull request, adopted by every landing).

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use pons_core::config::LandVia;
use pons_core::{Actor, Provenance};
use pons_engine::PonsRepo;

const FAKE_GH: &str = r#"#!/bin/sh
set -eu
D="$FAKE_GH_DIR"
echo "$1 $2" >> "$D/calls"
case "$1 $2" in
  'pr create')
    shift 2
    while [ $# -gt 0 ]; do
      case "$1" in
        --head) head="$2"; shift 2 ;;
        --body) body="$2"; shift 2 ;;
        *) shift ;;
      esac
    done
    n=$(( $(cat "$D/next" 2>/dev/null || echo 0) + 1 ))
    echo "$n" > "$D/next"
    echo "$head" > "$D/pr-$n.branch"
    printf '%s' "$body" > "$D/pr-$n.body"
    echo "https://github.com/o/r/pull/$n" ;;
  'pr view')
    if [ -f "$D/pr-$3.merged" ]; then echo '{"state":"MERGED","statusCheckRollup":[]}'; else cat "$D/view"; fi ;;
  'pr merge')
    n="$3"; shift 3
    while [ $# -gt 0 ]; do
      case "$1" in
        --subject) subject="$2"; shift 2 ;;
        --body) body="$2"; shift 2 ;;
        --match-head-commit) head="$2"; shift 2 ;;
        *) shift ;;
      esac
    done
    if [ -f "$D/refuse" ]; then
      echo "X Pull request #$n is not mergeable: the base branch policy prohibits the merge." >&2
      exit 1
    fi
    branch=$(cat "$D/pr-$n.branch")
    test "$(git -C "$ORIGIN" rev-parse "$branch")" = "$head" || { echo 'head moved' >&2; exit 1; }
    tree=$(git -C "$ORIGIN" rev-parse "$branch^{tree}")
    squash=$(git -C "$ORIGIN" -c user.name=GitHub -c user.email=noreply@github.com \
      commit-tree "$tree" -p main -m "$subject" -m "$body")
    git -C "$ORIGIN" update-ref refs/heads/main "$squash"
    touch "$D/pr-$n.merged" ;;
  'api repos/{owner}/{repo}/rules/branches/main')
    echo '[{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"quick checks"}]}}]' ;;
  'api repos/{owner}/{repo}/branches/main') echo '{"name":"main","protected":true}' ;;
  'pr edit'|'pr close') ;;
  *) echo "fake gh: unexpected $*" >&2; exit 1 ;;
esac
"#;

// In a child process: PONS_HOME, the fake gh and git identity are set
// without mutating this process's environment.
#[test]
fn publish_waits_for_required_checks_and_batches_landings() {
    const CHILD: &str = "PONS_TEST_PUBLISH_FLOW_CHILD";
    if std::env::var_os(CHILD).is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(exercise());
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("gh");
    std::fs::write(&fake, FAKE_GH).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let state = home.path().join("gh-state");
    std::fs::create_dir(&state).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "publish::tests::flow::publish_waits_for_required_checks_and_batches_landings",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("PONS_HOME", home.path())
        .env("PONS_DAEMON", "off")
        .env("PONS_GH", &fake)
        .env("FAKE_GH_DIR", &state)
        .env("ORIGIN", home.path().join("origin.git"))
        .env("PONS_TEST_FORBID_REAL_AGENTS", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for key in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
    ] {
        command.env_remove(key);
    }
    for (key, value) in [
        ("GIT_AUTHOR_NAME", "Test"),
        ("GIT_AUTHOR_EMAIL", "test@example.com"),
        ("GIT_COMMITTER_NAME", "Test"),
        ("GIT_COMMITTER_EMAIL", "test@example.com"),
    ] {
        command.env(key, value);
    }
    let out = command.output().unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn env_path(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).unwrap())
}

fn run(name: &str, status: &str, conclusion: &str) -> Value {
    serde_json::json!({"__typename": "CheckRun", "name": name, "status": status,
                       "conclusion": conclusion, "completedAt": "2026-12-04T10:00:00Z"})
}

/// What `gh pr view` reports for an open pull request.
fn set_view(merge: &str, rollup: Value) {
    let view = serde_json::json!({
        "state": "OPEN", "mergeStateStatus": merge, "reviewDecision": "",
        "statusCheckRollup": rollup,
    });
    std::fs::write(env_path("FAKE_GH_DIR").join("view"), view.to_string()).unwrap();
}

fn calls() -> String {
    std::fs::read_to_string(env_path("FAKE_GH_DIR").join("calls")).unwrap_or_default()
}

async fn land(repo: &PonsRepo, lane: &str) -> String {
    let me = Provenance {
        actor: Actor::agent("claude", Some("claude-opus-5-5".into())),
        thread: None,
    };
    let view = repo
        .lane_new(lane, &format!("Add {lane}"), me)
        .await
        .unwrap();
    std::fs::write(Path::new(&view.lane.path).join(format!("{lane}.txt")), lane).unwrap();
    repo.land(lane).await.unwrap().change_id
}

async fn exercise() {
    let home = env_path("PONS_HOME");
    let origin = env_path("ORIGIN");
    let root = home.join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    git(
        &home,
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
    let base = git(&root, &["rev-parse", "main"]);
    {
        let mut repo = PonsRepo::init(&root).await.unwrap();
        repo.set_lanes_dir(&home.join("lanes")).unwrap();
        repo.set_authority_with(None, None, Some(LandVia::Pr))
            .await
            .unwrap();
    }
    let repo = PonsRepo::open(&root).unwrap();
    let a = land(&repo, "a").await;
    let b = land(&repo, "b").await;
    let c = land(&repo, "c").await;
    let options = PublishOptions::default();

    // #196: only Pons's own check has reported; the workflow's required
    // check isn't queued yet and GitHub says BLOCKED. Wait; don't merge.
    set_view(
        "BLOCKED",
        serde_json::json!([run("pons test (mac)", "COMPLETED", "SUCCESS")]),
    );
    let out = publish(&root, &options).await.unwrap();
    assert!(out.waiting && out.failed.is_none() && !out.done, "{out:?}");
    assert_eq!(out.actions[0].action, "opened_pr");
    assert_eq!(
        out.actions[0].batch,
        [a.clone(), b.clone(), c.clone()],
        "one PR for all three"
    );
    let last = out.actions.last().unwrap();
    assert_eq!(last.action, "checks_pending");
    assert_eq!(
        last.detail.as_deref(),
        Some("waiting for required checks to start: quick checks")
    );
    assert!(!calls().contains("pr merge"), "{}", calls());
    assert_eq!(calls().matches("pr create").count(), 1);
    let status = publish_status(&root).await.unwrap();
    assert_eq!(status.landings.len(), 3);
    for l in &status.landings {
        assert_eq!(l.state, PublishState::ChecksPending);
        assert_eq!(l.pr.as_ref().map(|p| p.number), Some(1));
    }
    let branch = std::fs::read_to_string(env_path("FAKE_GH_DIR").join("pr-1.branch")).unwrap();
    assert!(branch.trim().starts_with("pons/batch-"), "{branch}");
    let pr_body = std::fs::read_to_string(env_path("FAKE_GH_DIR").join("pr-1.body")).unwrap();
    for change in [&a, &b, &c] {
        assert!(
            pr_body.contains(&format!("Pons-Change: {change}")),
            "{pr_body}"
        );
    }

    // The checks passed, but GitHub's merge rules lag: a refusal for
    // pending checks goes back to waiting, not blocked.
    let passed = serde_json::json!([
        run("pons test (mac)", "COMPLETED", "SUCCESS"),
        run("quick checks", "COMPLETED", "SUCCESS")
    ]);
    set_view("CLEAN", passed.clone());
    std::fs::write(env_path("FAKE_GH_DIR").join("refuse"), "").unwrap();
    let out = publish(&root, &options).await.unwrap();
    assert!(out.waiting && out.failed.is_none(), "{out:?}");
    assert_eq!(out.actions.last().unwrap().action, "checks_pending");
    assert!(calls().contains("pr merge"));
    let status = publish_status(&root).await.unwrap();
    assert!(
        status
            .landings
            .iter()
            .all(|l| l.state == PublishState::ChecksPending)
    );

    // Mergeable: one squash commit on the remote, adopted by all three.
    std::fs::remove_file(env_path("FAKE_GH_DIR").join("refuse")).unwrap();
    let out = publish(&root, &options).await.unwrap();
    assert!(out.done && out.merged == 1, "{out:?}");
    let squash = git(&origin, &["rev-parse", "main"]);
    assert_eq!(
        git(&origin, &["rev-parse", "main^"]),
        base,
        "exactly one commit"
    );
    let message = git(&origin, &["show", "-s", "--format=%B", "main"]);
    assert!(message.contains("(#1)"), "{message}");
    for change in [&a, &b, &c] {
        assert!(
            message.contains(&format!("Pons-Change: {change}")),
            "{message}"
        );
    }
    assert_eq!(
        git(&root, &["rev-parse", "main"]),
        squash,
        "no empty duplicates"
    );
    let log = repo.log(10).await.unwrap();
    for change in [&a, &b, &c] {
        let entry = log.iter().find(|l| &l.landing.change_id == change).unwrap();
        assert_eq!(entry.landing.commit_id, squash);
        assert_eq!(entry.publish_state, Some(PublishState::Merged));
    }

    // batch = 1: one pull request (and one squash commit) per landing.
    let d = land(&repo, "d").await;
    let e = land(&repo, "e").await;
    let one = PublishOptions {
        batch: 1,
        ..PublishOptions::default()
    };
    let out = publish(&root, &one).await.unwrap();
    assert!(out.done && out.merged == 2, "{out:?}");
    assert!(out.actions.iter().all(|a| a.batch.is_empty()));
    let subjects = git(&origin, &["log", "--format=%s", &format!("{squash}..main")]);
    assert_eq!(subjects, "Add e (#3)\nAdd d (#2)");
    let log = repo.log(10).await.unwrap();
    for (change, n) in [(&d, "main^"), (&e, "main")] {
        let entry = log.iter().find(|l| &l.landing.change_id == change).unwrap();
        assert_eq!(entry.landing.commit_id, git(&origin, &["rev-parse", n]));
    }

    // A batch that fails its checks stops there...
    let f = land(&repo, "f").await;
    let g = land(&repo, "g").await;
    set_view(
        "BLOCKED",
        serde_json::json!([run("quick checks", "COMPLETED", "FAILURE")]),
    );
    let out = publish(&root, &options).await.unwrap();
    assert!(out.failed.is_some(), "{out:?}");
    let failed = out.actions.last().unwrap();
    assert_eq!(failed.action, "checks_failed");
    assert_eq!(failed.batch, [f.clone(), g.clone()]);
    // ...and publishing it again one landing at a time replaces its PR.
    set_view("CLEAN", passed);
    let out = publish(&root, &one).await.unwrap();
    assert!(out.done && out.merged == 2, "{out:?}");
    assert_eq!(out.actions[0].action, "closed_pr");
    assert!(calls().contains("pr close"));
    let tip = git(&origin, &["rev-parse", "main"]);
    let subjects = git(&origin, &["log", "--format=%s", "main~2..main"]);
    assert_eq!(subjects, "Add g (#6)\nAdd f (#5)");
    assert_eq!(git(&root, &["rev-parse", "main"]), tip);
}
