//! The Pons app's backend.
//!
//! Deliberately thin: every command goes through `pons-api`, the same layer
//! the CLI and the MCP server use. Repo requests go to `ponsd` when it's
//! running and run in-process otherwise. So the app can't do anything an
//! agent can't (the MCP parity rule), and there's one implementation of
//! each operation.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use pons_api::Request;
use serde_json::Value;

type Reply = Result<Value, String>;

fn json<T: serde::Serialize>(value: T) -> Reply {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// Any repo request (`pons_api::Request` as JSON: `{"method": ..., "params": ...}`).
#[tauri::command]
async fn pons(repo: String, request: Value) -> Reply {
    let request: Request =
        serde_json::from_value(request).map_err(|e| format!("bad request: {e}"))?;
    pons_api::dispatch(Path::new(&repo), request).await
}

#[tauri::command]
async fn test(repo: String, lane: String) -> Reply {
    json(pons_api::test(Path::new(&repo), &lane).await?)
}

/// Sync, test and land if green. `allow_secrets` waives secret-scan findings
/// (`path:line`), chosen by the person in the app.
#[tauri::command(rename_all = "snake_case")]
async fn land_tested(repo: String, lane: String, allow_secrets: Option<Vec<String>>) -> Reply {
    let allow = allow_secrets.unwrap_or_default();
    json(pons_api::land_tested_with(Path::new(&repo), &lane, &allow, None).await?)
}

/// Approve a lane's protected changes. Only sent on a person's click (the
/// app shows a confirmation first), always as the human using the app.
#[tauri::command(rename_all = "snake_case")]
async fn approve(repo: String, lane: String, confirm_human: bool) -> Reply {
    if !confirm_human {
        return Err(
            "approving protected changes needs confirm_human, set on a person's click".into(),
        );
    }
    pons_api::dispatch(
        Path::new(&repo),
        Request::Approve {
            lane,
            actor: whoami(),
        },
    )
    .await
}

/// Land every queued lane in order (runs here, like `pons queue run`).
#[tauri::command]
async fn queue_run(repo: String) -> Reply {
    json(pons_api::queue_run(Path::new(&repo)).await?)
}

/// Send unpublished landings through pull requests; `wait` polls CI until
/// done, failed, or 30 minutes pass.
#[tauri::command]
async fn publish(repo: String, wait: bool) -> Reply {
    let options = pons_api::PublishOptions {
        wait,
        ..Default::default()
    };
    json(pons_api::publish(Path::new(&repo), &options).await?)
}

/// Sync issues with GitHub both ways (runs `gh` here).
#[tauri::command]
async fn issue_sync(repo: String) -> Reply {
    json(pons_api::issue_sync(Path::new(&repo)).await?)
}

/// Run blocking keychain work off the async runtime's threads.
async fn blocking<T: serde::Serialize + Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Reply {
    let value = tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())??;
    json(value)
}

/// Secrets' metadata (never values). `repo` decides `in_scope`.
#[tauri::command]
async fn secret_list(repo: Option<String>) -> Reply {
    let cwd = PathBuf::from(repo.unwrap_or_else(|| "/".into()));
    blocking(move || pons_api::secret_list(&cwd)).await
}

/// Store a value in the keychain. The value is sent once and never returned.
#[tauri::command]
async fn secret_set(
    name: String,
    value: String,
    repo: Option<String>,
    global: bool,
    description: Option<String>,
) -> Reply {
    blocking(move || {
        let cwd = PathBuf::from(repo.clone().unwrap_or_else(|| "/".into()));
        let scope = pons_api::ScopeArgs {
            repo: if global {
                None
            } else {
                repo.map(PathBuf::from)
            },
            global,
        };
        let description = description.filter(|d| !d.trim().is_empty());
        pons_api::secret_set(&cwd, &name, &value, &scope, description.as_deref())
    })
    .await
}

#[tauri::command]
async fn secret_rotate(name: String, value: String) -> Reply {
    blocking(move || pons_api::secret_rotate(&name, &value)).await
}

#[tauri::command]
async fn secret_remove(name: String) -> Reply {
    blocking(move || pons_api::secret_remove(&name)).await
}

/// Grant a secret. A person's decision: only sent on a click after a
/// confirmation, as the human using the app.
#[tauri::command(rename_all = "snake_case")]
async fn secret_grant(name: String, to: String, confirm_human: bool) -> Reply {
    if !confirm_human {
        return Err("granting a secret needs confirm_human, set on a person's click".into());
    }
    blocking(move || pons_api::secret_grant(&name, &to, Some(&whoami()))).await
}

