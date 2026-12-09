//! Paired devices (#146): every device token on this host, as Settings ›
//! Paired devices, the phone, `pons remote token list|rename|scope|revoke`
//! and their MCP tools show them. A row joins the token file, the last-seen
//! file ponsd keeps (`pons_core::remote::read_seen`) and the push
//! registrations (`pons_core::push`). No secret is ever in a row: the token
//! itself is never stored, and its hash is only included for the host's own
//! CLI and MCP (`with_hash`), never over HTTP.

use pons_core::remote::{self, LastSeen, Scope, TokenRecord};
use serde::Serialize;

/// What a device is, for the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    /// The Pons phone app: paired from "Pair a phone", has push
    /// registrations, or is named like a phone.
    Phone,
    /// A machine from Devices (#134): a host that runs checks here
    /// (purpose `device-runner`), details in Shared assets › Machines, or
    /// another of the owner's machines that connected by itself (purpose
    /// `peer`, L117).
    Machine,
    /// Anything else: a laptop's `pons` client, a cloud host, a script.
    Other,
}

/// One row of the Paired devices list.
#[derive(Clone, Debug, Serialize)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub scope: Scope,
    /// Unix seconds.
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Unix seconds of the last authenticated request, to within a minute.
    pub last_seen_at: Option<i64>,
    /// Where that request came from, when known.
    pub last_seen_addr: Option<String>,
    /// How many phones this token registered for push notifications.
    pub pushes: usize,
    /// Their platforms (`ios`, `android`), as the phones said.
    pub push_platforms: Vec<String>,
    /// The token's SHA-256 (not the token). Only in the host's own
    /// listings, for `pons remote token list --json` compatibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Whether this row is the device asking (over HTTP).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub this_device: bool,
}

/// Classify a token. A device-runner token is a machine; "Pair a phone" and
/// push registrations mean a phone; older phone tokens (made before the
/// purpose existed) are recognised by name.
pub fn kind_of(token: &TokenRecord, pushes: usize) -> DeviceKind {
    if token.is_device_runner() || token.is_peer() {
        return DeviceKind::Machine;
    }
    if token.purpose.as_deref() == Some(remote::PURPOSE_PHONE) || pushes > 0 {
        return DeviceKind::Phone;
    }
    let name = token.name.to_ascii_lowercase();
    if ["phone", "iphone", "android", "ipad", "pixel"]
        .iter()
        .any(|w| name.contains(w))
    {
        return DeviceKind::Phone;
    }
    DeviceKind::Other
}

fn row(
    token: &TokenRecord,
    seen: Option<&LastSeen>,
    pushes: &[pons_core::push::PushDevice],
    with_hash: bool,
    caller: Option<&str>,
) -> PairedDevice {
    let mine: Vec<&pons_core::push::PushDevice> =
        pushes.iter().filter(|p| p.token_id == token.id).collect();
    let mut push_platforms: Vec<String> = mine.iter().filter_map(|p| p.platform.clone()).collect();
    push_platforms.sort();
    push_platforms.dedup();
    PairedDevice {
        id: token.id.clone(),
        name: token.name.clone(),
        kind: kind_of(token, mine.len()),
        scope: token.scope,
        created_at: token.created_at,
        purpose: token.purpose.clone(),
        last_seen_at: seen.map(|s| s.at),
        last_seen_addr: seen.and_then(|s| s.addr.clone()),
        pushes: mine.len(),
        push_platforms,
        hash: with_hash.then(|| token.hash.clone()),
        this_device: caller == Some(token.id.as_str()),
    }
}

/// Every paired device, oldest first. `caller` marks the asking device's
/// row; `with_hash` adds token hashes (host-only callers).
pub fn list(with_hash: bool, caller: Option<&str>) -> Result<Vec<PairedDevice>, String> {
    let tokens = remote::list_tokens().map_err(|e| e.to_string())?;
    // A missing or unreadable seen/push file only blanks those columns.
    let seen = remote::read_seen().unwrap_or_default();
    let pushes = pons_core::push::list_devices().unwrap_or_default();
    Ok(tokens
        .iter()
        .map(|t| row(t, seen.get(&t.id), &pushes, with_hash, caller))
        .collect())
}

