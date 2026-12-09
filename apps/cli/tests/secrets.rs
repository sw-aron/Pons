//! The secrets broker end to end, with the insecure file backend
//! (`PONS_SECRET_BACKEND=file:<dir>`, tests only) instead of a keychain and
//! a fake `claude` on PATH.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const VALUE: &str = "sk_test_FAKE0123456789abcdefXYZ";
const VALUE2: &str = "sk_test_ROTATED9876543210zyxwv";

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

/// Stand-in for Claude Code: records its prompt and a checksum of
/// $STRIPE_KEY (or "none"), then leaks the key into its output the way a
/// careless agent would.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for last; do :; done
n=0
while ! mkdir "$FAKE_OUT/claim-prompt-$n" 2>/dev/null; do n=$((n+1)); done
printf '%s' "$last" > "$FAKE_OUT/prompt-$n.txt"
if [ -n "$STRIPE_KEY" ]; then
  printf 'STRIPE_KEY %s\n' "$(printf '%s' "$STRIPE_KEY" | cksum)" > "$FAKE_OUT/env-$n.txt"
else
  echo none > "$FAKE_OUT/env-$n.txt"
fi
echo '{"type":"system","subtype":"init","model":"claude-test"}'
echo "debug: key is $STRIPE_KEY"
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"using '"$STRIPE_KEY"'"}]}}'
if [ -n "$FAKE_SLEEP" ]; then sleep "$FAKE_SLEEP"; fi
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
"#;

struct Env {
    tmp: tempfile::TempDir,
    root: PathBuf,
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
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            out,
            tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"], &[]);
        env
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn keychain(&self) -> PathBuf {
        self.tmp.path().join("fake-keychain")
    }

    fn command(&self, args: &[&str], extra: &[(&str, &str)]) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", self.tmp.path().join("no-daemon.sock"))
            .env("PONS_HOME", self.home())
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.keychain().display()),
            )
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            .env_remove("FAKE_SLEEP")
            .env_remove("STRIPE_KEY")
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_THREAD")
            .stdin(Stdio::null());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        self.command(args, extra).output().unwrap()
    }

    fn ok(&self, args: &[&str], extra: &[(&str, &str)]) -> String {
        let out = self.run(args, extra);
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
        serde_json::from_str(&self.ok(&full, extra)).unwrap()
    }

    /// `pons secret set NAME` with the value on stdin.
    fn set(&self, name: &str, value: &str) -> Value {
        let mut child = self
            .command(&["--json", "secret", "set", name], &[])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{value}\n").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "secret set: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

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

    fn fake(&self, file: &str) -> String {
        std::fs::read_to_string(self.out.join(file)).unwrap()
    }

    fn lane_path(&self, lane: &str) -> PathBuf {
        let view = self.json(&["lane", "new", lane, "-i", "test"], &[]);
        let path = view["path"]
            .as_str()
            .or_else(|| view["lane"]["path"].as_str())
            .unwrap();
        PathBuf::from(path)
    }
}

