//! The `pons` and `ponsd` binaries bundled in Pons.app (Tauri sidecars, in
//! `Contents/MacOS` next to the app's own executable): the "Command line
//! tools" card in Settings and the first-run step. The decisions live in
//! `pons_api::cli_tools` and `pons_api::service`; this only wires them up.
//!
//! On launch and every few minutes, if the background service runs this
//! app's ponsd and an older version answers (the app was just updated, which
//! replaced the binary in place), the service is restarted so the new ponsd
//! takes over. A different ponsd (say `~/.cargo/bin/ponsd`) or version is
//! only reported (`daemon.match` = `different`): the app shows a banner and
//! switches the service on a click, never on its own (#103).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use pons_api::cli_tools;
use pons_api::service;
use tauri::{AppHandle, Runtime};

use crate::{Reply, blocking};

/// The directory holding the app's own executable (`Contents/MacOS` in a
/// bundle, `target/debug` in `tauri dev`; `PONS_BUNDLED_BIN_DIR` overrides).
fn bundled_dir() -> Option<PathBuf> {
    cli_tools::bundled_dir()
}

/// Bundled version, installed `pons`, where Install would link it, and the
/// service's state.
#[tauri::command]
pub async fn cli_tools_status<R: Runtime>(app: AppHandle<R>) -> Reply {
    let app_version = app.package_info().version.to_string();
    // The login shell's PATH, read fresh: what a new terminal gets (the
    // app's own PATH was read at launch, before an Install changed it).
    let cli = tauri::async_runtime::spawn_blocking(|| {
        let shell = cli_tools::ShellEnv::from_env();
        let path = cli_tools::login_path_or_env(shell.as_ref());
        cli_tools::status(
            bundled_dir().as_deref(),
            path.as_deref(),
            shell.as_ref(),
            &cli_tools::link_dirs(),
        )
    })
    .await
    .map_err(|e| e.to_string())?;
    let daemon = service::status().await;
    // The running process's own binary when it says (0.2.2+), else the
    // service's: that's the one to name in the banner.
    let effective_binary = daemon.running_binary.clone().or(daemon.binary.clone());
    let matched = cli_tools::daemon_match(
        daemon.running,
        effective_binary.as_deref(),
        daemon.version.as_deref(),
        cli.bundled.as_ref(),
    );
    let binary_owner = daemon
        .binary
        .as_deref()
        .map(|b| cli_tools::owner_of(b, cli.bundled.as_ref().map(|b| b.dir.as_path())));
    let needs_restart = cli.bundled.as_ref().is_some_and(|b| {
        daemon.running
            && cli_tools::daemon_needs_restart(
                daemon.binary.as_deref(),
                daemon.version.as_deref(),
                b,
            )
    });
    let outdated = daemon.running
        && cli_tools::is_older(
            daemon.version.as_deref(),
            cli.bundled.as_ref().and_then(|b| b.version.as_deref()),
        );
    Ok(serde_json::json!({
        "app_version": app_version,
        "cli": cli,
        "daemon": {
            "installed": daemon.service_file.is_some(),
            "service_file": daemon.service_file,
            "binary": daemon.binary,
            "binary_owner": binary_owner,
            "running": daemon.running,
            "version": daemon.version,
            "outdated": outdated,
            "needs_restart": needs_restart,
            "running_binary": daemon.running_binary,
            "effective_binary": effective_binary,
            "match": matched,
            "auto_restart_error": AUTO_RESTART_ERROR.lock().ok().and_then(|e| e.clone()),
        },
    }))
}

/// Install, the whole thing in one click: link `pons` (pointing into the app
/// bundle) into a writable directory on the login shell's PATH, else
/// ~/.local/bin plus one marked line in the shell's login profile.
/// `replace` replaces a foreign symlink (the person confirmed); a regular
/// file is never touched.
#[tauri::command]
pub async fn cli_tools_install(replace: Option<bool>) -> Reply {
    blocking(move || {
        let dir = bundled_dir().ok_or("can't tell where the app is")?;
        cli_tools::install(
            &dir,
            replace.unwrap_or(false),
            cli_tools::ShellEnv::from_env().as_ref(),
            &cli_tools::link_dirs(),
        )
    })
    .await
}

/// Remove the `pons` links into a Pons app and the PATH line Install added.
#[tauri::command]
pub async fn cli_tools_uninstall() -> Reply {
    blocking(|| {
        cli_tools::uninstall(
            &cli_tools::link_dirs(),
            bundled_dir().as_deref(),
            cli_tools::ShellEnv::from_env().as_ref(),
        )
    })
    .await
}

/// Install (or reinstall) the background service with the bundled ponsd.
#[tauri::command]
pub async fn daemon_service_install() -> Reply {
    blocking(|| {
        let dir = bundled_dir().ok_or("can't tell where the app is")?;
        let bundled =
            cli_tools::bundled_in(&dir).ok_or("this build of the app doesn't include ponsd")?;
        let message = service::install(Some(&bundled.ponsd))?;
        Ok(serde_json::json!({ "message": message }))
    })
    .await
}

#[tauri::command]
pub async fn daemon_service_restart() -> Reply {
    blocking(|| Ok(serde_json::json!({ "message": service::restart()? }))).await
}

/// Why the last automatic restart failed, for the banner.
static AUTO_RESTART_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// How often the app re-checks the daemon.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);

/// Restart the service if it runs our (replaced) ponsd and an older version
/// still answers. Tries once per stale version, so a failing restart doesn't
/// loop; the failure is shown in the banner.
async fn check_daemon(tried: &mut Option<String>) {
    let Some(bundled) = bundled_dir().and_then(|d| cli_tools::bundled_in(&d)) else {
        return;
    };
    let daemon = service::status().await;
    let binary = daemon.running_binary.clone().or(daemon.binary.clone());
    let stale = cli_tools::daemon_match(
        daemon.running,
        binary.as_deref(),
        daemon.version.as_deref(),
        Some(&bundled),
    ) == cli_tools::DaemonMatch::Stale;
    // Restarting reloads the service file, so it must point at our ponsd.
    if !stale
        || !cli_tools::daemon_needs_restart(
            daemon.binary.as_deref(),
            daemon.version.as_deref(),
            &bundled,
        )
    {
        return;
    }
    if tried.as_deref() == daemon.version.as_deref() {
        return;
    }
    *tried = daemon.version.clone();
    let result = tauri::async_runtime::spawn_blocking(service::restart)
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    let error = match result {
        Ok(message) => {
            eprintln!("pons: updated ponsd: {message}");
            None
        }
        Err(e) => {
            eprintln!("pons: couldn't restart the outdated ponsd: {e}");
            Some(e)
        }
    };
    if let Ok(mut slot) = AUTO_RESTART_ERROR.lock() {
        *slot = error;
    }
}

/// Check the daemon at launch and every few minutes. Call once from `setup`.
pub fn start() {
    tauri::async_runtime::spawn(async {
        let mut tried = None;
        loop {
            check_daemon(&mut tried).await;
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}
