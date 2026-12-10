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
//!   registration, PKCE, a loopback redirect). That's step 2; until then such
//!   a connection has no token and its tools aren't offered.
//!
//! No token is ever kept here: secrets and OAuth tokens live in the OS
//! keychain. Which repos may use a connection is the owner's decision
//! ([`grant`], [`revoke`]); callers refuse agents (see pons-api). Every
//! change to the store takes one lock (`mcp-connections.lock`), so a change made from a stale read can't undo
//! another, such as a revoke.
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
}

impl Connection {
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

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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
    };
    file.connections.push(connection.clone());
    write_file(&file)?;
    Ok(connection)
}

/// Remove a connection. False if there was none. (Its OAuth tokens, once
/// step 2 keeps any, are the caller's to delete from the keychain.)
pub fn remove(name: &str) -> Result<bool, String> {
    let _lock = lock()?;
    let mut file = read_file()?;
    let before = file.connections.len();
    file.connections.retain(|c| c.name != name);
    if file.connections.len() == before {
        return Ok(false);
    }
    write_file(&file)?;
    Ok(true)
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

/// The `Authorization` header for `connection`, read fresh from the
/// keychain, for `ponsd` to send to the connection's server and nowhere
/// else. `Ok(None)`: it has no token yet (an OAuth connection before
/// step 2 signs it in). This doesn't check access; callers do.
///
/// Step 2 plugs in here: for [`Auth::OAuth`], read the access token from
/// the keychain, refresh it if it has expired, and return it.
pub fn authorization(connection: &Connection) -> Result<Option<Authorization>, String> {
    match &connection.auth {
        Auth::OAuth => Ok(None),
        Auth::Secret(name) => {
            crate::broker::get_meta(name)?;
            let token = crate::broker::fetch_for_header(name)?.ok_or_else(|| {
                format!(
                    "the secret {name} for MCP connection {} has no value in the keychain (set it with `pons secret set {name}`)",
                    connection.name
                )
            })?;
            let token = token.trim();
            if token.is_empty() || token.chars().any(|c| c.is_control()) {
                return Err(format!(
                    "the secret {name} for MCP connection {} isn't a usable bearer token",
                    connection.name
                ));
            }
            Ok(Some(Authorization(format!("Bearer {token}"))))
        }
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

            assert!(remove("docs").unwrap());
            assert!(!remove("docs").unwrap());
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
}
