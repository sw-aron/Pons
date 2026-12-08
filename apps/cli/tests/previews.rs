//! Lane previews end to end: `pons preview start|list|status|logs|stop`
//! with a tiny real server (`python3 -m http.server`, on macOS and Linux).

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;

/// Serves the lane directory; the port comes from $PORT.
const SERVER: &str = "exec python3 -u -m http.server $PORT --bind 127.0.0.1";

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

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    home: PathBuf,
}

impl Drop for Env {
    /// Never leave a server running when a test fails.
    fn drop(&mut self) {
        if let Ok(list) = self.try_json(&["preview", "list"]) {
            for p in list.as_array().into_iter().flatten() {
                if let Some(lane) = p["lane"].as_str() {
                    let _ = self.run(&["preview", "stop", lane]);
                }
            }
        }
    }
}

impl Env {
    fn new(pons_toml: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        if !pons_toml.is_empty() {
            std::fs::write(root.join("pons.toml"), pons_toml).unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            root,
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn run(&self, args: &[&str]) -> Output {
        pons_testkit::command(env!("CARGO_BIN_EXE_pons"))
            .args(args)
            .current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env_remove("PONS_THREAD")
            .output()
            .unwrap()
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

    fn try_json(&self, args: &[&str]) -> Result<Value, String> {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let out = self.run(&full);
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
    }

    fn json(&self, args: &[&str]) -> Value {
        self.try_json(args)
            .unwrap_or_else(|e| panic!("pons {args:?}: {e}"))
    }

    fn lane(&self, name: &str) -> String {
        self.ok(&["lane", "new", name, "-i", "try it"]);
        let view = self.json(&["status", name]);
        view["path"].as_str().unwrap().to_owned()
    }

    fn find(&self, lane: &str) -> Option<Value> {
        self.json(&["preview", "list"])
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["lane"] == lane)
            .cloned()
    }
}

/// A plain HTTP GET; returns (status code, body).
fn get(port: u64, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let code = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    (code, body.to_owned())
}

fn pid_alive(pid: u64) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn start_ready_list_logs_stop() {
    let env = Env::new(&format!(
        "[preview]\nrun = \"{SERVER}\"\nready_path = \"/README.md\"\n"
    ));
    let lane_path = env.lane("a");
    std::fs::write(Path::new(&lane_path).join("page.html"), "lane a's page\n").unwrap();

    // Before starting: status shows what would run.
    let status = env.json(&["preview", "status", "a"]);
    assert!(status["preview"].is_null());
    assert_eq!(status["plan"]["command"], SERVER);
    assert_eq!(status["plan"]["source"], "pons.toml");

    let p = env.json(&["preview", "start", "a"]);
    assert_eq!(p["running"], true);
    assert_eq!(p["ready"], true);
    assert_eq!(p["source"], "pons.toml");
    let port = p["port"].as_u64().unwrap();
    assert_eq!(p["url"], format!("http://localhost:{port}/"));

    // It serves the lane's own files.
    let (code, body) = get(port, "/page.html");
    assert_eq!(code, 200);
    assert_eq!(body, "lane a's page\n");

    // A second start is refused while it runs.
    let again = env.run(&["preview", "start", "a"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already running"));

    let listed = env.find("a").expect("listed");
    assert_eq!(listed["running"], true);
    assert_eq!(listed["port"], port);
    let text = env.ok(&["preview", "list"]);
    assert!(text.contains("running"), "{text}");

    let status = env.json(&["preview", "status", "a"]);
    assert_eq!(status["preview"]["port"], port);

    wait_until("the request in the log", || {
        env.json(&["preview", "logs", "a"])["output"]
            .as_str()
            .unwrap()
            .contains("GET /page.html")
    });

    let stopped = env.json(&["preview", "stop", "a"]);
    assert_eq!(stopped["running"], false);
    assert!(!pid_alive(p["pid"].as_u64().unwrap()));
    assert!(TcpStream::connect(("127.0.0.1", port as u16)).is_err());
    assert_eq!(env.find("a").unwrap()["running"], false);

    // Restarting keeps the lane's port.
    let p2 = env.json(&["preview", "start", "a"]);
    assert_eq!(p2["port"], port);
    env.ok(&["preview", "stop", "a"]);
}

#[test]
fn two_lanes_get_different_ports_and_dead_servers_are_noticed() {
    let env = Env::new(&format!("[preview]\nrun = \"{SERVER}\"\n"));
    let path_a = env.lane("a");
    let path_b = env.lane("b");
    std::fs::write(Path::new(&path_a).join("who.txt"), "a\n").unwrap();
    std::fs::write(Path::new(&path_b).join("who.txt"), "b\n").unwrap();

    let a = env.json(&["preview", "start", "a"]);
    let b = env.json(&["preview", "start", "b"]);
    let (port_a, port_b) = (a["port"].as_u64().unwrap(), b["port"].as_u64().unwrap());
    assert_ne!(port_a, port_b);
    assert_eq!(get(port_a, "/who.txt").1, "a\n");
    assert_eq!(get(port_b, "/who.txt").1, "b\n");

    // Kill b's server behind Pons's back (no exit code gets written).
    let pid_b = b["pid"].as_u64().unwrap();
    Command::new("kill")
        .args(["-KILL", &format!("-{pid_b}")])
        .status()
        .unwrap();
    wait_until("b to be seen as dead", || {
        env.find("b").unwrap()["running"] == false
    });
    assert_eq!(env.find("a").unwrap()["running"], true);

    // Removing a lane stops its preview and forgets it.
    let pid_a = a["pid"].as_u64().unwrap();
    env.ok(&["lane", "rm", "a"]);
    assert!(!pid_alive(pid_a));
    assert!(TcpStream::connect(("127.0.0.1", port_a as u16)).is_err());
    assert!(env.find("a").is_none());
}

#[test]
fn failures_report_output_and_stop() {
    let env = Env::new("");
    env.lane("a");

    // Nothing configured or detectable.
    let none = env.run(&["preview", "start", "a"]);
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("[preview] run"));
    let status = env.json(&["preview", "status", "a"]);
    assert!(status["plan"].is_null());
    assert!(status["plan_error"].as_str().unwrap().contains("--cmd"));

    // Exits before it's ready.
    let early = env.run(&[
        "preview",
        "start",
        "a",
        "--cmd",
        "echo boom on $PORT; exit 3",
    ]);
    assert!(!early.status.success());
    let err = String::from_utf8_lossy(&early.stderr);
    assert!(err.contains("exit 3") && err.contains("boom on"), "{err}");
    assert_eq!(env.find("a").unwrap()["running"], false);

    // Never listens: stopped after the timeout.
    let slow = env.run(&[
        "preview",
        "start",
        "a",
        "--cmd",
        "sleep 30",
        "--timeout",
        "1",
    ]);
    assert!(!slow.status.success());
    assert!(String::from_utf8_lossy(&slow.stderr).contains("wasn't ready"));
    let p = env.find("a").unwrap();
    assert_eq!(p["running"], false);
    assert!(!pid_alive(p["pid"].as_u64().unwrap()));
}
