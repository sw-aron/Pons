//! A sandboxed run's own connection to Pons: `pons door` around a run, and
//! `pons mcp --door` in it.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read as _, Write};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PONS: &str = env!("CARGO_BIN_EXE_pons");
const ACTOR: &str = "agent:claude@door-test";

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait(child: &mut Child) -> ExitStatus {
    let mut status = None;
    wait_until("a process to end", || {
        status = child.try_wait().unwrap();
        status.is_some()
    });
    status.unwrap()
}

/// Where the programs this suite runs as agents are.
fn fakes() -> std::ffi::OsString {
    let dirs = [
        Path::new("/bin"),
        Path::new("/usr/bin"),
        Path::new(PONS).parent().unwrap(),
    ];
    std::env::join_paths(dirs).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A repo with the lane `mine`.
struct World {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    daemon: bool,
}

impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("repo");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(base.join("home")).unwrap();
        let world = Self {
            _tmp: tmp,
            base,
            root,
            daemon: false,
        };
        std::fs::write(world.root.join("README.md"), "# demo\n").unwrap();
        for args in [
            &["init", "--quiet", "-b", "main"][..],
            &["add", "."],
            &["commit", "--quiet", "-m", "initial"],
        ] {
            let mut git = pons_testkit::command("git");
            let out = git.args(args).current_dir(&world.root).output().unwrap();
            assert!(out.status.success(), "{}", stderr(&out));
        }
        world.pons(&["init", "--lanes-dir", "../lanes"]);
        world.pons(&["lane", "new", "mine", "--intent", "a change"]);
        world
    }

    fn ponsd_socket(&self) -> PathBuf {
        self.base.join("home/ponsd.sock")
    }

    fn door(&self) -> PathBuf {
        self.base.join("home/run/1.sock")
    }

    fn lane(&self) -> PathBuf {
        self.base.join("lanes/mine")
    }

    /// What every process here needs, with nothing that says whose it is.
    fn env(&self, command: &mut Command) {
        // Keep the forbid-real-agents guard: removing it reads as an explicit
        // opt-out to `isolate`, which then leaves it unset (the opt-out test
        // below removes it on purpose, after this).
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("PONS_") && key != pons_testkit::FORBID_ENV {
                command.env_remove(key);
            }
        }
        command
            .env("PONS_HOME", self.base.join("home"))
            .env("PONS_SOCKET", self.ponsd_socket())
            .env("PONS_DAEMON", if self.daemon { "require" } else { "off" })
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.base.join("keychain").display()),
            )
            .env("PONS_COW", "off")
            // The system's programs and the `pons` under test are this
            // suite's fakes: a run without its sandbox may only be one.
            .env("PONS_TEST_AGENT_ROOTS", fakes())
            .stdin(Stdio::null());
        pons_testkit::isolate(command);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(PONS);
        command.args(args).current_dir(&self.root);
        self.env(&mut command);
        command
    }

    fn pons(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        assert!(out.status.success(), "pons {args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    }

    /// `pons door` for an agent in the lane, around a run that follows.
    fn hold(&self) -> Command {
        let mut command = self.hold_by(Path::new(PONS));
        command.args(["--no-sandbox", "--"]);
        command
    }

    /// The same, with this `pons`, and for the sandbox to follow.
    fn hold_by(&self, pons: &Path) -> Command {
        let mut command = Command::new(pons);
        self.env(&mut command);
        command
            .args(["door", "--socket"])
            .arg(self.door())
            .args(["--var", &format!("PONS_ACTOR={ACTOR}")])
            .args(["--var", "PONS_LANE=mine"])
            .args(["--var", &format!("PONS_AGENT_REPO={}", self.root.display())])
            .current_dir(self.lane());
        command
    }

    /// A sandbox for an agent in the lane, if any starts here.
    #[cfg(target_os = "macos")]
    fn sandbox(&self) -> Option<pons_platform::confine::Sandbox> {
        let home = self.base.join("home");
        let sandbox = pons_platform::confine::Sandbox {
            read_only: vec![home.clone(), self.root.clone()],
            no_sockets: vec![home],
            sockets: vec![self.door()],
            ..Default::default()
        };
        if let Err(e) = sandbox.check() {
            // A sandbox doesn't start in another one.
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "{e}");
            let name = std::thread::current().name().unwrap_or("?").to_owned();
            let _ = writeln!(std::io::stderr(), "NOT RUN: {name}: {e}");
            return None;
        }
        Some(sandbox)
    }

    /// A run that does nothing until it's dropped.
    fn idle_run(&self) -> Run {
        let mut child = self
            .hold()
            .args(["sh", "-c", "echo started; cat > /dev/null; exit 5"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "started\n");
        Run { child }
    }

    /// `pons mcp --door`, as an agent's MCP client starts it.
    fn client(&self) -> Command {
        let mut command = self.command(&["mcp", "--door"]);
        command.arg(self.door());
        command
    }
}

struct Run {
    child: Child,
}

impl Run {
    fn end(mut self) -> ExitStatus {
        drop(self.child.stdin.take());
        wait(&mut self.child)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Mcp {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut mcp = Mcp {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            next_id: 1,
        };
        mcp.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
        );
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        mcp
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn ask(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.ask(method, params);
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).unwrap();
            assert!(read > 0, "the connection ended");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method}: {message}");
                return message["result"].clone();
            }
        }
    }

    /// What a tool says, or its error.
    fn tool(&mut self, name: &str, arguments: Value) -> Result<String, String> {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        match result["isError"].as_bool() {
            Some(true) => Err(text),
            _ => Ok(text),
        }
    }

    /// Close it from this end.
    fn close(mut self) -> ExitStatus {
        drop(self.stdin.take());
        wait(&mut self.child)
    }
}

