//! Running a program in a sandbox.
//!
//! A [`Sandbox`] says which files a program can't change and which local
//! sockets it can't connect to. Whatever the program starts is in the sandbox
//! too. Besides those files and sockets, it can't signal programs outside,
//! open apps or documents, send Apple events, use launchd, mount disks, type
//! into its terminal, change files that have several names (hard links), or
//! run setuid programs (but for `ps`). Everything else works as it does
//! outside: reading files, the network, the keychain, temporary folders and
//! caches.
//!
//! Of what the program that starts it has open, it gets its standard streams
//! and nothing else ([`Sandbox::command`]).
//!
//! macOS only: it's `sandbox-exec` with a profile made here. Elsewhere, and
//! when macOS refuses (a sandbox doesn't start inside another one), it's an
//! error and the program doesn't start.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

/// Whether programs can be run in a sandbox on this system.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

pub(crate) const UNSUPPORTED: &str = "programs can only be run in a sandbox on macOS";

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// What a program in the sandbox can't change or connect to. All paths are
/// absolute, and needn't exist.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    /// Files and folders it can't change.
    pub read_only: Vec<PathBuf>,
    /// Folders whose contents it can change, in read-only ones. Roots stay
    /// where they are; a missing root may only be created as a directory.
    /// The closest path listed decides; read-only if it's in both.
    pub writable: Vec<PathBuf>,
    /// Folders of lanes. It can change what's in each lane, now or later, but
    /// not a lane's own [`LANE_STATE`], nor which lanes there are.
    pub lanes: Vec<PathBuf>,
    /// Folders of programs. It can't change the files in them; it can change
    /// what's in their subfolders.
    pub programs: Vec<PathBuf>,
    /// Local sockets, and folders of them, that it can't connect to. Their
    /// paths are also protected as read-only paths.
    pub no_sockets: Vec<PathBuf>,
    /// Local sockets it can, in those folders.
    pub sockets: Vec<PathBuf>,
}

/// What's Pons's and git's own in a lane's folder.
pub const LANE_STATE: [&str; 3] = [".git", ".jj", ".pons"];

/// Files that have several names.
const SEVERAL_NAMES: &str = "(file-attribute has-multiple-names)";

/// What holds in every sandbox for files that no rule for a path is about.
const FIRST: &str = r#"
; What's protected is so under each of its names: a file that has several can
; be removed or replaced, but not changed.
(deny file-write* (file-attribute has-multiple-names))
(allow file-write-create file-write-unlink (file-attribute has-multiple-names))
"#;

// A rule for one operation counts before any for `file-write*`, wherever they
// are, so as some rules are for making and removing files ([`FIRST`]), all
// that say what may be changed have to be.

/// The rules that allow changing the files a filter matches.
fn allow_changing(files: &str) -> String {
    format!(
        "(allow file-write* (require-all {files} (require-not {SEVERAL_NAMES})))\n\
         (allow file-write-create file-write-unlink {files})"
    )
}

/// The rules that deny it.
fn deny_changing(files: &str) -> String {
    format!(
        "(deny file-write* {files})\n\
         (deny file-write-create file-write-unlink {files})"
    )
}

/// What holds in every sandbox.
const ALWAYS: &str = r#"
; Nor is a socket connected to, under any of its names.
(deny network-outbound (file-attribute has-multiple-names))
; Nothing is put over a folder.
(deny file-mount file-mount-update)
; Nothing is typed into a terminal.
(deny file-ioctl (ioctl-command TIOCSTI))
; Only what's in this sandbox can be signalled.
(deny signal)
(allow signal (target same-sandbox))
; Nothing is started outside it.
(deny lsopen)
(deny appleevent-send)
(deny job-creation)
(deny process-exec (literal "/bin/launchctl"))
; It's setuid, so it doesn't run in a sandbox; it only shows things.
(allow process-exec (with no-sandbox) (literal "/bin/ps"))
"#;

