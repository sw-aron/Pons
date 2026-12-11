//! Test support shared by every integration test (#111): no test may ever
//! run a real `claude`, `codex` or `gh`, or touch the developer's home.
//!
//! [`isolate`] prepares a `Command` for a `pons`/`ponsd` under test:
//!
//! - `PATH` gets [`fake_bin`] (fakes for `claude`, `codex` and `gh` that log
//!   the call and fail) ahead of the system directories, but behind any
//!   directory of the test's own fakes (anything under the temp dir), so a
//!   test that installs its own fake still gets it;
//! - `HOME` points at an isolated home (with a git identity) unless the test
//!   set one, and `PONS_HOME` at a scratch one unless the test set one (on
//!   Windows also `USERPROFILE`, `PONS_SOCKET` and `PONS_GH`);
//! - `PONS_TAILSCALE_CLI` names one that isn't there unless the test set it,
//!   so no `ponsd` under test finds the developer's tailnet and joins it
//!   (L117);
//! - `PONS_AGENT_DETECT=off` unless the test set it (opt in by setting it);
//! - `PONS_DISK_FAKE` names a fake disk with plenty of room unless the test
//!   set one, so the disk guard never reads the real disk's state (or
//!   refuses a test's agent because the developer's disk is full);
//! - `PONS_TEST_FORBID_REAL_AGENTS=1`, which makes Pons itself refuse to
//!   start an agent CLI that isn't under the temp dir (see
//!   `pons_api::agent_guard`).
//!
//! [`isolate_process`] does the same to the test process's own environment,
//! for the one-test-per-file tests that call `pons-api` in process.
//!
//! [`Reaper`] stops what a test left running from its temp dir (live chats,
//! agents, `pons door`) when it's dropped (#249).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Mirrors `pons_api::agent_guard::FORBID_ENV`.
pub const FORBID_ENV: &str = "PONS_TEST_FORBID_REAL_AGENTS";
/// Set by [`isolate_process`]: the process env is already isolated.
const PROCESS_MARK: &str = "PONS_TESTKIT_PROCESS";

/// The CLIs no test may run for real.
pub const FAKED: [&str; 3] = ["claude", "codex", "gh"];

fn base() -> &'static Path {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        let user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());
        let dir = std::env::temp_dir().join(format!("pons-testkit-{user}"));
        std::fs::create_dir_all(&dir).expect("creating the test kit dir");
        dir
    })
}

/// Write `contents` to `path` atomically (shared by concurrent test
/// processes), skipping it when it's already there.
fn install(path: &Path, contents: &str, mode: u32) {
    if std::fs::read_to_string(path).is_ok_and(|c| c == contents) {
        return;
    }
    let tmp = path.with_extension(format!(
        "tmp-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&tmp, contents).expect("writing a test kit file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
            .expect("chmod a test kit file");
    }
    #[cfg(not(unix))]
    let _ = mode;
    std::fs::rename(&tmp, path).expect("installing a test kit file");
}

/// The log the failing fakes append to (`<name> <args>` per call), unless
/// `$PONS_TESTKIT_LOG` names another.
pub fn calls_log() -> PathBuf {
    base().join("calls.log")
}

fn fake_script(name: &str) -> String {
    format!(
        r#"#!/bin/sh
# pons-testkit: stands in for a real `{name}`, which no test may run (#111).
printf '%s\n' "{name} $*" >> "${{PONS_TESTKIT_LOG:-{log}}}" 2>/dev/null
echo "pons-testkit: a test tried to run {name}; install a fake {name} ahead of $(dirname "$0") on PATH" >&2
exit 97
"#,
        log = calls_log().display()
    )
}

/// The directory of failing fakes for [`FAKED`].
pub fn fake_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let bin = base().join("fake-bin");
        std::fs::create_dir_all(&bin).expect("creating the fake bin dir");
        for name in FAKED {
            install(&bin.join(name), &fake_script(name), 0o755);
        }
        bin
    })
}

/// An isolated `$HOME` with a git identity, shared by tests that don't set
/// their own.
pub fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = base().join("home");
        std::fs::create_dir_all(&home).expect("creating the test home");
        install(
            &home.join(".gitconfig"),
            "[user]\n\tname = Pons Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n",
            0o644,
        );
        home
    })
}

