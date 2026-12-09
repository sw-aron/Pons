//! What this computer still needs before it can run chats (L118): the
//! desktop app's setup page asks every few seconds, so this is cheap to call.
//!
//! - [`extend_process_path`]: agents' usual install folders, added to the
//!   end of a long-running process's PATH. launchd gives `ponsd` a short
//!   PATH without `~/.local/bin`, where Claude Code's and Codex's own
//!   installers put them.
//! - [`agent_setup`]: whether each CLI is installed and signed in. Looking
//!   for the file is done every time; the CLI itself is only run again when
//!   its file or its sign-in files changed, or the last answer is old.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use pons_core::agent_settings::SUBSCRIPTIONS;
use serde::Serialize;

use crate::agent_options::{self, SubscriptionStatus};

/// How long a CLI's "signed in" answer holds while nothing changed.
const SIGNED_IN_FOR: Duration = Duration::from_secs(60);
/// The same for "signed out", or no answer.
const SIGNED_OUT_FOR: Duration = Duration::from_secs(20);

/// PATH as it was before [`extend_process_path`]: what the person's terminal
/// has (the app takes its PATH from the login shell).
static ORIGINAL_PATH: OnceLock<Option<OsString>> = OnceLock::new();

/// Where `claude` and `codex` get installed, best first.
pub(crate) fn usual_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        ".local/bin",
        ".claude/local",
        ".npm-global/bin",
        ".bun/bin",
        ".volta/bin",
        "Library/pnpm",
        ".local/share/pnpm",
    ]
    .iter()
    .map(|d| home.join(d))
    .collect();
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/home/linuxbrew/.linuxbrew/bin",
        ]
        .map(PathBuf::from),
    );
    // npm's global folder under nvm, one per Node version; newest first.
    let mut nvm: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(home.join(".nvm/versions/node"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let version = e
                .file_name()
                .to_string_lossy()
                .trim_start_matches('v')
                .split('.')
                .map(|n| n.parse().unwrap_or(0))
                .collect();
            (version, e.path().join("bin"))
        })
        .collect();
    nvm.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.extend(nvm.into_iter().map(|(_, dir)| dir));
    dirs
}

/// `path` with `dirs` it lacks at the end, so whatever it finds now it still
/// finds. Folders that don't exist yet count: they're looked in at each use.
fn extended(path: &OsStr, dirs: &[PathBuf]) -> Option<OsString> {
    let mut all: Vec<PathBuf> = std::env::split_paths(path).collect();
    for dir in dirs {
        if !all.contains(dir) {
            all.push(dir.clone());
        }
    }
    std::env::join_paths(all).ok()
}

