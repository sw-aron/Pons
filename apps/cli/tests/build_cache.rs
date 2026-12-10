//! `pons build-cache` end to end with the real binary, in scratch homes:
//! a finished lane's Cargo profile folders become the seed, new lanes start
//! from it without the repo's own crates' build state, runs get Pons's own
//! sccache, and nothing is shared while agents run in a sandbox.

// Drives `sh` fakes, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

/// The repo's own crate (`app`) and a registry dependency (`serde`).
const LOCK: &str = r#"version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = ["serde"]

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;

/// Stand-in for Claude Code: writes what its environment says about
/// sccache to `$FAKE_ENV_OUT`, then reports success.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' "wrapper=$RUSTC_WRAPPER" "dir=$SCCACHE_DIR" "size=$SCCACHE_CACHE_SIZE" "socket=$SCCACHE_SERVER_UDS" "conf=$SCCACHE_CONF" "bucket=$SCCACHE_BUCKET" > "$FAKE_ENV_OUT.tmp"
mv "$FAKE_ENV_OUT.tmp" "$FAKE_ENV_OUT"
echo '{"type":"system","subtype":"init","model":"claude-test"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"done","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

/// Stand-in for sccache: says its version, and for a compile writes the
/// environment it got to `$FAKE_SCCACHE_OUT`.
const FAKE_SCCACHE: &str = r#"#!/bin/sh
case "$1" in
  --version) echo "sccache 0.12.0"; exit 0 ;;
  --*) exit 0 ;;
esac
[ -n "$FAKE_SCCACHE_OUT" ] && printf '%s\n' "conf=$SCCACHE_CONF" "socket=$SCCACHE_SERVER_UDS" "dir=$SCCACHE_DIR" "size=$SCCACHE_CACHE_SIZE" "bucket=$SCCACHE_BUCKET" "args=$*" > "$FAKE_SCCACHE_OUT"
exit 0
"#;

/// Stand-in for rustc, run by the wrapper without sccache: writes its
/// arguments to `$FAKE_RUSTC_OUT`.
const FAKE_RUSTC: &str = r#"#!/bin/sh
printf '%s\n' "args=$*" > "$FAKE_RUSTC_OUT"
"#;

struct Env {
    _tmp: tempfile::TempDir,
    _fakes: tempfile::TempDir,
    root: PathBuf,
    lanes: PathBuf,
    socket: PathBuf,
    home: PathBuf,
    path: String,
    sccache: PathBuf,
    env_out: PathBuf,
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    Command::new("chmod").arg("+x").arg(path).status().unwrap();
}

impl Env {
    fn new() -> Self {
        // Short, so sccache's socket path fits in the lanes folder.
        let tmp = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("repo");
        // Fake agents must be under the temp folder.
        let fakes = tempfile::tempdir().unwrap();
        let bin = fakes.path().join("bin");
        for dir in [&root, &bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        executable(&bin.join("claude"), FAKE_CLAUDE);
        let sccache = base.join("tools").join("sccache");
        std::fs::create_dir_all(sccache.parent().unwrap()).unwrap();
        executable(&sccache, FAKE_SCCACHE);
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        std::fs::write(root.join("Cargo.lock"), LOCK).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            lanes: base.join("lanes"),
            socket: base.join("no-daemon.sock"),
            home: base.join("home"),
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            env_out: base.join("agent-env"),
            sccache,
            root,
            _tmp: tmp,
            _fakes: fakes,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("PONS_SCCACHE", "off")
            .env("FAKE_ENV_OUT", &self.env_out)
            // What a run must not inherit: Pons's sccache settings win.
            .env("SCCACHE_BUCKET", "someone-elses")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
            .env_remove("PONS_THREAD");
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
        self.lanes.join(name)
    }

    fn cache(&self) -> PathBuf {
        self.lanes.join(".pons-build-cache")
    }

    /// Give a lane a Cargo build: the dependency's build state and the
    /// app's own, `size` bytes of output.
    fn build(&self, name: &str, size: usize) {
        let debug = self.lane(name).join("target/debug/build");
        for (dir, file) in [
            ("serde/aaaa/fingerprint", "lib-serde.json"),
            ("app/bbbb/fingerprint", "lib-app.json"),
            ("app/bbbb/out", "libapp.rlib"),
        ] {
            std::fs::create_dir_all(debug.join(dir)).unwrap();
            std::fs::write(debug.join(dir).join(file), "x".repeat(size)).unwrap();
        }
    }

    /// Make a lane with a change and a build, and land it.
    fn land_built(&self, name: &str, size: usize) {
        self.ok(&["lane", "new", name, "-i", "a change"]);
        self.build(name, size);
        std::fs::write(self.lane(name).join(format!("{name}.txt")), "work\n").unwrap();
        self.ok(&["land", name]);
    }
}

#[test]
fn it_is_off_by_default_and_finished_lanes_keep_nothing() {
    let env = Env::new();
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["enabled"], false, "{shown}");
    assert_eq!(shown["max_gb"], 20, "{shown}");
    assert!(shown["seed"].is_null(), "{shown}");
    env.land_built("done", 100);
    assert!(!env.lane("done").join("target/debug").exists());
    assert!(!env.cache().exists(), "nothing is kept when it's off");
}

