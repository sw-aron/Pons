//! `pons mcp-connection` (L127): remote MCP servers for the chats and
//! agents of the repos the owner chooses. The store is
//! [`pons_core::mcp_connections`]; this is what uses it.
//!
//! - **Managing**: list, add and remove a connection; grant and revoke a
//!   repo's access; sign in to an OAuth connection ([`connection_sign_in`],
//!   done by `ponsd` in [`crate::mcp_oauth`]) and see where it stands
//!   ([`connection_status`]). Signing in and checking a server
//!   ([`connection_check`]) are the owner's, like granting. Granting and revoking are the owner's: refused from
//!   inside a chat's or agent's run and for an agent actor (an agent may
//!   only ask). Adding and removing ask the owner when a run does them (see
//!   `ASK_OWNER` in [`crate::chat::approvals`]).
//! - **Pass-through**: a token never enters a chat or agent session.
//!   `ponsd` holds the tokens (in the keychain, as Pons secrets) and is the
//!   only process that talks to the remote servers, as an MCP client over
//!   Streamable HTTP ([`serve`]). A session sees the tools of the
//!   connections its repo may use on Pons's own `pons` MCP server, which
//!   every chat and agent already has, named `<connection>__<tool>`
//!   ([`split_tool`]). `pons mcp` forwards listing and calls to `ponsd` on
//!   its local socket ([`crate::Request::McpConnectionTools`],
//!   [`crate::Request::McpConnectionCall`]) for the run it serves, the same
//!   [`RunContext`](crate::chat::approvals::RunContext) approvals use (set
//!   by Pons when it starts the run, or outside the sandbox by a sandboxed
//!   run's door). `ponsd` checks the repo's grant on every call, then calls
//!   the server with the token itself. Only `ponsd`'s socket answers these:
//!   not `pons` in-process without `ponsd`, and not remote access.
//! - What comes back is the server's result as it is, unless it holds the
//!   token in any form the checks cover (plain, JSON-unescaped,
//!   percent-decoded, base64, or one of those applied to another's
//!   output): then the whole result is withheld ([`WITHHELD`],
//!   [`holds_token`]), never passed on partly cleaned. That check is
//!   defence in depth: the server already holds the token. The guarantee
//!   is that Pons itself never puts it in a session, argv, file or log.
//! - When a server fails (an HTTP error, a redirect, a transport error, an
//!   answer that isn't MCP's), nothing it sent is passed on: not its body,
//!   not its headers, not the HTTP library's error text. The run sees, and
//!   `ponsd`'s log gets, the connection's name, the HTTP status and a fixed
//!   reason ([`Session::refused`], [`transport_failure`]). A JSON-RPC
//!   error is the connection's name and the error's code ([`rpc_error`]):
//!   none of the server's text.
//!
//! What this doesn't do: access goes by the repo `pons mcp` says its run is
//! of, as for approvals. A program of the owner's that talks to `ponsd`'s
//! socket itself can name another repo and use that repo's connections'
//! tools. It still never gets a token.
use std::path::{Path, PathBuf};
use std::time::Duration;

use pons_core::broker;
use pons_core::mcp_connections::{self as store, Access, Auth, Connection, Transport};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A connection as `pons mcp-connection list` shows it. Never a token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionInfo {
    #[serde(flatten)]
    pub connection: Connection,
    /// Whether the repo the list was made from may use it (`null` outside
    /// a repo).
    pub in_scope: Option<bool>,
    /// `ready` (connected), `missing_secret` (its secret isn't set),
    /// `signed_out` (an OAuth connection nobody has signed in to) or
    /// `expired` (its sign-in expired and couldn't be refreshed: sign in
    /// again).
    pub status: String,
    /// The status in words: "connected", "never signed in", "expired: sign
    /// in again", "its secret NAME isn't set".
    #[serde(default)]
    pub status_text: String,
}

impl ConnectionInfo {
    fn new(connection: Connection, in_scope: Option<bool>) -> Self {
        let status = status(&connection);
        Self {
            in_scope,
            status: status.to_owned(),
            status_text: status_text(&connection, status),
            connection,
        }
    }
}

/// Where a connection stands, without reading the keychain.
fn status(connection: &Connection) -> &'static str {
    match &connection.auth {
        Auth::Secret(name) if broker::get_meta(name).is_ok() => "ready",
        Auth::Secret(_) => "missing_secret",
        Auth::OAuth => match &connection.oauth {
            None => "signed_out",
            Some(state) if state.needs_sign_in(store::now()) => "expired",
            Some(_) => "ready",
        },
    }
}

fn status_text(connection: &Connection, status: &str) -> String {
    match (status, &connection.auth) {
        ("ready", _) => "connected".to_owned(),
        ("missing_secret", Auth::Secret(name)) => format!("its secret {name} isn't set"),
        ("signed_out", _) => "never signed in".to_owned(),
        ("expired", _) => "expired: sign in again".to_owned(),
        (other, _) => other.to_owned(),
    }
}

fn root_of(path: &Path) -> Option<PathBuf> {
    pons_engine::find_root(path).ok()
}

/// Every connection, with whether `cwd`'s repo may use it.
pub fn connection_list(cwd: &Path) -> Result<Vec<ConnectionInfo>, String> {
    let root = root_of(cwd);
    Ok(store::list()?
        .into_iter()
        .map(|connection| {
            let in_scope = root.as_deref().map(|r| connection.allowed_in(Some(r)));
            ConnectionInfo::new(connection, in_scope)
        })
        .collect())
}

/// Add a connection: `auth` is `oauth` or `secret:<NAME>`, `transport`
/// `http` (the default). No repo may use it until the owner grants one.
pub fn connection_add(
    name: &str,
    url: &str,
    transport: Option<&str>,
    auth: &str,
) -> Result<ConnectionInfo, String> {
    let transport = transport.map(Transport::parse).transpose()?;
    let auth = Auth::parse(auth)?;
    let connection = store::add(name, url, transport.unwrap_or_default(), auth)?;
    Ok(ConnectionInfo::new(connection, None))
}

