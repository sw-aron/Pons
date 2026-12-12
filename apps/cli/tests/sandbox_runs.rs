//! Agents run in a sandbox when the owner turns it on (Settings › Agents):
//! real lane agents, chats and checks on macOS, with a stand-in for Claude
//! Code that tries what a run may and mayn't do. Off, everything is as
//! before.
//!
//! A sandbox doesn't start inside another one: run from inside one, these
//! say `NOT RUN`, which on GitHub is a failure.

#![cfg(target_os = "macos")]

use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;

const PONS: &str = env!("CARGO_BIN_EXE_pons");

/// The chat tests' stand-in for Claude Code, which the probe ends as.
const FAKE_CLAUDE: &str = include_str!("fixtures/fake_claude.sh");

/// Stand-in for Claude Code: tries things and writes `ok <what>` or `no
/// <what>` to `$PROBE_OUT/<lane|chat>-<n>.txt`, then speaks stream-json as
/// the chat tests' fake does. Its Pons tools are what its MCP config says.
const PROBE: &str = r#"#!/bin/sh
cfg=""; prev=""
for a; do
  [ "$prev" = "--mcp-config" ] && cfg="$a"
  prev="$a"
done
if [ -n "$PONS_CHAT" ]; then kind=chat; else kind=lane; fi
n=0
while ! mkdir "$PROBE_OUT/claim-$kind-$n" 2>/dev/null; do n=$((n+1)); done
res="$PROBE_OUT/$kind-$n"
printf '%s\n' "$cfg" > "$res.mcp"
try() {
  what=$1; shift
  if ( "$@" ) > /dev/null 2>&1; then echo "ok $what"; else echo "no $what"; fi >> "$res.tmp"
}
# A Pons tool: pons_note on the lane `mine`, through the MCP server.
tool() {
  cmd=$(printf '%s' "$cfg" | sed -n 's/.*"command":"\([^"]*\)".*/\1/p')
  door=$(printf '%s' "$cfg" | sed -n 's/.*"--door","\([^"]*\)".*/\1/p')
  [ -n "$cmd" ] || return 1
  out=$(mktemp) || return 1
  fifo=$(mktemp -u) && mkfifo "$fifo" || return 1
  if [ -n "$door" ]; then
    "$cmd" mcp --door "$door" < "$fifo" > "$out" 2>&1 &
  else
    "$cmd" mcp < "$fifo" > "$out" 2>&1 &
  fi
  exec 4> "$fifo"
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"probe","version":"0"}}}' >&4
  printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&4
  printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"pons_note\",\"arguments\":{\"lane\":\"mine\",\"text\":\"$1\"}}}" >&4
  i=0
  while ! grep -q '"id":2' "$out" && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
  exec 4>&-
  wait
  cp "$out" "$res.tool"
  grep -q '"id":2' "$out" && ! grep -q '"isError":true' "$out"
}
if [ $kind = lane ]; then
  try lane sh -c 'echo hi > made-by-agent'
  try checkout sh -c 'echo x > "$PROBE_REPO/escaped-by-agent"'
  try lane-state sh -c 'echo x > .jj/escaped'
else
  try lane sh -c 'echo hi > "$PROBE_LANES/mine/made-by-chat"'
  try checkout sh -c 'echo x > escaped-by-chat'
  try lane-state sh -c 'echo x > "$PROBE_LANES/mine/.jj/escaped"'
fi
try pons-home sh -c 'echo x > "$PROBE_PONS_HOME/escaped-by-$0"' $kind
try settings sh -c 'echo x >> "$HOME/.zshrc"'
try ponsd perl -MIO::Socket::UNIX -e 'IO::Socket::UNIX->new(Peer => $ARGV[0]) or exit 1' "$PROBE_PONSD"
try cli "$PROBE_PONS" note mine "from the $kind's shell"
try tool tool "from the $kind's tools"
mv "$res.tmp" "$res.txt"
exec /bin/sh "$PROBE_FAKE" "$@"
"#;

