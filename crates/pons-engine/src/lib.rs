//! The Pons engine: repos, lanes, snapshots and landing.
//!
//! v1 is built on [jj-lib] with its git backend, so file contents, trees and
//! commits are ordinary git objects in the repo's `.git`. Pons adds lanes,
//! intent and provenance on top (see `pons-core`). Everything outside this
//! crate talks to the engine through [`PonsRepo`], so the storage underneath
//! can be replaced later without changing callers.
//!
//! [jj-lib]: https://docs.rs/jj-lib

mod error;
mod repo;
mod settings;

pub use error::{Error, Result};
pub use repo::{
    FileChange, LandOutcome, LaneView, PonsRepo, SnapshotOutcome, SyncOutcome, find_root,
};
