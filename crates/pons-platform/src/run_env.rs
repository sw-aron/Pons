//! The `PONS_*` variables a run (a chat turn, a lane agent, a check, a
//! preview) starts with.
//!
//! Pons can be started from inside another run, so a new one would inherit
//! who that run is and the files it uses. Each run starts with the
//! inherited `PONS_*` variables cleared, keeping only the settings below,
//! and then sets its own.

use std::ffi::OsStr;
use std::process::Command;

/// Variables that configure Pons on this machine, and say nothing about the
/// run that has them.
const SETTINGS: &[&str] = &[
    "PONS_AGENT_APPROVALS",
    "PONS_AGENT_DETECT",
    "PONS_ALLOW_API_BILLING",
    "PONS_APPROVAL_TIMEOUT_SECS",
    "PONS_BIN",
    "PONS_BUNDLED_BIN_DIR",
    "PONS_CHAT_EVENT_BATCH_MS",
    "PONS_CHAT_EVENT_CHAIN",
    "PONS_CHAT_IDLE_SECS",
    "PONS_CHAT_LIVE",
    "PONS_CHAT_WRITE_SECS",
    "PONS_CLAUDE",
    "PONS_CLI_LINK_DIRS",
    "PONS_COW",
    "PONS_DAEMON",
    "PONS_DEVICE_NAME",
    "PONS_DEVICE_POLL_MS",
    "PONS_EXIT_DEPLOY_TIMEOUT_SECS",
    "PONS_EXIT_INTERVAL_MS",
    "PONS_EXIT_SETTLE_MS",
    "PONS_EXPO_PUSH_URL",
    "PONS_GH",
    "PONS_GITHUB_CLIENT_ID",
    "PONS_HOME",
    "PONS_MAX_AGENTS",
    "PONS_NOTIFY_INTERVAL_MS",
    "PONS_REMOTE_RETRY_MS",
    "PONS_REPOS_DIR",
    "PONS_SCCACHE",
    "PONS_SECRET_BACKEND",
    "PONS_SHELL",
    "PONS_SOCKET",
    "PONS_SSH",
    "PONS_TAILSCALE_CLI",
    "PONS_TIMING",
    "PONS_TRUNK_INTERVAL_MS",
    "PONS_TRUNK_WATCH_SECS",
];

/// Whether a new run keeps the inherited variable `name`.
fn kept(name: &str) -> bool {
    !name.starts_with("PONS_") || SETTINGS.contains(&name) || name.starts_with("PONS_TEST")
}

/// Clear the `PONS_*` variables `command` would inherit, but for settings.
/// What's set on `command` itself, before or after, stays.
pub fn clear(command: &mut Command) -> &mut Command {
    clear_from(
        command,
        std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()),
    )
}

fn clear_from(command: &mut Command, inherited: impl Iterator<Item = String>) -> &mut Command {
    for name in inherited {
        let own = command.get_envs().any(|(k, _)| k == OsStr::new(&name));
        if !own && !kept(&name) {
            command.env_remove(&name);
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_keeps_settings_and_its_own_variables_only() {
        let mut command = Command::new("x");
        command.env("PONS_LANE", "mine");
        let inherited = [
            "PATH",
            "PONS_HOME",
            "PONS_TESTKIT_LOG",
            "PONS_LANE",
            "PONS_CHAT",
            "PONS_ACTOR",
            "PONS_CHAT_FIFO",
            "PONS_SOMETHING_NEW",
        ];
        clear_from(&mut command, inherited.into_iter().map(str::to_owned));
        let mut removed: Vec<_> = command
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        removed.sort();
        assert_eq!(
            removed,
            [
                "PONS_ACTOR",
                "PONS_CHAT",
                "PONS_CHAT_FIFO",
                "PONS_SOMETHING_NEW"
            ]
        );
        // Set afterwards, a cleared variable is the run's own.
        command.env("PONS_CHAT", "/repo");
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "PONS_CHAT" && v == Some(OsStr::new("/repo")))
        );
    }
}
