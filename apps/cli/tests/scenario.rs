//! An end-to-end day with Pons (issue #57): every feature, interacting,
//! through the real binaries. A real `ponsd` runs on a private socket (and an
//! HTTP listener on an ephemeral port) for the whole scenario; the CLI talks
//! to it with `PONS_DAEMON=require`, `pons mcp` is driven over stdio
//! JSON-RPC, and remote callers use device tokens over HTTP.
//!
//! Nothing touches the network or the user's `~/.pons`: `$PONS_HOME`, the
//! secret store (`PONS_SECRET_BACKEND=file:`), the git remotes (bare repos)
//! and GitHub (a fake `gh`) are all temp-dir stand-ins, and the coding agent
//! is a fake `claude` that runs a script the test hands it.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Stand-in for Claude Code. Records its prompt and a checksum of
/// `$STRIPE_KEY` (or "none") in `$FAKE_OUT`, leaks the key into its output
/// the way a careless agent would, runs `$FAKE_OUT/next.sh` (the test's
/// script for this run) in the lane, and ends with stream-json usage.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for last; do :; done
n=0
while ! mkdir "$FAKE_OUT/claim-prompt-$n" 2>/dev/null; do n=$((n+1)); done
printf '%s' "$last" > "$FAKE_OUT/prompt-$n.txt"
if [ -n "$STRIPE_KEY" ]; then
  printf '%s' "$STRIPE_KEY" | cksum > "$FAKE_OUT/env-$n.txt"
else
  echo none > "$FAKE_OUT/env-$n.txt"
fi
echo '{"type":"system","subtype":"init","model":"claude-test"}'
if [ -n "$STRIPE_KEY" ]; then echo "debug: key is $STRIPE_KEY"; fi
if [ -f "$FAKE_OUT/next.sh" ]; then
  mv "$FAKE_OUT/next.sh" "$FAKE_OUT/ran-$n.sh"
  . "$FAKE_OUT/ran-$n.sh"
fi
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Working on it."},{"type":"tool_use","name":"Edit","input":{"file_path":"src/auth/token.rs"}}]}}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":1500,"num_turns":3,"result":"done","total_cost_usd":0.42,"usage":{"input_tokens":30000,"output_tokens":8000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
"#;

/// Just the `gh pr` subcommands Pons uses, with a bare repo standing in for
/// GitHub ($FAKE_GH_ORIGIN) and state in $FAKE_GH_DIR. Every check passes.
/// `gh issue ...` fails, so issue syncs after landing stay best effort.
const FAKE_GH: &str = r#"#!/bin/sh
set -e
dir="$FAKE_GH_DIR"
origin="$FAKE_GH_ORIGIN"
echo "$*" >> "$dir/calls"
[ "$1" = "pr" ] || { echo "fake gh: unsupported $*" >&2; exit 2; }
cmd="$2"; shift 2
case "$cmd" in
create)
  while [ $# -gt 0 ]; do
    case "$1" in
      --head) head="$2"; shift 2 ;;
      --title) title="$2"; shift 2 ;;
      --body) body="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  n=$(( $(cat "$dir/count" 2>/dev/null || echo 0) + 1 ))
  echo "$n" > "$dir/count"
  printf '%s' "$head" > "$dir/pr-$n.head"
  printf '%s' "$title" > "$dir/pr-$n.title"
  printf '%s' "$body" > "$dir/pr-$n.body"
  echo "https://github.com/o/r/pull/$n"
  ;;
view)
  n="$1"
  state=$(cat "$dir/pr-$n.state" 2>/dev/null || echo OPEN)
  sha=$(git -C "$origin" rev-parse "$(cat "$dir/pr-$n.head")" 2>/dev/null || echo "")
  printf '{"state":"%s","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","statusCheckRollup":[{"__typename":"CheckRun","name":"ci","status":"COMPLETED","conclusion":"SUCCESS"}],"url":"https://github.com/o/r/pull/%s","headRefOid":"%s"}\n' "$state" "$n" "$sha"
  ;;
edit)
  n="$1"; shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --body) printf '%s' "$2" > "$dir/pr-$n.body"; shift 2 ;;
      *) shift ;;
    esac
  done
  ;;
merge)
  n="$1"; shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --subject) subject="$2"; shift 2 ;;
      --body) body="$2"; shift 2 ;;
      --match-head-commit) match="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  head=$(git -C "$origin" rev-parse "$(cat "$dir/pr-$n.head")")
  [ -z "$match" ] || [ "$match" = "$head" ] || { echo "head moved" >&2; exit 1; }
  tree=$(git -C "$origin" rev-parse "$head^{tree}")
  commit=$(GIT_AUTHOR_NAME=GitHub GIT_AUTHOR_EMAIL=gh@example.com GIT_COMMITTER_NAME=GitHub GIT_COMMITTER_EMAIL=gh@example.com \
    git -C "$origin" commit-tree "$tree" -p main -m "$subject" -m "$body")
  git -C "$origin" update-ref refs/heads/main "$commit"
  echo MERGED > "$dir/pr-$n.state"
  ;;
*) echo "fake gh: unsupported pr $cmd" >&2; exit 2 ;;
esac
"#;

/// A fake Stripe test key, assembled at runtime so the literal never sits in
/// the source (GitHub push protection would block it).
fn stripe() -> String {
    ["sk", "test", "51ScenarioKeyValue0123456789abcdef"].join("_")
}
const PREVIEW: &str = "exec python3 -u -m http.server $PORT --bind 127.0.0.1";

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