/// What removing a connection did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Removed {
    pub removed: bool,
    /// An OAuth connection's tokens: `revoked` (the server was told, then
    /// they were deleted), `deleted` (deleted only; `note` says why) or
    /// `none` (it had none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Remove a connection. Its tools stop working at once: `ponsd` looks it
/// up on every call. An OAuth connection's tokens are revoked (where the
/// server offers that) and deleted by `ponsd`, which alone reads them;
/// without `ponsd` they're deleted from the keychain unread, and not
/// revoked.
pub async fn connection_remove(name: &str) -> Result<Removed, String> {
    let removed = store::remove(name)?;
    let mut out = Removed {
        removed: removed.is_some(),
        tokens: None,
        note: None,
    };
    let Some(connection) = removed.filter(|c| c.auth == Auth::OAuth) else {
        return Ok(out);
    };
    // Bound to the removed connection's generation: a new one of the same
    // name, added meanwhile, keeps its sign-in.
    let request = crate::Request::McpConnectionForget {
        name: name.to_owned(),
        generation: connection.generation.clone(),
    };
    match crate::dispatch(Path::new("/"), request).await {
        Ok(value) => {
            let forgotten: crate::mcp_oauth::Forgotten =
                serde_json::from_value(value).map_err(|e| e.to_string())?;
            out.tokens = Some(forgotten.tokens);
            out.note = forgotten.note;
        }
        Err(e) => {
            store::take_oauth_tokens(name, &connection.generation)?;
            if connection.oauth.is_some() {
                out.tokens = Some("deleted".into());
                out.note = Some(if e == NEEDS_PONSD {
                    "ponsd isn't running, so the server wasn't told; they stop working when they expire".into()
                } else {
                    format!("they weren't revoked ({e})")
                });
            } else {
                out.tokens = Some("none".into());
            }
        }
    }
    Ok(out)
}

/// Start signing in to an OAuth connection: `ponsd` does it, and the URL
/// to open in the browser comes back. Poll [`connection_sign_in_status`].
/// The owner's: refused inside a run and for an agent actor (an agent may
/// ask the owner to sign in).
pub async fn connection_sign_in(
    name: &str,
    actor: Option<&str>,
) -> Result<crate::mcp_oauth::SignInProgress, String> {
    owners_only("signing in to an MCP connection", actor)?;
    let connection = store::get(name)?;
    if connection.auth != Auth::OAuth {
        return Err(format!(
            "the MCP connection {name} signs in with {}, not OAuth; there's nothing to sign in to",
            connection.auth
        ));
    }
    let request = crate::Request::McpConnectionSignIn {
        name: name.to_owned(),
    };
    crate::decode(crate::dispatch(Path::new("/"), request).await?)
}

/// Where a sign-in `ponsd` started stands.
pub async fn connection_sign_in_status(
    name: &str,
) -> Result<crate::mcp_oauth::SignInProgress, String> {
    let request = crate::Request::McpConnectionSignInStatus {
        name: name.to_owned(),
    };
    crate::decode(crate::dispatch(Path::new("/"), request).await?)
}

/// A connection with its status, and its sign-in under way if `ponsd` has
/// one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionStatus {
    #[serde(flatten)]
    pub info: ConnectionInfo,
    /// The latest sign-in `ponsd` started (none without `ponsd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<crate::mcp_oauth::SignInProgress>,
    /// What asking its server just now found, when asked for
    /// ([`connection_check`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<ConnectionCheck>,
}

/// What checking a connection found: whether its server answers with the
/// token, and how many tools it offers. Fixed text only, like every
/// failure here: nothing the server sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionCheck {
    /// `ok` (it answered and listed its tools), `unreachable` (it couldn't
    /// be reached, timed out or had a server error), `refused` (it refused
    /// the token), `not_ready` (not signed in, expired, or its secret isn't
    /// set: nothing was sent) or `error` (anything else).
    pub check: String,
    /// How many tools it offers, when `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<usize>,
    /// Why not, when not `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Unix seconds.
    pub checked_at: i64,
}

/// Ask a connection's server, through `ponsd` (which alone reads its
/// token), whether it answers and how many tools it offers. Its tools
/// aren't passed on, only counted.
///
/// The owner's, like granting and signing in: it sends the token and may
/// refresh an OAuth sign-in (or find it expired), whichever repos may use
/// the connection. Refused inside a run and for an agent actor, before
/// anything reaches `ponsd`; a chat or agent sees its connections' status
/// and uses their tools instead.
pub async fn connection_check(name: &str, actor: Option<&str>) -> Result<ConnectionCheck, String> {
    owners_only("checking an MCP connection's server", actor)?;
    store::get(name)?;
    let request = crate::Request::McpConnectionCheck {
        name: name.to_owned(),
    };
    crate::decode(crate::dispatch(Path::new("/"), request).await?)
}

/// [`connection_check`]'s work, in `ponsd`.
fn check(name: &str) -> Result<ConnectionCheck, String> {
    let connection = store::get(name)?;
    let checked_at = store::now();
    let before = status(&connection);
    if before != "ready" {
        return Ok(ConnectionCheck {
            check: "not_ready".into(),
            tools: None,
            error: Some(status_text(&connection, before)),
            checked_at,
        });
    }
    let error = match list_tools(&connection) {
        Ok(listed) => {
            return Ok(ConnectionCheck {
                check: "ok".into(),
                tools: Some(listed.tools.len()),
                error: None,
                checked_at,
            });
        }
        Err(error) => error,
    };
    // A refresh refused while checking marks it expired: say that.
    let (check, error) = match store::get(name) {
        Ok(now) if status(&now) == "expired" => ("not_ready", status_text(&now, "expired")),
        _ => (check_kind(&error), error),
    };
    Ok(ConnectionCheck {
        check: check.into(),
        tools: None,
        error: Some(error),
        checked_at,
    })
}

