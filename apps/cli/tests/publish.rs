//! `pons publish` end to end through the real binary, with a fake `gh` on
//! PATH and a local bare repo standing in for GitHub. No network.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// Just the `gh` subcommands Pons uses. State lives in $FAKE_GH_DIR; the
/// "GitHub repo" is the bare repo at $FAKE_GH_ORIGIN; check results come from
/// $FAKE_GH_DIR/checks (pass, fail or pending).
const FAKE_GH: &str = r#"#!/bin/sh
set -e
dir="$FAKE_GH_DIR"
origin="$FAKE_GH_ORIGIN"
echo "$*" >> "$dir/calls"
[ "$1" = "pr" ] || { echo "fake gh: unsupported $*" >&2; exit 2; }
cmd="$2"; shift 2
case "$cmd" in
create)
  while [ $# -gt 0 ]; do
    case "$1" in
      --base) base="$2"; shift 2 ;;
      --head) head="$2"; shift 2 ;;
      --title) title="$2"; shift 2 ;;
      --body) body="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  n=$(( $(cat "$dir/count" 2>/dev/null || echo 0) + 1 ))
  echo "$n" > "$dir/count"
  printf '%s' "$head" > "$dir/pr-$n.head"
  printf '%s' "$base" > "$dir/pr-$n.base"
  printf '%s' "$title" > "$dir/pr-$n.title"
  printf '%s' "$body" > "$dir/pr-$n.body"
  echo "Creating pull request for $head into $base" >&2
  echo "https://github.com/o/r/pull/$n"
  ;;
view)
  n="$1"
  state=$(cat "$dir/pr-$n.state" 2>/dev/null || echo OPEN)
  # GitHub reports BLOCKED until the checks its branch rules require pass.
  merge_state=BLOCKED
  case "$(cat "$dir/checks" 2>/dev/null || echo pass)" in
    pass) rollup='[{"__typename":"CheckRun","name":"ci","status":"COMPLETED","conclusion":"SUCCESS"}]'; merge_state=CLEAN ;;
    fail) rollup='[{"__typename":"CheckRun","name":"ci","status":"COMPLETED","conclusion":"SUCCESS"},{"__typename":"CheckRun","name":"tests","status":"COMPLETED","conclusion":"FAILURE"}]' ;;
    *) rollup='[{"__typename":"CheckRun","name":"ci","status":"IN_PROGRESS","conclusion":""}]' ;;
  esac
  sha=$(git -C "$origin" rev-parse "$(cat "$dir/pr-$n.head")" 2>/dev/null || echo "")
  printf '{"state":"%s","mergeable":"MERGEABLE","mergeStateStatus":"%s","statusCheckRollup":%s,"url":"https://github.com/o/r/pull/%s","headRefOid":"%s"}\n' "$state" "$merge_state" "$rollup" "$n" "$sha"
  ;;
merge)
  n="$1"; shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --subject) subject="$2"; shift 2 ;;
      --body) body="$2"; shift 2 ;;
      --match-head-commit) match="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  head=$(git -C "$origin" rev-parse "$(cat "$dir/pr-$n.head")")
  [ -z "$match" ] || [ "$match" = "$head" ] || { echo "head moved" >&2; exit 1; }
  tree=$(git -C "$origin" rev-parse "$head^{tree}")
  commit=$(GIT_AUTHOR_NAME=GitHub GIT_AUTHOR_EMAIL=gh@example.com GIT_COMMITTER_NAME=GitHub GIT_COMMITTER_EMAIL=gh@example.com \
    git -C "$origin" commit-tree "$tree" -p main -m "$subject" -m "$body")
  git -C "$origin" update-ref refs/heads/main "$commit"
  echo MERGED > "$dir/pr-$n.state"
  printf '%s' "$head" > "$dir/pr-$n.merged-head"
  ;;
*) echo "fake gh: unsupported pr $cmd" >&2; exit 2 ;;
esac
"#;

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

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    gh_dir: PathBuf,
    bin: PathBuf,
    socket: PathBuf,
}

