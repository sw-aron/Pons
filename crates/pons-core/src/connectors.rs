//! Connectors (L143): the MCP servers the owner's Claude Code and Codex
//! use, as their own configs and `mcp list` commands say. This is the part
//! that only reads and parses; running the CLIs (status, sign-in, adding
//! and removing) is `pons_api::connectors`.
//!
//! - **Configs**: Claude Code keeps servers in `~/.claude.json`
//!   (`$CLAUDE_CONFIG_DIR/.claude.json` when that's set): user scope under
//!   `mcpServers`, local scope under `projects[<path>].mcpServers`. Project
//!   scope is a repo's `.mcp.json`. Codex keeps them in
//!   `~/.codex/config.toml` (`$CODEX_HOME/config.toml`) under
//!   `[mcp_servers.<name>]`.
//! - Only a server's name, scope, transport, URL (without credentials,
//!   query or fragment: [`shown_url`]) and command's file name are read
//!   out. Never headers, env, args or anything else in those files.
//! - Tokens: never. They live where each CLI keeps them (Claude Code's
//!   keychain item, Codex's keyring or credentials file), and nothing here
//!   or in `pons_api::connectors` opens those.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which CLI a server is configured for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    Claude,
    Codex,
}

impl Client {
    pub const ALL: [Client; 2] = [Client::Claude, Client::Codex];

    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => Err(format!("unknown client {other:?}: use claude or codex")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// Its name for people.
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

impl std::fmt::Display for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a server stands, as the CLI's `mcp list` said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ServerStatus {
    /// It answered (Claude Code), or it's signed in or needs no sign-in
    /// (Codex, which doesn't check the server).
    Connected,
    /// It needs the owner to sign in.
    NeedsSignIn,
    /// It couldn't be reached or failed.
    Error,
    /// Turned off in the config (Codex `enabled = false`).
    Disabled,
    /// Not checked yet, or the CLI didn't say.
    #[default]
    Unknown,
}

impl ServerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::NeedsSignIn => "needs_sign_in",
            Self::Error => "error",
            Self::Disabled => "disabled",
            Self::Unknown => "unknown",
        }
    }

    /// In words.
    pub fn text(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::NeedsSignIn => "Needs sign-in",
            Self::Error => "Error",
            Self::Disabled => "Disabled",
            Self::Unknown => "Not checked",
        }
    }
}

/// A server as a CLI's config has it. Names and addresses only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfiguredServer {
    pub name: String,
    pub client: Client,
    /// `user`, `local` (Claude Code, one project), `project` (a repo's
    /// `.mcp.json`) or `other` (only `mcp list` knows it: a claude.ai
    /// connector or a plugin's).
    pub scope: String,
    /// The project a `local` or `project` server belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// `http`, `sse`, `stdio`, `ws` or `unknown`.
    pub transport: String,
    /// Its address without credentials, query or fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A stdio server's program, its file name only (never its args).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// False when the config turns it off.
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`.
pub fn claude_config_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir).join(".claude.json"));
    }
    pons_platform::home_dir().map(|h| h.join(".claude.json"))
}

/// `~/.codex/config.toml`, or `$CODEX_HOME/config.toml`.
pub fn codex_config_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CODEX_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir).join("config.toml"));
    }
    pons_platform::home_dir().map(|h| h.join(".codex").join("config.toml"))
}

/// A server's address as Pons shows it: scheme, host, port and path. No
/// user or password, query or fragment, which is where a token in a URL
/// would be. `None` for anything that isn't an http(s) or ws(s) address.
pub fn shown_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss") {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or("");
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let path: String = path
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    Some(format!("{scheme}://{host}{path}"))
}

/// A command's file name, never its directory or arguments.
fn shown_command(raw: &str) -> Option<String> {
    let first = raw.split_whitespace().next()?;
    Path::new(first)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
}

/// A server's name, as Pons passes it to the CLIs: letters, digits, `_`
/// and `-`, up to 64, starting with a letter or digit (what both CLIs
/// take, and never an option).
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{name:?} isn't a server name Pons passes on: use letters, digits, '_' and '-' (up to 64), starting with a letter or digit"
        ))
    }
}

/// An address to add: `https://`, or `http://` on this computer only. No
/// user or password in it (a token belongs in the server's own sign-in).
pub fn check_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() || url.len() > 2048 {
        return Err("give the server's https:// address".into());
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("a server's address has no spaces".into());
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(format!("{url:?} isn't an address: start it with https://"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(
            "don't put a user name, password or token in the address: add the server, then sign in"
                .into(),
        );
    }
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map_or(authority, |(host, _)| host);
    if host.is_empty() {
        return Err(format!("{url:?} has no host"));
    }
    match scheme.to_ascii_lowercase().as_str() {
        "https" => Ok(()),
        "http" if matches!(host, "localhost" | "127.0.0.1" | "[::1]") => Ok(()),
        "http" => Err("use https:// (plain http:// only for a server on this computer)".into()),
        other => Err(format!(
            "{other}:// isn't an MCP server address: use https://"
        )),
    }
}

fn str_of<'a>(spec: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    spec.get(key).and_then(serde_json::Value::as_str)
}

