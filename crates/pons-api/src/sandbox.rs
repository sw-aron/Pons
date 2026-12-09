//! Agents run in a sandbox: what Pons's own runs can't change.
//!
//! [`pons_platform::confine`] is the sandbox (macOS only); this says what's
//! in it. A run ([`for_run`]) can change its lane, or a chat its lanes, and
//! the files on this Mac that aren't Pons's or the owner's own settings. It
//! can't change:
//!
//! - Pons's files (`~/.pons`), but for its lanes, the general chat's
//!   workspace and `~/.pons/handoff`;
//! - registered repos' main checkouts, and any lane's `.git` and `.jj`;
//! - the Pons app and its data, and what starts when the owner logs in;
//! - the owner's shell, SSH, git, Claude Code and Codex settings;
//! - installed programs (Homebrew, and the folders on PATH), with what they
//!   run in turn, and the `pons` and `ponsd` that are running, wherever those
//!   are.
//!
//! It can't connect to `ponsd`; its Pons tools use its own connection
//! ([`Door`]). [`confine`] has what else no sandboxed program can do.
//!
//! [`confine`]: pons_platform::confine

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use pons_platform::confine::{LANE_STATE, Sandbox};

use crate::door::Door;

/// What a run works on.
#[derive(Clone, Copy, Debug)]
pub enum Work<'a> {
    /// A lane, or another checkout of a repo's (a check's, a device job's).
    Lane(&'a Path),
    /// A repo's chat, with that repo's root, or the general chat, with its
    /// workspace: the lanes it directs.
    Chat(&'a Path),
    /// Nothing of Pons's.
    Nothing,
}

/// The sandbox for a run. `door` is its connection to Pons, if it has one.
///
/// Before starting a run, [`Sandbox::check`] it: if that's an error, as this
/// may be, the run mustn't start.
pub fn for_run(work: Work, door: Option<&Door>) -> Result<Sandbox, String> {
    let places = Places::here()?;
    // A folder on the way to a protected file can't be made in the sandbox,
    // and other programs keep things in these.
    for dir in [".config", ".cargo"] {
        let _ = std::fs::create_dir_all(places.home.join(dir));
    }
    let mut sandbox = places.sandbox(work)?;
    sandbox.sockets.extend(door.map(|d| d.socket().to_owned()));
    Ok(sandbox)
}

/// Where a repo's lanes are.
fn lanes_of(root: &Path) -> Result<PathBuf, String> {
    let config = root.join(".pons").join("config.toml");
    pons_core::config::RepoConfig::load(&config)
        .map_err(|e| format!("reading {}: {e}", config.display()))?;
    Ok(crate::chat::lanes_dir(root))
}

/// The app's identifier (`tauri.conf.json`).
const APP_ID: &str = "dev.pons.app";

/// In the home folder. What isn't there can't be made either.
const HOME: &[&str] = &[
    // What starts by itself.
    "Library/LaunchAgents",
    // Shells.
    ".zshenv",
    ".zprofile",
    ".zshrc",
    ".zlogin",
    ".zlogout",
    ".bash_profile",
    ".bash_login",
    ".bashrc",
    ".bash_logout",
    ".profile",
    ".config/fish",
    ".cargo/env",
    ".ssh",
    ".gitconfig",
    ".config/git",
    // Which programs cargo and npm run.
    ".cargo/config",
    ".cargo/config.toml",
    ".npmrc",
    // Where Node looks for what a program uses, after the program's own.
    "node_modules",
    ".node_modules",
    ".node_libraries",
    // Whose folders Pons itself looks for programs in, as they come.
    ".nvm",
];

/// In the home folder: where installers keep what the programs on PATH run.
/// What isn't there isn't what one runs, and can be made.
const INSTALLED: &[&str] = &[
    ".asdf/installs",
    ".asdf/plugins",
    ".bun/install/global",
    ".claude/local",
    ".local/share/mise/installs",
    ".local/share/mise/plugins",
    ".local/share/pnpm/global",
    ".nodenv/versions",
    ".pyenv/versions",
    ".rbenv/versions",
    ".rustup/settings.toml",
    ".rustup/toolchains",
    ".volta/tools",
    "Library/pnpm/global",
];

/// In Claude Code's folder. Its conversations and sign-in stay writable.
const CLAUDE: &[&str] = &[
    "settings.json",
    "settings.local.json",
    "CLAUDE.md",
    "agents",
    "commands",
    "hooks",
    "output-styles",
    "plugins",
    "rules",
    "skills",
];

/// In Codex's folder. Its conversations and sign-in stay writable.
const CODEX: &[&str] = &[
    "config.toml",
    "AGENTS.md",
    "AGENTS.override.md",
    "hooks.json",
    "prompts",
    "rules",
];

/// Where Homebrew and other installers put programs. What they run keeps its
/// data in `var`.
const PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

/// Folders of programs whatever the PATH is, in the home folder.
const PROGRAMS: [&str; 2] = [".local/bin", ".cargo/bin"];

/// Programs Pons runs, or they do, which may be links to another folder.
const RUN_BY_PONS: [&str; 8] = [
    "claude",
    "codex",
    "gh",
    "git",
    "node",
    "pons",
    "ponsd",
    "tailscale",
];

/// Variables that say what to run instead.
const RUN_INSTEAD: [&str; 3] = ["PONS_CLAUDE", "PONS_GH", "PONS_SSH"];

/// Where things are on this machine.
struct Places {
    home: PathBuf,
    /// Pons's own folder: `~/.pons`, and `$PONS_HOME` if it's another.
    pons: Vec<PathBuf>,
    /// Where `ponsd` listens.
    socket: PathBuf,
    /// The general chat's workspace.
    general: PathBuf,
    /// Main checkouts.
    repos: Vec<PathBuf>,
    /// Pons.app.
    apps: Vec<PathBuf>,
    claude: PathBuf,
    claude_json: PathBuf,
    codex: PathBuf,
    /// Where zsh's settings are, if not in the home folder.
    zsh: Option<PathBuf>,
    /// The folders on PATH.
    path: Vec<PathBuf>,
    /// Programs Pons runs that needn't be on PATH, itself to begin with.
    own: Vec<PathBuf>,
}

/// The folders on PATH. An error if there's one that depends on where a
/// program is run: for what Pons runs in a lane, that's a folder in the lane.
fn path_dirs(path: Option<OsString>) -> Result<Vec<PathBuf>, String> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    match dirs.iter().find(|dir| !dir.is_absolute()) {
        None => Ok(dirs),
        Some(dir) => Err(format!(
            "PATH has a folder that isn't a full path (\"{}\"), so agents can't be run in a sandbox",
            dir.display()
        )),
    }
}

