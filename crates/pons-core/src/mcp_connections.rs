//! MCP connections (L127): remote (HTTP) MCP servers the owner connects
//! once, for the chats and agents of the repos they choose.
//!
//! This is the store: `~/.pons/mcp-connections.toml` (or under
//! `$PONS_HOME`), next to Pons's other per-machine settings and never in a
//! repo. Each connection has a name (its tools show in a session as
//! `<name>__<tool>` on Pons's own server), a URL, a transport (`http`, Streamable
//! HTTP), how it signs in, and which repos may use it.
//!
//! How it signs in ([`Auth`]):
//!
//! - `secret:<NAME>`: a bearer token kept as the Pons secret `NAME` (see
//!   [`crate::broker`]), for servers that take a static token.
//! - `oauth`: the owner signs in in the browser (discovery, dynamic client
//!   registration, PKCE, a loopback redirect; `pons_api::mcp_oauth`, run by
//!   `ponsd`). Until then such a connection has no token and its tools
//!   aren't offered.
//!
//! No token is ever kept here: secrets and OAuth tokens live in the OS
//! keychain. For an OAuth connection the store keeps only what its status
//! needs ([`OAuthState`]: who signed it in, when its access token expires,
//! whether it can be refreshed, whether it has expired for good); the
//! tokens, the client registration and the endpoints they're sent to are
//! one keychain item ([`OAuthTokens`]), so editing this file can't send a
//! token anywhere. Which repos may use a connection is the owner's decision
//! ([`grant`], [`revoke`]); callers refuse agents (see pons-api). Every
//! change to the store takes one lock (`mcp-connections.lock`), so a change made from a stale read can't undo
//! another, such as a revoke.
//!
//! Each connection has a generation ([`Connection::generation`]), made when
//! it's added: removing a connection and adding one of the same name gives
//! another. A sign-in, a refresh, marking a sign-in expired and deleting
//! one are bound to the generation and URL they began with
//! ([`OAuthBinding`]) and checked under the lock at the moment they're
//! kept, so one begun for a connection since removed (or replaced) is
//! dropped and never lands on its successor.
//!
//! Only `ponsd` reads a token ([`authorization`]): it is the one process
//! that talks to the remote servers, and chats and agents reach their tools
//! through Pons's own MCP server (see `pons_api::mcp_connections`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Names no connection may have: Pons's own MCP server is `pons`.
pub const RESERVED: &[&str] = &["pons"];

/// The longest name, in characters.
pub const NAME_MAX: usize = 40;

/// How a connection signs in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Auth {
    /// OAuth in the browser (step 2 fills in its tokens).
    OAuth,
    /// A bearer token: the value of this Pons secret.
    Secret(String),
}

impl Auth {
    /// `oauth` or `secret:<NAME>`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("oauth") {
            return Ok(Self::OAuth);
        }
        if let Some(name) = text.strip_prefix("secret:") {
            crate::broker::check_name(name)?;
            return Ok(Self::Secret(name.to_owned()));
        }
        Err(format!(
            "unknown auth {text:?}: use oauth or secret:<NAME> (a bearer token kept as a Pons secret)"
        ))
    }

    /// The secret holding the bearer token, for `secret:` connections.
    pub fn secret(&self) -> Option<&str> {
        match self {
            Self::Secret(name) => Some(name),
            Self::OAuth => None,
        }
    }
}

impl std::fmt::Display for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OAuth => f.write_str("oauth"),
            Self::Secret(name) => write!(f, "secret:{name}"),
        }
    }
}

impl TryFrom<String> for Auth {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<Auth> for String {
    fn from(auth: Auth) -> String {
        auth.to_string()
    }
}

/// How Pons talks to the server. Only Streamable HTTP for now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    #[default]
    Http,
}

impl Transport {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "http" | "streamable-http" => Ok(Self::Http),
            other => Err(format!(
                "unknown transport {other:?}: only http (Streamable HTTP) is supported"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
        }
    }
}

/// One connection. Never holds a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub transport: Transport,
    pub auth: Auth,
    /// Every repo's chats and agents may use it.
    #[serde(default)]
    pub global: bool,
    /// Repo roots whose chats and agents may use it (when not global).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Unix seconds.
    pub created_at: i64,
    /// An OAuth connection's sign-in, once there's been one. Never a token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthState>,
    /// A random id made when the connection is added. A connection removed
    /// and added again under the same name has another, so what was begun
    /// for the old one (a sign-in, a refresh, a removal's cleanup) can't
    /// touch the new one. Not a secret.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub generation: String,
}

/// Which connection a sign-in, refresh or deletion is for: its name, and
/// the generation and URL it had when that began. Checked under the
/// store's lock when the result is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthBinding {
    pub name: String,
    pub generation: String,
    pub url: String,
}