fn from_claude_spec(
    name: &str,
    spec: &serde_json::Value,
    scope: &str,
    project: Option<&str>,
) -> ConfiguredServer {
    let url = str_of(spec, "url");
    let command = str_of(spec, "command");
    let transport = match str_of(spec, "type") {
        Some(t @ ("http" | "sse" | "stdio" | "ws")) => t.to_owned(),
        Some("streamable-http" | "streamable_http") => "http".to_owned(),
        Some(_) => "unknown".to_owned(),
        None if command.is_some() => "stdio".to_owned(),
        None if url.is_some() => "http".to_owned(),
        None => "unknown".to_owned(),
    };
    ConfiguredServer {
        name: name.to_owned(),
        client: Client::Claude,
        scope: scope.to_owned(),
        project: project.map(str::to_owned),
        transport,
        url: url.and_then(shown_url),
        command: command.and_then(shown_command),
        enabled: true,
    }
}

fn claude_servers(
    out: &mut Vec<ConfiguredServer>,
    servers: Option<&serde_json::Value>,
    scope: &str,
    project: Option<&str>,
) {
    let Some(servers) = servers.and_then(serde_json::Value::as_object) else {
        return;
    };
    for (name, spec) in servers {
        out.push(from_claude_spec(name, spec, scope, project));
    }
}

/// Claude Code's servers: user and local scope from its config at `path`,
/// project scope from each of `repos`' `.mcp.json`. Only names, scopes and
/// addresses are kept.
pub fn read_claude(path: &Path, repos: &[PathBuf]) -> Vec<ConfiguredServer> {
    let mut out = Vec::new();
    if let Some(json) = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    {
        claude_servers(&mut out, json.get("mcpServers"), "user", None);
        if let Some(projects) = json.get("projects").and_then(serde_json::Value::as_object) {
            for (project, entry) in projects {
                claude_servers(&mut out, entry.get("mcpServers"), "local", Some(project));
            }
        }
    }
    for repo in repos {
        let file = repo.join(".mcp.json");
        if let Some(json) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        {
            let project = repo.to_string_lossy();
            claude_servers(&mut out, json.get("mcpServers"), "project", Some(&project));
        }
    }
    out
}

/// Codex's servers from its config at `path`.
pub fn read_codex(path: &Path) -> Vec<ConfiguredServer> {
    let Some(value) = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
    else {
        return Vec::new();
    };
    let Some(servers) = value.get("mcp_servers").and_then(|s| s.as_table()) else {
        return Vec::new();
    };
    servers
        .iter()
        .map(|(name, spec)| {
            let get = |k: &str| spec.get(k).and_then(|v| v.as_str());
            let url = get("url");
            let command = get("command");
            ConfiguredServer {
                name: name.clone(),
                client: Client::Codex,
                scope: "user".to_owned(),
                project: None,
                transport: if url.is_some() {
                    "http".to_owned()
                } else if command.is_some() {
                    "stdio".to_owned()
                } else {
                    "unknown".to_owned()
                },
                url: url.and_then(shown_url),
                command: command.and_then(shown_command),
                enabled: spec
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            }
        })
        .collect()
}

/// Every server both CLIs' configs have (Claude Code's projects: `repos`).
pub fn configured(repos: &[PathBuf]) -> Vec<ConfiguredServer> {
    let mut out = Vec::new();
    if let Some(path) = claude_config_path() {
        out.extend(read_claude(&path, repos));
    }
    if let Some(path) = codex_config_path() {
        out.extend(read_codex(&path));
    }
    out
}

/// One line of `claude mcp list`: `<name>: <target> - <status>`. The target
/// isn't kept (it can be a URL with a query, or a command with args).
pub fn parse_claude_list(text: &str) -> Vec<(String, ServerStatus)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (name, rest) = line.split_once(": ")?;
            let (_, status) = rest.rsplit_once(" - ")?;
            let name = name.trim();
            if name.is_empty() || name.contains("  ") {
                return None;
            }
            Some((name.to_owned(), claude_status(status)))
        })
        .collect()
}

fn claude_status(text: &str) -> ServerStatus {
    let t = text.to_ascii_lowercase();
    if t.contains("needs auth") || t.contains("authenticat") {
        ServerStatus::NeedsSignIn
    } else if t.contains("connected") && !t.contains("not connected") {
        ServerStatus::Connected
    } else if t.contains("fail") || t.contains("error") {
        ServerStatus::Error
    } else if t.contains("disabled") {
        ServerStatus::Disabled
    } else {
        ServerStatus::Unknown
    }
}