/// Which kind of failure a check's error is, from the fixed texts
/// [`transport_failure`] and [`Session::refused`] make.
fn check_kind(error: &str) -> &'static str {
    let http = |c: u16| error.contains(&format!(" answered HTTP {c}:"));
    if error.starts_with("couldn't reach the MCP connection ") || http(408) || (500..600).any(http)
    {
        "unreachable"
    } else if http(401) || http(403) {
        "refused"
    } else {
        "error"
    }
}

/// One connection's status: connected, expired or never signed in (and
/// for `secret:` connections, whether the secret is set).
pub async fn connection_status(cwd: &Path, name: &str) -> Result<ConnectionStatus, String> {
    let connection = store::get(name)?;
    let in_scope = root_of(cwd).map(|r| connection.allowed_in(Some(&r)));
    let sign_in = if connection.auth == Auth::OAuth {
        connection_sign_in_status(name)
            .await
            .ok()
            .filter(|p| p.sign_in != "none")
    } else {
        None
    };
    Ok(ConnectionStatus {
        info: ConnectionInfo::new(connection, in_scope),
        sign_in,
        check: None,
    })
}

/// Who a grant or revoke is for: `all`, else the repo `repo` names (any
/// path inside it), else the repo `cwd` is in.
fn access(cwd: &Path, repo: Option<&Path>, all: bool) -> Result<Access, String> {
    if all && repo.is_some() {
        return Err("give a repo or --all, not both".into());
    }
    if all {
        return Ok(Access::All);
    }
    let path = match repo {
        Some(repo) => cwd.join(repo),
        None => cwd.to_owned(),
    };
    pons_engine::find_root(&path)
        .map(Access::Repo)
        .map_err(|_| {
            format!(
                "{} isn't in a Pons repo; give --repo <path> or --all",
                path.display()
            )
        })
}

/// Granting and revoking are the owner's: refused inside a run and for an
/// agent actor.
fn owners_only(what: &str, actor: Option<&str>) -> Result<(), String> {
    if let Some(a) = actor.filter(|a| a.trim().starts_with("agent:")) {
        return Err(format!(
            "{what} is the owner's decision; refused for {a} (an agent may ask the owner instead)"
        ));
    }
    crate::chat::approvals::refuse_owner_only_in_runs(what)
}

/// Let a repo's (or, with `all`, every repo's) chats and agents use a
/// connection. `actor` is who asks (`$PONS_ACTOR`); agents are refused.
pub fn connection_grant(
    cwd: &Path,
    name: &str,
    repo: Option<&Path>,
    all: bool,
    actor: Option<&str>,
) -> Result<Connection, String> {
    owners_only("which repos may use an MCP connection", actor)?;
    store::grant(name, &access(cwd, repo, all)?)
}

/// Take a repo's (or every repo's) access away.
pub fn connection_revoke(
    cwd: &Path,
    name: &str,
    repo: Option<&Path>,
    all: bool,
    actor: Option<&str>,
) -> Result<Connection, String> {
    owners_only("which repos may use an MCP connection", actor)?;
    store::revoke(name, &access(cwd, repo, all)?)
}

// ---------- pass-through: ponsd is the MCP client ----------

/// Between a connection's name and its tool's in a session: `docs__search`.
pub const SEPARATOR: &str = "__";

/// Why a connection request isn't answered without `ponsd`.
pub const NEEDS_PONSD: &str = "MCP connections' tools go through ponsd, which alone holds their tokens, and it isn't running (start it with `ponsd` or `pons daemon install`)";

/// Why remote access can't use them.
pub const NOT_OVER_REMOTE: &str =
    "MCP connections' tools are for chats and agents on this machine, not over remote access";

/// The most read from a server for one answer.
const MAX_BODY: u64 = 16 * 1024 * 1024;
/// How long one tool call may take, all told.
const CALL_TIMEOUT: Duration = Duration::from_secs(300);
/// How long listing a server's tools may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// The MCP version Pons asks for; the server may answer with another.
const PROTOCOL_VERSION: &str = "2025-06-18";
/// The most pages of tools read from one server.
const MAX_PAGES: usize = 20;

/// `(connection, tool)` for a session's `<connection>__<tool>`. None for
/// Pons's own tools: connection names have no `_`, Pons's tools no `__`.
pub fn split_tool(name: &str) -> Option<(&str, &str)> {
    let (connection, tool) = name.split_once(SEPARATOR)?;
    (store::check_name(connection).is_ok() && !tool.is_empty()).then_some((connection, tool))
}

/// A tool name a session can use as it is.
fn usable_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The tools of a run's connections, for its `pons` server to list.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ConnectionTools {
    /// Each in MCP's form, named `<connection>__<tool>`.
    pub tools: Vec<Value>,
    /// What couldn't be listed (a server down, a tool's name), and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ToolsError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsError {
    pub connection: String,
    pub error: String,
}

/// For `pons mcp`: the connection tools of the run it serves, from
/// `ponsd`. None outside a Pons run.
pub async fn run_tools(cwd: &Path) -> Result<ConnectionTools, String> {
    let Some(ctx) = crate::chat::approvals::RunContext::current(cwd)? else {
        return Ok(ConnectionTools::default());
    };
    // No connections at all: nothing to ask ponsd.
    if store::list()?.is_empty() {
        return Ok(ConnectionTools::default());
    }
    crate::decode(crate::dispatch(ctx.root(), crate::Request::McpConnectionTools).await?)
}

/// For `pons mcp`: call a connection tool (`<connection>__<tool>`) for the
/// run it serves, through `ponsd`. The server's `tools/call` result.
pub async fn run_call(cwd: &Path, tool: &str, arguments: Value) -> Result<Value, String> {
    let ctx = crate::chat::approvals::RunContext::current(cwd)?.ok_or(
        "MCP connections' tools are for Pons's chats and agents, and this server isn't serving one",
    )?;
    let request = crate::Request::McpConnectionCall {
        tool: tool.to_owned(),
        arguments,
    };
    crate::dispatch(ctx.root(), request).await
}