/// Where an OAuth connection's sign-in stands, kept in the store for its
/// status (no keychain read needed). Never a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthState {
    /// The authorization server that signed it in.
    pub issuer: String,
    /// Unix seconds.
    pub signed_in_at: i64,
    /// When the access token expires (Unix seconds), if the server said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Whether there's a refresh token.
    #[serde(default)]
    pub refreshable: bool,
    /// Refreshing failed, or the server refused a token that couldn't be
    /// refreshed: the owner has to sign in again.
    #[serde(default)]
    pub expired: bool,
}

impl OAuthState {
    /// Whether the owner has to sign in again: refreshing failed, or the
    /// access token has expired and there's nothing to refresh it with.
    pub fn needs_sign_in(&self, now: i64) -> bool {
        self.expired || (!self.refreshable && self.expires_at.is_some_and(|t| t <= now))
    }
}

impl Connection {
    /// What a sign-in or refresh begun now is bound to.
    pub fn binding(&self) -> OAuthBinding {
        OAuthBinding {
            name: self.name.clone(),
            generation: self.generation.clone(),
            url: self.url.clone(),
        }
    }

    /// Whether the chats and agents of `repo` may use it (None: outside
    /// any repo, which only a global connection allows).
    pub fn allowed_in(&self, repo: Option<&Path>) -> bool {
        if self.global {
            return true;
        }
        let Some(repo) = repo else {
            return false;
        };
        let repo = canonical(repo);
        self.repos.iter().any(|r| Path::new(r) == repo)
    }

    /// "all repos", the repo paths, or "no repos".
    pub fn access_label(&self) -> String {
        if self.global {
            "all repos".to_owned()
        } else if self.repos.is_empty() {
            "no repos".to_owned()
        } else {
            self.repos.join(", ")
        }
    }
}

/// Who a grant or revoke is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// Every repo.
    All,
    /// One repo, by its root.
    Repo(PathBuf),
}

/// Connection names: lowercase letters, digits and `-`, starting with a
/// letter. No `_`, so the first `__` in `<name>__<tool>` ends the name.
pub fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.len() <= NAME_MAX;
    if !ok {
        return Err(format!(
            "invalid connection name {name:?}: use lowercase letters, digits and '-', starting with a letter, at most {NAME_MAX} characters"
        ));
    }
    if RESERVED.contains(&name) {
        return Err(format!(
            "{name:?} is Pons's own MCP server; pick another name"
        ));
    }
    Ok(())
}

