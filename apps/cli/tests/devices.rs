//! Devices end to end (#134), through the real binaries: two `ponsd`s on
//! loopback, one the host (with the repo) and one acting as the owner's
//! other machine, each with its own `$PONS_HOME`. The host makes a join code,
//! the device joins, the repo's checks are routed to the device and run there
//! (the exact tree shipped over git, the log streamed back, build caches
//! kept), and land checks accept the result. Also: join codes work once and
//! expire, the device refuses anything but an owner-scoped host token and
//! anything relayed from off the tailnet, an offline device falls back to
//! local, and an SSH machine (a fake `ssh` that runs commands locally)
//! detects, ships and runs the same way.
//!
//! Nothing touches the network or the real `~/.pons`; no agent CLI runs.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Stands in for OpenSSH: skips the options Pons passes, logs the target,
/// and runs the remote command here with `$HOME` pointed at the "machine's"
/// home. The target `offline` behaves like an unreachable host.
const FAKE_SSH: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -o|-p) shift 2 ;;
    -T) shift ;;
    --) shift; break ;;
    *) break ;;
  esac
done
dest="$1"; shift
echo "$dest" >> "$FAKE_SSH_LOG"
case "$dest" in
  offline) echo "ssh: connect to host offline port 22: Connection refused" >&2; exit 255 ;;
esac
HOME="$FAKE_SSH_HOME" exec sh -c "$*"
"#;

const CHECKS: &str = r#"[land]
require_checks = true

[[check]]
name = "where"
run = "mkdir -p target && echo run >> target/runs && echo \"device=${PONS_DEVICE:-no} lane=$PONS_LANE runs=$(wc -l < target/runs | tr -d ' ')\" && test -f feature.txt"
"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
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

fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn ponsd_bin() -> PathBuf {
    let bin = Path::new(env!("CARGO_BIN_EXE_pons")).with_file_name("ponsd");
    if !bin.exists() {
        let cargo = option_env!("CARGO").unwrap_or("cargo");
        let status = Command::new(cargo)
            .args(["build", "-p", "pons-daemon", "--bin", "ponsd"])
            .status()
            .expect("build ponsd");
        assert!(status.success(), "building ponsd failed");
    }
    bin
}

/// One machine: its own `$PONS_HOME`, secret store and `ponsd`.
struct Machine {
    dir: PathBuf,
    path: String,
    child: Option<Child>,
    log: Arc<Mutex<Vec<String>>>,
    http: String,
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Machine {
    fn new(base: &Path, name: &str, path: &str) -> Machine {
        let dir = base.join(name);
        for d in ["home", "keychain"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        Machine {
            dir,
            path: path.to_owned(),
            child: None,
            log: Arc::new(Mutex::new(Vec::new())),
            http: String::new(),
        }
    }

    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn env(&self, cmd: &mut Command) {
        cmd.env("PONS_HOME", self.home())
            .env("PONS_SOCKET", self.dir.join("ponsd.sock"))
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.dir.join("keychain").display()),
            )
            .env("PATH", &self.path)
            .env("PONS_COW", "off")
            .env("PONS_DEVICE_POLL_MS", "300")
            .env("FAKE_SSH_LOG", self.dir.join("ssh.log"))
            .env("FAKE_SSH_HOME", self.dir.join("ssh-home"))
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_THREAD")
            .env_remove("T3CODE_THREAD_ID");
    }