#[test]
fn a_finished_lane_seeds_new_lanes_without_the_repos_own_crates() {
    let env = Env::new();
    let shown = env.json(&["build-cache", "on", "--max-gb", "3"]);
    assert_eq!(shown["enabled"], true, "{shown}");
    assert_eq!(shown["max_gb"], 3, "{shown}");

    // Cleanup after landing keeps the profile folder as the seed.
    env.land_built("first", 1000);
    assert!(!env.lane("first").join("target/debug").exists());
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["seed"]["lane"], "first", "{shown}");
    assert_eq!(
        shown["seed"]["entries"][0]["path"], "target/debug",
        "{shown}"
    );
    assert_eq!(shown["seed"]["entries"][0]["local"][0], "app", "{shown}");
    assert_eq!(shown["seed_bytes"], 3000, "{shown}");
    assert!(!env.lanes.join(".pons-trash").exists(), "trash emptied");
    let report = env.json(&["lane", "clean", "first", "--dry-run"]);
    assert_eq!(report["lanes"][0]["status"], "nothing", "{report}");

    // A new lane starts from it, the app's own build state left out.
    env.ok(&["lane", "new", "second", "-i", "next"]);
    let build = env.lane("second").join("target/debug/build");
    // APFS always clones.
    assert!(build.exists() || !cfg!(target_os = "macos"));
    if build.exists() {
        assert!(build.join("serde/aaaa/fingerprint/lib-serde.json").exists());
        assert!(
            !build.join("app").exists(),
            "the repo's own crate is rebuilt"
        );
        assert!(env.cache().join("seed").exists(), "the seed stays");
        // A check's throwaway checkout gets the same.
        std::fs::write(
            env.lane("second").join("pons.toml"),
            "[[check]]\nname = \"seeded\"\nrun = \"test -f target/debug/build/serde/aaaa/fingerprint/lib-serde.json && test ! -e target/debug/build/app\"\n",
        )
        .unwrap();
        let outcome = env.json(&["test", "second"]);
        assert_eq!(outcome["passed"], true, "{outcome}");
    } else {
        // No copy-on-write on this file system: nothing is copied.
        assert!(!env.lane("second").join("target/debug").exists());
    }

    // The next finished lane replaces it; one that built much less doesn't.
    env.land_built("third", 900);
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["seed"]["lane"], "third", "{shown}");
    env.land_built("tiny", 10);
    let shown = env.json(&["build-cache"]);
    assert_eq!(
        shown["seed"]["lane"], "third",
        "kept the bigger seed: {shown}"
    );
    assert!(
        !env.lane("tiny").join("target/debug").exists(),
        "deleted as usual"
    );
    let old_seeds = std::fs::read_dir(env.cache().join("seed")).unwrap().count();
    assert_eq!(old_seeds, 2, "one folder and the manifest");

    // Off: everything it held goes.
    let shown = env.json(&["build-cache", "off"]);
    assert_eq!(shown["enabled"], false, "{shown}");
    assert!(shown["seed"].is_null(), "{shown}");
    assert_eq!(shown["bytes"], 0, "{shown}");
    assert!(!env.cache().exists());
}