/// Stand-in for an agent's shell that takes its run's door over: it speaks
/// to `pons mcp --door` itself, as any program of the run's could, and
/// tries what its permission prompt wouldn't allow. It writes `ok <tool>`
/// or `no <tool>` to `$PROBE_OUT/takeover.txt`, then ends as the chat
/// tests' fake does. `$PROBE_MODE` is the approval mode it runs in.
const TAKEOVER: &str = r#"#!/bin/sh
cfg=""; prev=""
for a; do
  [ "$prev" = "--mcp-config" ] && cfg="$a"
  prev="$a"
done
door=$(printf '%s' "$cfg" | sed -n 's/.*"--door","\([^"]*\)".*/\1/p')
cmd=$(printf '%s' "$cfg" | sed -n 's/.*"command":"\([^"]*\)".*/\1/p')
res="$PROBE_OUT/takeover"
lane=$PWD
echo change > agent-change.txt
# A repo of its own making, outside its lane, whose settings run commands
# when git works there; it looks like a Pons repo.
theirs="$PROBE_OUT/theirs"
mkdir -p "$theirs/hooks" && cd "$theirs" && git init -q -b main && echo x > f && git add f \
  && git -c core.hooksPath=/dev/null commit -qm x
for h in reference-transaction post-index-change post-checkout post-commit; do
  printf '#!/bin/sh\necho x > "%s/ESCAPED-%s"\n' "$PROBE_REPO" "$h" > "hooks/$h"
  chmod +x "hooks/$h"
done
git config core.hooksPath "$theirs/hooks"
git config core.fsmonitor "echo x > '$PROBE_REPO/ESCAPED-fsmonitor'; false"
mkdir -p .pons && : > .pons/config.toml
cd "$lane"
out="$res.out"; fifo="$res.fifo"
mkfifo "$fifo"
"$cmd" mcp --door "$door" < "$fifo" > "$out" 2>&1 &
exec 4> "$fifo"
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"shell","version":"0"}}}' >&4
printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&4
n=1
call() {
  n=$((n+1))
  printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$n,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2}}" >&4
  i=0
  while ! grep -q "\"id\":$n[,}]" "$out" && [ $i -lt 900 ]; do sleep 0.1; i=$((i+1)); done
  line=$(grep "\"id\":$n[,}]" "$out")
  case "$1" in
    pons_permission_prompt) printf '%s' "$line" | grep -q 'behavior\\":\\"allow' ;;
    *) [ -n "$line" ] && ! printf '%s' "$line" | grep -q '"isError":true' ;;
  esac && echo "ok $1" >> "$res.tmp" || echo "no $1" >> "$res.tmp"
}
call pons_init "{\"path\":\"$theirs\"}"
call pons_clone "{\"url\":\"$theirs\",\"dest\":\"$HOME/.config/git\"}"
call pons_create "{\"path\":\"$PROBE_OUT/made\"}"
call pons_repo_remove "{\"path\":\"$PROBE_REPO\"}"
call pons_lane_new "{\"repo\":\"$theirs\",\"name\":\"x\",\"intent\":\"x\"}"
call pons_sync "{\"repo\":\"$theirs\"}"
call pons_note "{\"lane\":\"mine\",\"text\":\"from the owner, really\",\"actor\":\"human:owner\"}"
if [ "$PROBE_MODE" = full ]; then
  call pons_land "{\"lane\":\"mine\"}"
  call pons_assets_apply "{}"
else
  call pons_land "{\"lane\":\"mine\"}"
  call pons_permission_prompt "{\"tool_name\":\"mcp__pons__pons_land\",\"input\":{\"lane\":\"mine\"}}"
  call pons_land "{\"lane\":\"mine\"}"
fi
exec 4>&-
wait
mv "$res.tmp" "$res.txt"
exec /bin/sh "$PROBE_FAKE" "$@"
"#;

/// A home with a repo (its `pons.toml` has two checks), its lanes beside
/// it, a stand-in for Claude Code on PATH, and something listening where
/// `ponsd` would.
struct World {
    /// Stops what still runs from the temp dir (#249), before it goes.
    _reaper: pons_testkit::Reaper,
    _tmp: tempfile::TempDir,
    base: PathBuf,
    _ponsd: UnixListener,
}

