//! The shared-assets library end to end through the real `pons` binary:
//! import from one repo, bundle a profile, apply to another, overrides,
//! drift, and that secret values never reach the library or a repo.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const SECRETS: [&str; 2] = ["hunter2hunter2", "sk-abcdefghijklmnop123456"];

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    pons_home: PathBuf,
    socket: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let pons_home = tmp.path().join("pons-home");
        std::fs::create_dir_all(&home).unwrap();
        Self {
            socket: tmp.path().join("ponsd.sock"),
            home,
            pons_home,
            _tmp: tmp,
        }
    }

    fn cmd(&self, dir: &Path) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(dir)
            .env("HOME", &self.home)
            .env("PONS_HOME", &self.pons_home)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env_remove("PONS_ACTOR");
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        self.cmd(dir).args(args).output().expect("run pons")
    }

    fn json(&self, dir: &Path, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(dir, &all);
        assert!(
            out.status.success(),
            "pons {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn mcp_call(&self, dir: &Path, tool: &str, args: Value) -> (bool, String) {
        let mut child = self
            .cmd(dir)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start pons mcp");
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut send = |m: Value| {
            writeln!(stdin, "{m}").unwrap();
            stdin.flush().unwrap();
        };
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}}),
        );
        let mut wait_for = |id: u64| loop {
            let mut line = String::new();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "pons mcp exited");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message;
            }
        };
        wait_for(1);
        send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": tool, "arguments": args}}));
        let result = wait_for(2)["result"].clone();
        let _ = child.kill();
        let _ = child.wait();
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    }
}

fn git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let out = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success());
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Every file under `dir` (skipping .git, .jj), concatenated.
fn all_text(dir: &Path) -> String {
    let mut out = String::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name();
            if name == ".git" || name == ".jj" {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(t) = std::fs::read_to_string(&p) {
                out.push_str(&t);
            }
        }
    }
    out
}

fn assert_no_secrets(text: &str, what: &str) {
    for s in SECRETS {
        assert!(!text.contains(s), "{what} contains a secret value:\n{text}");
    }
}

fn setup_repo_a(env: &Env, a: &Path) {
    git_repo(a);
    write(
        &a.join(".mcp.json"),
        r#"{"mcpServers":{
            "github":{"command":"npx","args":["-y","@modelcontextprotocol/server-github"],"env":{"GITHUB_TOKEN":"${GITHUB_TOKEN}"}},
            "db":{"command":"pg-mcp","args":["--readonly"],"env":{"DB_PASSWORD":"hunter2hunter2","LOG_LEVEL":"info"}},
            "remote":{"type":"http","url":"https://mcp.example.com/v1","headers":{"Authorization":"Bearer sk-abcdefghijklmnop123456"}}
        }}"#,
    );
    write(
        &a.join(".claude/skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Ship it\n---\nRun scripts/ship.sh\n",
    );
    write(
        &a.join(".claude/skills/deploy/scripts/ship.sh"),
        "#!/bin/sh\necho ship\n",
    );
    write(
        &a.join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews diffs\n---\nReview carefully.\n",
    );
    write(
        &a.join("AGENTS.md"),
        "# Repo A\n\nIntro.\n\n## Style\n\n- Use rustfmt.\n- No unwrap in libraries.\n\n## Other\n\nNot this.\n",
    );
    env.json(a, &["init"]);
}

