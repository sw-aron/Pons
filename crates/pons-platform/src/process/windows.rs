use std::io;
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, OpenJobObjectW, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    GetCurrentProcess, OpenProcess, OpenThread, PROCESS_SYNCHRONIZE, ResumeThread,
    THREAD_SUSPEND_RESUME, WaitForSingleObject,
};

use super::stop::{self, Wrapped};
use super::{Background, Run};
use crate::win::{OwnerOnly, check, own, own_new, raw, wide};

/// Not in windows-sys's JobObjects module: the rights to look at a job and
/// to end it.
const JOB_OBJECT_QUERY: u32 = 0x0004;
const JOB_OBJECT_TERMINATE: u32 = 0x0008;
/// What a stopped command exits with, as after SIGTERM elsewhere.
const STOPPED: u32 = 143;

pub fn pid_alive(pid: u32) -> bool {
    // Unknown isn't ended. In particular, an access-denied result must not
    // make callers skip terminate() and record a run as finished instead.
    Supervised::open(pid)
        .and_then(|mut process| process.alive())
        .unwrap_or(true)
}

pub fn exe_of(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::System::Threading::{
        PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    // SAFETY: opening a process by pid; the handle is owned below.
    let process = own(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }).ok()?;
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: a live handle and a buffer of the size given.
    check(unsafe {
        QueryFullProcessImageNameW(
            raw(&process),
            PROCESS_NAME_WIN32,
            buf.as_mut_ptr(),
            &mut len,
        )
    })
    .ok()?;
    buf.truncate(len as usize);
    Some(std::ffi::OsString::from_wide(&buf).into())
}

/// A background tree's job. `Global\`, so it can be stopped from another of
/// the user's sessions (say, over SSH).
fn job_name(pid: u32) -> Vec<u16> {
    wide(format!(r"Global\pons-tree-{pid}"))
}

/// How long ending a tree may take.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_POLL: Duration = Duration::from_millis(20);

/// `pons supervise`, and the job named after its pid.
struct Supervised {
    pid: u32,
    /// `None`: there's no such process.
    process: Option<OwnedHandle>,
}

impl Supervised {
    fn open(pid: u32) -> io::Result<Self> {
        // SAFETY: no pointers; the handle is owned.
        let process = match own(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) }) {
            Ok(process) => Some(process),
            Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => None,
            // There is one, but whether it's ours can't be told.
            Err(e) => return Err(context(format!("opening process {pid}"), e)),
        };
        Ok(Self { pid, process })
    }
}

