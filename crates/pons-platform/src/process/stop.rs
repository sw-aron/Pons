//! Stopping a background tree on Windows, apart from the Windows calls so
//! that it's tested everywhere: stopped means seen to have ended, and
//! anything else is an error.

use std::io;
use std::time::{Duration, Instant};

/// A background command's wrapper (`pons supervise`) and its job.
pub(super) trait Wrapped {
    /// Whether the wrapper is running. An error if that can't be told.
    fn alive(&mut self) -> io::Result<bool>;

    /// End everything in the job and say how many processes are still in
    /// it. `None`: there's no such job.
    fn end_job(&mut self) -> io::Result<Option<u32>>;
}

/// End the tree and wait until it has ended.
///
/// The wrapper makes its job, joins it and only then starts the command, so
/// "no job" and "an empty job" mean "ended" only once the wrapper is gone:
/// before that it may be about to start. Until then the job is ended again
/// and again, for as long as `timeout`.
pub(super) fn stop(tree: &mut impl Wrapped, timeout: Duration, poll: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        // In this order: a wrapper that's gone can't make a job any more.
        let alive = tree.alive()?;
        let left = tree.end_job()?;
        if !alive && left.unwrap_or(0) == 0 {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let why = match left {
                None => "its process is running but has no job object to end (it may still be starting; try again)".to_owned(),
                Some(n) => format!("it was told to end, but hasn't ({} still running)", n.max(1)),
            };
            return Err(io::Error::new(io::ErrorKind::TimedOut, why));
        }
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Answers in turn; the last one repeats.
    struct Fake {
        steps: VecDeque<(io::Result<bool>, io::Result<Option<u32>>)>,
        last: (bool, Option<u32>),
        ended: usize,
    }

    impl Fake {
        fn new(
            steps: impl IntoIterator<Item = (io::Result<bool>, io::Result<Option<u32>>)>,
            last: (bool, Option<u32>),
        ) -> Self {
            Self {
                steps: steps.into_iter().collect(),
                last,
                ended: 0,
            }
        }
    }

    impl Wrapped for Fake {
        fn alive(&mut self) -> io::Result<bool> {
            match self.steps.front_mut() {
                Some((alive, _)) => std::mem::replace(alive, Ok(false)),
                None => Ok(self.last.0),
            }
        }

        fn end_job(&mut self) -> io::Result<Option<u32>> {
            self.ended += 1;
            match self.steps.pop_front() {
                Some((_, left)) => left,
                None => Ok(self.last.1),
            }
        }
    }

    fn run(tree: &mut Fake) -> io::Result<()> {
        stop(tree, Duration::from_millis(60), Duration::from_millis(1))
    }

    fn denied() -> io::Error {
        io::ErrorKind::PermissionDenied.into()
    }

    #[test]
    fn a_tree_that_has_ended_is_stopped() {
        run(&mut Fake::new([], (false, None))).unwrap();
    }

    #[test]
    fn waits_for_the_tree_to_end() {
        let mut tree = Fake::new(
            [
                (Ok(true), Ok(Some(3))),
                (Ok(true), Ok(Some(1))),
                // The wrapper is gone, what it started isn't yet.
                (Ok(false), Ok(Some(1))),
            ],
            (false, Some(0)),
        );
        run(&mut tree).unwrap();
        assert_eq!(tree.ended, 4);
    }

    #[test]
    fn a_job_made_late_is_still_ended() {
        let mut tree = Fake::new(
            [
                // Starting: no job, then a job the wrapper isn't in yet.
                (Ok(true), Ok(None)),
                (Ok(true), Ok(None)),
                (Ok(true), Ok(Some(0))),
                (Ok(true), Ok(Some(2))),
            ],
            (false, None),
        );
        run(&mut tree).unwrap();
        assert_eq!(tree.ended, 5);
    }

    #[test]
    fn no_job_or_an_empty_one_isnt_stopped_while_the_wrapper_runs() {
        let err = run(&mut Fake::new([], (true, None))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("no job object"), "{err}");
        let err = run(&mut Fake::new([], (true, Some(0)))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn processes_that_wont_end_are_an_error() {
        let err = run(&mut Fake::new([], (false, Some(2)))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("2 still running"), "{err}");
    }

    #[test]
    fn access_denied_is_an_error() {
        // To the job, even when the wrapper looks gone.
        for alive in [true, false] {
            let err = run(&mut Fake::new([(Ok(alive), Err(denied()))], (false, None)));
            assert_eq!(err.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        // To the wrapper: whether it runs is unknown, so not "gone".
        let err = run(&mut Fake::new([(Err(denied()), Ok(None))], (false, None)));
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
