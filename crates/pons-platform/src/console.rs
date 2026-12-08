//! Reading a secret from the terminal without showing it.

/// Run `read` with the terminal not echoing what's typed. On Windows, not
/// being able to hide it is an error, before anything is read.
pub fn without_echo<T>(read: impl FnOnce() -> T) -> std::io::Result<T> {
    #[cfg(unix)]
    {
        let stty = |arg: &str| {
            let _ = std::process::Command::new("stty")
                .arg(arg)
                .stdin(std::process::Stdio::inherit())
                .status();
        };
        stty("-echo");
        let out = read();
        stty("echo");
        Ok(out)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };

        use crate::win::check;

        let hidden = |e: std::io::Error| {
            std::io::Error::new(
                e.kind(),
                format!(
                    "this terminal would show what you type ({e}); use Windows Terminal or PowerShell, or pipe the value in"
                ),
            )
        };
        let mut mode = 0;
        // SAFETY: the process's own standard input.
        let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        // SAFETY: fails on anything but a console.
        check(unsafe { GetConsoleMode(input, &mut mode) }).map_err(hidden)?;
        // SAFETY: as above.
        check(unsafe { SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT) }).map_err(hidden)?;
        let out = read();
        // SAFETY: as above.
        check(unsafe { SetConsoleMode(input, mode) })?;
        Ok(out)
    }
}