/// The scratch `$PONS_HOME` for tests that don't set their own.
pub fn pons_home() -> PathBuf {
    let dir = base().join("pons-home");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// A fake disk with plenty of room for the disk guard (`PONS_DISK_FAKE`):
/// 500 GB free of 1000 GB, wherever the path.
pub fn roomy_disk() -> PathBuf {
    let file = base().join("roomy-disk.json");
    install(
        &file,
        r#"{"volumes":[{"prefix":"","total":1000000000000,"free":500000000000}]}"#,
        0o644,
    );
    file
}

/// A Tailscale CLI that doesn't exist.
fn no_tailscale() -> PathBuf {
    base().join("no-tailscale")
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `path` with [`fake_bin`] inserted before its first directory that isn't
/// under the temp dir (the test's own fakes stay ahead of it). Unchanged if
/// the fakes are already on it: whoever put them there chose the order.
fn with_fakes(path: &OsStr) -> String {
    let fakes = canonical(fake_bin());
    let dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
    if dirs.iter().any(|d| canonical(d) == fakes) {
        return path.to_string_lossy().into_owned();
    }
    let tmp = std::env::temp_dir();
    let tmp_canonical = canonical(&tmp);
    // Compare both spellings: a dir that doesn't exist yet can't be
    // canonicalized, and the temp dir itself often sits behind a symlink
    // (`/var` -> `/private/var` on macOS).
    let under_tmp = |d: &PathBuf| d.starts_with(&tmp) || canonical(d).starts_with(&tmp_canonical);
    let at = dirs
        .iter()
        .position(|d| d.as_os_str().is_empty() || !under_tmp(d))
        .unwrap_or(dirs.len());
    join(
        dirs[..at]
            .iter()
            .chain([&fake_bin().to_path_buf()])
            .chain(&dirs[at..]),
    )
}

fn join<'a>(dirs: impl IntoIterator<Item = &'a PathBuf>) -> String {
    std::env::join_paths(dirs)
        .expect("joining PATH")
        .to_string_lossy()
        .into_owned()
}

/// `dirs` (the test's own fakes, wherever they are), then [`fake_bin`], then
/// the inherited PATH.
pub fn path_with(dirs: &[&Path]) -> String {
    let fakes = canonical(fake_bin());
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut all: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    all.push(fake_bin().to_path_buf());
    all.extend(std::env::split_paths(&inherited).filter(|d| canonical(d) != fakes));
    join(&all)
}

/// The PATH for a test that installs no fakes of its own.
pub fn base_path() -> String {
    path_with(&[])
}

fn explicit(cmd: &Command, key: &str) -> Option<Option<OsString>> {
    cmd.get_envs()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.map(OsStr::to_os_string))
}

fn process_isolated() -> bool {
    std::env::var_os(PROCESS_MARK).is_some()
}

/// What `HOME` and the fakes on `PATH` do elsewhere: the home directory is
/// `%USERPROFILE%`, ponsd's pipe isn't in it, and Windows doesn't run the
/// fakes' `sh` scripts, so `gh` would be the real one.
#[cfg(windows)]
fn windows_env() -> [(&'static str, PathBuf); 3] {
    [
        ("USERPROFILE", home().to_path_buf()),
        ("PONS_SOCKET", home().join("ponsd.sock")),
        ("PONS_GH", fake_bin().join("gh")),
    ]
}

/// Isolate `cmd` (see the crate docs). Settings the test made on `cmd`
/// win, except that `PATH` always gets the fakes.
pub fn isolate(cmd: &mut Command) -> &mut Command {
    let path = match explicit(cmd, "PATH") {
        Some(Some(p)) => p,
        _ => std::env::var_os("PATH").unwrap_or_default(),
    };
    cmd.env("PATH", with_fakes(&path));
    if explicit(cmd, "HOME").is_none() {
        cmd.env("HOME", home());
    }
    #[cfg(windows)]
    for (key, value) in windows_env() {
        if explicit(cmd, key).is_none() {
            cmd.env(key, value);
        }
    }
    if explicit(cmd, "PONS_HOME").is_none() && !process_isolated() {
        cmd.env("PONS_HOME", pons_home());
    }
    if explicit(cmd, "PONS_TAILSCALE_CLI").is_none() && !process_isolated() {
        cmd.env("PONS_TAILSCALE_CLI", no_tailscale());
    }
    if explicit(cmd, "PONS_AGENT_DETECT").is_none() && !process_isolated() {
        cmd.env("PONS_AGENT_DETECT", "off");
    }
    if explicit(cmd, FORBID_ENV).is_none() {
        cmd.env(FORBID_ENV, "1");
    }
    if explicit(cmd, "PONS_DISK_FAKE").is_none() && !process_isolated() {
        cmd.env("PONS_DISK_FAKE", roomy_disk());
    }
    cmd
}

/// A `Command` for `program`, already [`isolate`]d.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    isolate(&mut cmd);
    cmd
}

