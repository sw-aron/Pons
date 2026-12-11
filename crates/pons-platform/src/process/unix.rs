use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::{Background, Run};

pub fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(target_vendor = "apple")]
pub fn exe_of(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: a buffer of the size given.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    let len = usize::try_from(len).ok().filter(|len| *len > 0)?;
    buf.truncate(len);
    Some(std::ffi::OsString::from_vec(buf).into())
}

#[cfg(not(target_vendor = "apple"))]
pub fn exe_of(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// A group that's gone already (the usual reason this fails) is fine.
fn signal_group(signal: &str, pid: u32) {
    let _ = Command::new("kill")
        .args([signal, &format!("-{pid}")])
        .stderr(Stdio::null())
        .status();
}

pub fn terminate(pid: u32) -> io::Result<()> {
    signal_group("-TERM", pid);
    Ok(())
}

pub fn kill(pid: u32) -> io::Result<()> {
    signal_group("-KILL", pid);
    Ok(())
}

pub fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    command.process_group(0).spawn()
}

pub struct Tree;

impl Tree {
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        Ok((command.process_group(0).spawn()?, Self))
    }

    pub fn terminate(&mut self, child: &Child) -> io::Result<()> {
        terminate(child.id())
    }

    pub fn kill(&mut self, child: &Child) -> io::Result<()> {
        kill(child.id())
    }
}

pub fn background(bg: &Background, _pons: &Path) -> Result<Command, String> {
    // The wrapper's own variables don't reach the program.
    let exit = bg.exit_var;
    let mut script = format!("pons_exit=\"${exit}\"; unset {exit}; ");
    if let Some((var, _)) = bg.stdin {
        script.push_str(&format!(
            "pons_stdin=\"${var}\"; unset {var}; \"$@\" < \"$pons_stdin\""
        ));
    } else {
        script.push_str("\"$@\"");
    }
    // Write to a temp file and rename it, so readers never see an empty exit
    // file (created but not yet written).
    script.push_str("; echo $? > \"$pons_exit.tmp\" && mv \"$pons_exit.tmp\" \"$pons_exit\"");
    let mut command = Command::new("sh");
    // Arguments pass through "$@" unquoted-safe.
    command.arg("-c").arg(script).arg("sh");
    match &bg.run {
        Run::Program(program, args) => command.arg(program).args(*args),
        Run::Shell(shell, text) => {
            let inner = shell.command(text)?;
            command.arg(inner.get_program()).args(inner.get_args())
        }
        Run::Sandboxed(sandbox, program, args) => {
            command.args(sandbox.wrap(program, args)?);
            crate::confine::seal(&mut command);
            &mut command
        }
    };
    command.env(exit, bg.exit);
    if let Some((var, path)) = bg.stdin {
        command.env(var, path);
    }
    Ok(command)
}