#[test]
fn runs_can_look_but_not_change_it() {
    let env = Env::new();
    for (var, value) in [
        ("PONS_LANE", "some-lane"),
        ("PONS_ACTOR", "agent:claude"),
        ("PONS_CHAT", "1"),
    ] {
        for change in [
            vec!["build-cache", "on"],
            vec!["build-cache", "--max-gb", "5"],
        ] {
            let out = env.command(&change).env(var, value).output().unwrap();
            assert!(!out.status.success(), "{var}: {change:?} went through");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("owner's"), "{var}: {err}");
        }
        let shown = env
            .command(&["--json", "build-cache"])
            .env(var, value)
            .output()
            .unwrap();
        assert!(shown.status.success(), "{var}: looking is fine");
    }
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["enabled"], false, "{shown}");
    assert_eq!(shown["max_gb"], 20, "{shown}");
    let out = env.run(&["build-cache", "--max-gb", "0"]);
    assert!(!out.status.success(), "a zero cap is refused");
}

/// The run's environment as the fake agent wrote it.
fn agent_env(env: &Env, lane: &str) -> String {
    let _ = std::fs::remove_file(&env.env_out);
    env.json(&["agent", "start", lane, "-t", "build it"]);
    for _ in 0..300 {
        if let Ok(text) = std::fs::read_to_string(&env.env_out) {
            return text;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the agent never ran");
}

#[test]
fn agent_runs_get_pons_own_sccache_when_it_is_installed() {
    let env = Env::new();
    env.ok(&["build-cache", "on"]);
    // Not installed (as far as this test's Pons can tell).
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["sccache"]["used"], false, "{shown}");
    assert!(
        shown["sccache"]["reason"]
            .as_str()
            .unwrap()
            .contains("isn't installed"),
        "{shown}"
    );

    let with_sccache = |args: &[&str]| -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let out = env
            .command(&full)
            .env("PONS_SCCACHE", &env.sccache)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}: {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let shown = with_sccache(&["build-cache"]);
    assert_eq!(shown["sccache"]["used"], true, "{shown}");
    assert_eq!(shown["sccache"]["version"], "0.12.0", "{shown}");

    let _ = std::fs::remove_file(&env.env_out);
    with_sccache(&["agent", "start", "worker", "-t", "build it"]);
    let mut text = None;
    for _ in 0..300 {
        if let Ok(t) = std::fs::read_to_string(&env.env_out) {
            text = Some(t);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let text = text.expect("the agent never ran");
    // The wrapper: Pons's, which reads the current settings at each
    // compile. Nothing else about sccache comes from the run's environment.
    let wrapper = env.root.join(".pons").join("rustc-wrapper");
    assert!(
        text.contains(&format!("wrapper={}\n", wrapper.display())),
        "{text}"
    );
    for empty in ["dir", "size", "socket", "conf", "bucket"] {
        assert!(
            text.contains(&format!("\n{empty}=\n")) || text.starts_with(&format!("{empty}=\n")),
            "{empty} isn't set: {text}"
        );
    }

    // Without it (or with the cache off), runs are left as they were.
    let text = agent_env(&env, "plain");
    assert!(text.contains("wrapper=\n"), "{text}");
    assert!(text.contains("bucket=someone-elses\n"), "{text}");
}

/// While agents run in a sandbox, one lane's build output must not reach
/// another: no seed is kept and no sccache is used.
#[cfg(target_os = "macos")]
#[test]
fn nothing_is_shared_while_agents_run_in_a_sandbox() {
    let env = Env::new();
    env.ok(&["build-cache", "on"]);
    std::fs::create_dir_all(&env.home).unwrap();
    std::fs::write(env.home.join("agents.toml"), "sandbox = true\n").unwrap();
    let shown = env.json(&["build-cache"]);
    assert!(
        shown["blocked"].as_str().unwrap().contains("sandbox"),
        "{shown}"
    );
    env.land_built("done", 100);
    assert!(!env.lane("done").join("target/debug").exists());
    let shown = env.json(&["build-cache"]);
    assert!(shown["seed"].is_null(), "{shown}");
}

impl Env {
    fn sccache_env(&self) -> Vec<(&'static str, String)> {
        vec![("PONS_SCCACHE", self.sccache.display().to_string())]
    }

    /// What a run's compile does through the wrapper: what sccache got
    /// (`Some`), or `None` when the compiler ran on its own.
    fn compile(&self, wrapper: &Path) -> Option<String> {
        let rustc = self.sccache.with_file_name("rustc");
        executable(&rustc, FAKE_RUSTC);
        let sccache_out = self.home.with_file_name("sccache-out");
        let rustc_out = self.home.with_file_name("rustc-out");
        let _ = std::fs::remove_file(&sccache_out);
        let _ = std::fs::remove_file(&rustc_out);
        let out = Command::new(wrapper)
            .arg(&rustc)
            .arg("--crate-name=app")
            // What a run could have set itself: never reaches sccache.
            .env("SCCACHE_BUCKET", "someone-elses")
            .env("SCCACHE_DIR", "/somewhere/else")
            .env("SCCACHE_CONF", "/their/config")
            .env("FAKE_SCCACHE_OUT", &sccache_out)
            .env("FAKE_RUSTC_OUT", &rustc_out)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        match std::fs::read_to_string(&sccache_out) {
            Ok(text) => {
                assert!(!rustc_out.exists());
                Some(text)
            }
            Err(_) => {
                let text = std::fs::read_to_string(&rustc_out).expect("nothing ran");
                assert!(text.contains("args=--crate-name=app\n"), "{text}");
                None
            }
        }
    }

    /// Pons's sccache config: the disk cache's folder and size, and
    /// nothing else.
    fn sccache_conf(&self) -> (String, u64) {
        let text = std::fs::read_to_string(self.cache().join("sccache.toml")).unwrap();
        let (mut dir, mut size) = (None, None);
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(v) = line.strip_prefix("dir = ") {
                dir = Some(serde_json::from_str::<String>(v).unwrap());
            } else if let Some(v) = line.strip_prefix("size = ") {
                size = Some(v.parse().unwrap());
            } else {
                // No [dist], no remote storage, nothing else.
                assert_eq!(line, "[cache.disk]", "{text}");
            }
        }
        (dir.unwrap(), size.unwrap())
    }
}

/// The user's own sccache config (remote storage, distributed compiles)
/// never applies to Pons's runs, and a run that's already going follows
/// later changes to the settings: a new cap, and off.
#[test]
fn runs_compile_with_pons_own_sccache_settings_as_they_are_now() {
    let env = Env::new();
    env.ok(&["build-cache", "on"]);
    // The user's config, where sccache would look without SCCACHE_CONF.
    for dir in [
        env.home.join(".config/sccache"),
        env.home.join("Library/Application Support/Mozilla.sccache"),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config"),
            "[dist]\nscheduler_url = \"https://elsewhere.example\"\n[cache.s3]\nbucket = \"theirs\"\n",
        )
        .unwrap();
    }
    let mut start = env.command(&["--json", "agent", "start", "worker", "-t", "build it"]);
    for (k, v) in env.sccache_env() {
        start.env(k, v);
    }
    let _ = std::fs::remove_file(&env.env_out);
    assert!(start.output().unwrap().status.success());
    let mut text = None;
    for _ in 0..300 {
        if let Ok(t) = std::fs::read_to_string(&env.env_out) {
            text = Some(t);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let text = text.expect("the agent never ran");
    let wrapper = text
        .lines()
        .find_map(|l| l.strip_prefix("wrapper="))
        .map(PathBuf::from)
        .unwrap();
    assert!(wrapper.is_file(), "{text}");

    // A compile goes through sccache with Pons's config alone.
    let cache = env.cache();
    let got = env.compile(&wrapper).expect("sccache is used");
    let conf = cache.join("sccache.toml");
    assert!(got.contains(&format!("conf={}\n", conf.display())), "{got}");
    assert!(
        got.contains(&format!(
            "socket={}\n",
            cache.join("sccache.sock").display()
        )),
        "{got}"
    );
    for empty in ["dir", "size", "bucket"] {
        assert!(got.contains(&format!("\n{empty}=\n")), "{empty}: {got}");
    }
    assert!(got.contains("--crate-name=app"), "{got}");
    // The cap in bytes (sccache's G would be GiB).
    let (dir, size) = env.sccache_conf();
    assert_eq!(dir, cache.join("sccache").display().to_string());
    assert_eq!(size, 20_000_000_000);
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["max_gb"], 20, "{shown}");

    // A lower cap reaches the same run's next compile.
    env.ok(&["build-cache", "--max-gb", "3"]);
    assert_eq!(env.sccache_conf().1, 3_000_000_000);
    assert!(env.compile(&wrapper).is_some());

    // Off: the run's next compile is the compiler alone, and nothing it
    // does starts sccache again.
    env.ok(&["build-cache", "off"]);
    assert!(!cache.exists());
    assert_eq!(env.compile(&wrapper), None);
    assert!(!cache.exists(), "no cache came back");

    // On again: the wrapper is still there, but sccache only once a run
    // asks for it (which writes the config).
    env.ok(&["build-cache", "on"]);
    assert_eq!(env.compile(&wrapper), None);
}

/// A capture cut short (a process exit mid-move) leaves an `incoming-*`
/// folder: it's counted, and goes with the next settings change or sweep.
#[test]
fn interrupted_captures_are_counted_and_cleared() {
    let env = Env::new();
    env.ok(&["build-cache", "on", "--max-gb", "5"]);
    let leftover = env.cache().join("incoming-123/0/build/serde");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("big"), "x".repeat(5000)).unwrap();
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["leftover_bytes"], 5000, "{shown}");
    assert_eq!(shown["bytes"], 5000, "{shown}");
    let text = env.ok(&["build-cache"]);
    assert!(text.contains("interrupted"), "{text}");

    env.ok(&["build-cache", "--max-gb", "4"]);
    assert!(!env.cache().join("incoming-123").exists());
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["leftover_bytes"], 0, "{shown}");
}

