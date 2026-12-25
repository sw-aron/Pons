//! Agent settings (#90) end to end: `pons agent config`, its MCP tools, and
//! `pons agent start` passing the resolved model and effort to fake
//! `claude` and `codex` on PATH (no real model calls, no network).

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

/// Answers `auth status` like a signed-in Claude Code; otherwise records
/// its arguments (one per line) and prints a result event.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = auth ]; then
  echo '{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","email":"x@example.com"}'
  exit 0
fi
n=0
while ! mkdir "$FAKE_OUT/claim-claude-$n" 2>/dev/null; do n=$((n+1)); done
for a; do echo "$a"; done > "$FAKE_OUT/claude-$n.txt"
echo '{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
"#;

const FAKE_CODEX: &str = r#"#!/bin/sh
if [ "$1" = login ]; then echo "Logged in using ChatGPT"; exit 0; fi
n=0
while ! mkdir "$FAKE_OUT/claim-codex-$n" 2>/dev/null; do n=$((n+1)); done
for a; do echo "$a"; done > "$FAKE_OUT/codex-$n.txt"
printf '%s/%s' "${OPENAI_API_KEY+set}" "${CODEX_API_KEY+set}" > "$FAKE_OUT/billing-$n"
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Done."}}'
echo '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'
"#;

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    socket: PathBuf,
    out: PathBuf,
    path: String,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        let out = tmp.path().join("fake-out");
        for dir in [&root, &bin, &out] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (name, script) in [("claude", FAKE_CLAUDE), ("codex", FAKE_CODEX)] {
            std::fs::write(bin.join(name), script).unwrap();
            Command::new("chmod")
                .arg("+x")
                .arg(bin.join(name))
                .status()
                .unwrap();
        }
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            home: tmp.path().join("home"),
            socket: tmp.path().join("no-daemon.sock"),
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            out,
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            // This test checks what's detected: only the fakes above, since
            // the testkit's guard refuses any real CLI.
            .env("PONS_AGENT_DETECT", "on")
            .env_remove("PONS_THREAD")
            .env_remove("PONS_ACTOR");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "pons {args:?} should fail");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full)).unwrap()
    }

    fn wait_for(&self, lane: &str) {
        for _ in 0..150 {
            let runs = self.json(&["agent", "list"]);
            if runs
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["lane"] == lane && r["running"] == false)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("agent in {lane} never finished");
    }

    /// The arguments the n-th run of a fake CLI got.
    fn args(&self, cli: &str, n: usize) -> Vec<String> {
        std::fs::read_to_string(self.out.join(format!("{cli}-{n}.txt")))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn after(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

#[test]
fn codex_billing_keys_require_explicit_opt_in_for_lanes_and_ask() {
    let env = Env::new();
    let launch = |args: &[&str], allowed: &str| {
        let out = env
            .command()
            .args(args)
            .env("PONS_ALLOW_API_BILLING", allowed)
            .env("OPENAI_API_KEY", "synthetic")
            .env("CODEX_API_KEY", "synthetic")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    for (i, (setting, expected)) in [("false", "/"), ("yes", "set/set")].iter().enumerate() {
        let lane = format!("billing-{i}");
        launch(
            &[
                "agent",
                "start",
                &lane,
                "-t",
                "local fixture",
                "--agent",
                "codex",
            ],
            setting,
        );
        env.wait_for(&lane);
        launch(&["ask", "--agent", "codex", "What changed?"], setting);
        for n in [2 * i, 2 * i + 1] {
            let seen = std::fs::read_to_string(env.out.join(format!("billing-{n}"))).unwrap();
            assert_eq!(seen, *expected);
        }
    }
}

#[test]
fn config_round_trip_and_agent_start_flags() {
    let env = Env::new();

    // Defaults, and what's detected on PATH (the fakes, no network).
    let shown = env.json(&["agent", "config", "show"]);
    let s = &shown["settings"];
    assert_eq!(s["soft_cap"], 0);
    assert_eq!(s["orchestrator"]["subscription"], "claude");
    assert_eq!(
        s["subscriptions"]["claude"]["models"],
        json!(["opus", "sonnet", "haiku"])
    );
    assert_eq!(
        s["subscriptions"]["codex"]["roles"],
        json!(["orchestrator", "coordinator", "worker"])
    );
    let status = |name: &str| {
        shown["status"]
            .as_array()
            .unwrap()
            .iter()
            .find(|st| st["name"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(status("claude")["signed_in"], true);
    assert_eq!(status("claude")["plan"], "max");
    assert!(
        status("claude").get("email").is_none(),
        "no personal details"
    );
    assert_eq!(status("codex")["auth"], "ChatGPT");
    let text = env.ok(&["agent", "config", "show"]);
    assert!(text.contains("claude: enabled"), "{text}");
    assert!(text.contains("presets: none"), "{text}");

    // Set and validate.
    env.ok(&[
        "agent",
        "config",
        "set",
        "subscriptions.codex.default_model",
        "gpt-6-sol",
    ]);
    env.ok(&[
        "agent",
        "config",
        "set",
        "subscriptions.codex.default_effort",
        "high",
    ]);
    env.ok(&[
        "agent",
        "config",
        "set",
        "presets.quick.subscription",
        "claude",
    ]);
    env.ok(&["agent", "config", "set", "presets.quick.model", "haiku"]);
    let set = env.json(&["agent", "config", "set", "presets.quick.effort", "low"]);
    assert_eq!(set["presets"]["quick"]["model"], "haiku");
    let err = env.fails(&[
        "agent",
        "config",
        "set",
        "subscriptions.claude.default_model",
        "gpt-9",
    ]);
    assert!(err.contains("unknown model"), "{err}");
    let err = env.fails(&[
        "agent",
        "config",
        "set",
        "subscriptions.claude.colour",
        "red",
    ]);
    assert!(err.contains("unknown key"), "{err}");
    env.ok(&[
        "agent",
        "config",
        "set",
        "orchestrator.subscription",
        "codex",
    ]);
    env.ok(&[
        "agent",
        "config",
        "set",
        "orchestrator.subscription",
        "claude",
    ]);
    let file = std::fs::read_to_string(env.home.join("agents.toml")).unwrap();
    assert!(file.contains("gpt-6-sol"), "{file}");

    // Per-repo override.
    env.ok(&["agent", "config", "set", "soft_cap", "3", "--here"]);
    assert_eq!(
        env.json(&["agent", "config", "show"])["settings"]["soft_cap"],
        3
    );
    assert!(env.root.join(".pons/agents.toml").exists());
    assert!(
        !std::fs::read_to_string(env.home.join("agents.toml"))
            .unwrap()
            .contains("soft_cap")
    );
    env.ok(&["agent", "config", "unset", "soft_cap", "--here"]);
    assert_eq!(
        env.json(&["agent", "config", "show"])["settings"]["soft_cap"],
        0
    );

    // Codex with its defaults: -m and the reasoning effort override.
    let run = env.json(&["agent", "start", "cx", "-t", "do x", "--agent", "codex"]);
    assert_eq!(run["agent"], "codex");
    assert_eq!(run["model"], "gpt-6-sol");
    assert_eq!(run["effort"], "high");
    assert_eq!(run["role"], "worker");
    env.wait_for("cx");
    let args = env.args("codex", 0);
    assert_eq!(after(&args, "-m").as_deref(), Some("gpt-6-sol"));
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("features=") && arg.contains("apps = false"))
    );
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("projects=") && arg.contains("untrusted"))
    );
    assert!(args.iter().any(|arg| arg.starts_with("mcp_servers=")));
    assert!(args.iter().any(|arg| arg == "--"));
    assert!(
        args.contains(&"model_reasoning_effort=\"high\"".to_owned()),
        "{args:?}"
    );

    // A preset: claude with --model and --effort; an explicit effort wins.
    let run = env.json(&[
        "agent", "start", "q", "-t", "do q", "--preset", "quick", "--effort", "medium",
    ]);
    assert_eq!(run["agent"], "claude");
    env.wait_for("q");
    let args = env.args("claude", 0);
    assert_eq!(after(&args, "--model").as_deref(), Some("haiku"));
    assert_eq!(after(&args, "--effort").as_deref(), Some("medium"));

    // No subscription named: Pons picks (and says how).
    let run = env.json(&["agent", "start", "auto", "-t", "do auto"]);
    assert!(run["picked"].as_str().is_some(), "{run}");
    env.wait_for("auto");

    // Refusals with clear errors.
    let err = env.fails(&[
        "agent",
        "start",
        "bad1",
        "-t",
        "x",
        "--agent",
        "claude",
        "--model",
        "gpt-6-sol",
    ]);
    assert!(err.contains("unknown model"), "{err}");
    env.ok(&[
        "agent",
        "config",
        "set",
        "subscriptions.codex.roles",
        "coordinator,worker",
    ]);
    let err = env.fails(&[
        "agent",
        "start",
        "bad2",
        "-t",
        "x",
        "--agent",
        "codex",
        "--role",
        "orchestrator",
    ]);
    assert!(err.contains("may not serve the orchestrator role"), "{err}");
    let err = env.fails(&["agent", "start", "bad3", "-t", "x", "--effort", "ludicrous"]);
    assert!(err.contains("unknown effort"), "{err}");
    env.ok(&[
        "agent",
        "config",
        "set",
        "subscriptions.codex.enabled",
        "false",
    ]);
    let err = env.fails(&["agent", "start", "bad4", "-t", "x", "--agent", "codex"]);
    assert!(err.contains("disabled"), "{err}");

    // Removing a preset.
    env.ok(&["agent", "config", "unset", "presets.quick"]);
    let err = env.fails(&["agent", "start", "bad5", "-t", "x", "--preset", "quick"]);
    assert!(err.contains("unknown preset"), "{err}");
}

#[test]
fn agent_config_over_mcp() {
    let env = Env::new();
    let mut child = env
        .command()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut id = 0;
    let mut request = |method: &str, params: Value| -> Value {
        id += 1;
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
        )
        .unwrap();
        stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "pons mcp exited");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    };
    request(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
    );
    let mut call = |name: &str, args: Value| -> (bool, Value) {
        let r = request("tools/call", json!({ "name": name, "arguments": args }));
        let text = r["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (
            r["isError"].as_bool().unwrap_or(false),
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    };
    let (err, options) = call("pons_agent_options", json!({}));
    assert!(!err, "{options}");
    assert_eq!(
        options["settings"]["subscriptions"]["claude"]["enabled"],
        true
    );
    assert!(options["status"].is_array());

    let (err, set) = call(
        "pons_agent_config_set",
        json!({ "key": "subscriptions.claude.models", "value": "opus, sonnet" }),
    );
    assert!(!err, "{set}");
    assert_eq!(
        set["subscriptions"]["claude"]["models"],
        json!(["opus", "sonnet"])
    );
    let (err, msg) = call(
        "pons_agent_config_set",
        json!({ "key": "orchestrator.model", "value": "haiku" }),
    );
    assert!(err, "haiku is no longer listed: {msg}");
    let (err, unset) = call(
        "pons_agent_config_unset",
        json!({ "key": "subscriptions.claude.models" }),
    );
    assert!(!err, "{unset}");
    assert_eq!(
        unset["subscriptions"]["claude"]["models"],
        json!(["opus", "sonnet", "haiku"])
    );

    // Progress uses the same owner-only config path, defaults and validation
    // from both surfaces, without adding another command or tool.
    assert_eq!(
        options["settings"]["progress"],
        json!({
            "show_after_secs":120,"refresh_secs":30,"stalled_after_secs":600,"notify":"stalled"
        })
    );
    for (key, value) in [
        ("progress.show_after_secs", "60"),
        ("progress.refresh_secs", "15"),
        ("progress.stalled_after_secs", "900"),
        ("progress.notify", "changes"),
    ] {
        let (err, set) = call("pons_agent_config_set", json!({"key":key,"value":value}));
        assert!(!err, "{set}");
        assert_eq!(
            env.json(&["agent", "config", "show"])["settings"]["progress"],
            set["progress"]
        );
        env.ok(&["agent", "config", "unset", key]);
        let (_, shown) = call("pons_agent_options", json!({}));
        assert_eq!(
            shown["settings"]["progress"],
            options["settings"]["progress"]
        );
        let (err, _) = call(
            "pons_agent_config_set",
            json!({"key":key,"value":value,"here":true}),
        );
        assert!(err, "repo overrides are refused");
    }
    for (key, value) in [
        ("progress.refresh_secs", "0"),
        ("progress.notify", "periodic"),
        ("progress.stalled_after_secs", "1"),
    ] {
        assert!(call("pons_agent_config_set", json!({"key":key,"value":value})).0);
        assert!(
            !env.run(&["agent", "config", "set", key, value])
                .status
                .success()
        );
    }

    // The CLI sees what MCP wrote.
    env.ok(&["agent", "config", "set", "soft_cap", "5"]);
    let (_, options) = call("pons_agent_options", json!({}));
    assert_eq!(options["settings"]["soft_cap"], 5);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn progress_and_provider_config_changes_are_refused_in_runs() {
    let env = Env::new();
    let before = env.json(&["agent", "config", "show"])["settings"].clone();
    for (identity, value) in [
        ("PONS_ACTOR", "agent:main-chat"),
        ("PONS_CHAT", env.root.to_str().unwrap()),
        ("PONS_LANE", "worker"),
    ] {
        for (key, setting) in [
            ("progress.refresh_secs", "15"),
            ("progress.notify", "off"),
            ("orchestrator.subscription", "codex"),
        ] {
            for args in [
                vec!["agent", "config", "set", key, setting],
                vec!["agent", "config", "unset", key],
            ] {
                let out = env
                    .command()
                    .args(&args)
                    .env(identity, value)
                    .output()
                    .unwrap();
                assert!(!out.status.success(), "{args:?} with {identity}");
                assert!(String::from_utf8_lossy(&out.stderr).contains("owner"));
            }
        }
    }
    assert_eq!(env.json(&["agent", "config", "show"])["settings"], before);
}

#[test]
fn orchestrator_provider_switch_resets_model_and_effort() {
    let env = Env::new();
    for (key, value) in [
        ("orchestrator.model", "haiku"),
        ("orchestrator.effort", "max"),
    ] {
        env.ok(&["agent", "config", "set", key, value]);
    }
    let settings = env.json(&[
        "agent",
        "config",
        "set",
        "orchestrator.subscription",
        "codex",
    ]);
    assert_eq!(settings["orchestrator"]["subscription"], "codex");
    assert!(settings["orchestrator"]["model"].is_null());
    assert!(settings["orchestrator"]["effort"].is_null());
    assert!(
        env.fails(&["agent", "config", "set", "orchestrator.model", "opus"])
            .contains("codex")
    );
    assert!(
        env.fails(&["agent", "config", "set", "orchestrator.effort", "max"])
            .contains("codex")
    );
    env.ok(&["agent", "config", "set", "orchestrator.model", "gpt-6-sol"]);
    let same = env.json(&[
        "agent",
        "config",
        "set",
        "orchestrator.subscription",
        "codex",
    ]);
    assert_eq!(same["orchestrator"]["model"], "gpt-6-sol");
    let settings = env.json(&[
        "agent",
        "config",
        "set",
        "orchestrator.subscription",
        "claude",
    ]);
    assert_eq!(settings["orchestrator"]["subscription"], "claude");
    assert!(settings["orchestrator"]["model"].is_null());
}
