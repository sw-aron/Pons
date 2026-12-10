//! What differs between macOS, Linux and Windows, behind one interface:
//!
//! - [`confine`]: programs in a sandbox (macOS).
//! - [`disk`]: how full a volume is.
//! - [`fs`]: file identities and owners, and moving entries out of a
//!   checked folder without following links.
//! - [`local`]: how `pons` talks to `ponsd` on the same machine (a Unix
//!   socket, or a named pipe on Windows). Same JSON lines either way.
//! - [`private`]: files only their owner can read (mode 0600, or an
//!   owner-only DACL).
//! - [`process`]: process trees that can be stopped whole (process groups,
//!   or job objects).
//! - [`run_env`]: the `PONS_*` variables a run starts with.
//! - [`shell`]: the shell that runs checks, previews and deploy commands.
//! - [`signal`]: when to shut down.
//! - [`usage`]: how much room a file takes, clones counted honestly.
//! - [`paths`], [`home_dir`], [`user_name`], [`random`]: the rest.
//!
//! Nothing here falls back to something weaker: what can't be done on a
//! platform is an error.

pub mod confine;
pub mod console;
#[cfg(windows)]
pub mod credentials;
pub mod disk;
pub mod fs;
pub mod git;
pub mod local;
pub mod net;
pub mod paths;
pub mod private;
pub mod process;
pub mod run_env;
pub mod shell;
pub mod signal;
pub mod usage;
#[cfg(windows)]
mod win;

use std::io;
use std::path::PathBuf;

/// The person's home directory: `$HOME`, or `%USERPROFILE%` on Windows
/// (where Git Bash sets its own `$HOME`, which other shells don't have).
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// The name people's actions are recorded under (`human:<name>`): `$USER`,
/// or `%USERNAME%` on Windows; `me` if it isn't set. Windows account names
/// may have spaces, which become `-`.
pub fn user_name() -> String {
    #[cfg(not(windows))]
    {
        std::env::var("USER").unwrap_or_else(|_| "me".into())
    }
    #[cfg(windows)]
    {
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .map(|name| name.trim().replace(char::is_whitespace, "-"))
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "me".into())
    }
}

/// Run a program's `main` with the 8 MB stack it has elsewhere: Windows
/// gives the main thread 1 MB.
pub fn with_main_stack<T: Send + 'static>(main: impl FnOnce() -> T + Send + 'static) -> T {
    if !cfg!(windows) {
        return main();
    }
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(main)
        .expect("starting the main thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Fill `buf` from the operating system's random number generator.
pub fn random(buf: &mut [u8]) -> io::Result<()> {
    getrandom::fill(buf).map_err(|e| io::Error::other(e.to_string()))
}

/// `name` as an executable's file name: `pons`, or `pons.exe` on Windows.
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// This machine's memory in bytes.
#[cfg(windows)]
pub fn memory_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a MEMORYSTATUSEX with its length set.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullTotalPhys)
}

#[cfg(test)]
mod tests {
    #[test]
    fn random_bytes_differ() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        super::random(&mut a).unwrap();
        super::random(&mut b).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 32]);
    }
}
