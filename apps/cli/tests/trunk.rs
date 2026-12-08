//! `pons trunk` end to end (#166): a fake `gh api` serves GitHub's checks
//! and commits for a repo whose remote claims to be github.com/o/r. No
//! network.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

/// `gh api <path>` answers with `$FAKE_GH_DIR/api/<path with / ? & = as _>`,
/// or 404 when there's no such file.
const FAKE_GH: &str = r#"#!/bin/sh
dir="$FAKE_GH_DIR"
echo "$*" >> "$dir/calls"
[ "$1" = "api" ] || { echo "fake gh: unsupported $*" >&2; exit 2; }
key=$(printf '%s' "$2" | tr '/?&=' '____')
if [ -f "$dir/api/$key" ]; then cat "$dir/api/$key"; else echo "gh: Not Found (HTTP 404)" >&2; exit 1; fi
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
    root: PathBuf,
    api: PathBuf,
    bin: PathBuf,
}

impl Env {
    fn pons(&self, args: &[&str], actor: Option<&str>) -> Output {
        let path = format!("{}:{}", self.bin.display(), pons_testkit::base_path());
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .args(args)
            .env("PATH", path)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", self.tmp.path().join("no-daemon.sock"))
            .env("PONS_HOME", self.tmp.path().join("home"))
            .env("FAKE_GH_DIR", self.api.parent().unwrap())
            .env("USER", "owner")
            .env_remove("PONS_GH")
            .env_remove("PONS_ACTOR");
        if let Some(actor) = actor {
            cmd.env("PONS_ACTOR", actor);
        }
        cmd.output().expect("run pons")
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.pons(&all, None);
        assert!(
            out.status.success(),
            "pons {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn serve(&self, path: &str, value: &Value) {
        let key: String = path
            .chars()
            .map(|c| if "/?&=".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.api.join(key), value.to_string()).unwrap();
    }

    fn checks(&self, sha: &str, conclusion: &str) {
        self.serve(
            &format!("repos/o/r/commits/{sha}/check-runs?per_page=100"),
            &json!({"check_runs": [{"name": "tests", "status": "completed", "conclusion": conclusion}]}),
        );
        self.serve(
            &format!("repos/o/r/commits/{sha}/status"),
            &json!({"statuses": []}),
        );
    }

    fn land(&self, lane: &str, file: &str) -> String {
        let view = self.json(&[
            "lane",
            "new",
            lane,
            "--intent",
            &format!("add {file}"),
            "--actor",
            "agent:claude@claude-opus-5-5",
        ]);
        let path = PathBuf::from(view["path"].as_str().unwrap());
        std::fs::write(path.join(file), format!("{lane}\n")).unwrap();
        let landed = self.json(&["land", lane]);
        landed["commit_id"].as_str().unwrap().to_owned()
    }
}

fn setup() -> Env {
    let env = setup_push();
    env.json(&["authority", "--land-via", "pr"]);
    env
}

/// A git-authority repo that lands by pushing trunk (the default).
fn setup_push() -> Env {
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
    let api = tmp.path().join("github").join("api");
    std::fs::create_dir_all(&api).unwrap();
    let env = Env {
        root,
        api,
        bin,
        tmp,
    };
    let lanes = env.tmp.path().join("lanes");
    env.json(&["init", "--lanes-dir", lanes.to_str().unwrap()]);
    env
}

#[test]
fn red_trunk_alert_proposal_and_owner_revert() {
    let env = setup();
    let good = env.land("good", "good.txt");
    let bad = env.land("breaker", "bad.txt");
    let msg = |sha: &str| git(&env.root, &["show", "-s", "--format=%B", sha]);
    // From here on the remote "is" GitHub; nothing fetches or pushes.
    git(
        &env.root,
        &["remote", "set-url", "origin", "https://github.com/o/r.git"],
    );

    // Nothing recorded yet.
    let status = env.json(&["trunk", "status"]);
    assert_eq!(status["remote"], "o/r");
    assert_eq!(status["trunk"], "main");
    assert_eq!(status["watching"], false);
    assert!(status["alert"].is_null());

    // Trunk's tip (the breaker) failed; the commit before it was green.
    env.serve("repos/o/r/commits/main", &json!({"sha": bad}));
    env.checks(&bad, "failure");
    env.checks(&good, "success");
    env.serve(
        &format!("repos/o/r/commits?sha={bad}&per_page=10"),
        &json!([
            {"sha": bad, "commit": {"message": msg(&bad)}},
            {"sha": good, "commit": {"message": msg(&good)}},
        ]),
    );
    let status = env.json(&["trunk", "status", "--check"]);
    assert_eq!(status["health"], "red", "{status}");
    assert_eq!(status["new_alert"], true);
    assert_eq!(status["failed_checks"], json!(["tests"]));
    let alert = &status["alert"];
    assert_eq!(alert["culprit"], bad.as_str());
    assert_eq!(alert["certain"], true);
    assert_eq!(alert["suspects"].as_array().unwrap().len(), 1);
    assert_eq!(alert["suspects"][0]["lane"], "breaker");
    assert_eq!(alert["remote"], "o/r");

    // Checking again raises nothing new.
    let again = env.json(&["trunk", "status", "--check"]);
    assert_eq!(again["new_alert"], false);
    let alerts = env.json(&["trunk", "alerts"]);
    assert_eq!(alerts.as_array().unwrap().len(), 1);
    assert_eq!(alerts[0]["id"], format!("o/r@{bad}"));

    // An agent proposes; it can't revert.
    let proposal = env.json(&[
        "trunk",
        "propose-revert",
        "breaker",
        "--reason",
        "tests broke right after it",
        "--actor",
        "agent:claude@claude-opus-5-5",
    ]);
    assert_eq!(proposal["sha"], bad.as_str());
    let status = env.json(&["trunk", "status"]);
    assert_eq!(status["proposals"][0]["by"], "agent:claude@claude-opus-5-5");
    let refused = env.pons(
        &["trunk", "revert", "--no-publish"],
        Some("agent:claude@claude-opus-5-5"),
    );
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("owner's decision"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // The owner reverts the culprit as a new landing.
    let out = env.json(&["trunk", "revert", "--no-publish"]);
    assert_eq!(out["landed"], true, "{out}");
    assert_eq!(out["reverted"]["sha"], bad.as_str());
    let lane = out["lane"].as_str().unwrap();
    assert!(lane.starts_with("revert-"), "{lane}");
    let files = git(&env.root, &["ls-tree", "--name-only", "main"]);
    assert!(files.contains("good.txt"), "{files}");
    assert!(!files.contains("bad.txt"), "{files}");
    let head_msg = git(&env.root, &["log", "-1", "--format=%B", "main"]);
    assert!(head_msg.starts_with("Revert \"add bad.txt\""), "{head_msg}");
    assert!(head_msg.contains(&bad), "{head_msg}");
    // The proposal is done with.
    let status = env.json(&["trunk", "status"]);
    assert_eq!(status["proposals"], json!([]));

    // Green again: the alert clears.
    let fixed = git(&env.root, &["rev-parse", "main"]);
    env.serve("repos/o/r/commits/main", &json!({"sha": fixed}));
    env.checks(&fixed, "success");
    let status = env.json(&["trunk", "status", "--check"]);
    assert_eq!(status["health"], "green");
    assert!(status["alert"].is_null());
    assert_eq!(status["last_green"], fixed.as_str());
}

/// Revert lands through ordinary Land, which pushes trunk in push mode; it
/// must refuse before touching anything, even with --no-publish.
#[test]
fn revert_refuses_in_push_mode() {
    let env = setup_push();
    let bad = env.land("breaker", "bad.txt");
    let origin = env.tmp.path().join("origin.git");
    let remote_before = git(&origin, &["rev-parse", "main"]);
    assert_eq!(remote_before, bad, "push mode pushed the landing");
    let trunk_before = git(&env.root, &["rev-parse", "main"]);
    let lanes_before = env.json(&["lanes"]);

    let out = env.pons(&["trunk", "revert", &bad, "--no-publish"], None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("trunk revert publishes through a pull request")
            && stderr.contains("pons authority --land-via pr"),
        "{stderr}"
    );

    assert_eq!(git(&origin, &["rev-parse", "main"]), remote_before);
    assert_eq!(git(&env.root, &["rev-parse", "main"]), trunk_before);
    assert_eq!(env.json(&["lanes"]), lanes_before, "a revert lane was made");
    let authority = env.json(&["authority"]);
    assert_eq!(authority["land_via"], "push", "{authority}");
}
