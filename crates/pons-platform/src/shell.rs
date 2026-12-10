//! The shell for command lines people write: checks, previews, deploy
//! commands and `!` commands. `sh` everywhere but Windows, which usually
//! doesn't have one: there it's `cmd`, unless the machine is set to
//! PowerShell or to a `sh` on PATH (Git Bash).

use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Sh,
    /// Windows only, like the rest.
    Cmd,
    /// Windows PowerShell, which every Windows has.
    PowerShell,
    /// PowerShell 7, installed separately.
    Pwsh,
}

impl Shell {
    pub const DEFAULT: Shell = if cfg!(windows) { Shell::Cmd } else { Shell::Sh };

    pub fn parse(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "sh" => Ok(Shell::Sh),
            "cmd" => Ok(Shell::Cmd),
            "powershell" => Ok(Shell::PowerShell),
            "pwsh" => Ok(Shell::Pwsh),
            _ => Err(format!(
                "{name:?} isn't a shell Pons runs commands with (use \"cmd\", \"powershell\", \"pwsh\" or \"sh\")"
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shell::Sh => "sh",
            Shell::Cmd => "cmd",
            Shell::PowerShell => "powershell",
            Shell::Pwsh => "pwsh",
        }
    }

    /// How the shell writes an environment variable.
    pub fn var(self, name: &str) -> String {
        match self {
            Shell::Sh => format!("${name}"),
            Shell::Cmd => format!("%{name}%"),
            Shell::PowerShell | Shell::Pwsh => format!("$env:{name}"),
        }
    }

    /// A command that runs `text` in this shell.
    pub fn command(self, text: &str) -> Result<Command, String> {
        if self == Shell::Sh {
            let mut command = Command::new("sh");
            command.arg("-c").arg(text);
            return Ok(command);
        }
        #[cfg(not(windows))]
        {
            Err(format!("{} only runs on Windows", self.name()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            let mut command = match self {
                Shell::Cmd => Command::new(system_file("cmd.exe")),
                Shell::PowerShell => {
                    Command::new(system_file(r"WindowsPowerShell\v1.0\powershell.exe"))
                }
                _ => Command::new("pwsh"),
            };
            if self == Shell::Cmd {
                check_cmd(text)?;
                // With /s, cmd takes everything between the outer quotes as
                // it is. No escaping: cmd doesn't parse arguments the way
                // other programs do.
                command
                    .args(["/d", "/s", "/c"])
                    .raw_arg(format!("\"{}\"", text.trim()));
            } else {
                command
                    .args(["-NoProfile", "-NonInteractive", "-OutputFormat", "Text"])
                    .args(["-ExecutionPolicy", "Bypass", "-EncodedCommand"])
                    .arg(encode(&powershell_script(text)));
            }
            Ok(command)
        }
    }
}

/// `s` quoted for `sh`, as one word.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A `sh` script to use as `RUSTC_WRAPPER` (Unix only) that sends each
/// compile through the sccache at `sccache` with the config at `conf` alone
/// and its server on the socket at `socket`, while that config is there
/// (checked at each compile), and otherwise runs the compiler alone. Every
/// `SCCACHE_*` setting it's given is dropped first, so the run's
/// environment can't add any.
pub fn sccache_wrapper_script(sccache: &str, conf: &str, socket: &str) -> String {
    format!(
        r#"#!/bin/sh
# Pons's rustc wrapper for this repo's build cache, written by Pons. Each
# compile follows the settings as they are: through Pons's own sccache, with
# Pons's config alone, while that config is there; otherwise the compiler
# alone.
for v in $(env | sed -n 's/^\(SCCACHE_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
conf={conf}
sccache={sccache}
if [ -f "$conf" ] && [ -x "$sccache" ]; then
  SCCACHE_CONF="$conf"
  SCCACHE_SERVER_UDS={socket}
  export SCCACHE_CONF SCCACHE_SERVER_UDS
  exec "$sccache" "$@"
fi
exec "$@"
"#,
        conf = sh_quote(conf),
        sccache = sh_quote(sccache),
        socket = sh_quote(socket),
    )
}

/// A file in `C:\Windows\System32`, by its full path: what PATH says doesn't
/// matter.
#[cfg(windows)]
fn system_file(name: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    std::path::Path::new(&root).join("System32").join(name)
}

/// `cmd /c` stops at the end of the first line, so a check of several lines
/// would pass after running only its first.
#[cfg_attr(not(windows), allow(dead_code))]
fn check_cmd(text: &str) -> Result<(), String> {
    if text.trim().contains(['\n', '\r']) {
        return Err(
            "cmd runs only one line, and this command has several: join them with &&, or set this machine's shell to powershell, pwsh or sh"
                .into(),
        );
    }
    Ok(())
}

/// The script, ending with the status of its last command as `sh -c` would
/// (PowerShell on its own reports any failure as 1).
#[cfg_attr(not(windows), allow(dead_code))]
fn powershell_script(text: &str) -> String {
    format!(
        "$ProgressPreference = 'SilentlyContinue'\n{text}\n\
         if ($?) {{ exit 0 }} elseif ($LASTEXITCODE) {{ exit $LASTEXITCODE }} else {{ exit 1 }}\n"
    )
}

/// UTF-16LE in base64, for `-EncodedCommand`: no quoting to get wrong.
#[cfg_attr(not(windows), allow(dead_code))]
fn encode(script: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .chain(&[0, 0])
            .take(3)
            .fold(0u32, |n, b| n << 8 | u32::from(*b));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for shell in [Shell::Sh, Shell::Cmd, Shell::PowerShell, Shell::Pwsh] {
            assert_eq!(Shell::parse(shell.name()), Ok(shell));
        }
        assert!(Shell::parse("fish").unwrap_err().contains("powershell"));
        assert_eq!(Shell::Cmd.var("PORT"), "%PORT%");
        assert_eq!(Shell::Sh.var("PORT"), "$PORT");
    }

    #[test]
    fn several_lines_are_refused_for_cmd() {
        assert!(check_cmd("cargo test && cargo fmt\n").is_ok());
        assert!(check_cmd("cargo test\ncargo fmt").is_err());
    }

    #[test]
    fn encoded_commands() {
        // As `[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes(…))`.
        assert_eq!(encode("dir"), "ZABpAHIA");
        assert_eq!(encode("ls"), "bABzAA==");
        assert_eq!(encode("a"), "YQA=");
    }

    #[cfg(not(windows))]
    #[test]
    fn sh_is_the_default() {
        assert_eq!(Shell::DEFAULT, Shell::Sh);
        let out = Shell::Sh
            .command("echo \"a b\"; exit 3")
            .unwrap()
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"a b\n");
        assert_eq!(out.status.code(), Some(3));
        assert!(Shell::Cmd.command("dir").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_shells_run_and_report_their_exit_code() {
        let run = |shell: Shell, text: &str| {
            let out = shell.command(text).unwrap().output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            (text, out.status.code())
        };
        assert_eq!(
            run(Shell::Cmd, r#"echo "a b" & exit 3"#),
            (r#""a b""#.to_owned(), Some(3))
        );
        assert_eq!(
            run(Shell::PowerShell, "Write-Output \"a b\""),
            ("a b".to_owned(), Some(0))
        );
        assert_eq!(run(Shell::PowerShell, "cmd /c exit 3").1, Some(3));
        assert_eq!(run(Shell::PowerShell, "throw 'no'").1, Some(1));
        assert_eq!(run(Shell::PowerShell, "Get-Item C:\\nope-nope").1, Some(1));
    }
}
