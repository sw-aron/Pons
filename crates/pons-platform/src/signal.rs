//! When to shut down: Ctrl-C and SIGTERM, or on Windows the console's close,
//! log-off and shutdown events.

use std::io;

/// Requests to shut this process down.
pub struct Shutdown(imp::Shutdown);

impl Shutdown {
    pub fn new() -> io::Result<Self> {
        imp::Shutdown::new().map(Self)
    }

    /// Wait for a request to shut down. Cancel safe.
    pub async fn recv(&mut self) {
        self.0.recv().await
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use tokio::signal::unix::{Signal, SignalKind, signal};

    pub struct Shutdown(Signal);

    impl Shutdown {
        pub fn new() -> io::Result<Self> {
            signal(SignalKind::terminate()).map(Self)
        }

        pub async fn recv(&mut self) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = self.0.recv() => {}
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use tokio::signal::windows as signals;

    pub struct Shutdown {
        ctrl_c: signals::CtrlC,
        ctrl_break: signals::CtrlBreak,
        close: signals::CtrlClose,
        logoff: signals::CtrlLogoff,
        shutdown: signals::CtrlShutdown,
    }

    impl Shutdown {
        pub fn new() -> io::Result<Self> {
            Ok(Self {
                ctrl_c: signals::ctrl_c()?,
                ctrl_break: signals::ctrl_break()?,
                close: signals::ctrl_close()?,
                logoff: signals::ctrl_logoff()?,
                shutdown: signals::ctrl_shutdown()?,
            })
        }

        pub async fn recv(&mut self) {
            tokio::select! {
                _ = self.ctrl_c.recv() => {}
                _ = self.ctrl_break.recv() => {}
                _ = self.close.recv() => {}
                _ = self.logoff.recv() => {}
                _ = self.shutdown.recv() => {}
            }
        }
    }
}
