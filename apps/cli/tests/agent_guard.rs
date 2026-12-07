//! The guard against tests running a real agent CLI (#111). A `claude` that
//! isn't a test fake (here: one outside the temp dir, in the target dir) must
//! never be started while `PONS_TEST_FORBID_REAL_AGENTS` is set, which the
//! test kit sets for every command; listing it under
//! `PONS_TEST_AGENT_ROOTS` lets it through.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    /// Outside the temp dir, so its `claude` counts as a real one.
    real_bin: PathBuf,
    marker: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.real_bin.parent().unwrap());
    }
}

impl Env {
    fn new(name: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let outside = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("agent-guard-{name}-{}", std::process::id()));
        let real_bin = outside.join("bin");
        std::fs::create_dir_all(&real_bin).unwrap();
        let marker = tmp.path().join("real-claude-ran");
        std::fs::write(
            real_bin.join("claude"),
            format!(
                "#!/bin/sh\ntouch '{}'\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}}'\n",
                marker.display()
            ),
        )
        .unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(real_bin.join("claude"))
            .status()
            .unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            root,
            real_bin,
            marker,
            _tmp: tmp,
        };
        let out = env.run(&["init", "--lanes-dir", "../lanes"], &[]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        env
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", self._tmp.path().join("no-daemon.sock"))
            .env("PONS_HOME", self._tmp.path().join("home"))
            .env("PATH", pons_testkit::path_with(&[&self.real_bin]))
            .env_remove("PONS_THREAD");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }
}

#[test]
fn the_test_kit_puts_failing_fakes_on_path() {
    let path = pons_testkit::base_path();
    let fakes = pons_testkit::fake_bin();
    assert!(std::env::split_paths(&path).any(|d| d == fakes));
    for name in pons_testkit::FAKED {
        let out = pons_testkit::command(name).output().unwrap();
        assert_eq!(out.status.code(), Some(97), "{name} should be the fake");
    }
}

#[test]
fn a_real_agent_cli_is_refused() {
    let env = Env::new("refused");
    let out = env.run(
        &[
            "agent", "start", "guarded", "--agent", "claude", "-t", "anything",
        ],
        &[],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the start should fail");
    assert!(
        stderr.contains("PONS_TEST_FORBID_REAL_AGENTS is set: refusing to run claude"),
        "{stderr}"
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!env.marker.exists(), "the real claude must not have run");
}

#[test]
fn an_allowed_root_lets_the_cli_run() {
    let env = Env::new("allowed");
    let roots = env.real_bin.display().to_string();
    let out = env.run(
        &[
            "agent", "start", "allowed", "--agent", "claude", "-t", "anything",
        ],
        &[("PONS_TEST_AGENT_ROOTS", &roots)],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !env.marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the allowed claude never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