/// The real `ponsd`, with its log collected in the background.
struct Ponsd {
    child: Child,
    log: Arc<Mutex<Vec<String>>>,
    http: String,
}

impl Ponsd {
    /// Wait until the log has a line (after the first `from`) containing
    /// `needle`; returns it.
    fn wait_for_log(&self, from: usize, needle: &str) -> String {
        let mut found = None;
        wait_until(
            &format!("ponsd to log {needle:?}"),
            Duration::from_secs(20),
            || {
                found = self
                    .log
                    .lock()
                    .unwrap()
                    .iter()
                    .skip(from)
                    .find(|l| l.contains(needle))
                    .cloned();
                found.is_some()
            },
        );
        found.unwrap()
    }
}

impl Drop for Ponsd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Temp `$PONS_HOME`, fake tools and a running `ponsd`.
struct World {
    tmp: tempfile::TempDir,
    path: String,
    daemon: Option<Ponsd>,
}

impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // macOS temp dirs are symlinks (/var -> /private/var); repo roots are
        // stored canonical, so use the canonical path everywhere.
        let base = tmp.path().canonicalize().unwrap();
        for dir in ["bin", "home", "fake-out", "gh", "keychain"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        for (name, script) in [("claude", FAKE_CLAUDE), ("gh", FAKE_GH)] {
            let path = base.join("bin").join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!(
            "{}:{}",
            base.join("bin").display(),
            pons_testkit::base_path()
        );
        Self {
            tmp,
            path,
            daemon: None,
        }
    }

    fn base(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    fn at(&self, name: &str) -> PathBuf {
        self.base().join(name)
    }

    fn socket(&self) -> PathBuf {
        self.at("ponsd.sock")
    }

    /// The environment every process gets: the CLI, `pons mcp` and ponsd.
    fn env(&self, cmd: &mut Command) {
        cmd.env("PONS_HOME", self.at("home"))
            .env("PONS_SOCKET", self.socket())
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.at("keychain").display()),
            )
            .env("PONS_GH", self.at("bin/gh"))
            .env("PATH", &self.path)
            .env("FAKE_OUT", self.at("fake-out"))
            .env("FAKE_GH_DIR", self.at("gh"))
            .env("PONS_NOTIFY_INTERVAL_MS", "150")
            .env("PONS_COW", "off")
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_THREAD")
            .env_remove("T3CODE_THREAD_ID")
            .env_remove("STRIPE_KEY");
    }

    fn start_daemon(&mut self) {
        let mut cmd = pons_testkit::command(ponsd_bin());
        self.env(&mut cmd);
        let mut child = cmd
            .arg("--socket")
            .arg(self.socket())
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
                if std::env::var_os("SCENARIO_LOG").is_some() {
                    eprintln!("{line}");
                }
                sink.lock().unwrap().push(line);
            }
        });
        let mut daemon = Ponsd {
            child,
            log,
            http: String::new(),
        };
        let line = daemon.wait_for_log(0, "remote: listening on http://");
        daemon.http = line
            .split("remote: listening on http://")
            .nth(1)
            .unwrap()
            .trim()
            .to_owned();
        daemon.wait_for_log(0, "listening on");
        self.daemon = Some(daemon);
    }

    fn daemon(&self) -> &Ponsd {
        self.daemon.as_ref().expect("ponsd is running")
    }

    fn command(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        self.env(&mut cmd);
        cmd.args(args)
            .current_dir(dir)
            .env(
                "PONS_DAEMON",
                if self.daemon.is_some() {
                    "require"
                } else {
                    "off"
                },
            )
            .stdin(Stdio::null());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
        self.command(dir, args, extra).output().expect("run pons")
    }

    fn ok(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> String {
        let out = self.run(dir, args, extra);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, dir: &Path, args: &[&str]) -> Value {
        self.json_as(dir, args, &[])
    }

    fn json_as(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let text = self.ok(dir, &all, extra);
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("pons {args:?}: {e}: {text}"))
    }

    /// A command that must fail; returns (stdout, stderr).
    fn fails(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> (String, String) {
        let out = self.run(dir, args, extra);
        assert!(
            !out.status.success(),
            "pons {args:?} should fail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// A git repo with `files` committed on `main`, managed by Pons (which
    /// registers it), with a bare `origin` and trunk pushed.
    fn repo(&self, name: &str, files: &[(&str, &str)]) -> (PathBuf, PathBuf) {
        let root = self.at(name);
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), format!("# {name}\n")).unwrap();
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let origin = self.at(&format!("{name}-origin.git"));
        git(
            &self.base(),
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "--quiet", "origin", "main"]);
        self.ok(
            &root,
            &["init", "--lanes-dir", &format!("../lanes-{name}")],
            &[],
        );
        (root, origin)
    }

    /// `pons secret set NAME` as a person, value on stdin.
    fn secret_set(&self, root: &Path, name: &str, value: &str) -> Value {
        let mut child = self
            .command(root, &["--json", "secret", "set", name], &[])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{value}\n").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "secret set: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The script the fake agent runs (in its lane) on its next start.
    fn agent_script(&self, script: &str) {
        std::fs::write(self.at("fake-out/next.sh"), script).unwrap();
    }

    fn fake_out(&self, file: &str) -> String {
        std::fs::read_to_string(self.at("fake-out").join(file)).unwrap()
    }

    /// Wait for the agent in `lane` to finish; returns its run.
    fn wait_for_agent(&self, root: &Path, lane: &str) -> Value {
        let mut run = Value::Null;
        wait_until(
            &format!("the agent in {lane}"),
            Duration::from_secs(30),
            || {
                let runs = self.json(root, &["agent", "list"]);
                run = runs
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["lane"] == lane)
                    .cloned()
                    .unwrap_or(Value::Null);
                run["running"] == false
            },
        );
        run
    }

    /// A request to ponsd's HTTP listener; returns (status, body).
    fn http(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let addr = &self.daemon().http;
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
            body.len()
        );
        if let Some(token) = token {
            req.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(&body);
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text.split_once("\r\n\r\n").expect("http response");
        let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        let value = serde_json::from_str(body).unwrap_or(Value::String(body.to_owned()));
        (status, value)
    }

    fn remote_rpc(&self, token: &str, repo: &Path, method: &str, params: Value) -> (u16, Value) {
        let envelope = json!({ "id": 1, "repo": repo, "method": method, "params": params });
        self.http("POST", "/v1/rpc", Some(token), Some(&envelope))
    }

    /// Subscribe to `/v1/events`; data lines are collected in the background.
    fn events(&self, token: &str) -> Arc<Mutex<Vec<Value>>> {
        let addr = self.daemon().http.clone();
        let mut stream = TcpStream::connect(&addr).unwrap();
        write!(
            stream,
            "GET /v1/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
        )
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                if let Some(data) = line.strip_prefix("data: ")
                    && let Ok(v) = serde_json::from_str::<Value>(data)
                {
                    sink.lock().unwrap().push(v);
                }
            }
        });
        events
    }

    fn mcp(&self, dir: &Path, actor: Option<&str>) -> Mcp {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        self.env(&mut cmd);
        cmd.arg("mcp")
            .current_dir(dir)
            .env("PONS_DAEMON", "require")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(actor) = actor {
            cmd.env("PONS_ACTOR", actor);
        }
        let mut child = cmd.spawn().expect("start pons mcp");
        let mut mcp = Mcp {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            next_id: 1,
        };
        mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "pons-scenario", "version": "0" }
            }),
        );
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        mcp
    }
}

