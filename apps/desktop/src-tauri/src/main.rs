//! The Pons app's backend.
//!
//! Deliberately thin: every command goes through `pons-api`, the same layer
//! the CLI and the MCP server use. Repo requests go to `ponsd` when it's
//! running and run in-process otherwise. So the app can't do anything an
//! agent can't (the MCP parity rule), and there's one implementation of
//! each operation.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli_tools;
mod machines;
mod notifications;
mod pairing;
mod terminal;
mod updates;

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
    let request = from_this_app(request);
    notifications::record_request(&repo, &request);
    let reply = pons_api::dispatch(Path::new(&repo), request.clone()).await;
    notifications::record_request(&repo, &request);
    reply
}

/// Requests that record which client sent them (a decision's answer or
/// dismissal, L138) say it's this app, and a person's answer is the human
/// using it: ponsd assumes neither.
fn from_this_app(request: Request) -> Request {
    let mut request = request.sent_by(pons_api::via::ClientKind::Desktop);
    match &mut request {
        Request::ChatDecisionAnswer {
            answer: pons_api::chat::decisions::DecisionAnswer { by, .. },
        }
        | Request::ChatDecisionDismiss { by, .. }
        | Request::ChatConnectorDecline { by, .. } => {
            by.get_or_insert_with(whoami);
        }
        _ => {}
    }
    request
}

#[tauri::command]
async fn test(repo: String, lane: String) -> Reply {
    notifications::record_action(&repo, Some(&lane));
    let outcome = pons_api::test(Path::new(&repo), &lane).await;
    notifications::record_action(&repo, Some(&lane));
    json(outcome?)
}

/// Sync, test and land if green. `allow_secrets` waives secret-scan findings
/// (`path:line`), chosen by the person in the app.
#[tauri::command(rename_all = "snake_case")]
async fn land_tested(
    repo: String,
    lane: String,
    allow_secrets: Option<Vec<String>>,
    waived_version: Option<pons_engine::LaneVersion>,
) -> Reply {
    let waivers = pons_api::chat::approvals::Waivers {
        guard: None,
        allow_secrets: allow_secrets.unwrap_or_default(),
        version: waived_version,
        drop_frozen_edits: false,
    };
    notifications::record_action(&repo, Some(&lane));
    let outcome = pons_api::land_tested_with(Path::new(&repo), &lane, &waivers, None).await;
    notifications::record_action(&repo, Some(&lane));
    json(outcome?)
}

/// Approve a lane's protected changes. Only sent on a person's click (the
/// app shows a confirmation first), always as the human using the app.
#[tauri::command(rename_all = "snake_case")]
async fn approve(
    repo: String,
    lane: String,
    confirm_human: bool,
    // What the person was shown.
    version: Option<pons_engine::LaneVersion>,
) -> Reply {
    if !confirm_human {
        return Err(
            "approving protected changes needs confirm_human, set on a person's click".into(),
        );
    }
    notifications::record_action(&repo, Some(&lane));
    pons_api::dispatch(
        Path::new(&repo),
        Request::Approve {
            lane,
            actor: whoami(),
            version,
        },
    )
    .await
}