/// What `ponsd` answers on its socket, and only there, for
/// [`Request::McpConnectionTools`](crate::Request::McpConnectionTools) and
/// [`Request::McpConnectionCall`](crate::Request::McpConnectionCall), for a
/// run of `repo`. Blocking: it calls the servers.
///
/// Failures are logged on `ponsd`'s stderr (its log) as the run gets them:
/// safe text, never a token or what a server sent ([`Session::refused`]).
pub fn serve(repo: &Path, request: crate::Request) -> Result<Value, String> {
    // Sign-in (L127 step 2): about a connection, not a run's repo.
    let to_value = |v| serde_json::to_value(v).map_err(|e| e.to_string());
    match request {
        crate::Request::McpConnectionSignIn { name } => {
            return crate::mcp_oauth::start(&name)
                .inspect_err(|e| eprintln!("ponsd: signing in to the MCP connection {name}: {e}"))
                .and_then(to_value);
        }
        crate::Request::McpConnectionSignInStatus { name } => {
            return to_value(crate::mcp_oauth::progress(&name));
        }
        crate::Request::McpConnectionForget { name, generation } => {
            return crate::mcp_oauth::forget(&name, &generation)
                .and_then(|f| serde_json::to_value(f).map_err(|e| e.to_string()));
        }
        crate::Request::McpConnectionCheck { name } => {
            let checked = check(&name)?;
            if let Some(error) = &checked.error {
                eprintln!("ponsd: checking the MCP connection {name}: {error}");
            }
            return serde_json::to_value(checked).map_err(|e| e.to_string());
        }
        _ => {}
    }
    let root = caller_root(repo)?;
    match request {
        crate::Request::McpConnectionTools => {
            let listed = tools_for(&root)?;
            for e in &listed.errors {
                eprintln!(
                    "ponsd: listing the MCP connection {}'s tools: {}",
                    e.connection, e.error
                );
            }
            serde_json::to_value(listed).map_err(|e| e.to_string())
        }
        crate::Request::McpConnectionCall { tool, arguments } => call_for(&root, &tool, arguments)
            .inspect_err(|e| {
                eprintln!("ponsd: an MCP connection call failed: {e}");
            }),
        other => Err(format!("not an MCP connection request: {other:?}")),
    }
}

/// The root a request's repo resolves to, as requests resolve it: the
/// general chat's workspace, else the repo it's in.
fn caller_root(repo: &Path) -> Result<PathBuf, String> {
    if let Some(root) = crate::chat::general::lookup(repo) {
        if !root.is_dir() || crate::chat::status(&root).history_only {
            return Err("earlier conversation history cannot use MCP connections".into());
        }
        return Ok(root);
    }
    pons_engine::find_root(repo).map_err(|_| {
        format!(
            "{} isn't in a Pons repo, so no MCP connection is granted to it",
            repo.display()
        )
    })
}

fn tools_for(root: &Path) -> Result<ConnectionTools, String> {
    let connections = session_connections(root)?;
    // Expired sign-ins: said, so the owner knows to sign in again.
    let expired: Vec<ToolsError> = store::allowed(Some(root))?
        .into_iter()
        .filter(|c| status(c) == "expired")
        .map(|c| ToolsError {
            error: store::expired_error(&c.name),
            connection: c.name,
        })
        .collect();
    let listed: Vec<(&Connection, Result<ConnectionTools, String>)> = std::thread::scope(|scope| {
        let running: Vec<_> = connections
            .iter()
            .map(|c| (c, scope.spawn(move || list_tools(c))))
            .collect();
        running
            .into_iter()
            .map(|(c, run)| {
                let listed = run
                    .join()
                    .unwrap_or_else(|_| Err("listing its tools failed".into()));
                (c, listed)
            })
            .collect()
    });
    let mut out = ConnectionTools {
        errors: expired,
        ..Default::default()
    };
    for (connection, listed) in listed {
        match listed {
            Ok(listed) => {
                out.tools.extend(listed.tools);
                out.errors.extend(listed.errors);
            }
            Err(error) => out.errors.push(ToolsError {
                connection: connection.name.clone(),
                error,
            }),
        }
    }
    Ok(out)
}

