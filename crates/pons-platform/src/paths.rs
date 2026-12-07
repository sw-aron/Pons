//! Paths that look the same to Pons on every platform.

use std::io;
use std::path::{Path, PathBuf};

/// `std::fs::canonicalize`, without the `\\?\` prefix Windows puts on the
/// result whenever the plain form means the same: git, cmd and people don't
/// understand that prefix.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    #[cfg(not(windows))]
    {
        std::fs::canonicalize(path)
    }
    #[cfg(windows)]
    {
        dunce::canonicalize(path)
    }
}

/// A path inside a repo as git and Pons's globs write it: with `/`, also on
/// Windows.
pub fn to_slash(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        slashes(&text)
    } else {
        text.into_owned()
    }
}

fn slashes(text: &str) -> String {
    text.replace('\\', "/")
}

/// An absolute path as Claude Code's permission rules write it: `//` and the
/// path.
///
/// An error on Windows. `//c/Users/…` is the form there, and it stops the
/// usual spellings of a path, but in Full access (`bypassPermissions`) Claude
/// Code writes to the same file as `\\.\C:\…`, `\\?\C:\…` or by its 8.3 short
/// name, whatever the rule (seen with 2.1.282; SPEC, Windows). So nothing that
/// relies on such a rule runs there. To change that, see all of those refused.
pub fn claude_rule(path: &Path) -> Result<String, String> {
    claude_rules_work(cfg!(windows))?;
    Ok(format!("/{}", path.to_string_lossy()))
}

/// Whether Claude Code may be relied on to keep to [`claude_rule`]s here, to
/// find out before anything is set up for it.
pub fn claude_rules() -> Result<(), String> {
    claude_rules_work(cfg!(windows))
}

fn claude_rules_work(windows: bool) -> Result<(), String> {
    if windows {
        return Err("Pons doesn't run Claude Code on Windows yet: it doesn't always obey the rules there that keep it out of your main checkout and Pons's own files (see SPEC, Windows)".into());
    }
    Ok(())
}

/// Whether Pons has verified Codex's protection of paths outside a lane in
/// every approval mode it offers. A shell-only sandbox probe isn't enough:
/// Full access disables the sandbox, and native edits must be checked too.
pub fn codex_agents() -> Result<(), String> {
    codex_agents_work(cfg!(windows))
}

fn codex_agents_work(windows: bool) -> Result<(), String> {
    if windows {
        return Err("Pons doesn't run Codex lane agents on Windows yet: protection of your main checkout and Pons's own files hasn't been verified for native edits and every approval mode; Full access bypasses the sandbox (see SPEC, Windows)".into());
    }
    Ok(())
}

/// Whether a file or folder can have this name here. Windows keeps some
/// (`nul`, `con.txt`) for devices and drops a dot or space at the end, so
/// `x.` would be `x`.
pub fn usable_name(name: &str) -> bool {
    !cfg!(windows) || windows_usable_name(name)
}

fn windows_usable_name(name: &str) -> bool {
    if name.ends_with(['.', ' ']) || name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let stem = stem.to_ascii_lowercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))
        })
    };
    !matches!(
        stem.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) && !numbered("com")
        && !numbered("lpt")
}

/// Whether a git URL is really a path on a Windows drive (`C:\x`, `c:/x`),
/// not `host:path`.
pub fn is_drive_path(url: &str) -> bool {
    let b = url.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_agents_need_verified_path_protection() {
        let refused = codex_agents_work(true).unwrap_err();
        assert!(refused.contains("Codex lane agents on Windows"));
        assert!(refused.contains("Full access bypasses the sandbox"));
        codex_agents_work(false).unwrap();
        assert_eq!(codex_agents().is_err(), cfg!(windows));
    }

    #[test]
    fn names_windows_keeps() {
        for ok in ["fix-login", "console", "com10", "a.b", "nullable", ".git"] {
            assert!(windows_usable_name(ok), "{ok}");
        }
        for no in [
            "nul", "NUL", "con.txt", "com1", "Lpt9.log", "x.", "x ", "a:b", "a|b",
        ] {
            assert!(!windows_usable_name(no), "{no}");
        }
        #[cfg(unix)]
        assert!(usable_name("nul"));
    }

    #[test]
    fn drive_paths() {
        assert!(is_drive_path(r"C:\repos\origin.git"));
        assert!(is_drive_path("c:/repos/origin.git"));
        assert!(!is_drive_path("git@github.com:me/app.git"));
        assert!(!is_drive_path("h:me/app.git"));
    }

    #[test]
    fn claude_rules_are_refused_on_windows() {
        let refused = claude_rules_work(true).unwrap_err();
        assert!(refused.contains("Claude Code on Windows"), "{refused}");
        claude_rules_work(false).unwrap();
        assert_eq!(claude_rules().is_err(), cfg!(windows));
        let rule = claude_rule(Path::new("/r/app"));
        if cfg!(windows) {
            assert_eq!(rule, Err(refused));
        } else {
            assert_eq!(rule.unwrap(), "//r/app");
        }
    }

    #[test]
    fn slashed() {
        assert_eq!(slashes(r"src\a\b.rs"), "src/a/b.rs");
        // A backslash is an ordinary character in a Unix file name.
        #[cfg(unix)]
        assert_eq!(to_slash(Path::new(r"src/a\b")), r"src/a\b");
    }

    #[test]
    fn canonical_paths_have_no_verbatim_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let path = canonicalize(tmp.path()).unwrap();
        assert!(!path.to_string_lossy().starts_with(r"\\?\"));
        assert!(path.is_dir());
    }
}
