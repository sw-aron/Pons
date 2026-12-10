//! `pons account` end to end through the real binary: accounts in a temp
//! `$PONS_HOME`, tokens in the file test backend, a fake `gh` that records
//! the `GH_TOKEN` it was given, and MCP. No network.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const TOKEN: &str = "ghp_worktoken_0123456789";

/// Records `GH_TOKEN` per call; `issue list` answers no issues, unless
/// $FAKE_GH_FAIL is set, when it fails echoing the token like a careless
/// tool might.
const FAKE_GH: &str = r#"#!/bin/sh
echo "${GH_TOKEN:-none} $*" >> "$FAKE_GH_DIR/calls"
if [ -n "$FAKE_GH_FAIL" ]; then echo "boom: token $GH_TOKEN rejected" >&2; exit 1; fi
case "$1 $2" in
"issue list") echo '[]' ;;
*) echo "fake gh: unsupported $*" >&2; exit 2 ;;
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
    root: PathBuf,
}

impl Env {
    fn command(&self) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", self.tmp.path().join("no-daemon.sock"))
            .env("PONS_HOME", self.tmp.path().join("home"))
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.tmp.path().join("secrets").display()),
            )
            .env("PONS_GH", self.tmp.path().join("bin/gh"))
            .env("FAKE_GH_DIR", self.tmp.path())
            .env("WORK_TOKEN", TOKEN)
            .env_remove("GH_TOKEN")
            .env_remove("PONS_GITHUB_CLIENT_ID")
            .env_remove("PONS_ACTOR");
        cmd
    }

    fn pons(&self, args: &[&str]) -> Output {
        self.command().args(args).output().expect("run pons")
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.pons(&all);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "pons {args:?}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!stdout.contains(TOKEN), "pons {args:?} printed the token");
        serde_json::from_str(&stdout).unwrap()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.tmp.path().join("calls")).unwrap_or_default()
    }
}

fn setup() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("secrets")).unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("gh"), FAKE_GH).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    // An https GitHub remote that nothing fetches: issue sync only needs
    // its owner/repo for `gh --repo`.
    git(
        &root,
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
    );
    let env = Env { tmp, root };
    let lanes = env.tmp.path().join("lanes");
    env.json(&["init", "--lanes-dir", lanes.to_str().unwrap()]);
    env
}

#[test]
fn accounts_per_repo_through_the_cli() {
    let env = setup();
    let empty = env.json(&["account", "list"]);
    assert_eq!(empty["accounts"], json!([]));
    assert_eq!(empty["device_flow"], false);
    assert_eq!(env.json(&["account", "show"])["source"], "system");

    // Without an assigned account, gh gets no token from Pons.
    env.json(&["issue", "sync"]);
    assert!(
        env.calls().starts_with("none issue list"),
        "{}",
        env.calls()
    );

    // Everything given, so nothing asks GitHub who the token belongs to.
    let added = env.json(&[
        "account",
        "add",
        "work",
        "--name",
        "Work Person",
        "--email",
        "work@acme.test",
        "--login",
        "work-person",
        "--token-env",
        "WORK_TOKEN",
    ]);
    assert_eq!(added["id"], "work");
    assert_eq!(added["has_token"], true);
    env.json(&[
        "account",
        "add",
        "personal",
        "--name",
        "Me",
        "--email",
        "me@example.com",
    ]);
    let list = env.json(&["account", "list"]);
    assert_eq!(list["default"], "work", "the first account is the default");
    assert_eq!(list["accounts"][1]["has_token"], false);
    let file = std::fs::read_to_string(env.tmp.path().join("home/accounts.toml")).unwrap();
    assert!(!file.contains(TOKEN), "{file}");

    env.json(&["account", "default", "personal"]);
    assert_eq!(env.json(&["account", "show"])["source"], "default");
    let used = env.json(&["account", "use", "work"]);
    assert_eq!(used["source"], "repo");
    assert_eq!(used["account"]["login"], "work-person");
    let repos = env.json(&["repos", "list"]);
    assert_eq!(repos[0]["account"], "work", "{repos}");
    assert_eq!(repos[0]["account_login"], "work-person");

    // gh gets the repo account's token in its environment.
    env.json(&["issue", "sync"]);
    assert!(
        env.calls()
            .contains(&format!("{TOKEN} issue list --repo acme/app")),
        "{}",
        env.calls()
    );

    // A failing gh that echoes the token: the error is redacted.
    let out = env
        .command()
        .args(["issue", "sync"])
        .env("FAKE_GH_FAIL", "1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[redacted]"), "{stderr}");
    assert!(!stderr.contains(TOKEN), "{stderr}");

    assert!(!env.pons(&["account", "use", "nope"]).status.success());
    assert!(env.json(&["account", "use", "system"])["account"].is_null());
    assert_eq!(
        env.json(&["account", "use", "--clear"])["source"],
        "default"
    );
    assert_eq!(env.json(&["account", "rm", "work"])["removed"], true);
    assert_eq!(
        env.json(&["account", "list"])["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        std::fs::read_dir(env.tmp.path().join("secrets"))
            .unwrap()
            .next()
            .is_none(),
        "the token left the keychain with the account"
    );

    // Device flow without a client id says what to do instead.
    let out = env.pons(&["account", "login"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("client id"));
}

#[test]
fn accounts_over_mcp_never_show_the_token() {
    let env = setup();
    env.json(&[
        "account",
        "add",
        "work",
        "--name",
        "Work Person",
        "--email",
        "work@acme.test",
        "--login",
        "work-person",
        "--token-env",
        "WORK_TOKEN",
    ]);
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
            assert!(!line.contains(TOKEN), "MCP reply has the token: {line}");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                if method == "initialize" {
                    writeln!(
                        stdin,
                        "{}",
                        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
                    )
                    .unwrap();
                    stdin.flush().unwrap();
                }
                return message["result"].clone();
            }
        }
    };
    request(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "pons-test", "version": "0" }
        }),
    );
    let mut call = |name: &str, arguments: Value| -> (bool, Value) {
        let result = request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        (
            result["isError"].as_bool().unwrap_or(false),
            serde_json::from_str(text).unwrap_or(Value::String(text.to_owned())),
        )
    };
    let (err, list) = call("pons_account_list", json!({}));
    assert!(!err, "{list}");
    assert_eq!(list["accounts"][0]["id"], "work");
    let (err, used) = call("pons_account_use", json!({ "account": "work" }));
    assert!(!err, "{used}");
    assert_eq!(used["source"], "repo");
    let (_, shown) = call("pons_account_show", json!({}));
    assert_eq!(shown["account"]["login"], "work-person");
    // Tokens can't be passed as arguments at all.
    let (err, _) = call(
        "pons_account_add",
        json!({ "id": "x", "name": "X", "email": "x@x", "token_from_env": "NOT_SET_ANYWHERE" }),
    );
    assert!(err);
    let (err, default) = call("pons_account_default", json!({ "clear": true }));
    assert!(!err, "{default}");
    assert!(default["default"].is_null());
    let _ = child.kill();
    let _ = child.wait();
}
