//! Remote access to `ponsd`: device tokens and the remote config.
//!
//! - `~/.pons/remote.toml` (or `$PONS_HOME/remote.toml`): whether `ponsd`
//!   serves HTTP, where, and optional Cloudflare Access settings.
//! - `~/.pons/remote-tokens.toml` (mode 0600, or an owner-only access list on
//!   Windows): device tokens. Only a SHA-256
//!   hash of each token is stored; the token itself is shown once, when it's
//!   created.
//!
//! The daemon re-reads the token file on every request, so `pons remote
//! token revoke` takes effect immediately without a restart.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ParseError;
use crate::registry::pons_home;

/// Prefix of every device token, so they're recognisable in logs and by
/// secret scanners.
pub const TOKEN_PREFIX: &str = "pons_";

/// What a token may do. Ordered: each scope includes the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Requests that don't change anything.
    Read,
    /// Everything except admin-only requests.
    Write,
    /// Also approvals of protected paths and authority changes.
    Admin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
            Scope::Admin => "admin",
        }
    }

    /// Whether a token with this scope may make a request needing `needed`.
    pub fn allows(self, needed: Scope) -> bool {
        self >= needed
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Scope {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "read" => Ok(Scope::Read),
            "write" => Ok(Scope::Write),
            "admin" => Ok(Scope::Admin),
            other => Err(ParseError(format!(
                "unknown scope {other:?} (expected read, write or admin)"
            ))),
        }
    }
}

/// A stored device token (no secret: only its hash).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    /// Short public id, used to revoke.
    pub id: String,
    /// Device name, e.g. "phone". Recorded as `human:<name>` on approvals.
    pub name: String,
    pub scope: Scope,
    /// Hex SHA-256 of the full token.
    pub hash: String,
    /// Unix seconds.
    pub created_at: i64,
    /// What the token is for when it isn't a general remote-access token.
    /// [`PURPOSE_DEVICE_RUNNER`]: a host that paired this machine as a
    /// device (#134); accepted only on the `/v1/device/*` endpoints.
    /// [`PURPOSE_PHONE`]: made by the app's "Pair a phone" (#146), so the
    /// Paired devices list can say it's a phone.
    /// [`PURPOSE_PEER`]: another of the owner's machines, let in because
    /// Tailscale says it's theirs (L117); only good together with `node`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// A peer token's machine, by Tailscale stable node ID. The token works
    /// only from there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

/// The purpose of the token a paired host uses to run checks on this
/// machine (see `crate::devices`).
pub const PURPOSE_DEVICE_RUNNER: &str = "device-runner";

/// The purpose of a token made by "Pair a phone" (#146). It changes
/// nothing about what the token may do; it only labels the device.
pub const PURPOSE_PHONE: &str = "phone";

/// The purpose of the token another of the owner's machines gets by itself
/// (L117, see `crate::peers`).
pub const PURPOSE_PEER: &str = "peer";

impl TokenRecord {
    /// Whether this is another of the owner's machines (L117).
    pub fn is_peer(&self) -> bool {
        self.purpose.as_deref() == Some(PURPOSE_PEER)
    }

    /// Whether this token only lets a paired host run work here.
    pub fn is_device_runner(&self) -> bool {
        self.purpose.as_deref() == Some(PURPOSE_DEVICE_RUNNER)
    }
}

/// A newly created token: the record plus the secret, shown once.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreatedToken {
    #[serde(flatten)]
    pub record: TokenRecord,
    pub token: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TokenFile {
    #[serde(default, rename = "token")]
    tokens: Vec<TokenRecord>,
}

/// Cloudflare Access settings. When present, every remote request must also
/// carry a `Cf-Access-Jwt-Assertion` for this application.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfAccess {
    /// e.g. `myteam.cloudflareaccess.com`.
    pub team_domain: String,
    /// The Access application's audience (AUD) tag.
    pub aud: String,
    /// Where to fetch the signing keys (JWKS). Default:
    /// `https://<team_domain>/cdn-cgi/access/certs`. Meant for tests: ponsd
    /// accepts only `https://` URLs or `http://` on a loopback address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certs_url: Option<String>,
}