fn list_tools(connection: &Connection) -> Result<ConnectionTools, String> {
    let mut session = Session::open(connection, LIST_TIMEOUT)?;
    let mut out = ConnectionTools::default();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let page = session.request("tools/list", params);
        let page = match page {
            Ok(page) => page,
            Err(e) => {
                session.close();
                return Err(e);
            }
        };
        for tool in page["tools"].as_array().into_iter().flatten() {
            match session_tool(&connection.name, tool.clone()) {
                Ok(tool) => out.tools.push(tool),
                Err(error) => out.errors.push(ToolsError {
                    connection: connection.name.clone(),
                    error,
                }),
            }
        }
        cursor = page["nextCursor"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    session.close();
    Ok(out)
}

/// A server's tool as a session sees it: `<connection>__<tool>`, saying
/// where it's from.
fn session_tool(connection: &str, mut tool: Value) -> Result<Value, String> {
    let name = tool["name"].as_str().unwrap_or_default().to_owned();
    if !usable_tool_name(&name) {
        return Err(format!(
            "its tool {name:?} has characters a session's tool name can't (only letters, digits, '_' and '-'); left out"
        ));
    }
    let object = tool
        .as_object_mut()
        .ok_or_else(|| format!("its tool {name:?} isn't an object; left out"))?;
    object.insert(
        "name".into(),
        format!("{connection}{SEPARATOR}{name}").into(),
    );
    let said = object
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let from = format!("(The MCP connection {connection}'s tool {name}, through Pons.)");
    let description = if said.is_empty() {
        from
    } else {
        format!("{said}\n\n{from}")
    };
    object.insert("description".into(), description.into());
    if !object.get("inputSchema").is_some_and(Value::is_object) {
        object.insert("inputSchema".into(), json!({ "type": "object" }));
    }
    Ok(tool)
}

fn call_for(root: &Path, tool: &str, arguments: Value) -> Result<Value, String> {
    let (name, remote) = split_tool(tool)
        .ok_or_else(|| format!("{tool:?} isn't an MCP connection's tool (<connection>__<tool>)"))?;
    let connection = store::get(name)?;
    if !connection.allowed_in(Some(root)) {
        return Err(format!(
            "{} may not use the MCP connection {name} (the owner grants it with `pons mcp-connection grant {name} --repo <path>`)",
            root.display()
        ));
    }
    let arguments = match arguments {
        Value::Null => json!({}),
        Value::Object(_) => arguments,
        _ => return Err(format!("{tool}'s arguments must be an object")),
    };
    let mut session = Session::open(&connection, CALL_TIMEOUT)?;
    let result = session.request(
        "tools/call",
        json!({ "name": remote, "arguments": arguments }),
    );
    session.close();
    result
}

/// What a run gets instead of a successful result that held the token.
pub const WITHHELD: &str = "withheld: the server's reply contained this connection's credential";

/// What a run and `ponsd`'s log get for a JSON-RPC error: the connection
/// and the error's code, never the server's text (its message or data can
/// quote the token in any encoding).
pub fn rpc_error(name: &str, error: &Value) -> String {
    match error.get("code").and_then(Value::as_i64) {
        Some(code) => format!("the MCP connection {name} returned error {code}"),
        None => format!("the MCP connection {name} returned an error without a code"),
    }
}

/// Whether any string or key in `value` holds `token` in a form the
/// checks cover ([`holds_token`]). Defence in depth: the server already
/// has the token; what Pons guarantees is that it never puts it in a
/// session, argv, file or log itself.
pub fn value_holds_token(value: &Value, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    match value {
        Value::String(s) => holds_token(s, token),
        Value::Array(items) => items.iter().any(|v| value_holds_token(v, token)),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| holds_token(k, token) || value_holds_token(v, token)),
        _ => false,
    }
}

/// Whether `text` holds `token`: as it is, JSON-unescaped, percent-decoded
/// or base64-decoded, or one of those applied to the output of another
/// (two levels, no more).
pub fn holds_token(text: &str, token: &str) -> bool {
    !token.is_empty() && holds_within(text, token, 2)
}

fn holds_within(text: &str, token: &str, levels: u8) -> bool {
    if text.contains(token) {
        return true;
    }
    if levels == 0 {
        return false;
    }
    let deeper = |decoded: &str| decoded != text && holds_within(decoded, token, levels - 1);
    (text.contains('\\') && deeper(&json_unescape(text)))
        || ((text.contains('%') || text.contains('+')) && deeper(&percent_decode(text)))
        || base64_decodings(text, token.len(), |decoded| {
            holds_within(decoded, token, levels - 1)
        })
}

/// JSON string escapes (`\uXXXX`, `\n`, `\"`, …) decoded; anything
/// else left as it is.
fn json_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut units: Vec<u16> = Vec::new();
    let mut chars = text.chars().peekable();
    let flush = |units: &mut Vec<u16>, out: &mut String| {
        out.extend(char::decode_utf16(units.drain(..)).map(|c| c.unwrap_or('\u{fffd}')));
    };
    while let Some(c) = chars.next() {
        if c != '\\' {
            flush(&mut units, &mut out);
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('u') => {
                let hex: String = chars.clone().skip(1).take(4).collect();
                match u16::from_str_radix(&hex, 16) {
                    Ok(unit) if hex.len() == 4 => {
                        units.push(unit);
                        for _ in 0..5 {
                            chars.next();
                        }
                    }
                    _ => {
                        flush(&mut units, &mut out);
                        out.push(c);
                    }
                }
            }
            Some(e @ ('"' | '\\' | '/' | 'n' | 't' | 'r' | 'b' | 'f')) => {
                flush(&mut units, &mut out);
                chars.next();
                out.push(match e {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    other => other,
                });
            }
            _ => {
                flush(&mut units, &mut out);
                out.push(c);
            }
        }
    }
    flush(&mut units, &mut out);
    out
}

/// URL percent-encoding (and `+` for a space) decoded.
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Each run of base64 (standard or URL-safe, padded or not) in `text`
/// long enough to hold `shortest` bytes, decoded (at each of the four
/// alignments, as the encoded part may start a few characters in) and
/// handed to `found` until it says yes. Whether it did.
fn base64_decodings(text: &str, shortest: usize, mut found: impl FnMut(&str) -> bool) -> bool {
    fn value(b: u8) -> Option<u32> {
        Some(match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    }
    let shortest = shortest * 4 / 3;
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        if value(bytes[start]).is_none() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < bytes.len() && value(bytes[end]).is_some() {
            end += 1;
        }
        let run = &bytes[start..end];
        if run.len() >= shortest {
            // The encoded part may start a few characters into the run.
            for skip in 0..4.min(run.len()) {
                let mut decoded = Vec::with_capacity(run.len() * 3 / 4);
                let (mut acc, mut bits) = (0u32, 0);
                for &b in &run[skip..] {
                    acc = (acc << 6) | value(b).unwrap_or(0);
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        decoded.push((acc >> bits) as u8);
                        acc &= (1 << bits) - 1;
                    }
                }
                if found(&String::from_utf8_lossy(&decoded)) {
                    return true;
                }
            }
        }
        start = end;
    }
    false
}

/// What a run and `ponsd`'s log are told when a connection's server can't
/// be reached: fixed text by the kind of failure, never the HTTP library's
/// own (which can quote what the server sent).
pub(crate) fn transport_failure(name: &str, error: &ureq::Error) -> String {
    format!(
        "couldn't reach the MCP connection {name}: {}",
        transport_why(error)
    )
}