/// A server URL: `https://`, or `http://` only to this machine
/// (`localhost`, `127.0.0.1`, `[::1]`). No user or password in it: tokens
/// go in the keychain.
pub fn check_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("invalid URL {url:?}: give the full https:// address"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(format!("invalid URL {url:?}: it has no host"));
    }
    if authority.contains('@') {
        return Err(
            "the URL has a user or password in it; keep the token as a Pons secret (`pons secret set`) and use --auth secret:<NAME>".into(),
        );
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("invalid URL {url:?}: it has spaces in it"));
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    match scheme.to_ascii_lowercase().as_str() {
        "https" => Ok(()),
        "http" if matches!(host, "localhost" | "127.0.0.1" | "::1") => Ok(()),
        "http" => Err(format!(
            "{url} isn't https: tokens would cross the network in the clear (plain http is only for this machine)"
        )),
        other => Err(format!(
            "invalid URL {url:?}: {other}:// isn't an MCP transport (use https://)"
        )),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ConnectionsFile {
    #[serde(default, rename = "connection")]
    connections: Vec<Connection>,
}

/// `~/.pons/mcp-connections.toml` (or under `$PONS_HOME`).
pub fn path() -> PathBuf {
    crate::registry::pons_home().join("mcp-connections.toml")
}

fn read_file() -> Result<ConnectionsFile, String> {
    let path = path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ConnectionsFile::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn write_file(file: &ConnectionsFile) -> Result<(), String> {
    write_toml(&path(), file)
}

/// Write `value` to `path`, owner-only, whole: under another name, then
/// renamed, so a reader never sees half of it.
fn write_toml(path: &Path, value: &impl Serialize) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = toml::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    pons_platform::private::write(&tmp, text)
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// The lock every change to the store takes, across
/// processes, held until it's dropped. (Readers don't take it: files are
/// replaced whole.)
fn lock() -> Result<std::fs::File, String> {
    let path = crate::registry::pons_home().join("mcp-connections.lock");
    let failed = |e: std::io::Error| format!("locking {}: {e}", path.display());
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

/// Unix seconds now.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A new generation: 16 random bytes, in hex.
fn new_generation() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    pons_platform::random(&mut bytes).map_err(|e| format!("no randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn canonical(path: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Every connection, sorted by name.
pub fn list() -> Result<Vec<Connection>, String> {
    let mut connections = read_file()?.connections;
    connections.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(connections)
}

/// One connection.
pub fn get(name: &str) -> Result<Connection, String> {
    list()?
        .into_iter()
        .find(|c| c.name == name)
        .ok_or_else(|| missing(name))
}

fn missing(name: &str) -> String {
    format!("no MCP connection named {name:?} (see `pons mcp-connection list`)")
}

/// Add a connection. It starts with no repo's access: granting is a
/// separate, owner-only step.
pub fn add(name: &str, url: &str, transport: Transport, auth: Auth) -> Result<Connection, String> {
    check_name(name)?;
    check_url(url)?;
    let _lock = lock()?;
    let mut file = read_file()?;
    if file.connections.iter().any(|c| c.name == name) {
        return Err(format!(
            "there's already an MCP connection named {name:?}; remove it first or pick another name"
        ));
    }
    let connection = Connection {
        name: name.to_owned(),
        url: url.trim().to_owned(),
        transport,
        auth,
        global: false,
        repos: Vec::new(),
        created_at: now(),
        oauth: None,
        generation: new_generation()?,
    };
    file.connections.push(connection.clone());
    write_file(&file)?;
    Ok(connection)
}

/// Remove a connection, and what it was (None if there was none). Its
/// OAuth tokens are the caller's to revoke and delete from the keychain,
/// by the generation returned ([`take_oauth_tokens`]; see
/// `pons_api::mcp_connections::connection_remove`).
pub fn remove(name: &str) -> Result<Option<Connection>, String> {
    let _lock = lock()?;
    let mut file = read_file()?;
    let Some(at) = file.connections.iter().position(|c| c.name == name) else {
        return Ok(None);
    };
    let removed = file.connections.remove(at);
    write_file(&file)?;
    Ok(Some(removed))
}

/// Let a repo's (or every repo's) chats and agents use a connection.
/// Granting twice is a no-op. The owner's decision: callers check.
pub fn grant(name: &str, access: &Access) -> Result<Connection, String> {
    update(name, |c| {
        match access {
            Access::All => {
                c.global = true;
                c.repos.clear();
            }
            Access::Repo(root) => {
                let root = canonical(root).to_string_lossy().into_owned();
                if !c.global && !c.repos.contains(&root) {
                    c.repos.push(root);
                }
            }
        }
        Ok(())
    })
}

/// Take access away. `ponsd` checks access on every call, so it applies at
/// once, to runs already going too.
pub fn revoke(name: &str, access: &Access) -> Result<Connection, String> {
    update(name, |c| {
        match access {
            Access::All => {
                if !c.global {
                    return Err(format!(
                        "{name} isn't granted to all repos (access: {})",
                        c.access_label()
                    ));
                }
                c.global = false;
            }
            Access::Repo(root) => {
                if c.global {
                    return Err(format!(
                        "{name} is granted to all repos; revoke --all, then grant the repos that keep it"
                    ));
                }
                let root = canonical(root).to_string_lossy().into_owned();
                if !c.repos.contains(&root) {
                    return Err(format!(
                        "{name} isn't granted to {root} (access: {})",
                        c.access_label()
                    ));
                }
                c.repos.retain(|r| *r != root);
            }
        }
        Ok(())
    })
}

fn update(
    name: &str,
    change: impl FnOnce(&mut Connection) -> Result<(), String>,
) -> Result<Connection, String> {
    let _lock = lock()?;
    let mut file = read_file()?;
    let c = file
        .connections
        .iter_mut()
        .find(|c| c.name == name)
        .ok_or_else(|| missing(name))?;
    change(c)?;
    let connection = c.clone();
    write_file(&file)?;
    Ok(connection)
}

/// The connections the chats and agents of `repo` may use.
pub fn allowed(repo: Option<&Path>) -> Result<Vec<Connection>, String> {
    Ok(list()?.into_iter().filter(|c| c.allowed_in(repo)).collect())
}

/// An `Authorization` header value. Never printed by `Debug`.
pub struct Authorization(String);

impl Authorization {
    /// `Bearer <token>`, for a token that can go in a header.
    pub fn bearer(token: &str, what: impl FnOnce() -> String) -> Result<Self, String> {
        let token = token.trim();
        if token.is_empty() || token.chars().any(|c| c.is_control()) {
            return Err(format!("{} isn't a usable bearer token", what()));
        }
        Ok(Self(format!("Bearer {token}")))
    }

    /// The header's value (`Bearer …`). Callers send it and nothing else:
    /// never log or store it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The token alone, to keep it out of what's passed on.
    pub fn token(&self) -> &str {
        self.0.strip_prefix("Bearer ").unwrap_or(&self.0)
    }
}

impl std::fmt::Debug for Authorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Authorization([hidden])")
    }
}

/// What a run and `ponsd`'s log are told when an OAuth connection's
/// sign-in has expired.
pub fn expired_error(name: &str) -> String {
    format!(
        "the MCP connection {name}'s sign-in has expired: sign in again (`pons mcp-connection sign-in {name}`)"
    )
}

/// The `Authorization` header for `connection`, read fresh from the
/// keychain, for `ponsd` to send to the connection's server and nowhere
/// else. `Ok(None)`: it has no token yet (an OAuth connection nobody has
/// signed in to). This doesn't check access; callers do.
///
/// For an OAuth connection this is the stored access token as it is:
/// `pons_api::mcp_oauth::authorization` refreshes it first when it's due.
pub fn authorization(connection: &Connection) -> Result<Option<Authorization>, String> {
    match &connection.auth {
        Auth::OAuth => {
            let Some(state) = &connection.oauth else {
                return Ok(None);
            };
            if state.expired {
                return Err(expired_error(&connection.name));
            }
            let tokens =
                oauth_tokens(connection)?.ok_or_else(|| expired_error(&connection.name))?;
            Authorization::bearer(&tokens.access_token, || {
                format!("the access token of MCP connection {}", connection.name)
            })
            .map(Some)
        }
        Auth::Secret(name) => {
            crate::broker::get_meta(name)?;
            let token = crate::broker::fetch_for_header(name)?.ok_or_else(|| {
                format!(
                    "the secret {name} for MCP connection {} has no value in the keychain (set it with `pons secret set {name}`)",
                    connection.name
                )
            })?;
            Authorization::bearer(&token, || {
                format!("the secret {name} for MCP connection {}", connection.name)
            })
            .map(Some)
        }
    }
}

// ---------- OAuth tokens (step 2): one keychain item per connection ----------

/// An OAuth connection's sign-in as the keychain keeps it: the tokens, the
/// client Pons registered and the endpoints they go to. Only `ponsd` reads
/// it. Never printed by `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The authorization server's issuer.
    pub issuer: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    /// The `resource` (RFC 8707) the tokens are for.
    pub resource: String,
    pub client_id: String,
    /// Only if the server gave the client one anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// `none` (Pons registers a public client), or what the server chose.
    #[serde(default = "auth_none")]
    pub token_endpoint_auth_method: String,
    /// The generation and URL of the connection they were kept for
    /// ([`Connection::generation`]): set by [`save_oauth`], and they're only
    /// used for that connection.
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub url: String,
}

fn auth_none() -> String {
    "none".to_owned()
}

impl std::fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("issuer", &self.issuer)
            .field("expires_at", &self.expires_at)
            .field("refreshable", &self.refresh_token.is_some())
            .finish_non_exhaustive()
    }
}

