//! Change sets (`pons set ...`) end to end through the real binary: several
//! temp repos registered in a temp `$PONS_HOME`, no daemon, no network.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const CHECKED: &str = r#"[land]
require_checks = true

[[check]]
name = "tests"
run = "test ! -f broken"
"#;

/// `gh pr create|view|edit`, enough for `publish` without waiting: every
/// pull request's checks are pending. State lives in $FAKE_GH_DIR.
const FAKE_GH: &str = r#"#!/bin/sh
set -e
dir="$FAKE_GH_DIR"
echo "$*" >> "$dir/calls"
[ "$1" = "pr" ] || { echo "fake gh: unsupported $*" >&2; exit 2; }
cmd="$2"; shift 2
case "$cmd" in
create)
  while [ $# -gt 0 ]; do
    case "$1" in
      --body) body="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  n=$(( $(cat "$dir/count" 2>/dev/null || echo 0) + 1 ))
  echo "$n" > "$dir/count"
  printf '%s' "$body" > "$dir/pr-$n.body"
  echo "https://github.com/o/r/pull/$n"
  ;;
view)
  printf '{"state":"OPEN","mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","statusCheckRollup":[{"__typename":"CheckRun","name":"ci","status":"IN_PROGRESS","conclusion":""}]}\n'
  ;;