#[test]
fn pons_tools_work_through_it() {
    let world = World::new();
    // The run is the client itself: its input and output are the wrapper's.
    let mut run = world.hold();
    run.args([PONS, "mcp", "--door"]).arg(world.door());
    let mut mcp = Mcp::start(run);
    let tools = mcp.request("tools/list", json!({}));
    let has = |name: &str| {
        let tools = tools["tools"].as_array().unwrap();
        tools.iter().any(|t| t["name"] == name)
    };
    assert!(has("pons_note") && has("pons_review") && has("pons_permission_prompt"));
    let lanes = mcp.tool("pons_lanes", json!({})).unwrap();
    assert!(lanes.contains("mine"), "{lanes}");

    // More than a pipe or a socket holds at once, both ways.
    let note = "é long note. ".repeat(40_000);
    mcp.tool("pons_note", json!({ "lane": "mine", "text": note }))
        .unwrap();
    let read = mcp.tool("pons_note", json!({ "lane": "mine" })).unwrap();
    assert!(read.contains(note.trim()), "{} long", read.len());
    assert!(read.contains(ACTOR), "its note is the run's");
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn the_wrapper_says_who_it_is() {
    let world = World::new();
    let _run = world.idle_run();
    // Whatever the other end's variables say.
    let mut client = world.client();
    client
        .env("PONS_ACTOR", "human:owner")
        .env("PONS_LANE", "another")
        .env("PONS_CHAT", "");
    let mut mcp = Mcp::start(client);
    mcp.tool("pons_note", json!({ "lane": "mine", "text": "hi" }))
        .unwrap();
    let read = mcp.tool("pons_note", json!({ "lane": "mine" })).unwrap();
    assert!(read.contains(ACTOR), "{read}");

    // The run asks for something, and goes on while that waits for a person.
    mcp.ask(
        "tools/call",
        json!({
            "name": "pons_permission_prompt",
            "arguments": { "tool_name": "WebFetch", "input": { "url": "https://example.com" } },
        }),
    );
    let pending = || -> Vec<Value> {
        serde_json::from_str(&world.pons(&["--json", "chat", "approvals"])).unwrap()
    };
    wait_until("the approval", || !pending().is_empty());
    let approval = pending()[0].clone();
    assert_eq!(approval["actor"], ACTOR);
    assert_eq!(approval["lane"], "mine");
    let id = &approval["id"];

    // A person's tools are refused, also to one who says it's a person.
    let me = "human:owner";
    for (tool, arguments) in [
        (
            "pons_chat_answer",
            json!({ "id": id, "answer": "allow", "actor": me }),
        ),
        (
            "pons_chat_reply",
            json!({ "id": id, "answers": { "a": "b" }, "actor": me }),
        ),
        ("pons_chat_mode", json!({ "mode": "full" })),
        ("pons_chat_run", json!({ "command": "true", "actor": me })),
        (
            "pons_approve",
            json!({ "lane": "mine", "confirm_human": true, "actor": me }),
        ),
        (
            "pons_secret_grant",
            json!({ "name": "KEY", "selector": "all-agents", "confirm_human": true }),
        ),
        (
            "pons_mcp_connection_grant",
            json!({ "name": "docs", "all": true, "confirm_human": true }),
        ),
        (
            "pons_mcp_connection_revoke",
            json!({ "name": "docs", "all": true }),
        ),
        (
            "pons_mcp_connection_sign_in",
            json!({ "name": "docs", "open": false, "confirm_human": true }),
        ),
        (
            "pons_exit_queue",
            json!({ "lane": "mine", "confirm_human": true }),
        ),
        (
            "pons_remote_token_rename",
            json!({ "id": "1", "name": "mine" }),
        ),
    ] {
        let refused = mcp.tool(tool, arguments).unwrap_err();
        let for_people = ["person", "people", "human", "owner"];
        assert!(
            for_people.iter().any(|who| refused.contains(who)),
            "{tool}: {refused}"
        );
    }
    assert_eq!(pending()[0]["id"], *id);

    // It's who asks that they're refused to.
    let mut owner = Mcp::start(world.command(&["mcp"]));
    owner
        .tool("pons_chat_answer", json!({ "id": id, "answer": "deny" }))
        .unwrap();
    assert!(pending().is_empty());
}

#[test]
fn one_connection_at_a_time() {
    let world = World::new();
    let _run = world.idle_run();
    let mut first = Mcp::start(world.client());
    let mut second = world.client();
    let out = second.stdin(Stdio::piped()).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(stderr(&out).contains("already in use"), "{}", stderr(&out));
    first.tool("pons_lanes", json!({})).unwrap();
    // The next one, as soon as it's closed, however it was.
    assert_eq!(first.close().code(), Some(0));
    let mut next = Mcp::start(world.client());
    next.tool("pons_lanes", json!({})).unwrap();
    drop(next);
    let mut last = Mcp::start(world.client());
    last.tool("pons_lanes", json!({})).unwrap();
}

#[test]
fn it_ends_with_the_run() {
    let world = World::new();
    let run = world.idle_run();
    assert!(world.door().exists());
    let mut mcp = Mcp::start(world.client());
    let ended = Instant::now();
    // The run's own exit code.
    assert_eq!(run.end().code(), Some(5));
    // An open client must not extend the lifetime of the run's tools.
    assert!(ended.elapsed() < Duration::from_secs(2));
    let left = std::fs::read_dir(world.door().parent().unwrap()).unwrap();
    assert_eq!(left.count(), 0);
    wait(&mut mcp.child);
    let mut rest = String::new();
    mcp.stdout.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "");
    let out = world.client().output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("isn't open"), "{}", stderr(&out));
}