/// Land every queued lane in order (runs here, like `pons queue run`).
#[tauri::command]
async fn queue_run(repo: String) -> Reply {
    notifications::record_action(&repo, None);
    let outcome = pons_api::queue_run(Path::new(&repo)).await;
    notifications::record_action(&repo, None);
    json(outcome?)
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

/// Trunk's CI state after a merge and the open red alert (#166); `check`
/// looks at GitHub now.
#[tauri::command]
async fn trunk_status(repo: String, check: bool) -> Reply {
    json(pons_api::trunk_status(Path::new(&repo), check).await?)
}

/// The owner's click: revert a red trunk's culprit (or `target`) as a new
/// landing, tested and published. The app acts for the person at the
/// keyboard, so the actor is the local user.
#[tauri::command]
async fn trunk_revert(repo: String, target: Option<String>) -> Reply {
    notifications::record_action(&repo, None);
    let outcome = pons_api::revert(
        Path::new(&repo),
        target.as_deref(),
        Some(
            &pons_core::Actor::human(std::env::var("USER").unwrap_or_else(|_| "me".into()))
                .to_string(),
        ),
        &pons_api::RevertOptions::default(),
    )
    .await;
    notifications::record_action(&repo, None);
    json(outcome?)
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

/// Devices (#134): the owner's machines, their health and recent runs, and
/// every repo's routing rules. Never returns a token.
#[tauri::command]
async fn devices_list(probe: bool) -> Reply {
    blocking(move || pons_api::devices::device_list(probe)).await
}

/// A one-time join code for pairing a machine over Tailscale, with its QR
/// code. Shown once; it works once, for ten minutes.
#[tauri::command]
async fn device_code(url: Option<String>) -> Reply {
    let code = pons_api::devices::device_code(url.filter(|u| !u.trim().is_empty())).await?;
    let qr = pairing::qr_svg(&code.code)?;
    let mut value = json(code)?;
    value["qr_svg"] = Value::String(qr);
    Ok(value)
}

/// Add a machine reached with ssh (the owner's keys and config, BatchMode).
#[tauri::command]
async fn device_add_ssh(target: String, name: Option<String>) -> Reply {
    blocking(move || {
        pons_api::devices::device_add_ssh(&target, name.filter(|n| !n.trim().is_empty()))
    })
    .await
}

#[tauri::command]
async fn device_remove(name: String) -> Reply {
    blocking(move || pons_api::devices::device_remove(&name)).await
}

#[tauri::command]
async fn device_rename(name: String, new_name: String) -> Reply {
    blocking(move || pons_api::devices::device_rename(&name, &new_name)).await
}

#[tauri::command]
async fn device_label(name: String, add: Vec<String>, remove: Vec<String>) -> Reply {
    blocking(move || pons_api::devices::device_label(&name, &add, &remove)).await
}

/// A repo's checks rule: with `checks`, replace it; with `clear`, remove it.
#[tauri::command]
async fn device_route(repo: String, checks: Option<Vec<String>>, clear: bool) -> Reply {
    blocking(move || pons_api::devices::device_route(Path::new(&repo), "checks", checks, clear))
        .await
}

/// Cloud hosts (#15), tested now. Never returns a token.
#[tauri::command]
async fn cloud_status() -> Reply {
    blocking(|| pons_api::cloud::cloud_status(None)).await
}

/// Test a host with the token, then keep the URL in ~/.pons/cloud.toml and
/// the secrets in the keychain. The token is sent once and never returned.
#[tauri::command]
async fn cloud_connect(
    url: String,
    token: String,
    host: Option<String>,
    cf_client_id: Option<String>,
    cf_secret: Option<String>,
) -> Reply {
    blocking(move || {
        pons_api::cloud::cloud_connect(pons_api::cloud::ConnectOptions {
            name: host,
            url,
            token,
            cf_client_id,
            cf_secret,
        })
    })
    .await
}

#[tauri::command]
async fn cloud_disconnect(host: Option<String>) -> Reply {
    blocking(move || pons_api::cloud::cloud_disconnect(host.as_deref())).await
}

#[tauri::command]
async fn cloud_repos(host: Option<String>) -> Reply {
    blocking(move || pons_api::cloud::cloud_repos(host.as_deref())).await
}

#[tauri::command]
async fn cloud_host_clone(host: Option<String>, url: String, name: Option<String>) -> Reply {
    blocking(move || pons_api::cloud::cloud_host_clone(host.as_deref(), &url, name.as_deref()))
        .await
}

/// Clone a repo from the cloud host to this machine (`pons cloud clone`).
#[tauri::command]
async fn cloud_clone(host: Option<String>, repo: String, dest: String) -> Reply {
    pons_api::cloud::cloud_clone(host.as_deref(), &repo, &expand(&dest)).await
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

// ---------- connectors (L143): the CLIs' MCP servers, never a token ----------
//
// The same pons-api calls `pons connector` makes, as the owner (the app is
// never a chat's or agent's run). Signing in is done by ponsd, which runs
// the CLI's own `mcp login`; nothing the CLI prints comes back.

/// Both CLIs' servers with their status; `refresh` checks them now.
#[tauri::command]
async fn connector_list(refresh: bool) -> Reply {
    json(pons_api::connectors::list(refresh).await?)
}

/// Add an HTTP server by URL to the CLIs' user config.
#[tauri::command]
async fn connector_add(name: String, url: String, clients: Vec<String>) -> Reply {
    json(pons_api::connectors::add(&name, &url, clients).await?)
}

/// Remove a server from a CLI's config (or every CLI's): the row's scope
/// and project say which.
#[tauri::command]
async fn connector_remove(
    name: String,
    client: Option<String>,
    scope: Option<String>,
    project: Option<String>,
) -> Reply {
    json(pons_api::connectors::remove(&name, client, scope, project).await?)
}

fn connector_target(
    name: String,
    client: String,
    scope: Option<String>,
    project: Option<String>,
) -> pons_api::connectors::Target {
    pons_api::connectors::Target {
        name,
        client,
        scope,
        project,
    }
}

/// Start the CLI's sign-in in ponsd (it opens the browser). A person's
/// click only: the Connectors page or a chat's card (`request`), naming the
/// server's scope and project.
#[tauri::command]
async fn connector_sign_in(
    name: String,
    client: String,
    scope: Option<String>,
    project: Option<String>,
    request: Option<u64>,
    confirm_human: bool,
) -> Reply {
    if !confirm_human {
        return Err(
            "signing in to a connector needs confirm_human, set on a person's click".into(),
        );
    }
    let target = connector_target(name, client, scope, project);
    json(pons_api::connectors::sign_in(target, request, &whoami()).await?)
}

/// Stop a sign-in that's waiting for the browser. A person's click only.
#[tauri::command]
async fn connector_sign_in_cancel(
    name: String,
    client: String,
    scope: Option<String>,
    project: Option<String>,
    confirm_human: bool,
) -> Reply {
    if !confirm_human {
        return Err(
            "cancelling a connector sign-in needs confirm_human, set on a person's click".into(),
        );
    }
    let target = connector_target(name, client, scope, project);
    json(pons_api::connectors::cancel(target, &whoami()).await?)
}

/// Sign out: the CLI deletes its sign-in. A person's click only.
#[tauri::command]
async fn connector_sign_out(
    name: String,
    client: String,
    scope: Option<String>,
    project: Option<String>,
    confirm_human: bool,
) -> Reply {
    if !confirm_human {
        return Err(
            "signing out of a connector needs confirm_human, set on a person's click".into(),
        );
    }
    let target = connector_target(name, client, scope, project);
    json(pons_api::connectors::sign_out(target, &whoami()).await?)
}

// ---------- MCP connections (L127): the owner's, never a token ----------
//
// The same pons-api calls `pons mcp-connection` makes, as the owner (the
// app is never a chat's or agent's run). Sign-in, checking and revoking on
// removal are done by ponsd, which alone reads the tokens.

/// Every connection with its status; `repo` decides `in_scope`.
#[tauri::command]
async fn mcp_connection_list(repo: Option<String>) -> Reply {
    let cwd = PathBuf::from(repo.unwrap_or_else(|| "/".into()));
    blocking(move || pons_api::mcp_connections::connection_list(&cwd)).await
}

/// Add a connection: `auth` is `oauth` or `secret:<NAME>`. No repo may use
/// it until the owner grants one.
#[tauri::command]
async fn mcp_connection_add(name: String, url: String, auth: String) -> Reply {
    blocking(move || pons_api::mcp_connections::connection_add(&name, &url, None, &auth)).await
}

/// Remove a connection; an OAuth one's tokens are revoked where the server
/// offers that, and deleted.
#[tauri::command]
async fn mcp_connection_remove(name: String) -> Reply {
    json(pons_api::mcp_connections::connection_remove(&name).await?)
}

/// Start signing in: ponsd answers with the URL to open. A person's
/// decision, so only sent on a click after the app set `confirm_human`.
#[tauri::command]
async fn mcp_connection_sign_in(name: String, confirm_human: bool) -> Reply {
    if !confirm_human {
        return Err(
            "signing in to an MCP connection needs confirm_human, set on a person's click".into(),
        );
    }
    json(pons_api::mcp_connections::connection_sign_in(&name, Some(&whoami())).await?)
}

/// Where the sign-in ponsd started stands.
#[tauri::command]
async fn mcp_connection_sign_in_status(name: String) -> Reply {
    json(pons_api::mcp_connections::connection_sign_in_status(&name).await?)
}

/// Ask a connection's server, through ponsd, whether it answers and how
/// many tools it offers. The owner's, like signing in.
#[tauri::command]
async fn mcp_connection_check(name: String) -> Reply {
    json(pons_api::mcp_connections::connection_check(&name, Some(&whoami())).await?)
}

/// Let a repo's (or, with `all`, every repo's) chats and agents use a
/// connection. A person's decision, like granting a secret.
#[tauri::command]
async fn mcp_connection_grant(
    name: String,
    repo: Option<String>,
    all: bool,
    confirm_human: bool,
) -> Reply {
    if !confirm_human {
        return Err(
            "granting an MCP connection needs confirm_human, set on a person's click".into(),
        );
    }
    blocking(move || {
        let repo = repo.map(PathBuf::from);
        pons_api::mcp_connections::connection_grant(
            Path::new("/"),
            &name,
            repo.as_deref(),
            all,
            Some(&whoami()),
        )
    })
    .await
}

/// Take a repo's (or every repo's) access away.
#[tauri::command]
async fn mcp_connection_revoke(name: String, repo: Option<String>, all: bool) -> Reply {
    blocking(move || {
        let repo = repo.map(PathBuf::from);
        pons_api::mcp_connections::connection_revoke(
            Path::new("/"),
            &name,
            repo.as_deref(),
            all,
            Some(&whoami()),
        )
    })
    .await
}

// ---------- git accounts (#97); never returns a token ----------

#[tauri::command]
async fn account_list() -> Reply {
    blocking(pons_api::account_list).await
}

/// Add an account from a pasted token (classic or fine-grained). The token
/// goes to the keychain and is never sent back.
#[tauri::command]
async fn account_add_token(token: String, id: Option<String>, label: Option<String>) -> Reply {
    let add = pons_api::AccountAdd {
        id: id.filter(|s| !s.trim().is_empty()),
        label: label.filter(|s| !s.trim().is_empty()),
        ..Default::default()
    };
    json(pons_api::account_add(add, Some(token)).await?)
}

#[tauri::command]
async fn account_gh_logins() -> Reply {
    json(pons_api::account_gh_logins(None).await?)
}

#[tauri::command]
async fn account_import_gh(user: Option<String>) -> Reply {
    json(pons_api::account_import_gh(user, pons_api::AccountAdd::default()).await?)
}

/// Start device-flow sign-in; `client_id` (if given) is remembered.
#[tauri::command(rename_all = "snake_case")]
async fn account_login_start(client_id: Option<String>) -> Reply {
    let client_id = client_id.filter(|s| !s.trim().is_empty());
    if let Some(id) = &client_id {
        pons_api::account_set_client_id(Some(id))?;
    }
    json(pons_api::account_login_start(client_id, pons_api::AccountAdd::default()).await?)
}

#[tauri::command(rename_all = "snake_case")]
async fn account_login_poll(login_id: String) -> Reply {
    json(pons_api::account_login_poll(login_id).await?)
}

#[tauri::command]
async fn account_remove(id: String) -> Reply {
    blocking(move || pons_api::account_remove(&id)).await
}

#[tauri::command]
async fn account_default(id: Option<String>) -> Reply {
    blocking(move || pons_api::account_default(id.as_deref())).await
}

// ---------- the Pons GitHub App (#135); never returns a secret ----------

#[tauri::command]
async fn github_app_status() -> Reply {
    blocking(pons_api::github_app_status).await
}

#[tauri::command]
async fn github_app_installations() -> Reply {
    blocking(pons_api::github_app_installations).await
}

/// Start the manifest flow: a loopback page that posts the manifest to
/// GitHub. The app opens the returned URL and polls.
#[tauri::command(rename_all = "snake_case")]
async fn github_app_create_start(
    org: Option<String>,
    name: Option<String>,
    webhook_url: Option<String>,
) -> Reply {
    let nonempty = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let opts = pons_api::GithubAppSetupOptions {
        org: nonempty(org),
        name: nonempty(name),
        webhook_url: nonempty(webhook_url),
        host: None,
    };
    blocking(move || pons_api::github_app_create_start(opts)).await
}

#[tauri::command(rename_all = "snake_case")]
async fn github_app_create_poll(setup_id: String) -> Reply {
    blocking(move || pons_api::github_app_create_poll(&setup_id)).await
}

/// Forget the app (keys out of the keychain). Only sent from a click after
/// an in-app confirmation.
#[tauri::command(rename_all = "snake_case")]
async fn github_app_remove(confirm_human: bool) -> Reply {
    if !confirm_human {
        return Err("removing the GitHub App needs confirm_human, set on a person's click".into());
    }
    blocking(pons_api::github_app_remove).await
}

#[tauri::command]
async fn github_app_webhook(url: Option<String>) -> Reply {
    let url = url.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    blocking(move || pons_api::github_app_webhook(url.as_deref())).await
}

#[tauri::command]
async fn github_app_trust(login: String) -> Reply {
    blocking(move || pons_api::github_app_trust(login.trim())).await
}

#[tauri::command]
async fn github_app_untrust(login: String) -> Reply {
    blocking(move || pons_api::github_app_untrust(&login)).await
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

/// `git clone`, start Pons there and add it to the list (`pons clone`).
#[tauri::command]
async fn repo_clone(url: String, dest: String) -> Reply {
    pons_api::repo_clone(&url, &expand(&dest)).await
}

/// Make a folder, `git init`, start Pons there and add it (`pons create`).
#[tauri::command]
async fn repo_create(path: String) -> Reply {
    pons_api::repo_create(&expand(&path)).await
}

/// Where new clones and repos go unless the person picks another folder:
/// `~/Developer` when it exists (Xcode and GitHub Desktop use it), else home.
#[tauri::command]
fn default_repo_dir() -> String {
    let home = home();
    let developer = home.join("Developer");
    let dir = if developer.is_dir() { developer } else { home };
    dir.to_string_lossy().into_owned()
}

/// The system folder picker. `None` when the person cancels.
#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, start: Option<String>, title: Option<String>) -> Reply {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if let Some(start) = start.filter(|s| !s.is_empty()) {
        dialog = dialog.set_directory(expand(&start));
    }
    if let Some(title) = title {
        dialog = dialog.set_title(title);
    }
    dialog.pick_folder(move |picked| {
        let _ = tx.send(picked);
    });
    let picked = rx.await.map_err(|e| e.to_string())?;
    match picked.map(|p| p.into_path()) {
        Some(Ok(path)) => json(path.to_string_lossy()),
        Some(Err(e)) => Err(e.to_string()),
        None => Ok(Value::Null),
    }
}

/// The system file picker for chat attachments (#104): the picked paths,
/// empty when the person cancels.
#[tauri::command]
async fn pick_files(app: tauri::AppHandle, title: Option<String>) -> Reply {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if let Some(title) = title {
        dialog = dialog.set_title(title);
    }
    dialog.pick_files(move |picked| {
        let _ = tx.send(picked);
    });
    let picked = rx.await.map_err(|e| e.to_string())?;
    let paths: Vec<String> = picked
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    json(paths)
}

/// A stored image attachment as a `data:` URL, for the transcript's preview
/// (#156). Only files under the chats' `attachments` folders are read.
#[tauri::command]
async fn chat_attachment_preview(path: String) -> Reply {
    let url = tokio::task::spawn_blocking(move || pons_api::chat::attachments::preview(&path))
        .await
        .map_err(|e| e.to_string())??;
    json(url)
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
    agent: Option<String>,
    model: Option<String>,
    scope: Option<Vec<String>>,
    exclusive: Option<bool>,
    issue: Option<String>,
    effort: Option<String>,
    preset: Option<String>,
    queue: Option<bool>,
    role: Option<String>,
    tier: Option<String>,
    continue_on_failure: Option<bool>,
    without_sandbox: Option<bool>,
    confirm_human: Option<bool>,
) -> Reply {
    // Outside the sandbox only on a person's click (the app asks first).
    let without_sandbox = without_sandbox.unwrap_or(false);
    if without_sandbox && confirm_human != Some(true) {
        return Err(
            "starting an agent without the sandbox needs confirm_human, set on a person's click"
                .into(),
        );
    }
    let options = pons_api::AgentStartOptions {
        lane,
        task,
        agent: agent.unwrap_or_default(),
        model,
        scope: scope.unwrap_or_default(),
        exclusive: exclusive.unwrap_or(false),
        issue,
        effort,
        preset,
        role,
        tier,
        queue: queue.unwrap_or(false),
        continue_on_failure: continue_on_failure.unwrap_or(false),
        without_sandbox,
        ..Default::default()
    };
    if options.queue {
        return json(pons_api::agent_start_queued(Path::new(&repo), &options).await?);
    }
    json(pons_api::agent_start_with(Path::new(&repo), &options).await?)
}

/// Settings › Agents: the settings in effect and each subscription's state.
/// Detection runs CLIs (`claude auth status`), so off the main thread.
#[tauri::command]
async fn agent_options() -> Reply {
    let options = tauri::async_runtime::spawn_blocking(|| pons_api::agent_options(None))
        .await
        .map_err(|e| e.to_string())??;
    json(options)
}

/// What this computer still needs to run chats (L118): the general chat's
/// setup page. `force` (Check again) asks the agent CLIs even if their last
/// answers still hold.
#[tauri::command]
async fn agent_setup(force: bool) -> Reply {
    blocking(move || Ok(pons_api::agent_setup(force))).await
}

/// Settings › Agents saves the whole form to ~/.pons/agents.toml.
#[tauri::command]
fn agent_config_save(settings: pons_api::AgentSettings) -> Reply {
    json(pons_api::agent_config_save(&settings)?)
}

/// A lane's agent queue (#80); `pons agent queue [--resume]`.
#[tauri::command]
async fn agent_queue(repo: String, lane: String, resume: Option<bool>) -> Reply {
    json(pons_api::agent_queue(Path::new(&repo), &lane, resume.unwrap_or(false)).await?)
}

/// Remove a queued agent (#80); `pons agent unqueue`.
#[tauri::command]
fn agent_unqueue(repo: String, lane: String, id: String) -> Reply {
    json(pons_api::agent_unqueue(Path::new(&repo), &lane, &id)?)
}

/// The repo's task tree (#79) for the sidebar (#81); `pons task tree`.
#[tauri::command]
async fn task_tree(repo: String) -> Reply {
    json(pons_api::task_tree(Path::new(&repo)).await?)
}

#[tauri::command]
fn agent_log(repo: String, lane: String) -> Reply {
    json(pons_api::agent_log(Path::new(&repo), &lane, 64 * 1024)?)
}

#[tauri::command]
fn agent_stop(repo: String, lane: String) -> Reply {
    notifications::record_action(&repo, Some(&lane));
    json(pons_api::agent_stop(Path::new(&repo), &lane)?)
}

/// Send a lane agent a follow-up message (#67); `pons agent send`.
#[tauri::command]
async fn agent_send(
    repo: String,
    lane: String,
    text: String,
    model: Option<String>,
    effort: Option<String>,
    attachments: Option<Vec<pons_api::AttachmentInput>>,
) -> Reply {
    let options = pons_api::AgentSendOptions {
        text,
        from: None,
        from_lane: None,
        model,
        effort,
        attachments: attachments.unwrap_or_default(),
    };
    json(pons_api::agent_send(Path::new(&repo), &lane, &options).await?)
}

/// A lane agent's chat transcript (#67); `pons agent chat-log`.
#[tauri::command]
async fn agent_chat_log(
    repo: String,
    lane: String,
    since: Option<u64>,
    limit: Option<usize>,
    wait_ms: Option<u64>,
) -> Reply {
    let wait = wait_ms
        .map(|ms| std::time::Duration::from_millis(ms.min(pons_api::AGENT_CHAT_MAX_WAIT_MS)));
    json(pons_api::agent_chat_log(Path::new(&repo), &lane, since, limit, wait).await?)
}

// ---------- lane previews ----------

#[tauri::command]
fn previews(repo: Option<String>) -> Reply {
    json(pons_api::preview_list(repo.as_deref().map(Path::new))?)
}

#[tauri::command]
async fn preview_status(repo: String, lane: String) -> Reply {
    json(pons_api::preview_status(Path::new(&repo), &lane).await?)
}

#[tauri::command]
async fn preview_start(repo: String, lane: String, command: Option<String>) -> Reply {
    notifications::record_action(&repo, Some(&lane));
    let options = pons_api::PreviewOptions {
        lane,
        command: command.filter(|c| !c.trim().is_empty()),
        timeout_secs: None,
    };
    json(pons_api::preview_start(Path::new(&repo), &options).await?)
}

#[tauri::command]
fn preview_stop(repo: String, lane: String) -> Reply {
    notifications::record_action(&repo, Some(&lane));
    json(pons_api::preview_stop(Path::new(&repo), &lane)?)
}

#[tauri::command]
fn preview_logs(repo: String, lane: String) -> Reply {
    json(pons_api::preview_logs(Path::new(&repo), &lane, 16 * 1024)?)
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

/// The disk guard's state on this machine (the banner): `pons disk-guard`.
#[tauri::command]
async fn disk_guard_status(reclaimable: Option<bool>) -> Reply {
    json(pons_api::disk_guard::show(reclaimable.unwrap_or(false)).await?)
}

/// Clean finished lanes where space is low ("Clean now"): `pons disk-guard
/// clean`.
#[tauri::command]
async fn disk_guard_clean() -> Reply {
    json(pons_api::disk_guard::clean_now().await?)
}

/// Start agents anyway for `minutes`, or end that (`None`): `pons
/// disk-guard override`. The owner's, on their click.
#[tauri::command]
async fn disk_guard_override(minutes: Option<u64>) -> Reply {
    json(
        pons_api::disk_guard::set(pons_api::disk_guard::GuardChange {
            allow_starts_minutes: minutes,
            end_override: minutes.is_none(),
            ..Default::default()
        })
        .await?,
    )
}

/// Remote access (Settings card): mode, the running daemon's listener and
/// the URLs to give clients. Same as `pons remote status`.
#[tauri::command]
async fn remote_access_status() -> Reply {
    json(pons_api::remote_access::status().await?)
}

/// Switch remote access to `off`, `tailscale` or `cloudflare` (127.0.0.1
/// for Cloudflare Tunnel) and restart the background service if installed.
/// Same as `pons daemon serve-remote`. Only on a confirmed click.
#[tauri::command]
async fn remote_access_set(mode: String) -> Reply {
    blocking(move || pons_api::remote_access::set_mode(&mode)).await
}

/// Where Tailscale stands on this Mac, for "Use Pons from your phone":
/// not installed, stopped, signed out or running (device, tailnet).
/// Read-only: runs `tailscale status --json`.
#[tauri::command]
async fn tailscale_state() -> Reply {
    json(pons_api::remote_access::tailscale_state().await?)
}

/// Open the Tailscale app so the person can sign in or turn it on. Only on
/// a click.
#[tauri::command]
fn tailscale_open() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .args(["-a", "Tailscale"])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err("couldn't open Tailscale: is it in /Applications?".into())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("open Tailscale yourself (or run `tailscale up`) and sign in".into())
    }
}

/// The person using the app, as a Pons actor.
#[tauri::command]
fn whoami() -> String {
    pons_core::Actor::human(pons_platform::user_name()).to_string()
}

/// Show a file or folder in Finder.
#[tauri::command]
fn reveal(path: String) -> Result<(), String> {
    if cfg!(windows) {
        return Err(format!(
            "showing files isn't supported on Windows yet; open {path} yourself"
        ));
    }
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
    if cfg!(windows) {
        return Err(format!(
            "opening links isn't supported on Windows yet; open {url} yourself"
        ));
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

// ---------- tours and agent setup (app-only, not repository actions) ----------

/// Where the app keeps its own UI state (which tours were seen).
fn tour_file(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager;
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("tours.json"))
}

/// The app's version and the saved tour state (`null` on a fresh install).
#[tauri::command]
fn tour_state_get(app: tauri::AppHandle) -> Reply {
    let version = app.package_info().version.to_string();
    let state = match std::fs::read(tour_file(&app)?) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    Ok(serde_json::json!({ "version": version, "state": state }))
}

#[tauri::command]
fn tour_state_set(app: tauri::AppHandle, state: Value) -> Result<(), String> {
    let path = tour_file(&app)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// Whether `name` is an executable on PATH.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let file = dir.join(name);
            file.is_file()
                && std::fs::metadata(&file).is_ok_and(|m| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        m.permissions().mode() & 0o111 != 0
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = m;
                        true
                    }
                })
        })
    })
}