/// A server as `codex mcp list --json` has it: only these fields are read
/// (the rest, which can hold env values and headers, is dropped unread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexListed {
    pub name: String,
    pub status: ServerStatus,
    pub transport: String,
    pub url: Option<String>,
}

/// `codex mcp list --json`. `None` when it isn't the JSON expected.
pub fn parse_codex_list(text: &str) -> Option<Vec<CodexListed>> {
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    let items = value
        .as_array()
        .or_else(|| value.get("servers").and_then(serde_json::Value::as_array))?;
    Some(
        items
            .iter()
            .filter_map(|item| {
                let name = str_of(item, "name")?.to_owned();
                let enabled = item
                    .get("enabled")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let transport = item.get("transport");
                let kind = transport.and_then(|t| str_of(t, "type")).unwrap_or("");
                let url = transport.and_then(|t| str_of(t, "url")).and_then(shown_url);
                let transport = match kind {
                    "stdio" => "stdio",
                    "streamable_http" | "http" | "streamable-http" => "http",
                    "sse" => "sse",
                    _ => "unknown",
                }
                .to_owned();
                let status = if !enabled {
                    ServerStatus::Disabled
                } else {
                    match str_of(item, "auth_status")
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "not_logged_in" | "notloggedin" => ServerStatus::NeedsSignIn,
                        "o_auth" | "oauth" | "bearer_token" | "unsupported" => {
                            ServerStatus::Connected
                        }
                        _ => ServerStatus::Unknown,
                    }
                };
                Some(CodexListed {
                    name,
                    status,
                    transport,
                    url,
                })
            })
            .collect(),
    )
}

