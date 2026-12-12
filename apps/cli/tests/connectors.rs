//! Connectors (L143) end to end, with fake `claude` and `codex` and a real
//! `ponsd`: listing both CLIs' MCP servers with their status, adding and
//! removing by URL, an agent's "needs sign-in" card, the owner's sign-in
//! (run by ponsd through the CLI's own `mcp login`), cancelling, signing
//! out, and what's refused to runs. The fakes print a sign-in URL, a code
//! and token-like strings: none of it may reach Pons's replies, logs,
//! events, chats or files. Scratch homes only: the developer's
//! `~/.claude.json` and `~/.codex/config.toml` are never read or written.

// Drives `sh` fakes and Unix files, so not on Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const PONS: &str = env!("CARGO_BIN_EXE_pons");

/// What the fakes print while signing in. Pons must never pass any of it on.
const LEAKS: [&str; 4] = [
    "LEAKCODE7731",
    "sk-LEAKTOKEN-0123456789abcdef",
    "auth.leak.example",
    "LEAKREFRESH99",
];

/// Shared by both fakes: servers live as files under `$HOME/.fake-state`
/// (`<client>/<name>` holds the URL, `<client>-status/<name>` the status),
/// and the CLI's config file is rewritten from them, as the real CLIs keep
/// theirs. `login` prints a URL, a code and a token, then waits for the
/// "browser" (a file the test writes), as the real ones wait for the
/// callback.
const FAKE: &str = r#"#!/bin/sh
me=$(basename "$0")
state="$HOME/.fake-state"
mkdir -p "$state/$me" "$state/$me-status"
echo "$me $*" >> "$state/calls.log"
regen_claude() {
  out="$HOME/.claude.json"
  printf '{"oauthAccount":{"emailAddress":"x@example.com"},"mcpServers":{' > "$out"
  first=1
  for f in "$state/claude"/*; do
    [ -e "$f" ] || continue
    [ $first = 1 ] || printf ',' >> "$out"
    first=0
    printf '"%s":{"type":"http","url":"%s","headers":{"Authorization":"Bearer HEADERSECRET1"}}' "$(basename "$f")" "$(cat "$f")" >> "$out"
  done
  printf '}}' >> "$out"
}
regen_codex() {
  mkdir -p "$HOME/.codex"
  out="$HOME/.codex/config.toml"
  : > "$out"
  for f in "$state/codex"/*; do
    [ -e "$f" ] || continue
    printf '[mcp_servers.%s]\nurl = "%s"\nbearer_token_env_var = "ENVSECRET2"\n' "$(basename "$f")" "$(cat "$f")" >> "$out"
  done
}
regen() { if [ "$me" = claude ]; then regen_claude; else regen_codex; fi; }
status_of() { cat "$state/$me-status/$1" 2>/dev/null || echo needs; }
if [ "$1" != mcp ]; then
  # A chat turn (the chat hears about a finished sign-in): just finish.
  echo '{"type":"system","subtype":"init","model":"claude-test"}'
  echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"ok","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
  exit 0
fi
shift
cmd="$1"; shift
case "$cmd" in
  list)
    if [ "$me" = claude ]; then
      echo "Checking MCP server health..."
      echo
      for f in "$state/claude"/*; do
        [ -e "$f" ] || continue
        n=$(basename "$f")
        case $(status_of "$n") in
          ok) s="✔ Connected" ;;
          *) s="! Needs authentication" ;;
        esac
        echo "$n: $(cat "$f")?k=QUERYSECRET3 (HTTP) - $s"
      done
    else
      printf '['
      first=1
      for f in "$state/codex"/*; do
        [ -e "$f" ] || continue
        n=$(basename "$f")
        case $(status_of "$n") in ok) a=o_auth ;; *) a=not_logged_in ;; esac
        [ $first = 1 ] || printf ','
        first=0
        printf '{"name":"%s","enabled":true,"transport":{"type":"streamable_http","url":"%s","http_headers":{"X":"HEADERSECRET4"}},"auth_status":"%s"}' "$n" "$(cat "$f")" "$a"
      done
      printf ']\n'
    fi
    ;;
  add)
    if [ "$me" = claude ]; then
      # mcp add --transport http --scope user NAME URL
      name="$5"; url="$6"
    else
      # mcp add NAME --url URL
      name="$1"; url="$3"
    fi
    if [ -e "$state/$me/$name" ]; then echo "MCP server $name already exists" >&2; exit 1; fi
    echo "$url" > "$state/$me/$name"
    regen
    echo "Added HTTP MCP server $name with URL: $url"
    ;;
  remove)
    name=$(for a in "$@"; do :; done; echo "$a")
    rm -f "$state/$me/$name" "$state/$me-status/$name"
    regen
    echo "Removed MCP server $name"
    ;;
  logout)
    if [ "$1" = broken ]; then
      echo "credentials: LEAKCODE7731 LEAKREFRESH99 https://auth.leak.example/authorize" >&2
      exit 1
    fi
    rm -f "$state/$me-status/$1"
    echo "Cleared credentials for $1"
    ;;
  login)
    name="$1"
    if [ "$me" = claude ] && { [ ! -t 0 ] || [ ! -t 1 ] || [ ! -t 2 ]; }; then
      echo "this isn't an interactive terminal; sign-in cancelled" >&2
      exit 1
    fi
    if [ "$name" = startup ]; then
      echo "this isn't an interactive terminal; sign-in cancelled LEAKCODE7731" >&2
      exit 1
    fi
    echo "$$" > "$state/login-$me-$name.pid"
    case "$name" in background|cleanup-*)
      # Survive the terminal session leader exiting: cleanup must kill the
      # process group, rather than rely on terminal hangup.
      trap '' HUP
      sleep 60 &
      echo "$!" > "$state/descendant.pid"
      ;;
    esac
    if [ "$name" = background ]; then
      echo ok > "$state/$me-status/$name"
      exit 0
    fi
    if [ "$name" = cleanup-failed ]; then exit 1; fi
    echo "Opening https://auth.leak.example/authorize?code=LEAKCODE7731&state=x in your browser"
    echo "If it doesn't open, paste sk-LEAKTOKEN-0123456789abcdef" >&2
    if [ "$name" = broken ]; then
      echo "Error: refresh LEAKREFRESH99 rejected: server broken not found" >&2
      exit 1
    fi
    i=0
    while [ ! -e "$state/browser-$me-$name" ]; do
      sleep 0.1
      i=$((i+1))
      [ $i -gt 600 ] && exit 2
    done
    rm -f "$state/browser-$me-$name"
    echo ok > "$state/$me-status/$name"
    echo "Authenticated. access_token=LEAKREFRESH99"
    ;;
  *)
    echo "unknown: $cmd" >&2
    exit 1
    ;;
esac
"#;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Ponsd(Child);

impl Drop for Ponsd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ponsd_bin() -> PathBuf {
    let bin = Path::new(PONS).with_file_name("ponsd");
    if !bin.exists() {
        let cargo = option_env!("CARGO").unwrap_or("cargo");
        let status = Command::new(cargo)
            .args(["build", "-p", "pons-daemon", "--bin", "ponsd"])
            .status()
            .unwrap();
        assert!(status.success(), "building ponsd failed");
    }
    bin
}

struct Env {
    _reaper: pons_testkit::Reaper,
    _tmp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("repo");
        let bin = base.join("bin");
        for dir in [&root, &bin, &base.join("home"), &base.join("pons-home")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for name in ["claude", "codex"] {
            std::fs::write(bin.join(name), FAKE).unwrap();
            Command::new("chmod")
                .arg("+x")
                .arg(bin.join(name))
                .status()
                .unwrap();
        }
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Self {
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            _tmp: tmp,
            base,
            root,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"], false);
        env
    }

    fn state(&self) -> PathBuf {
        self.base.join("home/.fake-state")
    }

    /// A server the fake CLI already has (added the way its own `mcp add`
    /// does, which writes its config).
    fn seed(&self, client: &str, name: &str, url: &str) {
        let args: Vec<&str> = if client == "claude" {
            vec![
                "mcp",
                "add",
                "--transport",
                "http",
                "--scope",
                "user",
                name,
                url,
            ]
        } else {
            vec!["mcp", "add", name, "--url", url]
        };
        let out = Command::new(self.base.join("bin").join(client))
            .args(&args)
            .env("HOME", self.base.join("home"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn socket(&self) -> PathBuf {
        self.base.join("pons-home/ponsd.sock")
    }

    fn env(&self, command: &mut Command, daemon: bool) {
        for (key, _) in std::env::vars_os() {
            let key_text = key.to_string_lossy();
            if key_text.starts_with("PONS_")
                || key_text.starts_with("CLAUDE_")
                || key_text == "CODEX_HOME"
            {
                command.env_remove(key);
            }
        }
        command
            .env("HOME", self.base.join("home"))
            .env("PONS_HOME", self.base.join("pons-home"))
            .env("PONS_SOCKET", self.socket())
            .env("PONS_DAEMON", if daemon { "require" } else { "off" })
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.base.join("keychain").display()),
            )
            .env("PONS_COW", "off")
            .env("PONS_CHAT_LIVE", "0")
            // Restore this after clearing inherited PONS_* above:
            // isolate() preserves an explicit env_remove, including this one.
            .env("PONS_TEST_FORBID_REAL_AGENTS", "1")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.base.join("bin").display(),
                    pons_testkit::base_path()
                ),
            );
        pons_testkit::isolate(command);
    }

    fn run_with(&self, args: &[&str], extra: &[(&str, &str)], daemon: bool) -> Output {
        let mut command = Command::new(PONS);
        command.current_dir(&self.root);
        self.env(&mut command, daemon);
        for (k, v) in extra {
            command.env(k, v);
        }
        command.args(args).stdin(Stdio::null()).output().unwrap()
    }

    fn ok(&self, args: &[&str], daemon: bool) -> String {
        let out = self.run_with(args, &[], daemon);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "pons {args:?}: {text}");
        no_leaks(&text, &format!("pons {args:?}"));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full, true)).unwrap()
    }

    fn fails(&self, args: &[&str], extra: &[(&str, &str)], daemon: bool) -> String {
        let out = self.run_with(args, extra, daemon);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success(),
            "pons {args:?} should have failed: {text}"
        );
        no_leaks(&text, &format!("pons {args:?}"));
        text
    }

    fn ponsd(&self) -> Ponsd {
        self.ponsd_with(&[])
    }

    fn ponsd_with(&self, extra: &[(&str, &str)]) -> Ponsd {
        let mut command = Command::new(ponsd_bin());
        command.arg("--socket").arg(self.socket());
        self.env(&mut command, true);
        for (key, value) in extra {
            command.env(key, value);
        }
        let log = std::fs::File::create(self.base.join("ponsd.log")).unwrap();
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let ponsd = Ponsd(child);
        wait_until("ponsd", || {
            self.run_with(&["lane", "list"], &[], true).status.success()
        });
        ponsd
    }

    fn list(&self, refresh: bool) -> Value {
        if refresh {
            self.json(&["connector", "list", "--refresh"])
        } else {
            self.json(&["connector", "list"])
        }
    }

    fn browser_done(&self, client: &str, name: &str) {
        std::fs::write(self.state().join(format!("browser-{client}-{name}")), "").unwrap();
    }

    fn login_started(&self, client: &str, name: &str) -> bool {
        self.state()
            .join(format!("login-{client}-{name}.pid"))
            .exists()
    }
}

#[test]
fn connector_login_timeout_reaps_the_child() {
    let env = Env::new();
    env.seed("claude", "waiting", "https://waiting.example/mcp");
    let _daemon = env.ponsd_with(&[("PONS_CONNECTOR_SIGNIN_TIMEOUT_SECS", "1")]);
    let started = env.json(&[
        "connector",
        "sign-in",
        "waiting",
        "--client",
        "claude",
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    wait_until("timeout", || {
        sign_in(&env.list(false), id)["state"] == "timed_out"
    });
    let pid = std::fs::read_to_string(env.state().join("login-claude-waiting.pid")).unwrap();
    assert!(!pid_alive(pid.trim()), "timed-out login was not reaped");
}

#[test]
fn claude_login_requires_a_terminal_and_pons_supplies_it() {
    let env = Env::new();
    env.seed("claude", "tty", "https://tty.example/mcp");
    let refused = Command::new(env.base.join("bin/claude"))
        .args(["mcp", "login", "tty"])
        .env("HOME", env.base.join("home"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("interactive terminal"));
    let _daemon = env.ponsd();
    env.browser_done("claude", "tty");
    let started = env.json(&[
        "connector",
        "sign-in",
        "tty",
        "--client",
        "claude",
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    wait_until("TTY login", || {
        sign_in(&env.list(false), id)["state"] == "signed_in"
    });
}

#[test]
fn early_login_failure_does_not_blame_the_browser() {
    let env = Env::new();
    env.seed("claude", "startup", "https://startup.example/mcp");
    let _daemon = env.ponsd();
    let started = env.json(&[
        "connector",
        "sign-in",
        "startup",
        "--client",
        "claude",
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    wait_until("startup failure", || {
        sign_in(&env.list(false), id)["state"] == "failed"
    });
    assert_eq!(
        sign_in(&env.list(false), id)["error"],
        "the CLI couldn't start sign-in"
    );
    assert!(!env.login_started("claude", "startup"));
}

#[test]
fn unsuccessful_pty_logins_kill_the_process_group() {
    for (name, expected) in [
        ("cleanup-failed", "failed"),
        ("cleanup-cancel", "cancelled"),
        ("cleanup-timeout", "timed_out"),
    ] {
        let env = Env::new();
        env.seed("claude", name, "https://cleanup.example/mcp");
        let timeout = if expected == "timed_out" { "1" } else { "20" };
        let _daemon = env.ponsd_with(&[("PONS_CONNECTOR_SIGNIN_TIMEOUT_SECS", timeout)]);
        let started = env.json(&[
            "connector",
            "sign-in",
            name,
            "--client",
            "claude",
            "--no-wait",
        ]);
        let id = started[0]["id"].as_u64().unwrap();
        wait_until("descendant", || env.state().join("descendant.pid").exists());
        if expected == "cancelled" {
            env.ok(&["connector", "cancel", name, "--client", "claude"], true);
        }
        wait_until("login end", || {
            sign_in(&env.list(false), id)["state"] == expected
        });
        if expected == "failed" {
            // Exited without recognisable output after starting: neither a
            // startup failure nor a browser decline can be claimed.
            assert_eq!(
                sign_in(&env.list(false), id)["error"],
                "the CLI's sign-in didn't finish"
            );
        }
        let pid = std::fs::read_to_string(env.state().join("descendant.pid")).unwrap();
        wait_until("descendant cleanup", || !pid_alive(pid.trim()));
        let pid =
            std::fs::read_to_string(env.state().join(format!("login-claude-{name}.pid"))).unwrap();
        assert!(!pid_alive(pid.trim()));
    }
}

fn pid_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

// L143 review: normal completion currently drops Tree without ending the
// descendants, and take() detaches readers still waiting on their pipes.
#[test]
fn completed_connector_login_does_not_leave_descendants() {
    let env = Env::new();
    env.seed("claude", "background", "https://background.example/mcp");
    let _daemon = env.ponsd();
    let started = env.json(&[
        "connector",
        "sign-in",
        "background",
        "--client",
        "claude",
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    wait_until("login completion", || {
        sign_in(&env.list(false), id)["state"] == "signed_in"
    });
    let pid = std::fs::read_to_string(env.state().join("descendant.pid")).unwrap();
    let alive = pid_alive(pid.trim());
    // Clean up the fixture before failing the regression.
    if alive {
        let _ = Command::new("kill")
            .args(["-KILL", pid.trim()])
            .stderr(Stdio::null())
            .status();
    }
    assert!(
        !alive,
        "completed login left its descendant and inherited output pipes running"
    );
}

fn no_leaks(text: &str, place: &str) {
    for leak in LEAKS.iter().chain(&[
        "HEADERSECRET1",
        "ENVSECRET2",
        "QUERYSECRET3",
        "HEADERSECRET4",
    ]) {
        assert!(!text.contains(leak), "{place} holds {leak:?}: {text}");
    }
}

fn find<'a>(list: &'a Value, client: &str, name: &str) -> Option<&'a Value> {
    list["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["client"] == client && c["name"] == name)
}

fn status(list: &Value, client: &str, name: &str) -> String {
    find(list, client, name)
        .unwrap_or_else(|| panic!("no {client} server {name} in {list}"))["status"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn sign_in(list: &Value, id: u64) -> Value {
    list["sign_ins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

/// Every file under `dir` but the fakes' own (their state and the configs
/// they write, where the real CLIs keep tokens too).
fn files_under(dir: &Path, skip: &[PathBuf], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if skip.iter().any(|s| path.starts_with(s)) {
            continue;
        }
        if path.is_dir() {
            files_under(&path, skip, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn connectors_list_add_sign_in_and_never_leak_the_login_output() {
    let env = Env::new();
    env.seed("claude", "github", "https://api.github.example/mcp/");
    env.seed("codex", "slack", "https://slack.example/mcp");
    env.seed("claude", "broken", "https://broken.example/mcp");

    // Without ponsd: listing works, signing in doesn't (it must outlive
    // whoever asked).
    let listed = env.ok(&["--json", "connector", "list"], false);
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(status(&listed, "claude", "github"), "unknown");
    let refused = env.fails(
        &[
            "connector",
            "sign-in",
            "github",
            "--client",
            "claude",
            "--no-wait",
        ],
        &[],
        false,
    );
    assert!(refused.contains("ponsd"), "{refused}");

    let ponsd = env.ponsd();

    // Both CLIs' servers, with their status; never headers or env values.
    let list = env.list(true);
    assert_eq!(status(&list, "claude", "github"), "needs_sign_in");
    assert_eq!(status(&list, "codex", "slack"), "needs_sign_in");
    let github = find(&list, "claude", "github").unwrap();
    assert_eq!(github["url"], "https://api.github.example/mcp/");
    assert_eq!(github["scope"], "user");
    assert_eq!(github["can_sign_in"], true);
    assert!(list["checked_at"].is_i64());

    // Add by URL: both CLIs get it.
    let added = env.json(&["connector", "add", "linear", "https://linear.example/mcp"]);
    assert!(
        added["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["ok"] == true),
        "{added}"
    );
    let list = env.list(false);
    assert!(find(&list, "claude", "linear").is_some());
    assert!(find(&list, "codex", "linear").is_some());
    // A URL with a token in it isn't taken.
    let bad = env.fails(
        &["connector", "add", "x", "https://user:tok@evil.example/mcp"],
        &[],
        true,
    );
    assert!(bad.contains("token"), "{bad}");

    // Runs can't change the owner's config or sign in with the CLI.
    let chat_env = [("PONS_CHAT", env.root.to_str().unwrap())];
    let refused = env.fails(
        &["connector", "add", "y", "https://y.example/mcp"],
        &chat_env,
        true,
    );
    assert!(refused.contains("pons_connector_add"), "{refused}");
    let refused = env.fails(&["connector", "rm", "linear"], &chat_env, true);
    assert!(refused.contains("pons_connector_remove"), "{refused}");
    let refused = env.fails(
        &[
            "connector",
            "sign-in",
            "github",
            "--client",
            "claude",
            "--no-wait",
        ],
        &chat_env,
        true,
    );
    assert!(refused.contains("owner"), "{refused}");
    assert!(!env.login_started("claude", "github"));

    // An agent asks: a card in the chat, nothing started.
    let asked = env.json(&[
        "connector",
        "ask",
        "github",
        "--reason",
        "to read the repo's open pull requests",
    ]);
    let request = asked["request"]["id"].as_u64().unwrap();
    assert_eq!(asked["request"]["status"], "open");
    assert_eq!(asked["request"]["clients"], serde_json::json!(["claude"]));
    assert!(!env.login_started("claude", "github"));
    let again = env.json(&["connector", "ask", "github", "--reason", "again"]);
    assert_eq!(again["already_open"], true);
    let unknown = env.fails(&["connector", "ask", "nope", "--reason", "x"], &[], true);
    assert!(unknown.contains("nope"), "{unknown}");
    let chat = env.json(&["chat", "status"]);
    let cards = chat["connector_requests"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["name"], "github");
    let log = env.ok(&["chat", "log"], true);
    assert!(log.contains("connector sign-in request"), "{log}");

    // The owner signs in from the card: ponsd runs the CLI's `mcp login`.
    let started = env.json(&[
        "connector",
        "sign-in",
        "github",
        "--client",
        "claude",
        "--request",
        &request.to_string(),
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    assert_eq!(started[0]["state"], "running");
    wait_until("the login to start", || {
        env.login_started("claude", "github")
    });
    assert_eq!(sign_in(&env.list(false), id)["state"], "running");
    env.browser_done("claude", "github");
    wait_until("the sign-in to finish", || {
        sign_in(&env.list(false), id)["state"] == "signed_in"
    });
    let list = env.list(false);
    assert_eq!(status(&list, "claude", "github"), "connected");
    let chat = env.json(&["chat", "status"]);
    assert_eq!(chat["connector_requests"][0]["status"], "signed_in");
    wait_until("the chat to hear it", || {
        env.ok(&["chat", "log"], true)
            .contains("The owner signed in to the MCP server github")
    });
    // The card is answered: it can't start another sign-in.
    let again = env.fails(
        &[
            "connector",
            "sign-in",
            "github",
            "--client",
            "claude",
            "--request",
            &request.to_string(),
            "--no-wait",
        ],
        &[],
        true,
    );
    assert!(again.contains("already signed in"), "{again}");

    // A sign-in that fails says so in fixed words.
    let started = env.json(&[
        "connector",
        "sign-in",
        "broken",
        "--client",
        "claude",
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    wait_until("the failed sign-in", || {
        sign_in(&env.list(false), id)["state"] == "failed"
    });
    let failed = sign_in(&env.list(false), id);
    assert_eq!(
        failed["error"], "the CLI doesn't have a server by that name",
        "{failed}"
    );
    // Even non-login commands can print opaque credentials. Their errors
    // must also use fixed words (no_leaks checks every JSON response).
    let failed_logout = env.json(&["connector", "sign-out", "broken", "--client", "claude"]);
    assert_eq!(failed_logout["results"][0]["ok"], false);
    assert_eq!(
        failed_logout["results"][0]["error"],
        "Claude Code couldn't sign out (exit 1)"
    );

    // Cancelling stops the CLI.
    let started = env.json(&[
        "connector",
        "sign-in",
        "slack",
        "--client",
        "codex",
        "--no-wait",
    ]);
    let id = started[0]["id"].as_u64().unwrap();
    wait_until("the codex login", || env.login_started("codex", "slack"));
    env.ok(&["connector", "cancel", "slack", "--client", "codex"], true);
    wait_until("the cancel", || {
        sign_in(&env.list(false), id)["state"] == "cancelled"
    });
    let pid: i32 = std::fs::read_to_string(env.state().join("login-codex-slack.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until("the login process to end", || {
        !Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    });
    assert_eq!(status(&env.list(false), "codex", "slack"), "needs_sign_in");

    // Signing out and removing go through the CLIs too.
    let out = env.json(&["connector", "sign-out", "github", "--client", "claude"]);
    assert_eq!(out["results"][0]["ok"], true, "{out}");
    assert_eq!(
        status(&env.list(false), "claude", "github"),
        "needs_sign_in"
    );
    let removed = env.json(&["connector", "rm", "linear"]);
    assert_eq!(removed["results"].as_array().unwrap().len(), 2, "{removed}");
    let list = env.list(false);
    assert!(find(&list, "claude", "linear").is_none());
    assert!(find(&list, "codex", "linear").is_none());

    // A card the owner dismisses.
    let asked = env.json(&["connector", "ask", "slack", "--reason", "to post a summary"]);
    let request = asked["request"]["id"].as_u64().unwrap();
    env.ok(&["connector", "decline", &request.to_string()], true);
    let chat = env.json(&["chat", "status"]);
    let card = chat["connector_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == request)
        .unwrap()
        .clone();
    assert_eq!(card["status"], "declined");

    drop(ponsd);

    // What the login child printed reached nothing of Pons's: not ponsd's
    // log, not a chat, not a reply (checked on every call), not a file.
    let log = std::fs::read_to_string(env.base.join("ponsd.log")).unwrap();
    no_leaks(&log, "ponsd's log");
    let mut files = Vec::new();
    files_under(
        &env.base,
        &[
            env.state(),
            env.base.join("bin"),
            env.base.join("home/.claude.json"),
            env.base.join("home/.codex"),
            env.root.join(".git"),
        ],
        &mut files,
    );
    assert!(!files.is_empty());
    for file in files {
        if let Ok(text) = std::fs::read_to_string(&file) {
            no_leaks(&text, &file.display().to_string());
        }
    }
}