/// `pons mcp` over stdio.
struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "pons mcp exited"
            );
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method} failed: {message}");
                return message["result"].clone();
            }
        }
    }

    /// Call a tool that must succeed; its text parsed as JSON.
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let (is_error, text) = self.try_call(name, arguments);
        assert!(!is_error, "{name}: {text}");
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}: {text}"))
    }

    fn try_call(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (is_error, text)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Fields of a lane that both views must agree on.
fn lane_summary(lanes: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = lanes
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            json!({
                "name": l["name"],
                "change_id": l["change_id"],
                "intent": l["intent"],
                "scope": l["scope"],
                "note": l["note"],
                "issue": l["issue"],
            })
        })
        .collect();
    out.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_owned());
    out
}

fn log_summary(log: &Value) -> Vec<Value> {
    log.as_array()
        .unwrap()
        .iter()
        .map(|l| {
            json!({
                "change_id": l["change_id"],
                "commit_id": l["commit_id"],
                "lane": l["lane"],
                "intent": l["intent"],
                "actor": l["actor"],
                "runs": l["runs"],
            })
        })
        .collect()
}

/// The CLI and MCP see the same lanes and landings.
fn assert_views_match(world: &World, root: &Path, mcp: &mut Mcp) {
    let cli = world.json(root, &["lanes"]);
    let via_mcp = mcp.call("pons_lanes", json!({}));
    assert_eq!(lane_summary(&cli), lane_summary(&via_mcp), "lanes differ");
    let cli = world.json(root, &["log"]);
    let via_mcp = mcp.call("pons_log", json!({}));
    assert_eq!(log_summary(&cli), log_summary(&via_mcp), "log differs");
}

