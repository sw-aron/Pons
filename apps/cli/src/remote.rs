//! `pons remote token create|list|revoke|rename|scope`, `pons remote user
//! list|set|rm`, `pons remote can`, `pons remote status` and `pons daemon
//! serve-remote`: set up remote access to `ponsd` (see `pons_core::remote`,
//! `pons_core::permissions` and "Remote access" in docs/SPEC.md).
//!
//! Status and `serve-remote` live in `pons_api::remote_access`, shared with
//! the app's Remote access card.
//!
//! These run on the host only: token and permission management is never
//! exposed over the remote transport itself.

use std::path::{Path, PathBuf};

use pons_api::paired_devices::{self, DeviceKind, PairedDevice};
pub use pons_api::remote_access::{ServeRemoteOptions, render_status, serve_remote, status};
use pons_core::permissions::{self, Action, Decision, Principal, Role};
use pons_core::remote::{self, CreatedToken, Scope, TokenRecord};
use serde::Serialize;

pub fn token_create(name: &str, scope: Scope) -> Result<CreatedToken, String> {
    remote::create_token(name, scope).map_err(|e| e.to_string())
}

pub fn render_created(t: &CreatedToken) -> String {
    format!(
        "Created {} token {} for {:?}. Copy it now; it isn't shown again:\n\n  {}\n\nSend it as `Authorization: Bearer <token>`.",
        t.record.scope, t.record.id, t.record.name, t.token
    )
}

/// Every token as a paired device (#146): the token record's fields (with
/// its hash, as before; never the secret) plus kind, last seen and pushes.
pub fn token_list() -> Result<Vec<PairedDevice>, String> {
    paired_devices::list(true, None)
}

