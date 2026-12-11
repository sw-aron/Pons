//! Cost per lane, auto-fix lanes and `pons ask`, end to end with a fake
//! `claude` on PATH (no real model calls).

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

/// Stand-in for Claude Code. Records its arguments and prompt in
/// `$FAKE_OUT`, optionally writes `$FAKE_WRITE` in its working directory,
/// and prints stream-json events ending in a result with a known cost.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for last; do :; done
n=0
while ! mkdir "$FAKE_OUT/claim-prompt-$n" 2>/dev/null; do n=$((n+1)); done
printf '%s' "$last" > "$FAKE_OUT/prompt-$n.txt"
for a; do [ "$a" = "$last" ] || echo "$a"; done > "$FAKE_OUT/args-$n.txt"
echo '{"type":"system","subtype":"init","model":"claude-test"}'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Working on it."},{"type":"tool_use","name":"Edit","input":{"file_path":"src/x.rs"}}]}}'
echo "plain stderr line" >&2
if [ -n "$FAKE_WRITE" ]; then echo fixed > "$FAKE_WRITE"; fi
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":1500,"num_turns":3,"result":"'"${FAKE_ANSWER:-done}"'","total_cost_usd":0.42,"usage":{"input_tokens":30000,"output_tokens":8000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

struct Env {
    /// Stops what still runs from the temp dir (#249), before it goes.
    _reaper: pons_testkit::Reaper,
    _tmp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    home: PathBuf,
    out: PathBuf,
    path: String,
}

impl Env {
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        let out = tmp.path().join("fake-out");
        for dir in [&root, &bin, &out] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(bin.join("claude"))
            .status()
            .unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            out,
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            _tmp: tmp,
        };
        env.ok(&env.root, &["init", "--lanes-dir", "../lanes"], &[]);
        env
    }

    fn run(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(dir)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            .env_remove("FAKE_WRITE")
            .env_remove("FAKE_ANSWER")
            .env_remove("PONS_THREAD");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> String {
        let out = self.run(dir, args, extra);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str], extra: &[(&str, &str)]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&self.root, &full, extra)).unwrap()
    }

    /// Wait for the agent in `lane` to finish; returns its run.
    fn wait_for(&self, lane: &str) -> Value {
        for _ in 0..150 {
            let runs = self.json(&["agent", "list"], &[]);
            let run = runs
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["lane"] == lane)
                .cloned()
                .unwrap();
            if run["running"] == false {
                return run;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("agent in {lane} never finished");
    }

    fn prompt(&self, n: usize) -> String {
        std::fs::read_to_string(self.out.join(format!("prompt-{n}.txt"))).unwrap()
    }

    fn args(&self, n: usize) -> String {
        std::fs::read_to_string(self.out.join(format!("args-{n}.txt"))).unwrap()
    }
}

#[test]
fn agent_cost_is_recorded_and_attached_to_the_landing() {
    let env = Env::new(&[]);
    let started = env.json(
        &["agent", "start", "helper", "-t", "write the notes file"],
        &[("FAKE_WRITE", "notes.txt")],
    );
    assert_eq!(started["kind"], "task");
    assert!(started["change_id"].is_string(), "{started}");
    let done = env.wait_for("helper");
    assert_eq!(done["exit_code"], 0, "{done}");
    assert_eq!(done["usage"]["cost_usd"], 0.42, "{done}");
    assert_eq!(done["usage"]["input_tokens"], 30000, "{done}");
    assert!(done["duration_ms"].is_u64(), "{done}");
    assert_eq!(done["model"], "claude-test", "model read from the stream");

    let args = env.args(0);
    assert!(
        args.contains("stream-json") && args.contains("--verbose"),
        "{args}"
    );
    // Permission prompts go to Pons, whose server knows the agent's lane.
    let lines: Vec<&str> = args.lines().collect();
    let after = |flag: &str| lines.iter().position(|l| *l == flag).map(|i| lines[i + 1]);
    assert_eq!(
        after("--permission-prompt-tool"),
        Some("mcp__pons__pons_permission_prompt")
    );
    let mcp: Value = serde_json::from_str(after("--mcp-config").unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["pons"]["env"]["PONS_LANE"], "helper");
    assert_eq!(mcp["mcpServers"]["pons"]["args"][0], "mcp");

    // The log is rendered, not raw JSON; the raw file is kept.
    let log = env.json(&["agent", "log", "helper"], &[]);
    let output = log["output"].as_str().unwrap();
    assert!(output.contains("[started, model claude-test]"), "{output}");
    assert!(output.contains("→ Edit src/x.rs"), "{output}");
    assert!(output.contains("plain stderr line"), "{output}");
    assert!(
        output.contains("— finished: success, 3 turns, $0.42, 38k tokens"),
        "{output}"
    );
    assert!(!output.contains("\"type\""), "{output}");
    let raw = std::fs::read_to_string(log["log"].as_str().unwrap()).unwrap();
    assert!(raw.contains("\"total_cost_usd\":0.42"));

    let review = env.json(&["review", "helper"], &[]);
    assert_eq!(review["runs"]["cost_usd"], 0.42, "{review}");
    assert_eq!(review["runs"]["total_tokens"], 38000, "{review}");
    let text = env.ok(&env.root, &["review", "helper", "--stat"], &[]);
    assert!(
        text.contains("agents: est. $0.42 API cost, 38k tokens"),
        "review shows the cost: {text}"
    );

    env.json(&["land", "helper"], &[]);
    let log = env.json(&["log"], &[]);
    assert_eq!(log[0]["intent"], "write the notes file");
    assert_eq!(log[0]["runs"]["runs"], 1, "{log}");
    assert_eq!(log[0]["runs"]["cost_usd"], 0.42, "{log}");
    assert_eq!(log[0]["runs"]["agents"][0], "claude@claude-test", "{log}");
    let text = env.ok(&env.root, &["log"], &[]);
    assert!(
        text.contains("agents: est. $0.42 API cost, 38k tokens"),
        "{text}"
    );

    let why = env.json(&["why", "notes.txt:1"], &[]);
    let change = why["hunks"][0]["change_id"].as_str().unwrap();
    assert_eq!(why["runs"][change]["cost_usd"], 0.42, "{why}");

    // Runs in other lanes add up in `pons cost`.
    env.json(&["agent", "start", "other", "-t", "another task"], &[]);
    env.wait_for("other");
    let cost = env.json(&["cost"], &[]);
    assert_eq!(cost["total"]["runs"], 2, "{cost}");
    assert!(
        (cost["total"]["cost_usd"].as_f64().unwrap() - 0.84).abs() < 1e-9,
        "{cost}"
    );
    assert_eq!(cost["by_lane"].as_array().unwrap().len(), 2, "{cost}");
    assert_eq!(cost["by_agent"][0]["key"], "claude@claude-test", "{cost}");
    let only = env.json(&["cost", "--lane", "helper", "--since", "1"], &[]);
    assert_eq!(only["total"]["runs"], 1, "{only}");
    let text = env.ok(&env.root, &["cost"], &[]);
    assert!(
        text.contains("Total: est. $0.84 API cost, 76k tokens"),
        "{text}"
    );
}