/// The folder that a program is installed in with what it needs, if there's
/// one: an app, or the folder of npm's packages.
fn installation(program: &Path) -> Option<PathBuf> {
    let mut folders: Vec<&Path> = program.ancestors().skip(1).collect();
    folders.reverse();
    let is_one = |dir: &&Path| {
        dir.extension() == Some(OsStr::new("app"))
            || dir.file_name() == Some(OsStr::new("node_modules"))
    };
    folders.into_iter().find(is_one).map(Path::to_owned)
}

impl Places {
    fn here() -> Result<Self, String> {
        let home = pons_platform::home_dir()
            .filter(|h| h.is_absolute())
            .ok_or("can't tell where your home folder is")?;
        let absolute =
            |p: PathBuf| std::path::absolute(&p).map_err(|e| format!("{}: {e}", p.display()));
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(|v| absolute(v.into()))
                .transpose()
        };
        let mut pons = vec![home.join(".pons")];
        let pons_home = absolute(pons_core::registry::pons_home())?;
        if !pons.contains(&pons_home) {
            pons.push(pons_home);
        }
        let repos = pons_core::registry::list().map_err(|e| e.to_string())?;
        let mut apps = vec![
            PathBuf::from("/Applications/Pons.app"),
            home.join("Applications/Pons.app"),
        ];
        let exe = std::env::current_exe().and_then(pons_platform::paths::canonicalize);
        apps.extend(exe.ok().and_then(|exe| {
            let app = exe
                .ancestors()
                .find(|a| a.extension() == Some(OsStr::new("app")));
            app.map(Path::to_owned)
        }));
        let claude_dir = var("CLAUDE_CONFIG_DIR")?;
        let mut path = path_dirs(std::env::var_os("PATH"))?;
        path.extend(crate::agent_setup::usual_dirs(&home));
        let mut own = pons_core::tailscale::cli_candidates();
        let running = std::env::current_exe().map_err(|e| format!("finding pons: {e}"))?;
        for program in [crate::chat::pons_bin(), running] {
            // A bare name is one on PATH.
            if program.components().count() > 1 {
                let program = absolute(program)?;
                own.extend(["pons", "ponsd"].map(|name| program.with_file_name(name)));
                own.push(program);
            }
        }
        for name in RUN_INSTEAD {
            if std::env::var_os(name).is_some_and(|v| Path::new(&v).components().count() > 1) {
                own.extend(var(name)?);
            }
        }
        own.retain(|program| program.exists());
        Ok(Self {
            pons,
            socket: absolute(crate::socket_path())?,
            general: crate::chat::general::dir(),
            repos: repos.into_iter().map(|r| r.path.into()).collect(),
            apps,
            claude_json: claude_dir.as_ref().unwrap_or(&home).join(".claude.json"),
            claude: claude_dir.unwrap_or_else(|| home.join(".claude")),
            codex: var("CODEX_HOME")?.unwrap_or_else(|| home.join(".codex")),
            zsh: var("ZDOTDIR")?,
            path,
            own,
            home,
        })
    }

    fn sandbox(mut self, work: Work) -> Result<Sandbox, String> {
        let real = |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or(p.to_owned());
        let mut sandbox = Sandbox::default();
        match work {
            Work::Lane(path) => {
                // Its repo may not be a registered one.
                self.repos.extend(pons_engine::find_root(path).ok());
                sandbox.lane(path);
            }
            Work::Chat(root) if real(root) == real(&self.general) => {
                sandbox.writable.push(root.to_owned());
                // Not those of a repo that's gone, or whose disk is.
                sandbox.lanes = self.repos.iter().flat_map(|r| lanes_of(r)).collect();
            }
            Work::Chat(root) => {
                self.repos.push(root.to_owned());
                sandbox.lanes.push(lanes_of(root)?);
            }
            Work::Nothing => {}
        }
        self.protect(&mut sandbox);
        Ok(sandbox)
    }

    /// Add what no run can change or connect to.
    fn protect(&self, sandbox: &mut Sandbox) {
        let in_dir = |dir: &Path, names: &[&str]| -> Vec<PathBuf> {
            names.iter().map(|name| dir.join(name)).collect()
        };
        let Sandbox {
            read_only,
            writable,
            lanes,
            ..
        } = sandbox;
        for pons in &self.pons {
            read_only.push(pons.clone());
            writable.push(pons.join("handoff"));
        }
        for repo in &self.repos {
            // Not the whole home folder, if that's a repo (of settings,
            // say): nothing would work.
            if self.home.starts_with(repo) {
                read_only.extend(in_dir(repo, &LANE_STATE));
            } else {
                read_only.push(repo.clone());
            }
            // Other runs' lanes, wherever they are.
            let others = |dir: &PathBuf| !lanes.contains(dir) && !self.home.starts_with(dir);
            read_only.extend(lanes_of(repo).ok().filter(others));
        }
        read_only.extend(self.apps.iter().cloned());
        for folder in ["Application Support", "Caches", "WebKit"] {
            read_only.push(self.home.join("Library").join(folder).join(APP_ID));
        }
        read_only.extend(in_dir(&self.home, HOME));
        if let Some(zsh) = &self.zsh {
            let names: Vec<&str> = HOME
                .iter()
                .copied()
                .filter(|n| n.starts_with(".z"))
                .collect();
            read_only.extend(in_dir(zsh, &names));
        }
        read_only.extend(in_dir(&self.claude, CLAUDE));
        read_only.push(self.claude_json.clone());
        read_only.extend(in_dir(&self.codex, CODEX));
        for prefix in PREFIXES.map(Path::new) {
            read_only.push(prefix.to_owned());
            writable.push(prefix.join("var"));
        }
        read_only.extend(self.own.iter().cloned());
        read_only.extend(self.installations());
        sandbox.programs = self.programs();
        sandbox.no_sockets.extend(self.pons.iter().cloned());
        sandbox.no_sockets.push(self.socket.clone());
    }

    /// What programs run in turn, besides what's in their own folder.
    fn installations(&self) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = INSTALLED.iter().map(|p| self.home.join(p)).collect();
        // Where npm's packages are, if the folder is one of npm's.
        let packages = |dir: &Path| {
            let prefix = dir.parent()?;
            let bin = dir.file_name() == Some(OsStr::new("bin"));
            bin.then(|| prefix.join("lib/node_modules"))
        };
        let mut programs = self.own.clone();
        for dir in &self.path {
            all.extend(packages(dir));
            programs.extend(RUN_BY_PONS.iter().map(|name| dir.join(name)));
        }
        for program in programs {
            if let Ok(real) = pons_platform::paths::canonicalize(program) {
                all.extend(installation(&real));
                all.extend(real.parent().and_then(packages));
            }
        }
        let mut found = Vec::new();
        for dir in all.into_iter().filter(|dir| dir.exists()) {
            if !found.contains(&dir) {
                found.push(dir);
            }
        }
        found
    }

    /// Folders of programs that nothing else protects.
    fn programs(&self) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = PROGRAMS.iter().map(|p| self.home.join(p)).collect();
        for dir in &self.path {
            all.push(dir.clone());
            // Where links lead: a version's own folder, say.
            all.extend(RUN_BY_PONS.iter().filter_map(|name| {
                let real = pons_platform::paths::canonicalize(dir.join(name)).ok()?;
                real.parent().map(Path::to_owned)
            }));
        }
        let elsewhere = |dir: &PathBuf| {
            let system = [
                "/bin",
                "/sbin",
                "/usr/bin",
                "/usr/sbin",
                "/usr/libexec",
                "/System",
            ];
            let installed =
                |p: &&str| dir.starts_with(p) && !dir.starts_with(Path::new(p).join("var"));
            !system.iter().any(|p| dir.starts_with(p))
                && !PREFIXES.iter().any(installed)
                && !self.apps.iter().any(|app| dir.starts_with(app))
        };
        let mut found = Vec::new();
        for dir in all.into_iter().filter(elsewhere) {
            if !found.contains(&dir) {
                found.push(dir);
            }
        }
        found
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn places(home: &Path) -> Places {
        Places {
            home: home.to_owned(),
            pons: vec![home.join(".pons")],
            socket: home.join(".pons/ponsd.sock"),
            general: home.join(".pons/general"),
            repos: vec![home.join("code/app")],
            apps: vec!["/Applications/Pons.app".into()],
            claude: home.join(".claude"),
            claude_json: home.join(".claude.json"),
            codex: home.join(".codex"),
            zsh: None,
            path: Vec::new(),
            own: Vec::new(),
        }
    }

    fn protected(places: Places) -> Sandbox {
        places.sandbox(Work::Nothing).unwrap()
    }

    #[test]
    fn what_is_protected() {
        let home = Path::new("/Users/me");
        let sandbox = protected(places(home));
        for path in [
            ".pons",
            "code/app",
            "Library/LaunchAgents",
            "Library/Application Support/dev.pons.app",
            ".zshrc",
            ".profile",
            ".ssh",
            ".gitconfig",
            ".config/git",
            ".claude.json",
            ".claude/settings.json",
            ".codex/config.toml",
            ".cargo/config.toml",
            ".npmrc",
            ".nvm",
            "node_modules",
        ] {
            assert!(sandbox.read_only.contains(&home.join(path)), "{path}");
        }
        for path in ["/Applications/Pons.app", "/opt/homebrew", "/usr/local"] {
            assert!(sandbox.read_only.contains(&path.into()), "{path}");
        }
        // Signing in, conversations and caches are left alone.
        for path in [
            ".claude",
            ".claude/projects",
            ".claude/.credentials.json",
            ".codex",
            ".codex/auth.json",
            ".cargo",
            ".cargo/registry",
            ".npm",
            ".rustup/toolchains",
            "Library/pnpm/global",
            "Library",
            "Library/Keychains",
            "Library/Caches",
            ".config",
        ] {
            let path = home.join(path);
            let covered = sandbox.read_only.iter().any(|p| path.starts_with(p));
            assert!(!covered, "{}", path.display());
        }
        assert_eq!(
            sandbox.writable,
            [
                home.join(".pons/handoff"),
                "/opt/homebrew/var".into(),
                "/usr/local/var".into()
            ]
        );
        assert_eq!(
            sandbox.no_sockets,
            [home.join(".pons"), home.join(".pons/ponsd.sock")]
        );
        assert!(sandbox.sockets.is_empty());
    }

    #[test]
    fn a_repo_of_the_home_folder_is_protected_in_part() {
        let home = Path::new("/Users/me");
        let mut places = places(home);
        places.repos = vec![home.to_owned()];
        let sandbox = protected(places);
        assert!(!sandbox.read_only.contains(&home.to_owned()));
        for name in [".git", ".jj", ".pons"] {
            assert!(sandbox.read_only.contains(&home.join(name)), "{name}");
        }
    }

    #[test]
    fn settings_kept_elsewhere() {
        let home = Path::new("/Users/me");
        let mut places = places(home);
        places.zsh = Some(home.join(".config/zsh"));
        places.claude = "/c".into();
        places.claude_json = "/c/.claude.json".into();
        let sandbox = protected(places);
        for path in [
            "/Users/me/.config/zsh/.zshrc",
            "/Users/me/.zshenv",
            "/c/settings.json",
            "/c/.claude.json",
        ] {
            assert!(sandbox.read_only.contains(&path.into()), "{path}");
        }
        let bash_in_zsh = home.join(".config/zsh/.profile");
        assert!(!sandbox.read_only.contains(&bash_in_zsh));
    }

    #[test]
    fn folders_of_programs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in [".local/bin", ".local/share/claude/versions", "tools"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::write(home.join(".local/share/claude/versions/2.1"), "").unwrap();
        std::os::unix::fs::symlink(
            home.join(".local/share/claude/versions/2.1"),
            home.join(".local/bin/claude"),
        )
        .unwrap();
        let mut places = places(&home);
        places.path = [
            "/usr/bin",
            "/opt/homebrew/bin",
            "/opt/homebrew/var/bin",
            "/Applications/Pons.app/Contents/MacOS",
        ]
        .map(PathBuf::from)
        .to_vec();
        places.path.extend([
            home.join("tools"),
            home.join(".local/bin"),
            home.join("tools"),
        ]);
        assert_eq!(
            places.programs(),
            [
                home.join(".local/bin"),
                home.join(".cargo/bin"),
                "/opt/homebrew/var/bin".into(),
                home.join("tools"),
                home.join(".local/share/claude/versions"),
            ]
        );
    }

    #[test]
    fn every_folder_on_path_is_a_full_path() {
        let dirs = |path: &str| path_dirs(Some(path.into()));
        assert_eq!(dirs("/a:/b/../c").unwrap().len(), 2);
        assert!(path_dirs(None).unwrap().is_empty());
        for path in ["/a:node_modules/.bin", ".:/a", "/a::/b", "/a:", "", "~/bin"] {
            let err = dirs(path).unwrap_err();
            assert!(err.contains("isn't a full path"), "{path}: {err}");
        }
    }

    #[test]
    fn what_programs_run_in_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let file = |path: &str| {
            std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
            std::fs::write(home.join(path), "").unwrap();
            home.join(path)
        };
        let link = |to: &str, at: &str| {
            std::fs::create_dir_all(home.join(at).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(home.join(to), home.join(at)).unwrap();
        };
        // Two kinds of npm's folders, one of them reached by a link.
        file("npm/lib/node_modules/codex/node_modules/dep/index.js");
        file("npm/lib/node_modules/codex/bin/codex.js");
        link("npm/lib/node_modules/codex/bin/codex.js", "npm/bin/codex");
        file("node/22/lib/node_modules/npm/index.js");
        file("node/22/bin/node");
        link("node/22/bin/node", "shims/node");
        file("bun/node_modules/claude/cli.js");
        link("bun/node_modules/claude/cli.js", "shims/claude");
        // An app, a plain program, and an installer's folder.
        let app = file("Tail.app/Contents/MacOS/Tail");
        let plain = file("go/bin/gh");
        file(".rustup/toolchains/stable/bin/cargo");

        let mut places = places(&home);
        places.path = ["npm/bin", "shims", "go/bin", "gone/bin"]
            .map(|d| home.join(d))
            .to_vec();
        places.own = vec![app.clone(), plain.clone(), home.join("gone")];
        let expected = [
            ".rustup/toolchains",
            "npm/lib/node_modules",
            "Tail.app",
            "bun/node_modules",
            "node/22/lib/node_modules",
        ]
        .map(|p| home.join(p));
        assert_eq!(places.installations(), expected);
        let sandbox = protected(places);
        for path in expected.iter().chain([&app, &plain]) {
            assert!(sandbox.read_only.contains(path), "{}", path.display());
        }
    }

    /// A home folder with two repos, one with its lanes in a folder of its
    /// own, and a third that's gone.
    fn machine(home: &Path) -> Places {
        let repo = |name: &str, lanes: &str| {
            let root = home.join("code").join(name);
            std::fs::create_dir_all(root.join(".pons")).unwrap();
            std::fs::create_dir_all(root.join("src")).unwrap();
            let lanes = home.join(lanes);
            let config = pons_core::config::RepoConfig {
                lanes_dir: Some(lanes.to_str().unwrap().into()),
                ..pons_core::config::RepoConfig::new(name.into(), "main".into())
            };
            config.save(&root.join(".pons/config.toml")).unwrap();
            for lane in ["one", "two"] {
                for dir in [".git", ".jj", "src"] {
                    std::fs::create_dir_all(lanes.join(lane).join(dir)).unwrap();
                }
                let pointer = lanes.join(lane).join(".jj/pons-root");
                std::fs::write(pointer, root.to_str().unwrap()).unwrap();
            }
            root
        };
        let mut places = places(home);
        places.repos = vec![
            repo("app", ".pons/lanes/app"),
            repo("other", "lanes"),
            home.join("code/gone"),
        ];
        std::fs::create_dir_all(home.join(".pons/general")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".zshrc"), "").unwrap();
        places
    }

    /// Which of these a run can write to, in a real sandbox. `None` if none
    /// starts here.
    #[cfg(target_os = "macos")]
    fn written(sandbox: &Sandbox, files: &[PathBuf]) -> Option<Vec<PathBuf>> {
        let script = "for f; do if ( : > \"$f\" ) 2> /dev/null; then echo \"$f\"; fi; done";
        let lines = |command: &mut std::process::Command| -> Vec<PathBuf> {
            command.stdout(std::process::Stdio::piped());
            let out = command.args(["-c", script, "sh"]).args(files).output();
            let out = String::from_utf8(out.unwrap().stdout).unwrap();
            out.lines().map(PathBuf::from).collect()
        };
        // All of them can be, outside.
        assert_eq!(lines(&mut std::process::Command::new("/bin/sh")), files);
        if let Err(e) = sandbox.check() {
            assert!(e.contains("inside another"), "{e}");
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "{e}");
            use std::io::Write as _;
            let name = std::thread::current().name().unwrap_or("?").to_owned();
            let _ = writeln!(std::io::stderr(), "NOT RUN: {name}: {e}");
            return None;
        }
        Some(lines(&mut sandbox.command("/bin/sh").unwrap()))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn what_each_run_can_change() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let lanes = home.join("lanes");
        // The run; what it can change; and what it can't, of what some can.
        let lane_files = [
            ".pons/lanes/app/one/src/a",
            ".pons/lanes/app/two/src/a",
            "lanes/one/src/a",
            "lanes/two/src/a",
            ".pons/general/a",
        ];
        let others = [".pons/handoff/a", "code/a", ".claude/a", "a"];
        let nobody = [
            ".pons/a",
            ".pons/lanes/a",
            ".pons/lanes/app/a",
            ".pons/lanes/app/one/.git/a",
            ".pons/lanes/app/one/.jj/a",
            "lanes/a",
            "lanes/one/.git/a",
            "code/app/src/a",
            "code/app/.pons/a",
            "code/other/a",
            ".claude/settings.json",
            ".claude.json",
            ".zshrc",
        ];
        machine(&home);
        std::fs::create_dir_all(home.join(".pons/handoff")).unwrap();
        let all: Vec<&str> = [&lane_files[..], &others, &nobody].concat();
        let files: Vec<PathBuf> = all.iter().map(|f| home.join(f)).collect();
        let general = home.join(".pons/general");
        for (work, can) in [
            (Work::Nothing, &[][..]),
            (
                Work::Lane(&home.join(".pons/lanes/app/one")),
                &[".pons/lanes/app/one/src/a"],
            ),
            (Work::Lane(&lanes.join("two")), &["lanes/two/src/a"]),
            (
                Work::Chat(&home.join("code/app")),
                &[".pons/lanes/app/one/src/a", ".pons/lanes/app/two/src/a"],
            ),
            (
                Work::Chat(&home.join("code/other")),
                &["lanes/one/src/a", "lanes/two/src/a"],
            ),
            (Work::Chat(&general), &lane_files),
        ] {
            let sandbox = machine(&home).sandbox(work).unwrap();
            let Some(written) = written(&sandbox, &files) else {
                return;
            };
            let expected: Vec<PathBuf> = can.iter().chain(&others).map(|f| home.join(f)).collect();
            assert_eq!(written, expected, "{work:?}");
        }
    }

    /// A `pons` built in the lane it's used for, and packages of npm's that
    /// the folder on PATH only has links to.
    #[cfg(target_os = "macos")]
    #[test]
    fn programs_stay_as_they_are_in_every_run() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let mut places = machine(&home);
        let lane = home.join(".pons/lanes/app/one");
        let files = [
            ".pons/lanes/app/one/target/debug/pons",
            ".pons/lanes/app/one/target/debug/deps/pons-1",
            "npm/lib/node_modules/codex/node_modules/dep/index.js",
            "npm/lib/node_modules/codex/bin/codex.js",
            "npm/lib/node_modules/codex/package.json",
            ".pons/lanes/app/one/target/debug/other",
            "npm/cache",
        ]
        .map(|f| home.join(f));
        for file in &files {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        // As cargo does.
        std::fs::remove_file(&files[0]).unwrap();
        std::fs::hard_link(&files[1], &files[0]).unwrap();
        std::fs::create_dir(home.join("npm/bin")).unwrap();
        std::os::unix::fs::symlink(&files[3], home.join("npm/bin/codex")).unwrap();
        places.path = vec![home.join("npm/bin")];
        places.own = vec![files[0].clone()];
        let sandbox = places.sandbox(Work::Lane(&lane)).unwrap();
        let Some(written) = written(&sandbox, &files) else {
            return;
        };
        assert_eq!(written, files[5..]);
        let inside = |script: &str| {
            let mut sh = sandbox.command("/bin/sh").unwrap();
            let status = sh.args(["-c", script]).current_dir(&lane).status();
            status.unwrap().success()
        };
        assert!(!inside("echo x > new && mv -f new target/debug/pons"));
        assert!(!inside("mv target/debug target/moved"));
        // What cargo does to build another.
        assert!(inside("cd target/debug && mv -f other deps/pons-1"));
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"");
    }

    #[test]
    fn a_lane_of_a_repo_that_isnt_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let mut places = machine(&home);
        places.repos.clear();
        let sandbox = places.sandbox(Work::Lane(&home.join("lanes/one"))).unwrap();
        assert!(sandbox.read_only.contains(&home.join("code/other")));
        assert!(sandbox.read_only.contains(&home.join("lanes")));
        assert_eq!(sandbox.writable[0], home.join("lanes/one"));
    }

    #[test]
    fn a_chat_needs_to_know_where_its_lanes_are() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let gone = home.join("code/gone");
        let err = machine(&home).sandbox(Work::Chat(&gone)).unwrap_err();
        assert!(err.contains("config.toml"), "{err}");
        // For the general chat it's one repo less.
        let general = home.join(".pons/general");
        let sandbox = machine(&home).sandbox(Work::Chat(&general)).unwrap();
        assert_eq!(
            sandbox.lanes,
            [home.join(".pons/lanes/app"), home.join("lanes")]
        );
    }
}