pub fn render_tokens(tokens: &[PairedDevice]) -> String {
    if tokens.is_empty() {
        return "No remote tokens (create one with `pons remote token create --name phone`)"
            .to_owned();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    tokens
        .iter()
        .map(|t| {
            let kind = match t.kind {
                DeviceKind::Phone => "phone",
                DeviceKind::Machine => "machine",
                DeviceKind::Other => "other",
            };
            let seen = match (t.last_seen_at, &t.last_seen_addr) {
                (Some(at), Some(addr)) => {
                    format!("  seen {} from {addr}", paired_devices::ago(at, now))
                }
                (Some(at), None) => format!("  seen {}", paired_devices::ago(at, now)),
                _ => "  never seen".to_owned(),
            };
            let pushes = if t.pushes > 0 { "  pushes" } else { "" };
            format!(
                "{}  {:<5}  {:<7}  {}{seen}{pushes}",
                t.id, t.scope, kind, t.name
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn token_rename(id: &str, name: &str) -> Result<PairedDevice, String> {
    paired_devices::rename(id, name, true)
}

pub fn token_scope(id: &str, scope: Scope) -> Result<PairedDevice, String> {
    paired_devices::set_scope(id, scope, true)
}

/// Phones registered for pushes (Expo tokens masked).
pub fn push_list() -> Result<Vec<pons_core::push::PushDeviceView>, String> {
    let devices = pons_core::push::list_devices().map_err(|e| e.to_string())?;
    Ok(devices.iter().map(Into::into).collect())
}

pub fn render_push_devices(devices: &[pons_core::push::PushDeviceView]) -> String {
    if devices.is_empty() {
        return "No phones get pushes (turn them on in the Pons phone app)".to_owned();
    }
    devices
        .iter()
        .map(|d| {
            format!(
                "{}  {:<7}  token {} ({})  {}",
                d.id,
                d.platform.as_deref().unwrap_or("-"),
                d.token_id,
                d.token_name,
                d.expo_token
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Stop pushes to a phone, by id. Errors when there's no such phone.
pub fn push_remove(id: &str) -> Result<serde_json::Value, String> {
    let removed = pons_core::push::unregister(id, None).map_err(|e| e.to_string())?;
    if removed == 0 {
        return Err(format!(
            "no phone with id {id:?} (see `pons remote push list`)"
        ));
    }
    Ok(serde_json::json!({ "id": id, "removed": removed }))
}

/// Revoke a token and forget its phones' push registrations.
pub fn token_revoke(id: &str) -> Result<TokenRecord, String> {
    let revoked = remote::revoke_token(id).map_err(|e| e.to_string())?;
    pons_core::push::unregister_token(&revoked.id).map_err(|e| e.to_string())?;
    Ok(revoked)
}

/// `pons remote user list`: who has which role, from permissions.toml.
#[derive(Debug, Serialize)]
pub struct UserList {
    /// Global roles, by principal (`*` is everyone without an entry).
    pub users: std::collections::BTreeMap<Principal, Role>,
    /// Per-repo overrides, by repo root.
    pub repos: std::collections::BTreeMap<String, std::collections::BTreeMap<Principal, Role>>,
    /// Device tokens with no entry of their own (they get `*`, else owner
    /// capped by their scope).
    pub tokens_without_entry: Vec<String>,
    pub permissions_path: PathBuf,
}

pub fn user_list() -> Result<UserList, String> {
    let p = permissions::read_permissions().map_err(|e| e.to_string())?;
    let mut tokens_without_entry: Vec<String> = remote::list_tokens()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|t| t.name)
        .filter(|name| !p.users.contains_key(&Principal::Token(name.clone())))
        .collect();
    tokens_without_entry.sort();
    tokens_without_entry.dedup();
    Ok(UserList {
        users: p.users,
        repos: p.repo,
        tokens_without_entry,
        permissions_path: permissions::permissions_path(),
    })
}

pub fn render_users(l: &UserList) -> String {
    let mut out = "local  owner  (the OS user on this host; always owner)".to_owned();
    for (who, role) in &l.users {
        out.push_str(&format!("\n{who}  {role}"));
    }
    if !l.users.contains_key(&Principal::Everyone) {
        out.push_str(
            "\n*  (unset: principals without an entry are limited only by their token scope)",
        );
    }
    for (repo, entries) in &l.repos {
        out.push_str(&format!("\n[{repo}]"));
        for (who, role) in entries {
            out.push_str(&format!("\n  {who}  {role}"));
        }
    }
    if !l.tokens_without_entry.is_empty() {
        out.push_str(&format!(
            "\ntokens without an entry: {}",
            l.tokens_without_entry.join(", ")
        ));
    }
    out
}

/// A repo given on the command line, as its root (so lanes resolve too).
fn repo_root(repo: Option<&Path>) -> Result<Option<PathBuf>, String> {
    repo.map(|r| {
        let root = pons_engine::find_root(r).map_err(|e| format!("{}: {e}", r.display()))?;
        Ok(pons_platform::paths::canonicalize(&root).unwrap_or(root))
    })
    .transpose()
}

fn principal(s: &str) -> Result<Principal, String> {
    s.parse().map_err(|e: pons_core::ParseError| e.0)
}

#[derive(Debug, Serialize)]
pub struct UserChange {
    pub principal: Principal,
    /// None: the entry was removed.
    pub role: Option<Role>,
    pub repo: Option<PathBuf>,
    pub message: String,
}

pub fn user_set(who: &str, role: Role, repo: Option<&Path>) -> Result<UserChange, String> {
    let principal = principal(who)?;
    let repo = repo_root(repo)?;
    permissions::set_role(&principal, role, repo.as_deref()).map_err(|e| e.to_string())?;
    let where_ = repo
        .as_ref()
        .map(|r| format!(" in {}", r.display()))
        .unwrap_or_default();
    Ok(UserChange {
        message: format!("{principal} is {role}{where_}"),
        principal,
        role: Some(role),
        repo,
    })
}

pub fn user_remove(who: &str, repo: Option<&Path>) -> Result<UserChange, String> {
    let principal = principal(who)?;
    let repo = repo_root(repo)?;
    permissions::remove_role(&principal, repo.as_deref()).map_err(|e| e.to_string())?;
    let where_ = repo
        .as_ref()
        .map(|r| format!(" in {}", r.display()))
        .unwrap_or_default();
    Ok(UserChange {
        message: format!("Removed {principal}'s entry{where_}"),
        principal,
        role: None,
        repo,
    })
}

/// `pons remote can`: whether a principal may do an action. For a token
/// principal without `--scope`, the token's own scope (the highest, if
/// several tokens share the name) is the cap.
pub fn can(
    who: &str,
    action: Action,
    repo: Option<&Path>,
    scope: Option<Scope>,
) -> Result<Decision, String> {
    let principal = principal(who)?;
    let repo = repo_root(repo)?;
    let scope = match (&principal, scope) {
        (_, Some(scope)) => Some(scope),
        (Principal::Token(name), None) => remote::list_tokens()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|t| &t.name == name)
            .map(|t| t.scope)
            .max(),
        _ => None,
    };
    let p = permissions::read_permissions().map_err(|e| e.to_string())?;
    Ok(p.decide(&principal, scope, repo.as_deref(), action))
}

pub fn render_decision(d: &Decision) -> String {
    let verdict = if d.allowed { "yes" } else { "no" };
    let scope = d.scope.map(|s| format!(", {s} token")).unwrap_or_default();
    format!(
        "{verdict}: {} needs {}; {} is {} (role {} from {}{scope})",
        d.action, d.needed, d.principal, d.effective, d.role, d.role_from
    )
}