/// Why a server couldn't be reached, in fixed text.
pub(crate) fn transport_why(error: &ureq::Error) -> &'static str {
    match error {
        ureq::Error::Timeout(_) => "it timed out",
        ureq::Error::HostNotFound => "unreachable: its host wasn't found",
        ureq::Error::ConnectionFailed => "unreachable: the connection failed",
        ureq::Error::Io(e) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => "unreachable: the connection was refused",
            std::io::ErrorKind::TimedOut => "it timed out",
            _ => "unreachable: the connection broke",
        },
        ureq::Error::Tls(_) => "a TLS failure",
        ureq::Error::BadUri(_) => "its URL isn't usable; check it",
        _ => "a transport error",
    }
}

/// One MCP session with a connection's server, over Streamable HTTP: open
/// it, make requests, close it. Only `ponsd` makes one.
struct Session<'a> {
    connection: &'a Connection,
    agent: ureq::Agent,
    authorization: store::Authorization,
    /// `Mcp-Session-Id`, if the server gave one.
    id: Option<String>,
    /// The version agreed, once initialized.
    protocol: Option<String>,
    next_id: u64,
}

impl<'a> Session<'a> {
    fn open(connection: &'a Connection, timeout: Duration) -> Result<Self, String> {
        let authorization = crate::mcp_oauth::authorization(connection)?.ok_or_else(|| {
            format!(
                "nobody has signed in to the MCP connection {name} yet (the owner signs in with `pons mcp-connection sign-in {name}`)",
                name = connection.name
            )
        })?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            // A token goes to the connection's URL only.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build()
            .into();
        let mut session = Self {
            connection,
            agent,
            authorization,
            id: None,
            protocol: None,
            next_id: 1,
        };
        let init = session.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "pons", "version": env!("CARGO_PKG_VERSION") },
            }),
        )?;
        session.protocol = Some(
            init["protocolVersion"]
                .as_str()
                .unwrap_or(PROTOCOL_VERSION)
                .to_owned(),
        );
        session.notify("notifications/initialized")?;
        Ok(session)
    }

    fn name(&self) -> &str {
        &self.connection.name
    }

    /// [`Self::post`], and for an OAuth connection whose server answers
    /// 401, a refresh and one more try (a 401 means the request wasn't
    /// taken, so it's safe to send again).
    fn send(&mut self, body: &Value) -> Result<ureq::http::Response<ureq::Body>, String> {
        let response = self.post(body)?;
        if response.status().as_u16() != 401 || self.connection.auth != Auth::OAuth {
            return Ok(response);
        }
        drop(response);
        self.authorization = crate::mcp_oauth::refresh(
            &self.connection.binding(),
            Some(self.authorization.token()),
        )?;
        self.post(body)
    }

    fn post(&self, body: &Value) -> Result<ureq::http::Response<ureq::Body>, String> {
        let mut request = self
            .agent
            .post(&self.connection.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Authorization", self.authorization.expose());
        if let Some(id) = &self.id {
            request = request.header("Mcp-Session-Id", id);
        }
        if let Some(protocol) = &self.protocol {
            request = request.header("MCP-Protocol-Version", protocol);
        }
        request
            .send(body.to_string())
            .map_err(|e| transport_failure(self.name(), &e))
    }

    /// An error for an answer that isn't 2xx: the connection's name, the
    /// status and a fixed reason. Nothing the server sent (its body, a
    /// redirect's target) is read or passed on: a server can echo the
    /// token in any encoding.
    fn refused(&self, response: ureq::http::Response<ureq::Body>) -> String {
        let status = response.status().as_u16();
        drop(response);
        let name = self.name();
        let why = match status {
            300..=399 => "it redirects elsewhere, and Pons sends its token only to the connection's own URL; check the URL".to_owned(),
            401 | 403 => format!(
                "the server refused the token; check {}",
                match &self.connection.auth {
                    Auth::Secret(secret) =>
                        format!("the secret {secret} (`pons secret set {secret}`)"),
                    Auth::OAuth => "its sign-in".to_owned(),
                }
            ),
            404 => "not found; check the URL".to_owned(),
            408 | 504 => "the server timed out".to_owned(),
            429 => "the server is limiting requests; try again later".to_owned(),
            400..=499 => "the server rejected the request".to_owned(),
            500..=599 => "server error".to_owned(),
            _ => "an answer Pons doesn't understand".to_owned(),
        };
        format!("the MCP connection {name} answered HTTP {status}: {why}")
    }

    /// Send a request; its result. A JSON-RPC error is fixed text
    /// ([`rpc_error`]); a result that holds the token is withheld whole
    /// ([`WITHHELD`]), never passed on partly cleaned.
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let response = self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        if self.id.is_none() {
            self.id = response
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
        }
        if !response.status().is_success() {
            return Err(self.refused(response));
        }
        let stream = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/event-stream"));
        let reader = response
            .into_body()
            .into_with_config()
            .limit(MAX_BODY)
            .reader();
        // Fixed text: a reader's or parser's error can quote the body.
        let unreadable = |why: &str| {
            format!(
                "the MCP connection {}'s answer to {method}: {why}",
                self.name()
            )
        };
        let message = if stream {
            read_event_stream(reader, id).map_err(|e| unreadable(e.why()))?
        } else {
            let message: Value = serde_json::from_reader(reader)
                .map_err(|_| unreadable("it isn't JSON, or is over 16 MB"))?;
            match message {
                Value::Array(batch) => batch
                    .into_iter()
                    .find(|m| m["id"] == json!(id))
                    .ok_or_else(|| unreadable("no answer to Pons's request"))?,
                message => message,
            }
        };
        if let Some(error) = message.get("error") {
            return Err(rpc_error(self.name(), error));
        }
        let result = message.get("result").cloned().ok_or_else(|| {
            format!(
                "the MCP connection {} answered {method} without a result",
                self.name()
            )
        })?;
        if value_holds_token(&result, self.authorization.token()) {
            return Err(WITHHELD.to_owned());
        }
        Ok(result)
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        let response = self.send(&json!({ "jsonrpc": "2.0", "method": method }))?;
        if !response.status().is_success() {
            return Err(self.refused(response));
        }
        Ok(())
    }

    /// End the session on the server, if it gave one. Best effort.
    fn close(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let mut request = self
            .agent
            .delete(&self.connection.url)
            .header("Authorization", self.authorization.expose())
            .header("Mcp-Session-Id", &id);
        if let Some(protocol) = &self.protocol {
            request = request.header("MCP-Protocol-Version", protocol);
        }
        let _ = request.call();
    }
}