impl CfAccess {
    pub fn new(team_domain: impl Into<String>, aud: impl Into<String>) -> Self {
        CfAccess {
            team_domain: team_domain.into(),
            aud: aud.into(),
            certs_url: None,
        }
    }

    /// `https://<team>`: the issuer Access puts in its JWTs.
    pub fn issuer(&self) -> String {
        format!(
            "https://{}",
            self.team_domain
                .trim_start_matches("https://")
                .trim_end_matches('/')
        )
    }

    /// The JWKS URL: `certs_url`, else the team's `/cdn-cgi/access/certs`.
    pub fn certs_url(&self) -> String {
        self.certs_url
            .clone()
            .unwrap_or_else(|| format!("{}/cdn-cgi/access/certs", self.issuer()))
    }
}

/// `~/.pons/remote.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConfig {
    /// Address `ponsd` serves HTTP on, e.g. `127.0.0.1:7878`. None: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// Serve on this machine's Tailscale address instead of `listen`,
    /// waiting for Tailscale to come up, and accept only tailnet peers (and
    /// loopback). See `crate::tailscale`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tailscale: bool,
    /// The owner turned remote access off. Without this file they never
    /// chose, and ponsd turns it on when Tailscale is running (L117).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Port for Tailscale mode (default 7878).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf_access: Option<CfAccess>,
    /// Where remote callers' `repo_clone` op puts new clones (the cloud
    /// tier, #15). Default: `$PONS_REPOS_DIR`, else `~/repos`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repos_dir: Option<String>,
}

impl RemoteConfig {
    /// Where remote callers' clones go.
    pub fn repos_dir(&self) -> PathBuf {
        if let Some(dir) = &self.repos_dir {
            return PathBuf::from(dir);
        }
        if let Some(dir) = std::env::var_os("PONS_REPOS_DIR") {
            return PathBuf::from(dir);
        }
        let home = pons_platform::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        home.join("repos")
    }
}

impl RemoteConfig {
    /// Whether ponsd serves remote clients at all.
    pub fn enabled(&self) -> bool {
        self.tailscale || self.listen.is_some()
    }

    /// The port Tailscale mode serves on.
    pub fn tailscale_port(&self) -> u16 {
        self.port.unwrap_or(crate::tailscale::DEFAULT_PORT)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("invalid {path}: {message}")]
    Parse { path: String, message: String },
    #[error("{0}")]
    Invalid(String),
}

fn io(context: String) -> impl FnOnce(std::io::Error) -> RemoteError {
    move |source| RemoteError::Io { context, source }
}

pub fn tokens_path() -> PathBuf {
    pons_home().join("remote-tokens.toml")
}

pub fn config_path() -> PathBuf {
    pons_home().join("remote.toml")
}

pub(crate) fn read_toml<T: Default + serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<T, RemoteError> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| RemoteError::Parse {
            path: path.display().to_string(),
            message: e.to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(io(format!("reading {}", path.display()))(e)),
    }
}

/// Write then rename, with the file private to this user from the start.
pub(crate) fn write_private(path: &Path, text: &str) -> Result<(), RemoteError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(format!("creating {}", dir.display())))?;
    }
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    {
        use std::io::Write;
        let mut file = pons_platform::private::create(&tmp)
            .map_err(io(format!("writing {}", tmp.display())))?;
        file.write_all(text.as_bytes())
            .map_err(io(format!("writing {}", tmp.display())))?;
    }
    std::fs::rename(&tmp, path).map_err(io(format!("writing {}", path.display())))
}

pub fn read_config() -> Result<RemoteConfig, RemoteError> {
    read_toml(&config_path())
}

