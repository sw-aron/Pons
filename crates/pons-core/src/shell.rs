//! The shell this machine runs people's command lines with: checks,
//! previews, deploy commands and `!` commands.
//!
//! `sh` on macOS and Linux. On Windows, `$PONS_SHELL`, else `shell` in
//! `~/.pons/machine.toml`, else `cmd`:
//!
//! ```toml
//! shell = "powershell"   # or "cmd", "pwsh", "sh" (Git Bash's, on PATH)
//! ```
//!
//! It's the machine's, not the repo's: the same `pons.toml` runs on several.

use std::path::Path;

pub use pons_platform::shell::Shell;
use serde::Deserialize;

#[derive(Default, Deserialize)]
struct MachineFile {
    shell: Option<String>,
}

/// This machine's shell.
pub fn configured() -> Result<Shell, String> {
    if !cfg!(windows) {
        return Ok(Shell::DEFAULT);
    }
    choose(
        std::env::var("PONS_SHELL").ok(),
        &crate::registry::pons_home().join("machine.toml"),
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn choose(env: Option<String>, file: &Path) -> Result<Shell, String> {
    if let Some(name) = env.filter(|n| !n.trim().is_empty()) {
        return Shell::parse(&name).map_err(|e| format!("$PONS_SHELL: {e}"));
    }
    let named = match std::fs::read_to_string(file) {
        Ok(text) => toml::from_str::<MachineFile>(&text)
            .map_err(|e| format!("invalid {}: {e}", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => MachineFile::default(),
        Err(e) => return Err(format!("reading {}: {e}", file.display())),
    };
    match named.shell {
        Some(name) => Shell::parse(&name).map_err(|e| format!("{}: {e}", file.display())),
        None => Ok(Shell::DEFAULT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_wins_over_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("machine.toml");
        assert_eq!(choose(None, &file), Ok(Shell::DEFAULT));
        std::fs::write(&file, "shell = \"powershell\"\n").unwrap();
        assert_eq!(choose(None, &file), Ok(Shell::PowerShell));
        assert_eq!(choose(Some(" ".into()), &file), Ok(Shell::PowerShell));
        assert_eq!(choose(Some("pwsh".into()), &file), Ok(Shell::Pwsh));
        std::fs::write(&file, "shell = \"fish\"\n").unwrap();
        assert!(choose(None, &file).unwrap_err().contains("machine.toml"));
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_always_uses_sh() {
        assert_eq!(configured(), Ok(Shell::Sh));
    }
}