    fn start(&mut self) {
        let mut cmd = pons_testkit::command(ponsd_bin());
        self.env(&mut cmd);
        let mut child = cmd
            .arg("--socket")
            .arg(self.dir.join("ponsd.sock"))
            .args(["--debounce-ms", "100", "--http", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start ponsd");
        let stderr = child.stderr.take().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if std::env::var_os("DEVICES_LOG").is_some() {
                    eprintln!("{line}");
                }
                sink.lock().unwrap().push(line);
            }
        });
        self.log = log;
        self.child = Some(child);
        let mut addr = String::new();
        wait_until("ponsd to serve HTTP", Duration::from_secs(20), || {
            if let Some(line) = self
                .log
                .lock()
                .unwrap()
                .iter()
                .find(|l| l.contains("remote: listening on http://"))
            {
                addr = line
                    .split("remote: listening on http://")
                    .nth(1)
                    .unwrap()
                    .trim()
                    .to_owned();
                true
            } else {
                false
            }
        });
        self.http = addr;
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.http)
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        self.env(&mut cmd);
        cmd.args(args)
            .current_dir(dir)
            .env(
                "PONS_DAEMON",
                if self.child.is_some() {
                    "require"
                } else {
                    "off"
                },
            )
            .stdin(Stdio::null())
            .output()
            .expect("run pons")
    }

    fn json(&self, dir: &Path, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let out = self.run(dir, &all);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("pons {args:?}: {e}: {text}"))
    }

    /// `pons test`'s JSON and its stderr (where a device's log streams).
    fn test(&self, dir: &Path, lane: &str) -> (Value, String) {
        let out = self.run(dir, &["--json", "test", lane]);
        let text = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(&text).unwrap_or_else(|e| {
            panic!(
                "pons test: {e}: {text}\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (value, String::from_utf8_lossy(&out.stderr).into_owned())
    }

    fn fails(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.run(dir, args);
        assert!(
            !out.status.success(),
            "pons {args:?} should fail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    }
}

/// A raw HTTP request; returns (status, body).
fn http(addr: &str, method: &str, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 2\r\nContent-Type: application/json\r\n"
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n{}");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("http response");
    (
        head.split(' ').nth(1).unwrap().parse().unwrap(),
        body.to_owned(),
    )
}

fn result(outcome: &Value) -> &Value {
    &outcome["results"][0]
}

#[test]
fn devices_pair_route_and_run_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("ssh"), FAKE_SSH).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), pons_testkit::base_path());

    let mut host = Machine::new(&base, "host", &path);
    let mut studio = Machine::new(&base, "studio", &path);
    host.start();
    studio.start();

    // The owner's repo on the host, with a check that says where it ran and
    // counts runs in an ignored build dir (a stand-in for target/).
    let root = base.join("app");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# app\n").unwrap();
    std::fs::write(root.join("pons.toml"), CHECKS).unwrap();
    std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    host.json(&root, &["init", "--lanes-dir", "../lanes-app"]);

    // --- Join codes: a bad one, then one that works once.
    let err = studio.fails(
        &base,
        &[
            "device",
            "join",
            "pons://device?url=http%3A%2F%2F127.0.0.1%3A1&token=x",
        ],
    );
    assert!(err.contains("join token"), "{err}");
    let code = host.json(&root, &["device", "code", "--url", &host.url()]);
    let code_text = code["code"].as_str().unwrap().to_owned();
    assert!(code_text.starts_with("pons://device?"), "{code}");
    let expires = code["expires_at"].as_i64().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(
        (590..=600).contains(&(expires - now)),
        "ten minutes: {code}"
    );
    let joined = studio.json(
        &base,
        &[
            "device",
            "join",
            &code_text,
            "--name",
            "studio",
            "--url",
            &studio.url(),
        ],
    );
    assert_eq!(joined["name"], "studio", "{joined}");
    // Used up: the same code is refused, and the refused join leaves no token.
    let tokens_before = std::fs::read_to_string(studio.home().join("remote-tokens.toml")).unwrap();
    let err = studio.fails(
        &base,
        &[
            "device",
            "join",
            &code_text,
            "--name",
            "again",
            "--url",
            &studio.url(),
        ],
    );
    assert!(err.contains("expired or was already used"), "{err}");
    assert_eq!(
        std::fs::read_to_string(studio.home().join("remote-tokens.toml")).unwrap(),
        tokens_before
    );
    // Expired: a fresh code whose expiry has passed is refused too.
    let late = host.json(&root, &["device", "code", "--url", &host.url()]);
    let joins = host.home().join("device-joins.toml");
    let text = std::fs::read_to_string(&joins).unwrap();
    let expired = text.replace(
        &format!("expires_at = {}", late["expires_at"]),
        "expires_at = 1",
    );
    assert_ne!(text, expired, "{text}");
    std::fs::write(&joins, expired).unwrap();
    let err = studio.fails(
        &base,
        &[
            "device",
            "join",
            late["code"].as_str().unwrap(),
            "--url",
            &studio.url(),
        ],
    );
    assert!(err.contains("expired or was already used"), "{err}");

    // The host's token on the device is admin-scoped and only for devices.
    let tokens = std::fs::read_to_string(studio.home().join("remote-tokens.toml")).unwrap();
    assert!(tokens.contains("purpose = \"device-runner\""), "{tokens}");
    assert!(tokens.contains("scope = \"admin\""), "{tokens}");
    assert!(
        !tokens.contains("pons_"),
        "only hashes are stored: {tokens}"
    );

    let list = host.json(&root, &["device", "list", "--probe"]);
    let d = &list["devices"][0];
    assert_eq!(d["name"], "studio", "{list}");
    assert_eq!(d["online"], true, "{list}");
    assert_eq!(d["connection"], "ponsd", "{list}");
    let labels: Vec<&str> = d["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(labels.iter().any(|l| l.starts_with("cpus:")), "{labels:?}");
    host.json(&root, &["device", "label", "studio", "--add", "fast"]);

    // --- The device refuses what isn't the owner's host.
    // A normal admin token (the phone's, say) can't use the runner.
    let phone = studio.json(
        &base,
        &[
            "remote", "token", "create", "--name", "phone", "--scope", "admin",
        ],
    );
    let phone_auth = format!("Bearer {}", phone["token"].as_str().unwrap());
    let (status, body) = http(
        &studio.http,
        "GET",
        "/v1/device/info",
        &[("Authorization", &phone_auth)],
    );
    assert_eq!(status, 403, "{body}");
    // A device-runner token below admin scope can't either...
    let weak = studio.json(
        &base,
        &[
            "remote", "token", "create", "--name", "weak", "--scope", "write",
        ],
    );
    let file = studio.home().join("remote-tokens.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        text.replace(
            "name = \"weak\"\n",
            "name = \"weak\"\npurpose = \"device-runner\"\n",
        ),
    )
    .unwrap();
    let weak_auth = format!("Bearer {}", weak["token"].as_str().unwrap());
    let (status, body) = http(
        &studio.http,
        "GET",
        "/v1/device/info",
        &[("Authorization", &weak_auth)],
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("owner-scoped"), "{body}");
    // ...and a device-runner token is good for nothing else.
    let (status, body) = http(
        &studio.http,
        "GET",
        "/v1/whoami",
        &[("Authorization", &weak_auth)],
    );
    assert_eq!(status, 403, "{body}");
    // Anything relayed from off the tailnet is refused before auth.
    let (status, body) = http(
        &studio.http,
        "GET",
        "/v1/device/info",
        &[
            ("Authorization", &phone_auth),
            ("X-Forwarded-For", "8.8.8.8"),
        ],
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("only over the tailnet"), "{body}");
    let (status, body) = http(
        &host.http,
        "POST",
        "/v1/devices/join",
        &[
            ("Authorization", "Bearer ponsjoin_x"),
            ("Cf-Connecting-IP", "8.8.8.8"),
        ],
    );
    assert_eq!(status, 403, "{body}");

    // --- Route the repo's checks to the studio and run them there.
    let route = host.json(
        &root,
        &[
            "device",
            "route",
            "--checks",
            "studio",
            "--checks",
            "label:macos",
        ],
    );
    assert_eq!(route["routes"]["checks"][0], "studio", "{route}");
    let lane = host.json(&root, &["lane", "new", "feat", "-i", "add the feature"]);
    let feat = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(feat.join("feature.txt"), "on\n").unwrap();
    let (outcome, streamed) = host.test(&root, "feat");
    assert_eq!(outcome["passed"], true, "{outcome}\n{streamed}");
    assert_eq!(outcome["device"], "studio", "{outcome}");
    assert_eq!(result(&outcome)["tester"], "device:studio", "{outcome}");
    let output = result(&outcome)["output"].as_str().unwrap();
    assert!(output.contains("device=1 lane=feat runs=1"), "{output}");
    // The log streamed to the caller while it ran.
    assert!(streamed.contains("device=1 lane=feat runs=1"), "{streamed}");
    assert!(streamed.contains("── where ──"), "{streamed}");
    // It ran in the studio's own scratch checkout, not the host's.
    let work = studio.home().join("device-work");
    let keys: Vec<_> = std::fs::read_dir(&work).unwrap().flatten().collect();
    assert_eq!(keys.len(), 1);
    let checkout = keys[0].path().join("checkout");
    assert!(checkout.join("target/runs").is_file());
    assert!(!root.join("target").exists());
    assert!(
        git(&checkout, &["remote"]).is_empty(),
        "the scratch repo has no remotes to fetch from"
    );

    // A second change: the build dir (cache) survives between runs.
    std::fs::write(feat.join("more.txt"), "more\n").unwrap();
    let (outcome, _) = host.test(&root, "feat");
    assert_eq!(outcome["passed"], true, "{outcome}");
    assert!(
        result(&outcome)["output"]
            .as_str()
            .unwrap()
            .contains("runs=2"),
        "{outcome}"
    );
    // A failing change fails on the device too.
    std::fs::remove_file(feat.join("feature.txt")).unwrap();
    let (outcome, _) = host.test(&root, "feat");
    assert_eq!(outcome["passed"], false, "{outcome}");
    assert_eq!(result(&outcome)["status"], "fail", "{outcome}");
    std::fs::write(feat.join("feature.txt"), "on\n").unwrap();
    let (outcome, _) = host.test(&root, "feat");
    assert_eq!(outcome["passed"], true, "{outcome}");

    // Recorded like a local run: the land gate accepts it.
    let landed = host.json(&root, &["land", "feat"]);
    assert!(landed["change_id"].is_string(), "{landed}");
    let list = host.json(&root, &["device", "list"]);
    assert_eq!(list["devices"][0]["last_run"]["state"], "pass", "{list}");

    // --- Removing the device revokes the host's token on it.
    let removed = host.json(&root, &["device", "rm", "studio"]);
    assert_eq!(removed["device_revoked_token"], true, "{removed}");
    let tokens = std::fs::read_to_string(studio.home().join("remote-tokens.toml")).unwrap();
    assert!(!tokens.contains("name = \"host-"), "{tokens}");

    // --- Pair again, then take it offline: checks fall back to local.
    let code = host.json(&root, &["device", "code", "--url", &host.url()]);
    studio.json(
        &base,
        &[
            "device",
            "join",
            code["code"].as_str().unwrap(),
            "--name",
            "studio",
            "--url",
            &studio.url(),
        ],
    );
    host.json(&root, &["device", "route", "--checks", "studio"]);
    studio.stop();
    let lane = host.json(&root, &["lane", "new", "second", "-i", "second change"]);
    let second = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(second.join("feature.txt"), "two\n").unwrap();
    // Wait for the host's poll to notice, so routing doesn't probe.
    wait_until("the studio to go offline", Duration::from_secs(20), || {
        host.json(&root, &["device", "list"])["devices"][0]["online"] == false
    });
    let (outcome, _) = host.test(&root, "second");
    assert_eq!(outcome["passed"], true, "{outcome}");
    assert!(outcome["device"].is_null(), "{outcome}");
    assert!(
        outcome["routing"]
            .as_str()
            .unwrap()
            .contains("studio is offline"),
        "{outcome}"
    );
    assert!(
        result(&outcome)["output"]
            .as_str()
            .unwrap()
            .contains("device=no"),
        "{outcome}"
    );
    host.json(&root, &["device", "rm", "studio"]);

    // --- An SSH machine (the fake ssh runs commands here, as "the laptop").
    let err = host.fails(&root, &["device", "add-ssh", "offline"]);
    assert!(err.contains("Connection refused"), "{err}");
    let err = host.fails(&root, &["device", "add-ssh", "--", "-oProxyCommand=evil"]);
    assert!(err.contains("isn't an ssh target"), "{err}");
    let laptop = host.json(
        &root,
        &["device", "add-ssh", "me@laptop:2222", "--name", "laptop"],
    );
    assert_eq!(laptop["connection"], "ssh", "{laptop}");
    assert_eq!(laptop["shell"], "sh", "{laptop}");
    assert!(laptop["info"]["cpus"].as_u64().unwrap() > 0, "{laptop}");
    host.json(&root, &["device", "route", "--checks", "laptop"]);
    let lane = host.json(&root, &["lane", "new", "third", "-i", "third change"]);
    let third = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(third.join("feature.txt"), "three\n").unwrap();
    let (outcome, streamed) = host.test(&root, "third");
    assert_eq!(outcome["passed"], true, "{outcome}\n{streamed}");
    assert_eq!(outcome["device"], "laptop", "{outcome}");
    assert_eq!(result(&outcome)["tester"], "device:laptop", "{outcome}");
    assert!(
        result(&outcome)["output"]
            .as_str()
            .unwrap()
            .contains("device=1 lane=third runs=1"),
        "{outcome}"
    );
    assert!(streamed.contains("lane=third"), "{streamed}");
    let ssh_home = host.dir.join("ssh-home");
    let laptop_work: Vec<_> = std::fs::read_dir(ssh_home.join(".pons/device-work"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(laptop_work.len(), 1);
    assert!(laptop_work[0].path().join("checkout/target/runs").is_file());
    // Again: only what's new is shipped, and the cache survives.
    std::fs::write(third.join("again.txt"), "x\n").unwrap();
    let (outcome, _) = host.test(&root, "third");
    assert!(
        result(&outcome)["output"]
            .as_str()
            .unwrap()
            .contains("runs=2"),
        "{outcome}"
    );
    let ssh_log = std::fs::read_to_string(host.dir.join("ssh.log")).unwrap();
    assert!(
        ssh_log.lines().all(|l| l == "me@laptop" || l == "offline"),
        "{ssh_log}"
    );
}