/// Add agents' usual install folders to the end of this process's PATH, so
/// one installed while it runs is found and can be started. Does nothing on
/// Windows (agents don't run there) or under the test guard.
///
/// # Safety
///
/// Like `std::env::set_var`: call it before any other thread exists.
pub unsafe fn extend_process_path() {
    if cfg!(windows) || crate::agent_guard::active() {
        return;
    }
    let path = std::env::var_os("PATH");
    let _ = ORIGINAL_PATH.set(path.clone());
    let Some(home) = pons_platform::home_dir() else {
        return;
    };
    if let Some(path) = extended(&path.unwrap_or_default(), &usual_dirs(&home)) {
        // SAFETY: the caller guarantees no other thread exists.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// One agent CLI on this computer.
#[derive(Debug, Clone, Serialize)]
pub struct AgentCli {
    pub installed: bool,
    /// None: couldn't tell. Only `Some(false)` means signed out.
    pub signed_in: Option<bool>,
    /// How to run it in a terminal: its name, or its path when the
    /// terminal wouldn't find the name.
    pub command: String,
}

/// What the setup page goes by.
#[derive(Debug, Clone, Serialize)]
pub struct AgentSetup {
    /// `macos`, `linux` or `windows`.
    pub os: String,
    /// Whether Pons runs agents on this system at all (not on Windows yet).
    pub agents_run: bool,
    /// A chat has worked on this computer before, or the general chat has
    /// something in it: it isn't being set up for the first time.
    pub used: bool,
    /// The folder to open a terminal in.
    pub home: String,
    pub claude: AgentCli,
    pub codex: AgentCli,
}

/// What an answer about a CLI depends on: when one of these files appears,
/// goes or changes, it's asked again.
type Fingerprint = Vec<Option<SystemTime>>;

struct Known {
    path: PathBuf,
    files: Fingerprint,
    at: Instant,
    signed_in: Option<bool>,
}

static KNOWN: Mutex<[Option<Known>; SUBSCRIPTIONS.len()]> = Mutex::new([const { None }; 2]);

/// The files signing in to a CLI writes.
fn sign_in_files(name: &str, home: &Path) -> Vec<PathBuf> {
    let env_dir = |var: &str| std::env::var_os(var).map(PathBuf::from);
    match name {
        "claude" => {
            let config = env_dir("CLAUDE_CONFIG_DIR");
            vec![
                config.as_deref().unwrap_or(home).join(".claude.json"),
                config
                    .unwrap_or_else(|| home.join(".claude"))
                    .join(".credentials.json"),
            ]
        }
        _ => vec![
            env_dir("CODEX_HOME")
                .unwrap_or_else(|| home.join(".codex"))
                .join("auth.json"),
        ],
    }
}

fn fingerprint(path: &Path, sign_in: &[PathBuf]) -> Fingerprint {
    std::iter::once(path)
        .chain(sign_in.iter().map(PathBuf::as_path))
        .map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
        .collect()
}

/// Whether a CLI is signed in: what `known` says if it still holds, else
/// `ask` (which runs the CLI).
fn signed_in(
    known: &mut Option<Known>,
    path: &Path,
    files: Fingerprint,
    force: bool,
    ask: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    if !force
        && let Some(k) = known
        && k.path == path
        && k.files == files
        && k.at.elapsed()
            < if k.signed_in == Some(true) {
                SIGNED_IN_FOR
            } else {
                SIGNED_OUT_FOR
            }
    {
        return k.signed_in;
    }
    let signed_in = ask();
    *known = Some(Known {
        path: path.to_path_buf(),
        files,
        at: Instant::now(),
        signed_in,
    });
    signed_in
}

/// How to run the CLI at `path` in a terminal whose PATH is `terminal`.
fn terminal_command(name: &str, path: &Path, terminal: Option<&OsStr>, home: &Path) -> String {
    let found = terminal.is_some_and(|t| std::env::split_paths(t).any(|d| d.join(name) == path));
    if found {
        return name.to_owned();
    }
    let plain = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
    };
    if let Ok(rest) = path.strip_prefix(home)
        && let Some(rest) = rest.to_str()
        && plain(rest)
    {
        return format!("~/{rest}");
    }
    let full = path.display().to_string();
    if plain(&full) {
        full
    } else {
        format!("'{}'", full.replace('\'', "'\\''"))
    }
}

fn agent_cli(index: usize, home: &Path, force: bool) -> AgentCli {
    let name = SUBSCRIPTIONS[index];
    let Some(path) = agent_options::find(name) else {
        return AgentCli {
            installed: false,
            signed_in: None,
            command: name.to_owned(),
        };
    };
    let files = fingerprint(&path, &sign_in_files(name, home));
    let signed_in = {
        // Held while the CLI runs, so a second caller waits for its answer.
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        signed_in(&mut known[index], &path, files, force, || {
            let SubscriptionStatus { signed_in, .. } = agent_options::detect_one(name);
            signed_in
        })
    };
    let process_path = std::env::var_os("PATH");
    let terminal = ORIGINAL_PATH
        .get()
        .and_then(Option::as_deref)
        .or(process_path.as_deref());
    AgentCli {
        installed: true,
        signed_in,
        command: terminal_command(name, &path, terminal, home),
    }
}

/// Whether a chat under `chats` (`~/.pons/chat`) has been answered, or the
/// general chat has had a turn at all.
fn used(chats: &Path, is_general: impl Fn(&Path) -> bool) -> bool {
    #[derive(serde::Deserialize)]
    struct Saved {
        #[serde(default)]
        repo: String,
        #[serde(default)]
        turns: u64,
        #[serde(default)]
        total_tokens: u64,
        #[serde(default)]
        queue: Vec<serde::de::IgnoredAny>,
    }
    std::fs::read_dir(chats)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read(e.path().join("chat.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
        .any(|s| {
            s.total_tokens > 0
                || ((s.turns > 0 || !s.queue.is_empty()) && is_general(Path::new(&s.repo)))
        })
}

/// What this computer still needs to run chats. `force` runs the CLIs even
/// if their last answers still hold (the person asked to check again).
pub fn agent_setup(force: bool) -> AgentSetup {
    let home = pons_platform::home_dir().unwrap_or_default();
    let agents_run = pons_platform::paths::claude_rules().is_ok();
    let pons_home = pons_core::registry::pons_home();
    let cli = |name: &str| {
        let index = SUBSCRIPTIONS.iter().position(|s| *s == name).unwrap_or(0);
        agent_cli(index, &home, force)
    };
    // Read history after the potentially slow CLI probes: a first message
    // may have arrived while they were running.
    let claude = cli("claude");
    let codex = cli("codex");
    AgentSetup {
        os: std::env::consts::OS.to_owned(),
        agents_run,
        used: used(&pons_home.join("chat"), crate::chat::general::is_general),
        claude,
        codex,
        home: home.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn usual_folders_go_last_and_once() {
        let home = Path::new("/nonexistent/me");
        let dirs = usual_dirs(home);
        let path = extended(OsStr::new("/opt/homebrew/bin:/usr/bin"), &dirs).unwrap();
        let path = path.to_str().unwrap();
        assert!(path.starts_with("/opt/homebrew/bin:/usr/bin:/nonexistent/me/.local/bin:"));
        assert_eq!(path.matches("/opt/homebrew/bin").count(), 1);
        // Twice changes nothing.
        assert_eq!(extended(OsStr::new(path), &dirs).unwrap(), path);
    }

    #[cfg(unix)]
    #[test]
    fn nvm_folders_are_newest_first() {
        let home = tempfile::tempdir().unwrap();
        for v in ["v9.1.0", "v22.3.1", "v20.0.0"] {
            std::fs::create_dir_all(home.path().join(".nvm/versions/node").join(v)).unwrap();
        }
        let dirs = usual_dirs(home.path());
        let nvm: Vec<_> = dirs
            .iter()
            .filter_map(|d| d.parent()?.file_name()?.to_str())
            .filter(|n| n.starts_with('v'))
            .collect();
        assert_eq!(nvm, ["v22.3.1", "v20.0.0", "v9.1.0"]);
    }

    #[test]
    fn the_cli_runs_again_only_when_something_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let (bin, auth) = (tmp.path().join("claude"), tmp.path().join("auth.json"));
        std::fs::write(&bin, "").unwrap();
        let files = || fingerprint(&bin, std::slice::from_ref(&auth));
        let mut known = None;
        let no = |known: &mut Option<Known>, files| {
            signed_in(known, &bin, files, false, || panic!("ran the CLI"))
        };
        let out = signed_in(&mut known, &bin, files(), false, || Some(false));
        assert_eq!(out, Some(false));
        assert_eq!(no(&mut known, files()), Some(false));
        // Signing in writes a file.
        std::fs::write(&auth, "{}").unwrap();
        let now = signed_in(&mut known, &bin, files(), false, || Some(true));
        assert_eq!(now, Some(true));
        assert_eq!(no(&mut known, files()), Some(true));
        // Check again, and an old answer.
        assert_eq!(
            signed_in(&mut known, &bin, files(), true, || Some(false)),
            Some(false)
        );
        if let Some(old) = Instant::now().checked_sub(SIGNED_OUT_FOR) {
            known.as_mut().unwrap().at = old;
            assert_eq!(signed_in(&mut known, &bin, files(), false, || None), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_terminal_gets_a_command_it_finds() {
        let home = Path::new("/Users/me");
        let cmd = |path: &str| {
            let path = Path::new(path);
            terminal_command("claude", path, Some(OsStr::new("/usr/bin:/opt/bin")), home)
        };
        assert_eq!(cmd("/opt/bin/claude"), "claude");
        assert_eq!(cmd("/Users/me/.local/bin/claude"), "~/.local/bin/claude");
        assert_eq!(cmd("/Users/me/a b/claude"), "'/Users/me/a b/claude'");
        assert_eq!(cmd("/else/claude"), "/else/claude");
    }

    #[test]
    fn a_computer_is_used_once_a_chat_was_answered() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, general) = (tmp.path().join("chat"), tmp.path().join("general"));
        let save = |name: &str, repo: &Path, turns: u64, tokens: u64| {
            let dir = chats.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let state = serde_json::json!({"repo": repo, "turns": turns, "total_tokens": tokens});
            std::fs::write(dir.join("chat.json"), state.to_string()).unwrap();
        };
        assert!(!used(&chats, |r| r == general));
        // Opened, or a message that couldn't be answered.
        save("general", &general, 0, 0);
        save("repo", Path::new("/r"), 2, 0);
        assert!(!used(&chats, |r| r == general));
        save("repo", Path::new("/r"), 2, 900);
        assert!(used(&chats, |r| r == general));
        // Anything said in the general chat is worth keeping in reach.
        save("repo", Path::new("/r"), 0, 0);
        save("general", &general, 1, 0);
        assert!(used(&chats, |r| r == general));
        // A queued message is history even if no CLI has started yet.
        std::fs::write(
            chats.join("general/chat.json"),
            serde_json::json!({"repo": general, "queue": [{"text": "hello"}]}).to_string(),
        )
        .unwrap();
        assert!(used(&chats, |r| r == general));
    }
}