/// One device by id (or unique name).
pub fn get(id_or_name: &str, with_hash: bool) -> Result<PairedDevice, String> {
    let token = remote::find_token_by_id(id_or_name).map_err(|e| e.to_string())?;
    list(with_hash, None)?
        .into_iter()
        .find(|d| d.id == token.id)
        .ok_or_else(|| format!("no token with id or name {id_or_name:?}"))
}

/// Rename a device. Its permissions entries and push registrations follow
/// (see `pons_core::remote::rename_token`).
pub fn rename(id_or_name: &str, new_name: &str, with_hash: bool) -> Result<PairedDevice, String> {
    let record = remote::rename_token(id_or_name, new_name).map_err(|e| e.to_string())?;
    pons_core::push::rename_token(&record.id, &record.name).map_err(|e| e.to_string())?;
    get(&record.id, with_hash)
}

/// Change a device's access (its token's scope).
pub fn set_scope(id_or_name: &str, scope: Scope, with_hash: bool) -> Result<PairedDevice, String> {
    let record = remote::set_token_scope(id_or_name, scope).map_err(|e| e.to_string())?;
    get(&record.id, with_hash)
}

/// What removing a device did.
#[derive(Clone, Debug, Serialize)]
pub struct Removed {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    /// Push registrations forgotten with it.
    pub pushes_removed: usize,
}

/// Remove a device: forget its push registrations, then revoke its token
/// (effective on its next request). One of the owner's machines (L117) stays
/// out until they allow it again.
pub fn remove(id_or_name: &str) -> Result<Removed, String> {
    let device = get(id_or_name, false)?;
    let pushes_removed =
        pons_core::push::unregister_token(&device.id).map_err(|e| e.to_string())?;
    remote::revoke_token(&device.id).map_err(|e| e.to_string())?;
    Ok(Removed {
        id: device.id,
        name: device.name,
        kind: device.kind,
        pushes_removed,
    })
}

/// "3 minutes ago"-style text for CLI lists.
pub fn ago(at: i64, now: i64) -> String {
    let secs = (now - at).max(0);
    match secs {
        0..=89 => "just now".to_owned(),
        90..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(name: &str, purpose: Option<&str>) -> TokenRecord {
        TokenRecord {
            id: "ab12cd34".into(),
            name: name.into(),
            scope: Scope::Admin,
            hash: "h".into(),
            created_at: 1,
            purpose: purpose.map(str::to_owned),
            node: None,
        }
    }

    #[test]
    fn kinds() {
        assert_eq!(
            kind_of(&token("mini", Some("device-runner")), 0),
            DeviceKind::Machine
        );
        assert_eq!(
            kind_of(&token("phone", Some("peer")), 0),
            DeviceKind::Machine
        );
        assert_eq!(kind_of(&token("x", Some("phone")), 0), DeviceKind::Phone);
        assert_eq!(kind_of(&token("x", None), 1), DeviceKind::Phone);
        assert_eq!(kind_of(&token("arons-iPhone", None), 0), DeviceKind::Phone);
        assert_eq!(kind_of(&token("laptop", None), 0), DeviceKind::Other);
    }

    #[test]
    fn rows_never_carry_hashes_unless_asked() {
        let t = token("phone", None);
        let r = row(&t, None, &[], false, Some("ab12cd34"));
        let json = serde_json::to_value(&r).unwrap();
        assert!(json.get("hash").is_none());
        assert_eq!(json["this_device"], true);
        assert_eq!(row(&t, None, &[], true, None).hash.as_deref(), Some("h"));
    }

    #[test]
    fn ago_text() {
        assert_eq!(ago(100, 110), "just now");
        assert_eq!(ago(0, 600), "10 min ago");
        assert_eq!(ago(0, 7200), "2 h ago");
        assert_eq!(ago(0, 3 * 86_400), "3 days ago");
    }
}