impl Sandbox {
    /// Let the program change the lane at `path`, as [`lanes`](Self::lanes)
    /// does for a folder of them.
    pub fn lane(&mut self, path: &Path) {
        self.writable.push(path.to_owned());
        self.read_only
            .extend(LANE_STATE.iter().map(|name| path.join(name)));
    }

    /// The command line that runs `program` with `args` in the sandbox: a
    /// program, then its arguments. Not public: running it isn't all there is
    /// to it ([`seal`]).
    pub(crate) fn wrap(&self, program: &OsStr, args: &[OsString]) -> Result<Vec<OsString>, String> {
        if !SUPPORTED {
            return Err(UNSUPPORTED.into());
        }
        let mut profile = Profile::default();
        let text = profile.text(&self.whole()?)?;
        let mut argv: Vec<OsString> = vec![SANDBOX_EXEC.into()];
        for (i, path) in profile.params.iter().enumerate() {
            let mut param = OsString::from(format!("P{i}="));
            param.push(path);
            argv.extend(["-D".into(), param]);
        }
        argv.extend(["-p".into(), text.into(), "--".into(), program.to_owned()]);
        argv.extend(args.iter().cloned());
        Ok(argv)
    }

    /// With what can't be changed in any sandbox.
    fn whole(&self) -> Result<Self, String> {
        let mut whole = self.clone();
        whole.read_only.push(tools_list()?);
        Ok(whole)
    }

    /// `program` in the sandbox. Give it arguments, an environment and so on
    /// as any other command.
    ///
    /// Its input is empty and its output thrown away unless you set them, and
    /// that's all it has open when it starts, whatever this process has. It
    /// doesn't start (it's not permitted) with an input it could write to, or
    /// with a connection for a stream, but for an unnamed pair's.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Result<Command, String> {
        let argv = self.wrap(program.as_ref(), &[])?;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        seal(&mut command);
        Ok(command)
    }

    /// What `command` runs, in the sandbox: its program, arguments, the
    /// variables it sets or removes, and its folder, started as
    /// [`command`](Self::command) starts a program. Set its input and output
    /// on what this returns.
    pub fn contain(&self, command: &Command) -> Result<Command, String> {
        let mut contained = self.command(command.get_program())?;
        contained.args(command.get_args());
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => contained.env(key, value),
                None => contained.env_remove(key),
            };
        }
        if let Some(dir) = command.get_current_dir() {
            contained.current_dir(dir);
        }
        Ok(contained)
    }

    /// Start the sandbox once and look: an error unless macOS runs a program
    /// in it, and the files it shouldn't change are read-only there. Call it
    /// before starting a run, which mustn't start otherwise.
    pub fn check(&self) -> Result<(), String> {
        let mut command = self.command("/bin/sh")?;
        let several = SeveralNames::make()
            .map_err(|e| format!("making a file to check the sandbox with: {e}"))?;
        let out = command
            .arg("-c")
            .arg("for p; do if [ -w \"$p\" ]; then printf '%s\\n' \"$p\"; fi; done")
            .arg("sh")
            .args(self.whole()?.read_only)
            .args(several.names())
            .current_dir("/")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("couldn't start the sandbox: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "macOS didn't start the sandbox: {} (a sandbox doesn't start inside another one)",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        if !out.stdout.is_empty() {
            return Err(format!(
                "the sandbox doesn't protect {}",
                String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .replace('\n', ", ")
            ));
        }
        Ok(())
    }
}

/// The list that Apple's developer tools (`/usr/bin/git`, say) keep of where
/// each tool is. It's in the temporary folder, wherever `TMPDIR` is.
fn tools_list() -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let mut dir = [0u8; libc::PATH_MAX as usize];
        // SAFETY: `dir` is valid for writes of its length.
        let size = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                dir.as_mut_ptr().cast(),
                dir.len(),
            )
        };
        match dir.get(..size) {
            Some([dir @ .., 0]) => Ok(Path::new(OsStr::from_bytes(dir)).join("xcrun_db")),
            _ => Err("can't tell where the temporary folder is".into()),
        }
    }
    #[cfg(not(target_os = "macos"))]
    Err(UNSUPPORTED.into())
}

