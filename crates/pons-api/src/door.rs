//! A run's own connection to Pons, for agents that run in a sandbox.
//!
//! In the sandbox ([`crate::sandbox`]) an agent can't reach `ponsd`. Its run
//! has a connection for the Pons tools instead, a [`Door`]:
//!
//! - Outside, a wrapper around the agent ([`hold`], the hidden `pons door`)
//!   starts the agent in its sandbox, and listens on a socket of the run's
//!   own, `~/.pons/run/<id>.sock`. When something connects, it starts `pons
//!   mcp` as that run, and passes on what each says.
//! - Inside, the agent's MCP server is `pons mcp --door <socket>`
//!   ([`connect`]), a plain pipe to it.
//!
//! So who the run is (its lane or chat, and its actor) is settled outside,
//! whatever the connection's other end says, and `pons mcp` allows what it
//! always allows that run. One connection is served at a time; another is
//! closed. The wrapper ends with the agent, with its exit code, and the
//! connection with it. `ponsd` isn't part of this: it can restart meanwhile.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pons_platform::confine::Sandbox;
use pons_platform::local::{self, Listener, Stream};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt as _, copy};
use tokio::process::Command;
use tokio::task::JoinSet;

/// How long to see whether a connection is closing before refusing the next.
const CLOSING: Duration = Duration::from_secs(1);
/// How long `pons mcp` may take to end once its connection is closed.
const ENDING: Duration = Duration::from_secs(3);
/// The longest path of a socket (macOS's limit, the lowest).
const MAX_SOCKET: usize = 103;

/// A run's connection to Pons.
#[derive(Clone, Debug)]
pub struct Door {
    socket: PathBuf,
    vars: Vec<(String, String)>,
}