edit)
  n="$1"; shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --body) printf '%s' "$2" > "$dir/pr-$n.body"; shift 2 ;;
      *) shift ;;
    esac
  done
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
    tmp: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Self {
            tmp: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(env.tmp.path().join("gh")).unwrap();
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// A git repo with an initial commit (and `pons.toml` if given),
    /// managed by Pons and registered under its directory name.
    fn repo(&self, name: &str, pons_toml: Option<&str>) -> PathBuf {
        let root = self.path(name);
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), format!("# {name}\n")).unwrap();
        if let Some(toml) = pons_toml {
            std::fs::write(root.join("pons.toml"), toml).unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        self.ok(&root, &["init", "--lanes-dir", &format!("../lanes-{name}")]);
        root
    }

    /// Give a repo a bare `origin` with trunk pushed, under git authority.
    fn with_origin(&self, root: &Path, land_via: &str) -> PathBuf {
        let name = root.file_name().unwrap().to_string_lossy();
        let origin = self.path(&format!("{name}-origin.git"));
        git(
            self.tmp.path(),
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(root, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(root, &["push", "--quiet", "origin", "main"]);
        self.ok(root, &["authority", "git", "--land-via", land_via]);
        origin
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(dir)
            .env("PONS_DAEMON", "off")
            .env("PONS_HOME", self.path("home"))
            .env("PONS_SOCKET", self.path("no-daemon.sock"))
            .env("PONS_ACTOR", "agent:claude@claude-opus-5-5")
            .env("PONS_GH", self.path("gh-bin"))
            .env("FAKE_GH_DIR", self.path("gh"))
            .env_remove("PONS_THREAD")
            .env_remove("T3CODE_THREAD_ID")
            .output()
            .expect("run pons")
    }

    fn ok(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.run(dir, args);
        assert!(
            out.status.success(),
            "pons {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, dir: &Path, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        serde_json::from_str(&self.ok(dir, &all)).unwrap()
    }

    /// `--json` output of a command that exits 1 (e.g. a failed set land).
    fn json_failing(&self, dir: &Path, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let out = self.run(dir, &all);
        assert!(
            !out.status.success(),
            "pons {args:?} should fail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "pons {args:?}: {e}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    fn fake_gh(&self) {
        let bin = self.path("gh-bin");
        std::fs::write(&bin, FAKE_GH).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Each lane's path by repo name, from `set new --json`.
fn lane_paths(created: &Value) -> Vec<(String, PathBuf)> {
    created["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["repo_name"].as_str().unwrap().to_owned(),
                PathBuf::from(l["path"].as_str().unwrap()),
            )
        })
        .collect()
}

fn lane_of(created: &Value, repo: &str) -> PathBuf {
    lane_paths(created)
        .into_iter()
        .find(|(r, _)| r == repo)
        .unwrap_or_else(|| panic!("no lane in {repo}"))
        .1
}

#[test]
fn create_review_and_land_together() {
    let env = Env::new();
    let api = env.repo("api", Some(CHECKED));
    let web = env.repo("web", None);
    let created = env.json(
        &api,
        &[
            "set",
            "new",
            "rotate",
            "-i",
            "Rotate tokens",
            "--repo",
            "api",
            "--repo",
            "web",
        ],
    );
    let id = created["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("set-"), "{created}");
    assert_eq!(created["members"].as_array().unwrap().len(), 2);
    // One lane per repo, named after the set.
    assert_eq!(env.json(&web, &["lanes"])[0]["name"], "rotate");

    std::fs::write(
        lane_of(&created, "api").join("token.rs"),
        "fn rotate() {}\n",
    )
    .unwrap();
    std::fs::write(lane_of(&created, "web").join("token.ts"), "rotate();\n").unwrap();

    // Combined review: api needs its checks run, web is ready.
    let status = env.json(&web, &["set", "status", "rotate"]);
    assert_eq!(status["ready"], false, "{status}");
    let members = status["member_status"].as_array().unwrap();
    let api_status = members.iter().find(|m| m["repo_name"] == "api").unwrap();
    let web_status = members.iter().find(|m| m["repo_name"] == "web").unwrap();
    assert_eq!(api_status["configured_checks"][0], "tests");
    assert_eq!(api_status["files"][0], "added token.rs");
    assert_eq!(web_status["ready"], true, "{web_status}");
    assert_eq!(web_status["mode"], "local");
    let text = env.ok(&web, &["set", "status", &id]);
    assert!(
        text.contains("api (lane rotate, local): not ready"),
        "{text}"
    );

    let landed = env.json(&web, &["set", "land", "rotate"]);
    assert_eq!(landed["landed"], true, "{landed}");
    for repo in [&api, &web] {
        let message = git(repo, &["log", "-1", "--format=%B", "main"]);
        assert!(message.starts_with("Rotate tokens"), "{message}");
        assert!(message.contains(&format!("Pons-Set: {id}")), "{message}");
        assert!(message.contains("Pons-Lane: rotate"), "{message}");
    }
    let api_message = git(&api, &["log", "-1", "--format=%B", "main"]);
    assert!(
        api_message.contains("Pons-Check: tests pass"),
        "{api_message}"
    );

    let list = env.json(&api, &["set", "list"]);
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["status"], "landed");
    assert!(list[0]["members"][0]["commit_id"].is_string(), "{list}");
    // A landed set can't land again.
    let out = env.run(&api, &["set", "land", "rotate"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already landed"));
}

#[test]
fn a_failing_check_in_one_repo_lands_nothing() {
    let env = Env::new();
    let api = env.repo("api", None);
    let web = env.repo("web", Some(CHECKED));
    let api_main = git(&api, &["rev-parse", "main"]);
    let web_main = git(&web, &["rev-parse", "main"]);
    let created = env.json(
        &api,
        &[
            "set", "new", "x", "-i", "Do x", "--repo", "api", "--repo", "web",
        ],
    );
    std::fs::write(lane_of(&created, "api").join("x.rs"), "x\n").unwrap();
    // The check fails while this file exists.
    std::fs::write(lane_of(&created, "web").join("broken"), "x\n").unwrap();

    let failed = env.json_failing(&api, &["set", "land", "x"]);
    assert_eq!(failed["landed"], false);
    assert!(
        failed["failed"]
            .as_str()
            .unwrap()
            .contains("not ready in web"),
        "{failed}"
    );
    let web_result = failed["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["repo_name"] == "web")
        .unwrap()
        .clone();
    assert!(
        web_result["blockers"][0]
            .as_str()
            .unwrap()
            .contains("checks did not pass: tests"),
        "{web_result}"
    );
    assert_eq!(git(&api, &["rev-parse", "main"]), api_main);
    assert_eq!(git(&web, &["rev-parse", "main"]), web_main);
    assert_eq!(env.json(&api, &["set", "list"])[0]["status"], "open");

    // Fixed: now both land.
    std::fs::remove_file(lane_of(&created, "web").join("broken")).unwrap();
    std::fs::write(lane_of(&created, "web").join("x.ts"), "x\n").unwrap();
    let landed = env.json(&api, &["set", "land", "x"]);
    assert_eq!(landed["landed"], true, "{landed}");
    assert_ne!(git(&api, &["rev-parse", "main"]), api_main);
    assert_ne!(git(&web, &["rev-parse", "main"]), web_main);
}

#[test]
fn a_failure_midway_rolls_back_what_landed() {
    let env = Env::new();
    let api = env.repo("api", None);
    let docs = env.repo("docs", None);
    let web = env.repo("web", None);
    // web pushes on land, and its remote refuses every push.
    let origin = env.with_origin(&web, "push");
    let hook = origin.join("hooks").join("pre-receive");
    std::fs::write(&hook, "#!/bin/sh\necho 'protected branch' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let before: Vec<String> = [&api, &docs, &web]
        .iter()
        .map(|r| git(r, &["rev-parse", "main"]))
        .collect();
    let origin_before = git(&origin, &["rev-parse", "main"]);
    // web is listed first, but push-mode repos land last.
    let created = env.json(
        &api,
        &[
            "set", "new", "y", "-i", "Do y", "--repo", "web", "--repo", "api", "--repo", "docs",
        ],
    );
    for (repo, lane) in lane_paths(&created) {
        std::fs::write(lane.join(format!("{repo}.txt")), "y\n").unwrap();
    }

    let failed = env.json_failing(&api, &["set", "land", "y"]);
    assert_eq!(failed["landed"], false);
    assert_eq!(failed["partial"], Value::Null, "{failed}");
    let why = failed["failed"].as_str().unwrap();
    assert!(why.contains("pushing web failed"), "{why}");
    assert!(why.contains("rolled back"), "{why}");
    for m in failed["members"].as_array().unwrap() {
        assert_eq!(m["rolled_back"], true, "{m}");
    }
    // Every trunk is back where it was, the remote never moved.
    let after: Vec<String> = [&api, &docs, &web]
        .iter()
        .map(|r| git(r, &["rev-parse", "main"]))
        .collect();
    assert_eq!(after, before);
    assert_eq!(git(&origin, &["rev-parse", "main"]), origin_before);
    // ... and each lane has its change back, ready to land again.
    for (repo, root) in [("api", &api), ("docs", &docs), ("web", &web)] {
        let lane = env.json(root, &["status", "y"]);
        assert_eq!(lane["files"][0]["path"], format!("{repo}.txt"), "{lane}");
        assert_eq!(lane["intent"], "Do y");
        assert_eq!(lane["status"], "open", "{lane}");
        assert!(env.json(root, &["log"]).as_array().unwrap().is_empty());
    }
    let subject = git(&api, &["log", "-1", "--format=%s", "main"]);
    assert_eq!(subject, "initial");

    // The remote accepts pushes again: the set lands, web on its remote too.
    std::fs::remove_file(&hook).unwrap();
    let landed = env.json(&api, &["set", "land", "y"]);
    assert_eq!(landed["landed"], true, "{landed}");
    let web_head = git(&web, &["rev-parse", "main"]);
    assert_eq!(git(&origin, &["rev-parse", "main"]), web_head);
    let message = git(&web, &["log", "-1", "--format=%B", "main"]);
    assert!(message.contains("Pons-Set: "), "{message}");
}

#[test]
fn attach_detach_and_remove() {
    let env = Env::new();
    let api = env.repo("api", None);
    let _web = env.repo("web", None);
    let docs = env.repo("docs", None);
    let created = env.json(
        &api,
        &[
            "set", "new", "z", "-i", "Do z", "--repo", "api", "--repo", "web",
        ],
    );
    let id = created["id"].as_str().unwrap().to_owned();
    // Sets need two repos, and a name may only be open once.
    let out = env.run(&api, &["set", "new", "solo", "-i", "x", "--repo", "api"]);
    assert!(!out.status.success());
    let out = env.run(
        &api,
        &[
            "set", "new", "z", "-i", "x", "--repo", "api", "--repo", "docs",
        ],
    );
    assert!(!out.status.success());
    // ... and creation is all or nothing: "z" already exists in api, so no
    // lane is left in docs.
    assert!(env.json(&docs, &["lanes"]).as_array().unwrap().is_empty());

    // Attach an existing lane by path.
    env.ok(&docs, &["lane", "new", "docs-z", "-i", "Document z"]);
    let attached = env.json(
        &api,
        &[
            "set",
            "attach",
            "z",
            "--repo",
            docs.to_str().unwrap(),
            "--lane",
            "docs-z",
        ],
    );
    assert_eq!(attached["members"].as_array().unwrap().len(), 3);
    assert_eq!(attached["lanes"][0]["lane"], "docs-z");
    // The same lane can't join twice.
    let out = env.run(&api, &["set", "attach", &id, "--repo", "docs"]);
    assert!(!out.status.success());

    let detached = env.json(&api, &["set", "detach", &id, "--repo", "docs"]);
    let repos: Vec<&str> = detached["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["repo_name"].as_str().unwrap())
        .collect();
    assert_eq!(repos, ["api", "web"]);
    // The detached lane is kept.
    assert_eq!(env.json(&docs, &["lanes"])[0]["name"], "docs-z");

    let removed = env.json(&api, &["set", "rm", "z"]);
    assert_eq!(removed["removed"], id.as_str());
    assert!(
        env.json(&api, &["set", "list"])
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(env.json(&api, &["lanes"])[0]["name"], "z");
}

#[test]
fn pr_mode_opens_cross_linked_pull_requests() {
    let env = Env::new();
    env.fake_gh();
    let api = env.repo("api", None);
    let web = env.repo("web", None);
    env.with_origin(&api, "pr");
    env.with_origin(&web, "pr");
    let created = env.json(
        &api,
        &[
            "set", "new", "pr", "-i", "Ship it", "--repo", "api", "--repo", "web",
        ],
    );
    let id = created["id"].as_str().unwrap().to_owned();
    for (repo, lane) in lane_paths(&created) {
        std::fs::write(lane.join(format!("{repo}.txt")), "x\n").unwrap();
    }
    let landed = env.json(&api, &["set", "land", "pr"]);
    assert_eq!(landed["landed"], true, "{landed}");
    let urls: Vec<String> = landed["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            assert_eq!(m["mode"], "pr");
            assert_eq!(m["publish_error"], Value::Null, "{m}");
            m["pr_url"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        urls,
        [
            "https://github.com/o/r/pull/1",
            "https://github.com/o/r/pull/2"
        ]
    );
    let body =
        |n: u32| std::fs::read_to_string(env.path("gh").join(format!("pr-{n}.body"))).unwrap();
    // Each pull request links the other, and keeps the trailers last.
    let one = body(1);
    assert!(
        one.contains(&format!("Part of change set pr ({id})")),
        "{one}"
    );
    assert!(
        one.contains("- web (lane pr): https://github.com/o/r/pull/2"),
        "{one}"
    );
    assert!(
        one.trim_end().lines().last().unwrap().starts_with("Pons-"),
        "{one}"
    );
    let two = body(2);
    assert!(
        two.contains("- api (lane pr): https://github.com/o/r/pull/1"),
        "{two}"
    );
    assert!(two.contains(&format!("Pons-Set: {id}")), "{two}");
    let calls = std::fs::read_to_string(env.path("gh").join("calls")).unwrap();
    assert_eq!(calls.matches("pr edit").count(), 2, "{calls}");
    // The set remembers its pull requests.
    let status = env.json(&api, &["set", "status", &id]);
    assert_eq!(
        status["member_status"][0]["pr_url"],
        "https://github.com/o/r/pull/1"
    );
}
