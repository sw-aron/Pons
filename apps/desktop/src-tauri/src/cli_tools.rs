//! The `pons` and `ponsd` binaries bundled in Pons.app (Tauri sidecars, in
//! `Contents/MacOS` next to the app's own executable): the "Command line
//! tools" card in Settings and the first-run step. The decisions live in
//! `pons_api::cli_tools` and `pons_api::service`; this only wires them up.
//!
//! On launch, if the background service runs this app's ponsd and an older
//! version answers (the app was just updated, which replaced the binary in
//! place), the service is restarted so the new ponsd takes over.

use std::path::PathBuf;

use pons_api::cli_tools;
use pons_api::service;
use tauri::{AppHandle, Runtime};

use crate::{Reply, blocking};

/// Overrides where the bundled binaries are (for trying the flow with a
/// fake bundle).
const BUNDLED_DIR_ENV: &str = "PONS_BUNDLED_BIN_DIR";

/// The directory holding the app's own executable (`Contents/MacOS` in a
/// bundle, `target/debug` in `tauri dev`).
fn bundled_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(BUNDLED_DIR_ENV) {
        return Some(PathBuf::from(dir));
    }
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.parent().map(PathBuf::from)
}

fn path_env() -> Option<std::ffi::OsString> {
    std::env::var_os("PATH")
}

/// Bundled version, installed `pons`, where Install would link it, and the
/// service's state.
#[tauri::command]
pub async fn cli_tools_status<R: Runtime>(app: AppHandle<R>) -> Reply {
    let app_version = app.package_info().version.to_string();
    let cli = tauri::async_runtime::spawn_blocking(|| {
        cli_tools::status(bundled_dir().as_deref(), path_env().as_deref())
    })
    .await
    .map_err(|e| e.to_string())?;
    let daemon = service::status().await;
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
        },
    }))
}

/// Link `pons` onto PATH, pointing into the app bundle. `replace` replaces a
/// foreign symlink (the person confirmed); a regular file is never touched.
#[tauri::command]
pub async fn cli_tools_install(replace: Option<bool>) -> Reply {
    blocking(move || {
        let dir = bundled_dir().ok_or("can't tell where the app is")?;
        let bundled = cli_tools::bundled_in(&dir)
            .ok_or("this build of the app doesn't include the command line tools")?;
        let path = path_env();
        let plan = cli_tools::plan_link(&cli_tools::link_dirs(), path.as_deref(), Some(&dir))
            .ok_or("no writable place to link pons: neither /usr/local/bin nor ~/.local/bin")?;
        cli_tools::install_link(
            &bundled.pons,
            &plan.path,
            replace.unwrap_or(false),
            path.as_deref(),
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

/// After an update: restart the service if it runs our (replaced) ponsd and
/// the old version still answers. Call once from `setup`.
pub fn start() {
    tauri::async_runtime::spawn(async {
        let Some(bundled) = bundled_dir().and_then(|d| cli_tools::bundled_in(&d)) else {
            return;
        };
        let daemon = service::status().await;
        if !daemon.running
            || !cli_tools::daemon_needs_restart(
                daemon.binary.as_deref(),
                daemon.version.as_deref(),
                &bundled,
            )
        {
            return;
        }
        let result = tauri::async_runtime::spawn_blocking(service::restart).await;
        match result {
            Ok(Ok(message)) => eprintln!("pons: updated ponsd: {message}"),
            Ok(Err(e)) => eprintln!("pons: couldn't restart ponsd after the update: {e}"),
            Err(e) => eprintln!("pons: couldn't restart ponsd after the update: {e}"),
        }
    });
}