impl Door {
    /// A door for the run that `vars` say (`PONS_ACTOR`, `PONS_LANE` or
    /// `PONS_CHAT`, and so on, as for
    /// [`pons_mcp_config`](crate::chat::approvals::pons_mcp_config)). Nothing
    /// listens yet.
    pub fn new(vars: &[(&str, String)]) -> Result<Self, String> {
        let dir = pons_core::registry::pons_home().join("run");
        let dir = std::path::absolute(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        check_run(&vars)?;
        // Which ponsd.
        for key in ["PONS_HOME", "PONS_SOCKET", "PONS_DAEMON"] {
            vars.extend(std::env::var(key).ok().map(|value| (key.to_owned(), value)));
        }
        let mut id = [0u8; 8];
        pons_platform::random(&mut id).map_err(|e| format!("making a run's id: {e}"))?;
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let socket = dir.join(format!("{id}.sock"));
        if socket.as_os_str().len() > MAX_SOCKET {
            return Err(format!("{} is too long for a socket", socket.display()));
        }
        Ok(Self { socket, vars })
    }

    /// Where it listens. The run's sandbox must allow it.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// What the agent runs for the Pons tools: a program and its arguments.
    pub fn mcp_command(&self) -> (PathBuf, Vec<String>) {
        let args = ["mcp", "--door", &self.socket.to_string_lossy()].map(str::to_owned);
        (crate::chat::pons_bin(), args.to_vec())
    }

    /// The same as an MCP config for Claude Code (`--mcp-config`).
    pub fn mcp_config(&self) -> Value {
        let (command, args) = self.mcp_command();
        json!({ "mcpServers": { "pons": { "type": "stdio", "command": command, "args": args } } })
    }

    /// The command line of the wrapper that runs `run`, the agent's command
    /// line, in `sandbox`. It runs in the agent's folder with the agent's
    /// environment, input and output, and ends with its exit code.
    pub fn wrap(&self, sandbox: &Sandbox, run: &[OsString]) -> Result<Vec<OsString>, String> {
        let sandbox = serde_json::to_string(sandbox)
            .map_err(|e| format!("a run's sandbox can't have these paths: {e}"))?;
        let mut argv: Vec<OsString> = vec![
            crate::chat::pons_bin().into(),
            "door".into(),
            "--socket".into(),
            self.socket.clone().into(),
        ];
        for (key, value) in &self.vars {
            argv.extend(["--var".into(), format!("{key}={value}").into()]);
        }
        argv.extend(["--sandbox".into(), sandbox.into()]);
        argv.push("--".into());
        argv.extend(run.iter().cloned());
        Ok(argv)
    }
}

/// An error unless `vars` say which agent's run it is, and where.
fn check_run(vars: &[(String, String)]) -> Result<(), String> {
    let set = |key: &str, ok: &dyn Fn(&str) -> bool| {
        vars.iter()
            .rfind(|(k, _)| k == key)
            .is_some_and(|(_, v)| ok(v.trim()))
    };
    let some = |v: &str| !v.is_empty();
    if !set("PONS_ACTOR", &|v| v.starts_with("agent:"))
        || !(set("PONS_LANE", &some) || set("PONS_CHAT", &some))
    {
        return Err(
            "a run's connection needs its lane or chat (PONS_LANE, PONS_CHAT) and its agent (PONS_ACTOR)"
                .into(),
        );
    }
    Ok(())
}

/// `pons door`: run `run` in `sandbox` (`None` is for tests), and hold its
/// door at `socket` open until it ends. Returns its exit code. An error means
/// it never started.
pub async fn hold(
    socket: &Path,
    vars: Vec<(String, String)>,
    sandbox: Option<Sandbox>,
    run: &[OsString],
) -> Result<i32, String> {
    check_run(&vars)?;
    let (program, args) = run.split_first().ok_or("nothing to run")?;
    let pons = std::env::current_exe().map_err(|e| format!("finding pons: {e}"))?;
    let mut command = match sandbox {
        Some(mut sandbox) => {
            // It's run outside for the agent: below, for each connection.
            sandbox.read_only.push(pons.clone());
            sandbox.check()?;
            sandbox.command(program)?
        }
        None => std::process::Command::new(program),
    };
    // What this was given is for the agent.
    command
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let files = Files::make(socket)?;
    let mut listener = Listener::bind(socket).await.map_err(|e| e.to_string())?;
    // Pons stops a run by signalling all of its processes. This one stays
    // until the agent has ended.
    let _signals = keep_running().map_err(|e| format!("handling signals: {e}"))?;
    let mut agent = Command::from(command)
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", program.to_string_lossy()))?;

    let mut open: JoinSet<()> = JoinSet::new();
    let mut closing: Arc<AtomicBool> = Arc::default();
    let status = loop {
        tokio::select! {
            status = agent.wait() => break status,
            stream = listener.accept() => {
                let Ok(stream) = stream else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                // One at a time; the last may be just closing.
                while !open.is_empty() {
                    let ended = tokio::time::timeout(CLOSING, open.join_next()).await;
                    if ended.is_err() && !closing.load(Ordering::Relaxed) {
                        break;
                    }
                }
                if open.is_empty() {
                    let mut mcp = std::process::Command::new(&pons);
                    mcp.arg("mcp").envs(vars.iter().map(|(k, v)| (k, v)));
                    pons_platform::run_env::clear(&mut mcp);
                    closing = Arc::default();
                    open.spawn(serve(stream, mcp.into(), closing.clone()));
                }
            }
        }
    };
    listener.close();
    // The run has ended: its tools must end too, including clients that
    // still keep their input open.
    open.shutdown().await;
    drop(files);
    let status = status.map_err(|e| format!("waiting for the agent: {e}"))?;
    Ok(exit_code(status))
}

/// Pass what a connection says to `mcp`, and back, until either ends.
/// `closing` is set when the connection has.
async fn serve(stream: Stream, mut mcp: Command, closing: Arc<AtomicBool>) {
    let started = mcp
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match started {
        Ok(child) => child,
        Err(e) => {
            eprintln!("pons: could not start the Pons tools: {e}");
            return;
        }
    };
    let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
        return;
    };
    let (mut read, mut write) = local::split(stream);
    let up = async move {
        let _ = copy(&mut read, &mut input).await;
        // Dropping `input` tells `pons mcp` that it's over.
    };
    let down = async move {
        let _ = copy(&mut output, &mut write).await;
        let _ = write.shutdown().await;
    };
    tokio::pin!(down);
    tokio::select! {
        () = up => {
            closing.store(true, Ordering::Relaxed);
            let _ = tokio::time::timeout(ENDING, down).await;
        }
        () = &mut down => {}
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

/// `pons mcp --door`: pass standard input to the run's connection, and what
/// comes back to standard output. The process must exit when this returns:
/// something may still be reading standard input.
pub async fn connect(socket: &Path) -> Result<(), String> {
    let stream = local::connect(socket)
        .await
        .map_err(|e| format!("this run's connection to Pons isn't open: {e}"))?;
    let (mut read, mut write) = local::split(stream);
    tokio::spawn(async move {
        let _ = copy(&mut tokio::io::stdin(), &mut write).await;
        let _ = write.shutdown().await;
    });
    let mut stdout = tokio::io::stdout();
    let said = copy(&mut read, &mut stdout).await;
    let _ = stdout.flush().await;
    if matches!(said, Ok(0) | Err(_)) {
        return Err(
            "Pons closed this run's connection: it's already in use, or the run has ended".into(),
        );
    }
    Ok(())
}

/// As a shell reports it.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

/// Don't end when asked to, as long as what this returns lives.
#[cfg(unix)]
fn keep_running() -> std::io::Result<Vec<tokio::signal::unix::Signal>> {
    use tokio::signal::unix::{SignalKind, signal};
    [
        SignalKind::terminate(),
        SignalKind::interrupt(),
        SignalKind::hangup(),
    ]
    .into_iter()
    .map(signal)
    .collect()
}

#[cfg(not(unix))]
fn keep_running() -> std::io::Result<()> {
    Ok(())
}

/// A door's files: its socket, and a lock held for as long as it's open, so
/// that what a killed wrapper leaves can be told from one that's running.
struct Files {
    socket: PathBuf,
    _lock: File,
}

impl Files {
    fn make(socket: &Path) -> Result<Self, String> {
        let dir = socket
            .parent()
            .ok_or("a run's socket must be in a folder")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("restricting {}: {e}", dir.display()))?;
        }
        sweep(dir);
        let path = socket.with_extension("lock");
        let lock = pons_platform::private::create(&path)
            .and_then(|file| file.try_lock().map(|()| file).map_err(Into::into))
            .map_err(|e| format!("locking {}: {e}", path.display()))?;
        Ok(Self {
            socket: socket.to_owned(),
            _lock: lock,
        })
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        remove(&self.socket);
    }
}

