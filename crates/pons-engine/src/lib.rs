//! The Pons engine: repos, lanes, snapshots and landing.
//!
//! v1 is built on [jj-lib] with its git backend, so file contents, trees and
//! commits are ordinary git objects in the repo's `.git`. Pons adds lanes,
//! intent and provenance on top (see `pons-core`). Everything outside this
//! crate talks to the engine through [`PonsRepo`], so the storage underneath
//! can be replaced later without changing callers.
//!
//! [jj-lib]: https://docs.rs/jj-lib

mod bridge;
pub mod build_cache;
mod case_fold_table;
mod case_freeze;
pub use build_cache::{BuildCacheStatus, SccacheStatus, Seed, SeedEntry};
pub use case_freeze::forget_case_probe;
mod checks;
mod clean;
pub use clean::{
    CleanItem, CleanLeft, CleanPlan, LANE_PRIVATE_DIR, LaneCleanState, LaneRoot, TakeOut,
    delete_taken as lane_clean_delete, empty_all_trash, empty_trash, ensure_private_dir,
    plan as lane_clean_plan, recheck as lane_clean_recheck, take_out as lane_clean_take_out,
};
mod conflicts;
mod cost;
pub use cost::{BlocksShared, CostTally, LaneCost};
mod cow;
pub use cow::enabled as cow_enabled;
mod error;
mod fsmonitor;
mod github_checks;
pub use fsmonitor::FsMonitor;
pub use github_checks::CheckRunsPosted;
mod inspect;
mod issues;
mod lane_index;
mod lane_lock;
pub use lane_lock::{LaneHold, hold_lane, reserve_lane, set_lane_hold_wait, set_lane_write_probe};
mod notes;
mod publish;
mod queue;
mod repo;
mod runs;
mod save;
mod scope;
mod secrets;
mod settings;
pub mod timing;
mod undo;
mod unland;

pub use bridge::{AdoptOutcome, AdoptedMerge, FetchOutcome, PushOutcome, RemoteStatus, git_remote};
pub use checks::{
    CheckPlan, TestOutcome, broker_prompt, discard_plan, run_checks, run_checks_in,
    run_command_check,
};
pub use conflicts::{
    ConflictContext, ConflictFile, ConflictHunk, LaneOverlap, LineRange, OverlapCacheStats,
    OverlapFile, TrunkChange,
};
pub use error::{Error, Result};
pub use inspect::{FileList, FileStat, Review, WhyHunk, WhyOutcome};
pub use issues::{IssueEdit, IssueSyncStart};
pub use publish::{
    BranchPush, LogEntry, PrRecord, PublishState, PublishStatus, UnpublishedLanding, pr_branch,
};
pub use repo::{
    FileChange, LandOptions, LandOutcome, LaneFate, LaneView, PonsRepo, SnapshotOutcome,
    SyncOutcome, find_root,
};
pub use save::{LanePush, wip_branch};
pub use scope::{LaneRules, LaneVersion};
pub use secrets::{ScanOutcome, SecretFinding, detect as detect_secret, glob_match};
pub use undo::{Checkpoint, CheckpointList, UndoOutcome};
pub use unland::UnlandOutcome;