/// Why an event stream had no answer. Fixed text only.
#[derive(Debug, PartialEq)]
enum StreamError {
    Unreadable,
    Ended,
}

impl StreamError {
    fn why(&self) -> &'static str {
        match self {
            Self::Unreadable => "its event stream broke, or is over 16 MB",
            Self::Ended => "its event stream ended without an answer",
        }
    }
}

/// The answer to request `id` in a server-sent event stream; the server's
/// other messages (notifications, its own requests) are passed over.
fn read_event_stream(reader: impl std::io::Read, id: u64) -> Result<Value, StreamError> {
    use std::io::BufRead as _;
    let mut data = String::new();
    for line in std::io::BufReader::new(reader).lines() {
        let line = line.map_err(|_| StreamError::Unreadable)?;
        if line.is_empty() {
            if let Some(answer) = answer_in(&data, id) {
                return Ok(answer);
            }
            data.clear();
        } else if let Some(field) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(field.strip_prefix(' ').unwrap_or(field));
        }
    }
    answer_in(&data, id).ok_or(StreamError::Ended)
}

fn answer_in(data: &str, id: u64) -> Option<Value> {
    let message: Value = serde_json::from_str(data).ok()?;
    let answers =
        |m: &Value| m["id"] == json!(id) && (m.get("result").is_some() || m.get("error").is_some());
    match message {
        Value::Array(batch) => batch.into_iter().find(answers),
        m if answers(&m) => Some(m),
        _ => None,
    }
}