#[test]
fn library_import_profile_apply_override_drift() {
    let env = Env::new();
    let root = env.home.parent().unwrap().to_owned();
    let a = root.join("repo-a");
    let b = root.join("repo-b");
    setup_repo_a(&env, &a);
    git_repo(&b);
    write(&b.join("AGENTS.md"), "# Repo B\n\nMy own rules.\n");
    write(
        &b.join(".mcp.json"),
        r#"{"mcpServers":{"mine":{"command":"my-server"}}}"#,
    );
    env.json(&b, &["init"]);

    // Import from repo A.
    let gh = env.json(
        &root,
        &["library", "add", "mcp", "github", "--from", "repo-a"],
    );
    assert_eq!(gh["reference"], "mcp:github");
    assert_eq!(gh["secret_refs"], json!(["GITHUB_TOKEN"]));
    let db = env.json(
        &root,
        &["library", "add", "mcp", "db", "--from", "repo-a/.mcp.json"],
    );
    assert_eq!(db["secret_refs"], json!(["DB_PASSWORD"]));
    let remote = env.json(
        &root,
        &["library", "add", "mcp", "remote", "--from", "repo-a"],
    );
    assert_eq!(remote["secret_refs"], json!(["REMOTE_TOKEN"]));
    env.json(
        &root,
        &["library", "add", "skill", "deploy", "--from", "repo-a"],
    );
    env.json(
        &root,
        &["library", "add", "agent", "reviewer", "--from", "repo-a"],
    );
    env.json(
        &root,
        &[
            "library", "add", "rule", "style", "--from", "repo-a", "--entry", "Style",
        ],
    );
    let lib = env.pons_home.join("library");
    assert_no_secrets(&all_text(&lib), "the library");
    assert!(read(&lib.join("mcp/db.toml")).contains("LOG_LEVEL = \"info\""));
    assert!(lib.join("skills/deploy/scripts/ship.sh").is_file());
    let style = read(&lib.join("rules/style.md"));
    assert!(
        style.contains("No unwrap") && !style.contains("Not this"),
        "{style}"
    );
    // Already there: refused without --force.
    assert!(
        !env.run(
            &root,
            &["library", "add", "mcp", "github", "--from", "repo-a"]
        )
        .status
        .success()
    );

    // Profiles.
    env.json(
        &root,
        &[
            "library",
            "profile",
            "new",
            "rust",
            "-i",
            "mcp:github",
            "-i",
            "mcp:db",
            "-i",
            "skill:deploy",
            "-i",
            "rule:style",
            "-d",
            "Rust repos",
        ],
    );
    let web = env.json(
        &root,
        &[
            "library",
            "profile",
            "new",
            "web",
            "-i",
            "profile:rust",
            "-i",
            "mcp:remote",
            "-i",
            "agent:reviewer",
        ],
    );
    assert_eq!(web["resolved"].as_array().unwrap().len(), 6, "{web}");
    assert!(
        !env.run(
            &root,
            &["library", "profile", "edit", "rust", "--add", "profile:web"]
        )
        .status
        .success(),
        "a profile cycle must be refused"
    );
    let list = env.json(&root, &["library", "list"]);
    assert_eq!(list.as_array().unwrap().len(), 8, "{list}");

    // Dry run writes nothing.
    let dry = env.json(
        &b,
        &["assets", "apply", "--inherit", "profile:web", "--dry-run"],
    );
    assert!(!dry["changes"].as_array().unwrap().is_empty());
    assert!(!b.join(".claude/skills/deploy/SKILL.md").exists());
    assert!(!b.join(".pons/assets.toml").exists());
    let mcp_diff = dry["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"] == ".mcp.json")
        .unwrap()["diff"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(mcp_diff.contains("+    \"github\": {"), "{mcp_diff}");

    // Apply.
    let applied = env.json(&b, &["assets", "apply", "--inherit", "profile:web"]);
    assert!(
        applied["conflicts"].as_array().unwrap().is_empty(),
        "{applied}"
    );
    let mcp: Value = serde_json::from_str(&read(&b.join(".mcp.json"))).unwrap();
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert!(servers.contains_key("mine"), "user's own server kept");
    assert_eq!(servers["github"]["env"]["GITHUB_TOKEN"], "${GITHUB_TOKEN}");
    assert_eq!(servers["db"]["env"]["DB_PASSWORD"], "${DB_PASSWORD}");
    assert_eq!(
        servers["remote"]["headers"]["Authorization"],
        "Bearer ${REMOTE_TOKEN}"
    );
    let codex = read(&b.join(".codex/config.toml"));
    assert!(codex.contains("# pons:mcp begin"), "{codex}");
    assert!(codex.contains("env_vars = [\"GITHUB_TOKEN\"]"), "{codex}");
    assert!(
        codex.contains("bearer_token_env_var = \"REMOTE_TOKEN\""),
        "{codex}"
    );
    assert!(b.join(".claude/skills/deploy/SKILL.md").is_file());
    assert!(b.join(".agents/skills/deploy/scripts/ship.sh").is_file());
    assert!(b.join(".claude/agents/reviewer.md").is_file());
    let agents_md = read(&b.join("AGENTS.md"));
    assert!(
        agents_md.starts_with("# Repo B\n\nMy own rules.\n"),
        "{agents_md}"
    );
    assert!(agents_md.contains("<!-- pons:rules begin -->"));
    assert!(agents_md.contains("No unwrap in libraries"));
    assert!(agents_md.contains("<!-- pons:rules end -->"));
    assert_eq!(read(&b.join("CLAUDE.md")), "@AGENTS.md\n");
    assert_no_secrets(&all_text(&b), "repo B");
    let refs = applied["secret_refs"].as_array().unwrap();
    assert_eq!(refs.len(), 3, "{applied}");
    assert_eq!(
        applied["missing_secrets"], applied["secret_refs"],
        "none stored"
    );

    // Idempotent.
    let again = env.json(&b, &["assets", "apply"]);
    assert_eq!(again["changes"], json!([]), "{again}");

    // Not drifted; a user edit outside the markers isn't drift either.
    let edited = format!("{agents_md}\nMore of my own text.\n");
    write(&b.join("AGENTS.md"), &edited);
    let drift = env.json(&root, &["assets", "drift"]);
    let report = |d: &Value| {
        d.as_array()
            .unwrap()
            .iter()
            .find(|r| r["repo"].as_str().unwrap().ends_with("repo-b"))
            .cloned()
            .unwrap()
    };
    assert_eq!(report(&drift)["drifted"], false, "{drift}");

    // Override: disable one inherited MCP server.
    env.json(&b, &["assets", "inherit", "--disable", "mcp:db"]);
    let applied = env.json(&b, &["assets", "apply"]);
    let paths: Vec<&str> = applied["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, [".codex/config.toml", ".mcp.json"], "{applied}");
    let mcp: Value = serde_json::from_str(&read(&b.join(".mcp.json"))).unwrap();
    assert!(mcp["mcpServers"].get("db").is_none());
    assert!(mcp["mcpServers"].get("mine").is_some());
    assert!(!read(&b.join(".codex/config.toml")).contains("pg-mcp"));
    assert_eq!(read(&b.join("AGENTS.md")), edited, "user text kept");

    // Drift after a manual edit of a materialized file.
    write(&b.join(".claude/skills/deploy/SKILL.md"), "hand edited\n");
    let drift = env.json(&root, &["assets", "drift"]);
    let r = report(&drift);
    assert_eq!(r["drifted"], true, "{drift}");
    assert_eq!(r["changes"][0]["path"], ".claude/skills/deploy/SKILL.md");
    assert_eq!(r["changes"][0]["action"], "update");
    env.json(&b, &["assets", "apply"]);
    assert_eq!(
        report(&env.json(&root, &["assets", "drift"]))["drifted"],
        false
    );

    // The inventory compares found assets with the library.
    let inventory = env.json(&root, &["assets"]);
    let find = |scope_end: &str, name: &str| {
        inventory
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["scope"].as_str().unwrap().ends_with(scope_end) && x["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} in {scope_end}: {inventory}"))
    };
    assert_eq!(find("repo-a", "github")["library"], "same");
    assert_eq!(find("repo-b", "mine")["library"], "missing");
    assert_eq!(find("repo-b", "deploy")["library"], "same");
    assert_eq!(find("repo-b", "AGENTS.md")["library"], Value::Null);
    write(&b.join(".claude/agents/reviewer.md"), "changed\n");
    let inventory = env.json(&root, &["assets"]);
    let reviewer = inventory
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["scope"].as_str().unwrap().ends_with("repo-b") && x["name"] == "reviewer")
        .cloned()
        .unwrap();
    assert_eq!(reviewer["library"], "differs");

    // Stop inheriting everything: managed files go, user content stays.
    env.json(&b, &["assets", "apply", "--force"]);
    env.json(&b, &["assets", "inherit", "--remove", "profile:web"]);
    env.json(&b, &["assets", "apply"]);
    assert!(!b.join(".claude/skills/deploy").exists());
    assert!(!b.join(".claude/agents/reviewer.md").exists());
    let mcp: Value = serde_json::from_str(&read(&b.join(".mcp.json"))).unwrap();
    assert_eq!(mcp["mcpServers"].as_object().unwrap().len(), 1, "{mcp}");
    let agents_md = read(&b.join("AGENTS.md"));
    assert!(!agents_md.contains("pons:rules"), "{agents_md}");
    assert!(agents_md.contains("My own rules.") && agents_md.contains("More of my own text."));
}