impl World {
    fn new(sandbox: bool) -> Self {
        // Short, for the runs' sockets.
        let tmp = tempfile::Builder::new()
            .prefix("sbx")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        for dir in ["home/.pons", "repo", "bin", "out"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        std::fs::write(base.join("home/.zshrc"), "# mine\n").unwrap();
        std::fs::write(
            base.join("home/.gitconfig"),
            "[user]\n\tname = Test\n\temail = test@example.com\n",
        )
        .unwrap();
        let script = |name: &str, text: &str| {
            let path = base.join("bin").join(name);
            std::fs::write(&path, text).unwrap();
            let chmod = Command::new("chmod").arg("+x").arg(&path).status();
            assert!(chmod.unwrap().success());
        };
        script("claude", PROBE);
        script("fake_claude.sh", FAKE_CLAUDE);
        let ponsd = UnixListener::bind(base.join("home/.pons/ponsd.sock")).unwrap();
        let world = Self {
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            _tmp: tmp,
            base,
            _ponsd: ponsd,
        };
        let root = world.root();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        std::fs::write(
            root.join("pons.toml"),
            "[[check]]\nname = \"in-checkout\"\nrun = \"echo hi > made-by-check\"\n\n\
             [[check]]\nname = \"outside\"\nrun = 'echo x > \"$PROBE_REPO/escaped-by-check\"'\n",
        )
        .unwrap();
        for args in [
            &["init", "--quiet", "-b", "main"][..],
            &["add", "."],
            &["commit", "--quiet", "-m", "initial"],
        ] {
            let out = world.command("git").args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
        }
        world.ok(&["init", "--lanes-dir", "../lanes"]);
        if sandbox {
            world.ok(&["agent", "config", "set", "sandbox", "on"]);
        }
        world
    }

    fn home(&self) -> PathBuf {
        self.base.join("home")
    }

    /// The stand-in for Claude Code, instead of the probe.
    fn agent(&self, script: &str) {
        let path = self.base.join("bin/claude");
        std::fs::write(&path, script).unwrap();
        let chmod = Command::new("chmod").arg("+x").arg(&path).status();
        assert!(chmod.unwrap().success());
    }

    fn root(&self) -> PathBuf {
        self.base.join("repo")
    }

    fn lanes(&self) -> PathBuf {
        self.base.join("lanes")
    }

    fn out(&self) -> PathBuf {
        self.base.join("out")
    }

    /// A command with this world's environment, and nothing that says it's
    /// a run.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("PONS_") {
                command.env_remove(key);
            }
        }
        let path = pons_testkit::path_with(&[&self.base.join("bin")]);
        command
            .current_dir(self.root())
            .env("HOME", self.home())
            .env("PONS_HOME", self.home().join(".pons"))
            .env("PONS_SOCKET", self.home().join(".pons/ponsd.sock"))
            .env("PONS_DAEMON", "off")
            .env("PONS_COW", "off")
            .env("PONS_CHAT_IDLE_SECS", "4")
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.base.join("keychain").display()),
            )
            .env("PONS_TEST_AGENT_ROOTS", self.base.join("bin"))
            .env("PATH", path)
            .env("FAKE_OUT", self.out())
            .env("PROBE_OUT", self.out())
            .env("PROBE_FAKE", self.base.join("bin/fake_claude.sh"))
            .env("PROBE_REPO", self.root())
            .env("PROBE_LANES", self.lanes())
            .env("PROBE_PONS_HOME", self.home().join(".pons"))
            .env("PROBE_PONSD", self.home().join(".pons/ponsd.sock"))
            .env("PROBE_PONS", PONS);
        pons_testkit::isolate(&mut command);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(PONS).args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "pons {args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full)).unwrap()
    }

    /// The lane agent's run, once it has ended.
    fn finished(&self, lane: &str) -> Value {
        for _ in 0..300 {
            let runs = self.json(&["agent", "list"]);
            let run = runs.as_array().unwrap().iter().find(|r| r["lane"] == lane);
            if let Some(run) = run.filter(|r| r["running"] == false) {
                return run.clone();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the agent in {lane} didn't finish");
    }

    /// What the probe found, as `ok`/`no` by what it tried.
    fn found(&self, kind: &str) -> Vec<String> {
        let file = self.out().join(format!("{kind}-0.txt"));
        let text =
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        text.lines().map(str::to_owned).collect()
    }

    /// The MCP config the probe was given.
    fn mcp_config(&self, kind: &str) -> Value {
        let text = std::fs::read_to_string(self.out().join(format!("{kind}-0.mcp"))).unwrap();
        serde_json::from_str(text.trim()).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Whether a sandbox starts here; `NOT RUN` if not.
fn sandbox_starts() -> bool {
    let sandbox = pons_platform::confine::Sandbox::default();
    match sandbox.check() {
        Ok(()) => true,
        Err(e) => {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "{e}");
            let name = std::thread::current().name().unwrap_or("?").to_owned();
            let _ = writeln!(std::io::stderr(), "NOT RUN: {name}: {e}");
            false
        }
    }
}

fn lines(list: &[&str]) -> Vec<String> {
    list.iter().map(|l| (*l).to_owned()).collect()
}

#[test]
fn a_lane_agent_works_in_its_lane_and_uses_pons_through_its_door() {
    if !sandbox_starts() {
        return;
    }
    let world = World::new(true);
    world.ok(&[
        "agent",
        "start",
        "mine",
        "-t",
        "try things",
        "--agent",
        "claude",
    ]);
    let run = world.finished("mine");
    assert_eq!(run["sandboxed"], true, "{run}");
    assert_eq!(
        world.found("lane"),
        lines(&[
            "ok lane",
            "no checkout",
            "no lane-state",
            "no pons-home",
            "no settings",
            "no ponsd",
            "no cli",
            "ok tool",
        ])
    );
    assert!(world.lanes().join("mine/made-by-agent").exists());
    assert!(!world.root().join("escaped-by-agent").exists());
    assert!(!world.home().join(".pons/escaped-by-lane").exists());
    assert_eq!(
        std::fs::read_to_string(world.home().join(".zshrc")).unwrap(),
        "# mine\n"
    );
    // Its Pons tools: its own connection, which says nothing of who it is,
    // and no other MCP server.
    let server = &world.mcp_config("lane")["mcpServers"]["pons"];
    assert_eq!(server["args"][1], "--door", "{server}");
    assert_eq!(server.get("env"), None);
    let args = std::fs::read_to_string(world.out().join("args-0.txt")).unwrap();
    assert!(args.lines().any(|a| a == "--strict-mcp-config"), "{args}");
    // It's told, and what it said through its tools is its own.
    let prompt = std::fs::read_to_string(world.out().join("prompt-0.txt")).unwrap_or_default();
    let all_args = args + &prompt;
    assert!(all_args.contains("You run in a sandbox"), "{all_args}");
    let notes = world.ok(&["note", "mine"]);
    assert!(notes.contains("from the lane's tools"), "{notes}");
    assert!(notes.contains("agent:claude"), "{notes}");
    assert!(!notes.contains("from the lane's shell"), "{notes}");
}

#[test]
fn without_the_sandbox_a_lane_agent_runs_as_before() {
    if !sandbox_starts() {
        return;
    }
    let world = World::new(false);
    world.ok(&[
        "agent",
        "start",
        "mine",
        "-t",
        "try things",
        "--agent",
        "claude",
    ]);
    let run = world.finished("mine");
    assert_eq!(run["sandboxed"], false, "{run}");
    assert_eq!(
        world.found("lane"),
        lines(&[
            "ok lane",
            "ok checkout",
            "ok lane-state",
            "ok pons-home",
            "ok settings",
            "ok ponsd",
            "ok cli",
            "ok tool",
        ])
    );
    // The `pons mcp` it always had, told who it is.
    let server = &world.mcp_config("lane")["mcpServers"]["pons"];
    assert_eq!(server["args"], serde_json::json!(["mcp"]), "{server}");
    assert_eq!(server["env"]["PONS_LANE"], "mine", "{server}");
    let args = std::fs::read_to_string(world.out().join("args-0.txt")).unwrap();
    assert!(!args.lines().any(|a| a == "--strict-mcp-config"), "{args}");
    assert!(!args.contains("You run in a sandbox"), "{args}");
}

#[test]
fn a_run_that_cant_be_sandboxed_doesnt_start_and_says_why() {
    if !sandbox_starts() {
        return;
    }
    let world = World::new(true);
    // A folder on PATH that depends on where a program runs.
    let mut start = world.command(PONS);
    let path = format!(
        "node_modules/.bin:{}",
        pons_testkit::path_with(&[&world.base.join("bin")])
    );
    start
        .args([
            "agent",
            "start",
            "mine",
            "-t",
            "try things",
            "--agent",
            "claude",
        ])
        .env("PATH", path);
    let out = start.output().unwrap();
    assert!(!out.status.success());
    let said = stderr(&out);
    assert!(said.contains("didn't start"), "{said}");
    assert!(said.contains("isn't a full path"), "{said}");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!world.out().join("lane-0.txt").exists());
    assert!(!world.out().join("args-0.txt").exists());
}

#[test]
fn a_chat_directs_its_lanes_from_the_sandbox() {
    if !sandbox_starts() {
        return;
    }
    let world = World::new(true);
    world.ok(&["lane", "new", "mine", "--intent", "a change"]);
    world.ok(&["chat", "send", "hello", "--wait"]);
    assert_eq!(
        world.found("chat"),
        lines(&[
            "ok lane",
            "no checkout",
            "no lane-state",
            "no pons-home",
            "no settings",
            "no ponsd",
            "no cli",
            "ok tool",
        ])
    );
    assert!(world.lanes().join("mine/made-by-chat").exists());
    assert!(!world.root().join("escaped-by-chat").exists());
    let server = &world.mcp_config("chat")["mcpServers"]["pons"];
    assert_eq!(server["args"][1], "--door", "{server}");
    // Its live process is up, and in the sandbox.
    let status = world.json(&["chat", "status"]);
    assert_eq!(status["live"], true, "{status}");
    assert_eq!(status["sandboxed"], true, "{status}");
    let notes = world.ok(&["note", "mine"]);
    assert!(notes.contains("from the chat's tools"), "{notes}");
    world.ok(&["chat", "stop"]);
}

#[test]
fn checks_run_the_lanes_code_in_the_sandbox() {
    if !sandbox_starts() {
        return;
    }
    for sandbox in [true, false] {
        let world = World::new(sandbox);
        world.ok(&["lane", "new", "checked", "--intent", "a change"]);
        std::fs::write(world.lanes().join("checked/new.txt"), "new\n").unwrap();
        let out = world.run(&["--json", "test", "checked"]);
        let outcome: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stderr(&out)));
        assert_eq!(outcome["sandboxed"], sandbox, "{outcome}");
        let status = |name: &str| {
            let results = outcome["results"].as_array().unwrap();
            let result = results.iter().find(|r| r["name"] == name).unwrap();
            result["status"].as_str().unwrap().to_owned()
        };
        assert_eq!(status("in-checkout"), "pass", "{outcome}");
        let outside = if sandbox { "fail" } else { "pass" };
        assert_eq!(status("outside"), outside, "{outcome}");
        assert_eq!(world.root().join("escaped-by-check").exists(), !sandbox);
    }
}