/// A file with two names, until it's dropped.
struct SeveralNames(PathBuf);

impl SeveralNames {
    fn make() -> std::io::Result<Self> {
        let mut id = [0u8; 8];
        crate::random(&mut id)?;
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("pons-sandbox-{id}"));
        std::fs::create_dir(&dir)?;
        let several = Self(dir);
        let [one, other] = several.names();
        crate::private::write(&one, "")?;
        std::fs::hard_link(one, other)?;
        Ok(several)
    }

    fn names(&self) -> [PathBuf; 2] {
        ["one", "other"].map(|name| self.0.join(name))
    }
}

impl Drop for SeveralNames {
    fn drop(&mut self) {
        for name in self.names() {
            let _ = std::fs::remove_file(name);
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// Prepare a command that's in a sandbox. It has nothing open but its standard
/// streams when it starts: for now an empty input, and output that's thrown
/// away.
///
/// It's done in the new process, just before it becomes the command, so it
/// covers what any part of this process opened, until then, however it did.
pub(crate) fn seal(command: &mut Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Where developer tools keep theirs instead.
    if let Ok(list) = tools_list() {
        command.env("xcrun_db", list.with_file_name("xcrun_db.sandbox"));
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: between fork and exec, they make system calls and nothing
        // else: they don't allocate or lock.
        unsafe {
            command.pre_exec(|| {
                inherited::check_streams()?;
                inherited::close_the_rest()
            });
        }
    }
}

/// What a new process has open, seen from that process before it becomes
/// another program.
#[cfg(target_os = "macos")]
mod inherited {
    use std::io::{Error, Result};
    use std::mem::{size_of, zeroed};

    /// An error if a standard stream lets it do more than read input and
    /// write output:
    ///
    /// - an input that can be written to as well (the pipe it's told things
    ///   through, say), unless it's a device such as a terminal;
    /// - a connection, unless it's to another end of a pair: one that has a
    ///   name was made to something, or by it.
    pub fn check_streams() -> Result<()> {
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: plain data, for which zeroes are a value.
            let mut stat: libc::stat = unsafe { zeroed() };
            // SAFETY: `stat` is valid for writes.
            if unsafe { libc::fstat(fd, &raw mut stat) } != 0 {
                let e = Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EBADF) => continue,
                    _ => return Err(e),
                }
            }
            let fine = match stat.st_mode & libc::S_IFMT {
                libc::S_IFCHR => true,
                libc::S_IFSOCK => unnamed(fd),
                _ if fd == libc::STDIN_FILENO => {
                    // SAFETY: takes nothing more.
                    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                    flags != -1 && flags & libc::O_ACCMODE == libc::O_RDONLY
                }
                _ => true,
            };
            if !fine {
                return Err(Error::from_raw_os_error(libc::EPERM));
            }
        }
        Ok(())
    }

    /// Whether a socket and the one it's connected to, if any, are local and
    /// have no names.
    fn unnamed(fd: libc::c_int) -> bool {
        // SAFETY: plain data, for which zeroes are a value.
        let mut own: libc::sockaddr_un = unsafe { zeroed() };
        // SAFETY: as above.
        let mut peer: libc::sockaddr_un = unsafe { zeroed() };
        let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
        let (mut own_size, mut peer_size) = (size, size);
        // SAFETY: the address is valid for writes of as many bytes as said.
        let has_own = unsafe { libc::getsockname(fd, (&raw mut own).cast(), &raw mut own_size) };
        // SAFETY: as above.
        let has_peer = unsafe { libc::getpeername(fd, (&raw mut peer).cast(), &raw mut peer_size) };
        let connected = match has_peer {
            0 => true,
            _ => match Error::last_os_error().raw_os_error() {
                // It isn't, or not any more.
                Some(libc::ENOTCONN | libc::EINVAL) => false,
                _ => return false,
            },
        };
        let no_name =
            |a: &libc::sockaddr_un| i32::from(a.sun_family) == libc::AF_UNIX && a.sun_path[0] == 0;
        has_own == 0 && no_name(&own) && (!connected || no_name(&peer))
    }