fn cksum(value: &str) -> String {
    let mut child = Command::new("cksum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(value.as_bytes())
        .unwrap();
    String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
}

fn notifications(events: &Arc<Mutex<Vec<Value>>>) -> Vec<(String, String)> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "notification")
        .map(|e| {
            (
                e["kind"].as_str().unwrap_or_default().to_owned(),
                e["lane"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn wait_for_notification(events: &Arc<Mutex<Vec<Value>>>, kind: &str, lane: &str) {
    wait_until(
        &format!("a {kind} notification for {lane}"),
        Duration::from_secs(20),
        || {
            notifications(events)
                .iter()
                .any(|(k, l)| k == kind && l == lane)
        },
    );
}

const APP_TOML: &str = r#"[land]
require_checks = true

[[check]]
name = "tests"
run = 'echo "using key=$STRIPE_KEY"; test ! -f BROKEN && test -n "$STRIPE_KEY"'

[protect]
paths = [".github/**", "pons.toml"]

[secrets]
needs = ["STRIPE_KEY"]

[preview]
run = "exec python3 -u -m http.server $PORT --bind 127.0.0.1"
ready_path = "/README.md"
"#;

/// Steps 1-5, 7 and 10 of #57 in one repo, with ponsd running throughout:
/// set up, an agent from an issue in an exclusive lane, the gates (approval
/// and secret scan), the queue, undo, plain git in the main checkout, a
/// preview and the secrets broker. The MCP view is compared with the CLI's
/// along the way.
#[test]
fn a_day_in_one_repo() {
    let mut world = World::new();
    let human = [("PONS_ACTOR", "human:aron")];
    let agent = [("PONS_ACTOR", "agent:claude@claude-opus-5-5")];

    // 1. A repo with a bare origin, checks, protected paths, needed secrets
    //    and a preview command; a second repo registered next to it.
    let (root, origin) = world.repo(
        "app",
        &[
            ("pons.toml", APP_TOML),
            ("src/lib.rs", "pub mod auth;\n"),
            ("src/auth/token.rs", "pub fn refresh() {}\n"),
            ("docs/guide.md", "# Guide\n"),
        ],
    );
    world.ok(&root, &["authority", "git", "--land-via", "push"], &[]);
    let (other, _) = world.repo("other", &[]);
    let repos = world.json(&root, &["repos", "list"]);
    let names: Vec<&str> = repos
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"app") && names.contains(&"other"),
        "{repos}"
    );
    let _ = other;

    world.start_daemon();
    let mut mcp = world.mcp(&root, Some("agent:claude@claude-opus-5-5"));

    // 10 (setup). A brokered secret, granted to the agent's lane only.
    let set = world.secret_set(&root, "STRIPE_KEY", stripe().as_str());
    assert!(!set.to_string().contains(stripe().as_str()), "{set}");
    world.ok(
        &root,
        &["secret", "grant", "STRIPE_KEY", "--to", "lane:fix-auth"],
        &[],
    );
    let (_, err) = world.fails(
        &root,
        &["secret", "grant", "STRIPE_KEY", "--to", "agent:claude"],
        &agent,
    );
    assert!(err.contains("people"), "{err}");

    // Notifications come from ponsd's /v1/events while someone listens.
    let admin = world.json(
        &root,
        &[
            "remote", "token", "create", "--name", "laptop", "--scope", "admin",
        ],
    );
    let admin = admin["token"].as_str().unwrap().to_owned();
    let events = world.events(&admin);
    // Let the watcher record the repo before anything changes.
    std::thread::sleep(Duration::from_millis(600));

    // 2. An issue, and an agent working on it in a scoped, exclusive lane.
    let issue = world.json_as(
        &root,
        &[
            "issue",
            "new",
            "-t",
            "Fix token refresh race",
            "-b",
            "Tokens expire mid-request.",
            "-l",
            "area: auth",
        ],
        &human,
    );
    let key = issue["key"].as_str().unwrap().to_owned();
    // The agent waits a moment (so the notification watcher has seen its
    // lane), then edits in scope, touches CI (protected) and leaves a
    // secret-looking string behind.
    world.agent_script(
        r#"sleep 1
printf 'pub fn refresh() { /* locked */ }\n' > src/auth/token.rs
mkdir -p .github && printf 'on: push\n' > .github/ci.yml
printf 'api_key = "Zq8xR2mN7vB4kL9pT3wY6hJ1cF5dG0sA"\n' > src/auth/config.toml
"#,
    );
    let started = world.json(
        &root,
        &[
            "agent",
            "start",
            "fix-auth",
            "--issue",
            &key,
            "--scope",
            "src/auth/**",
            "--scope",
            ".github/**",
            "--exclusive",
        ],
    );
    assert_eq!(started["secrets"][0]["name"], "STRIPE_KEY", "{started}");
    let lane_dir = PathBuf::from(
        world.json(&root, &["lane", "show", "fix-auth"])["path"]
            .as_str()
            .unwrap(),
    );

    // A second lane can't take an overlapping exclusive scope; a shared
    // one is fine.
    let (_, err) = world.fails(
        &root,
        &[
            "lane",
            "new",
            "grab",
            "-i",
            "refactor auth",
            "--scope",
            "src/**",
            "--exclusive",
        ],
        &agent,
    );
    assert!(err.contains("fix-auth"), "names the lock holder: {err}");
    assert!(
        !world
            .json(&root, &["lanes"])
            .to_string()
            .contains("\"grab\""),
        "nothing created"
    );
    world.json_as(
        &root,
        &[
            "lane",
            "new",
            "docs",
            "-i",
            "document refresh",
            "--scope",
            "docs/**",
        ],
        &agent,
    );

    let run = world.wait_for_agent(&root, "fix-auth");
    assert_eq!(run["exit_code"], 0, "{run}");
    assert_eq!(run["usage"]["cost_usd"], 0.42, "{run}");
    // 10. The agent got the granted secret injected; its prompt names it,
    //     never the value, and the log shows a reference.
    assert_eq!(world.fake_out("env-0.txt"), cksum(stripe().as_str()));
    let prompt = world.fake_out("prompt-0.txt");
    assert!(prompt.contains("Fix token refresh race"), "{prompt}");
    assert!(prompt.contains("STRIPE_KEY") && !prompt.contains(stripe().as_str()));
    let log = world.json(&root, &["agent", "log", "fix-auth"]);
    let output = log["output"].as_str().unwrap();
    assert!(output.contains("key is [secret:STRIPE_KEY]"), "{output}");
    assert!(!log.to_string().contains(stripe().as_str()), "{log}");

    // A handoff note, written by the agent over MCP.
    mcp.call(
        "pons_note",
        json!({ "lane": "fix-auth", "text": "Done: refresh lock. Next: tests." }),
    );

    // 3. The gates: protected path and a secret finding.
    world.ok(&root, &["snapshot", "fix-auth"], &[]);
    let review = world.json(&root, &["review", "fix-auth"]);
    assert_eq!(review["note"]["text"], "Done: refresh lock. Next: tests.");
    assert_eq!(review["issue"]["key"], key.as_str(), "{review}");
    let blockers = review["blockers"].to_string();
    assert!(blockers.contains("approval"), "{blockers}");
    assert!(
        review["protected_files"]
            .to_string()
            .contains(".github/ci.yml"),
        "{review}"
    );
    assert_eq!(
        review["secrets"][0]["path"], "src/auth/config.toml",
        "{review}"
    );
    let (_, err) = world.fails(&root, &["land", "fix-auth"], &agent);
    assert!(
        err.contains("approve") || err.contains("secret"),
        "land is gated: {err}"
    );
    wait_for_notification(&events, "approval_needed", "fix-auth");
    wait_for_notification(&events, "agent_finished", "fix-auth");

    // Agents can't approve, even over MCP; a person can.
    let (_, err) = world.fails(&root, &["approve", "fix-auth"], &agent);
    assert!(err.contains("agent"), "{err}");
    let (is_error, _) = mcp.try_call(
        "pons_approve",
        json!({ "lane": "fix-auth", "confirm_human": true }),
    );
    assert!(is_error, "the server's agent actor can't approve");
    world.json_as(&root, &["approve", "fix-auth"], &human);
    // Removing the secret is an edit: the approval was for the old version.
    std::fs::write(
        lane_dir.join("src/auth/config.toml"),
        "api_key = \"${STRIPE_KEY}\"\n",
    )
    .unwrap();
    world.ok(&root, &["snapshot", "fix-auth"], &[]);
    let review = world.json(&root, &["review", "fix-auth"]);
    assert!(review["secrets"].as_array().unwrap().is_empty(), "{review}");
    assert!(
        review["blockers"].to_string().contains("approval"),
        "edits need a new approval: {review}"
    );
    world.json_as(&root, &["approve", "fix-auth"], &human);

    // Queue it: sync, checks (which need the brokered secret), land, push.
    world.json(&root, &["queue", "add", "fix-auth"]);
    let ran = world.json(&root, &["queue", "run"]);
    assert_eq!(ran["results"][0]["landed"], true, "{ran}");
    let landed = ran["results"][0]["commit_id"].as_str().unwrap().to_owned();
    assert_eq!(git(&root, &["rev-parse", "main"]), landed);
    assert_eq!(git(&origin, &["rev-parse", "main"]), landed, "pushed");
    let message = git(&root, &["log", "-1", "--format=%B", "main"]);
    assert!(message.contains("Pons-Check: tests"), "{message}");
    assert!(message.contains("Pons-Lane: fix-auth"), "{message}");
    // The check got the brokered secret it needs; its output is redacted.
    assert_eq!(
        ran["results"][0]["test"]["results"][0]["output"], "using key=[secret:STRIPE_KEY]\n",
        "{ran}"
    );
    assert!(!ran.to_string().contains(stripe().as_str()), "{ran}");
    let log = world.json(&root, &["log"]);
    assert_eq!(log[0]["lane"], "fix-auth", "{log}");
    assert_eq!(
        log[0]["runs"]["cost_usd"], 0.42,
        "cost on the landing: {log}"
    );
    let shown = world.json(&root, &["issue", "show", &key]);
    assert_eq!(
        shown["state"], "closed",
        "landing closes the issue: {shown}"
    );
    assert!(
        shown["comments"].to_string().contains("Landed in"),
        "{shown}"
    );
    wait_for_notification(&events, "landed", "fix-auth");
    assert_views_match(&world, &root, &mut mcp);

    // 4. A pushed landing can't be unlanded (that would need a force push).
    let change = log[0]["change_id"].as_str().unwrap().to_owned();
    let (_, stderr) = world.fails(&root, &["unland", "fix-auth", "--change", &change], &[]);
    assert!(stderr.contains("never force-pushes"), "{stderr}");
    // Checkpoints: the lane goes on; a wrong turn is undone and it re-lands.
    std::fs::write(
        lane_dir.join("src/auth/token.rs"),
        "pub fn refresh() { /* v2 */ }\n",
    )
    .unwrap();
    world.ok(&root, &["snapshot", "fix-auth"], &[]);
    std::fs::write(lane_dir.join("src/auth/token.rs"), "broken!\n").unwrap();
    world.ok(&root, &["snapshot", "fix-auth"], &[]);
    let checkpoints = world.json(&root, &["checkpoints", "fix-auth"]);
    assert!(
        checkpoints["checkpoints"].as_array().unwrap().len() >= 2,
        "{checkpoints}"
    );
    world.json(&root, &["undo", "fix-auth"]);
    assert_eq!(
        std::fs::read_to_string(lane_dir.join("src/auth/token.rs")).unwrap(),
        "pub fn refresh() { /* v2 */ }\n"
    );
    world.json(&root, &["lane", "describe", "fix-auth", "-i", "refresh v2"]);
    let relanded = world.json(&root, &["land", "fix-auth", "--test"]);
    assert!(relanded["land"]["commit_id"].is_string(), "{relanded}");
    assert_eq!(
        git(&origin, &["rev-parse", "main"]),
        relanded["land"]["commit_id"].as_str().unwrap()
    );

    // 5. Plain git in the main checkout while ponsd watches.
    world.ok(&root, &["sync", "--main"], &[]);
    let docs_dir = PathBuf::from(
        world.json(&root, &["lane", "show", "docs"])["path"]
            .as_str()
            .unwrap(),
    );
    std::fs::write(docs_dir.join("docs/refresh.md"), "# Refresh\n").unwrap();
    std::fs::write(root.join("CHANGELOG.md"), "- refresh lock\n").unwrap();
    git(&root, &["add", "CHANGELOG.md"]);
    git(&root, &["commit", "--quiet", "-m", "changelog by hand"]);
    let trunk = git(&root, &["rev-parse", "HEAD"]);
    // No pons command runs: ponsd notices (its watcher, or the requests of
    // its notification watcher, whichever comes first) and fast-forwards
    // trunk onto the commit.
    wait_until("ponsd to adopt the commit", Duration::from_secs(20), || {
        git(&root, &["rev-parse", "main"]) == trunk
    });

    // A merge of a side branch.
    git(&root, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(root.join("feature.txt"), "feature\n").unwrap();
    git(&root, &["add", "feature.txt"]);
    git(&root, &["commit", "--quiet", "-m", "feature work"]);
    git(&root, &["checkout", "--quiet", "--detach", &trunk]);
    git(
        &root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "feature",
            "-m",
            "Merge feature",
        ],
    );
    let merged = git(&root, &["rev-parse", "HEAD"]);
    wait_until("ponsd to adopt the merge", Duration::from_secs(20), || {
        git(&root, &["rev-parse", "main"]) == merged
    });
    assert_eq!(
        git(&root, &["log", "-1", "--format=%s", &merged]),
        "Merge feature"
    );
    assert_eq!(
        git(&root, &["rev-list", "--parents", "-n", "1", &merged])
            .split(' ')
            .count(),
        3,
        "the merge keeps both parents"
    );
    let log = world.json(&root, &["log"]);
    assert_eq!(log[0]["lane"], "(git)", "{log}");
    assert_eq!(log[1]["lane"], "(git)", "{log}");
    // Lanes sync onto it, keeping their own work.
    world.json(&root, &["sync", "docs"]);
    assert!(docs_dir.join("feature.txt").exists());
    assert!(docs_dir.join("CHANGELOG.md").exists());
    assert!(docs_dir.join("docs/refresh.md").exists());
    assert_views_match(&world, &root, &mut mcp);

    // 7. A preview of the docs lane, with the lane's pons.toml command.
    let status = world.json(&root, &["preview", "status", "docs"]);
    assert_eq!(status["plan"]["command"], PREVIEW, "{status}");
    let preview = world.json(&root, &["preview", "start", "docs", "--timeout", "60"]);
    let port = preview["port"].as_u64().unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    write!(stream, "GET /docs/refresh.md HTTP/1.0\r\n\r\n").unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    assert!(
        page.contains("# Refresh"),
        "serves the lane's files: {page}"
    );
    world.json(&root, &["preview", "stop", "docs"]);
    let list = world.json(&root, &["preview", "list"]);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|p| p["lane"] != "docs" || p["running"] == false),
        "{list}"
    );

    // 10. `secret run` as an agent only gets what's granted; output redacted.
    let ran = world.json_as(
        &root,
        &[
            "secret",
            "run",
            "--lane",
            "fix-auth",
            "--",
            "sh",
            "-c",
            "echo key=$STRIPE_KEY",
        ],
        &agent,
    );
    let text = ran.to_string();
    assert!(text.contains("key=[secret:STRIPE_KEY]"), "{text}");
    assert!(!text.contains(stripe().as_str()), "{text}");
    let db = std::fs::read(root.join(".pons/pons.db")).unwrap();
    assert!(
        !String::from_utf8_lossy(&db).contains(stripe().as_str()),
        "no value in pons.db"
    );
}