/// Isolate the test process's own environment, for tests that call
/// `pons-api` in process (and spawn children that inherit it). Call it
/// first; set your own `PONS_HOME` (and `PONS_AGENT_DETECT`, to opt in to
/// detection) after it.
///
/// # Safety
///
/// Like `std::env::set_var`: no other thread may read or write the
/// environment meanwhile. Call it at the start of a one-test-per-file test.
pub unsafe fn isolate_process() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // SAFETY: the caller guarantees no concurrent env access.
    unsafe {
        std::env::set_var("PATH", with_fakes(&path));
        std::env::set_var("HOME", home());
        #[cfg(windows)]
        for (key, value) in windows_env() {
            std::env::set_var(key, value);
        }
        std::env::set_var("PONS_HOME", pons_home());
        std::env::set_var("PONS_AGENT_DETECT", "off");
        std::env::set_var("PONS_TAILSCALE_CLI", no_tailscale());
        std::env::set_var(FORBID_ENV, "1");
        std::env::set_var("PONS_DISK_FAKE", roomy_disk());
        std::env::set_var(PROCESS_MARK, "1");
    }
}

/// Kills, when dropped, the process groups of processes still running from a
/// test's temp dir (#249): live chat and agent wrappers, the fake `claude`
/// under them, a sandboxed run's `pons door`. Pons starts those in their own
/// process groups so they outlive the runner, which also lets them outlive
/// the test. Hold one in the struct that owns the temp dir, declared before
/// the `TempDir` so it runs first. The test process's own group is never
/// touched. A no-op on Windows.
pub struct Reaper {
    dir: PathBuf,
}

impl Reaper {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        reap(&self.dir);
    }
}

/// A process still running from a test's temp dir.
#[derive(Debug, Clone)]
pub struct Leftover {
    pub pid: u32,
    pub pgid: u32,
    pub command: String,
}

/// The spellings of `dir` a command line may use (`/var/...` and
/// `/private/var/...` on macOS).
fn spellings(dir: &Path) -> Vec<String> {
    let mut all = vec![dir.to_string_lossy().into_owned()];
    let canonical = canonical(dir).to_string_lossy().into_owned();
    if !all.contains(&canonical) {
        all.push(canonical);
    }
    if let Some(rest) = all[0].strip_prefix("/private") {
        all.push(rest.to_owned());
    }
    all.retain(|s| s.len() > 1);
    all
}

/// Whether `command` names `dir` (or something under it), not just a path
/// that starts with the same characters.
fn mentions(command: &str, dirs: &[String]) -> bool {
    dirs.iter().any(|dir| {
        command.match_indices(dir.as_str()).any(|(at, _)| {
            command[at + dir.len()..]
                .chars()
                .next()
                .is_none_or(|c| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
        })
    })
}

/// Processes, other than this test process and its own group, whose command
/// line names `dir` or something under it.
#[cfg(unix)]
pub fn leftovers(dir: &Path) -> Vec<Leftover> {
    let dirs = spellings(dir);
    let Ok(out) = Command::new("ps")
        .args(["-axww", "-o", "pid=,pgid=,command="])
        .output()
    else {
        return Vec::new();
    };
    let me = std::process::id();
    let text = String::from_utf8_lossy(&out.stdout);
    let all: Vec<Leftover> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.trim_start().splitn(2, char::is_whitespace);
            let pid = parts.next()?.parse().ok()?;
            let rest = parts.next()?.trim_start();
            let mut parts = rest.splitn(2, char::is_whitespace);
            let pgid = parts.next()?.parse().ok()?;
            let command = parts.next().unwrap_or("").trim_start().to_owned();
            Some(Leftover { pid, pgid, command })
        })
        .collect();
    let my_group = all.iter().find(|p| p.pid == me).map(|p| p.pgid);
    all.into_iter()
        .filter(|p| p.pid != me && Some(p.pgid) != my_group && p.pgid > 1)
        .filter(|p| mentions(&p.command, &dirs))
        .collect()
}