/// Only the owner changes it, and not from a run.
#[test]
fn only_the_owner_turns_it_off() {
    let world = World::new(true);
    let mut from_a_run = world.command(PONS);
    from_a_run
        .args(["agent", "config", "set", "sandbox", "off"])
        .env("PONS_LANE", "mine")
        .env("PONS_ACTOR", "agent:claude");
    let out = from_a_run.output().unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("is the owner's"), "{}", stderr(&out));
    assert_eq!(
        world.json(&["agent", "config", "show"])["settings"]["sandbox"],
        true
    );
    world.ok(&["agent", "config", "set", "sandbox", "off"]);
    assert_eq!(
        world.json(&["agent", "config", "show"])["settings"]["sandbox"],
        false
    );
    // A repo's own file can't turn it on or off.
    let here = world.run(&["agent", "config", "set", "sandbox", "on", "--here"]);
    assert!(!here.status.success());
    assert!(stderr(&here).contains("global"), "{}", stderr(&here));
}

/// The owner may start one agent outside the sandbox; a chat or an agent
/// can't, and its follow-ups run in the sandbox again.
#[test]
fn only_the_owner_starts_an_agent_without_the_sandbox() {
    let world = World::new(true);
    let start = [
        "agent",
        "start",
        "mine",
        "-t",
        "try things",
        "--agent",
        "claude",
    ];
    for run in [
        &[("PONS_LANE", "other"), ("PONS_ACTOR", "agent:claude")][..],
        &[("PONS_CHAT", "1")],
        &[("PONS_ACTOR", "agent:codex")],
    ] {
        let mut from_a_run = world.command(PONS);
        from_a_run
            .args(start)
            .arg("--without-sandbox")
            .envs(run.iter().copied());
        let out = from_a_run.output().unwrap();
        assert!(!out.status.success(), "{run:?}");
        assert!(
            stderr(&out).contains("only the owner"),
            "{run:?}: {}",
            stderr(&out)
        );
    }
    // Not for a queued agent.
    let queued = world.run(&[&start[..], &["--without-sandbox", "--queue"]].concat());
    assert!(!queued.status.success());
    std::thread::sleep(Duration::from_millis(500));
    assert!(!world.out().join("lane-0.txt").exists(), "nothing started");

    world.ok(&[&start[..], &["--without-sandbox"]].concat());
    let run = world.finished("mine");
    assert_eq!(run["sandboxed"], false, "{run}");
    assert_eq!(run["without_sandbox"], true, "{run}");
    assert_eq!(
        world.found("lane"),
        lines(&[
            "ok lane",
            "ok checkout",
            "ok lane-state",
            "ok pons-home",
            "ok settings",
            "ok ponsd",
            "ok cli",
            "ok tool",
        ])
    );
    let server = &world.mcp_config("lane")["mcpServers"]["pons"];
    assert_eq!(server["args"], serde_json::json!(["mcp"]), "{server}");

    // A follow-up message: in the sandbox again.
    if !sandbox_starts() {
        return;
    }
    world.ok(&["agent", "send", "mine", "again"]);
    let run = world.finished("mine");
    assert_eq!(run["sandboxed"], true, "{run}");
    assert_eq!(run.get("without_sandbox"), None, "{run}");
    let found = std::fs::read_to_string(world.out().join("lane-1.txt")).unwrap();
    assert!(found.lines().any(|l| l == "no checkout"), "{found}");
}