#[test]
fn it_passes_on_input_output_and_how_the_run_ended() {
    let world = World::new();
    let mut run = world
        .hold()
        .args(["sh", "-c", "pwd; tr a-z A-Z; echo oops >&2; exit 7"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    run.stdin.take().unwrap().write_all(b"hello\n").unwrap();
    let out = run.wait_with_output().unwrap();
    let expected = format!("{}\nHELLO\n", world.lane().display());
    assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
    assert_eq!(stderr(&out), "oops\n");
    assert_eq!(out.status.code(), Some(7));

    // As a shell says it.
    let killed = world.hold().args(["sh", "-c", "kill -KILL $$"]).output();
    assert_eq!(killed.unwrap().status.code(), Some(128 + 9));

    let missing = world.base.join("nonexistent/agent");
    let out = world.hold().arg(&missing).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let said = format!("could not start {}", missing.display());
    assert!(stderr(&out).contains(&said), "{}", stderr(&out));
    assert!(!world.door().exists());
}

/// Pons stops a run by signalling its process group.
#[test]
fn stopping_a_run_lets_the_agent_finish() {
    let world = World::new();
    let script = "trap 'sleep 0.5; echo done; exit 3' TERM; echo started; \
                  while :; do sleep 0.1; done";
    let mut run = world
        .hold()
        .args(["sh", "-c", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(run.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "started\n");
    let group = format!("-{}", run.id());
    let kill = Command::new("kill").args(["-TERM", "--", &group]).status();
    assert!(kill.unwrap().success());
    output.read_to_string(&mut line).unwrap();
    assert_eq!(line, "started\ndone\n");
    assert_eq!(wait(&mut run).code(), Some(3));
    assert!(!world.door().exists());
}

#[test]
fn it_must_know_whose_run_it_is() {
    let world = World::new();
    let ran = world.base.join("ran");
    for vars in [
        &[][..],
        &["PONS_LANE=mine"],
        &["PONS_ACTOR=human:owner", "PONS_LANE=mine"],
        &["PONS_ACTOR"],
    ] {
        let mut command = world.command(&["door", "--socket"]);
        command.arg(world.door());
        for var in vars {
            command.args(["--var", var]);
        }
        // Its own variables aren't enough.
        command
            .env("PONS_ACTOR", ACTOR)
            .env("PONS_LANE", "mine")
            .args(["--no-sandbox", "--", "touch"])
            .arg(&ran);
        let out = command.output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{vars:?}");
        assert!(!ran.exists(), "{vars:?}");
    }
}

/// Without its sandbox, a run starts only under the test kit, with real
/// agents forbidden, and only if it's a test fake.
#[test]
fn without_a_sandbox_only_a_test_fake_runs() {
    let world = World::new();
    let ran = world.base.join("ran");
    let fake = world.base.join("fake-agent");
    std::fs::write(&fake, "#!/bin/sh\necho ran > \"$1\"\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let run = |program: &Path, edit: &dyn Fn(&mut Command)| {
        let mut command = world.hold();
        command.arg(program).arg(&ran);
        edit(&mut command);
        command.output().unwrap()
    };

    // Real agents aren't forbidden: not even a fake runs.
    for off in [None, Some(""), Some("0")] {
        let out = run(&fake, &|c| {
            match off {
                None => c.env_remove(pons_testkit::FORBID_ENV),
                Some(v) => c.env(pons_testkit::FORBID_ENV, v),
            };
        });
        assert_eq!(out.status.code(), Some(1), "{off:?}");
        assert!(
            stderr(&out).contains("only for Pons's tests"),
            "{}",
            stderr(&out)
        );
        assert!(!ran.exists(), "{off:?}");
        assert!(!world.door().exists());
    }

    // Forbidden, but not a fake.
    let out = run(Path::new("/usr/bin/touch"), &|c| {
        c.env_remove("PONS_TEST_AGENT_ROOTS");
    });
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("not a test fake"), "{}", stderr(&out));
    assert!(!ran.exists());
    let out = run(Path::new("touch"), &|c| {
        c.env_remove("PONS_TEST_AGENT_ROOTS");
    });
    assert_eq!(out.status.code(), Some(1));
    assert!(!ran.exists());

    // Forbidden, and a fake.
    let out = run(&fake, &|c| {
        c.env_remove("PONS_TEST_AGENT_ROOTS");
    });
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "ran\n");
}

// ---------- with a real ponsd ----------

fn ponsd_bin() -> PathBuf {
    let bin = Path::new(PONS).with_file_name("ponsd");
    if !bin.exists() {
        // `cargo test -p pons-cli` alone doesn't build it.
        let cargo = option_env!("CARGO").unwrap_or("cargo");
        let status = Command::new(cargo)
            .args(["build", "-p", "pons-daemon", "--bin", "ponsd"])
            .status()
            .unwrap();
        assert!(status.success(), "building ponsd failed");
    }
    bin
}

struct Ponsd(Child);

impl Drop for Ponsd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl World {
    fn ponsd(&mut self) -> Ponsd {
        self.daemon = true;
        let mut command = Command::new(ponsd_bin());
        command.arg("--socket").arg(self.ponsd_socket());
        command.args(["--http", "127.0.0.1:0"]);
        self.env(&mut command);
        let log = std::fs::File::create(self.base.join("ponsd.log")).unwrap();
        let child = command.stdout(Stdio::null()).stderr(log).spawn().unwrap();
        let ponsd = Ponsd(child);
        wait_until("ponsd", || {
            self.command(&["lane", "list"])
                .output()
                .unwrap()
                .status
                .success()
        });
        ponsd
    }
}

#[test]
fn it_survives_a_restart_of_ponsd() {
    let mut world = World::new();
    let ponsd = world.ponsd();
    let _run = world.idle_run();
    let mut mcp = Mcp::start(world.client());
    assert!(mcp.tool("pons_lanes", json!({})).unwrap().contains("mine"));
    drop(ponsd);
    mcp.tool("pons_lanes", json!({})).unwrap_err();
    let _ponsd = world.ponsd();
    assert!(mcp.tool("pons_lanes", json!({})).unwrap().contains("mine"));
}

#[cfg(target_os = "macos")]
#[test]
fn in_the_sandbox_its_the_only_way_to_pons() {
    let mut world = World::new();
    let _ponsd = world.ponsd();
    let Some(sandbox) = world.sandbox() else {
        return;
    };
    // A stand-in for an agent: it tries ponsd, and then its Pons tools.
    let script = format!(
        "'{PONS}' lane list > /dev/null 2> '{tried}' && echo reached ponsd >&2\n\
         exec '{PONS}' mcp --door '{door}'",
        tried = world.lane().join("tried").display(),
        door = world.door().display(),
    );
    // Outside, both work.
    let out = world.command(&["lane", "list"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));

    let mut run = world.hold_by(Path::new(PONS));
    run.args(["--sandbox", &json!(sandbox).to_string()])
        .args(["--", "/bin/sh", "-c", &script])
        .stderr(Stdio::piped());
    let mut mcp = Mcp::start(run);
    assert!(mcp.tool("pons_lanes", json!({})).unwrap().contains("mine"));
    mcp.tool(
        "pons_note",
        json!({ "lane": "mine", "text": "from inside" }),
    )
    .unwrap();
    let mut said = mcp.child.stderr.take().unwrap();
    assert_eq!(mcp.close().code(), Some(0));
    let mut text = String::new();
    said.read_to_string(&mut text).unwrap();
    assert_eq!(text, "");
    let tried = std::fs::read_to_string(world.lane().join("tried")).unwrap();
    assert!(tried.contains("not permitted"), "{tried}");
    let note = world.pons(&["note", "mine"]);
    assert!(note.contains("from inside"), "{note}");
}

/// An agent has what its run is given: its folder, environment, input and
/// output. Not what else the wrapper happens to have.
#[cfg(target_os = "macos")]
#[test]
fn in_the_sandbox_nothing_else_is_open() {
    let world = World::new();
    let Some(sandbox) = world.sandbox() else {
        return;
    };
    let protected = world.base.join("home/protected");
    std::fs::write(&protected, "as it was\n").unwrap();
    let script = "read line; echo \"$line $VAR\"; pwd; echo x >&9";
    let run = |sandbox: &[&str]| {
        let mut run = world.hold_by(Path::new(PONS));
        run.args(sandbox).args(["--", "/bin/sh", "-c", script]);
        // It's started with a file open that it has no use for.
        let mut sh = Command::new("/bin/sh");
        world.env(&mut sh);
        let mut child = sh
            .args(["-c", "exec 9>> \"$0\"; exec \"$@\""])
            .arg(&protected)
            .arg(run.get_program())
            .args(run.get_args())
            .current_dir(world.lane())
            .env("VAR", "value")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"line\n").unwrap();
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            said,
            format!("line value\n{}\n", world.lane().display()),
            "{}",
            stderr(&out)
        );
        std::fs::read_to_string(&protected).unwrap()
    };
    assert_eq!(run(&["--no-sandbox"]), "as it was\nx\n");
    let json = json!(sandbox).to_string();
    // Not once more.
    assert_eq!(run(&["--sandbox", &json]), "as it was\nx\n");
}