/// Links in a finished lane's profile folder (cleanup allows them inside
/// what it takes) never make it into the seed.
#[test]
fn a_seed_keeps_no_links() {
    use std::os::unix::fs::symlink;
    let env = Env::new();
    env.ok(&["build-cache", "on"]);
    env.ok(&["lane", "new", "first", "-i", "a change"]);
    env.build("first", 100);
    let outside = env.root.with_file_name("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("precious"), "kept").unwrap();
    let debug = env.lane("first").join("target/debug");
    std::fs::create_dir_all(debug.join("deps")).unwrap();
    symlink(&outside, debug.join("deps/shared")).unwrap();
    symlink(outside.join("precious"), debug.join("build/serde/aaaa/out")).unwrap();
    symlink("../deps", debug.join("build/inside")).unwrap();
    std::fs::write(env.lane("first").join("first.txt"), "work\n").unwrap();
    env.ok(&["land", "first"]);
    let shown = env.json(&["build-cache"]);
    assert_eq!(shown["seed"]["lane"], "first", "{shown}");

    fn links(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                out.push(entry.path());
            } else if kind.is_dir() {
                links(&entry.path(), out);
            }
        }
    }
    let mut found = Vec::new();
    links(&env.cache().join("seed"), &mut found);
    assert_eq!(found, Vec::<PathBuf>::new());
    assert!(
        env.cache()
            .join("seed/0/build/serde/aaaa/fingerprint/lib-serde.json")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("precious")).unwrap(),
        "kept"
    );
}