/// The keychain account of a connection's sign-in.
fn oauth_account(name: &str) -> String {
    format!("mcp-connection:{name}:oauth")
}

/// The keychain's sign-in under `name`, whoever it was kept for.
fn read_tokens(name: &str) -> Result<Option<OAuthTokens>, String> {
    let Some(text) = crate::broker::raw_fetch(&oauth_account(name))? else {
        return Ok(None);
    };
    // Fixed text: a parser's error can quote what it read.
    serde_json::from_str(&text).map(Some).map_err(|_| {
        format!("the keychain's sign-in for MCP connection {name} isn't readable; sign in again")
    })
}

impl OAuthTokens {
    /// Whether they were kept for this generation and URL.
    fn bound_to(&self, binding: &OAuthBinding) -> bool {
        self.generation == binding.generation && self.url == binding.url
    }
}

/// `connection`'s sign-in from the keychain. None if there's none, or if
/// what's there was kept for another generation or URL of it.
pub fn oauth_tokens(connection: &Connection) -> Result<Option<OAuthTokens>, String> {
    let binding = connection.binding();
    Ok(read_tokens(&connection.name)?.filter(|t| t.bound_to(&binding)))
}

/// What [`save_oauth`] keeps, and what has to hold for it to be kept.
#[derive(Clone, Copy, Debug)]
pub enum OAuthSave<'a> {
    /// A new sign-in. Dropped if `cancelled` is set (a newer sign-in
    /// replaced it, or the connection is being removed).
    SignIn {
        cancelled: &'a std::sync::atomic::AtomicBool,
    },
    /// A refresh of the tokens whose access token was `from`. Dropped if
    /// they've been replaced since (a sign-in finished meanwhile), or the
    /// sign-in was marked expired.
    Refresh { from: &'a str },
}

/// The connection `binding` is for, in `file`: same name, generation and
/// URL, and an OAuth one.
fn bound<'f>(
    file: &'f mut ConnectionsFile,
    binding: &OAuthBinding,
) -> Result<&'f mut Connection, String> {
    let name = &binding.name;
    let c = file
        .connections
        .iter_mut()
        .find(|c| c.name == *name)
        .ok_or_else(|| format!("the MCP connection {name} was removed; nothing was kept"))?;
    if c.generation != binding.generation {
        return Err(format!(
            "the MCP connection {name} was removed and added again; nothing was kept for the new one"
        ));
    }
    if c.url != binding.url {
        return Err(format!(
            "the MCP connection {name}'s URL changed; nothing was kept"
        ));
    }
    if c.auth != Auth::OAuth {
        return Err(format!(
            "the MCP connection {name} signs in with {}, not OAuth",
            c.auth
        ));
    }
    Ok(c)
}