/// Whether the owner has ever set up remote access, Off included. Any
/// remote.toml counts: turning it off has always written one.
pub fn is_configured() -> bool {
    // Unreadable counts too: better not to guess.
    !matches!(config_path().symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Turn remote access on in Tailscale mode if the owner never chose. Says
/// whether it did.
pub fn configure_tailscale_by_default() -> Result<bool, RemoteError> {
    if is_configured() {
        return Ok(false);
    }
    let path = config_path();
    let tmp = path.with_extension(format!("toml.default.{}", std::process::id()));
    let text = "# Turned on by Pons because Tailscale is running and this wasn't set up yet.\n\
        # To turn it off: pons daemon serve-remote --off\n\
        tailscale = true\n";
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(format!("creating {}", dir.display())))?;
    }
    pons_platform::private::write(&tmp, text).map_err(io(format!("writing {}", tmp.display())))?;
    // A link, not a rename: it fails if the owner chose in the meantime.
    let linked = std::fs::hard_link(&tmp, &path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(io(format!("writing {}", path.display()))(e)),
    }
}

pub fn write_config(config: &RemoteConfig) -> Result<(), RemoteError> {
    let text = toml::to_string(config).expect("remote config serializes");
    write_private(&config_path(), &text)
}

/// Every stored token, oldest first.
pub fn list_tokens() -> Result<Vec<TokenRecord>, RemoteError> {
    Ok(read_toml::<TokenFile>(&tokens_path())?.tokens)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Hold a file in Pons's home locked, across processes, until it's dropped.
pub(crate) fn lock_file(name: &str) -> Result<std::fs::File, RemoteError> {
    let path = pons_home().join(name);
    let failed = |e| io(format!("locking {}", path.display()))(e);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    // Always empty, so it needn't be private.
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(failed)?;
    file.lock().map_err(failed)?;
    Ok(file)
}

/// Held around every change to the token file. Machines are let in by
/// themselves (L117), so ponsd may write it while the owner revokes a token;
/// without this the revoked one could come back.
fn lock_tokens() -> Result<std::fs::File, RemoteError> {
    lock_file("remote-tokens.lock")
}

fn write_tokens(tokens: Vec<TokenRecord>) -> Result<(), RemoteError> {
    let text = toml::to_string(&TokenFile { tokens }).expect("token file serializes");
    write_private(&tokens_path(), &text)
}

/// Device names become `human:<name>` actors, so keep them simple.
pub(crate) fn validate_name(name: &str) -> Result<(), RemoteError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(RemoteError::Invalid(format!(
            "token name {name:?} must be 1-64 letters, digits, '-', '_' or '.'"
        )))
    }
}