#[test]
fn failing_checks_start_a_fixer_in_the_same_lane() {
    let env = Env::new(&[(
        "pons.toml",
        "[fix]\nmax_attempts = 2\n\n[[check]]\nname = \"has-fix\"\nrun = \"test -f fixed.txt\"\n",
    )]);
    let lane = env.json(&["lane", "new", "feat", "-i", "add the feature"], &[]);
    let lane_dir = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(lane_dir.join("feature.txt"), "feature\n").unwrap();

    // land --test --fix: the check fails, nothing lands, a fixer starts.
    let out = env.run(
        &env.root,
        &["--json", "land", "feat", "--test", "--fix"],
        &[("FAKE_WRITE", "fixed.txt")],
    );
    assert!(!out.status.success(), "failing checks never land");
    let outcome: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(outcome["land"], Value::Null, "{outcome}");
    assert_eq!(outcome["test"]["passed"], false);
    assert_eq!(outcome["fix"]["kind"], "fix", "{outcome}");
    assert_eq!(outcome["fix"]["lane"], "feat", "{outcome}");
    assert_eq!(outcome["fix"]["lane_path"], lane["path"], "same lane");
    env.wait_for("feat");

    let prompt = env.prompt(0);
    assert!(prompt.contains("add the feature"), "intent: {prompt}");
    assert!(prompt.contains("### has-fix (fail: exit 1)"), "{prompt}");
    assert!(prompt.contains("test -f fixed.txt"), "{prompt}");
    assert!(prompt.contains("not the checks"), "{prompt}");
    assert!(prompt.contains("handoff note"), "{prompt}");
    assert!(
        lane_dir.join("fixed.txt").exists(),
        "the fixer worked in the lane"
    );

    // The fixer's work isn't landed until someone lands it.
    assert_eq!(env.json(&["log"], &[]).as_array().unwrap().len(), 0);

    // A second attempt (max_attempts = 2 in trunk's pons.toml); this fixer
    // doesn't manage it. The first run moves to the history.
    std::fs::remove_file(lane_dir.join("fixed.txt")).unwrap();
    let out = env.run(&env.root, &["--json", "test", "feat", "--fix"], &[]);
    assert!(!out.status.success());
    let outcome: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(outcome["fix"]["kind"], "fix", "{outcome}");
    env.wait_for("feat");
    assert!(env.prompt(1).contains("### has-fix"));
    let history = env.home.join("agents").join("history");
    assert_eq!(
        std::fs::read_dir(&history).unwrap().count(),
        3,
        "json, log, exit"
    );

    // Then no more.
    let out = env.run(&env.root, &["--json", "test", "feat", "--fix"], &[]);
    assert!(!out.status.success());
    let outcome: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(outcome["passed"], false, "{outcome}");
    assert_eq!(outcome["fix"], Value::Null, "{outcome}");
    assert!(
        outcome["fix_skipped"]
            .as_str()
            .unwrap()
            .contains("max_attempts"),
        "{outcome}"
    );

    std::fs::write(lane_dir.join("fixed.txt"), "by hand\n").unwrap();
    let landed = env.json(&["land", "feat", "--test"], &[]);
    assert!(landed["land"]["commit_id"].is_string(), "{landed}");
    let log = env.json(&["log"], &[]);
    assert_eq!(log[0]["runs"]["fix_runs"], 2, "{log}");
    assert_eq!(log[0]["runs"]["cost_usd"], 0.84, "{log}");
}

