use std::path::PathBuf;

/// Errors from the engine. jj-lib has many error types; anything we don't
/// handle specially is carried as `Backend` with a short context string.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not inside a Pons repo (looked upward from {0}); run `pons init` at the repo root")]
    NotARepo(PathBuf),
    #[error("{0} is already a Pons repo")]
    AlreadyInitialized(PathBuf),
    #[error(
        "{0} already has a .jj directory; Pons manages its own jj state, so remove it or use another checkout"
    )]
    ExistingJj(PathBuf),
    #[error("lane {0:?} already exists")]
    LaneExists(String),
    #[error("no lane named {0:?}")]
    NoSuchLane(String),
    #[error(
        "trunk bookmark {0:?} doesn't exist and the repo has no commit to start from; make an initial commit first"
    )]
    NoTrunk(String),
    #[error("trunk bookmark {0:?} is conflicted; resolve it before landing")]
    TrunkConflicted(String),
    #[error("lane {lane:?} has no changes to land")]
    NothingToLand { lane: String },
    #[error(
        "lane {lane:?} conflicts with trunk after rebasing; resolve the conflicts in {path} and land again (or `pons land {lane} --fix` to have an agent resolve them)"
    )]
    LandConflict { lane: String, path: PathBuf },
    #[error("checks required before landing: {0}")]
    ChecksRequired(String),
    #[error(
        "lane {lane:?} adds what look like secrets: {found}. Remove them (and rotate any real key), \
         or waive false positives with `pons land {lane} --allow-secret {first}` or `[secrets] allow` in pons.toml"
    )]
    SecretsFound {
        lane: String,
        /// `path:line (kind, redacted prefix)` entries; never the secret itself.
        found: String,
        /// The first finding's `path:line`, for the hint.
        first: String,
    },
    #[error(
        "{remote} has commits Pons doesn't have yet, so the push was refused; run `pons fetch` to bring them in"
    )]
    PushRejected { remote: String },
    #[error(
        "{remote}/{trunk} is protected and only accepts pull requests; switch to PR mode with `pons authority --land-via pr`, then run `pons publish` to publish your local landings. Remote refusal: {reason}"
    )]
    PushProtected {
        remote: String,
        trunk: String,
        reason: String,
    },
    #[error(
        "lane {lane:?} changes files outside its scope ({}): {}; undo those edits or widen the scope with `pons lane scope {lane} --set <glob>...`",
        .scope.join(", "),
        .files.join(", ")
    )]
    OutOfScope {
        lane: String,
        files: Vec<String>,
        scope: Vec<String>,
    },
    #[error(
        "exclusive scope {ours:?} overlaps lane {other:?}'s exclusive scope {theirs:?}; pick paths that don't overlap, use a shared scope, or wait until {other:?} is removed or clears its scope"
    )]
    ScopeLocked {
        other: String,
        ours: String,
        theirs: String,
    },
    #[error(
        "lane {lane:?} changes protected paths ({}); a human must approve this version first with `pons approve {lane}`",
        .files.join(", ")
    )]
    ApprovalRequired { lane: String, files: Vec<String> },
    #[error(
        "lane {lane:?} changed after it was shown for approval, so that approval doesn't apply; review it again"
    )]
    LaneChanged { lane: String },
    #[error("only a human can approve: {0}")]
    HumanRequired(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    /// Something else has the lane right now (a cleanup checking it and
    /// moving its build output out); trying again shortly works.
    #[error("{0}")]
    Busy(String),
    #[error(transparent)]
    Meta(#[from] pons_core::meta::MetaError),
    #[error(transparent)]
    Config(#[from] pons_core::config::ConfigError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("{context}: {message}")]
    Backend {
        context: &'static str,
        message: String,
    },
    /// A landing or lane removal was committed, then a later step (files,
    /// bookkeeping, a fetch to push again) failed. The lane is closed all
    /// the same, and this says so. Whether a lane closed is told from the
    /// repos ([`crate::PonsRepo::lane_fate`]), never from which error this is.
    #[error("{source} (lane {lane:?} was {done} all the same)")]
    AfterCommit {
        lane: String,
        /// "landed" or "removed".
        done: &'static str,
        source: Box<Error>,
    },
}

impl Error {
    /// `e` happened after lane `lane`'s landing (or removal) committed. A
    /// failed commit counts as committed too: whether it went through
    /// isn't known, and taking the lane for closed is the safe side.
    pub(crate) fn after_commit<E: Into<Error>>(
        lane: &str,
        done: &'static str,
    ) -> impl Fn(E) -> Error {
        move |e| match e.into() {
            e @ Error::AfterCommit { .. } => e,
            e => Error::AfterCommit {
                lane: lane.to_owned(),
                done,
                source: Box::new(e),
            },
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Attach a context string to any displayable error from jj-lib.
pub(crate) trait Context<T> {
    fn ctx(self, context: &'static str) -> Result<T>;
}

impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn ctx(self, context: &'static str) -> Result<T> {
        self.map_err(|err| Error::Backend {
            context,
            message: err.to_string(),
        })
    }
}

pub(crate) fn io_err(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    let context = context.into();
    move |source| Error::Io { context, source }
}