pub(crate) fn random_bytes(n: usize) -> Result<Vec<u8>, RemoteError> {
    let mut buf = vec![0u8; n];
    pons_platform::random(&mut buf).map_err(io("making a random value".to_owned()))?;
    Ok(buf)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hex SHA-256 of a token.
pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// Compare without stopping at the first difference.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Create a token and store its hash. The returned secret isn't kept anywhere.
pub fn create_token(name: &str, scope: Scope) -> Result<CreatedToken, RemoteError> {
    create_token_with(name, scope, None)
}

/// [`create_token`] with a purpose (see [`TokenRecord::purpose`]).
pub fn create_token_with(
    name: &str,
    scope: Scope,
    purpose: Option<&str>,
) -> Result<CreatedToken, RemoteError> {
    validate_name(name)?;
    let _lock = lock_tokens()?;
    let mut tokens = list_tokens()?;
    let id = loop {
        let id = hex(&random_bytes(4)?);
        if !tokens.iter().any(|t| t.id == id) {
            break id;
        }
    };
    let token = format!("{TOKEN_PREFIX}{}", hex(&random_bytes(32)?));
    let record = TokenRecord {
        id,
        name: name.to_owned(),
        scope,
        hash: hash_token(&token),
        created_at: now(),
        purpose: purpose.map(str::to_owned),
        node: None,
    };
    tokens.push(record.clone());
    write_tokens(tokens)?;
    Ok(CreatedToken { record, token })
}

/// Store an existing token's hash (one made elsewhere, e.g. a deploy secret
/// for a cloud host), replacing any token with the same name. The token must
/// look like one Pons makes: `pons_` and 64 hex digits.
pub fn import_token(name: &str, scope: Scope, token: &str) -> Result<TokenRecord, RemoteError> {
    validate_name(name)?;
    let token = token.trim();
    let well_formed = token
        .strip_prefix(TOKEN_PREFIX)
        .is_some_and(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()));
    if !well_formed {
        return Err(RemoteError::Invalid(format!(
            "a token is {TOKEN_PREFIX} followed by 64 hex digits (make one with: echo {TOKEN_PREFIX}$(openssl rand -hex 32))"
        )));
    }
    let _lock = lock_tokens()?;
    let mut tokens = list_tokens()?;
    tokens.retain(|t| t.name != name);
    let id = loop {
        let id = hex(&random_bytes(4)?);
        if !tokens.iter().any(|t| t.id == id) {
            break id;
        }
    };
    let record = TokenRecord {
        id,
        name: name.to_owned(),
        scope,
        hash: hash_token(token),
        created_at: now(),
        purpose: None,
        node: None,
    };
    tokens.push(record.clone());
    write_tokens(tokens)?;
    Ok(record)
}

/// The token of one of the owner's machines (L117), made new: the caller
/// gets a fresh secret and any earlier one stops working. A machine let in
/// before keeps its id, name and scope, which the owner may have changed.
pub fn create_peer_token(node: &str, name: &str) -> Result<CreatedToken, RemoteError> {
    if !crate::tailscale::valid_node_id(node) {
        return Err(RemoteError::Invalid(format!("{node:?} isn't a machine ID")));
    }
    let _lock = lock_tokens()?;
    let mut tokens = list_tokens()?;
    let token = format!("{TOKEN_PREFIX}{}", hex(&random_bytes(32)?));
    if let Some(known) = tokens
        .iter_mut()
        .find(|t| t.is_peer() && t.node.as_deref() == Some(node))
    {
        known.hash = hash_token(&token);
        let record = known.clone();
        write_tokens(tokens)?;
        return Ok(CreatedToken { record, token });
    }
    let base: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(56)
        .collect();
    let base = if base.is_empty() {
        "machine".to_owned()
    } else {
        base
    };
    // The name is the machine's principal, so it must be its own.
    let name = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|n| !tokens.iter().any(|t| t.name == *n))
        .expect("an unused name");
    validate_name(&name)?;
    let id = loop {
        let id = hex(&random_bytes(4)?);
        if !tokens.iter().any(|t| t.id == id) {
            break id;
        }
    };
    let record = TokenRecord {
        id,
        name,
        scope: Scope::Admin,
        hash: hash_token(&token),
        created_at: now(),
        purpose: Some(PURPOSE_PEER.to_owned()),
        node: Some(node.to_owned()),
    };
    tokens.push(record.clone());
    write_tokens(tokens)?;
    Ok(CreatedToken { record, token })
}

/// The index of the token with this id, or the only one with this name.
fn token_index(tokens: &[TokenRecord], id_or_name: &str) -> Result<usize, RemoteError> {
    if let Some(i) = tokens.iter().position(|t| t.id == id_or_name) {
        return Ok(i);
    }
    let named: Vec<usize> = tokens
        .iter()
        .enumerate()
        .filter(|(_, t)| t.name == id_or_name)
        .map(|(i, _)| i)
        .collect();
    match named.as_slice() {
        [i] => Ok(*i),
        [] => Err(RemoteError::Invalid(format!(
            "no token with id or name {id_or_name:?}"
        ))),
        _ => Err(RemoteError::Invalid(format!(
            "several tokens are named {id_or_name:?}; use the id"
        ))),
    }
}

