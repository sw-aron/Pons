//! `pons lane cost` end to end with the real binaries and a scratch home:
//! in process, and through a real `ponsd` on a private socket (where it
//! runs off the repo's thread). Never the owner's lanes.

// Build output is told apart by cleanup's planner, which isn't on Windows
// yet, and the daemon is reached over a Unix socket here.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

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

/// A big tracked file, so shared blocks show.
const BIG: usize = 1 << 20;

struct Env {
    tmp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    daemon: bool,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(root.join("src")).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        std::fs::write(root.join("src/big.bin"), vec![3u8; BIG]).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            socket: tmp.path().join("ponsd.sock"),
            root,
            tmp,
            daemon: false,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", if self.daemon { "require" } else { "off" })
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", self.tmp.path().join("home"))
            .env_remove("PONS_COW")
            .env_remove("PONS_THREAD")
            .env_remove("PONS_LANE")
            .env_remove("PONS_ACTOR");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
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

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full)).unwrap()
    }

    fn lane(&self, name: &str) -> PathBuf {
        self.tmp.path().join("lanes").join(name)
    }

    fn start_daemon(&mut self) -> Child {
        let bin = ponsd_bin();
        let mut cmd = pons_testkit::command(bin);
        cmd.arg("--socket")
            .arg(&self.socket)
            .env("PONS_HOME", self.tmp.path().join("home"))
            .env("PONS_SOCKET", &self.socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().expect("start ponsd");
        let start = Instant::now();
        while !self.socket.exists() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "ponsd never listened"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        self.daemon = true;
        child
    }
}

fn ponsd_bin() -> PathBuf {
    let name = format!("ponsd{}", std::env::consts::EXE_SUFFIX);
    let bin = Path::new(env!("CARGO_BIN_EXE_pons")).with_file_name(name);
    if !bin.exists() {
        // `cargo test -p pons-cli` alone doesn't build the daemon's binary.
        let cargo = option_env!("CARGO").unwrap_or("cargo");
        let status = Command::new(cargo)
            .args(["build", "-p", "pons-daemon", "--bin", "ponsd"])
            .status()
            .expect("build ponsd");
        assert!(status.success(), "building ponsd failed");
    }
    bin
}

fn sync(file: &Path) {
    std::fs::File::open(file).unwrap().sync_all().unwrap();
}

fn u(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a number: {v}"))
}

#[test]
fn a_lane_and_every_lane() {
    let env = Env::new();
    env.ok(&["lane", "new", "a", "-i", "first"]);
    env.ok(&["lane", "new", "b", "-i", "second"]);
    // Build output in lane a: what the cleanup rules name (`target/debug`),
    // ignored by git. `target/notes.txt` isn't build output.
    let a = env.lane("a");
    std::fs::create_dir_all(a.join("target/debug/deps")).unwrap();
    std::fs::write(a.join("target/debug/deps/x.rlib"), vec![1u8; 70_000]).unwrap();
    std::fs::write(a.join("target/notes.txt"), "keep").unwrap();
    // APFS counts a file's own blocks once its data is written out.
    sync(&a.join("target/debug/deps/x.rlib"));

    let report = env.json(&["lane", "cost", "a"]);
    let lanes = report["lanes"].as_array().unwrap();
    assert_eq!(lanes.len(), 1, "{report}");
    let cost = &lanes[0];
    assert_eq!(cost["lane"], "a");
    // README, .gitignore, src/lib.rs, src/big.bin, x.rlib, notes.txt and
    // the private folder's .gitignore; not .git or .jj.
    assert_eq!(u(&cost["total"]["files"]), 7, "{cost}");
    assert!(
        u(&cost["total"]["bytes"]) >= (BIG + 70_000) as u64,
        "{cost}"
    );
    assert_eq!(
        cost["build_output_paths"],
        serde_json::json!(["target/debug"])
    );
    assert_eq!(u(&cost["build_output"]["files"]), 1, "{cost}");
    assert_eq!(u(&cost["build_output"]["bytes"]), 70_000, "{cost}");
    assert_eq!(u(&cost["build_output"]["folders"]), 2, "{cost}");
    assert!(u(&cost["tree_state_bytes"]) > 0, "{cost}");
    assert!(u(&cost["git_index_bytes"]) > 0, "{cost}");
    assert_eq!(u(&cost["unreadable"]), 0, "{cost}");
    if cfg!(unix) {
        assert!(u(&cost["total"]["allocated_bytes"]) >= BIG as u64, "{cost}");
    }
    if cost["filesystem"] == "apfs" {
        // The lane is a clone of the main checkout: big.bin's blocks are
        // shared, so the lane's own blocks are far fewer than allocated.
        // The build output was written in the lane: all its own.
        assert_eq!(cost["blocks_shared"], "measured", "{cost}");
        assert!(u(&cost["total"]["private_bytes"]) < BIG as u64, "{cost}");
        assert!(
            u(&cost["build_output"]["private_bytes"]) >= 70_000,
            "{cost}"
        );
        // Rewriting big.bin in the lane gives it blocks of its own.
        std::fs::write(a.join("src/big.bin"), vec![4u8; BIG]).unwrap();
        sync(&a.join("src/big.bin"));
        let after = env.json(&["lane", "cost", "a"]);
        assert!(
            u(&after["lanes"][0]["total"]["private_bytes"]) >= BIG as u64,
            "{after}"
        );
    } else if cost["filesystem"] == "ext4" {
        assert_eq!(cost["blocks_shared"], "none", "{cost}");
        assert!(cost["total"].get("private_bytes").is_none(), "{cost}");
    }

    // Every lane, added up.
    let all = env.json(&["lane", "cost"]);
    let lanes = all["lanes"].as_array().unwrap();
    let mut names: Vec<&str> = lanes.iter().map(|l| l["lane"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["a", "b"], "{all}");
    let files: u64 = lanes.iter().map(|l| u(&l["total"]["files"])).sum();
    assert_eq!(u(&all["total"]["files"]), files, "{all}");
    assert_eq!(u(&all["build_output"]["bytes"]), 70_000, "{all}");
    let index: u64 = lanes.iter().map(|l| u(&l["git_index_bytes"])).sum();
    assert_eq!(u(&all["git_index_bytes"]), index, "{all}");

    // Readable output.
    let text = env.ok(&["lane", "cost", "a"]);
    assert!(text.contains("a ("), "{text}");
    assert!(text.contains("build output (target/debug)"), "{text}");
    assert!(text.contains("git index"), "{text}");
    let text = env.ok(&["lane", "cost"]);
    assert!(text.contains("All lanes:"), "{text}");

    // An unknown lane is an error.
    let out = env.run(&["lane", "cost", "nope"]);
    assert!(!out.status.success());

    // Nothing was changed: the lane's files are all still there.
    assert!(a.join("target/debug/deps/x.rlib").exists());
}

/// Through `ponsd`: the same answer, from the daemon's own thread for it.
#[test]
fn through_the_daemon() {
    let mut env = Env::new();
    env.ok(&["lane", "new", "a", "-i", "first"]);
    let direct = env.json(&["lane", "cost", "a"]);
    let mut daemon = env.start_daemon();
    let served = env.json(&["lane", "cost", "a"]);
    let all = env.json(&["lane", "cost"]);
    let _ = daemon.kill();
    let _ = daemon.wait();
    for key in ["files", "folders", "bytes"] {
        assert_eq!(
            served["lanes"][0]["total"][key], direct["lanes"][0]["total"][key],
            "{served}\n{direct}"
        );
    }
    assert_eq!(all["lanes"].as_array().unwrap().len(), 1, "{all}");
}