impl Wrapped for Supervised {
    fn alive(&mut self) -> io::Result<bool> {
        let Some(process) = &self.process else {
            return Ok(false);
        };
        // SAFETY: an open process handle.
        match unsafe { WaitForSingleObject(raw(process), 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn end_job(&mut self) -> io::Result<Option<u32>> {
        let name = job_name(self.pid);
        // SAFETY: the name is NUL-terminated; the handle is owned.
        let job = match own(unsafe {
            OpenJobObjectW(JOB_OBJECT_TERMINATE | JOB_OBJECT_QUERY, 0, name.as_ptr())
        }) {
            Ok(job) => job,
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => return Ok(None),
            Err(e) => return Err(context("opening its job object".to_owned(), e)),
        };
        end(&job).map(Some)
    }
}

fn context(what: String, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{what}: {e}"))
}

/// End everything in a job and say how many processes are still in it:
/// ending one takes a moment.
fn end(job: &OwnedHandle) -> io::Result<u32> {
    // SAFETY: an open job handle.
    check(unsafe { TerminateJobObject(raw(job), STOPPED) })
        .map_err(|e| context("ending its job object".to_owned(), e))?;
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: `info` is what this information class fills in.
    check(unsafe {
        QueryInformationJobObject(
            raw(job),
            JobObjectBasicAccountingInformation,
            &mut info as *mut _ as *mut _,
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    })
    .map_err(|e| context("looking at its job object".to_owned(), e))?;
    Ok(info.ActiveProcesses)
}

/// End the job named after `pid`, and see that it has ended. Only a `pons
/// supervise` has one, so a pid that has gone to another program since is
/// never hit (it's an error: nothing says the tree is gone).
pub fn kill(pid: u32) -> io::Result<()> {
    stop::stop(&mut Supervised::open(pid)?, STOP_TIMEOUT, STOP_POLL)
}

pub fn terminate(pid: u32) -> io::Result<()> {
    kill(pid)
}

/// Keep this process's input and output from the processes it starts, unless
/// they're given them. A new process gets every handle marked as inheritable,
/// not just its own three, and whoever started us with pipes marked ours so.
/// A background command would hold those pipes, and their reader would wait
/// for it to end.
fn keep_own_handles() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: the process's own handle, or none, which fails harmlessly.
        // `Stdio::inherit` isn't affected: it passes on a copy.
        unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
    }
}

pub fn no_window(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

pub fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    keep_own_handles();
    let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    // Out of the job of whoever is starting it (say, an agent), so it isn't
    // stopped along with them.
    command
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .map_err(|e| {
            if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                io::Error::new(
                    e.kind(),
                    format!("could not detach the background command: {e}; the parent job may forbid breakaway; refusing to start a command that could end with its parent"),
                )
            } else {
                e
            }
        })
}

/// Set a job's limits. Closing its last handle ends everything in it.
fn limit(job: &OwnedHandle, extra: JOB_OBJECT_LIMIT) -> io::Result<()> {
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | extra;
    // SAFETY: `info` is what this information class takes.
    check(unsafe {
        SetInformationJobObject(
            raw(job),
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            size_of_val(&info) as u32,
        )
    })
}

/// Put this process, and so whatever it starts, in a job named after its
/// pid. The handle must stay open: closing it ends this process too.
pub(super) fn own_job() -> io::Result<OwnedHandle> {
    let access = OwnerOnly::object()?;
    let name = job_name(std::process::id());
    // SAFETY: the name and the attributes outlive the call. A job that
    // already exists is someone else's, and refused.
    let job = own_new(unsafe { CreateJobObjectW(&access.attributes(), name.as_ptr()) })?;
    // An agent's own background work (`pons agent start`) may leave, as a
    // new process group does elsewhere.
    limit(&job, JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
    // SAFETY: an open job handle and this process's pseudo-handle.
    check(unsafe { AssignProcessToJobObject(raw(&job), GetCurrentProcess()) })?;
    Ok(job)
}

pub struct Tree {
    job: OwnedHandle,
}

impl Tree {
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        // SAFETY: no name, default access.
        let job = own(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
        limit(&job, 0)?;
        // Suspended until it's in the job, so nothing it starts can be
        // outside.
        let mut child = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()?;
        // SAFETY: an open job and an open process handle.
        let ready = check(unsafe { AssignProcessToJobObject(raw(&job), raw(&child)) })
            .and_then(|()| resume(child.id()));
        if let Err(e) = ready {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok((child, Self { job }))
    }

    pub fn terminate(&mut self, _: &Child) -> io::Result<()> {
        stop::stop(self, STOP_TIMEOUT, STOP_POLL)
    }

    pub fn kill(&mut self, child: &Child) -> io::Result<()> {
        self.terminate(child)
    }
}

/// The command is in the job from the start, so the job is all there is.
impl Wrapped for Tree {
    fn alive(&mut self) -> io::Result<bool> {
        Ok(false)
    }

    fn end_job(&mut self) -> io::Result<Option<u32>> {
        end(&self.job).map(Some)
    }
}

/// Let a process started suspended run.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = own(snapshot)?;
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: a thread snapshot, and an entry with its size set.
    let mut more = unsafe { Thread32First(raw(&snapshot), &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: no pointers; the handle is owned.
            let thread = own(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
            // SAFETY: an open thread handle.
            if unsafe { ResumeThread(raw(&thread)) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed = true;
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(raw(&snapshot), &mut entry) };
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("the new process has no thread to start"))
    }
}

pub fn background(bg: &Background, pons: &Path) -> Result<Command, String> {
    let mut command = Command::new(pons);
    command.arg(super::SUPERVISE).arg("--exit").arg(bg.exit);
    if let Some((_, path)) = bg.stdin {
        command.arg("--stdin").arg(path);
    }
    match &bg.run {
        Run::Program(program, args) => command.arg("--").arg(program).args(*args),
        Run::Shell(shell, text) => command.args(["--shell", shell.name(), "--", text]),
        Run::Sandboxed(..) => return Err(crate::confine::UNSUPPORTED.into()),
    };
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Instant;

    /// Whoever runs `pons agent start` and reads what it says isn't left
    /// waiting for the agent. This test starts itself again to be that
    /// `pons`. (Not with `spawn_detached`: cargo's job forbids breakaway.)
    #[expect(clippy::zombie_processes, reason = "it has to outlive its starter")]
    #[test]
    fn background_commands_dont_hold_the_callers_output() {
        const INNER: &str = "PONS_TEST_BACKGROUND";
        if std::env::var_os(INNER).is_some() {
            keep_own_handles();
            Command::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            println!("started");
            return;
        }
        let started = Instant::now();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("process::windows::tests::background_commands_dont_hold_the_callers_output")
            .env(INNER, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("started"), "{text}");
        assert!(started.elapsed() < Duration::from_secs(20), "{text}");
    }
}
