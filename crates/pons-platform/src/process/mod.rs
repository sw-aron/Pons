//! Process trees: a command and everything it starts, stopped together.
//!
//! Two kinds:
//!
//! - [`Tree`]: a command this process waits for (a check, a deploy command).
//!   Unix: a process group. Windows: a job object that closes, ending
//!   whatever is left in it, when the `Tree` is dropped.
//! - **Background commands** ([`Background`], then [`spawn_detached`]):
//!   agents, previews and chat turns, which outlive whoever started them and
//!   can be stopped by anyone who knows their pid ([`terminate`], [`kill`]).
//!   A wrapper runs the command and writes its exit code to a file. Unix: an
//!   `sh` script in its own process group. Windows: the hidden `pons
//!   supervise` ([`supervise`]), in a job object named after its pid; the
//!   tree ends with it, however it ends. Windows has no polite signal, so
//!   stopping a tree there ends it at once.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};

use crate::confine::Sandbox;
use crate::shell::Shell;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;
#[cfg(any(windows, test))]
mod stop;
#[cfg(windows)]
mod supervise;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(windows)]
pub use supervise::{SUPERVISE, supervise};

/// Whether a process with this pid is running. On Windows, an unknown state
/// (for example, access denied) counts as running so stop errors aren't hidden.
pub fn pid_alive(pid: u32) -> bool {
    imp::pid_alive(pid)
}

/// The program a running process was started from, as the OS reports it.
/// `None` once it has ended, or where the OS won't say.
pub fn exe_of(pid: u32) -> Option<std::path::PathBuf> {
    if pid == 0 {
        return None;
    }
    imp::exe_of(pid)
}

/// Ask the background command whose wrapper is `pid` to end: SIGTERM to its
/// process group, which it may take a while over. On Windows, end it as
/// [`kill`] does.
///
/// An error means it may still be running: don't record it as stopped.
pub fn terminate(pid: u32) -> io::Result<()> {
    if pid == 0 {
        return Ok(());
    }
    imp::terminate(pid)
}

/// End the background command whose wrapper is `pid`, and all it started.
/// On Windows, `Ok` once all of it has been seen to end (or it already had).
///
/// An error means it may still be running: don't record it as stopped.
pub fn kill(pid: u32) -> io::Result<()> {
    if pid == 0 {
        return Ok(());
    }
    imp::kill(pid)
}

/// Keep a command-line program from opening a window of its own when the app
/// runs it, which it does on Windows.
pub fn no_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    windows::no_window(command);
    command
}

/// Start a command in the background, in its own process group: it carries
/// on when this process ends, and Ctrl-C here doesn't reach it.
pub fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    imp::spawn_detached(command)
}

/// The file to run for a program named in a config or found on PATH. Windows
/// itself only finds `.exe` files by a bare name; this also finds the `.cmd`
/// shims npm installs. Elsewhere, the name as given.
pub fn program(name: impl AsRef<OsStr>) -> OsString {
    #[cfg(not(windows))]
    {
        name.as_ref().to_owned()
    }
    #[cfg(windows)]
    {
        let name = name.as_ref();
        find_on_path(name, std::env::var_os("PATH").as_deref())
            .map_or_else(|| name.to_owned(), |found| found.into_os_string())
    }
}

/// The runnable file for a bare program name in `path` (a PATH value):
/// `.exe`, `.com`, `.cmd` or `.bat`, or the name itself if it has one of
/// those extensions. Only absolute PATH entries count, so never the current
/// directory, which may be a lane.
#[cfg(windows)]
pub fn find_on_path(name: &OsStr, path: Option<&OsStr>) -> Option<std::path::PathBuf> {
    let as_path = Path::new(name);
    if as_path.components().count() != 1 || as_path.has_root() {
        return None;
    }
    let runnable = |file: &Path| {
        file.extension().and_then(OsStr::to_str).is_some_and(|x| {
            matches!(
                x.to_ascii_lowercase().as_str(),
                "exe" | "com" | "cmd" | "bat"
            )
        })
    };
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| {
            let plain = dir.join(name);
            if runnable(&plain) && plain.is_file() {
                return Some(plain);
            }
            ["exe", "com", "cmd", "bat"].into_iter().find_map(|ext| {
                let mut file = plain.clone().into_os_string();
                file.push(format!(".{ext}"));
                let file = std::path::PathBuf::from(file);
                file.is_file().then_some(file)
            })
        })
}

/// A running command and everything it started.
pub struct Tree {
    child: Child,
    inner: imp::Tree,
}

/// The nonblocking output of a private terminal. Keeping it alive also
/// keeps the child's input open; callers cannot write responses to it.
pub struct PtyOutput(std::fs::File);

impl io::Read for PtyOutput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Tree {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let (child, inner) = imp::Tree::spawn(command)?;
        Ok(Self { child, inner })
    }

    /// Start with a private controlling terminal on all three standard
    /// streams. The returned master is nonblocking; keep it open until the
    /// tree ends, drain it privately, and never forward its contents.
    /// The child leads its own session/process group, so `kill` still ends
    /// its descendants. This consumes the command (including slave handles).
    /// Not supported on Windows yet; never silently fall back to pipes.
    pub fn spawn_pty(command: Command) -> io::Result<(Self, PtyOutput)> {
        #[cfg(unix)]
        {
            let (child, inner, master) = unix::spawn_pty(command)?;
            Ok((Self { child, inner }, PtyOutput(master)))
        }
        #[cfg(not(unix))]
        {
            let _ = command;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "connector terminal sign-in isn't supported on this platform",
            ))
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// The command itself, e.g. to take its piped output.
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Ask it to end (SIGTERM); on Windows, end it.
    pub fn terminate(&mut self) -> io::Result<()> {
        self.inner.terminate(&self.child)
    }

    /// End all of it and wait for the command itself. An error means some of
    /// it may still be running.
    pub fn kill(&mut self) -> io::Result<()> {
        let ended = self.inner.kill(&self.child);
        let killed = self.child.kill();
        // Waiting for a command that couldn't be ended might take forever.
        if ended.is_ok() || killed.is_ok() {
            let _ = self.child.wait();
        }
        ended
    }
}