fn cksum(value: &str) -> String {
    let mut child = Command::new("cksum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(value.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    format!("STRIPE_KEY {}", String::from_utf8_lossy(&out.stdout))
}

#[test]
fn set_and_list_never_reveal_the_value() {
    let env = Env::new(&[]);
    let meta = env.set("STRIPE_KEY", VALUE);
    assert_eq!(meta["name"], "STRIPE_KEY");
    assert_eq!(meta["version"], 1);
    assert!(!meta.to_string().contains(VALUE));
    // Scoped to the repo it was set in.
    assert_eq!(meta["global"], false, "{meta}");
    assert_eq!(meta["repos"].as_array().unwrap().len(), 1, "{meta}");

    let list = env.json(&["secret", "list"], &[]);
    assert_eq!(list[0]["name"], "STRIPE_KEY");
    assert_eq!(list[0]["in_scope"], true);
    assert!(!list.to_string().contains(VALUE));
    let text = env.ok(&["secret", "list"], &[]);
    assert!(
        text.contains("STRIPE_KEY") && !text.contains(VALUE),
        "{text}"
    );
    // The metadata file holds no value; the (fake) keychain does.
    let meta_file = std::fs::read_to_string(env.home().join("secrets.toml")).unwrap();
    assert!(!meta_file.contains(VALUE), "{meta_file}");
    assert_eq!(
        std::fs::read_to_string(env.keychain().join("STRIPE_KEY")).unwrap(),
        VALUE
    );

    // No value on argv: there is no positional value argument.
    let out = env.run(&["secret", "set", "OTHER", VALUE], &[]);
    assert!(!out.status.success());

    // Agents can't grant themselves access.
    let out = env.run(
        &["secret", "grant", "STRIPE_KEY", "--to", "agent:claude"],
        &[("PONS_ACTOR", "agent:claude")],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("people"));
    let out = env.run(&["secret", "grant", "STRIPE_KEY", "--to", "claude"], &[]);
    assert!(!out.status.success(), "selector form is checked");

    let removed = env.json(&["secret", "rm", "STRIPE_KEY"], &[]);
    assert_eq!(removed["removed"], true);
    assert!(!env.keychain().join("STRIPE_KEY").exists());
    assert_eq!(env.json(&["secret", "list"], &[]), json!([]));
}

#[test]
fn grants_inject_into_agents_and_revoking_stops_it() {
    let env = Env::new(&[]);
    env.set("STRIPE_KEY", VALUE);

    // Not granted: the agent gets nothing.
    env.json(&["agent", "start", "a0", "-t", "work"], &[]);
    env.wait_for("a0");
    assert_eq!(env.fake("env-0.txt"), "none\n");
    assert!(!env.fake("prompt-0.txt").contains("STRIPE_KEY"));

    env.ok(
        &["secret", "grant", "STRIPE_KEY", "--to", "agent:claude"],
        &[],
    );
    let started = env.json(&["agent", "start", "a1", "-t", "work"], &[]);
    assert_eq!(started["secrets"][0]["name"], "STRIPE_KEY", "{started}");
    assert!(!started.to_string().contains(VALUE));
    let done = env.wait_for("a1");
    assert_eq!(env.fake("env-1.txt"), cksum(VALUE));
    let prompt = env.fake("prompt-1.txt");
    assert!(prompt.contains("STRIPE_KEY"), "names are listed: {prompt}");
    assert!(!prompt.contains(VALUE), "values never are");

    // The agent printed the key; the log shows a reference instead.
    let log = env.json(&["agent", "log", "a1"], &[]);
    let output = log["output"].as_str().unwrap();
    assert!(
        output.contains("debug: key is [secret:STRIPE_KEY]"),
        "{output}"
    );
    assert!(output.contains("using [secret:STRIPE_KEY]"), "{output}");
    assert!(!output.contains(VALUE), "{output}");
    // And the raw file is scrubbed once the run is over.
    let raw = std::fs::read_to_string(done["log"].as_str().unwrap()).unwrap();
    assert!(!raw.contains(VALUE), "{raw}");
    assert!(raw.contains("[secret:STRIPE_KEY]"));

    // A lane grant works without an agent grant.
    env.ok(
        &["secret", "revoke", "STRIPE_KEY", "--from", "agent:claude"],
        &[],
    );
    env.json(&["agent", "start", "a2", "-t", "work"], &[]);
    env.wait_for("a2");
    assert_eq!(
        env.fake("env-2.txt"),
        "none\n",
        "revoked: next run lacks it"
    );

    env.ok(&["secret", "grant", "STRIPE_KEY", "--to", "lane:a3"], &[]);
    env.json(&["agent", "start", "a3", "-t", "work"], &[]);
    env.wait_for("a3");
    assert_eq!(env.fake("env-3.txt"), cksum(VALUE));
}

#[test]
fn rotation_marks_running_agents_stale() {
    let env = Env::new(&[]);
    env.set("STRIPE_KEY", VALUE);
    env.ok(
        &["secret", "grant", "STRIPE_KEY", "--to", "all-agents"],
        &[],
    );
    env.json(
        &["agent", "start", "slow", "-t", "work"],
        &[("FAKE_SLEEP", "30")],
    );
    // Rotate only once the agent has printed the old value: the scrub at
    // rotation covers what's in the log by then (later output can't be
    // matched once the old value has left the keychain).
    let log_path = env.json(&["agent", "log", "slow"], &[])["log"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !std::fs::read_to_string(&log_path)
        .unwrap_or_default()
        .contains(VALUE)
    {
        assert!(std::time::Instant::now() < deadline, "agent never printed");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut child = env
        .command(&["--json", "secret", "rotate", "STRIPE_KEY"], &[])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(VALUE2.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let rotated: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rotated["version"], 2);

    let list = env.json(&["secret", "list"], &[]);
    let stale = &list[0]["stale_runs"];
    assert_eq!(stale[0]["lane"], "slow", "{list}");
    assert_eq!(stale[0]["version"], 1);
    let text = env.ok(&["secret", "list"], &[]);
    assert!(text.contains("stale"), "{text}");

    env.ok(&["agent", "stop", "slow"], &[]);
    // The old value was scrubbed from the log before it left the keychain.
    let log = env.json(&["agent", "log", "slow"], &[]);
    let raw = std::fs::read_to_string(log["log"].as_str().unwrap()).unwrap();
    assert!(!raw.contains(VALUE), "{raw}");
    let list = env.json(&["secret", "list"], &[]);
    assert_eq!(list[0]["stale_runs"], json!([]));
}

#[test]
fn checks_get_needed_secrets_and_output_is_redacted() {
    let env = Env::new(&[(
        "pons.toml",
        "[secrets]\nneeds = [\"STRIPE_KEY\"]\n\n[[check]]\nname = \"uses-key\"\nrun = 'echo \"key=$STRIPE_KEY\"; test -n \"$STRIPE_KEY\"'\n",
    )]);
    env.set("STRIPE_KEY", VALUE);
    let lane = env.lane_path("chk");
    std::fs::write(lane.join("a.txt"), "hello\n").unwrap();
    let outcome = env.json(&["test", "chk"], &[]);
    assert_eq!(outcome["passed"], true, "{outcome}");
    let output = outcome["results"][0]["output"].as_str().unwrap();
    assert!(output.contains("key=[secret:STRIPE_KEY]"), "{output}");
    assert!(!outcome.to_string().contains(VALUE));
    // What's stored in the metadata is redacted too.
    let review = env.json(&["review", "chk"], &[]);
    assert!(!review.to_string().contains(VALUE), "{review}");
    let db = std::fs::read(env.root.join(".pons/pons.db")).unwrap();
    assert!(
        !String::from_utf8_lossy(&db).contains(VALUE),
        "no value in pons.db"
    );
}

#[test]
fn land_refuses_a_change_containing_a_secret_value() {
    let env = Env::new(&[]);
    env.set("STRIPE_KEY", VALUE);
    let lane = env.lane_path("leak");
    std::fs::write(lane.join("config.txt"), format!("stripe: {VALUE}\n")).unwrap();

    let scan = env.run(&["--json", "scan", "leak"], &[]);
    assert!(!scan.status.success());
    let scan: Value = serde_json::from_slice(&scan.stdout).unwrap();
    assert_eq!(
        scan[0]["findings"][0]["kind"], "Pons secret STRIPE_KEY",
        "{scan}"
    );
    assert_eq!(scan[0]["findings"][0]["redacted"], "[secret:STRIPE_KEY]");
    assert!(!scan.to_string().contains(VALUE));

    let out = env.run(&["land", "leak"], &[]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("STRIPE_KEY") && err.contains("config.txt:1"),
        "{err}"
    );
    assert!(!err.contains(VALUE), "{err}");

    // An explicit waiver lands it (the person decided).
    env.ok(&["land", "leak", "--allow-secret", "config.txt:1"], &[]);
}

#[test]
fn import_env_and_secret_run() {
    let env = Env::new(&[]);
    let dotenv = env.root.join(".env");
    let original =
        format!("# keys\nexport STRIPE_KEY={VALUE}\nEMPTY=\nDB_URL=\"postgres://u:p@h/db\"\n");
    std::fs::write(&dotenv, &original).unwrap();

    let outcome = env.json(&["secret", "import-env", ".env"], &[]);
    assert_eq!(outcome["imported"], json!(["STRIPE_KEY", "DB_URL"]));
    assert_eq!(outcome["skipped"][0]["name"], "EMPTY");
    assert_eq!(outcome["replaced"], false);
    assert_eq!(
        std::fs::read_to_string(&dotenv).unwrap(),
        original,
        "untouched without --replace"
    );
    assert!(!outcome.to_string().contains(VALUE));

    let outcome = env.json(&["secret", "import-env", ".env", "--replace"], &[]);
    assert_eq!(outcome["replaced"], true);
    let replaced = std::fs::read_to_string(&dotenv).unwrap();
    assert_eq!(
        replaced,
        "# keys\nexport STRIPE_KEY=pons-secret:STRIPE_KEY\nEMPTY=\nDB_URL=pons-secret:DB_URL\n"
    );
    // Importing again skips the references.
    let again = env.json(&["secret", "import-env", ".env"], &[]);
    assert_eq!(again["imported"], json!([]));

    // A person gets every secret in scope; output is redacted with --json.
    let run = env.json(
        &[
            "secret",
            "run",
            "--",
            "sh",
            "-c",
            "echo \"$STRIPE_KEY $DB_URL\"",
        ],
        &[],
    );
    assert_eq!(run["exit_code"], 0);
    assert_eq!(
        run["stdout"].as_str().unwrap().trim(),
        "[secret:STRIPE_KEY] [secret:DB_URL]"
    );
    // An agent gets only what was granted.
    let run = env.json(
        &[
            "secret",
            "run",
            "--",
            "sh",
            "-c",
            "echo \"${STRIPE_KEY:-unset}\"",
        ],
        &[("PONS_ACTOR", "agent:codex")],
    );
    assert_eq!(run["stdout"].as_str().unwrap().trim(), "unset");
    // Exit codes pass through.
    let out = env.run(&["secret", "run", "--", "sh", "-c", "exit 3"], &[]);
    assert_eq!(out.status.code(), Some(3));
}

struct Mcp {
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "pons mcp exited"
            );
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    fn call(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    }
}

#[test]
fn mcp_refuses_inline_values_and_never_returns_them() {
    let env = Env::new(&[]);
    let start = |actor: &str| {
        let mut child = env
            .command(&["mcp"], &[("PONS_ACTOR", actor), ("MY_KEY", VALUE)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut mcp = Mcp {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            next_id: 1,
        };
        mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "pons-test", "version": "0" }
            }),
        );
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

        (child, mcp)
    };
    let (mut child, mut mcp) = start("human:owner");

    let (is_error, text) = mcp.call(
        "pons_secret_set",
        json!({ "name": "STRIPE_KEY", "value": VALUE }),
    );
    assert!(is_error, "{text}");
    assert!(text.contains("transcripts"), "{text}");
    assert!(!env.keychain().join("STRIPE_KEY").exists());

    let (is_error, text) = mcp.call(
        "pons_secret_set",
        json!({ "name": "STRIPE_KEY", "from_env": "MY_KEY" }),
    );
    assert!(!is_error, "{text}");
    assert!(!text.contains(VALUE), "{text}");

    let (is_error, text) = mcp.call("pons_secret_list", json!({}));
    assert!(
        !is_error && text.contains("STRIPE_KEY") && !text.contains(VALUE),
        "{text}"
    );

    drop(mcp);
    let _ = child.kill();
    let _ = child.wait();
    let (mut child, mut mcp) = start("agent:claude");
    let (is_error, text) = mcp.call(
        "pons_secret_set",
        json!({ "name": "ANOTHER_KEY", "from_env": "MY_KEY" }),
    );
    assert!(is_error && text.contains("owner's approval"), "{text}");
    assert!(!env.keychain().join("ANOTHER_KEY").exists());

    // Granting needs a person.
    let (is_error, _) = mcp.call(
        "pons_secret_grant",
        json!({ "name": "STRIPE_KEY", "selector": "agent:claude" }),
    );
    assert!(is_error);
    let (is_error, text) = mcp.call(
        "pons_secret_grant",
        json!({ "name": "STRIPE_KEY", "selector": "agent:claude", "confirm_human": true }),
    );
    assert!(is_error, "the server's actor is an agent: {text}");

    let echo = json!({ "command": ["sh", "-c", "echo \"${STRIPE_KEY:-unset}\""] });
    let (_, text) = mcp.call("pons_secret_run", echo.clone());
    let run: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        run["stdout"].as_str().unwrap().trim(),
        "unset",
        "not granted"
    );

    env.ok(
        &["secret", "grant", "STRIPE_KEY", "--to", "agent:claude"],
        &[],
    );
    let (_, text) = mcp.call("pons_secret_run", echo);
    let run: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(run["secrets"], json!(["STRIPE_KEY"]));
    assert_eq!(
        run["stdout"].as_str().unwrap().trim(),
        "[secret:STRIPE_KEY]",
        "injected and redacted"
    );
    drop(mcp);
    let _ = child.kill();
    let _ = child.wait();
}
