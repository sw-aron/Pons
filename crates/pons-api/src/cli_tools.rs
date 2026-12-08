//! The command line tools bundled inside Pons.app (`Contents/MacOS/pons` and
//! `ponsd`): which `pons` a person has, whether it's ours, whether it's older,
//! and linking it onto PATH. The app's "Command line tools" card and its
//! first-run step use this; see "Bundled command line tools" in docs/SPEC.md.
//!
//! The link is a symlink into the app bundle, so an app auto-update updates
//! the CLI too. A `pons` that isn't a link into a Pons.app (say
//! `~/.cargo/bin/pons`) is the person's own: shown, never replaced.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

/// Colon-separated directories to link `pons` into, in order of preference
/// (default `/usr/local/bin`, `/opt/homebrew/bin`, then `~/.local/bin`). For tests.
pub const LINK_DIRS_ENV: &str = "PONS_CLI_LINK_DIRS";

/// Overrides where the bundled binaries are (for trying the flow with a
/// fake bundle, and for tests).
pub const BUNDLED_DIR_ENV: &str = "PONS_BUNDLED_BIN_DIR";

/// Ends the one line Pons adds to a shell profile, so it can find (and
/// remove) exactly that line again.
pub const PROFILE_MARKER: &str = "# added by Pons: command line tools";

/// Who a `pons` on disk belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    /// It is (or links to) the binary bundled in this app.
    ThisApp,
    /// It links into another copy of Pons.app.
    OtherApp,
    /// Anything else: the person's own build, Homebrew, cargo install.
    Foreign,
}

#[derive(Clone, Debug, Serialize)]
pub struct Bundled {
    pub dir: PathBuf,
    pub pons: PathBuf,
    pub ponsd: PathBuf,
    pub version: Option<String>,
    /// Inside a `.app` (false in `tauri dev`, where it's `target/debug`).
    pub in_app_bundle: bool,
    /// A `.app` running from somewhere other than an Applications folder
    /// (Downloads, a mounted disk image): a link into it breaks once it moves.
    pub outside_applications: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Installed {
    /// The first `pons` on PATH.
    pub path: PathBuf,
    /// Where it really is, with symlinks resolved.
    pub target: PathBuf,
    pub version: Option<String>,
    pub owner: Owner,
}

/// Where "Install" would put the link.
#[derive(Clone, Debug, Serialize)]
pub struct LinkPlan {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub on_path: bool,
    /// What's at `path` now, if anything.
    pub existing: Option<Owner>,
    /// Shown when `dir` isn't on PATH: what Install will do about it.
    pub path_hint: Option<String>,
    /// The shell profile Install adds `dir` to when it isn't on PATH.
    pub profile: Option<PathBuf>,
}

/// What the app should offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Advice {
    /// This build has no bundled binaries (`tauri dev` without sidecars).
    NoBundle,
    /// No `pons` on PATH.
    Install,
    /// `pons` links into another copy of Pons.app that is older.
    Update,
    /// `pons` links into another copy of Pons.app (not older): offer to point it here.
    Relink,
    /// The person's own `pons`, older than the bundled one: show it, offer.
    ForeignOlder,
    /// The person's own `pons`, not older: nothing to do.
    Foreign,
    UpToDate,
}

/// A different `pons` that comes first on PATH, ahead of the one linked to
/// this app: typing `pons` runs it, not ours.
#[derive(Clone, Debug, Serialize)]
pub struct Shadow {
    /// The `pons` that wins.
    pub path: PathBuf,
    pub version: Option<String>,
    pub owner: Owner,
    /// The `pons` linked to this app that loses.
    pub ours: PathBuf,
    /// Commands that would remove it, best first (copyable as they are).
    pub fix: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CliStatus {
    pub bundled: Option<Bundled>,
    pub installed: Option<Installed>,
    pub link: Option<LinkPlan>,
    pub advice: Advice,
    pub shadow: Option<Shadow>,
    /// The shell profile holding the PATH line Pons added, if any.
    pub profile_line: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LinkOutcome {
    pub path: PathBuf,
    pub target: PathBuf,
    pub on_path: bool,
    /// Another `pons` earlier on PATH that wins over the new link.
    pub shadowed_by: Option<PathBuf>,
    pub path_hint: Option<String>,
    /// The shell profile line that puts the link's directory on PATH, when
    /// it wasn't on the login shell's PATH.
    pub profile: Option<ProfileEdit>,
    /// `pons` works in a new terminal window, not in ones already open.
    pub new_terminal: bool,
    pub message: String,
}

/// The PATH line in a shell profile.
#[derive(Clone, Debug, Serialize)]
pub struct ProfileEdit {
    pub profile: PathBuf,
    pub line: String,
    /// False when the profile already put the directory on PATH (a line of
    /// ours or the person's own); then nothing was written.
    pub added: bool,
}

/// What Uninstall removed.
#[derive(Clone, Debug, Serialize)]
pub struct UninstallOutcome {
    /// Links into a Pons app that were removed.
    pub removed: Vec<PathBuf>,
    /// Profiles the Pons PATH line was removed from.
    pub profiles: Vec<PathBuf>,
    pub message: String,
}

/// `major.minor.patch` from `pons 0.2.1`, `v0.2.1` or `0.2.1-beta`.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let word = text.split_whitespace().last()?;
    let word = word.strip_prefix('v').unwrap_or(word);
    let core = word.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let major = parts.next()??;
    let minor = parts.next().unwrap_or(Some(0))?;
    let patch = parts.next().unwrap_or(Some(0))?;
    Some((major, minor, patch))
}

/// Compare two version strings; None when either doesn't parse.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_version(a)?.cmp(&parse_version(b)?))
}

/// Whether `installed` is older than `bundled` (false when unknown).
pub fn is_older(installed: Option<&str>, bundled: Option<&str>) -> bool {
    matches!(
        (installed, bundled),
        (Some(i), Some(b)) if compare_versions(i, b) == Some(Ordering::Less)
    )
}

fn canonical(path: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            m.is_file()
        }
    })
}

/// The first executable `name` in `path_env` (a PATH value).
pub fn which(name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        pons_platform::process::find_on_path(name.as_ref(), path_env)
    }
    #[cfg(not(windows))]
    std::env::split_paths(path_env?)
        .map(|dir| dir.join(name))
        .find(|file| is_executable(file))
}

/// Every executable `name` in `path_env`, in PATH order (duplicates that
/// resolve to the same file once).
pub fn which_all(name: &str, path_env: Option<&OsStr>) -> Vec<PathBuf> {
    let Some(path_env) = path_env else {
        return Vec::new();
    };
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for file in std::env::split_paths(path_env).map(|dir| dir.join(name)) {
        if !is_executable(&file) {
            continue;
        }
        let real = canonical(&file);
        let entry = file.parent().map(canonical);
        if seen.contains(&(real.clone(), entry.clone())) {
            continue;
        }
        seen.push((real, entry));
        out.push(file);
    }
    out
}

fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-~+".contains(c))
    {
        s.into_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The commands that remove a shadowing `pons`: `cargo uninstall pons-cli`
/// for a cargo install, else deleting the file (or link) itself.
pub fn shadow_fix(path: &Path) -> Vec<String> {
    let mut fix = Vec::new();
    let in_cargo_bin = path
        .parent()
        .is_some_and(|d| d.ends_with(".cargo/bin") || d.ends_with("cargo/bin"));
    if in_cargo_bin {
        fix.push("cargo uninstall pons-cli".to_owned());
    }
    fix.push(format!("rm {}", shell_quote(path)));
    fix
}

/// A `pons` earlier on PATH than the one linked to this app, if any.
pub fn path_shadow(path_env: Option<&OsStr>, bundled_dir: Option<&Path>) -> Option<Shadow> {
    let bundled_dir = bundled_dir?;
    let all = which_all("pons", path_env);
    let ours_at = all
        .iter()
        .position(|p| owner_of(p, Some(bundled_dir)) == Owner::ThisApp)?;
    let first = all.first()?;
    if ours_at == 0 {
        return None;
    }
    Some(Shadow {
        version: binary_version(first),
        owner: owner_of(first, Some(bundled_dir)),
        ours: all[ours_at].clone(),
        fix: shadow_fix(first),
        path: first.clone(),
    })
}

/// Whether `dir` is one of the entries of `path_env`.
pub fn dir_on_path(dir: &Path, path_env: Option<&OsStr>) -> bool {
    let Some(path_env) = path_env else {
        return false;
    };
    let want = canonical(dir);
    std::env::split_paths(path_env).any(|d| d == dir || canonical(&d) == want)
}

/// Who `path` belongs to, given the bundled binaries' directory.
pub fn owner_of(path: &Path, bundled_dir: Option<&Path>) -> Owner {
    let real = canonical(path);
    if let Some(dir) = bundled_dir
        && real.parent() == Some(canonical(dir).as_path())
    {
        return Owner::ThisApp;
    }
    let s = real.to_string_lossy();
    if s.contains(".app/Contents/MacOS/") || s.contains(".app/Contents/Resources/") {
        Owner::OtherApp
    } else {
        Owner::Foreign
    }
}

/// `<binary> --version`, e.g. `0.2.1` (None if it doesn't run).
pub fn binary_version(binary: &Path) -> Option<String> {
    let out = output_retrying_busy(Command::new(binary).arg("--version")).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (a, b, c) = parse_version(text.trim())?;
    Some(format!("{a}.{b}.{c}"))
}

/// `command.output()`, retried a few times on ETXTBSY ("text file busy").
/// A freshly written script can't be executed while any process still holds
/// a write fd to it, and a thread forking (another test, a daemon spawning
/// work) briefly copies that fd into its child until the child execs.
pub fn output_retrying_busy(command: &mut Command) -> std::io::Result<std::process::Output> {
    let mut tries = 0;
    loop {
        match command.output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(25 * tries));
            }
            other => return other,
        }
    }
}

/// The bundled binaries in `dir`, if both are there.
pub fn bundled_in(dir: &Path) -> Option<Bundled> {
    let pons = dir.join("pons");
    let ponsd = dir.join("ponsd");
    if !is_executable(&pons) || !is_executable(&ponsd) {
        return None;
    }
    let in_app_bundle = dir.to_string_lossy().contains(".app/Contents/");
    Some(Bundled {
        dir: dir.to_path_buf(),
        version: binary_version(&pons),
        in_app_bundle,
        outside_applications: in_app_bundle && !in_applications(dir),
        pons,
        ponsd,
    })
}

/// Whether `dir` is inside `/Applications` or `~/Applications`.
pub fn in_applications(dir: &Path) -> bool {
    dir.components().any(|c| c.as_os_str() == "Applications") && !dir.starts_with("/Volumes")
}

/// Where to link `pons`: `$PONS_CLI_LINK_DIRS`, else `/usr/local/bin`,
/// `/opt/homebrew/bin` (Homebrew on Apple silicon, usually writable and on
/// PATH) and `~/.local/bin`.
pub fn link_dirs() -> Vec<PathBuf> {
    if let Some(dirs) = std::env::var_os(LINK_DIRS_ENV) {
        return std::env::split_paths(&dirs).collect();
    }
    let mut dirs = vec![
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/bin"));
    }
    dirs
}

/// The directory holding the running executable (`Contents/MacOS` in the
/// app bundle; for `pons`, symlinks resolved), or `$PONS_BUNDLED_BIN_DIR`.
pub fn bundled_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(BUNDLED_DIR_ENV) {
        return Some(PathBuf::from(dir));
    }
    let exe = std::env::current_exe().ok()?;
    let exe = pons_platform::paths::canonicalize(&exe).unwrap_or(exe);
    exe.parent().map(PathBuf::from)
}