    /// Close all but the standard streams when it becomes another program.
    /// Not before: until then, std tells the parent here if it doesn't.
    pub fn close_the_rest() -> Result<()> {
        let mut bytes = 4096 * size_of::<libc::proc_fdinfo>();
        loop {
            // SAFETY: new memory, wherever there's room.
            let list = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    bytes,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if list == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
            let Ok(room) = libc::c_int::try_from(bytes) else {
                return Err(Error::from_raw_os_error(libc::EMFILE));
            };
            // SAFETY: `list` is valid for writes of `room` bytes.
            let got =
                unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDLISTFDS, 0, list, room) };
            // Something is always open here: what std tells the parent by.
            if got <= 0 {
                return Err(Error::last_os_error());
            }
            if got < room {
                let count = got as usize / size_of::<libc::proc_fdinfo>();
                // SAFETY: the system wrote that many at the start of `list`.
                let open =
                    unsafe { std::slice::from_raw_parts(list.cast::<libc::proc_fdinfo>(), count) };
                return open.iter().try_for_each(|fd| close_on_exec(fd.proc_fd));
            }
            // There may be more.
            // SAFETY: mapped above, and not used any more.
            unsafe { libc::munmap(list, bytes) };
            bytes *= 4;
        }
    }

    fn close_on_exec(fd: libc::c_int) -> Result<()> {
        if fd <= libc::STDERR_FILENO {
            return Ok(());
        }
        // SAFETY: takes nothing more.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags == -1 {
            return Err(Error::last_os_error());
        }
        if flags & libc::FD_CLOEXEC == 0 {
            // SAFETY: takes flags.
            let done = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
            if done == -1 {
                return Err(Error::last_os_error());
            }
        }
        Ok(())
    }
}

/// A sandbox profile (SBPL) being written. Paths are its parameters, never
/// part of its text.
#[derive(Default)]
struct Profile {
    params: Vec<PathBuf>,
}

impl Profile {
    /// Keep a directory's name and its parents stable. A missing directory
    /// may be made, but its parents must already exist.
    fn keep_directory(&mut self, path: &Path) -> String {
        let p = self.param(path);
        format!(
            "(deny file-write-unlink (literal {p}))\n\
             (deny file-write-create file-write-unlink (path-ancestors {p}))\n\
             (deny file-write-create (require-all (literal {p}) (require-not (vnode-type DIRECTORY))))"
        )
    }

    /// The parameter for `path`, as an expression.
    fn param(&mut self, path: &Path) -> String {
        let i = match self.params.iter().position(|p| p == path) {
            Some(i) => i,
            None => {
                self.params.push(path.to_owned());
                self.params.len() - 1
            }
        };
        format!("(param \"P{i}\")")
    }

