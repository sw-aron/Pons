//! Auto-update (Tauri's updater plugin, signed artifacts).
//!
//! While the app runs it checks `latest.json` on the newest GitHub release
//! at launch and then every minute. A newer version is downloaded (and its
//! signature verified) in the background, then the UI is told
//! (`pons://update-ready`) and shows a toast. "Restart" installs it and
//! relaunches; the UI saves where the person was first, and reopens there.
//!
//! Off in debug builds (`tauri dev`), with `PONS_UPDATER=off`, and while the
//! public key in `tauri.conf.json` is still the placeholder (the owner adds
//! the real one; see "Auto-update" in docs/SPEC.md).

use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};

const EVERY: Duration = Duration::from_secs(60);
/// What `plugins.updater.pubkey` holds until the owner sets the real key.
const PLACEHOLDER_PREFIX: &str = "PONS_UPDATER_PUBKEY_PLACEHOLDER";

#[derive(Clone, Debug, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
}

struct Ready {
    info: UpdateInfo,
    update: Update,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub struct Updates {
    ready: Mutex<Option<Ready>>,
    last_error: Mutex<Option<String>>,
}

#[derive(Serialize)]
pub struct UpdateStatus {
    pub enabled: bool,
    /// Why updates are off, when they are.
    pub reason: Option<String>,
    pub current_version: String,
    /// A downloaded update waiting for a restart.
    pub ready: Option<UpdateInfo>,
    pub last_error: Option<String>,
}

/// Why the updater is off, or None when it runs.
fn disabled_reason<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    if cfg!(debug_assertions) {
        return Some("development build".into());
    }
    if std::env::var("PONS_UPDATER").is_ok_and(|v| v == "off") {
        return Some("PONS_UPDATER=off".into());
    }
    let pubkey = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(|k| k.as_str())
        .unwrap_or_default();
    if pubkey.is_empty() || pubkey.starts_with(PLACEHOLDER_PREFIX) {
        return Some("no updater public key configured (placeholder in tauri.conf.json)".into());
    }
    None
}

/// Start the background checks. Call once from `setup`.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    app.manage(Updates::default());
    if let Some(reason) = disabled_reason(app) {
        eprintln!("pons: auto-update off: {reason}");
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let result = check_once(&app).await;
            if let Some(state) = app.try_state::<Updates>() {
                *state.last_error.lock().expect("updates poisoned") = result.err();
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

/// Check, and download a newer version that isn't downloaded yet.
async fn check_once<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let Some(update) = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let state = app.state::<Updates>();
    let have = state
        .ready
        .lock()
        .expect("updates poisoned")
        .as_ref()
        .map(|r| r.info.version.clone());
    if have.as_deref() == Some(update.version.as_str()) {
        return Ok(());
    }
    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    let info = UpdateInfo {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        notes: update.body.clone(),
    };
    *state.ready.lock().expect("updates poisoned") = Some(Ready {
        info: info.clone(),
        update,
        bytes,
    });
    let _ = app.emit("pons://update-ready", info);
    Ok(())
}

#[tauri::command]
pub fn update_status<R: Runtime>(app: AppHandle<R>) -> UpdateStatus {
    let state = app.state::<Updates>();
    let reason = disabled_reason(&app);
    UpdateStatus {
        enabled: reason.is_none(),
        reason,
        current_version: app.package_info().version.to_string(),
        ready: state
            .ready
            .lock()
            .expect("updates poisoned")
            .as_ref()
            .map(|r| r.info.clone()),
        last_error: state.last_error.lock().expect("updates poisoned").clone(),
    }
}

/// Check now (the Settings button); the result arrives as `pons://update-ready`.
#[tauri::command]
pub async fn update_check<R: Runtime>(app: AppHandle<R>) -> Result<Option<UpdateInfo>, String> {
    if let Some(reason) = disabled_reason(&app) {
        return Err(format!("auto-update is off: {reason}"));
    }
    let result = check_once(&app).await;
    let state = app.state::<Updates>();
    *state.last_error.lock().expect("updates poisoned") = result.clone().err();
    result?;
    Ok(state
        .ready
        .lock()
        .expect("updates poisoned")
        .as_ref()
        .map(|r| r.info.clone()))
}

/// Install the downloaded update and relaunch. The UI has saved its place.
#[tauri::command]
pub fn update_restart<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let state = app.state::<Updates>();
    let ready = state.ready.lock().expect("updates poisoned").take();
    let Some(ready) = ready else {
        return Err("no update is ready".into());
    };
    ready
        .update
        .install(&ready.bytes)
        .map_err(|e| e.to_string())?;
    app.restart()
}
