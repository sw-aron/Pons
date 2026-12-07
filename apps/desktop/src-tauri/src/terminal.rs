//! Open in Terminal (#147): a chat's code block (or `!` command) opened in
//! the person's terminal app, in the chat's directory, with the command run
//! there. Best for long-running things like dev servers.
//!
//! The command never goes through a string that another shell or AppleScript
//! parses for us: Pons writes a small script (mode 0700, in the temp
//! directory, deleted as it starts) that prints `$ <command>`, runs it with
//! the login shell in the directory (both single-quoted), then stays in an
//! interactive login shell. Each app is told only the script's path:
//! Terminal by `open -a Terminal`, iTerm by AppleScript with the path as an
//! argument, Ghostty with `-e`, Warp with a launch configuration.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Single-quote for a POSIX shell.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The script that runs `command` in `dir` and then leaves a shell open.
fn script(dir: &Path, command: &str, shell: &Path) -> String {
    let shell = quote(&shell.to_string_lossy());
    format!(
        "#!/bin/sh\nrm -f \"$0\"\ncd {dir} || exit 1\nprintf '%s\\n' {shown}\n{shell} -lc {command}\nexec {shell} -l\n",
        dir = quote(&dir.to_string_lossy()),
        shown = quote(&format!("$ {command}")),
        command = quote(command),
    )
}

fn write_script(dir: &Path, command: &str) -> Result<PathBuf, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path =
        std::env::temp_dir().join(format!("pons-run-{}-{nanos}.command", std::process::id()));
    let shell = pons_api::chat::shell::login_shell();
    std::fs::write(&path, script(dir, command, &shell))
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("making {} executable: {e}", path.display()))?;
    }
    Ok(path)
}

/// A Warp launch configuration that runs the script (YAML; JSON strings are
/// valid YAML scalars).
fn warp_config(dir: &Path, script: &Path) -> String {
    let s = |v: &str| serde_json::to_string(v).unwrap();
    format!(
        "---\nname: Pons run\nwindows:\n  - tabs:\n      - title: Pons\n        layout:\n          cwd: {}\n          commands:\n            - exec: {}\n",
        s(&dir.to_string_lossy()),
        s(&quote(&script.to_string_lossy())),
    )
}

fn run(mut command: Command) -> Result<(), String> {
    let out = command
        .output()
        .map_err(|e| format!("couldn't start {:?}: {e}", command.get_program()))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// Open `app` (terminal, iterm, ghostty or warp; default Terminal) in `dir`
/// and run `command` there. Only on the person's click.
#[tauri::command]
pub fn open_in_terminal(dir: String, command: String, app: Option<String>) -> Result<(), String> {
    if cfg!(windows) {
        return Err("opening a terminal isn't supported on Windows yet; copy the command".into());
    }
    let dir = PathBuf::from(dir);
    if !dir.is_dir() {
        return Err(format!("{} isn't a folder", dir.display()));
    }
    let command = command.trim();
    if command.is_empty() {
        return Err("the command is empty".into());
    }
    let app = app.unwrap_or_else(|| "terminal".into());
    let script = write_script(&dir, command)?;
    let path = script.to_string_lossy().into_owned();
    let opened = match app.as_str() {
        "terminal" => {
            let mut c = Command::new("open");
            c.args(["-a", "Terminal", &path]);
            run(c)
        }
        "iterm" => {
            let mut c = Command::new("osascript");
            c.arg("-e")
                .arg(
                    "on run argv\n\
                     tell application \"iTerm\"\n\
                     activate\n\
                     set w to (create window with default profile)\n\
                     tell current session of w to write text (item 1 of argv)\n\
                     end tell\n\
                     end run",
                )
                .arg(quote(&path));
            run(c)
        }
        "ghostty" => {
            let mut c = Command::new("open");
            c.args(["-na", "Ghostty", "--args", "-e", &path]);
            run(c)
        }
        "warp" => {
            let configs = std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("HOME isn't set")?
                .join(".warp/launch_configurations");
            std::fs::create_dir_all(&configs)
                .map_err(|e| format!("creating {}: {e}", configs.display()))?;
            std::fs::write(configs.join("pons-run.yaml"), warp_config(&dir, &script))
                .map_err(|e| format!("writing the Warp launch configuration: {e}"))?;
            let mut c = Command::new("open");
            c.arg("warp://launch/pons-run.yaml");
            run(c)
        }
        other => Err(format!(
            "unknown terminal app {other:?} (terminal, iterm, ghostty or warp)"
        )),
    };
    opened.map_err(|e| {
        let _ = std::fs::remove_file(&script);
        format!("couldn't open {app}: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_quotes_the_directory_and_command() {
        let text = script(
            Path::new("/tmp/it's here"),
            "echo 'hi' && npx expo start",
            Path::new("/bin/zsh"),
        );
        assert!(text.contains("cd '/tmp/it'\\''s here' || exit 1"), "{text}");
        assert!(
            text.contains("'/bin/zsh' -lc 'echo '\\''hi'\\'' && npx expo start'"),
            "{text}"
        );
        assert!(text.ends_with("exec '/bin/zsh' -l\n"));
    }

    #[cfg(unix)]
    #[test]
    fn the_script_runs_the_command_in_the_directory() {
        let tmp = std::env::temp_dir().join(format!("pons-term-test-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        // Without the trailing interactive shell, so it ends.
        let text = script(&tmp, "pwd; echo \"$((1+1))\"", Path::new("/bin/sh"));
        let text = text.replace("exec '/bin/sh' -l\n", "");
        let file = tmp.join("run.sh");
        std::fs::write(&file, text).unwrap();
        let out = Command::new("/bin/sh").arg(&file).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("$ pwd;"), "{stdout}");
        assert!(stdout.contains("pons-term-test"), "{stdout}");
        assert!(stdout.trim_end().ends_with('2'), "{stdout}");
        assert!(!file.exists(), "the script removes itself");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn warp_config_is_quoted() {
        let yaml = warp_config(Path::new("/a \"b\""), Path::new("/tmp/x y.command"));
        assert!(yaml.contains("cwd: \"/a \\\"b\\\"\""), "{yaml}");
        assert!(yaml.contains("exec: \"'/tmp/x y.command'\""), "{yaml}");
    }
}
