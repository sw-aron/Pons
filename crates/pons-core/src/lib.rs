//! Pons core: the domain model and the metadata store.
//!
//! This crate knows nothing about how file contents or trees are stored; that
//! is the engine's job (`pons-engine`). It owns what makes Pons different from
//! git: who made a change, why, in which lane, and what happened to it.

pub mod accounts;
pub mod agent_settings;
pub mod assets;
pub mod broker;
pub mod cloud;
pub mod config;
pub mod connectors;
pub mod devices;
pub mod disk_guard;
pub mod general_home;
pub mod github_app;
pub mod issues;
pub mod library;
pub mod mcp_connections;
pub mod meta;
pub mod notify;
pub mod peers;
pub mod permissions;
pub mod project;
pub mod push;
pub mod registry;
pub mod remote;
pub mod runs;
pub mod scope;
pub mod sets;
pub mod shell;
pub mod tailscale;
pub mod trunk;
mod types;
mod workflow;

pub use types::*;
pub use workflow::*;

/// Name of the per-repo state directory, at the root of the main workspace.
pub const PONS_DIR: &str = ".pons";

/// Inside a lane's `.jj/` directory: a file holding the absolute path of the
/// repo root, so commands run from inside a lane can find their repo.
pub const LANE_ROOT_POINTER: &str = "pons-root";

/// Tests that change `$PONS_HOME` or `$PONS_SECRET_BACKEND` hold this.
#[cfg(test)]
pub(crate) static TEST_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