impl Env {
    fn pons(&self, dir: &Path, args: &[&str]) -> Output {
        let path = format!("{}:{}", self.bin.display(), pons_testkit::base_path());
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .current_dir(dir)
            .args(args)
            .env("PATH", path)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", self._tmp.path().join("home"))
            .env("FAKE_GH_DIR", &self.gh_dir)
            .env("FAKE_GH_ORIGIN", &self.origin)
            .env_remove("PONS_GH")
            .env_remove("PONS_ACTOR")
            .output()
            .expect("run pons")
    }

    fn json(&self, dir: &Path, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.pons(dir, &all);
        assert!(
            out.status.success(),
            "pons {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn checks(&self, result: &str) {
        std::fs::write(self.gh_dir.join("checks"), result).unwrap();
    }

    fn gh_file(&self, name: &str) -> String {
        std::fs::read_to_string(self.gh_dir.join(name)).unwrap_or_default()
    }

    fn land(&self, lane: &str, file: &str) -> Value {
        let view = self.json(
            &self.root,
            &[
                "lane",
                "new",
                lane,
                "--intent",
                &format!("edit {file}"),
                "--actor",
                "agent:claude@claude-opus-5-5",
            ],
        );
        let path = PathBuf::from(view["path"].as_str().unwrap());
        std::fs::write(path.join(file), format!("{lane}\n")).unwrap();
        self.json(&self.root, &["land", lane])
    }
}

fn setup() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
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
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let gh_dir = tmp.path().join("github");
    std::fs::create_dir(&gh_dir).unwrap();
    let env = Env {
        socket: tmp.path().join("no-daemon.sock"),
        root,
        origin,
        gh_dir,
        bin,
        _tmp: tmp,
    };
    let lanes = env._tmp.path().join("lanes");
    env.json(&env.root, &["init", "--lanes-dir", lanes.to_str().unwrap()]);
    let status = env.json(&env.root, &["authority", "--land-via", "pr"]);
    assert_eq!(status["land_via"], "pr");
    env
}