/// What a background command runs.
pub enum Run<'a> {
    /// A program and its arguments.
    Program(&'a OsStr, &'a [OsString]),
    /// A command line for a shell.
    Shell(Shell, &'a str),
    /// A program and its arguments, in a sandbox. The wrapper isn't in it,
    /// and gets only its standard streams, as [`Sandbox::command`] says.
    Sandboxed(&'a Sandbox, &'a OsStr, &'a [OsString]),
}

/// A command whose exit code is written to a file when it ends, so its
/// status survives whoever started it. Build the wrapper with
/// [`Background::command`] and start it with [`spawn_detached`].
pub struct Background<'a> {
    pub run: Run<'a>,
    /// The file for the exit code. It appears complete: it's written under
    /// another name and renamed.
    pub exit: &'a Path,
    /// The variable the Unix wrapper reads `exit` from.
    pub exit_var: &'a str,
    /// The file to read as input, and the variable the Unix wrapper reads
    /// that from; otherwise the command gets the wrapper's input.
    pub stdin: Option<(&'a str, &'a Path)>,
}

impl Background<'_> {
    /// The wrapper. `pons` is the `pons` binary (what Windows runs it with).
    pub fn command(&self, pons: &Path) -> Result<Command, String> {
        imp::background(self, pons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_terminal_is_controlling_and_closes_with_the_child() {
        use std::io::Read;
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "test -t 0 && test -t 1 && test -t 2 && test -r /dev/tty && printf private-output >/dev/tty",
        ]);
        let (mut tree, mut output) = Tree::spawn_pty(command).unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0; 64];
        let mut read = || match output.read(&mut chunk) {
            Ok(0) => true,
            Ok(n) => {
                bytes.extend_from_slice(&chunk[..n]);
                false
            }
            // Linux reports the last slave closing as EIO, macOS as EOF.
            Err(e) if e.raw_os_error() == Some(libc::EIO) => true,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            Err(e) => panic!("terminal read: {e}"),
        };
        wait_for("terminal child", || {
            // Drain while it runs, as the connector does: on macOS the
            // last slave close can wait for queued output to be read.
            read();
            tree.try_wait().unwrap().is_some_and(|s| {
                assert!(s.success());
                true
            })
        });
        tree.kill().unwrap();
        wait_for("terminal closure", read);
        assert_eq!(bytes, b"private-output");
    }

    /// A shell that starts a child and waits for it: the child writes its
    /// pid to `file` and sleeps.
    fn parent_and_child(file: &Path) -> Command {
        #[cfg(unix)]
        {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg("sh -c 'echo $$ > \"$F.tmp\"; mv \"$F.tmp\" \"$F\"; sleep 60'; true")
                .env("F", file);
            c
        }
        #[cfg(windows)]
        {
            let script = format!(
                "$PID | Set-Content -Encoding ascii '{0}.tmp'; Rename-Item '{0}.tmp' '{0}'; Start-Sleep 60",
                file.display()
            );
            let mut c = Shell::Cmd
                .command("powershell -NoProfile -Command \"%SCRIPT%\" & rem")
                .unwrap();
            c.env("SCRIPT", script);
            c
        }
    }

    #[test]
    fn killing_a_tree_ends_what_it_started() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("pid");
        let mut tree = Tree::spawn(
            parent_and_child(&file)
                .stdin(Stdio::null())
                .stdout(Stdio::null()),
        )
        .unwrap();
        wait_for("the child", || file.exists());
        let pid: u32 = std::fs::read_to_string(&file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid_alive(pid));
        assert!(tree.try_wait().unwrap().is_none());
        tree.kill().unwrap();
        wait_for("the child to end", || !pid_alive(pid));
    }

    #[test]
    fn liveness() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0x7fff_fff0));
        // Nothing to stop: no error, and nothing else is hit.
        terminate(0).unwrap();
        kill(0).unwrap();
        kill(0x7fff_fff0).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn background_commands_record_their_exit_code() {
        let tmp = tempfile::tempdir().unwrap();
        let exit = tmp.path().join("run.exit");
        let input = tmp.path().join("in");
        std::fs::write(&input, "hello").unwrap();
        let args: Vec<OsString> = ["-c", "grep -q hello && exit 7"].map(Into::into).to_vec();
        let mut command = Background {
            run: Run::Program(OsStr::new("sh"), &args),
            exit: &exit,
            exit_var: "PONS_AGENT_EXIT",
            stdin: Some(("PONS_CHAT_PROMPT", &input)),
        }
        .command(Path::new("pons"))
        .unwrap();
        let mut child = spawn_detached(command.stdin(Stdio::null())).unwrap();
        child.wait().unwrap();
        assert_eq!(std::fs::read_to_string(&exit).unwrap().trim(), "7");
    }
}

mod identity;

/// OS birth identity for a persisted process record. None means unavailable,
/// not proof that the process is gone. Supported on macOS and Linux.
pub fn birth_token(pid: u32) -> Option<String> {
    identity::birth_token(pid)
}