/// Keep a sign-in or a refresh: the tokens in the keychain, its state in
/// the store. Checked under the store's lock, at the moment it's kept:
/// the connection must still be the one `binding` names (not removed, not
/// replaced by another of the same name, the same URL), and `save`'s
/// condition must hold. Otherwise nothing is kept and it's an error.
pub fn save_oauth(
    binding: &OAuthBinding,
    tokens: &OAuthTokens,
    save: OAuthSave<'_>,
) -> Result<Connection, String> {
    let name = &binding.name;
    let _lock = lock()?;
    let mut file = read_file()?;
    let c = bound(&mut file, binding)?;
    let signed_in_at = match save {
        OAuthSave::SignIn { cancelled } => {
            if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(format!(
                    "this sign-in to the MCP connection {name} was replaced or cancelled; nothing was kept"
                ));
            }
            now()
        }
        OAuthSave::Refresh { from } => {
            let current = read_tokens(name).ok().flatten();
            let unchanged = current
                .as_ref()
                .is_some_and(|t| t.bound_to(binding) && t.access_token == from);
            let state = c.oauth.as_ref().filter(|s| !s.expired);
            let (true, Some(state)) = (unchanged, state) else {
                return Err(format!(
                    "the MCP connection {name}'s sign-in changed while it was being refreshed; the refresh wasn't kept"
                ));
            };
            state.signed_in_at
        }
    };
    let mut tokens = tokens.clone();
    tokens.generation = binding.generation.clone();
    tokens.url = binding.url.clone();
    let text = serde_json::to_string(&tokens).map_err(|e| e.to_string())?;
    crate::broker::raw_store(&oauth_account(name), &text)?;
    c.oauth = Some(OAuthState {
        issuer: tokens.issuer.clone(),
        signed_in_at,
        expires_at: tokens.expires_at,
        refreshable: tokens.refresh_token.is_some(),
        expired: false,
    });
    let connection = c.clone();
    write_file(&file)?;
    Ok(connection)
}

/// Mark a connection's sign-in expired: the owner has to sign in again.
/// `refused`: the access token found unusable; if the keychain holds
/// another by now (a newer sign-in), nothing is marked. Nothing is marked
/// either if the connection isn't the one `binding` names any more. True
/// if it was marked. The tokens stay in the keychain until then, so
/// removing the connection can still revoke them.
pub fn mark_oauth_expired(binding: &OAuthBinding, refused: Option<&str>) -> Result<bool, String> {
    let _lock = lock()?;
    let mut file = read_file()?;
    let Ok(c) = bound(&mut file, binding) else {
        return Ok(false);
    };
    if let Some(refused) = refused {
        let replaced = read_tokens(&binding.name)
            .ok()
            .flatten()
            .is_some_and(|t| !t.bound_to(binding) || t.access_token != refused);
        if replaced {
            return Ok(false);
        }
    }
    let Some(state) = &mut c.oauth else {
        return Ok(false);
    };
    state.expired = true;
    write_file(&file)?;
    Ok(true)
}

