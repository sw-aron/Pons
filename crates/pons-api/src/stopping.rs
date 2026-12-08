//! Stopping background commands (agents, previews, chat turns): the one
//! place that records one as stopped.

use std::io;
use std::path::Path;

/// Stop the background command whose wrapper is `pid` with `end` (say,
/// `process::terminate`), then record it as stopped: exit code 143, unless
/// it wrote its own. `what` names it in errors.
///
/// Everything that shows whether it runs goes by that file, so if `end`
/// fails, and it may still be running, nothing is recorded. Callers must
/// not go on either (cancelling its approvals, forgetting it).
pub(crate) fn stop(
    what: &str,
    pid: u32,
    exit: &Path,
    end: impl FnOnce(u32) -> io::Result<()>,
) -> Result<(), String> {
    end(pid).map_err(|e| failed(what, &e))?;
    if !exit.exists() {
        let _ = std::fs::write(exit, "143\n");
    }
    Ok(())
}

/// What to say when stopping `what` failed.
pub(crate) fn failed(what: &str, e: &io::Error) -> String {
    format!("could not stop {what}, so it may still be running: {e}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stop that fails, as when Windows denies access to the job.
    pub(crate) fn denied(_: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "opening its job object: access denied",
        ))
    }

    #[test]
    fn only_what_stopped_is_recorded_as_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let exit = tmp.path().join("run.exit");
        let err = stop("the agent", 7, &exit, denied).unwrap_err();
        assert!(err.contains("could not stop the agent"), "{err}");
        assert!(err.contains("access denied"), "{err}");
        assert!(!exit.exists());

        stop("the agent", 7, &exit, |pid| {
            assert_eq!(pid, 7);
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&exit).unwrap(), "143\n");

        // Its own exit code wins.
        std::fs::write(&exit, "0\n").unwrap();
        stop("the agent", 7, &exit, |_| Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&exit).unwrap(), "0\n");
    }
}