    fn text(&mut self, sandbox: &Sandbox) -> Result<String, String> {
        // Rules with the depth of their folder. The last rule that matches
        // decides, so deeper ones come later, and at the same depth
        // read-only after writable.
        let mut files: Vec<(usize, String)> = Vec::new();
        // Folders on the way to a read-only path: they stay where they are.
        let mut stay: Vec<String> = Vec::new();
        let depth = |p: &Path| p.components().count();

        for path in &sandbox.writable {
            let (real, links) = resolve(path)?;
            for place in links.iter().chain([&real]) {
                stay.push(self.keep_directory(place));
            }
            let p = self.param(&real);
            files.push((depth(&real), allow_changing(&format!("(subpath {p})"))));
        }
        for path in &sandbox.lanes {
            let (real, links) = resolve(path)?;
            for place in links {
                stay.push(self.keep_directory(&place));
            }
            let p = self.param(&real);
            let state = LANE_STATE.map(|n| n.trim_start_matches('.')).join("|");
            let inside = |pattern: &str| {
                format!("(regex (string-append \"^\" (regex-quote {p}) \"{pattern}\"))")
            };
            files.push((
                depth(&real),
                [
                    deny_changing(&format!("(subpath {p})")),
                    allow_changing(&inside("/[^/]+/")),
                    deny_changing(&inside(&format!("/[^/]+/\\\\.({state})(/|$)"))),
                ]
                .join("\n"),
            ));
            stay.push(format!(
                "(deny file-write-create file-write-unlink (path-ancestors {p}))"
            ));
        }
        for path in &sandbox.programs {
            let (real, links) = resolve(path)?;
            for place in links {
                let p = self.param(&place);
                stay.push(format!("(deny file-write* (literal {p}))"));
                stay.push(self.keep_directory(&place));
            }
            let p = self.param(&real);
            let inside = format!("(regex (string-append \"^\" (regex-quote {p}) \"/[^/]+$\"))");
            files.push((
                depth(&real),
                deny_changing(&format!(
                    "(require-all {inside} (require-not (vnode-type DIRECTORY)))"
                )),
            ));
            stay.push(self.keep_directory(&real));
        }
        for path in &sandbox.read_only {
            let (real, links) = resolve(path)?;
            for place in links.iter().chain([&real]) {
                let p = self.param(place);
                files.push((depth(place), deny_changing(&format!("(subpath {p})"))));
                stay.push(format!(
                    "(deny file-write-create file-write-unlink (path-ancestors {p}))"
                ));
            }
        }
        let mut sockets: Vec<String> = Vec::new();
        for path in &sandbox.no_sockets {
            let (real, links) = resolve(path)?;
            for place in links.iter().chain([&real]) {
                let p = self.param(place);
                files.push((depth(place), deny_changing(&format!("(subpath {p})"))));
                stay.push(format!(
                    "(deny file-write-create file-write-unlink (path-ancestors {p}))"
                ));
            }
            let p = self.param(&real);
            sockets.push(format!("(deny network-outbound (subpath {p}))"));
        }
        for path in &sandbox.sockets {
            let (real, _) = resolve(path)?;
            let p = self.param(&real);
            sockets.push(format!("(allow network-outbound (literal {p}))"));
        }

        files.sort_by_key(|(depth, _)| *depth);
        let files = files.into_iter().map(|(_, rule)| rule);
        let rules: Vec<String> = files.chain(stay).chain(sockets).collect();
        Ok(format!(
            "(version 1)\n(allow default)\n{}{}\n{}",
            FIRST.trim_start(),
            rules.join("\n"),
            ALWAYS.trim_start()
        ))
    }
}

/// Where `path` really is, and the symbolic links on the way there. What
/// doesn't exist is taken as it's written.
fn resolve(path: &Path) -> Result<(PathBuf, Vec<PathBuf>), String> {
    if !path.is_absolute() {
        return Err(format!(
            "the sandbox needs an absolute path, not {}",
            path.display()
        ));
    }
    let parts = |p: &Path| -> Vec<OsString> {
        p.components()
            .map(|c| match c {
                Component::Normal(name) => name.to_owned(),
                other => other.as_os_str().to_owned(),
            })
            .collect()
    };
    let mut rest: VecDeque<OsString> = parts(path).into();
    let mut real = PathBuf::new();
    let mut links = Vec::new();
    while let Some(part) = rest.pop_front() {
        match Path::new(&part).components().next() {
            Some(Component::CurDir) | None => {}
            Some(Component::ParentDir) => {
                real.pop();
            }
            Some(Component::Normal(_)) => {
                real.push(&part);
                let target = match std::fs::read_link(&real) {
                    Ok(target) => target,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::InvalidInput
                                | std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => return Err(format!("resolving {}: {e}", real.display())),
                };
                // More than macOS itself follows: a loop.
                if links.len() >= 40 {
                    return Err(format!("too many symbolic links in {}", path.display()));
                }
                links.push(real.clone());
                real.pop();
                for part in parts(&target).into_iter().rev() {
                    rest.push_front(part);
                }
            }
            // The root.
            Some(_) => real.push(&part),
        }
    }
    Ok((real, links))
}