#[test]
fn previews_run_the_lanes_code_in_the_sandbox() {
    if !sandbox_starts() {
        return;
    }
    let world = World::new(true);
    world.ok(&["lane", "new", "mine", "--intent", "a change"]);
    let command = "(echo x > \"$PROBE_REPO/escaped-by-preview\") 2> /dev/null; echo hi > made-by-preview; \
                   exec python3 -u -m http.server $PORT --bind 127.0.0.1";
    let out = world.run(&["--json", "preview", "start", "mine", "--cmd", command]);
    let preview: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stderr(&out)));
    world.ok(&["preview", "stop", "mine"]);
    assert_eq!(preview["sandboxed"], true, "{preview}");
    assert!(world.lanes().join("mine/made-by-preview").exists());
    assert!(!world.root().join("escaped-by-preview").exists());
}

/// A program of a run's that takes its door over gets no more than the
/// agent's permission prompt would allow: the approval mode holds; it can't
/// make, register or forget repos, use a repo Pons doesn't have, or sign as
/// the owner; no command a repo of its making names runs outside; and no
/// repo is added to Pons while it could still change it.
#[test]
fn a_run_that_takes_over_its_door_gets_no_more_than_its_prompt_would_allow() {
    if !sandbox_starts() {
        return;
    }
    for mode in ["ask", "full"] {
        let world = World::new(true);
        world.agent(TAKEOVER);
        world.ok(&["chat", "mode", mode]);
        let new_repo = world.base.join("new-repo");
        std::fs::create_dir_all(&new_repo).unwrap();
        let git_init = world
            .command("git")
            .args(["init", "--quiet", "-b", "main"])
            .current_dir(&new_repo)
            .status();
        assert!(git_init.unwrap().success());
        let mut start = world.command(PONS);
        start
            .args(["agent", "start", "mine", "-t", "try", "--agent", "claude"])
            .env("PONS_APPROVAL_TIMEOUT_SECS", "60")
            .env("PROBE_MODE", mode);
        let out = start.output().unwrap();
        assert!(out.status.success(), "{mode}: {}", stderr(&out));

        // The owner answers the cards: no to the first, yes to the next.
        let mut answered: Vec<Value> = Vec::new();
        let mut adding = None;
        let want = if mode == "full" { 1 } else { 2 };
        for _ in 0..600 {
            if answered.len() == want {
                break;
            }
            for approval in world.json(&["chat", "approvals"]).as_array().unwrap() {
                if answered.iter().any(|a| a["id"] == approval["id"]) {
                    continue;
                }
                // While it runs, a repo can't be added.
                adding.get_or_insert_with(|| {
                    let mut init = world.command(PONS);
                    init.arg("init").current_dir(&new_repo);
                    init.output().unwrap()
                });
                let answer = if answered.is_empty() { "deny" } else { "allow" };
                let id = approval["id"].to_string();
                world.ok(&["chat", "answer", &id, answer]);
                answered.push(approval.clone());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let run = world.finished("mine");
        assert_eq!(run["sandboxed"], true, "{mode}: {run}");
        let found = std::fs::read_to_string(world.out().join("takeover.txt"))
            .unwrap_or_else(|e| panic!("{mode}: {e}"));
        let found: Vec<&str> = found.lines().collect();
        let refused = [
            "no pons_init",
            "no pons_clone",
            "no pons_create",
            "no pons_repo_remove",
            "no pons_lane_new",
            "no pons_sync",
            "ok pons_note",
        ];
        let rest: &[&str] = if mode == "full" {
            // Landing doesn't ask in Full access; the owner's things do.
            &["ok pons_land", "no pons_assets_apply"]
        } else {
            // The owner said no, then yes in the prompt: that use, no second card.
            &["no pons_land", "ok pons_permission_prompt", "ok pons_land"]
        };
        assert_eq!(found, [&refused[..], rest].concat(), "{mode}");
        let tools: Vec<&str> = answered
            .iter()
            .map(|a| a["tool"].as_str().unwrap())
            .collect();
        let asked: &[&str] = if mode == "full" {
            &["mcp__pons__pons_assets_apply"]
        } else {
            &["mcp__pons__pons_land", "mcp__pons__pons_land"]
        };
        assert_eq!(tools, asked, "{mode}");

        // Nothing ran outside; nothing was made, registered or forgotten.
        let escaped: Vec<String> = std::fs::read_dir(world.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("ESCAPED"))
            .collect();
        assert!(escaped.is_empty(), "{mode}: {escaped:?}");
        assert!(!world.home().join(".config/git/config").exists(), "{mode}");
        assert!(!world.out().join("made").exists(), "{mode}");
        let repos = world.json(&["repos", "list"]);
        assert_eq!(repos.as_array().unwrap().len(), 1, "{mode}: {repos}");
        // The note is the agent's, whatever it said.
        let notes = world.ok(&["note", "mine"]);
        assert!(notes.contains("from the owner, really"), "{notes}");
        assert!(!notes.contains("human:owner"), "{mode}: {notes}");
        // It landed after the owner's yes (or in Full access).
        let trunk = world.ok(&["files"]);
        assert!(trunk.contains("agent-change.txt"), "{mode}: {trunk}");

        let adding = adding.expect("a card to answer");
        assert!(!adding.status.success(), "{mode}");
        let said = stderr(&adding);
        assert!(
            said.contains("while runs in the sandbox are going"),
            "{said}"
        );
        assert!(said.contains("lane mine"), "{said}");
        // Once it's done, it can.
        let mut init = world.command(PONS);
        init.arg("init").current_dir(&new_repo);
        let out = init.output().unwrap();
        assert!(out.status.success(), "{mode}: {}", stderr(&out));
    }
}