/// The token with this id (or unique name).
pub fn find_token_by_id(id_or_name: &str) -> Result<TokenRecord, RemoteError> {
    let tokens = list_tokens()?;
    let i = token_index(&tokens, id_or_name)?;
    Ok(tokens[i].clone())
}

/// Revoke by id (or by name, when exactly one token has it). Returns the
/// revoked record. Its "last seen" entry goes too. One of the owner's
/// machines (L117) would otherwise come straight back, so it stays out until
/// the owner allows it again (`crate::peers::allow`).
pub fn revoke_token(id_or_name: &str) -> Result<TokenRecord, RemoteError> {
    let _lock = lock_tokens()?;
    let mut tokens = list_tokens()?;
    let index = token_index(&tokens, id_or_name)?;
    let record = tokens.remove(index);
    if record.is_peer()
        && let Some(node) = &record.node
    {
        crate::peers::mark_removed(node, &record.name)?;
    }
    write_tokens(tokens)?;
    let _ = forget_seen(&record.id);
    Ok(record)
}

/// Rename a token (#146). The name is the token's principal, so its
/// entries in `permissions.toml` (global and per repo) move to the new name
/// unless another token still has the old one. Refuses a name another token
/// already has, so principals stay unambiguous. Returns the updated record.
pub fn rename_token(id_or_name: &str, new_name: &str) -> Result<TokenRecord, RemoteError> {
    let new_name = new_name.trim();
    validate_name(new_name)?;
    let _lock = lock_tokens()?;
    let mut tokens = list_tokens()?;
    let index = token_index(&tokens, id_or_name)?;
    let old_name = tokens[index].name.clone();
    if old_name == new_name {
        return Ok(tokens[index].clone());
    }
    if tokens.iter().any(|t| t.name == new_name) {
        return Err(RemoteError::Invalid(format!(
            "another token is already named {new_name:?}"
        )));
    }
    let shared = tokens
        .iter()
        .enumerate()
        .any(|(i, t)| i != index && t.name == old_name);
    if !shared {
        crate::permissions::rename_principal(
            &crate::permissions::Principal::Token(old_name),
            &crate::permissions::Principal::Token(new_name.to_owned()),
        )?;
    }
    tokens[index].name = new_name.to_owned();
    let record = tokens[index].clone();
    write_tokens(tokens)?;
    Ok(record)
}

/// Change a token's scope (#146): the upper bound on what it may do.
/// Takes effect on its next request.
pub fn set_token_scope(id_or_name: &str, scope: Scope) -> Result<TokenRecord, RemoteError> {
    let _lock = lock_tokens()?;
    let mut tokens = list_tokens()?;
    let index = token_index(&tokens, id_or_name)?;
    tokens[index].scope = scope;
    let record = tokens[index].clone();
    write_tokens(tokens)?;
    Ok(record)
}

/// When a token was last used, and from where (#146). Kept apart from the
/// token file, which the CLI rewrites, and written by ponsd at most once a
/// minute per token, so authenticating never turns into a write per request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSeen {
    /// Unix seconds.
    pub at: i64,
    /// The client's address (Cloudflare's `Cf-Connecting-IP`, else the
    /// peer), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SeenFile {
    #[serde(default)]
    seen: std::collections::BTreeMap<String, LastSeen>,
}

/// `~/.pons/remote-seen.toml` (0600).
pub fn seen_path() -> PathBuf {
    pons_home().join("remote-seen.toml")
}

/// Last-seen times by token id.
pub fn read_seen() -> Result<std::collections::BTreeMap<String, LastSeen>, RemoteError> {
    Ok(read_toml::<SeenFile>(&seen_path())?.seen)
}