fn home() -> PathBuf {
    pons_platform::home_dir().unwrap_or_default()
}

/// Claude Code keeps user-scoped MCP servers in `~/.claude.json`.
fn claude_has_pons() -> bool {
    std::fs::read(home().join(".claude.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v.pointer("/mcpServers/pons").is_some())
}

/// Codex keeps MCP servers in `~/.codex/config.toml` as `[mcp_servers.<name>]`.
fn codex_has_pons() -> bool {
    std::fs::read_to_string(home().join(".codex/config.toml")).is_ok_and(|text| {
        text.lines().any(|l| {
            let l = l.trim();
            l == "[mcp_servers.pons]" || l == "[mcp_servers.\"pons\"]"
        })
    })
}

/// Which agent CLIs are installed and which already have Pons registered.
/// `pons` is looked up on the login shell's PATH, read fresh, so it shows up
/// right after Settings › Command line tools › Install.
#[tauri::command]
async fn mcp_status() -> Reply {
    let pons = blocking(|| {
        let shell = pons_api::cli_tools::ShellEnv::from_env();
        let path = pons_api::cli_tools::login_path_or_env(shell.as_ref());
        Ok(pons_api::cli_tools::which("pons", path.as_deref()).is_some())
    })
    .await?;
    Ok(serde_json::json!({
        "pons": pons,
        "claude": { "cli": on_path("claude"), "registered": claude_has_pons() },
        "codex": { "cli": on_path("codex"), "registered": codex_has_pons() },
    }))
}

/// The exact command "Add for me" runs for each agent CLI.
fn mcp_register_command(agent: &str) -> Option<Vec<&'static str>> {
    match agent {
        "claude" => Some(vec![
            "claude", "mcp", "add", "--scope", "user", "pons", "--", "pons", "mcp",
        ]),
        "codex" => Some(vec!["codex", "mcp", "add", "pons", "--", "pons", "mcp"]),
        _ => None,
    }
}

/// Register `pons mcp` with an agent CLI. Only sent on a person's click; the
/// app shows the command before and its output after.
#[tauri::command]
async fn mcp_register(agent: String) -> Reply {
    let argv = mcp_register_command(&agent).ok_or_else(|| format!("unknown agent: {agent}"))?;
    blocking(move || {
        let out = std::process::Command::new(argv[0])
            .args(&argv[1..])
            .output()
            .map_err(|e| format!("couldn't run {}: {e}", argv[0]))?;
        let mut output = String::from_utf8_lossy(&out.stdout).into_owned();
        output.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok(serde_json::json!({
            "command": argv.join(" "),
            "ok": out.status.success(),
            "code": out.status.code(),
            "output": output.trim(),
        }))
    })
    .await
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(path),
    }
}