fn remove(socket: &Path) {
    let _ = std::fs::remove_file(socket);
    let _ = std::fs::remove_file(socket.with_extension("lock"));
}

/// Remove what wrappers that were killed left in `dir`. Not the newest files:
/// a wrapper may be about to lock one.
fn sweep(dir: &Path) {
    let old = |path: &Path| {
        let modified = std::fs::metadata(path).and_then(|m| m.modified());
        modified.is_ok_and(|t| t.elapsed().is_ok_and(|age| age > Duration::from_secs(60)))
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|x| x == "lock")
            && old(&path)
            && let Ok(file) = File::open(&path)
            && file.try_lock().is_ok()
        {
            // Keep the lock until both names have been removed.
            remove(&path.with_extension("sock"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_door_is_a_runs() {
        for ok in [
            &[("PONS_ACTOR", "agent:claude@opus"), ("PONS_LANE", "a")][..],
            &[("PONS_CHAT", "/r"), ("PONS_ACTOR", "agent:main-chat")],
        ] {
            check_run(&vars(ok)).unwrap();
        }
        for no in [
            &[][..],
            &[("PONS_LANE", "a")],
            &[("PONS_ACTOR", "agent:claude")],
            &[("PONS_ACTOR", "human:me"), ("PONS_LANE", "a")],
            &[("PONS_ACTOR", "agent:claude"), ("PONS_LANE", " ")],
            // The last one counts, as it does in an environment.
            &[
                ("PONS_ACTOR", "agent:claude"),
                ("PONS_LANE", "a"),
                ("PONS_ACTOR", "human:me"),
            ],
        ] {
            let err = check_run(&vars(no)).unwrap_err();
            assert!(err.contains("needs its lane or chat"), "{no:?}: {err}");
        }
    }

    #[test]
    fn the_command_lines() {
        let door = Door {
            socket: "/h/.pons/run/1.sock".into(),
            vars: vars(&[("PONS_ACTOR", "agent:claude"), ("PONS_LANE", "a")]),
        };
        let sandbox = Sandbox {
            read_only: vec!["/a \"b\"".into()],
            ..Default::default()
        };
        let run = ["claude", "--", "a b"].map(OsString::from);
        let argv = door.wrap(&sandbox, &run).unwrap();
        let mut argv: Vec<_> = argv[1..].iter().map(|a| a.to_str().unwrap()).collect();
        let said = argv.remove(8);
        assert_eq!(serde_json::from_str::<Sandbox>(said).unwrap(), sandbox);
        assert_eq!(
            argv,
            [
                "door",
                "--socket",
                "/h/.pons/run/1.sock",
                "--var",
                "PONS_ACTOR=agent:claude",
                "--var",
                "PONS_LANE=a",
                "--sandbox",
                "--",
                "claude",
                "--",
                "a b"
            ]
        );
        // Nothing for the agent's side to say who it is with.
        let server = &door.mcp_config()["mcpServers"]["pons"];
        assert_eq!(
            server["args"],
            json!(["mcp", "--door", "/h/.pons/run/1.sock"])
        );
        assert_eq!(server.get("env"), None);
    }

    /// Not one it knows only in part: the wrapper may be another version.
    #[test]
    fn a_sandbox_is_read_whole_or_not_at_all() {
        let sandbox = serde_json::to_value(Sandbox::default()).unwrap();
        serde_json::from_value::<Sandbox>(sandbox.clone()).unwrap();
        for key in sandbox.as_object().unwrap().keys() {
            let mut less = sandbox.clone();
            less.as_object_mut().unwrap().remove(key);
            serde_json::from_value::<Sandbox>(less).unwrap_err();
        }
        let mut more = sandbox;
        more["new"] = json!([]);
        serde_json::from_value::<Sandbox>(more).unwrap_err();
    }

    #[cfg(unix)]
    #[test]
    fn what_a_killed_wrapper_left_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("run");
        let running = Files::make(&dir.join("running.sock")).unwrap();
        std::fs::write(dir.join("running.sock"), "").unwrap();
        for name in ["killed.sock", "killed.lock", "new.sock", "new.lock"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        for name in ["running.lock", "killed.lock"] {
            let file = File::options().write(true).open(dir.join(name)).unwrap();
            file.set_modified(hour_ago).unwrap();
        }
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        sweep(&dir);
        assert_eq!(
            names(),
            ["new.lock", "new.sock", "running.lock", "running.sock"]
        );
        drop(running);
        assert_eq!(names(), ["new.lock", "new.sock"]);
    }
}