/// The wrapper may be a `pons` that was built in the lane.
#[cfg(target_os = "macos")]
#[test]
fn in_the_sandbox_the_wrapper_cant_be_replaced() {
    let world = World::new();
    let Some(sandbox) = world.sandbox() else {
        return;
    };
    let built = world.lane().join("target/debug");
    std::fs::create_dir_all(built.join("deps")).unwrap();
    let pons = built.join("pons");
    std::fs::copy(PONS, &pons).unwrap();
    // As cargo does.
    std::fs::hard_link(&pons, built.join("deps/pons-1")).unwrap();
    let size = std::fs::metadata(&pons).unwrap().len();
    let script = format!(
        "cd target/debug || exit\n\
         for try in 'true > pons' 'rm -f pons' 'mv -f pons moved' 'cp /usr/bin/true pons' \
             'true > deps/pons-1' 'mv ../debug ../moved'; do\n\
             if (eval \"$try\") 2> /dev/null; then echo \"$try\" >&2; fi\n\
         done\n\
         echo x > other && exec '{PONS}' mcp --door '{}'",
        world.door().display()
    );
    let mut run = world.hold_by(&pons);
    run.args(["--sandbox", &json!(sandbox).to_string()])
        .args(["--", "/bin/sh", "-c", &script])
        .stderr(Stdio::piped());
    let mut mcp = Mcp::start(run);
    assert!(mcp.tool("pons_lanes", json!({})).unwrap().contains("mine"));
    let mut said = mcp.child.stderr.take().unwrap();
    assert_eq!(mcp.close().code(), Some(0));
    let mut text = String::new();
    said.read_to_string(&mut text).unwrap();
    assert_eq!(text, "");
    assert_eq!(std::fs::metadata(&pons).unwrap().len(), size);
    assert!(built.join("other").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn without_its_sandbox_a_run_doesnt_start() {
    let world = World::new();
    let ran = world.base.join("ran");
    let relative = json!(pons_platform::confine::Sandbox {
        read_only: vec!["home".into()],
        ..Default::default()
    });
    for sandbox in [
        &[][..],
        &["--sandbox", ""],
        &["--sandbox", "{}"],
        &["--sandbox", &relative.to_string()],
    ] {
        let mut run = world.hold_by(Path::new(PONS));
        let out = run.args(sandbox).args(["--", "touch"]).arg(&ran).output();
        assert!(!out.unwrap().status.success(), "{sandbox:?}");
        assert!(!ran.exists(), "{sandbox:?}");
        assert!(!world.door().exists(), "{sandbox:?}");
    }
}

// Door-less enforcement uses only a fake recorded session, never a model.
impl World {
    fn policy_session(&self) {
        self.pons(&["chat", "open"]);
        self.pons(&["chat", "mode", "ask"]);
        let dir = std::fs::read_dir(self.base.join("home/chat"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.join("chat.json").exists())
            .unwrap();
        let path = dir.join("chat.json");
        let mut state: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        state["session_id"] = json!("fake-policy-session");
        std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }

    fn enforced(&self, session: &str) -> Mcp {
        let mut command = self.command(&["mcp", "--enforce", session]);
        command
            .env("PONS_CHAT", &self.root)
            .env("PONS_ACTOR", ACTOR)
            .env("PONS_APPROVAL_TIMEOUT_SECS", "5");
        Mcp::start(command)
    }

    fn answer_policy(&self, allow: bool, always: bool) -> u64 {
        let mut pending = Vec::<Value>::new();
        wait_until("policy approval", || {
            pending = serde_json::from_str(&self.pons(&["--json", "chat", "approvals"])).unwrap();
            !pending.is_empty()
        });
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["actor"], ACTOR);
        assert_eq!(pending[0]["requester"], "chat");
        let id = pending[0]["id"].as_u64().unwrap();
        let id_text = id.to_string();
        let mut args = vec![
            "chat",
            "answer",
            &id_text,
            if allow { "allow" } else { "deny" },
        ];
        if always {
            args.push("--always");
        }
        self.pons(&args);
        id
    }
}

#[test]
fn doorless_policy_denies_asks_and_remembers_grants() {
    let mut world = World::new();
    world.policy_session();
    let _daemon = world.ponsd();
    let mut mcp = world.enforced("fake-policy-session");
    for tool in [
        "pons_chat_send",
        "pons_permission_prompt",
        "pons_general_watch",
        "pons_chat_answer",
    ] {
        let why = mcp.tool(tool, json!({})).unwrap_err();
        assert!(
            why.contains("isn't available") || why.contains("owner"),
            "{tool}: {why}"
        );
    }
    assert!(mcp.tool("pons_status", json!({"lane":"mine"})).is_ok());
    // A made-up name is refused before any card reaches the owner.
    assert!(
        mcp.tool("pons_not_a_tool", json!({}))
            .unwrap_err()
            .contains("isn't a Pons tool")
    );
    for (allow, always) in [(false, false), (true, false), (true, true)] {
        let result = std::thread::scope(|s| {
            let calling = s.spawn(|| mcp.tool("pons_cli_status", json!({})));
            world.answer_policy(allow, always);
            calling.join().unwrap()
        });
        assert_eq!(result.is_ok(), allow, "{result:?}");
    }
    // Same server observes the grant immediately, without another card.
    assert!(mcp.tool("pons_cli_status", json!({})).is_ok());
    let all: Vec<Value> =
        serde_json::from_str(&world.pons(&["--json", "chat", "approvals", "--all"])).unwrap();
    assert_eq!(all.len(), 3);
    assert!(all[2]["always"].as_bool().unwrap());
    // Arguments cannot opt out or substitute another session's policy.
    assert!(
        mcp.tool(
            "pons_chat_reset",
            json!({"enforce":false,"session_id":"other"})
        )
        .is_err()
    );
    world.pons(&["chat", "reset"]);
    assert!(
        mcp.tool("pons_status", json!({"lane":"mine"}))
            .unwrap_err()
            .contains("session")
    );
}

#[test]
fn doorless_policy_fails_closed_and_off_stays_legacy() {
    let mut world = World::new();
    world.policy_session();
    let mut mcp = world.enforced("fake-policy-session");
    // Even reads refuse, despite PONS_DAEMON=off and valid local state.
    assert!(
        mcp.tool("pons_status", json!({"lane":"mine"}))
            .unwrap_err()
            .contains("requires ponsd")
    );
    let daemon = world.ponsd();
    assert!(mcp.tool("pons_status", json!({"lane":"mine"})).is_ok());
    assert!(
        world
            .enforced("unknown")
            .tool("pons_status", json!({}))
            .unwrap_err()
            .contains("session")
    );
    let mut missing = Mcp::start(world.command(&["mcp", "--enforce", "fake-policy-session"]));
    assert!(
        missing
            .tool("pons_status", json!({}))
            .unwrap_err()
            .contains("identity")
    );
    let mut lane = world.command(&["mcp", "--enforce", "fake-policy-session"]);
    lane.env("PONS_CHAT", &world.root)
        .env("PONS_LANE", "mine")
        .env("PONS_ACTOR", ACTOR);
    assert!(Mcp::start(lane).tool("pons_status", json!({})).is_err());
    drop(daemon);
    assert!(mcp.tool("pons_status", json!({})).is_err());
    world.daemon = false;
    let mut command = world.command(&["mcp"]);
    command
        .env("PONS_CHAT", &world.root)
        .env("PONS_ACTOR", ACTOR);
    let mut legacy = Mcp::start(command);
    assert!(legacy.tool("pons_cli_status", json!({})).is_ok());
    // Legacy handler-specific self-control and owner refusals still hold.
    assert!(legacy.tool("pons_chat_reset", json!({})).is_err());
    assert!(legacy.tool("pons_chat_answer", json!({})).is_err());
}

#[test]
fn doorless_owner_questions_ask_once_even_in_full_and_waits_fail_closed() {
    let mut world = World::new();
    world.policy_session();
    let daemon = world.ponsd();
    let mut mcp = world.enforced("fake-policy-session");
    world.pons(&["chat", "mode", "full"]);
    assert!(mcp.tool("pons_cli_status", json!({})).is_ok());
    let result = std::thread::scope(|s| {
        let call = s.spawn(|| mcp.tool("pons_lane_clone", json!({"enabled":false})));
        world.answer_policy(true, false);
        call.join().unwrap()
    });
    assert!(result.is_ok(), "{result:?}");
    let all: Vec<Value> =
        serde_json::from_str(&world.pons(&["--json", "chat", "approvals", "--all"])).unwrap();
    assert_eq!(all.len(), 1, "one card, not another ask_owner_first card");
    world.pons(&["chat", "mode", "auto"]);
    std::thread::scope(|s| {
        let call = s.spawn(|| mcp.tool("pons_cli_status", json!({})));
        wait_until("pending approval before daemon exit", || {
            let pending: Vec<Value> =
                serde_json::from_str(&world.pons(&["--json", "chat", "approvals"])).unwrap();
            !pending.is_empty()
        });
        drop(daemon);
        assert!(call.join().unwrap().is_err());
    });
}

#[test]
fn enforce_and_door_are_mutually_exclusive() {
    let world = World::new();
    let out = world
        .command(&["mcp", "--enforce", "fake-policy-session"])
        .env("PONS_DOOR", world.door())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--enforce cannot be combined with PONS_DOOR"));
}

/// Fake Codex MCP client: accelerate its 300-second deadline, abandon the
/// result, send notifications/cancelled, then retry while the turn stays live.
/// Exercise both JSON-RPC id types and a real mutating tool behind Ask.
#[test]
fn fake_codex_timeout_cancels_the_card_before_a_late_allow_can_run() {
    for call_id in [json!(274), json!("codex-call-274")] {
        let mut world = World::new();
        world.policy_session();
        let _daemon = world.ponsd();
        let mut mcp = world.enforced("fake-policy-session");
        let params = json!({"name":"pons_lane_rm", "arguments":{"lane":"mine"}});
        mcp.send(json!({"jsonrpc":"2.0", "id":call_id, "method":"tools/call", "params":params}));
        let mut first = Value::Null;
        wait_until("first Ask card", || {
            let all: Vec<Value> =
                serde_json::from_str(&world.pons(&["--json", "chat", "approvals"])).unwrap();
            if let Some(card) = all.first() {
                first = card.clone();
            }
            !first.is_null()
        });
        // The configured card outlives this deliberately shortened client
        // deadline. This exercises the fallback, not the normal expiry path.
        std::thread::sleep(Duration::from_millis(100));
        mcp.send(json!({"jsonrpc":"2.0", "method":"notifications/cancelled",
            "params":{"requestId":call_id,"reason":"request timeout"}}));
        let retry = mcp.ask("tools/call", params);
        wait_until("cancelled first card and only the retry pending", || {
            let all: Vec<Value> =
                serde_json::from_str(&world.pons(&["--json", "chat", "approvals", "--all"]))
                    .unwrap();
            all.len() == 2
                && all[0]["status"] == "cancelled"
                && all[1]["status"] == "pending"
                && all[0]["message"] == "Codex stopped waiting"
        });
        let late = world
            .command(&["chat", "answer", &first["id"].to_string(), "allow"])
            .output()
            .unwrap();
        assert!(
            !late.status.success(),
            "a cancelled card must not be allowed"
        );
        assert!(world.lane().exists(), "the cancelled call removed the lane");
        // A duplicate/unknown cancellation must not close the retry's card.
        for id in [call_id, json!("unknown-call")] {
            mcp.send(json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":id}}));
        }
        assert_eq!(
            world.answer_policy(true, false),
            first["id"].as_u64().unwrap() + 1
        );
        loop {
            let mut line = String::new();
            assert!(mcp.stdout.read_line(&mut line).unwrap() > 0);
            let response: Value = serde_json::from_str(&line).unwrap();
            if response["id"] == retry {
                assert!(response.get("error").is_none(), "{response}");
                assert_ne!(response["result"]["isError"], true, "{response}");
                break;
            }
        }
        assert!(
            !world.lane().exists(),
            "only the explicitly allowed retry runs"
        );
        let pending: Vec<Value> =
            serde_json::from_str(&world.pons(&["--json", "chat", "approvals"])).unwrap();
        assert!(pending.is_empty());
    }
}

/// Model the real 0.159.2 timeout path too, which drops its response future
/// without sending cancellation. With the pinned deadline, Pons expires and
/// refuses the call first, so retrying cannot leave two pending cards.
#[test]
fn fake_codex_deadline_outlives_card_expiry_without_a_cancel_notification() {
    let mut world = World::new();
    world.policy_session();
    let _daemon = world.ponsd();
    let mut command = world.command(&["mcp", "--enforce", "fake-policy-session"]);
    command
        .env("PONS_CHAT", &world.root)
        .env("PONS_ACTOR", ACTOR)
        .env("PONS_APPROVAL_TIMEOUT_SECS", "0.1");
    let mut mcp = Mcp::start(command);
    for _ in 0..2 {
        let started = Instant::now();
        let result = mcp.tool("pons_lane_rm", json!({"lane":"mine"}));
        assert!(result.is_err(), "{result:?}");
        // Compress the two-minute margin for the fake, keeping the ordering.
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "fake client timed out first"
        );
        let pending: Vec<Value> =
            serde_json::from_str(&world.pons(&["--json", "chat", "approvals"])).unwrap();
        assert!(pending.is_empty());
        assert!(world.lane().exists());
    }
    let all: Vec<Value> =
        serde_json::from_str(&world.pons(&["--json", "chat", "approvals", "--all"])).unwrap();
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|a| a["status"] == "expired"));
}