/// Take a removed connection's sign-in out of the keychain: delete it and
/// hand it back (to revoke). Only the one kept for `generation`: a sign-in
/// kept since for a new connection of the same name stays. Refused while a
/// connection of that generation exists. An unreadable item is deleted
/// only when no connection of that name exists.
pub fn take_oauth_tokens(name: &str, generation: &str) -> Result<Option<OAuthTokens>, String> {
    let _lock = lock()?;
    let file = read_file()?;
    let existing = file.connections.iter().find(|c| c.name == name);
    if existing.is_some_and(|c| c.generation == generation) {
        return Err(format!(
            "the MCP connection {name} still exists; remove it with `pons mcp-connection rm {name}`"
        ));
    }
    match read_tokens(name) {
        Ok(None) => Ok(None),
        Ok(Some(tokens)) if tokens.generation == generation => {
            crate::broker::raw_delete(&oauth_account(name))?;
            Ok(Some(tokens))
        }
        // Another connection's (a new one of the same name).
        Ok(Some(_)) => Ok(None),
        Err(_) if existing.is_none() => {
            crate::broker::raw_delete(&oauth_account(name))?;
            Ok(None)
        }
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_home(test: impl FnOnce(&Path)) {
        let _guard = crate::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let old_home = std::env::var_os("PONS_HOME");
        let old_backend = std::env::var_os("PONS_SECRET_BACKEND");
        let values = tmp.path().join("values");
        // SAFETY: tests that touch the environment hold TEST_ENV.
        unsafe {
            std::env::set_var("PONS_HOME", tmp.path());
            std::env::set_var("PONS_SECRET_BACKEND", format!("file:{}", values.display()));
        }
        test(tmp.path());
        // SAFETY: as above.
        unsafe {
            for (key, old) in [
                ("PONS_HOME", old_home),
                ("PONS_SECRET_BACKEND", old_backend),
            ] {
                match old {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn names_are_server_names() {
        for good in ["docs", "issue-tracker", "a1"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "pons",
            "Docs",
            "1docs",
            "a_b",
            "a b",
            "a.b",
            &"x".repeat(41),
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn urls_are_https_without_credentials() {
        assert!(check_url("https://mcp.example.com/mcp").is_ok());
        assert!(check_url("http://localhost:8080/mcp").is_ok());
        assert!(check_url("http://127.0.0.1:9/mcp").is_ok());
        assert!(check_url("http://[::1]:9/mcp").is_ok());
        assert!(check_url("http://mcp.example.com/mcp").is_err());
        assert!(check_url("http://localhost.example.com/mcp").is_err());
        assert!(check_url("https://user:pw@mcp.example.com/mcp").is_err());
        assert!(check_url("mcp.example.com").is_err());
        assert!(check_url("ftp://mcp.example.com").is_err());
        assert!(check_url("https://").is_err());
    }

    #[test]
    fn auth_round_trips_as_text() {
        assert_eq!(Auth::parse("oauth"), Ok(Auth::OAuth));
        assert_eq!(
            Auth::parse("secret:DOCS_TOKEN"),
            Ok(Auth::Secret("DOCS_TOKEN".into()))
        );
        assert!(Auth::parse("secret:bad-name").is_err());
        assert!(Auth::parse("bearer").is_err());
        assert_eq!(Auth::Secret("X".into()).to_string(), "secret:X");
    }

    #[test]
    fn the_store_keeps_access_per_repo_and_no_tokens() {
        with_home(|home| {
            let a = home.join("repo-a");
            let b = home.join("repo-b");
            std::fs::create_dir_all(&a).unwrap();
            std::fs::create_dir_all(&b).unwrap();
            let added = add(
                "docs",
                "https://mcp.example.com/mcp",
                Transport::Http,
                Auth::Secret("DOCS_TOKEN".into()),
            )
            .unwrap();
            assert!(!added.allowed_in(Some(&a)), "no access until granted");
            assert!(
                add(
                    "docs",
                    "https://mcp.example.com/x",
                    Transport::Http,
                    Auth::OAuth
                )
                .is_err()
            );
            add(
                "other",
                "https://other.example.com/mcp",
                Transport::Http,
                Auth::OAuth,
            )
            .unwrap();

            grant("docs", &Access::Repo(a.clone())).unwrap();
            grant("docs", &Access::Repo(a.clone())).unwrap();
            let docs = get("docs").unwrap();
            assert_eq!(docs.repos.len(), 1, "granting twice is a no-op");
            let names = |repo: &Path| -> Vec<String> {
                allowed(Some(repo))
                    .unwrap()
                    .into_iter()
                    .map(|c| c.name)
                    .collect()
            };
            assert_eq!(names(&a), ["docs"]);
            assert!(names(&b).is_empty());
            assert!(allowed(None).unwrap().is_empty());

            assert!(revoke("docs", &Access::Repo(b.clone())).is_err());
            revoke("docs", &Access::Repo(a.clone())).unwrap();
            assert!(names(&a).is_empty());

            grant("other", &Access::All).unwrap();
            assert_eq!(names(&b), ["other"]);
            assert!(revoke("other", &Access::Repo(b.clone())).is_err());
            revoke("other", &Access::All).unwrap();
            assert!(names(&b).is_empty());

            let text = std::fs::read_to_string(path()).unwrap();
            assert!(text.contains("auth = \"secret:DOCS_TOKEN\""), "{text}");
            assert!(text.contains("auth = \"oauth\""), "{text}");

            assert_eq!(remove("docs").unwrap().unwrap().name, "docs");
            assert!(remove("docs").unwrap().is_none());
            assert!(get("docs").is_err());
        });
    }

    #[test]
    fn changes_are_serialized_so_none_is_lost_and_a_revoke_sticks() {
        with_home(|home| {
            add(
                "docs",
                "https://mcp.example.com/mcp",
                Transport::Http,
                Auth::OAuth,
            )
            .unwrap();
            let repos: Vec<PathBuf> = (0..12).map(|i| home.join(format!("r{i}"))).collect();
            for r in &repos {
                std::fs::create_dir_all(r).unwrap();
            }
            grant("docs", &Access::Repo(repos[0].clone())).unwrap();
            // Each thread reads, changes and writes the whole store; without
            // the lock some grants would be lost and the revoke undone by a
            // write made from an earlier read.
            std::thread::scope(|scope| {
                for r in &repos[1..] {
                    scope.spawn(move || {
                        for _ in 0..5 {
                            grant("docs", &Access::Repo(r.clone())).unwrap();
                        }
                    });
                }
                scope.spawn(|| revoke("docs", &Access::Repo(repos[0].clone())).unwrap());
            });
            let docs = get("docs").unwrap();
            assert_eq!(docs.repos.len(), repos.len() - 1, "{docs:?}");
            assert!(!docs.allowed_in(Some(&repos[0])), "the revoke stuck");
            for r in &repos[1..] {
                assert!(docs.allowed_in(Some(r)), "{} lost", r.display());
            }
        });
    }

    #[test]
    fn the_header_comes_from_the_secret_and_oauth_has_none_yet() {
        with_home(|_| {
            let token = "tok_SYNTHETIC_0123456789";
            crate::broker::set("DOCS_TOKEN", token, &crate::broker::SetScope::Global, None)
                .unwrap();
            let docs = add(
                "docs",
                "https://mcp.example.com/mcp",
                Transport::Http,
                Auth::Secret("DOCS_TOKEN".into()),
            )
            .unwrap();
            let header = authorization(&docs).unwrap().unwrap();
            assert_eq!(header.expose(), format!("Bearer {token}"));
            assert!(!format!("{header:?}").contains(token));

            let oauth = add(
                "o",
                "https://o.example.com/mcp",
                Transport::Http,
                Auth::OAuth,
            )
            .unwrap();
            assert!(authorization(&oauth).unwrap().is_none());

            let unset = add(
                "unset",
                "https://u.example.com/mcp",
                Transport::Http,
                Auth::Secret("NOT_SET".into()),
            )
            .unwrap();
            assert!(authorization(&unset).is_err());
            // The store never has the token.
            assert!(!std::fs::read_to_string(path()).unwrap().contains(token));
        });
    }

    fn tokens(access: &str, refresh: Option<&str>, expires_at: Option<i64>) -> OAuthTokens {
        OAuthTokens {
            access_token: access.into(),
            refresh_token: refresh.map(str::to_owned),
            expires_at,
            scope: None,
            issuer: "https://auth.example.com".into(),
            token_endpoint: "https://auth.example.com/token".into(),
            revocation_endpoint: None,
            resource: "https://mcp.example.com/mcp".into(),
            client_id: "client-1".into(),
            client_secret: None,
            token_endpoint_auth_method: "none".into(),
            generation: String::new(),
            url: String::new(),
        }
    }

    fn sign_in() -> OAuthSave<'static> {
        static LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        OAuthSave::SignIn { cancelled: &LIVE }
    }

    #[test]
    fn an_oauth_sign_in_keeps_tokens_in_the_keychain_and_state_in_the_store() {
        with_home(|_| {
            let access = "at_SYNTHETIC_0123456789";
            let refresh = "rt_SYNTHETIC_0123456789";
            let docs = add(
                "docs",
                "https://mcp.example.com/mcp",
                Transport::Http,
                Auth::OAuth,
            )
            .unwrap();
            assert!(docs.oauth.is_none());
            assert!(oauth_tokens(&docs).unwrap().is_none());
            let bind = docs.binding();

            let saved = save_oauth(
                &bind,
                &tokens(access, Some(refresh), Some(now() + 3600)),
                sign_in(),
            )
            .unwrap();
            let state = saved.oauth.clone().unwrap();
            assert!(state.refreshable && !state.expired);
            assert!(!state.needs_sign_in(now()));
            assert_eq!(state.issuer, "https://auth.example.com");
            let header = authorization(&saved).unwrap().unwrap();
            assert_eq!(header.token(), access);
            assert!(!format!("{:?}", oauth_tokens(&saved).unwrap().unwrap()).contains(access));

            // The store has the state, never a token or where tokens go.
            let text = std::fs::read_to_string(path()).unwrap();
            assert!(text.contains("refreshable = true"), "{text}");
            for hidden in [access, refresh, "auth.example.com/token", "client-1"] {
                assert!(!text.contains(hidden), "{hidden} in {text}");
            }
            // It still reads back.
            assert_eq!(get("docs").unwrap(), saved);

            // A refresh keeps when it was signed in.
            let refreshed = save_oauth(
                &bind,
                &tokens("at_2", None, Some(now() - 1)),
                OAuthSave::Refresh { from: access },
            )
            .unwrap();
            let after = refreshed.oauth.unwrap();
            assert_eq!(after.signed_in_at, state.signed_in_at);
            assert!(
                after.needs_sign_in(now()),
                "expired and nothing to refresh with"
            );

            assert!(mark_oauth_expired(&bind, Some("at_2")).unwrap());
            let expired = get("docs").unwrap();
            assert!(expired.oauth.as_ref().unwrap().expired);
            assert!(
                authorization(&expired)
                    .unwrap_err()
                    .contains("sign in again")
            );
            assert!(
                oauth_tokens(&expired).unwrap().is_some(),
                "kept for revoking"
            );

            // A secret connection takes no OAuth sign-in; a removed one keeps nothing.
            let plain = add(
                "plain",
                "https://p.example.com/mcp",
                Transport::Http,
                Auth::Secret("P".into()),
            )
            .unwrap();
            assert!(save_oauth(&plain.binding(), &tokens(access, None, None), sign_in()).is_err());
            assert!(read_tokens("plain").unwrap().is_none());
            let removed = remove("docs").unwrap().unwrap();
            assert!(
                take_oauth_tokens("docs", &removed.generation)
                    .unwrap()
                    .is_some()
            );
            assert!(read_tokens("docs").unwrap().is_none());
            assert!(save_oauth(&bind, &tokens(access, None, None), sign_in()).is_err());
            assert!(read_tokens("docs").unwrap().is_none());
        });
    }

    /// Review P1: a sign-in, refresh, expiry or deletion begun for one
    /// connection never lands on another of the same name added since, nor
    /// survives being cancelled or overtaken.
    #[test]
    fn oauth_changes_are_bound_to_the_connection_they_began_for() {
        use std::sync::atomic::AtomicBool;
        with_home(|_| {
            let add_docs = || {
                add(
                    "docs",
                    "https://mcp.example.com/mcp",
                    Transport::Http,
                    Auth::OAuth,
                )
                .unwrap()
            };
            let old = add_docs();
            assert_eq!(old.generation.len(), 32);
            let old_bind = old.binding();

            // Removed and added again while a sign-in was waiting: the old
            // sign-in's result is dropped, not kept for the new connection.
            remove("docs").unwrap();
            let new = add_docs();
            assert_ne!(new.generation, old.generation);
            let err = save_oauth(
                &old_bind,
                &tokens("at_old", Some("rt_old"), None),
                sign_in(),
            )
            .unwrap_err();
            assert!(err.contains("added again"), "{err}");
            assert!(read_tokens("docs").unwrap().is_none());
            assert!(get("docs").unwrap().oauth.is_none());

            // A cancelled (replaced) sign-in is dropped at the moment of saving.
            let new_bind = new.binding();
            let cancelled = AtomicBool::new(true);
            assert!(
                save_oauth(
                    &new_bind,
                    &tokens("at_x", None, None),
                    OAuthSave::SignIn {
                        cancelled: &cancelled
                    }
                )
                .is_err()
            );
            assert!(read_tokens("docs").unwrap().is_none());

            // A URL that changed under a sign-in drops it too.
            let mut moved = new_bind.clone();
            moved.url = "https://elsewhere.example.com/mcp".into();
            assert!(save_oauth(&moved, &tokens("at_x", None, None), sign_in()).is_err());

            // The new connection's own sign-in is kept, bound to it.
            save_oauth(
                &new_bind,
                &tokens("at_new", Some("rt_new"), None),
                sign_in(),
            )
            .unwrap();
            let kept = read_tokens("docs").unwrap().unwrap();
            assert_eq!(kept.generation, new.generation);
            assert_eq!(kept.url, new.url);

            // Nothing begun for the old one touches it: not a refresh, not
            // marking it expired, not deleting it.
            assert!(
                save_oauth(
                    &old_bind,
                    &tokens("at_old2", None, None),
                    OAuthSave::Refresh { from: "at_new" }
                )
                .is_err()
            );
            assert!(!mark_oauth_expired(&old_bind, None).unwrap());
            assert!(
                take_oauth_tokens("docs", &old.generation)
                    .unwrap()
                    .is_none()
            );
            let now_docs = get("docs").unwrap();
            assert!(!now_docs.oauth.as_ref().unwrap().expired);
            assert_eq!(
                oauth_tokens(&now_docs).unwrap().unwrap().access_token,
                "at_new"
            );
            // A connection that still exists keeps its sign-in.
            assert!(take_oauth_tokens("docs", &new.generation).is_err());
            // A stale snapshot of the old connection reads no tokens.
            assert!(oauth_tokens(&old).unwrap().is_none());

            // A refresh overtaken by a newer sign-in is dropped; marking the
            // refused token expired doesn't expire the newer one.
            save_oauth(
                &new_bind,
                &tokens("at_newer", Some("rt_newer"), None),
                sign_in(),
            )
            .unwrap();
            let err = save_oauth(
                &new_bind,
                &tokens("at_from_refresh", None, None),
                OAuthSave::Refresh { from: "at_new" },
            )
            .unwrap_err();
            assert!(err.contains("changed while"), "{err}");
            assert!(!mark_oauth_expired(&new_bind, Some("at_new")).unwrap());
            let docs = get("docs").unwrap();
            assert!(!docs.oauth.as_ref().unwrap().expired);
            assert_eq!(
                oauth_tokens(&docs).unwrap().unwrap().access_token,
                "at_newer"
            );

            // Removing it takes its own sign-in.
            let removed = remove("docs").unwrap().unwrap();
            let taken = take_oauth_tokens("docs", &removed.generation)
                .unwrap()
                .unwrap();
            assert_eq!(taken.access_token, "at_newer");
            assert!(read_tokens("docs").unwrap().is_none());
        });
    }
}
