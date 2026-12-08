//! `pons supervise`: the wrapper around a background command on Windows
//! (what an `sh` script is elsewhere).

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::Command;

use super::{imp, program};
use crate::shell::Shell;

/// The hidden `pons` subcommand that calls [`supervise`].
pub const SUPERVISE: &str = "supervise";

/// Run a command in a job of its own, wait for it and write its exit code to
/// `exit`. Returns the exit code to end this process with; what the command
/// left running ends then too. `run` is a program and its arguments, or with
/// `shell` one command line.
pub fn supervise(exit: &Path, stdin: Option<&Path>, shell: Option<&str>, run: &[OsString]) -> i32 {
    let code = match imp::own_job() {
        Ok(job) => {
            // Until this process ends: closing it would end this process.
            std::mem::forget(job);
            wait(stdin, shell, run).unwrap_or_else(|e| {
                eprintln!("{e}");
                127
            })
        }
        // It couldn't be stopped, so it doesn't start.
        Err(e) => {
            eprintln!("pons: can't make a job object for this command: {e}");
            126
        }
    };
    if let Err(e) = write_exit(exit, code) {
        eprintln!("pons: writing {}: {e}", exit.display());
    }
    code
}

fn wait(stdin: Option<&Path>, shell: Option<&str>, run: &[OsString]) -> Result<i32, String> {
    let (first, args) = run.split_first().ok_or("nothing to run")?;
    let mut command = match shell {
        Some(shell) => {
            let text = first.to_str().ok_or("the command isn't valid Unicode")?;
            Shell::parse(shell)?.command(text)?
        }
        None => {
            let mut command = Command::new(program(first));
            command.args(args);
            command
        }
    };
    if let Some(path) = stdin {
        let file = File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
        command.stdin(file);
    }
    let status = command.status().map_err(|e| {
        let program = Path::new(command.get_program());
        let batch = program
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("cmd") || x.eq_ignore_ascii_case("bat"));
        // Rust refuses arguments cmd could misread, such as ones of several
        // lines.
        let hint = if batch && e.kind() == io::ErrorKind::InvalidInput {
            " (a batch file can't be given these arguments safely; install the program's native version, an .exe)"
        } else {
            ""
        };
        format!("could not start {}: {e}{hint}", program.display())
    })?;
    Ok(status.code().unwrap_or(1))
}

/// Write to a temp file and rename it, so readers never see an empty one.
fn write_exit(exit: &Path, code: i32) -> io::Result<()> {
    let mut tmp = exit.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, format!("{code}\n"))?;
    std::fs::rename(&tmp, exit)
}