/// What a sign-in child's output comes to, in fixed words: the output
/// itself (which has the authorization URL, codes, maybe tokens) is never
/// kept, logged or passed on. `None` when nothing in it is recognised.
pub fn login_failure(text: &str) -> Option<&'static str> {
    let t = text.to_ascii_lowercase();
    if t.contains("interactive terminal") || t.contains("permission denied") {
        Some("the CLI couldn't start sign-in")
    } else if t.contains("not found") || t.contains("no mcp server") || t.contains("does not exist")
    {
        Some("the CLI doesn't have a server by that name")
    } else if t.contains("does not support oauth")
        || t.contains("doesn't support oauth")
        || t.contains("not support oauth")
        || t.contains("no oauth")
        || t.contains("stdio")
    {
        Some("this server doesn't sign in with OAuth")
    } else if t.contains("access_denied") {
        // Output isn't proof a browser opened. In particular, CLI startup
        // errors and URLs can contain "denied" or "cancel" too.
        Some("the CLI couldn't complete sign-in")
    } else if t.contains("timed out") || t.contains("timeout") {
        Some("the browser sign-in timed out")
    } else if t.contains("address already in use") || t.contains("eaddrinuse") {
        Some("the CLI couldn't listen for the browser's callback (port in use)")
    } else if t.contains("network") || t.contains("enotfound") || t.contains("econnrefused") {
        Some("the server or its sign-in page couldn't be reached")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_lose_credentials_query_and_fragment() {
        assert_eq!(
            shown_url("https://me:pw@mcp.example.com:8443/v1/mcp?api_key=abc#x").as_deref(),
            Some("https://mcp.example.com:8443/v1/mcp")
        );
        assert_eq!(
            shown_url("HTTP://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(shown_url("file:///etc/passwd"), None);
        assert_eq!(shown_url("not a url"), None);
    }

    #[test]
    fn names_and_urls_are_checked() {
        assert!(check_name("github").is_ok());
        assert!(check_name("my_server-2").is_ok());
        for bad in ["", "-x", "a b", "a/b", "--scope", &"x".repeat(65)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert!(check_url("https://mcp.example.com/mcp").is_ok());
        assert!(check_url("http://localhost:8080/mcp").is_ok());
        assert!(check_url("http://127.0.0.1/mcp").is_ok());
        assert!(check_url("http://example.com/mcp").is_err());
        assert!(check_url("https://user:token@example.com/").is_err());
        assert!(check_url("ftp://example.com").is_err());
        assert!(check_url("https://exa mple.com").is_err());
        assert!(check_url("example.com").is_err());
    }

    #[test]
    fn reads_both_configs_without_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join(".claude.json");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            &claude,
            r#"{
              "oauthAccount": {"emailAddress": "x@example.com"},
              "mcpServers": {
                "github": {"type": "http", "url": "https://api.example.com/mcp/?token=SECRET1",
                           "headers": {"Authorization": "Bearer SECRET2"}},
                "db": {"command": "/usr/local/bin/pg-mcp", "args": ["--password", "SECRET3"],
                       "env": {"PGPASSWORD": "SECRET4"}}
              },
              "projects": {"/work/app": {"mcpServers": {"figma": {"type": "sse", "url": "https://figma.example/sse"}}}}
            }"#,
        )
        .unwrap();
        std::fs::write(
            repo.join(".mcp.json"),
            r#"{"mcpServers":{"linear":{"type":"http","url":"https://linear.example/mcp"}}}"#,
        )
        .unwrap();
        let codex = tmp.path().join("config.toml");
        std::fs::write(
            &codex,
            "model = \"x\"\n[mcp_servers.slack]\nurl = \"https://slack.example/mcp\"\nbearer_token_env_var = \"SECRET5\"\n\
             [mcp_servers.local]\ncommand = \"npx\"\nargs = [\"-y\", \"SECRET6\"]\nenabled = false\n\
             [mcp_servers.local.env]\nTOKEN = \"SECRET7\"\n",
        )
        .unwrap();
        let mut all = read_claude(&claude, std::slice::from_ref(&repo));
        all.extend(read_codex(&codex));
        let text = serde_json::to_string(&all).unwrap();
        assert!(!text.contains("SECRET"), "{text}");
        assert!(!text.contains("example.com\""), "{text}");
        let find = |n: &str| all.iter().find(|s| s.name == n).unwrap();
        assert_eq!(
            find("github").url.as_deref(),
            Some("https://api.example.com/mcp/")
        );
        assert_eq!(find("github").scope, "user");
        assert_eq!(find("db").transport, "stdio");
        assert_eq!(find("db").command.as_deref(), Some("pg-mcp"));
        assert_eq!(find("figma").scope, "local");
        assert_eq!(find("figma").project.as_deref(), Some("/work/app"));
        assert_eq!(find("figma").transport, "sse");
        assert_eq!(find("linear").scope, "project");
        assert_eq!(find("slack").client, Client::Codex);
        assert_eq!(find("slack").transport, "http");
        assert!(!find("local").enabled);
    }

    #[test]
    fn parses_claude_mcp_list() {
        let text = "Checking MCP server health...\n\n\
            foundation: https://foundation.example/mcp (HTTP) - ✔ Connected\n\
            github: https://api.example.com/mcp/ (HTTP) - ! Needs authentication\n\
            slack: https://slack.example/mcp (HTTP) - ✗ Failed to connect\n\
            claude.ai Figma: https://mcp.figma.com/mcp - ✓ Connected\n\
            local: npx -y thing --flag a - b (stdio) - ⏸ Pending approval\n";
        let parsed = parse_claude_list(text);
        assert_eq!(
            parsed,
            vec![
                ("foundation".into(), ServerStatus::Connected),
                ("github".into(), ServerStatus::NeedsSignIn),
                ("slack".into(), ServerStatus::Error),
                ("claude.ai Figma".into(), ServerStatus::Connected),
                ("local".into(), ServerStatus::Unknown),
            ]
        );
    }

    #[test]
    fn parses_codex_mcp_list_json() {
        let text = r#"[
          {"name":"github","enabled":true,"transport":{"type":"streamable_http","url":"https://x.example/mcp?k=SECRET",
            "http_headers":{"Authorization":"Bearer SECRET"}},"auth_status":"not_logged_in"},
          {"name":"slack","enabled":true,"transport":{"type":"streamable_http","url":"https://s.example/mcp"},"auth_status":"o_auth"},
          {"name":"fs","enabled":false,"transport":{"type":"stdio","command":"npx","env":{"K":"SECRET"}},"auth_status":"unsupported"}
        ]"#;
        let parsed = parse_codex_list(text).unwrap();
        assert_eq!(parsed[0].status, ServerStatus::NeedsSignIn);
        assert_eq!(parsed[0].url.as_deref(), Some("https://x.example/mcp"));
        assert_eq!(parsed[1].status, ServerStatus::Connected);
        assert_eq!(parsed[2].status, ServerStatus::Disabled);
        assert_eq!(parsed[2].transport, "stdio");
        assert!(!format!("{parsed:?}").contains("SECRET"));
        assert!(parse_codex_list("not json").is_none());
    }

    #[test]
    fn login_failures_are_fixed_words() {
        for startup in [
            "Couldn't complete authentication: this isn't an interactive terminal. cancel access_denied",
            "Permission denied",
        ] {
            assert_eq!(
                login_failure(startup),
                Some("the CLI couldn't start sign-in")
            );
        }
        assert_eq!(login_failure("startup cancelled"), None);
        assert_eq!(login_failure("request denied"), None);
        assert_eq!(
            login_failure("Error: MCP server \"x\" not found"),
            Some("the CLI doesn't have a server by that name")
        );
        assert_eq!(login_failure("visit https://a.example/?code=1"), None);
    }
}