const SET_TOML: &str = r#"[land]
require_checks = true

[[check]]
name = "tests"
run = "test ! -f BROKEN"
"#;

/// A set member's lane directory, from `set new --json`.
fn set_lane(created: &Value, repo: &str) -> PathBuf {
    let lanes = created["lanes"].as_array().unwrap();
    let lane = lanes.iter().find(|l| l["repo_name"] == repo).unwrap();
    PathBuf::from(lane["path"].as_str().unwrap())
}

/// Steps 4 (unland), 6, 8 and 9 of #57: a change set across a push-mode
/// repo and a PR-mode repo, PR publishing with a squash merge recognized on
/// fetch, and remote callers with per-repo roles.
#[test]
fn sets_pull_requests_and_remote_roles() {
    let mut world = World::new();
    let (api, api_origin) = world.repo("api", &[("pons.toml", SET_TOML)]);
    let (web, web_origin) = world.repo("web", &[("pons.toml", SET_TOML)]);
    world.ok(&api, &["authority", "git", "--land-via", "push"], &[]);
    world.ok(&web, &["authority", "git", "--land-via", "pr"], &[]);
    world.start_daemon();
    let gh_env = [("FAKE_GH_ORIGIN", web_origin.to_str().unwrap())];
    let mut mcp = world.mcp(&web, Some("agent:claude@claude-opus-5-5"));

    // 4. In PR mode a landing is local until published, so it can be
    //    unlanded: the change goes back into its lane, then lands again.
    let lane = world.json(&web, &["lane", "new", "hotfix", "-i", "fix the header"]);
    let hotfix = PathBuf::from(lane["path"].as_str().unwrap());
    std::fs::write(hotfix.join("header.html"), "<h1>fixed</h1>\n").unwrap();
    let landed = world.json(&web, &["land", "hotfix", "--test"]);
    assert_eq!(landed["land"]["publish_pending"], true, "{landed}");
    let change = landed["land"]["change_id"].as_str().unwrap().to_owned();
    let before = git(&web_origin, &["rev-parse", "main"]);
    // An agent cannot choose a governing project by passing a repo argument.
    // Refusal must leave the landing intact for an explicit owner rollback.
    let args = json!({ "lane": "hotfix", "repo": web.to_string_lossy() });
    let (refused, why) = mcp.try_call("pons_unland", args.clone());
    assert!(
        refused && why.contains("can't tell which repo this run is for"),
        "{why}"
    );
    assert!(world.json(&web, &["log"]).to_string().contains(&change));
    assert_eq!(git(&web_origin, &["rev-parse", "main"]), before);
    // Over owner MCP, with no change id: the lane's most recent landing.
    let unlanded = world.mcp(&web, None).call("pons_unland", args);
    assert!(unlanded.to_string().contains(&change), "{unlanded}");
    assert!(world.json(&web, &["log"]).as_array().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(hotfix.join("header.html")).unwrap(),
        "<h1>fixed</h1>\n",
        "the work is back in the lane"
    );
    let status = world.json(&web, &["status", "hotfix"]);
    assert_eq!(
        status["change_id"],
        change.as_str(),
        "same change: {status}"
    );
    let landed = world.json(&web, &["land", "hotfix", "--test"]);
    assert_eq!(landed["land"]["change_id"], change.as_str(), "{landed}");
    assert_views_match(&world, &web, &mut mcp);

    // 6. A change set across both repos; a failing check in one means
    //    nothing lands anywhere.
    let created = world.json_as(
        &api,
        &[
            "set",
            "new",
            "rename-user",
            "-i",
            "rename user to member",
            "--repo",
            "api",
            "--repo",
            "web",
        ],
        &[("PONS_ACTOR", "agent:claude@claude-opus-5-5")],
    );
    let set_id = created["set"]["id"]
        .as_str()
        .or_else(|| created["id"].as_str())
        .unwrap()
        .to_owned();
    let lane_of = |repo: &str| set_lane(&created, repo);
    std::fs::write(lane_of("api").join("member.rs"), "pub struct Member;\n").unwrap();
    std::fs::write(
        lane_of("web").join("member.ts"),
        "export type Member = {};\n",
    )
    .unwrap();
    std::fs::write(lane_of("web").join("BROKEN"), "x\n").unwrap();
    let api_before = git(&api_origin, &["rev-parse", "main"]);
    let web_trunk_before = git(&web, &["rev-parse", "main"]);
    let out = world.run(&api, &["--json", "set", "land", &set_id], &gh_env);
    assert!(!out.status.success(), "a failing check fails the set");
    let outcome: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(outcome["landed"], false, "{outcome}");
    assert_eq!(git(&api_origin, &["rev-parse", "main"]), api_before);
    assert_eq!(git(&web, &["rev-parse", "main"]), web_trunk_before);
    assert!(!git(&api, &["log", "--format=%B", "main"]).contains("Pons-Set"));

    // Fixed: both land, each with the set's trailer; the PR is opened.
    std::fs::remove_file(lane_of("web").join("BROKEN")).unwrap();
    let outcome = world.json_as(&api, &["set", "land", &set_id], &gh_env);
    assert_eq!(outcome["landed"], true, "{outcome}");
    let api_msg = git(&api, &["log", "-1", "--format=%B", "main"]);
    let web_msg = git(&web, &["log", "-1", "--format=%B", "main"]);
    assert!(
        api_msg.contains(&format!("Pons-Set: {set_id}")),
        "{api_msg}"
    );
    assert!(
        web_msg.contains(&format!("Pons-Set: {set_id}")),
        "{web_msg}"
    );
    assert_eq!(
        git(&api_origin, &["rev-parse", "main"]),
        git(&api, &["rev-parse", "main"]),
        "push mode pushed"
    );
    assert_eq!(
        git(&web_origin, &["rev-parse", "main"]),
        before,
        "PR mode didn't"
    );
    // Regression (#57): the set only opens its own pull request. The
    // older unpublished hotfix is ahead, so nothing is pushed or merged
    // (it used to merge the hotfix's PR, then merge the set's own before
    // cross-linking it, whenever CI was green).
    let web_member = outcome["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["repo_name"] == "web")
        .unwrap();
    assert!(web_member["pr_url"].is_null(), "{outcome}");
    assert!(
        web_member["publish_error"]
            .as_str()
            .unwrap()
            .contains("earlier landings are published first"),
        "{outcome}"
    );
    assert!(
        !world.at("gh/calls").exists(),
        "gh wasn't asked to do anything"
    );

    // 8. Publish the PR-mode landings, oldest first, one pull request each
    //    (`--batch 1`; by default they'd share one); the squash merges come
    //    back on fetch and replace the local landings, keeping provenance.
    let published = world.json_as(&web, &["publish", "--batch", "1"], &gh_env);
    assert_eq!(published["merged"], 2, "{published}");
    assert_eq!(published["done"], true, "{published}");
    let body = std::fs::read_to_string(world.at("gh/pr-2.body")).unwrap();
    assert!(
        body.contains("Part of change set rename-user") && body.contains("api (lane rename-user)"),
        "the set's PR links the other repo: {body}"
    );
    world.json_as(&web, &["fetch"], &gh_env);
    let log = world.json(&web, &["log"]);
    let squash = git(&web_origin, &["rev-parse", "main"]);
    assert_eq!(git(&web, &["rev-parse", "main"]), squash, "{log}");
    assert_eq!(log[0]["commit_id"], squash.as_str(), "{log}");
    assert_eq!(log[0]["lane"], "rename-user", "{log}");
    assert_eq!(log[0]["published"], true, "{log}");
    assert_eq!(log[1]["lane"], "hotfix", "{log}");
    assert_eq!(log[1]["published"], true, "{log}");
    let body = git(&web_origin, &["log", "-1", "--format=%B", "main"]);
    assert!(body.contains(&format!("Pons-Set: {set_id}")), "{body}");
    // The squash commits keep their landings' provenance.
    let why = world.json(&web, &["why", "header.html:1", "--trunk"]);
    assert_eq!(why["hunks"][0]["change_id"], change.as_str(), "{why}");
    assert_eq!(why["hunks"][0]["intent"], "fix the header", "{why}");
    assert_views_match(&world, &web, &mut mcp);

    // Regression (#57): with nothing ahead of it, `set land` opens the
    // set's pull request and cross-links it, and doesn't merge it even
    // though CI is already green (it used to, and then failed to link it).
    let again = world.json_as(
        &api,
        &[
            "set",
            "new",
            "alias",
            "-i",
            "drop the user alias",
            "--repo",
            "api",
            "--repo",
            "web",
        ],
        &[("PONS_ACTOR", "agent:claude@claude-opus-5-5")],
    );
    let again_id = again["set"]["id"]
        .as_str()
        .or_else(|| again["id"].as_str())
        .unwrap()
        .to_owned();
    std::fs::write(set_lane(&again, "api").join("alias.rs"), "// gone\n").unwrap();
    std::fs::write(set_lane(&again, "web").join("alias.ts"), "// gone\n").unwrap();
    let outcome = world.json_as(&api, &["set", "land", &again_id], &gh_env);
    assert_eq!(outcome["landed"], true, "{outcome}");
    let web_member = outcome["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["repo_name"] == "web")
        .unwrap();
    assert_eq!(
        web_member["pr_url"], "https://github.com/o/r/pull/3",
        "{outcome}"
    );
    assert!(web_member["publish_error"].is_null(), "{outcome}");
    let calls = std::fs::read_to_string(world.at("gh/calls")).unwrap();
    assert!(!calls.contains("pr merge 3"), "not merged yet: {calls}");
    let body = std::fs::read_to_string(world.at("gh/pr-3.body")).unwrap();
    assert!(body.contains("api (lane alias)"), "cross-linked: {body}");
    let published = world.json_as(&web, &["publish"], &gh_env);
    assert_eq!(published["merged"], 1, "{published}");

    // 9. Remote access: device tokens with per-repo roles.
    let token = |name: &str| -> String {
        world.json(
            &api,
            &[
                "remote", "token", "create", "--name", name, "--scope", "write",
            ],
        )["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let phone = token("phone");
    let laptop = token("laptop");
    let api_root = api.to_str().unwrap();
    world.ok(
        &api,
        &[
            "remote",
            "user",
            "set",
            "phone",
            "--role",
            "contributor",
            "--repo",
            api_root,
        ],
        &[],
    );
    world.ok(
        &api,
        &[
            "remote",
            "user",
            "set",
            "laptop",
            "--role",
            "maintainer",
            "--repo",
            api_root,
        ],
        &[],
    );
    world.ok(
        &api,
        &["remote", "user", "set", "*", "--role", "viewer"],
        &[],
    );

    // The contributor makes a lane and writes in it, but can't land.
    let (status, lane) = world.remote_rpc(
        &phone,
        &api,
        "lane_new",
        json!({ "name": "remote-fix", "intent": "fix from the phone", "actor": "human:x", "thread": null }),
    );
    assert_eq!(status, 200, "{lane}");
    assert_eq!(
        lane["result"]["provenance"]["actor"],
        json!({ "kind": "human", "name": "phone", "model": null }),
        "recorded as the principal: {lane}"
    );
    let remote_dir = PathBuf::from(lane["result"]["path"].as_str().unwrap());
    std::fs::write(remote_dir.join("remote.txt"), "from the phone\n").unwrap();
    let (status, body) = world.remote_rpc(&phone, &api, "land", json!({ "lane": "remote-fix" }));
    assert_eq!(status, 403, "{body}");
    let (status, body) = world.http(
        "POST",
        "/v1/op/land_tested",
        Some(&phone),
        Some(&json!({ "repo": api, "lane": "remote-fix" })),
    );
    assert_eq!(status, 403, "{body}");
    // In web the phone is only a viewer.
    let (status, body) = world.remote_rpc(
        &phone,
        &web,
        "lane_new",
        json!({ "name": "nope", "intent": "x", "actor": "human:x", "thread": null }),
    );
    assert_eq!(status, 403, "{body}");

    // The maintainer lands it, checks and all.
    let (status, body) = world.http(
        "POST",
        "/v1/op/land_tested",
        Some(&laptop),
        Some(&json!({ "repo": api, "lane": "remote-fix" })),
    );
    assert_eq!(status, 200, "{body}");
    assert!(body["error"].is_null(), "{body}");
    let log = world.json(&api, &["log"]);
    assert_eq!(log[0]["lane"], "remote-fix", "{log}");
    assert_eq!(
        git(&api_origin, &["rev-parse", "main"]),
        log[0]["commit_id"].as_str().unwrap()
    );
}