#[tauri::command]
async fn secret_revoke(name: String, from: String) -> Reply {
    blocking(move || pons_api::secret_revoke(&name, &from)).await
}

#[tauri::command]
fn repos() -> Reply {
    json(pons_api::repos()?)
}

#[tauri::command]
fn repo_add(path: String) -> Reply {
    json(pons_api::repo_add(&expand(&path), None)?)
}

#[tauri::command]
fn repo_remove(path: String) -> Reply {
    json(pons_api::repo_remove(Path::new(&path))?)
}

/// Start managing a directory with Pons (which also registers it).
#[tauri::command]
async fn repo_init(path: String) -> Reply {
    pons_api::dispatch(&expand(&path), Request::Init { lanes_dir: None }).await
}

#[tauri::command]
fn assets() -> Reply {
    json(pons_api::assets()?)
}

#[tauri::command]
fn agents(repo: Option<String>) -> Reply {
    json(pons_api::agent_list(repo.as_deref().map(Path::new))?)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn agent_start(
    repo: String,
    lane: String,
    task: String,
    agent: String,
    model: Option<String>,
    scope: Option<Vec<String>>,
    exclusive: Option<bool>,
    issue: Option<String>,
) -> Reply {
    let options = pons_api::AgentStartOptions {
        lane,
        task,
        agent,
        model,
        scope: scope.unwrap_or_default(),
        exclusive: exclusive.unwrap_or(false),
        issue,
    };
    json(pons_api::agent_start_with(Path::new(&repo), &options).await?)
}

#[tauri::command]
fn agent_log(repo: String, lane: String) -> Reply {
    json(pons_api::agent_log(Path::new(&repo), &lane, 64 * 1024)?)
}

#[tauri::command]
fn agent_stop(repo: String, lane: String) -> Reply {
    json(pons_api::agent_stop(Path::new(&repo), &lane)?)
}

/// Whether ponsd is running, and which repos it has open.
#[tauri::command]
async fn daemon_status() -> Reply {
    let socket = pons_api::socket_path();
    match pons_api::Client::connect(&socket).await {
        Ok(mut client) => {
            let info = client.call(Path::new("/"), Request::Ping).await?;
            Ok(serde_json::json!({ "running": true, "socket": socket, "info": info }))
        }
        Err(_) => Ok(serde_json::json!({ "running": false, "socket": socket })),
    }
}

/// The person using the app, as a Pons actor.
#[tauri::command]
fn whoami() -> String {
    let user = std::env::var("USER").unwrap_or_else(|_| "me".into());
    pons_core::Actor::human(user).to_string()
}

/// Show a file or folder in Finder.
#[tauri::command]
fn reveal(path: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open")
        .arg("-R")
        .arg(&path)
        .status();
    #[cfg(not(target_os = "macos"))]
    let status = std::process::Command::new("xdg-open")
        .arg(Path::new(&path).parent().unwrap_or(Path::new("/")))
        .status();
    status.map(|_| ()).map_err(|e| e.to_string())
}

/// Open a web link (a pull request or issue) in the default browser.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("not a web link: {url}"));
    }
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(not(target_os = "macos"))]
    let opener = "xdg-open";
    std::process::Command::new(opener)
        .arg(&url)
        .status()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(path),
    }
}

/// Apps opened from Finder get a minimal PATH, which hides git, claude and
/// codex. Use the login shell's PATH instead, like a terminal would.
fn use_login_shell_path() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let Ok(out) = std::process::Command::new(shell)
        .args(["-lc", "printf %s \"$PATH\""])
        .output()
    else {
        return;
    };
    let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && !path.is_empty() {
        // SAFETY: runs at startup, before any other thread exists.
        unsafe { std::env::set_var("PATH", path) };
    }
}

fn main() {
    use_login_shell_path();
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            pons,
            test,
            land_tested,
            approve,
            queue_run,
            publish,
            issue_sync,
            secret_list,
            secret_set,
            secret_rotate,
            secret_remove,
            secret_grant,
            secret_revoke,
            open_url,
            repos,
            repo_add,
            repo_remove,
            repo_init,
            assets,
            agents,
            agent_start,
            agent_log,
            agent_stop,
            daemon_status,
            reveal,
            whoami,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Pons app");
}