#[test]
fn ask_finds_the_code_and_the_change_behind_it() {
    let env = Env::new(&[("src/other.rs", "fn unrelated() {}\n")]);
    let lane = env.json(
        &[
            "lane",
            "new",
            "retry",
            "-i",
            "retry token refresh three times",
        ],
        &[],
    );
    let lane_dir = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::create_dir_all(lane_dir.join("src")).unwrap();
    std::fs::write(
        lane_dir.join("src/auth.rs"),
        "// Auth client.\nfn refresh_token_retry() {\n    for _ in 0..3 {}\n}\n",
    )
    .unwrap();
    let landed = env.json(&["land", "retry"], &[]);
    let change_id = landed["change_id"].as_str().unwrap().to_owned();

    let ctx = env.json(
        &[
            "ask",
            "Why does refresh_token_retry loop?",
            "--context-only",
        ],
        &[],
    );
    assert_eq!(ctx["answer"], Value::Null);
    let context = &ctx["context"];
    assert_eq!(context["keywords"][0], "refresh_token_retry", "{ctx}");
    assert_eq!(context["files"][0]["path"], "src/auth.rs", "{ctx}");
    assert_eq!(context["files"][0]["matches"][0]["line"], 2, "{ctx}");
    assert!(
        context["files"][0]["excerpt"]
            .as_str()
            .unwrap()
            .contains("fn refresh_token_retry"),
        "{ctx}"
    );
    let change = context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["change_id"] == change_id.as_str())
        .unwrap_or_else(|| panic!("change behind the line: {ctx}"));
    assert_eq!(change["intent"], "retry token refresh three times");
    assert_eq!(change["lane"], "retry");
    assert_eq!(
        context["recent_landings"][0]["intent"],
        "retry token refresh three times"
    );
    assert!(
        !std::fs::read_dir(&env.out).unwrap().any(|_| true),
        "--context-only runs no agent"
    );

    let answer = format!("It retries because of [change {}].", &change_id[..12]);
    let asked = env.json(
        &["ask", "Why does refresh_token_retry loop?"],
        &[("FAKE_ANSWER", &answer)],
    );
    assert_eq!(asked["answer"], answer.as_str(), "{asked}");
    assert_eq!(asked["cited_change_ids"][0], change_id.as_str(), "{asked}");
    assert_eq!(asked["cited_lanes"][0], "retry", "{asked}");
    assert_eq!(asked["usage"]["cost_usd"], 0.42, "{asked}");
    let args = env.args(0);
    assert!(args.contains("plan"), "read-only: {args}");
    assert!(args.contains("--disallowedTools"), "{args}");
    let prompt = env.prompt(0);
    assert!(prompt.contains("Why does refresh_token_retry loop?"));
    assert!(
        prompt.contains("retry token refresh three times"),
        "{prompt}"
    );

    let text = env.ok(
        &env.root,
        &["ask", "Why does refresh_token_retry loop?"],
        &[("FAKE_ANSWER", &answer)],
    );
    assert!(text.contains("cited: "), "{text}");
}

#[test]
fn agent_started_from_an_issue_gets_the_issue_in_its_prompt() {
    let env = Env::new(&[]);
    let issue = env.json(
        &[
            "issue",
            "new",
            "-t",
            "Speed up lane creation",
            "-b",
            "Cloning takes 3s on big repos.",
            "-l",
            "type: perf",
        ],
        &[],
    );
    let key = issue["key"].as_str().unwrap();
    env.json(&["agent", "start", "speed", "--issue", key], &[]);
    env.wait_for("speed");
    let prompt = env.prompt(0);
    assert!(
        prompt.contains(&format!("Work on issue {key}: Speed up lane creation")),
        "{prompt}"
    );
    assert!(
        prompt.contains("Cloning takes 3s on big repos."),
        "{prompt}"
    );
    assert!(prompt.contains("Labels: type: perf"), "{prompt}");
    let lane = env.json(&["lane", "show", "speed"], &[]);
    assert_eq!(lane["intent"], "Speed up lane creation");
    assert_eq!(lane["issue"]["key"], key);
}

#[test]
fn a_long_task_becomes_a_short_lane_intent() {
    let env = Env::new(&[]);
    let task = "Sign the macOS build on the mini. Then check it:\n- run codesign";
    env.json(&["agent", "start", "signing", "-t", task], &[]);
    let run = env.wait_for("signing");
    let short = "Sign the macOS build on the mini.";
    assert_eq!(run["task"], short);
    let lane = env.json(&["lane", "show", "signing"], &[]);
    assert_eq!(lane["intent"], short);
    // The agent still gets all of it.
    assert!(env.prompt(0).contains(task), "{}", env.prompt(0));
}