/// Whether we can create files in `dir` (or create `dir` itself) without
/// asking for a password. Probes by creating a file, which is what counts.
pub fn writable(dir: &Path) -> bool {
    let mut probe_dir = dir;
    while !probe_dir.exists() {
        match probe_dir.parent() {
            Some(parent) => probe_dir = parent,
            None => return false,
        }
    }
    let probe = probe_dir.join(format!(".pons-write-probe-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// The person's shell, home and config directories: where the login PATH
/// comes from and which profile gets the PATH line.
#[derive(Clone, Debug)]
pub struct ShellEnv {
    /// `$SHELL` (default `/bin/zsh`).
    pub shell: PathBuf,
    pub home: PathBuf,
    /// `$ZDOTDIR`: where zsh reads `.zprofile` from.
    pub zdotdir: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME` (default `~/.config`): fish reads `fish/conf.d` there.
    pub config_home: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
    /// sh, dash, ksh, …: `~/.profile`.
    Other,
}

impl ShellEnv {
    /// From this process's environment; None without `$HOME`.
    pub fn from_env() -> Option<Self> {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        Some(Self {
            shell: var("SHELL")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/bin/zsh")),
            home: var("HOME").map(PathBuf::from)?,
            zdotdir: var("ZDOTDIR").map(PathBuf::from),
            config_home: var("XDG_CONFIG_HOME").map(PathBuf::from),
        })
    }

    pub fn kind(&self) -> ShellKind {
        match self.shell.file_name().and_then(OsStr::to_str) {
            Some("zsh") => ShellKind::Zsh,
            Some("bash") => ShellKind::Bash,
            Some("fish") => ShellKind::Fish,
            _ => ShellKind::Other,
        }
    }

    fn fish_conf(&self) -> PathBuf {
        self.config_home
            .clone()
            .unwrap_or_else(|| self.home.join(".config"))
            .join("fish/conf.d/pons.fish")
    }

    /// The login profile the PATH line goes in: `~/.zprofile` for zsh;
    /// for bash the login file bash actually reads (`~/.bash_profile`,
    /// `~/.bash_login`, then `~/.profile`; creating `~/.bash_profile` when
    /// only `~/.profile` exists would hide it); a file of its own in fish's
    /// `conf.d`; `~/.profile` for anything else.
    pub fn profile(&self) -> PathBuf {
        match self.kind() {
            ShellKind::Zsh => self
                .zdotdir
                .as_deref()
                .unwrap_or(&self.home)
                .join(".zprofile"),
            ShellKind::Bash => [".bash_profile", ".bash_login", ".profile"]
                .iter()
                .map(|f| self.home.join(f))
                .find(|p| p.exists())
                .unwrap_or_else(|| self.home.join(".bash_profile")),
            ShellKind::Fish => self.fish_conf(),
            ShellKind::Other => self.home.join(".profile"),
        }
    }

    /// Every file a Pons PATH line may be in (for uninstall and status).
    fn all_profiles(&self) -> Vec<PathBuf> {
        let mut all = vec![
            self.zdotdir
                .as_deref()
                .unwrap_or(&self.home)
                .join(".zprofile"),
            self.home.join(".zprofile"),
            self.home.join(".bash_profile"),
            self.home.join(".bash_login"),
            self.home.join(".profile"),
            self.fish_conf(),
        ];
        all.dedup();
        all
    }

    /// `~/.zprofile` for messages.
    pub fn tilde(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }

    /// `dir` as the profile line spells it: `$HOME/.local/bin` under home.
    fn spell(&self, dir: &Path) -> String {
        match dir.strip_prefix(&self.home) {
            Ok(rest) => format!("$HOME/{}", rest.display()),
            Err(_) => dir.display().to_string(),
        }
    }

    /// The marked line that puts `dir` on PATH, in this shell's syntax.
    pub fn path_line(&self, dir: &Path) -> String {
        let d = self.spell(dir);
        match self.kind() {
            ShellKind::Fish => {
                format!("contains -- \"{d}\" $PATH; or set -gx PATH \"{d}\" $PATH {PROFILE_MARKER}")
            }
            _ => format!("export PATH=\"{d}:$PATH\" {PROFILE_MARKER}"),
        }
    }
}

/// Run the login shell (`$SHELL -lc`) and return its PATH, which is what a
/// new terminal gets; the app's own PATH differs (Finder starts apps with a
/// minimal one). None if the shell fails or takes over 5 seconds.
pub fn login_path(shell: &ShellEnv) -> Option<OsString> {
    let mut child = Command::new(&shell.shell)
        .args(["-lc", "printf %s \"$PATH\""])
        .env("HOME", &shell.home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !path.is_empty()).then(|| OsString::from(path))
}

/// The login shell's PATH, else this process's.
pub fn login_path_or_env(shell: Option<&ShellEnv>) -> Option<OsString> {
    shell
        .and_then(login_path)
        .or_else(|| std::env::var_os("PATH"))
}

/// Whether `text` (a profile) already has a live line that puts `dir` on
/// PATH, however it's spelled: ours, or the person's own
/// (`export PATH="$HOME/.local/bin:$PATH"`, `~/.local/bin`, the absolute path,
/// `fish_add_path`).
pub fn profile_adds(text: &str, dir: &Path, home: &Path) -> bool {
    let abs = dir.display().to_string();
    let mut spellings = vec![abs.clone()];
    if let Ok(rest) = dir.strip_prefix(home) {
        let rest = rest.display().to_string();
        spellings.extend([
            format!("$HOME/{rest}"),
            format!("${{HOME}}/{rest}"),
            format!("~/{rest}"),
        ]);
    }
    let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || "_-./".contains(c)));
    text.lines().map(str::trim).any(|line| {
        if line.starts_with('#') || !(line.contains("PATH") || line.contains("fish_add_path")) {
            return false;
        }
        spellings.iter().any(|sp| {
            line.match_indices(sp.as_str()).any(|(at, _)| {
                let next = line[at + sp.len()..].chars().next();
                let next = if next == Some('/') {
                    line[at + sp.len() + 1..].chars().next()
                } else {
                    next
                };
                boundary(next)
            })
        })
    })
}

/// Make sure the shell's login profile puts `dir` on PATH: add one marked
/// line unless the profile already does (never twice).
pub fn ensure_profile_line(shell: &ShellEnv, dir: &Path) -> Result<ProfileEdit, String> {
    use std::io::Write as _;
    let profile = shell.profile();
    let line = shell.path_line(dir);
    let text = match std::fs::read_to_string(&profile) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("reading {}: {e}", profile.display())),
    };
    if profile_adds(&text, dir, &shell.home) {
        return Ok(ProfileEdit {
            profile,
            line,
            added: false,
        });
    }
    if let Some(parent) = profile.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    // Append (not rewrite-and-rename) so a profile that's a symlink into a
    // dotfiles repo stays one.
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&profile)
        .map_err(|e| format!("opening {}: {e}", profile.display()))?;
    let lead = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    writeln!(file, "{lead}{line}").map_err(|e| format!("writing {}: {e}", profile.display()))?;
    Ok(ProfileEdit {
        profile,
        line,
        added: true,
    })
}

/// The first profile holding a Pons PATH line.
pub fn profile_with_line(shell: &ShellEnv) -> Option<PathBuf> {
    shell.all_profiles().into_iter().find(|p| {
        std::fs::read_to_string(p).is_ok_and(|t| t.lines().any(|l| l.contains(PROFILE_MARKER)))
    })
}

/// Remove every Pons PATH line (only lines with [`PROFILE_MARKER`]; the
/// person's own lines stay). A fish `conf.d/pons.fish` left empty is deleted.
/// Returns the profiles changed.
pub fn remove_profile_lines(shell: &ShellEnv) -> Result<Vec<PathBuf>, String> {
    let mut changed = Vec::new();
    for profile in shell.all_profiles() {
        let Ok(text) = std::fs::read_to_string(&profile) else {
            continue;
        };
        if !text.lines().any(|l| l.contains(PROFILE_MARKER)) {
            continue;
        }
        let kept: String = text
            .split_inclusive('\n')
            .filter(|l| !l.contains(PROFILE_MARKER))
            .collect();
        let result = if kept.trim().is_empty() && profile == shell.fish_conf() {
            std::fs::remove_file(&profile)
        } else {
            std::fs::write(&profile, kept)
        };
        result.map_err(|e| format!("updating {}: {e}", profile.display()))?;
        changed.push(profile);
    }
    Ok(changed)
}

fn path_hint(dir: &Path, shell: Option<&ShellEnv>) -> String {
    match shell {
        Some(shell) => format!(
            "{} isn't on your PATH yet. Install adds it in {} (one line, removed on uninstall).",
            dir.display(),
            shell.tilde(&shell.profile())
        ),
        None => format!(
            "{} isn't on your PATH. Add it in your shell profile: export PATH=\"{}:$PATH\"",
            dir.display(),
            dir.display()
        ),
    }
}

/// Pick the link directory: the first writable one on PATH; else the first
/// writable one under the home directory (Install then adds it to PATH in
/// the shell profile), else the first writable one.
pub fn plan_link(
    dirs: &[PathBuf],
    path_env: Option<&OsStr>,
    bundled_dir: Option<&Path>,
    shell: Option<&ShellEnv>,
) -> Option<LinkPlan> {
    let usable: Vec<&PathBuf> = dirs.iter().filter(|d| writable(d)).collect();
    let dir = usable
        .iter()
        .find(|d| dir_on_path(d, path_env))
        .or_else(|| {
            usable
                .iter()
                .find(|d| shell.is_some_and(|s| d.starts_with(&s.home)))
        })
        .or_else(|| usable.first())?;
    let path = dir.join("pons");
    let on_path = dir_on_path(dir, path_env);
    Some(LinkPlan {
        existing: std::fs::symlink_metadata(&path)
            .is_ok()
            .then(|| owner_of(&path, bundled_dir)),
        path_hint: (!on_path).then(|| path_hint(dir, shell)),
        profile: (!on_path).then(|| shell.map(ShellEnv::profile)).flatten(),
        dir: dir.to_path_buf(),
        path,
        on_path,
    })
}

/// What to offer, from what's bundled and what's installed.
pub fn advise(bundled: Option<&Bundled>, installed: Option<&Installed>) -> Advice {
    let Some(bundled) = bundled else {
        return Advice::NoBundle;
    };
    let Some(installed) = installed else {
        return Advice::Install;
    };
    let older = is_older(installed.version.as_deref(), bundled.version.as_deref());
    match installed.owner {
        Owner::ThisApp => Advice::UpToDate,
        Owner::OtherApp if older => Advice::Update,
        Owner::OtherApp => Advice::Relink,
        Owner::Foreign if older => Advice::ForeignOlder,
        Owner::Foreign => Advice::Foreign,
    }
}

/// The full picture for the app, with `bundled_dir` the directory holding
/// the app's own executable and `path_env` the login shell's PATH.
/// `dirs` are the candidate link directories ([`link_dirs`]).
pub fn status(
    bundled_dir: Option<&Path>,
    path_env: Option<&OsStr>,
    shell: Option<&ShellEnv>,
    dirs: &[PathBuf],
) -> CliStatus {
    let bundled = bundled_dir.and_then(bundled_in);
    let bundled_dir = bundled.as_ref().map(|b| b.dir.as_path());
    let installed = which("pons", path_env).map(|path| Installed {
        target: canonical(&path),
        version: binary_version(&path),
        owner: owner_of(&path, bundled_dir),
        path,
    });
    let link = bundled
        .as_ref()
        .and_then(|_| plan_link(dirs, path_env, bundled_dir, shell));
    CliStatus {
        advice: advise(bundled.as_ref(), installed.as_ref()),
        shadow: path_shadow(path_env, bundled_dir),
        profile_line: shell.and_then(profile_with_line),
        bundled,
        installed,
        link,
    }
}

/// Link `link` to the bundled `pons`. Replaces an existing link into a Pons
/// app; a foreign symlink only with `replace` (the person confirmed); never
/// a regular file.
pub fn install_link(
    bundled_pons: &Path,
    link: &Path,
    replace: bool,
    path_env: Option<&OsStr>,
) -> Result<LinkOutcome, String> {
    if !is_executable(bundled_pons) {
        return Err(format!("no bundled pons at {}", bundled_pons.display()));
    }
    let bundled_dir = bundled_pons.parent();
    if let Ok(meta) = std::fs::symlink_metadata(link) {
        let owner = owner_of(link, bundled_dir);
        if !meta.file_type().is_symlink() {
            return Err(format!(
                "{} is a file, not a link (your own pons?); Pons won't replace it. Move or delete it yourself, then install again.",
                link.display()
            ));
        }
        if owner == Owner::Foreign && !replace {
            return Err(format!(
                "{} links to {}, which isn't a Pons app; confirm to replace the link",
                link.display(),
                canonical(link).display()
            ));
        }
    }
    let dir = link
        .parent()
        .ok_or_else(|| format!("bad link path {}", link.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // Make the new link beside the old one, then rename over it (atomic).
    let tmp = dir.join(format!(".pons-link-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    symlink(bundled_pons, &tmp).map_err(|e| format!("linking {}: {e}", link.display()))?;
    if let Err(e) = std::fs::rename(&tmp, link) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("linking {}: {e}", link.display()));
    }
    let on_path = dir_on_path(dir, path_env);
    let first = which("pons", path_env);
    let shadowed_by = first.filter(|p| canonical(p) != canonical(link) && p != link);
    let mut message = format!("Linked {} → {}", link.display(), bundled_pons.display());
    if let Some(other) = &shadowed_by {
        message.push_str(&format!(
            "\n{} comes first on your PATH, so `pons` still runs that one.",
            other.display()
        ));
    }
    let path_hint = (!on_path).then(|| path_hint(dir, None));
    if let Some(hint) = &path_hint {
        message.push('\n');
        message.push_str(hint);
    }
    Ok(LinkOutcome {
        path: link.to_path_buf(),
        target: bundled_pons.to_path_buf(),
        on_path,
        shadowed_by,
        path_hint,
        profile: None,
        new_terminal: false,
        message,
    })
}

/// Install, the whole thing (one click in the app, `pons cli install`):
/// link `pons` from the bundle in `bundled_dir` into a writable directory on
/// the login shell's PATH; if there's none, into `~/.local/bin` plus one
/// marked line in the shell's login profile, so `pons` works in a new
/// terminal. `replace` replaces a foreign symlink (the person confirmed).
/// `dirs` are the candidate directories ([`link_dirs`]).
pub fn install(
    bundled_dir: &Path,
    replace: bool,
    shell: Option<&ShellEnv>,
    dirs: &[PathBuf],
) -> Result<LinkOutcome, String> {
    let bundled = bundled_in(bundled_dir)
        .ok_or("this build of the app doesn't include the command line tools")?;
    let path = login_path_or_env(shell);
    let plan = plan_link(dirs, path.as_deref(), Some(bundled_dir), shell).ok_or(
        "no writable place to link pons: none of /usr/local/bin, /opt/homebrew/bin or ~/.local/bin",
    )?;
    let mut out = install_link(&bundled.pons, &plan.path, replace, path.as_deref())?;
    if out.on_path {
        return Ok(out);
    }
    let Some(shell) = shell else {
        return Ok(out);
    };
    let dir = plan.dir.as_path();
    let edit = ensure_profile_line(shell, dir)?;
    let mut message = format!("Linked {} → {}", out.path.display(), out.target.display());
    if edit.added {
        message.push_str(&format!(
            "\nAdded {} to your PATH in {}.",
            dir.display(),
            shell.tilde(&edit.profile)
        ));
    } else {
        message.push_str(&format!(
            "\n{} already adds {} to your PATH.",
            shell.tilde(&edit.profile),
            dir.display()
        ));
    }
    message.push_str("\nOpen a new terminal window to use pons.");
    out.message = message;
    out.path_hint = None;
    out.new_terminal = true;
    out.profile = Some(edit);
    Ok(out)
}

/// `install` for `pons cli install` and its MCP tool: the bundle is the one
/// this `pons` runs from, which must be inside Pons.app (or
/// `$PONS_BUNDLED_BIN_DIR`).
pub fn install_from_here(replace: bool) -> Result<LinkOutcome, String> {
    let dir = bundled_from_here()?;
    install(&dir, replace, ShellEnv::from_env().as_ref(), &link_dirs())
}

fn bundled_from_here() -> Result<PathBuf, String> {
    let dir = bundled_dir().ok_or("can't tell where this pons is")?;
    let overridden = std::env::var_os(BUNDLED_DIR_ENV).is_some();
    match bundled_in(&dir) {
        Some(b) if b.in_app_bundle || overridden => Ok(dir),
        _ => Err(format!(
            "this pons ({}) isn't the one inside Pons.app; install from Pons.app (Settings › Command line tools) or run Pons.app/Contents/MacOS/pons cli install",
            dir.display()
        )),
    }
}

/// `status` for `pons cli status`: the bundle this `pons` runs from and the
/// login shell's PATH.
pub fn status_from_here() -> CliStatus {
    let shell = ShellEnv::from_env();
    let path = login_path_or_env(shell.as_ref());
    status(
        bundled_dir().as_deref(),
        path.as_deref(),
        shell.as_ref(),
        &link_dirs(),
    )
}

/// Uninstall: remove the `pons` links in `dirs` that point into a Pons app
/// (never anything else) and the Pons PATH line from the shell profiles.
pub fn uninstall(
    dirs: &[PathBuf],
    bundled_dir: Option<&Path>,
    shell: Option<&ShellEnv>,
) -> Result<UninstallOutcome, String> {
    let mut removed = Vec::new();
    for dir in dirs {
        let link = dir.join("pons");
        let Ok(target) = std::fs::read_link(&link) else {
            continue;
        };
        // A link left dangling by a moved or deleted app still counts.
        let into_app = owner_of(&link, bundled_dir) != Owner::Foreign
            || target.to_string_lossy().contains(".app/Contents/");
        if into_app {
            std::fs::remove_file(&link).map_err(|e| format!("removing {}: {e}", link.display()))?;
            removed.push(link);
        }
    }
    let profiles = match shell {
        Some(shell) => remove_profile_lines(shell)?,
        None => Vec::new(),
    };
    let mut lines: Vec<String> = removed
        .iter()
        .map(|l| format!("Removed {}", l.display()))
        .collect();
    for p in &profiles {
        let shown = shell.map_or_else(|| p.display().to_string(), |s| s.tilde(p));
        lines.push(format!("Removed the Pons PATH line from {shown}"));
    }
    if lines.is_empty() {
        lines.push("Nothing to remove: no pons linked into Pons.app.".to_owned());
    }
    Ok(UninstallOutcome {
        removed,
        profiles,
        message: lines.join("\n"),
    })
}

/// `uninstall` with the default link directories and this process's shell.
pub fn uninstall_here() -> Result<UninstallOutcome, String> {
    uninstall(
        &link_dirs(),
        bundled_dir().as_deref(),
        ShellEnv::from_env().as_ref(),
    )
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "linking the CLI is only supported on macOS and Linux",
    ))
}

/// Whether the service runs this app's ponsd and an older version than the
/// bundled one is running (after an app update): then restart it.
pub fn daemon_needs_restart(
    service_binary: Option<&Path>,
    running_version: Option<&str>,
    bundled: &Bundled,
) -> bool {
    let Some(binary) = service_binary else {
        return false;
    };
    owner_of(binary, Some(&bundled.dir)) == Owner::ThisApp
        && is_older(running_version, bundled.version.as_deref())
}

/// How the running daemon compares with the app's bundled ponsd.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonMatch {
    /// Not running, or nothing bundled to compare with.
    Unknown,
    /// The app's own ponsd, same version.
    Matches,
    /// The app's own ponsd, but an older process still runs (after an
    /// update): restart it, no need to ask.
    Stale,
    /// Another ponsd (say `~/.cargo/bin/ponsd`) or another version: ask
    /// before switching the service to the bundled one.
    Different,
}

/// Compare the daemon with the bundled ponsd. `binary` is the running
/// daemon's executable if it said (the `version` handshake), else the
/// service's.
pub fn daemon_match(
    running: bool,
    binary: Option<&Path>,
    version: Option<&str>,
    bundled: Option<&Bundled>,
) -> DaemonMatch {
    let Some(bundled) = bundled else {
        return DaemonMatch::Unknown;
    };
    if !running {
        return DaemonMatch::Unknown;
    }
    let ours = binary.is_some_and(|b| owner_of(b, Some(&bundled.dir)) == Owner::ThisApp);
    let same_version = match (version, bundled.version.as_deref()) {
        (Some(v), Some(b)) => compare_versions(v, b) == Some(Ordering::Equal),
        // Can't tell: don't nag about the version alone.
        _ => true,
    };
    match (ours, same_version) {
        (true, true) => DaemonMatch::Matches,
        (true, false) if is_older(version, bundled.version.as_deref()) => DaemonMatch::Stale,
        _ => DaemonMatch::Different,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn applications_folder_detection() {
        assert!(in_applications(Path::new(
            "/Applications/Pons.app/Contents/MacOS"
        )));
        assert!(in_applications(Path::new(
            "/Users/me/Applications/Pons.app/Contents/MacOS"
        )));
        assert!(!in_applications(Path::new(
            "/Users/me/Downloads/Pons.app/Contents/MacOS"
        )));
        assert!(!in_applications(Path::new(
            "/Volumes/Pons/Applications/Pons.app/Contents/MacOS"
        )));
    }

    fn fake_binary(path: &Path, version: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = path.file_name().unwrap().to_string_lossy();
        std::fs::write(path, format!("#!/bin/sh\necho \"{name} {version}\"\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fake_app(root: &Path, name: &str, version: &str) -> PathBuf {
        let dir = root.join(format!("{name}.app/Contents/MacOS"));
        fake_binary(&dir.join("pons"), version);
        fake_binary(&dir.join("ponsd"), version);
        dir
    }

    fn path_env(dirs: &[&Path]) -> std::ffi::OsString {
        std::env::join_paths(dirs).unwrap()
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("pons 0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_version("v1.10.0-beta.1"), Some((1, 10, 0)));
        assert_eq!(parse_version("ponsd 2"), Some((2, 0, 0)));
        assert_eq!(parse_version("pons dev"), None);
        assert_eq!(compare_versions("0.2.0", "0.10.0"), Some(Ordering::Less));
        assert!(is_older(Some("0.2.0"), Some("0.2.1")));
        assert!(!is_older(Some("0.2.1"), Some("0.2.1")));
        assert!(!is_older(None, Some("0.2.1")));
        assert!(!is_older(Some("junk"), Some("0.2.1")));
    }

    #[test]
    fn who_owns_a_pons() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.1");
        let other = fake_app(&tmp.path().join("old"), "Pons", "0.2.0");
        let cargo = tmp.path().join("cargo/bin/pons");
        fake_binary(&cargo, "0.3.0");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(ours.join("pons"), bin.join("ours")).unwrap();
        std::os::unix::fs::symlink(other.join("pons"), bin.join("other")).unwrap();
        std::os::unix::fs::symlink(&cargo, bin.join("cargo")).unwrap();

        assert_eq!(owner_of(&ours.join("pons"), Some(&ours)), Owner::ThisApp);
        assert_eq!(owner_of(&bin.join("ours"), Some(&ours)), Owner::ThisApp);
        assert_eq!(owner_of(&bin.join("other"), Some(&ours)), Owner::OtherApp);
        assert_eq!(owner_of(&bin.join("cargo"), Some(&ours)), Owner::Foreign);
        assert_eq!(owner_of(&cargo, None), Owner::Foreign);
    }

    #[test]
    fn what_to_offer() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.1");
        let bundled = bundled_in(&ours).unwrap();
        assert_eq!(bundled.version.as_deref(), Some("0.2.1"));
        assert!(bundled.in_app_bundle);
        let inst = |owner, version: &str| Installed {
            path: PathBuf::from("/x/pons"),
            target: PathBuf::from("/x/pons"),
            version: Some(version.into()),
            owner,
        };
        assert_eq!(advise(None, None), Advice::NoBundle);
        assert_eq!(advise(Some(&bundled), None), Advice::Install);
        assert_eq!(
            advise(Some(&bundled), Some(&inst(Owner::ThisApp, "0.2.1"))),
            Advice::UpToDate
        );
        assert_eq!(
            advise(Some(&bundled), Some(&inst(Owner::OtherApp, "0.2.0"))),
            Advice::Update
        );
        assert_eq!(
            advise(Some(&bundled), Some(&inst(Owner::OtherApp, "0.2.1"))),
            Advice::Relink
        );
        assert_eq!(
            advise(Some(&bundled), Some(&inst(Owner::Foreign, "0.1.0"))),
            Advice::ForeignOlder
        );
        assert_eq!(
            advise(Some(&bundled), Some(&inst(Owner::Foreign, "0.9.0"))),
            Advice::Foreign
        );
    }

    #[test]
    fn status_finds_the_pons_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.1");
        let cargo = tmp.path().join("cargo/bin");
        fake_binary(&cargo.join("pons"), "0.1.0");
        let env = path_env(&[&cargo]);
        let s = status(Some(&ours), Some(&env), None, &[]);
        let installed = s.installed.unwrap();
        assert_eq!(installed.owner, Owner::Foreign);
        assert_eq!(installed.version.as_deref(), Some("0.1.0"));
        assert_eq!(s.advice, Advice::ForeignOlder);

        let s = status(Some(&tmp.path().join("nothing")), Some(&env), None, &[]);
        assert_eq!(s.advice, Advice::NoBundle);
        assert!(s.link.is_none());
    }

    #[test]
    fn plan_prefers_a_writable_dir_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let first = tmp.path().join("first");
        let local = tmp.path().join("home/.local/bin"); // doesn't exist yet
        let dirs = vec![locked.clone(), first.clone(), local.clone()];

        // Only ~/.local/bin is on PATH: it wins over the earlier writable one.
        let env = path_env(&[&local]);
        let plan = plan_link(&dirs, Some(&env), None, None).unwrap();
        assert_eq!(plan.dir, local);
        assert!(plan.on_path);
        assert!(plan.path_hint.is_none());
        assert!(plan.existing.is_none());

        // None on PATH: the first writable one, with a hint.
        let env = path_env(&[Path::new("/nowhere")]);
        let plan = plan_link(&dirs, Some(&env), None, None).unwrap();
        assert_eq!(plan.dir, first);
        assert!(!plan.on_path);
        assert!(plan.path_hint.unwrap().contains("export PATH="));

        // The read-only directory is never picked, even when on PATH.
        let only_locked = vec![locked.clone()];
        let env = path_env(&[&locked]);
        if !writable(&locked) {
            // (root can write anywhere; skip there)
            assert!(plan_link(&only_locked, Some(&env), None, None).is_none());
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn install_links_into_the_bundle_and_respects_foreign_pons() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.1");
        let old = fake_app(&tmp.path().join("old"), "Pons", "0.2.0");
        let bin = tmp.path().join("home/.local/bin");
        let env = path_env(&[&bin]);
        let link = bin.join("pons");

        // Fresh: creates the directory and the link.
        let out = install_link(&ours.join("pons"), &link, false, Some(&env)).unwrap();
        assert!(out.on_path);
        assert!(out.shadowed_by.is_none());
        assert_eq!(std::fs::read_link(&link).unwrap(), ours.join("pons"));
        assert_eq!(binary_version(&link).as_deref(), Some("0.2.1"));

        // A link into another Pons.app is replaced without asking.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(old.join("pons"), &link).unwrap();
        install_link(&ours.join("pons"), &link, false, Some(&env)).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), ours.join("pons"));

        // A link to the person's own build needs `replace`.
        let own = tmp.path().join("cargo/bin/pons");
        fake_binary(&own, "0.3.0");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&own, &link).unwrap();
        let err = install_link(&ours.join("pons"), &link, false, Some(&env)).unwrap_err();
        assert!(err.contains("confirm"), "{err}");
        assert_eq!(std::fs::read_link(&link).unwrap(), own);
        install_link(&ours.join("pons"), &link, true, Some(&env)).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), ours.join("pons"));

        // A regular file is never replaced, even with `replace`.
        std::fs::remove_file(&link).unwrap();
        fake_binary(&link, "0.0.1");
        let err = install_link(&ours.join("pons"), &link, true, Some(&env)).unwrap_err();
        assert!(err.contains("won't replace"), "{err}");
        assert_eq!(binary_version(&link).as_deref(), Some("0.0.1"));
    }

    #[test]
    fn install_reports_a_shadowing_pons_and_missing_path() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.1");
        let cargo = tmp.path().join("cargo/bin");
        fake_binary(&cargo.join("pons"), "0.1.0");
        let bin = tmp.path().join("bin");
        let env = path_env(&[&cargo, &bin]);
        let out = install_link(&ours.join("pons"), &bin.join("pons"), false, Some(&env)).unwrap();
        assert_eq!(out.shadowed_by, Some(cargo.join("pons")));
        assert!(out.message.contains("comes first"));

        let env = path_env(&[&cargo]);
        let out = install_link(&ours.join("pons"), &bin.join("pons"), false, Some(&env)).unwrap();
        assert!(!out.on_path);
        assert!(out.path_hint.is_some());
    }

    #[test]
    fn a_different_pons_first_on_path_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.2");
        let cargo = tmp.path().join(".cargo/bin");
        fake_binary(&cargo.join("pons"), "0.2.1");
        let local = tmp.path().join("usr/local/bin");
        std::fs::create_dir_all(&local).unwrap();
        std::os::unix::fs::symlink(ours.join("pons"), local.join("pons")).unwrap();

        // ~/.cargo/bin first: shadowed, with the cargo fix first.
        let env = path_env(&[&cargo, &local]);
        assert_eq!(which_all("pons", Some(&env)).len(), 2);
        let shadow = path_shadow(Some(&env), Some(&ours)).unwrap();
        assert_eq!(shadow.path, cargo.join("pons"));
        assert_eq!(shadow.ours, local.join("pons"));
        assert_eq!(shadow.version.as_deref(), Some("0.2.1"));
        assert_eq!(shadow.owner, Owner::Foreign);
        assert_eq!(shadow.fix[0], "cargo uninstall pons-cli");
        assert_eq!(
            shadow.fix[1],
            format!("rm {}", cargo.join("pons").display())
        );
        assert!(shadow.fix.iter().all(|c| !c.contains('#')));
        assert!(status(Some(&ours), Some(&env), None, &[]).shadow.is_some());

        // Ours first, or ours not on PATH at all: nothing to warn about here.
        let env = path_env(&[&local, &cargo]);
        assert!(path_shadow(Some(&env), Some(&ours)).is_none());
        let env = path_env(&[&cargo]);
        assert!(path_shadow(Some(&env), Some(&ours)).is_none());
        assert!(path_shadow(Some(&env), None).is_none());

        // Not a cargo install: just remove the file; odd paths are quoted.
        let odd = tmp.path().join("my bin");
        fake_binary(&odd.join("pons"), "0.1.0");
        let env = path_env(&[&odd, &local]);
        let shadow = path_shadow(Some(&env), Some(&ours)).unwrap();
        assert_eq!(shadow.fix.len(), 1);
        assert!(shadow.fix[0].starts_with("rm '"), "{:?}", shadow.fix);
    }

    #[test]
    fn daemon_match_states() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.2");
        let bundled = bundled_in(&ours).unwrap();
        let ponsd = ours.join("ponsd");
        let cargo = Path::new("/Users/me/.cargo/bin/ponsd");
        let m = |running, binary: Option<&Path>, version| {
            daemon_match(running, binary, version, Some(&bundled))
        };
        assert_eq!(m(true, Some(&ponsd), Some("0.2.2")), DaemonMatch::Matches);
        assert_eq!(m(true, Some(&ponsd), Some("0.2.1")), DaemonMatch::Stale);
        assert_eq!(m(true, Some(&ponsd), Some("0.3.0")), DaemonMatch::Different);
        assert_eq!(m(true, Some(cargo), Some("0.2.1")), DaemonMatch::Different);
        assert_eq!(m(true, Some(cargo), Some("0.2.2")), DaemonMatch::Different);
        assert_eq!(m(true, None, Some("0.2.1")), DaemonMatch::Different);
        assert_eq!(m(false, Some(cargo), None), DaemonMatch::Unknown);
        assert_eq!(
            daemon_match(true, Some(cargo), Some("0.2.1"), None),
            DaemonMatch::Unknown
        );
    }

    #[test]
    fn restart_only_our_outdated_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.1");
        let bundled = bundled_in(&ours).unwrap();
        let ponsd = ours.join("ponsd");
        assert!(daemon_needs_restart(Some(&ponsd), Some("0.2.0"), &bundled));
        assert!(!daemon_needs_restart(Some(&ponsd), Some("0.2.1"), &bundled));
        assert!(!daemon_needs_restart(Some(&ponsd), None, &bundled));
        assert!(!daemon_needs_restart(
            Some(Path::new("/usr/local/bin/ponsd")),
            Some("0.1.0"),
            &bundled
        ));
        assert!(!daemon_needs_restart(None, Some("0.1.0"), &bundled));
    }

    fn shell_env(home: &Path, shell: &str) -> ShellEnv {
        ShellEnv {
            shell: PathBuf::from(shell),
            home: home.to_path_buf(),
            zdotdir: None,
            config_home: None,
        }
    }

    /// A fake `zsh` that, like a login shell, starts from `base` and reads
    /// `$HOME/.zprofile`, then runs `-lc <command>`.
    fn fake_zsh(dir: &Path, base: &str) -> PathBuf {
        let path = dir.join("zsh");
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nPATH=\"{base}\"\n[ -f \"$HOME/.zprofile\" ] && . \"$HOME/.zprofile\"\n[ \"$1\" = -lc ] && eval \"$2\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn profile_per_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        assert_eq!(
            shell_env(home, "/bin/zsh").profile(),
            home.join(".zprofile")
        );
        let mut z = shell_env(home, "/bin/zsh");
        z.zdotdir = Some(home.join("zdot"));
        assert_eq!(z.profile(), home.join("zdot/.zprofile"));
        // bash: ~/.bash_profile unless only ~/.profile exists (bash would
        // stop reading it if we created ~/.bash_profile).
        let bash = shell_env(home, "/opt/homebrew/bin/bash");
        assert_eq!(bash.profile(), home.join(".bash_profile"));
        std::fs::write(home.join(".profile"), "").unwrap();
        assert_eq!(bash.profile(), home.join(".profile"));
        std::fs::write(home.join(".bash_profile"), "").unwrap();
        assert_eq!(bash.profile(), home.join(".bash_profile"));
        assert_eq!(
            shell_env(home, "/usr/local/bin/fish").profile(),
            home.join(".config/fish/conf.d/pons.fish")
        );
        assert_eq!(shell_env(home, "/bin/sh").profile(), home.join(".profile"));
        assert_eq!(
            shell_env(home, "/bin/zsh").path_line(&home.join(".local/bin")),
            format!("export PATH=\"$HOME/.local/bin:$PATH\" {PROFILE_MARKER}")
        );
        assert!(
            shell_env(home, "/bin/fish")
                .path_line(&home.join(".local/bin"))
                .starts_with("contains -- \"$HOME/.local/bin\" $PATH; or set -gx PATH")
        );
    }

    #[test]
    fn recognizes_existing_path_lines() {
        let home = Path::new("/Users/me");
        let dir = home.join(".local/bin");
        let adds = |t: &str| profile_adds(t, &dir, home);
        // The owner's hand-written block.
        assert!(adds(
            "# Pons command line tools\nexport PATH=\"$HOME/.local/bin:$PATH\"\n"
        ));
        assert!(adds("export PATH=~/.local/bin:$PATH"));
        assert!(adds("PATH=\"${HOME}/.local/bin/:${PATH}\""));
        assert!(adds("export PATH=\"$PATH:/Users/me/.local/bin\""));
        assert!(adds("fish_add_path $HOME/.local/bin"));
        assert!(!adds("# export PATH=\"$HOME/.local/bin:$PATH\""));
        assert!(!adds("export PATH=\"$HOME/.local/bin2:$PATH\""));
        assert!(!adds("export PATH=\"$HOME/.local/bin/sub:$PATH\""));
        assert!(!adds("alias b=$HOME/.local/bin/x"));
        assert!(!adds(""));
    }

    #[test]
    fn profile_line_added_once_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join(".local/bin");
        let zsh = shell_env(home, "/bin/zsh");
        let profile = home.join(".zprofile");
        std::fs::write(&profile, "eval \"$(/opt/homebrew/bin/brew shellenv)\"").unwrap();

        let edit = ensure_profile_line(&zsh, &dir).unwrap();
        assert!(edit.added);
        assert_eq!(edit.profile, profile);
        let text = std::fs::read_to_string(&profile).unwrap();
        assert_eq!(
            text,
            format!(
                "eval \"$(/opt/homebrew/bin/brew shellenv)\"\n{}\n",
                edit.line
            )
        );
        assert!(!ensure_profile_line(&zsh, &dir).unwrap().added);
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), text);
        assert_eq!(profile_with_line(&zsh), Some(profile.clone()));

        assert_eq!(remove_profile_lines(&zsh).unwrap(), vec![profile.clone()]);
        assert_eq!(
            std::fs::read_to_string(&profile).unwrap(),
            "eval \"$(/opt/homebrew/bin/brew shellenv)\"\n"
        );
        assert!(remove_profile_lines(&zsh).unwrap().is_empty());
        assert_eq!(profile_with_line(&zsh), None);

        // The person's own equivalent line: nothing added, and uninstall
        // leaves it alone.
        let own = "# Pons command line tools\nexport PATH=\"$HOME/.local/bin:$PATH\"\n";
        std::fs::write(&profile, own).unwrap();
        assert!(!ensure_profile_line(&zsh, &dir).unwrap().added);
        assert!(remove_profile_lines(&zsh).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), own);

        // fish: a conf.d file of its own, deleted on uninstall.
        let fish = shell_env(home, "/usr/local/bin/fish");
        let edit = ensure_profile_line(&fish, &dir).unwrap();
        assert!(edit.added);
        assert!(edit.profile.ends_with("fish/conf.d/pons.fish"));
        assert!(remove_profile_lines(&fish).unwrap().contains(&edit.profile));
        assert!(!edit.profile.exists());
    }

    #[test]
    fn login_path_comes_from_the_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let shell = fake_zsh(&tmp.path().join("shell"), "/usr/bin:/bin");
        let env = shell_env(&home, &shell.to_string_lossy());
        assert_eq!(login_path(&env).unwrap(), "/usr/bin:/bin");
        std::fs::write(home.join(".zprofile"), "export PATH=\"/extra:$PATH\"\n").unwrap();
        assert_eq!(login_path(&env).unwrap(), "/extra:/usr/bin:/bin");
        let broken = shell_env(&home, "/nonexistent/zsh");
        assert!(login_path(&broken).is_none());
    }

    #[test]
    fn install_puts_pons_on_the_login_path() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.6");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let local = home.join(".local/bin");
        let brew = tmp.path().join("opt/homebrew/bin");
        std::fs::create_dir_all(&brew).unwrap();
        let dirs = vec![brew.clone(), local.clone()];

        // Homebrew's bin is writable and on the login PATH: link there,
        // no profile edit.
        let shell = fake_zsh(
            &tmp.path().join("shell"),
            &format!("{}:/usr/bin:/bin", brew.display()),
        );
        let env = shell_env(&home, &shell.to_string_lossy());
        let out = install(&ours, false, Some(&env), &dirs).unwrap();
        assert_eq!(out.path, brew.join("pons"));
        assert!(out.on_path && !out.new_terminal && out.profile.is_none());
        assert!(!home.join(".zprofile").exists());
        let gone = uninstall(&dirs, Some(&ours), Some(&env)).unwrap();
        assert_eq!(gone.removed, vec![brew.join("pons")]);

        // Nothing writable on the login PATH: ~/.local/bin plus one line in
        // ~/.zprofile, and a new login shell finds pons.
        let shell = fake_zsh(&tmp.path().join("shell2"), "/usr/bin:/bin");
        let env = shell_env(&home, &shell.to_string_lossy());
        let s = status(Some(&ours), login_path(&env).as_deref(), Some(&env), &dirs);
        assert_eq!(s.advice, Advice::Install);
        let plan = s.link.unwrap();
        assert_eq!(plan.dir, local);
        assert_eq!(plan.profile, Some(home.join(".zprofile")));
        assert!(plan.path_hint.unwrap().contains("~/.zprofile"));

        let out = install(&ours, false, Some(&env), &dirs).unwrap();
        assert_eq!(out.path, local.join("pons"));
        assert!(out.new_terminal);
        assert!(out.path_hint.is_none());
        assert!(out.profile.as_ref().unwrap().added);
        assert!(
            out.message.contains("Open a new terminal window"),
            "{}",
            out.message
        );
        let path = login_path(&env).unwrap();
        assert!(dir_on_path(&local, Some(&path)));
        let s = status(Some(&ours), Some(&path), Some(&env), &dirs);
        assert_eq!(s.advice, Advice::UpToDate);
        assert_eq!(s.profile_line, Some(home.join(".zprofile")));

        // Again: the link is now on the login PATH, nothing is added twice.
        let out = install(&ours, false, Some(&env), &dirs).unwrap();
        assert!(out.on_path && out.profile.is_none());
        let text = std::fs::read_to_string(home.join(".zprofile")).unwrap();
        assert_eq!(text.matches(PROFILE_MARKER).count(), 1);

        // Uninstall removes the link and the line, nothing else.
        let foreign = tmp.path().join("cargo/bin/pons");
        fake_binary(&foreign, "0.1.0");
        std::os::unix::fs::symlink(&foreign, brew.join("pons")).unwrap();
        let gone = uninstall(&dirs, Some(&ours), Some(&env)).unwrap();
        assert_eq!(gone.removed, vec![local.join("pons")]);
        assert_eq!(gone.profiles, vec![home.join(".zprofile")]);
        assert!(brew.join("pons").exists());
        assert!(
            !std::fs::read_to_string(home.join(".zprofile"))
                .unwrap()
                .contains(PROFILE_MARKER)
        );
    }

    #[test]
    fn install_respects_an_existing_profile_line() {
        // The owner's own block is in ~/.zprofile but the login PATH (say a
        // failed shell) doesn't show it: nothing is added.
        let tmp = tempfile::tempdir().unwrap();
        let ours = fake_app(tmp.path(), "Pons", "0.2.6");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let own = "# Pons command line tools\nexport PATH=\"$HOME/.local/bin:$PATH\"\n";
        std::fs::write(home.join(".zprofile"), own).unwrap();
        let env = shell_env(&home, "/nonexistent/zsh");
        let local = home.join(".local/bin");
        let out = install(&ours, false, Some(&env), std::slice::from_ref(&local));
        // The broken shell falls back to this process's PATH, which doesn't
        // have the temp dir.
        let out = out.unwrap();
        assert!(!out.profile.as_ref().unwrap().added);
        assert!(out.message.contains("already adds"), "{}", out.message);
        assert_eq!(
            std::fs::read_to_string(home.join(".zprofile")).unwrap(),
            own
        );
    }
}