#[test]
fn publish_through_pull_requests() {
    let env = setup();
    let initial = git(&env.origin, &["rev-parse", "main"]);

    // Landing is local: the remote's main doesn't move.
    let a = env.land("a", "a.txt");
    assert_eq!(a["publish_pending"], true);
    assert!(a["pushed_to"].is_null());
    assert_eq!(git(&env.origin, &["rev-parse", "main"]), initial);
    let status = env.json(&env.root, &["publish", "--status"]);
    assert_eq!(status["landings"].as_array().unwrap().len(), 1);
    assert_eq!(status["landings"][0]["state"], "unpublished");

    // CI still running: the PR is opened and publish returns.
    env.checks("pending");
    let out = env.json(&env.root, &["publish"]);
    assert_eq!(out["waiting"], true, "{out}");
    assert_eq!(out["actions"][0]["action"], "opened_pr");
    assert_eq!(out["actions"][0]["pr_url"], "https://github.com/o/r/pull/1");
    let head = env.gh_file("pr-1.head");
    assert!(head.starts_with("pons/a-"), "{head}");
    assert_eq!(env.gh_file("pr-1.base"), "main");
    assert_eq!(env.gh_file("pr-1.title"), "edit a.txt");
    let body = env.gh_file("pr-1.body");
    assert!(
        body.contains(&format!(
            "Pons-Change: {}",
            a["change_id"].as_str().unwrap()
        )),
        "{body}"
    );
    assert!(
        body.contains("Pons-Actor: agent:claude@claude-opus-5-5"),
        "{body}"
    );
    assert_eq!(
        git(&env.origin, &["rev-parse", &head]),
        a["commit_id"].as_str().unwrap()
    );
    assert_eq!(git(&env.origin, &["rev-parse", "main"]), initial);

    // A second landing queues behind it.
    let b = env.land("b", "b.txt");
    let status = env.json(&env.root, &["publish", "--status"]);
    assert_eq!(status["landings"][0]["state"], "checks_pending");
    assert_eq!(status["landings"][1]["state"], "unpublished");

    // Failed checks stop publishing and mark the landing.
    env.checks("fail");
    let out = env.pons(&env.root, &["publish", "--json"]);
    assert!(!out.status.success());
    let out: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out["failed"].as_str().unwrap().contains("tests"), "{out}");
    assert_eq!(out["merged"], 0);
    let log = env.json(&env.root, &["log"]);
    let entry = |log: &Value, change: &Value| {
        log.as_array()
            .unwrap()
            .iter()
            .find(|l| l["change_id"] == *change)
            .cloned()
            .unwrap()
    };
    let la = entry(&log, &a["change_id"]);
    assert_eq!(la["publish_state"], "checks_failed");
    assert_eq!(la["published"], false);
    assert_eq!(la["pr_url"], "https://github.com/o/r/pull/1");
    assert!(la["publish_detail"].as_str().unwrap().contains("tests"));
    assert_eq!(git(&env.origin, &["rev-parse", "main"]), initial);

    // Green: both land on GitHub, one PR each, in order.
    env.checks("pass");
    let out = env.json(
        &env.root,
        &["publish", "--wait", "--interval", "0", "--timeout", "60"],
    );
    assert_eq!(out["done"], true, "{out}");
    assert_eq!(out["merged"], 2, "{out}");
    let s2 = git(&env.origin, &["rev-parse", "main"]);
    let s1 = git(&env.origin, &["rev-parse", "main^"]);
    assert_eq!(git(&env.origin, &["rev-parse", "main^^"]), initial);
    let msg1 = git(&env.origin, &["show", "-s", "--format=%B", &s1]);
    assert!(msg1.starts_with("edit a.txt (#1)"), "{msg1}");
    assert!(msg1.contains(&format!(
        "Pons-Change: {}",
        a["change_id"].as_str().unwrap()
    )));
    let msg2 = git(&env.origin, &["show", "-s", "--format=%B", &s2]);
    assert!(msg2.starts_with("edit b.txt (#2)"), "{msg2}");
    // The second PR was based on the first one's squash commit.
    let b_head = env.gh_file("pr-2.merged-head");
    assert_eq!(git(&env.origin, &["rev-parse", &format!("{b_head}^")]), s1);
    assert_eq!(
        git(&env.root, &["rev-parse", "main"]),
        s2,
        "local trunk is GitHub's"
    );

    // The squash commits are the landings: same change ids, new commits.
    let log = env.json(&env.root, &["log"]);
    let la = entry(&log, &a["change_id"]);
    let lb = entry(&log, &b["change_id"]);
    assert_eq!(la["commit_id"], s1.as_str());
    assert_eq!(lb["commit_id"], s2.as_str());
    assert_eq!(la["published"], true);
    assert_eq!(la["publish_state"], "merged");
    assert_eq!(la["lane"], "a");
    let why = env.json(&env.root, &["why", "a.txt:1"]);
    assert_eq!(why["hunks"][0]["change_id"], a["change_id"]);
    assert_eq!(why["hunks"][0]["lane"], "a");
    assert_eq!(why["hunks"][0]["actor"], "agent:claude@claude-opus-5-5");
    assert_eq!(why["hunks"][0]["commit_id"], s1.as_str());

    // Nothing left; the merged branches are gone.
    let out = env.json(&env.root, &["publish"]);
    assert_eq!(out["done"], true);
    assert!(out["actions"].as_array().unwrap().is_empty());
    assert!(git(&env.origin, &["branch", "--list", "pons/*"]).is_empty());
}

#[test]
fn publish_needs_gh_and_pr_mode() {
    let env = setup();
    env.land("a", "a.txt");
    let missing = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .current_dir(&env.root)
        .args(["publish"])
        .env("PONS_DAEMON", "off")
        .env("PONS_SOCKET", &env.socket)
        .env("PONS_GH", env.bin.join("no-such-gh"))
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("GitHub CLI"), "{stderr}");

    env.json(&env.root, &["authority", "--land-via", "push"]);
    let out = env.pons(&env.root, &["publish"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--land-via pr"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