/// Apps opened from Finder get a minimal PATH, which hides git, claude and
/// codex. Use the login shell's PATH instead, like a terminal would. Windows
/// apps get the person's own.
fn use_login_shell_path() {
    if cfg!(windows) {
        return;
    }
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
    // SAFETY: still the only thread.
    unsafe { pons_api::extend_process_path() };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            updates::start(app.handle());
            notifications::start(app.handle());
            cli_tools::start();
            machines::start(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            pons,
            test,
            land_tested,
            approve,
            queue_run,
            publish,
            trunk_status,
            trunk_revert,
            issue_sync,
            secret_list,
            secret_set,
            secret_rotate,
            devices_list,
            device_code,
            device_add_ssh,
            device_remove,
            device_rename,
            device_label,
            device_route,
            cloud_status,
            cloud_connect,
            cloud_disconnect,
            cloud_repos,
            cloud_host_clone,
            cloud_clone,
            secret_remove,
            secret_grant,
            secret_revoke,
            connector_list,
            connector_add,
            connector_remove,
            connector_sign_in,
            connector_sign_in_cancel,
            connector_sign_out,
            mcp_connection_list,
            mcp_connection_add,
            mcp_connection_remove,
            mcp_connection_sign_in,
            mcp_connection_sign_in_status,
            mcp_connection_check,
            mcp_connection_grant,
            mcp_connection_revoke,
            account_list,
            account_add_token,
            account_gh_logins,
            account_import_gh,
            account_login_start,
            account_login_poll,
            github_app_status,
            github_app_installations,
            github_app_create_start,
            github_app_create_poll,
            github_app_remove,
            github_app_webhook,
            github_app_trust,
            github_app_untrust,
            account_remove,
            account_default,
            open_url,
            repos,
            repo_add,
            repo_remove,
            repo_init,
            repo_clone,
            repo_create,
            default_repo_dir,
            pick_folder,
            pick_files,
            assets,
            agents,
            agent_start,
            agent_log,
            agent_options,
            agent_setup,
            agent_config_save,
            agent_stop,
            agent_send,
            agent_chat_log,
            terminal::open_in_terminal,
            agent_queue,
            agent_unqueue,
            task_tree,
            previews,
            preview_status,
            preview_start,
            preview_stop,
            preview_logs,
            daemon_status,
            reveal,
            chat_attachment_preview,
            whoami,
            tour_state_get,
            tour_state_set,
            mcp_status,
            mcp_register,
            pairing::pair_phone,
            pairing::pair_revoke,
            pairing::paired_devices,
            pairing::paired_device_rename,
            pairing::paired_device_scope,
            pairing::paired_device_remove,
            notifications::notify_list,
            notifications::notify_set,
            notifications::notify_test,
            updates::update_status,
            updates::update_check,
            updates::update_restart,
            cli_tools::cli_tools_status,
            cli_tools::cli_tools_install,
            cli_tools::cli_tools_uninstall,
            cli_tools::daemon_service_install,
            cli_tools::daemon_service_restart,
            machines::machines,
            machines::machine_pons,
            machines::machine_op,
            machines::machine_allow,
            machines::machine_general,
            disk_guard_status,
            disk_guard_clean,
            disk_guard_override,
            remote_access_status,
            remote_access_set,
            tailscale_state,
            tailscale_open,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Pons app");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_clicks_name_the_app_and_person_without_relabeling_agents() {
        use pons_api::chat::decisions::DecisionAnswer;
        use pons_api::via::{ClientKind, Via};
        for given in [None, Some("agent:main-chat".to_owned())] {
            let expected = given.clone().unwrap_or_else(whoami);
            for request in [
                Request::ChatDecisionAnswer {
                    answer: DecisionAnswer {
                        id: 1,
                        by: given.clone(),
                        ..Default::default()
                    },
                },
                Request::ChatDecisionDismiss {
                    id: 1,
                    by: given.clone(),
                    via: None,
                },
            ] {
                let (by, via) = match from_this_app(request) {
                    Request::ChatDecisionAnswer { answer } => (answer.by, answer.via),
                    Request::ChatDecisionDismiss { by, via, .. } => (by, via),
                    _ => unreachable!(),
                };
                assert_eq!(by.as_deref(), Some(expected.as_str()));
                assert_eq!(via, Some(Via::said(ClientKind::Desktop)));
            }
        }
    }

    #[test]
    fn add_for_me_runs_only_known_commands() {
        assert_eq!(
            mcp_register_command("claude").unwrap().join(" "),
            "claude mcp add --scope user pons -- pons mcp"
        );
        assert_eq!(
            mcp_register_command("codex").unwrap().join(" "),
            "codex mcp add pons -- pons mcp"
        );
        assert!(mcp_register_command("sh -c rm").is_none());
    }

    /// One version everywhere: the Cargo workspace (so `pons --version`,
    /// `ponsd --version` and ponsd's ping), the app (tauri.conf.json) and
    /// the frontend's package.json. The release workflow checks it too.
    #[test]
    fn one_version_everywhere() {
        let cargo = env!("CARGO_PKG_VERSION");
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let read = |rel: &str| -> Value {
            let path = dir.join(rel);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        for rel in ["tauri.conf.json", "../package.json"] {
            assert_eq!(
                read(rel)["version"].as_str(),
                Some(cargo),
                "{rel} must have the Cargo workspace version {cargo} (Cargo.toml [workspace.package])"
            );
        }
        assert_eq!(pons_api::ping_info()["version"].as_str(), Some(cargo));
    }
}