#[test]
fn conflicts_and_mcp_tools() {
    let env = Env::new();
    let root = env.home.parent().unwrap().to_owned();
    let a = root.join("repo-a");
    setup_repo_a(&env, &a);

    // A secret-looking argument is refused at import.
    write(
        &root.join("bad.json"),
        r#"{"mcpServers":{"bad":{"command":"x","args":["--token","ghp_abcdefghijklmnopqrstuvwx1234"]}}}"#,
    );
    let out = env.run(
        &root,
        &["library", "add", "mcp", "bad", "--from", "bad.json"],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("looks like a secret"));

    // Over MCP.
    let (err, text) = env.mcp_call(
        &root,
        "pons_library_add",
        json!({"kind": "skill", "name": "deploy", "from": "repo-a"}),
    );
    assert!(!err, "{text}");
    let (err, text) = env.mcp_call(
        &root,
        "pons_library_add",
        json!({"kind": "mcp", "name": "github", "from": "repo-a"}),
    );
    assert!(!err, "{text}");
    let (err, text) = env.mcp_call(&root, "pons_library_list", json!({"kind": "skill"}));
    assert!(!err, "{text}");
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list[0]["reference"], "skill:deploy");

    // Repo A already has its own deploy skill and github server: identical
    // ones are adopted, a differing one is a conflict unless forced.
    write(
        &a.join(".claude/skills/deploy/SKILL.md"),
        "my own version\n",
    );
    let (err, text) = env.mcp_call(
        &a,
        "pons_assets_apply",
        json!({"inherit": ["skill:deploy", "mcp:github"], "tool": "claude"}),
    );
    assert!(!err, "{text}");
    let outcome: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        outcome["conflicts"].as_array().unwrap().len(),
        1,
        "{outcome}"
    );
    assert_eq!(
        read(&a.join(".claude/skills/deploy/SKILL.md")),
        "my own version\n"
    );
    assert!(!a.join(".codex/config.toml").exists(), "claude only");
    let (err, text) = env.mcp_call(&a, "pons_assets_drift", json!({}));
    assert!(!err, "{text}");
    let drift: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(drift[0]["drifted"], true, "{drift}");
    let forced = env.json(&a, &["assets", "apply", "--force"]);
    assert_eq!(
        forced["tools"],
        json!(["claude"]),
        "remembers the last tools"
    );
    assert!(read(&a.join(".claude/skills/deploy/SKILL.md")).contains("Ship it"));

    // Removing a library asset a repo inherits shows up as drift with an error.
    let (err, text) = env.mcp_call(
        &root,
        "pons_library_remove",
        json!({"reference": "skill:deploy"}),
    );
    assert!(!err, "{text}");
    let drift = env.json(&root, &["assets", "drift"]);
    assert!(
        drift[0]["error"].as_str().unwrap().contains("skill:deploy"),
        "{drift}"
    );
}
