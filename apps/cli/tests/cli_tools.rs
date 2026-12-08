//! `pons cli install|status|uninstall` and their MCP tools (#145): Install
//! puts `pons` on the login shell's PATH, adding one profile line when it
//! has to, and the MCP install is refused for the main chat and agents.
//! Everything runs against a temp HOME, a fake bundle and a fake shell.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const MARKER: &str = "# added by Pons: command line tools";

struct Setup {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    bundle: PathBuf,
    shell: PathBuf,
}

fn executable(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let bundle = root.join("Pons.app/Contents/MacOS");
    executable(&bundle.join("pons"), "#!/bin/sh\necho \"pons 0.2.6\"\n");
    executable(&bundle.join("ponsd"), "#!/bin/sh\necho \"ponsd 0.2.6\"\n");
    // A login shell: base PATH, then ~/.zprofile.
    let shell = root.join("shell/zsh");
    executable(
        &shell,
        "#!/bin/sh\nPATH=\"/usr/bin:/bin\"\n[ -f \"$HOME/.zprofile\" ] && . \"$HOME/.zprofile\"\n[ \"$1\" = -lc ] && eval \"$2\"\n",
    );
    Setup {
        _tmp: tmp,
        root,
        home,
        bundle,
        shell,
    }
}

impl Setup {
    fn local_bin(&self) -> PathBuf {
        self.home.join(".local/bin")
    }

    fn cmd(&self) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .env("HOME", &self.home)
            .env("SHELL", &self.shell)
            .env_remove("ZDOTDIR")
            .env_remove("XDG_CONFIG_HOME")
            .env("PONS_BUNDLED_BIN_DIR", &self.bundle)
            .env("PONS_CLI_LINK_DIRS", self.local_bin())
            .env("PONS_DAEMON", "off")
            .env("PONS_HOME", self.root.join("pons-home"))
            .env("PONS_SOCKET", self.root.join("no-daemon.sock"))
            .env_remove("PONS_CHAT")
            .env_remove("PONS_LANE")
            .env_remove("PONS_ACTOR");
        cmd
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.cmd().args(args).arg("--json").output().unwrap();
        assert!(
            out.status.success(),
            "pons {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn profile(&self) -> String {
        std::fs::read_to_string(self.home.join(".zprofile")).unwrap_or_default()
    }

    /// Call one MCP tool on a fresh `pons mcp`; returns (is_error, text).
    fn mcp(&self, env: &[(&str, &str)], tool: &str, args: Value) -> (bool, String) {
        let mut cmd = self.cmd();
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut send = |m: Value| {
            writeln!(stdin, "{m}").unwrap();
            stdin.flush().unwrap();
        };
        let mut wait_for = |id: u64| loop {
            let mut line = String::new();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "pons mcp exited");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message;
            }
        };
        send(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "pons-test", "version": "0" } } }),
        );
        wait_for(1);
        send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": tool, "arguments": args } }));
        let reply = wait_for(2);
        let _ = child.kill();
        let _ = child.wait();
        let result = &reply["result"];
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
fn install_adds_one_profile_line_and_uninstall_removes_it() {
    let s = setup();
    let link = s.local_bin().join("pons");

    let status = s.json(&["cli", "status"]);
    assert_eq!(status["advice"], "install");
    assert_eq!(
        status["link"]["profile"],
        s.home.join(".zprofile").to_string_lossy().as_ref()
    );

    let out = s.json(&["cli", "install"]);
    assert_eq!(out["new_terminal"], true, "{out}");
    assert_eq!(out["profile"]["added"], true);
    assert!(
        out["message"]
            .as_str()
            .unwrap()
            .contains("Open a new terminal window")
    );
    assert_eq!(std::fs::read_link(&link).unwrap(), s.bundle.join("pons"));
    assert_eq!(s.profile().matches(MARKER).count(), 1);

    // A new login shell now finds it.
    let status = s.json(&["cli", "status"]);
    assert_eq!(status["advice"], "up_to_date", "{status}");
    assert_eq!(status["installed"]["path"], link.to_string_lossy().as_ref());

    // Again: nothing added twice.
    let out = s.json(&["cli", "install"]);
    assert_eq!(out["on_path"], true);
    assert!(out["profile"].is_null());
    assert_eq!(s.profile().matches(MARKER).count(), 1);

    let out = s.json(&["cli", "uninstall"]);
    assert_eq!(out["removed"][0], link.to_string_lossy().as_ref());
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert!(!s.profile().contains(MARKER));
}

#[test]
fn an_existing_equivalent_line_is_kept_and_not_duplicated() {
    let s = setup();
    let own = "# Pons command line tools\nexport PATH=\"$HOME/.local/bin:$PATH\"\n";
    std::fs::write(s.home.join(".zprofile"), own).unwrap();
    let out = s.json(&["cli", "install"]);
    // Already on the login PATH: just the link.
    assert_eq!(out["on_path"], true, "{out}");
    assert!(out["profile"].is_null());
    s.json(&["cli", "uninstall"]);
    assert_eq!(s.profile(), own);
}

#[test]
fn mcp_install_is_an_owner_action() {
    let s = setup();
    let link = s.local_bin().join("pons");
    for env in [
        ("PONS_CHAT", s.root.to_str().unwrap()),
        ("PONS_LANE", "fix"),
    ] {
        for tool in ["pons_cli_install", "pons_cli_uninstall"] {
            let (err, text) = s.mcp(&[env], tool, json!({}));
            assert!(err, "{tool} with {env:?}: {text}");
            assert!(
                text.contains("isn't available to the main chat or agents"),
                "{text}"
            );
        }
    }
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert!(s.profile().is_empty());

    // Status is fine for anyone.
    let (err, text) = s.mcp(&[("PONS_LANE", "fix")], "pons_cli_status", json!({}));
    assert!(!err, "{text}");
    assert!(text.contains("\"advice\": \"install\""), "{text}");

    // The owner's own client may install and uninstall.
    let (err, text) = s.mcp(&[], "pons_cli_install", json!({}));
    assert!(!err, "{text}");
    assert_eq!(std::fs::read_link(&link).unwrap(), s.bundle.join("pons"));
    assert_eq!(s.profile().matches(MARKER).count(), 1);
    let (err, text) = s.mcp(&[], "pons_cli_uninstall", json!({}));
    assert!(!err, "{text}");
    assert!(!s.profile().contains(MARKER));
}

#[test]
fn install_refuses_a_pons_outside_the_app() {
    let s = setup();
    let out = s
        .cmd()
        .env_remove("PONS_BUNDLED_BIN_DIR")
        .args(["cli", "install"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("isn't the one inside Pons.app"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(s.profile().is_empty());
}