/// Serializes read-modify-write of the seen file within a process: ponsd
/// records from several blocking threads at once, and `write_private`'s
/// temp file is per process, so unserialized writes could drop entries.
static SEEN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Record that a token was used (ponsd calls this, throttled). Entries for
/// tokens that no longer exist are dropped on the way.
pub fn record_seen(token_id: &str, seen: LastSeen) -> Result<(), RemoteError> {
    let _guard = SEEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = read_toml::<SeenFile>(&seen_path())?;
    let ids: std::collections::HashSet<String> = list_tokens()?.into_iter().map(|t| t.id).collect();
    file.seen.retain(|id, _| ids.contains(id));
    if ids.contains(token_id) {
        file.seen.insert(token_id.to_owned(), seen);
    }
    let text = toml::to_string(&file).expect("seen file serializes");
    write_private(&seen_path(), &text)
}

fn forget_seen(token_id: &str) -> Result<(), RemoteError> {
    let _guard = SEEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = read_toml::<SeenFile>(&seen_path())?;
    if file.seen.remove(token_id).is_some() {
        let text = toml::to_string(&file).expect("seen file serializes");
        write_private(&seen_path(), &text)?;
    }
    Ok(())
}

/// The token record matching a presented secret, if any. Every stored hash
/// is compared in constant time, so timing doesn't reveal which one matched.
pub fn find_token<'a>(tokens: &'a [TokenRecord], presented: &str) -> Option<&'a TokenRecord> {
    let hash = hash_token(presented);
    let mut found = None;
    for record in tokens {
        if constant_time_eq(record.hash.as_bytes(), hash.as_bytes()) && found.is_none() {
            found = Some(record);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_ordered() {
        assert!(Scope::Admin.allows(Scope::Write));
        assert!(Scope::Write.allows(Scope::Read));
        assert!(!Scope::Read.allows(Scope::Write));
        assert!(!Scope::Write.allows(Scope::Admin));
        assert_eq!("write".parse::<Scope>().unwrap(), Scope::Write);
        assert!("root".parse::<Scope>().is_err());
    }

    #[test]
    fn hashing_and_lookup() {
        let token = "pons_abc";
        let record = TokenRecord {
            id: "1".into(),
            name: "phone".into(),
            scope: Scope::Read,
            hash: hash_token(token),
            created_at: 0,
            purpose: None,
            node: None,
        };
        assert_eq!(record.hash.len(), 64);
        assert_ne!(record.hash, token);
        let tokens = vec![record];
        assert_eq!(find_token(&tokens, token).unwrap().name, "phone");
        assert!(find_token(&tokens, "pons_abd").is_none());
        assert!(find_token(&tokens, "").is_none());
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn names_are_validated() {
        assert!(validate_name("phone-1.home_x").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("a b").is_err());
        assert!(validate_name("human:x").is_err());
    }

    #[test]
    fn tailscale_config() {
        let config: RemoteConfig = toml::from_str("tailscale = true\nport = 7979\n").unwrap();
        assert!(config.tailscale && config.enabled());
        assert_eq!(config.tailscale_port(), 7979);
        let old: RemoteConfig = toml::from_str("listen = \"127.0.0.1:7878\"\n").unwrap();
        assert!(!old.tailscale);
        assert_eq!(old.tailscale_port(), crate::tailscale::DEFAULT_PORT);
        // Off isn't written out, so older ponsd versions read the file fine.
        assert!(!toml::to_string(&old).unwrap().contains("tailscale"));
    }

    #[test]
    fn token_file_round_trips() {
        let file = TokenFile {
            tokens: vec![TokenRecord {
                id: "ab12cd34".into(),
                name: "phone".into(),
                scope: Scope::Admin,
                hash: hash_token("x"),
                created_at: 1,
                purpose: None,
                node: None,
            }],
        };
        let text = toml::to_string(&file).unwrap();
        assert!(text.contains("scope = \"admin\""), "{text}");
        let back: TokenFile = toml::from_str(&text).unwrap();
        assert_eq!(back.tokens, file.tokens);
    }
}