/// Only the command is inside the sandbox. The fixed outer wrapper owns
/// the exit record, and never evaluates model text itself.
pub fn readonly_background(command: &str, exit: &Path) -> Result<Command, String> {
    if !SUPPORTED {
        return Err(UNSUPPORTED.into());
    }
    let mut child = Command::new("/bin/sh");
    child
        .env_clear()
        .env(
            "PATH",
            "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
        )
        .arg("-c")
        .arg(r#""$0" -p "$1" -- /bin/sh -c "$2"; echo $? > "$3.tmp" && /bin/mv "$3.tmp" "$3""#)
        .arg(SANDBOX_EXEC)
        .arg(
            r#"(version 1)
            (deny default)
            (allow process-fork process-exec file-read* sysctl-read mach-lookup)
            (allow signal (target same-sandbox))
            (allow file-write-data (literal "/dev/null"))
            (deny network*)"#,
        )
        .arg(command)
        .arg(exit);
    Ok(child)
}

#[cfg(all(test, unix))]
mod tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn background_blocks_writes_and_clears_inherited_environment() {
        let tmp = tempfile::tempdir().unwrap();
        let exit = tmp.path().join("exit");
        let result = readonly_background("echo $HOME; echo blocked > should-not-exist", &exit)
            .unwrap()
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert_eq!(result.stdout, b"\n");
        assert!(!tmp.path().join("should-not-exist").exists());
        assert_ne!(std::fs::read_to_string(exit).unwrap().trim(), "0");
    }

    use super::*;

    fn profile(sandbox: &Sandbox) -> (String, Vec<PathBuf>) {
        let mut profile = Profile::default();
        let text = profile.text(sandbox).unwrap();
        (text, profile.params)
    }

    /// The rules for files, with their paths filled in.
    fn rules(sandbox: &Sandbox) -> Vec<String> {
        let (text, params) = profile(sandbox);
        let (_, own) = text.split_once(FIRST).unwrap();
        own.lines()
            .filter(|l| l.contains("file-write"))
            .map(|l| {
                let mut line = l.to_owned();
                for (i, p) in params.iter().enumerate() {
                    line = line.replace(&format!("(param \"P{i}\")"), &p.to_string_lossy());
                }
                line
            })
            .collect()
    }

    /// How changing files in a folder is allowed.
    fn allowed(dir: &str) -> String {
        format!("(allow file-write* (require-all (subpath {dir}) (require-not {SEVERAL_NAMES})))")
    }

    #[test]
    fn an_empty_sandbox_still_has_what_always_holds() {
        let (text, params) = profile(&Sandbox::default());
        assert_eq!(
            text,
            format!(
                "(version 1)\n(allow default)\n{}\n{}",
                &FIRST[1..],
                &ALWAYS[1..]
            )
        );
        assert!(params.is_empty());
        // Signals are denied first, then allowed inside.
        let deny = text.find("(deny signal)").unwrap();
        assert!(deny < text.find("(allow signal (target same-sandbox))").unwrap());
        for rule in ["lsopen", "appleevent-send", "job-creation"] {
            assert!(text.contains(&format!("(deny {rule})")), "{rule}");
        }
    }

    #[test]
    fn the_closest_folder_comes_last() {
        let sandbox = Sandbox {
            writable: vec!["/h/.pons/lanes/r/a".into(), "/h/.pons/general".into()],
            read_only: vec![
                "/h/.pons/general/repo".into(),
                "/h/.pons/lanes/r/a/.git".into(),
                "/h/.pons".into(),
            ],
            ..Default::default()
        };
        let rules = rules(&sandbox);
        let files: Vec<&str> = rules
            .iter()
            .filter(|r| r.starts_with("(allow file-write*") || r.starts_with("(deny file-write*"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            files,
            [
                "(deny file-write* (subpath /h/.pons))",
                &allowed("/h/.pons/general"),
                "(deny file-write* (subpath /h/.pons/general/repo))",
                &allowed("/h/.pons/lanes/r/a"),
                "(deny file-write* (subpath /h/.pons/lanes/r/a/.git))",
            ]
        );
        // After them all, what keeps the way to each where it is.
        let last = rules.iter().rposition(|r| files.contains(&r.as_str()));
        assert!(rules[last.unwrap()..].contains(
            &"(deny file-write-create file-write-unlink (path-ancestors /h/.pons))".to_owned()
        ));
    }

    #[test]
    fn read_only_wins_over_writable() {
        let sandbox = Sandbox {
            writable: vec!["/a/b".into()],
            read_only: vec!["/a/b".into()],
            ..Default::default()
        };
        let rules = rules(&sandbox);
        assert_eq!(
            rules[..4],
            [
                &allowed("/a/b"),
                "(allow file-write-create file-write-unlink (subpath /a/b))",
                "(deny file-write* (subpath /a/b))",
                "(deny file-write-create file-write-unlink (subpath /a/b))",
            ]
        );
    }

    #[test]
    fn a_lane_is_writable_but_for_its_state() {
        let mut sandbox = Sandbox::default();
        sandbox.lane(Path::new("/l/a"));
        let expect = Sandbox {
            writable: vec!["/l/a".into()],
            read_only: vec!["/l/a/.git".into(), "/l/a/.jj".into(), "/l/a/.pons".into()],
            ..Default::default()
        };
        assert_eq!(sandbox, expect);
    }

    #[test]
    fn sockets_are_allowed_after_the_folder_is_denied() {
        let sandbox = Sandbox {
            no_sockets: vec!["/h/.pons".into()],
            sockets: vec!["/h/.pons/run/a.sock".into()],
            ..Default::default()
        };
        let (text, params) = profile(&sandbox);
        assert_eq!(
            params,
            [Path::new("/h/.pons"), Path::new("/h/.pons/run/a.sock")]
        );
        let deny = text.find("(deny network-outbound (subpath (param \"P0\")))");
        let allow = text.find("(allow network-outbound (literal (param \"P1\")))");
        assert!(deny.unwrap() < allow.unwrap(), "{text}");
    }

    #[test]
    fn paths_are_parameters_not_text() {
        let odd = r#"/odd "q" 'q' (x) \ $HOME = [a]* ; é"#;
        let sandbox = Sandbox {
            read_only: vec![odd.into()],
            lanes: vec![odd.into()],
            programs: vec![odd.into()],
            ..Default::default()
        };
        let (text, params) = profile(&sandbox);
        assert!(!text.contains("odd"), "{text}");
        assert_eq!(params, [Path::new(odd)]);
    }

    /// Every rule for a folder has one for making and removing files.
    #[test]
    fn rules_come_in_pairs() {
        let mut sandbox = Sandbox {
            read_only: vec!["/h/.pons".into()],
            writable: vec!["/h/.pons/handoff".into()],
            lanes: vec!["/h/.pons/lanes/r".into()],
            programs: vec!["/h/bin".into()],
            no_sockets: vec!["/h/s".into()],
            ..Default::default()
        };
        sandbox.lane(Path::new("/h/.pons/lanes/s/a"));
        let rules = rules(&sandbox);
        let mut pairs = 0;
        for (i, rule) in rules.iter().enumerate() {
            let Some((verb, files)) = rule.split_once(" file-write* ") else {
                continue;
            };
            let files = files
                .strip_prefix("(require-all ")
                .and_then(|f| f.strip_suffix(&format!(" (require-not {SEVERAL_NAMES})))")))
                .map_or(files.to_owned(), |f| format!("{f})"));
            assert_eq!(
                rules[i + 1],
                format!("{verb} file-write-create file-write-unlink {files}")
            );
            pairs += 1;
        }
        assert_eq!(pairs, 11);
    }

    /// Files that have several names aren't allowed by any rule for a path.
    #[test]
    fn no_rule_allows_changing_a_file_with_several_names() {
        let mut sandbox = Sandbox {
            read_only: vec!["/h/.pons".into()],
            writable: vec!["/h/.pons/handoff".into()],
            lanes: vec!["/h/.pons/lanes/r".into()],
            programs: vec!["/h/bin".into()],
            ..Default::default()
        };
        sandbox.lane(Path::new("/h/.pons/lanes/s/a"));
        let rules = rules(&sandbox);
        let allow: Vec<_> = rules.iter().filter(|r| r.starts_with("(allow")).collect();
        assert_eq!(allow.len(), 6);
        for rule in allow {
            assert!(
                rule.contains(&format!("(require-not {SEVERAL_NAMES})"))
                    || rule.starts_with("(allow file-write-create file-write-unlink "),
                "{rule}"
            );
        }
    }

    #[test]
    fn relative_paths_are_refused() {
        let sandbox = Sandbox {
            read_only: vec!["lanes/a".into()],
            ..Default::default()
        };
        let err = Profile::default().text(&sandbox).unwrap_err();
        assert!(err.contains("absolute path, not lanes/a"), "{err}");
    }

    #[test]
    fn links_are_followed_and_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let t = std::fs::canonicalize(tmp.path()).unwrap();
        let link = |to: &str, at: &str| std::os::unix::fs::symlink(to, t.join(at)).unwrap();
        std::fs::create_dir_all(t.join("dotfiles/config")).unwrap();
        link("dotfiles/config", "config");
        link("config/../zshrc.2", "zshrc");
        link("dotfiles/zshrc", "zshrc.2");

        // A link on the way.
        let (real, links) = resolve(&t.join("config/git")).unwrap();
        assert_eq!(real, t.join("dotfiles/config/git"));
        assert_eq!(links, [t.join("config")]);
        // A link to a link, with `..` in it: from where the first one leads.
        let (real, links) = resolve(&t.join("zshrc")).unwrap();
        assert_eq!(real, t.join("dotfiles/zshrc.2"));
        assert_eq!(links, [t.join("zshrc"), t.join("config")]);
        // Nothing there yet.
        let (real, links) = resolve(&t.join("a/./b/../c")).unwrap();
        assert_eq!((real, links), (t.join("a/c"), vec![]));
        // A loop.
        link("loop", "loop");
        assert!(resolve(&t.join("loop")).unwrap_err().contains("too many"));
    }

    #[test]
    fn inaccessible_paths_are_refused() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("private");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("settings"), "").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o0)).unwrap();
        let path = dir.join("settings");
        let probe = std::fs::read_link(&path);
        let resolved = resolve(&path);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root may still traverse the directory.
        if probe.unwrap_err().kind() == std::io::ErrorKind::PermissionDenied {
            assert!(resolved.unwrap_err().contains("resolving"));
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn refused_where_there_is_no_sandbox() {
        let err = Sandbox::default().command("true").err().unwrap();
        assert!(err.contains("only be run in a sandbox on macOS"), "{err}");
        assert!(Sandbox::default().check().is_err());
    }
}