#[test]
fn fake_codex_cancellation_reaches_landing_cards_after_the_policy_gate() {
    let mut world = World::new();
    std::fs::write(
        world.root.join("pons.toml"),
        "[protect]\npaths = [\"README.md\"]\n",
    )
    .unwrap();
    for args in [
        &["add", "pons.toml"][..],
        &["commit", "--quiet", "-m", "protect"],
    ] {
        let out = pons_testkit::command("git")
            .args(args)
            .current_dir(&world.root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
    }
    world.pons(&["lane", "new", "guarded", "--intent", "protected change"]);
    std::fs::write(world.base.join("lanes/guarded/README.md"), "changed\n").unwrap();
    world.policy_session();
    let _daemon = world.ponsd();
    let mut mcp = world.enforced("fake-policy-session");
    // pons_land passes static policy; its handler then raises its own card.
    let call = mcp.ask(
        "tools/call",
        json!({"name":"pons_land","arguments":{"lane":"guarded"}}),
    );
    let mut card = Value::Null;
    wait_until("protected-path card", || {
        let pending: Vec<Value> =
            serde_json::from_str(&world.pons(&["--json", "chat", "approvals"])).unwrap();
        if let Some(a) = pending.first() {
            card = a.clone();
        }
        !card.is_null()
    });
    assert_eq!(card["category"], "protected_paths");
    mcp.send(
        json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":call}}),
    );
    wait_until("cancelled protected-path card", || {
        let all: Vec<Value> =
            serde_json::from_str(&world.pons(&["--json", "chat", "approvals", "--all"])).unwrap();
        all.len() == 1 && all[0]["status"] == "cancelled"
    });
    let late = world
        .command(&["chat", "answer", &card["id"].to_string(), "allow"])
        .output()
        .unwrap();
    assert!(!late.status.success());
    // Synchronize with the server without relying on a cancelled call's reply.
    assert!(mcp.tool("pons_status", json!({"lane":"guarded"})).is_ok());
    let review: Value =
        serde_json::from_str(&world.pons(&["--json", "review", "guarded"])).unwrap();
    assert!(review["approval"].is_null());
    assert_eq!(
        std::fs::read_to_string(world.root.join("README.md")).unwrap(),
        "# demo\n"
    );
}

#[test]
fn project_hold_reaches_lane_prompts_and_invalidates_a_cached_allow() {
    let world = World::new();
    let _run = world.idle_run();
    let mut worker = Mcp::start(world.client());
    let mut owner = Mcp::start(world.command(&["mcp"]));
    owner.tool("pons_chat_open", json!({})).unwrap();
    let catalog: Vec<Value> = serde_json::from_str(
        &owner
            .tool("pons_chat_threads", json!({"op":"list"}))
            .unwrap(),
    )
    .unwrap();
    let id = &catalog
        .iter()
        .find(|row| row["legacy_route"] == json!(world.root))
        .unwrap()["thread_id"];
    let operation = |owner: &mut Mcp, op: &str| {
        owner
            .tool("pons_chat_threads", json!({"op":op,"thread_id":id}))
            .unwrap();
    };
    let answer = |owner: &mut Mcp, choice: &str| {
        let mut pending = Vec::<Value>::new();
        wait_until("an agent approval", || {
            pending = serde_json::from_str(&owner.tool("pons_chat_approvals", json!({})).unwrap())
                .unwrap();
            !pending.is_empty()
        });
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["lane"], "mine");
        owner
            .tool(
                "pons_chat_answer",
                json!({"id":pending[0]["id"],"answer":choice}),
            )
            .unwrap();
    };
    let input = json!({"lane":"mine"});
    let prompt = json!({"tool_name":"mcp__pons__pons_land","input":input});
    std::thread::scope(|s| {
        let call = s.spawn(|| worker.tool("pons_permission_prompt", prompt.clone()));
        answer(&mut owner, "allow");
        assert!(call.join().unwrap().unwrap().contains("allow"));
    });
    operation(&mut owner, "hold");
    assert!(worker.tool("pons_status", input.clone()).is_ok());
    assert!(
        worker
            .tool("pons_land", input.clone())
            .unwrap_err()
            .contains("on hold")
    );
    assert!(
        worker
            .tool("pons_permission_prompt", prompt)
            .unwrap()
            .contains("on hold")
    );
    operation(&mut owner, "release_hold");
    // The earlier allow must not survive an intervening hold and release.
    std::thread::scope(|s| {
        let call = s.spawn(|| worker.tool("pons_land", input));
        answer(&mut owner, "deny");
        assert!(call.join().unwrap().is_err());
    });
}