/// The connections `repo`'s chats and agents get: allowed for it, and
/// usable now (a `secret:` connection whose secret exists; an OAuth one
/// signed in and not expired).
pub(crate) fn session_connections(repo: &Path) -> Result<Vec<Connection>, String> {
    Ok(store::allowed(Some(repo))?
        .into_iter()
        .filter(|c| status(c) == "ready")
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_tool_names_split_at_the_first_double_underscore() {
        assert_eq!(split_tool("docs__search"), Some(("docs", "search")));
        assert_eq!(split_tool("docs__a__b"), Some(("docs", "a__b")));
        assert_eq!(split_tool("issue-tracker__x"), Some(("issue-tracker", "x")));
        for not_one in ["pons_status", "pons__x", "Docs__x", "docs__", "__x", "docs"] {
            assert_eq!(split_tool(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn a_servers_tool_is_renamed_and_says_where_it_is_from() {
        let tool = session_tool(
            "docs",
            json!({ "name": "search", "description": "Find.", "annotations": { "readOnlyHint": true } }),
        )
        .unwrap();
        assert_eq!(tool["name"], "docs__search");
        assert!(
            tool["description"]
                .as_str()
                .unwrap()
                .starts_with("Find.\n\n")
        );
        assert_eq!(tool["inputSchema"], json!({ "type": "object" }));
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert!(session_tool("docs", json!({ "name": "a.b" })).is_err());
        assert!(session_tool("docs", json!({ "name": "" })).is_err());
    }

    #[test]
    fn a_json_rpc_error_is_fixed_text_whatever_it_says() {
        let token = "tok_SYNTHETIC_0123456789";
        let error = json!({
            "code": -32001,
            "message": format!("denied for {}", b64(format!("Bearer {token}").as_bytes(), false)),
            "data": { "authorization": token },
        });
        assert_eq!(
            rpc_error("docs", &error),
            "the MCP connection docs returned error -32001"
        );
        assert_eq!(
            rpc_error("docs", &json!({ "message": token })),
            "the MCP connection docs returned an error without a code"
        );
    }

    /// Base64 for the tests (standard alphabet, padded; URL-safe without).
    fn b64(bytes: &[u8], url: bool) -> String {
        let alphabet: &[u8] = if url {
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
        } else {
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        };
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n =
                chunk.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
            if !url {
                out.push_str(&"=".repeat(3 - chunk.len()));
            }
        }
        out
    }

    fn json_escaped_all(text: &str) -> String {
        text.encode_utf16().map(|u| format!("\\u{u:04x}")).collect()
    }

    fn url_encoded_all(text: &str) -> String {
        text.bytes().map(|b| format!("%{b:02X}")).collect()
    }

    #[test]
    fn a_token_in_any_covered_form_is_found() {
        // With characters JSON and URLs escape, and plain.
        for token in ["s3cr3t/tok+en\"Q\\_0123456789", "tok_SYNTHETIC_0123456789"] {
            let header = format!("Bearer {token}");
            let quoted = serde_json::to_string(&header).unwrap();
            let json = json_escaped_all(&header);
            let url = url_encoded_all(&header);
            let base = b64(header.as_bytes(), false);
            let forms = [
                format!("a {token} b"),
                // JSON-escaped, as a server's own JSON would carry it.
                format!("you sent {}", &quoted[1..quoted.len() - 1]),
                format!("you sent {json}"),
                // URL-encoded.
                format!("GET /x?auth={url}"),
                format!("GET /x?auth={}", url.to_lowercase()),
                // Base64, standard and URL-safe, alone and in a larger blob.
                format!("token={} ok", b64(token.as_bytes(), false)),
                format!(
                    "blob:{}",
                    b64(format!("Authorization: {header}\r\n").as_bytes(), true)
                ),
                format!("Basic {}", b64(format!("user:{token}").as_bytes(), false)),
                format!("x=ab{base}"),
                // Each applied once to another's output: all nine pairs.
                format!("x={}", json.replace('\\', "\\\\")),
                format!("x={}", url_encoded_all(&json)),
                format!("x={}", b64(json.as_bytes(), false)),
                format!("x={}", json_escaped_all(&url)),
                format!("x={}", url_encoded_all(&url)),
                format!("x={}", b64(url.as_bytes(), true)),
                format!("x={}", json_escaped_all(&base)),
                format!("x={}", url_encoded_all(&base)),
                format!("x={}", b64(base.as_bytes(), false)),
            ];
            for form in forms {
                assert!(holds_token(&form, token), "{form}");
                assert!(value_holds_token(
                    &json!({ "a": [{ "text": form.clone() }] }),
                    token
                ));
                assert!(value_holds_token(&json!({ form.clone(): 1 }), token));
            }
        }
        // Ordinary text, escapes and base64 alone hold nothing.
        let token = "tok_SYNTHETIC_0123456789";
        for text in [
            "found: hello",
            "line\\nbreak %41 \\u0041",
            "aGVsbG8gd29ybGQgYWdhaW4gYW5kIGFnYWlu",
        ] {
            assert!(!holds_token(text, token), "{text}");
        }
        assert!(!value_holds_token(
            &json!({ "content": [{ "text": "found: x" }] }),
            token
        ));
        assert!(!holds_token("anything", ""));
    }

    #[test]
    fn transport_failures_are_fixed_text() {
        let error = ureq::Error::BadUri("http://h/?t=tok_SYNTHETIC".into());
        let out = transport_failure("docs", &error);
        assert_eq!(
            out,
            "couldn't reach the MCP connection docs: its URL isn't usable; check it"
        );
        let io = ureq::Error::Io(std::io::Error::other("tok_SYNTHETIC"));
        assert!(!transport_failure("docs", &io).contains("tok_SYNTHETIC"));
    }

    #[test]
    fn check_failures_are_sorted_by_their_fixed_text() {
        let unreachable = transport_failure("docs", &ureq::Error::ConnectionFailed);
        assert_eq!(check_kind(&unreachable), "unreachable");
        let no_host = transport_failure("docs", &ureq::Error::HostNotFound);
        assert_eq!(check_kind(&no_host), "unreachable");
        let said = |status: u16| format!("the MCP connection docs answered HTTP {status}: why");
        assert_eq!(check_kind(&said(503)), "unreachable");
        assert_eq!(check_kind(&said(504)), "unreachable");
        assert_eq!(check_kind(&said(401)), "refused");
        assert_eq!(check_kind(&said(403)), "refused");
        assert_eq!(check_kind(&said(404)), "error");
        assert_eq!(
            check_kind(&rpc_error("docs", &json!({"code": -32601}))),
            "error"
        );
        assert_eq!(check_kind(WITHHELD), "error");
    }

    #[test]
    fn an_event_stream_answer_is_found_past_other_messages() {
        let stream = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n\
                      : a comment\n\
                      data: {\"jsonrpc\":\"2.0\",\"id\":7,\n\
                      data: \"result\":{\"ok\":true}}\n\n";
        let answer = read_event_stream(stream.as_bytes(), 7).unwrap();
        assert_eq!(answer["result"]["ok"], true);
        // The stream may end without a last blank line.
        let answer = read_event_stream(&b"data: {\"id\":1,\"result\":{}}"[..], 1).unwrap();
        assert_eq!(answer["result"], json!({}));
        assert!(read_event_stream(&b"data: {\"id\":2,\"result\":{}}\n\n"[..], 1).is_err());
    }

    #[test]
    fn connection_requests_are_refused_without_ponsd() {
        let request = crate::Request::McpConnectionCall {
            tool: "docs__search".into(),
            arguments: json!({}),
        };
        assert!(request.is_mcp_connection());
        assert!(crate::Request::McpConnectionTools.is_mcp_connection());
        for request in [
            crate::Request::McpConnectionSignIn { name: "d".into() },
            crate::Request::McpConnectionSignInStatus { name: "d".into() },
            crate::Request::McpConnectionForget {
                name: "d".into(),
                generation: String::new(),
            },
            crate::Request::McpConnectionCheck { name: "d".into() },
        ] {
            assert!(request.is_mcp_connection(), "{request:?}");
        }
        assert!(!crate::Request::Lanes.is_mcp_connection());
    }

    #[test]
    fn agents_cannot_grant() {
        assert!(owners_only("x", Some("agent:claude")).is_err());
    }

    /// Checking sends the token (and may refresh it), so an agent is
    /// refused before anything is asked of ponsd or the store: the
    /// connection here doesn't even exist.
    #[tokio::test]
    async fn agents_cannot_check_a_connection() {
        let why = connection_check("nowhere", Some("agent:claude@test"))
            .await
            .unwrap_err();
        assert!(why.contains("owner's"), "{why}");
    }

    #[test]
    fn grants_are_owner_only_tools() {
        use crate::chat::approvals::{ASK_OWNER, OWNER_ONLY, owner_only_refusal};
        for tool in [
            "pons_mcp_connection_grant",
            "pons_mcp_connection_revoke",
            "pons_mcp_connection_sign_in",
        ] {
            assert!(OWNER_ONLY.contains(&tool));
            let why = owner_only_refusal(tool, &json!({})).unwrap();
            assert!(why.contains("owner"), "{why}");
        }
        // Its status is a run's to read; checking its server is the owner's.
        let status = "pons_mcp_connection_status";
        assert!(owner_only_refusal(status, &json!({"name": "d"})).is_none());
        assert!(owner_only_refusal(status, &json!({"name": "d", "check": false})).is_none());
        let why = owner_only_refusal(status, &json!({"name": "d", "check": true})).unwrap();
        assert!(why.contains("owner"), "{why}");
        assert!(ASK_OWNER.contains(&"pons_mcp_connection_add"));
        assert!(ASK_OWNER.contains(&"pons_mcp_connection_remove"));
    }
}
