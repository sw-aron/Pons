//! `pons issue` end to end through the real binary, with a fake `gh` on PATH
//! keeping "GitHub" issues in files, and a local bare repo as the remote.
//! No network.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// The `gh issue` and `gh pr` subcommands Pons uses. Issue N lives in
/// $FAKE_GH_DIR/issues/N/ (title, body, state, labels one per line,
/// milestone, updated, comments/K/{author,body,url}). Strings must not need
/// JSON escaping.
const FAKE_GH: &str = r#"#!/bin/sh
set -e
dir="$FAKE_GH_DIR"
origin="$FAKE_GH_ORIGIN"
echo "$*" >> "$dir/calls"
now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
emit_issue() {
  n="$1"; d="$dir/issues/$n"
  labels=""
  if [ -f "$d/labels" ]; then
    while IFS= read -r l; do
      [ -n "$l" ] && labels="$labels${labels:+,}{\"name\":\"$l\"}"
    done < "$d/labels"
  fi
  comments=""
  for c in "$d"/comments/*; do
    [ -d "$c" ] || continue
    comments="$comments${comments:+,}{\"author\":{\"login\":\"$(cat "$c/author")\"},\"body\":\"$(cat "$c/body")\",\"createdAt\":\"2026-01-01T00:00:00Z\",\"url\":\"$(cat "$c/url")\"}"
  done
  ms=$(cat "$d/milestone" 2>/dev/null || true)
  if [ -n "$ms" ]; then ms="{\"title\":\"$ms\"}"; else ms=null; fi
  printf '{"number":%s,"title":"%s","body":"%s","state":"%s","labels":[%s],"milestone":%s,"assignees":[],"author":{"login":"octo"},"createdAt":"2026-01-01T00:00:00Z","updatedAt":"%s","url":"https://github.com/o/r/issues/%s","comments":[%s]}' \
    "$n" "$(cat "$d/title")" "$(cat "$d/body")" "$(cat "$d/state")" "$labels" "$ms" "$(cat "$d/updated")" "$n" "$comments"
}
group="$1"; cmd="$2"; shift 2
case "$group $cmd" in
"issue list")
  printf '['
  first=1
  for d in "$dir"/issues/*; do
    [ -d "$d" ] || continue
    [ $first = 1 ] || printf ','
    first=0
    emit_issue "$(basename "$d")"
  done
  printf ']\n'
  ;;
"issue create")
  n=$(( $(ls "$dir/issues" 2>/dev/null | wc -l) + 1 ))
  d="$dir/issues/$n"; mkdir -p "$d/comments"; : > "$d/labels"
  echo OPEN > "$d/state"
  while [ $# -gt 0 ]; do
    case "$1" in
      --title) printf '%s' "$2" > "$d/title"; shift 2 ;;
      --body) printf '%s' "$2" > "$d/body"; shift 2 ;;
      --label) echo "$2" >> "$d/labels"; shift 2 ;;
      --milestone) printf '%s' "$2" > "$d/milestone"; shift 2 ;;
      *) shift ;;
    esac
  done
  now > "$d/updated"
  echo "https://github.com/o/r/issues/$n"
  ;;
"issue edit")
  n="$1"; shift; d="$dir/issues/$n"
  while [ $# -gt 0 ]; do
    case "$1" in
      --title) printf '%s' "$2" > "$d/title"; shift 2 ;;
      --body) printf '%s' "$2" > "$d/body"; shift 2 ;;
      --add-label) echo "$2" >> "$d/labels"; shift 2 ;;
      --remove-label) grep -vxF "$2" "$d/labels" > "$d/labels.new" || true; mv "$d/labels.new" "$d/labels"; shift 2 ;;
      --milestone) printf '%s' "$2" > "$d/milestone"; shift 2 ;;
      *) shift ;;
    esac
  done
  now > "$dir/issues/$n/updated"
  ;;
"issue close") echo CLOSED > "$dir/issues/$1/state"; now > "$dir/issues/$1/updated" ;;
"issue reopen") echo OPEN > "$dir/issues/$1/state"; now > "$dir/issues/$1/updated" ;;
"issue comment")
  n="$1"; shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --body) body="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  k=$(( $(cat "$dir/comment-count" 2>/dev/null || echo 100) + 1 ))
  echo "$k" > "$dir/comment-count"
  c="$dir/issues/$n/comments/$k"; mkdir -p "$c"
  printf '%s' "$body" > "$c/body"; echo me > "$c/author"
  echo "https://github.com/o/r/issues/$n#issuecomment-$k" > "$c/url"
  now > "$dir/issues/$n/updated"
  echo "https://github.com/o/r/issues/$n#issuecomment-$k"
  ;;
"pr create")
  while [ $# -gt 0 ]; do
    case "$1" in
      --head) head="$2"; shift 2 ;;
      --body) body="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  printf '%s' "$head" > "$dir/pr-1.head"
  printf '%s' "$body" > "$dir/pr-1.body"
  echo "https://github.com/o/r/pull/1"
  ;;
"pr view")
  printf '{"state":"OPEN","mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","statusCheckRollup":[{"__typename":"CheckRun","name":"ci","status":"IN_PROGRESS","conclusion":""}],"url":"https://github.com/o/r/pull/1","headRefOid":""}\n'
  ;;
*) echo "fake gh: unsupported $group $cmd" >&2; exit 2 ;;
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
    fn pons(&self, args: &[&str]) -> Output {
        let path = format!("{}:{}", self.bin.display(), pons_testkit::base_path());
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .current_dir(&self.root)
            .args(args)
            .env("PATH", path)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", self._tmp.path().join("home"))
            .env("FAKE_GH_DIR", &self.gh_dir)
            .env("FAKE_GH_ORIGIN", &self.origin)
            .env("USER", "aron")
            .env_remove("PONS_GH")
            .env_remove("PONS_ACTOR")
            .output()
            .expect("run pons")
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.pons(&all);
        assert!(
            out.status.success(),
            "pons {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn issue_dir(&self, n: u64) -> PathBuf {
        self.gh_dir.join("issues").join(n.to_string())
    }

    /// Put an issue "on GitHub".
    fn seed(&self, n: u64, title: &str, state: &str, labels: &[&str], updated: &str) {
        let d = self.issue_dir(n);
        std::fs::create_dir_all(d.join("comments")).unwrap();
        std::fs::write(d.join("title"), title).unwrap();
        std::fs::write(d.join("body"), format!("about {title}")).unwrap();
        std::fs::write(d.join("state"), state).unwrap();
        std::fs::write(
            d.join("labels"),
            labels.iter().map(|l| format!("{l}\n")).collect::<String>(),
        )
        .unwrap();
        std::fs::write(d.join("updated"), updated).unwrap();
    }

    fn seed_comment(&self, n: u64, k: u64, author: &str, body: &str) {
        let c = self.issue_dir(n).join("comments").join(k.to_string());
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("author"), author).unwrap();
        std::fs::write(c.join("body"), body).unwrap();
        std::fs::write(
            c.join("url"),
            format!("https://github.com/o/r/issues/{n}#issuecomment-{k}"),
        )
        .unwrap();
    }

    fn gh(&self, n: u64, file: &str) -> String {
        std::fs::read_to_string(self.issue_dir(n).join(file))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn gh_comments(&self, n: u64) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(self.issue_dir(n).join("comments")) {
            for e in entries {
                out.push(std::fs::read_to_string(e.unwrap().path().join("body")).unwrap());
            }
        }
        out.sort();
        out
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.gh_dir.join("calls")).unwrap_or_default()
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
    let origin = tmp.path().join("o").join("r.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--quiet", "--bare", "-b", "main"]);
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
    std::fs::create_dir_all(gh_dir.join("issues")).unwrap();
    let env = Env {
        socket: tmp.path().join("no-daemon.sock"),
        root,
        origin,
        gh_dir,
        bin,
        _tmp: tmp,
    };
    let lanes = env._tmp.path().join("lanes");
    env.json(&["init", "--lanes-dir", lanes.to_str().unwrap()]);
    env
}

#[test]
fn sync_pulls_and_pushes_issues_and_comments() {
    let env = setup();
    env.seed(
        1,
        "Crash on start",
        "OPEN",
        &["type: bug", "P1: high"],
        "2026-01-02T00:00:00Z",
    );
    std::fs::write(env.issue_dir(1).join("milestone"), "M5").unwrap();
    env.seed_comment(1, 1, "octo", "me too");
    env.seed(2, "Old thing", "CLOSED", &[], "2026-01-02T00:00:00Z");

    // Pull: open and closed issues, labels, milestone, comments.
    let out = env.json(&["issue", "sync"]);
    assert_eq!(out["pulled_new"], 2, "{out}");
    assert_eq!(out["github_repo"], "o/r");
    assert!(env.calls().contains("issue list --repo o/r --state all"));
    let open = env.json(&["issue", "list"]);
    assert_eq!(open.as_array().unwrap().len(), 1);
    let all = env.json(&["issue", "list", "--state", "all"]);
    assert_eq!(all.as_array().unwrap().len(), 2);
    let one = env.json(&["issue", "show", "1"]);
    assert_eq!(one["key"], "#1");
    assert_eq!(one["labels"], serde_json::json!(["P1: high", "type: bug"]));
    assert_eq!(one["milestone"], "M5");
    assert_eq!(one["comments"][0]["author"], "octo");
    assert_eq!(one["comments"][0]["body"], "me too");
    assert_eq!(one["pending_sync"], false);
    let bugs = env.json(&["issue", "list", "--label", "type: bug"]);
    assert_eq!(bugs.as_array().unwrap().len(), 1);

    // Offline work: a new issue, a comment and a close.
    let new = env.json(&[
        "issue",
        "new",
        "-t",
        "Add login",
        "-b",
        "Users need it",
        "-l",
        "area: engine",
    ]);
    let key = new["key"].as_str().unwrap().to_owned();
    assert!(key.starts_with('L'), "{new}");
    assert!(new["number"].is_null());
    assert_eq!(new["pending_sync"], true);
    assert_eq!(new["author"], "human:aron");
    env.json(&["issue", "comment", "#1", "-b", "on it"]);
    let closed = env.json(&["issue", "close", "1"]);
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["pending_sync"], true);

    // Push: the new issue gets a number; the comment and close reach GitHub.
    let out = env.json(&["issue", "sync"]);
    assert_eq!(out["created"][0]["number"], 3, "{out}");
    assert_eq!(out["pushed_comments"], 1, "{out}");
    assert_eq!(out["pushed_updated"], 1, "{out}");
    assert!(out["errors"].as_array().unwrap().is_empty(), "{out}");
    assert_eq!(env.gh(3, "title"), "Add login");
    assert_eq!(env.gh(3, "body"), "Users need it");
    assert_eq!(env.gh(3, "labels"), "area: engine");
    assert_eq!(env.gh(1, "state"), "CLOSED");
    assert_eq!(env.gh_comments(1), vec!["me too", "on it"]);
    let three = env.json(&["issue", "show", &key]);
    assert_eq!(three["key"], "#3");
    assert_eq!(three["pending_sync"], false);
    assert_eq!(env.json(&["issue", "show", "3"])["title"], "Add login");

    // Syncing again changes nothing and duplicates nothing.
    let out = env.json(&["issue", "sync"]);
    assert!(out["created"].as_array().unwrap().is_empty(), "{out}");
    assert_eq!(out["pushed_comments"], 0);
    assert_eq!(out["pushed_updated"], 0);
    assert_eq!(out["pulled_new"], 0);
    assert_eq!(
        env.json(&["issue", "show", "1"])["comments"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(env.gh_comments(1).len(), 2);
}

#[test]
fn sync_is_last_writer_wins_per_field() {
    let env = setup();
    env.seed(1, "Original", "OPEN", &[], "2026-01-02T00:00:00Z");
    env.json(&["issue", "sync"]);

    // Both sides change the title; GitHub's edit is later.
    env.json(&["issue", "edit", "1", "-t", "Local title"]);
    std::fs::write(env.issue_dir(1).join("title"), "Remote title").unwrap();
    std::fs::write(env.issue_dir(1).join("updated"), "2099-01-01T00:00:00Z").unwrap();
    let out = env.json(&["issue", "sync"]);
    assert_eq!(out["pushed_updated"], 0, "{out}");
    assert_eq!(env.json(&["issue", "show", "1"])["title"], "Remote title");
    assert_eq!(env.gh(1, "title"), "Remote title");

    // Both change it again; now the local edit is later. Only GitHub's body
    // changed, so the body comes from GitHub.
    env.json(&["issue", "edit", "1", "-t", "Local again"]);
    std::fs::write(env.issue_dir(1).join("title"), "Remote again").unwrap();
    std::fs::write(env.issue_dir(1).join("body"), "new body").unwrap();
    std::fs::write(env.issue_dir(1).join("updated"), "2000-01-01T00:00:00Z").unwrap();
    let out = env.json(&["issue", "sync"]);
    assert_eq!(out["pushed_updated"], 1, "{out}");
    let one = env.json(&["issue", "show", "1"]);
    assert_eq!(one["title"], "Local again");
    assert_eq!(one["body"], "new body");
    assert_eq!(env.gh(1, "title"), "Local again");
    assert_eq!(env.gh(1, "body"), "new body");
}

#[test]
fn lane_from_issue_lands_and_closes_it() {
    let env = setup();
    env.seed(
        1,
        "Fix the parser",
        "OPEN",
        &["P1: high", "area: engine"],
        "2026-01-02T00:00:00Z",
    );
    env.json(&["issue", "sync"]);

    // The issue's title is the intent; the lane shows the issue and labels.
    let view = env.json(&[
        "lane",
        "new",
        "fix",
        "--issue",
        "1",
        "--actor",
        "agent:claude@claude-opus-5-5",
    ]);
    assert_eq!(view["intent"], "Fix the parser");
    assert_eq!(view["issue"]["number"], 1);
    assert_eq!(view["issue"]["title"], "Fix the parser");
    assert_eq!(view["issue"]["url"], "https://github.com/o/r/issues/1");
    assert_eq!(
        view["issue"]["labels"],
        serde_json::json!(["P1: high", "area: engine"])
    );
    let review = env.json(&["review", "fix"]);
    assert_eq!(review["issue"]["key"], "#1", "{review}");
    let text = String::from_utf8_lossy(&env.pons(&["lane", "show", "fix"]).stdout).into_owned();
    assert!(
        text.contains("issue:  #1 Fix the parser  [P1: high, area: engine]"),
        "{text}"
    );

    // Landing (push mode) comments on the issue and closes it, on GitHub too.
    let path = PathBuf::from(view["path"].as_str().unwrap());
    std::fs::write(path.join("parser.txt"), "fixed\n").unwrap();
    let landed = env.json(&["land", "fix"]);
    assert_eq!(landed["issue"]["key"], "#1", "{landed}");
    assert_eq!(landed["issue"]["state"], "closed");
    let commit = landed["commit_id"].as_str().unwrap();
    let one = env.json(&["issue", "show", "1"]);
    assert_eq!(one["state"], "closed");
    assert_eq!(one["pending_sync"], false, "{one}");
    let comment = one["comments"][0]["body"].as_str().unwrap();
    assert_eq!(
        comment,
        format!(
            "Landed in {} by agent:claude@claude-opus-5-5",
            &commit[..12]
        )
    );
    assert_eq!(env.gh(1, "state"), "CLOSED");
    assert_eq!(env.gh_comments(1), vec![comment.to_owned()]);
    // The link moved to the landing; the lane goes on without it.
    assert!(env.json(&["lane", "show", "fix"])["issue"].is_null());

    // An unknown issue is refused.
    let out = env.pons(&["lane", "new", "x", "--issue", "99"]);
    assert!(!out.status.success());
}

#[test]
fn pr_mode_closes_through_the_pull_request() {
    let env = setup();
    env.json(&["authority", "--land-via", "pr"]);
    env.seed(1, "Add search", "OPEN", &[], "2026-01-02T00:00:00Z");
    env.json(&["issue", "sync"]);
    let view = env.json(&[
        "lane",
        "new",
        "search",
        "--issue",
        "#1",
        "-i",
        "Add search box",
    ]);
    assert_eq!(view["intent"], "Add search box", "an explicit intent wins");
    let path = PathBuf::from(view["path"].as_str().unwrap());
    std::fs::write(path.join("search.txt"), "search\n").unwrap();
    let landed = env.json(&["land", "search"]);
    assert_eq!(landed["publish_pending"], true);
    // Commented, but left open: the pull request closes it on merge.
    assert_eq!(landed["issue"]["state"], "open", "{landed}");
    assert_eq!(env.gh(1, "state"), "OPEN");
    assert_eq!(env.gh_comments(1).len(), 1);

    let status = env.json(&["publish", "--status"]);
    assert_eq!(status["landings"][0]["issue"], 1, "{status}");
    let out = env.json(&["publish"]);
    assert_eq!(out["actions"][0]["action"], "opened_pr", "{out}");
    let body = std::fs::read_to_string(env.gh_dir.join("pr-1.body")).unwrap();
    assert!(body.contains("Closes #1"), "{body}");
    assert!(
        body.trim_end().lines().last().unwrap().starts_with("Pons-"),
        "trailers stay last: {body}"
    );
}

#[test]
fn issue_sync_needs_gh() {
    let env = setup();
    let out = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
        .current_dir(&env.root)
        .args(["issue", "sync"])
        .env("PONS_DAEMON", "off")
        .env("PONS_SOCKET", &env.socket)
        .env("PONS_GH", env.bin.join("no-such-gh"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("GitHub CLI"), "{stderr}");
    // Offline, issues still work.
    let new = env.json(&["issue", "new", "-t", "Works offline"]);
    assert_eq!(new["state"], "open");
    let reopened = env.json(&["issue", "reopen", new["key"].as_str().unwrap()]);
    assert_eq!(reopened["state"], "open");
}