#[cfg(not(unix))]
pub fn leftovers(_dir: &Path) -> Vec<Leftover> {
    Vec::new()
}

/// Kill the process groups of [`leftovers`] from `dir`: `TERM`, then `KILL`
/// for any still there after two seconds.
#[cfg(unix)]
pub fn reap(dir: &Path) {
    let signal = |name: &str, found: &[Leftover]| {
        let mut groups: Vec<u32> = found.iter().map(|p| p.pgid).collect();
        groups.sort_unstable();
        groups.dedup();
        for group in groups {
            let _ = Command::new("kill")
                .args([name, "--", &format!("-{group}")])
                .stderr(std::process::Stdio::null())
                .status();
        }
    };
    let found = leftovers(dir);
    if found.is_empty() {
        return;
    }
    signal("-TERM", &found);
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if leftovers(dir).is_empty() {
            return;
        }
    }
    signal("-KILL", &leftovers(dir));
}

#[cfg(not(unix))]
pub fn reap(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fakes_go_behind_test_dirs_and_ahead_of_the_system() {
        let tmp = std::env::temp_dir().join("pons-testkit-unit-own-bin");
        let path = std::env::join_paths([tmp.as_path(), Path::new("/usr/bin")]).unwrap();
        let got: Vec<PathBuf> = std::env::split_paths(&with_fakes(&path)).collect();
        assert_eq!(got, vec![tmp, fake_bin().to_path_buf(), "/usr/bin".into()]);
        // Already there: left alone.
        let once = with_fakes(&path);
        assert_eq!(with_fakes(OsStr::new(&once)), once);
        // path_with keeps the given dirs first, even outside the temp dir.
        let got: Vec<PathBuf> =
            std::env::split_paths(&path_with(&[Path::new("/opt/own")])).collect();
        assert_eq!(
            got[..2],
            [PathBuf::from("/opt/own"), fake_bin().to_path_buf()]
        );
    }

    /// Windows doesn't run scripts: there a fake just fails to start.
    #[cfg(unix)]
    #[test]
    fn a_faked_cli_fails_and_is_logged() {
        let log =
            std::env::temp_dir().join(format!("pons-testkit-unit-{}.log", std::process::id()));
        let out = Command::new(fake_bin().join("codex"))
            .arg("exec")
            .env("PONS_TESTKIT_LOG", &log)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(97));
        assert!(String::from_utf8_lossy(&out.stderr).contains("tried to run codex"));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "codex exec\n");
        let _ = std::fs::remove_file(log);
    }

    #[test]
    fn a_dir_is_named_only_as_itself_or_a_parent() {
        let dirs = vec!["/tmp/.tmpAbc".to_owned()];
        assert!(mentions("/bin/sh /tmp/.tmpAbc/bin/claude -p", &dirs));
        assert!(mentions("pons door --socket /tmp/.tmpAbc", &dirs));
        assert!(!mentions("/bin/sh /tmp/.tmpAbcd/bin/claude", &dirs));
        assert!(!mentions("/bin/sh /other/bin/claude", &dirs));
    }

    /// A process started in its own group from the temp dir goes, with the
    /// rest of its group.
    #[cfg(unix)]
    #[test]
    fn a_reaper_stops_what_runs_from_its_dir() {
        use std::os::unix::process::CommandExt as _;
        let dir = base().join(format!("reaper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("forever.sh");
        install(&script, "#!/bin/sh\nsleep 600 &\nwait\n", 0o755);
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("\"$0\"; :")
            .arg(&script)
            .process_group(0)
            .spawn()
            .unwrap();
        for _ in 0..50 {
            if !leftovers(&dir).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!leftovers(&dir).is_empty(), "the script runs");
        drop(Reaper::new(&dir));
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        assert!(!child.wait().unwrap().success(), "its group was killed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn isolate_keeps_what_the_test_set() {
        let mut cmd = Command::new("true");
        cmd.env("HOME", "/somewhere").env("PONS_AGENT_DETECT", "on");
        isolate(&mut cmd);
        assert_eq!(explicit(&cmd, "HOME"), Some(Some("/somewhere".into())));
        assert_eq!(explicit(&cmd, "PONS_AGENT_DETECT"), Some(Some("on".into())));
        assert_eq!(explicit(&cmd, FORBID_ENV), Some(Some("1".into())));
        let path = explicit(&cmd, "PATH").unwrap().unwrap();
        assert!(std::env::split_paths(&path).any(|d| d == fake_bin()));
    }
}
