//! `pons remote token create|list|revoke`, `pons remote status` and
//! `pons daemon serve-remote`: set up remote access to `ponsd` (see
//! `pons_core::remote` and "Remote access" in docs/SPEC.md).
//!
//! These run on the host only: token management is never exposed over the
//! remote transport itself.

use std::path::{Path, PathBuf};

use pons_api::{Client, Request, socket_path};
use pons_core::remote::{self, CfAccess, CreatedToken, RemoteConfig, Scope, TokenRecord};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct RemoteStatus {
    /// `listen` from the config: where ponsd serves HTTP after a restart.
    pub listen: Option<String>,
    pub cf_access: Option<CfAccess>,
    /// Where the running daemon actually serves HTTP (None: off, or not running).
    pub serving: Option<String>,
    pub daemon_running: bool,
    pub tokens: Vec<TokenRecord>,
    pub config_path: PathBuf,
    pub tokens_path: PathBuf,
}

pub async fn status() -> Result<RemoteStatus, String> {
    let config = remote::read_config().map_err(|e| e.to_string())?;
    let tokens = remote::list_tokens().map_err(|e| e.to_string())?;
    let ping = match Client::connect(&socket_path()).await {
        Ok(mut client) => client.call(Path::new("/"), Request::Ping).await.ok(),
        Err(_) => None,
    };
    Ok(RemoteStatus {
        listen: config.listen,
        cf_access: config.cf_access,
        serving: ping
            .as_ref()
            .and_then(|p| p["http"].as_str().map(str::to_owned)),
        daemon_running: ping.is_some(),
        tokens,
        config_path: remote::config_path(),
        tokens_path: remote::tokens_path(),
    })
}

pub fn render_status(s: &RemoteStatus) -> String {
    let mut out = match (&s.serving, s.daemon_running) {
        (Some(addr), _) => format!("ponsd serves remote clients on http://{addr}"),
        (None, true) => "ponsd is running without the HTTP listener".to_owned(),
        (None, false) => "ponsd is not running".to_owned(),
    };
    match &s.listen {
        Some(listen) => out.push_str(&format!("\n  config:  listen = {listen}")),
        None => out.push_str(
            "\n  config:  remote access off (pons daemon serve-remote --listen 127.0.0.1:7878)",
        ),
    }
    if let Some(cf) = &s.cf_access {
        out.push_str(&format!(
            "\n  Cloudflare Access: team {} (aud {})",
            cf.team_domain, cf.aud
        ));
    }
    out.push_str(&format!("\n  tokens:  {}", s.tokens.len()));
    for t in &s.tokens {
        out.push_str(&format!("\n    {}  {:<5}  {}", t.id, t.scope, t.name));
    }
    out
}

pub fn token_create(name: &str, scope: Scope) -> Result<CreatedToken, String> {
    remote::create_token(name, scope).map_err(|e| e.to_string())
}

pub fn render_created(t: &CreatedToken) -> String {
    format!(
        "Created {} token {} for {:?}. Copy it now; it isn't shown again:\n\n  {}\n\nSend it as `Authorization: Bearer <token>`.",
        t.record.scope, t.record.id, t.record.name, t.token
    )
}

pub fn token_list() -> Result<Vec<TokenRecord>, String> {
    remote::list_tokens().map_err(|e| e.to_string())
}

pub fn render_tokens(tokens: &[TokenRecord]) -> String {
    if tokens.is_empty() {
        return "No remote tokens (create one with `pons remote token create --name phone`)"
            .to_owned();
    }
    tokens
        .iter()
        .map(|t| format!("{}  {:<5}  {}", t.id, t.scope, t.name))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn token_revoke(id: &str) -> Result<TokenRecord, String> {
    remote::revoke_token(id).map_err(|e| e.to_string())
}

/// What `pons daemon serve-remote` changed.
#[derive(Debug, Serialize)]
pub struct ServeRemote {
    pub config: RemoteConfig,
    pub config_path: PathBuf,
    /// Whether the background service was restarted to apply it.
    pub restarted: bool,
    pub message: String,
}

/// Turn the HTTP listener on (`listen`) or off, and set or clear Cloudflare
/// Access, in `~/.pons/remote.toml`. Restarts the background service if it's
/// installed; a ponsd started by hand needs a restart.
pub fn serve_remote(
    listen: Option<String>,
    off: bool,
    cf_access: Option<CfAccess>,
    no_cf_access: bool,
) -> Result<ServeRemote, String> {
    let mut config = remote::read_config().map_err(|e| e.to_string())?;
    if off {
        config.listen = None;
    } else if let Some(listen) = listen {
        listen
            .parse::<std::net::SocketAddr>()
            .map_err(|e| format!("--listen {listen:?}: {e} (expected e.g. 127.0.0.1:7878)"))?;
        config.listen = Some(listen);
    } else if config.listen.is_none() && cf_access.is_none() && !no_cf_access {
        config.listen = Some("127.0.0.1:7878".to_owned());
    }
    if no_cf_access {
        config.cf_access = None;
    } else if cf_access.is_some() {
        config.cf_access = cf_access;
    }
    remote::write_config(&config).map_err(|e| e.to_string())?;
    let restarted = crate::service::is_installed() && crate::service::install().is_ok();
    let state = match &config.listen {
        Some(l) => format!("ponsd will serve remote clients on http://{l}"),
        None => "remote access is off".to_owned(),
    };
    let message = if restarted {
        format!("{state} (restarted the background service)")
    } else {
        format!("{state} once ponsd restarts")
    };
    Ok(ServeRemote {
        config,
        config_path: remote::config_path(),
        restarted,
        message,
    })
}
