//! `pons repos list` says which repos have a git remote and which are local.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn git(dir: &Path, args: &[&str]) {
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
}

fn new_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--quiet", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "initial"]);
}

#[test]
fn repos_list_reports_remote_or_local() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("no-daemon.sock");
    let pons = |dir: &Path, args: &[&str]| {
        let out = pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(dir)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &socket)
            .env("PONS_HOME", &home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "pons {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    // One repo with an origin (a local bare repo, so nothing hits the
    // network), one with no remote at all.
    let origin = tmp.path().join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--quiet", "--bare", "-b", "main"]);
    let shared = tmp.path().join("shared");
    new_repo(&shared);
    let url = origin.to_string_lossy().into_owned();
    git(&shared, &["remote", "add", "origin", &url]);
    git(&shared, &["push", "--quiet", "origin", "main"]);
    let solo = tmp.path().join("solo");
    new_repo(&solo);
    pons(
        &shared,
        &["--json", "init", "--lanes-dir", "../shared-lanes"],
    );
    pons(&solo, &["--json", "init", "--lanes-dir", "../solo-lanes"]);

    let repos: Value = serde_json::from_str(&pons(&solo, &["--json", "repos", "list"])).unwrap();
    let find = |name: &str| {
        repos
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing: {repos}"))
            .clone()
    };
    let shared_entry = find("shared");
    assert_eq!(shared_entry["remote"], "origin", "{repos}");
    assert_eq!(shared_entry["remote_url"], url.as_str(), "{repos}");
    let solo_entry = find("solo");
    assert!(solo_entry.get("remote").is_none(), "{repos}");
    assert!(solo_entry.get("remote_url").is_none(), "{repos}");

    let human = pons(&solo, &["repos", "list"]);
    let line = |name: &str| {
        human
            .lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("{name} missing: {human}"))
            .to_owned()
    };
    assert!(line("shared").contains("(remote: origin)"), "{human}");
    assert!(line("solo").contains("(local)"), "{human}");
}
