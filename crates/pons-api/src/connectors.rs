//! Connectors (L143): sign in to the MCP servers the owner's Claude Code
//! and Codex use, from Pons, instead of `claude` › `/mcp` › Authenticate in
//! a terminal. The configs are read by [`pons_core::connectors`]; this runs
//! the CLIs' own commands.
//!
//! - **Pons drives the CLIs, never their tokens.** Status is `claude mcp
//!   list` and `codex mcp list --json`; signing in and out is `claude mcp
//!   login|logout NAME` and `codex mcp login|logout NAME`; adding and
//!   removing is `claude mcp add --transport http -s user` / `claude mcp
//!   remove` and `codex mcp add --url` / `codex mcp remove`. Each CLI opens
//!   the browser, takes the loopback callback and stores the tokens where it
//!   reads them. Pons never reads, writes or stores an MCP token, and never
//!   touches Claude Code's `Claude Code-credentials` keychain item (it also
//!   holds the claude.ai login).
//! - **Signing in runs in `ponsd`** ([`Request::ConnectorSignIn`]), as the
//!   owner, outside any agent sandbox, with a time limit
//!   ([`sign_in_timeout`]) and a cancel. Only a person starts it: the
//!   desktop's Sign in button (on the Connectors page or on a chat's card)
//!   or `pons connector sign-in` in a terminal; refused inside chat and
//!   agent runs and for agent actors ([`owners_only`]).
//! - **The sign-in child's output is never kept.** It has the authorization
//!   URL, codes and maybe tokens: it's read into memory only to tell how
//!   the sign-in ended, in fixed words ([`pons_core::connectors::login_failure`]),
//!   then dropped. Not logged, not in an event, a reply or a chat. Other
//!   commands' errors also use fixed words, never excerpts from their output.
//! - **Agents ask, the owner signs in.** `pons_connector_signin` puts a
//!   "needs sign-in" card in the chat ([`crate::chat::connector_requests`]),
//!   like a secret request; the owner's click starts the sign-in, and the
//!   chat is told when it ends. Adding and removing change the owner's
//!   config: a run's `pons_connector_add`/`pons_connector_remove` asks the
//!   owner first (`ASK_OWNER`), and `pons connector add|rm` is refused
//!   inside runs.
//!
//! What this doesn't do: it trusts what the CLIs print about status, and a
//! server the CLIs have under a name Pons doesn't pass on (a claude.ai
//! connector like `claude.ai Figma`) is listed but signed in to only by
//! its exact listed name.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use pons_core::connectors::{self as core, Client, ConfiguredServer, ServerStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Request;

/// Why signing in isn't done without `ponsd`.
pub const NEEDS_PONSD: &str = "signing in to a connector runs in ponsd (so it outlives the app and isn't inside a chat), and ponsd isn't running; start it with `ponsd` or `pons daemon install`";

/// Why remote access can't use them.
pub const NOT_OVER_REMOTE: &str =
    "connectors are the owner's Claude Code and Codex settings on the host: not over remote access";

/// How long `mcp list` and the other short commands may take.
const SHORT: Duration = Duration::from_secs(30);
/// Output read from a CLI, at most (per stream).
const OUTPUT_CAP: usize = 256 * 1024;
/// Projects whose own servers a refresh checks, at most.
const PROJECTS_CHECKED: usize = 8;
/// Finished sign-ins remembered.
const KEEP_SIGN_INS: usize = 50;

/// How long a sign-in may wait for the browser: 10 minutes, or
/// `$PONS_CONNECTOR_SIGNIN_TIMEOUT_SECS`.
pub fn sign_in_timeout() -> Duration {
    std::env::var("PONS_CONNECTOR_SIGNIN_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(Duration::from_secs(600), Duration::from_secs)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------- what the list shows ----------

/// A server one of the CLIs has, with its status. Never a token, header,
/// env value or argument.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connector {
    #[serde(flatten)]
    pub server: ConfiguredServer,
    pub status: ServerStatus,
    /// The status in words.
    pub status_text: String,
    /// When its status was last checked (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// Whether Pons offers Sign in and Sign out (HTTP and SSE servers).
    pub can_sign_in: bool,
    /// Whether Pons offers Remove (user and local scope; a repo's
    /// `.mcp.json` is the repo's, and `other` isn't in a config).
    pub can_remove: bool,
}

/// Whether a CLI is installed here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    pub client: Client,
    pub label: String,
    pub installed: bool,
}

/// `pons connector list`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConnectorList {
    pub connectors: Vec<Connector>,
    pub clients: Vec<ClientInfo>,
    /// When the statuses were last refreshed (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// Sign-ins `ponsd` is running or ran lately (none without `ponsd`).
    #[serde(default)]
    pub sign_ins: Vec<SignIn>,
    /// What went wrong refreshing (fixed words only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// What adding, removing or signing out did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Changed {
    pub name: String,
    /// Per client: `ok` or why not.
    pub results: Vec<ClientResult>,
    /// The list after the change (statuses of the changed server refreshed).
    pub list: ConnectorList,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientResult {
    pub client: Client,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------- the status cache: `~/.pons/connectors-status.json` ----------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct CachedStatus {
    client: Client,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    status: ServerStatus,
    checked_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    #[serde(default)]
    checked_at: Option<i64>,
    #[serde(default)]
    statuses: Vec<CachedStatus>,
    #[serde(default)]
    errors: Vec<String>,
}

fn cache_path() -> PathBuf {
    pons_core::registry::pons_home().join("connectors-status.json")
}

fn read_cache() -> Cache {
    std::fs::read_to_string(cache_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn cache_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn write_cache(cache: &Cache) {
    let path = cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if let Ok(text) = serde_json::to_string_pretty(cache)
        && pons_platform::private::write(&tmp, text).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Put fresh statuses into the cache: those of `client` (and, when given,
/// only `name`) are replaced.
fn store_statuses(
    client: Option<Client>,
    name: Option<&str>,
    fresh: Vec<CachedStatus>,
    errors: Option<Vec<String>>,
) {
    let _guard = cache_lock().lock().unwrap_or_else(PoisonError::into_inner);
    let mut cache = read_cache();
    cache.statuses.retain(|s| {
        let replaced = client.is_none_or(|c| s.client == c) && name.is_none_or(|n| s.name == n);
        !replaced
    });
    cache.statuses.extend(fresh);
    if name.is_none() {
        cache.checked_at = Some(now());
    }
    if let Some(errors) = errors {
        cache.errors = errors;
    }
    write_cache(&cache);
}

// ---------- running the CLIs ----------

/// The CLI's file: `$PONS_CLAUDE` for Claude Code, else the one Pons finds
/// (PATH and the usual install folders; under the test guard, only fakes).
fn program(client: Client) -> Option<PathBuf> {
    match client {
        Client::Claude => std::env::var_os("PONS_CLAUDE")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| crate::agent_options::find("claude")),
        Client::Codex => crate::agent_options::find("codex"),
    }
}

fn not_installed(client: Client) -> String {
    format!(
        "{} isn't installed on this computer (no `{}` found)",
        client.label(),
        client.as_str()
    )
}

/// A command for `client`: never in a sandbox, nothing of a chat's or
/// agent's in its environment, its standard input closed and its output
/// piped to Pons (never inherited).
fn command(client: Client, args: &[&str], cwd: Option<&Path>) -> Result<Command, String> {
    let program = program(client).ok_or_else(|| not_installed(client))?;
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("CLAUDECODE");
    pons_platform::run_env::clear(&mut cmd);
    let dir = cwd
        .filter(|d| d.is_dir())
        .map(Path::to_path_buf)
        .or_else(pons_platform::home_dir)
        .unwrap_or_else(std::env::temp_dir);
    cmd.current_dir(dir);
    pons_platform::process::no_window(&mut cmd);
    crate::agent_guard::check_command(&cmd, program.as_os_str())?;
    Ok(cmd)
}

/// A pipe being read into memory, up to [`OUTPUT_CAP`], in a thread of its
/// own.
struct Drained {
    buf: Arc<Mutex<Vec<u8>>>,
    /// Tells the reader to stop once the pipe has nothing more to give.
    stop: Arc<AtomicBool>,
    /// The pipe doesn't block, so the reader can always be told to stop.
    nonblocking: bool,
    reader: Option<std::thread::JoinHandle<()>>,
}

/// A command's output pipe.
trait Pipe: Read + Send + 'static {
    /// Make reads return at once when there's nothing to read (Unix), so a
    /// reader isn't stuck on a pipe something else still holds open.
    fn set_nonblocking(&self) -> bool;
}

#[cfg(unix)]
fn nonblocking_fd(fd: std::os::fd::RawFd) -> bool {
    // SAFETY: an open descriptor this process owns; flags only.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    }
}

impl Pipe for std::process::ChildStdout {
    fn set_nonblocking(&self) -> bool {
        #[cfg(unix)]
        {
            nonblocking_fd(std::os::fd::AsRawFd::as_raw_fd(self))
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

impl Pipe for std::process::ChildStderr {
    fn set_nonblocking(&self) -> bool {
        #[cfg(unix)]
        {
            nonblocking_fd(std::os::fd::AsRawFd::as_raw_fd(self))
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

impl Pipe for pons_platform::process::PtyOutput {
    fn set_nonblocking(&self) -> bool {
        // The platform helper makes this nonblocking before spawning.
        true
    }
}

fn drain(pipe: Option<impl Pipe>) -> Drained {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let nonblocking = pipe.as_ref().is_some_and(|p| p.set_nonblocking());
    let reader = pipe.map(|mut pipe| {
        let out = buf.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
                        let room = OUTPUT_CAP.saturating_sub(out.len());
                        out.extend_from_slice(&chunk[..n.min(room)]);
                        // A writer outside the group could keep producing
                        // bytes forever. Stopping must also bound that case.
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            // The pipe closes here.
        })
    });
    Drained {
        buf,
        stop,
        nonblocking,
        reader,
    }
}

/// What was read, once the pipe closed (or after a second: something that
/// left the command's process group may hold it open). The reader is
/// joined either way, so no thread is left holding the pipe; on Unix it's
/// told to stop, and on Windows the whole job has been ended, which closes
/// the pipe. Read only by the caller, to parse.
fn take(drained: &mut Drained) -> String {
    let deadline = Instant::now() + Duration::from_secs(1);
    if let Some(reader) = drained.reader.take() {
        while !reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        drained.stop.store(true, Ordering::SeqCst);
        if reader.is_finished() || drained.nonblocking {
            let _ = reader.join();
        }
        // Otherwise (a pipe that blocks, still held by something outside
        // the job) joining could wait forever: it ends with its pipe.
    }
    let bytes = std::mem::take(&mut *drained.buf.lock().unwrap_or_else(PoisonError::into_inner));
    String::from_utf8_lossy(&bytes).into_owned()
}

/// End whatever the command started that's still running: its whole
/// process group (Unix) or job (Windows), whether the command exited by
/// itself or not. What the CLI started in its own group is the CLI's, not
/// the owner's: on macOS the browser is opened through `open`, so it runs
/// under launchd and isn't in the group; on Linux a browser a CLI starts
/// without detaching it (Claude Code's opener detaches it) would end too.
fn end_tree(tree: &mut pons_platform::process::Tree) {
    // An error means part of it may still run; nothing more can be done
    // here, and its output pipes are still let go by [`take`].
    let _ = tree.kill();
}

/// How a short command ended. Its output is for parsing here only.
struct Ran {
    ok: bool,
    code: Option<i32>,
    stdout: String,
}

impl Ran {
    /// Why it failed, without copying any CLI output. A token need not
    /// resemble a token, so heuristic redaction isn't a safe boundary.
    fn why(&self, client: Client, what: &str) -> String {
        let code = self
            .code
            .map_or_else(|| "it was stopped".to_owned(), |c| format!("exit {c}"));
        format!("{} couldn't {what} ({code})", client.label())
    }
}

/// Run a short command to its end (or [`SHORT`]).
fn run(client: Client, args: &[&str], cwd: Option<&Path>) -> Result<Ran, String> {
    let mut cmd = command(client, args, cwd)?;
    let mut tree = pons_platform::process::Tree::spawn(&mut cmd)
        .map_err(|e| format!("couldn't start {}: {e}", client.label()))?;
    let mut stdout = drain(tree.child_mut().stdout.take());
    let mut stderr = drain(tree.child_mut().stderr.take());
    let start = Instant::now();
    let status = loop {
        match tree.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < SHORT => std::thread::sleep(Duration::from_millis(20)),
            _ => break None,
        }
    };
    // Ended or not, nothing it started outlives it.
    end_tree(&mut tree);
    drop(take(&mut stderr));
    Ok(Ran {
        ok: status.is_some_and(|s| s.success()),
        code: status.and_then(|s| s.code()),
        stdout: take(&mut stdout),
    })
}

// ---------- listing ----------

fn registered_repos() -> Vec<PathBuf> {
    pons_core::registry::list()
        .map(|repos| repos.into_iter().map(|r| PathBuf::from(r.path)).collect())
        .unwrap_or_default()
}

fn connector(server: ConfiguredServer, cache: &[CachedStatus]) -> Connector {
    let cached = cache.iter().find(|s| {
        s.client == server.client && s.name == server.name && s.project == server.project
    });
    let status = if !server.enabled {
        ServerStatus::Disabled
    } else {
        cached.map_or(ServerStatus::Unknown, |s| s.status)
    };
    let can_sign_in = matches!(server.transport.as_str(), "http" | "sse")
        || (server.scope == "other" && server.client == Client::Claude);
    let can_remove = matches!(server.scope.as_str(), "user" | "local");
    Connector {
        status_text: status.text().to_owned(),
        checked_at: cached.map(|s| s.checked_at),
        status,
        can_sign_in,
        can_remove,
        server,
    }
}

/// Servers only `mcp list` knows (claude.ai connectors, plugins'), from
/// the cache, as `other`.
fn listed_only(configured: &[ConfiguredServer], cache: &[CachedStatus]) -> Vec<ConfiguredServer> {
    cache
        .iter()
        .filter(|s| s.project.is_none())
        .filter(|s| {
            !configured
                .iter()
                .any(|c| c.client == s.client && c.name == s.name)
        })
        .map(|s| ConfiguredServer {
            name: s.name.clone(),
            client: s.client,
            scope: "other".to_owned(),
            project: None,
            transport: "unknown".to_owned(),
            url: None,
            command: None,
            enabled: true,
        })
        .collect()
}

/// Every server both CLIs have, with the statuses last checked; `refresh`
/// checks them now (`claude mcp list` takes a few seconds: it connects to
/// each server). `sign_ins` are `ponsd`'s.
pub fn list_local(refresh: bool) -> ConnectorList {
    let repos = registered_repos();
    let configured = core::configured(&repos);
    if refresh {
        refresh_statuses(&configured, None, None);
    }
    let cache = read_cache();
    let mut servers = configured.clone();
    servers.extend(listed_only(&configured, &cache.statuses));
    let mut connectors: Vec<Connector> = servers
        .into_iter()
        .map(|s| connector(s, &cache.statuses))
        .collect();
    connectors.sort_by(|a, b| {
        (scope_rank(&a.server.scope), &a.server.name, a.server.client).cmp(&(
            scope_rank(&b.server.scope),
            &b.server.name,
            b.server.client,
        ))
    });
    ConnectorList {
        connectors,
        clients: Client::ALL
            .iter()
            .map(|&c| ClientInfo {
                client: c,
                label: c.label().to_owned(),
                installed: program(c).is_some(),
            })
            .collect(),
        checked_at: cache.checked_at,
        sign_ins: sign_ins(),
        errors: cache.errors,
    }
}

fn scope_rank(scope: &str) -> u8 {
    match scope {
        "user" => 0,
        "other" => 1,
        "local" => 2,
        _ => 3,
    }
}

/// A thread running one `mcp list`.
type StatusJob = std::thread::JoinHandle<Result<Vec<CachedStatus>, String>>;

/// Check statuses with the CLIs' `mcp list` and store them: every client's
/// (or `only`'s), every server's (or `name`'s).
fn refresh_statuses(configured: &[ConfiguredServer], only: Option<Client>, name: Option<&str>) {
    let mut jobs: Vec<StatusJob> = Vec::new();
    if only.is_none_or(|c| c == Client::Claude) && program(Client::Claude).is_some() {
        // Claude Code's local and project servers show in their project.
        let mut projects: Vec<String> = configured
            .iter()
            .filter(|s| s.client == Client::Claude && name.is_none_or(|n| s.name == n))
            .filter_map(|s| s.project.clone())
            .collect();
        projects.sort();
        projects.dedup();
        projects.truncate(PROJECTS_CHECKED);
        let mut places: Vec<Option<String>> = vec![None];
        places.extend(projects.into_iter().map(Some));
        for place in places {
            let configured = configured.to_vec();
            jobs.push(std::thread::spawn(move || {
                claude_statuses(&configured, place.as_deref())
            }));
        }
    }
    if only.is_none_or(|c| c == Client::Codex) && program(Client::Codex).is_some() {
        jobs.push(std::thread::spawn(codex_statuses));
    }
    let mut fresh = Vec::new();
    let mut errors = Vec::new();
    for job in jobs {
        match job.join() {
            Ok(Ok(statuses)) => fresh.extend(statuses),
            Ok(Err(e)) => errors.push(e),
            Err(_) => errors.push("checking a CLI's servers failed".into()),
        }
    }
    let fresh: Vec<CachedStatus> = fresh
        .into_iter()
        .filter(|s| name.is_none_or(|n| s.name == n))
        .collect();
    // One client checked: keep the other's errors.
    let errors = if only.is_none() && name.is_none() {
        Some(errors)
    } else {
        None
    };
    store_statuses(only, name, fresh, errors);
}

/// `claude mcp list`, in `project` (or the home folder).
fn claude_statuses(
    configured: &[ConfiguredServer],
    project: Option<&str>,
) -> Result<Vec<CachedStatus>, String> {
    let ran = run(Client::Claude, &["mcp", "list"], project.map(Path::new))?;
    if !ran.ok && ran.stdout.trim().is_empty() {
        return Err(ran.why(Client::Claude, "list its MCP servers"));
    }
    let at = now();
    Ok(core::parse_claude_list(&ran.stdout)
        .into_iter()
        .filter_map(|(name, status)| {
            // In a project, only that project's own servers are its.
            let project = match project {
                None => None,
                Some(p) => configured
                    .iter()
                    .find(|s| {
                        s.client == Client::Claude
                            && s.name == name
                            && s.project.as_deref() == Some(p)
                    })?
                    .project
                    .clone(),
            };
            Some(CachedStatus {
                client: Client::Claude,
                name,
                project,
                status,
                checked_at: at,
            })
        })
        .collect())
}

/// `codex mcp list --json`.
fn codex_statuses() -> Result<Vec<CachedStatus>, String> {
    let ran = run(Client::Codex, &["mcp", "list", "--json"], None)?;
    let parsed = core::parse_codex_list(&ran.stdout);
    let Some(parsed) = parsed.filter(|_| ran.ok) else {
        return Err(ran.why(Client::Codex, "list its MCP servers"));
    };
    let at = now();
    Ok(parsed
        .into_iter()
        .map(|s| CachedStatus {
            client: Client::Codex,
            name: s.name,
            project: None,
            status: s.status,
            checked_at: at,
        })
        .collect())
}

/// Which server a request or a chat's card means: a CLI's, in a scope and,
/// for `local` and `project` scope, a project. A name alone needn't say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRef {
    pub client: Client,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl ServerRef {
    fn of(server: &ConfiguredServer) -> Self {
        Self {
            client: server.client,
            scope: server.scope.clone(),
            project: server.project.clone(),
        }
    }
}

/// Where a server is, in words: `user`, `local in /work/app`.
fn place(server: &ConfiguredServer) -> String {
    match &server.project {
        Some(p) => format!("{} in {p}", server.scope),
        None => server.scope.clone(),
    }
}

/// The server a request names: the one configured (or listed) for
/// `client` with that name, in `scope` and `project` when given. Pons only
/// acts on servers the CLIs have, and never picks one of several: a name
/// that matches more than one is refused, with where each is.
fn find_server(
    list: &ConnectorList,
    client: Client,
    name: &str,
    scope: Option<&str>,
    project: Option<&str>,
) -> Result<Connector, String> {
    let found: Vec<&Connector> = list
        .connectors
        .iter()
        .filter(|c| c.server.client == client && c.server.name == name)
        .filter(|c| scope.is_none_or(|s| c.server.scope == s))
        .filter(|c| project.is_none_or(|p| c.server.project.as_deref() == Some(p)))
        .collect();
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!(
            "{} has no MCP server named {name:?}{}{}",
            client.label(),
            scope.map(|s| format!(" in {s} scope")).unwrap_or_default(),
            project.map(|p| format!(" in {p}")).unwrap_or_default()
        )),
        many => Err(format!(
            "{} has {} MCP servers named {name:?} ({}): say which with its scope (and project)",
            client.label(),
            many.len(),
            many.iter()
                .map(|c| place(&c.server))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Claude Code's `mcp login` and `mcp logout` take a name only, and in a
/// folder a name means its local server first, then the project's
/// (`.mcp.json`), then the user's. Refuse a server another one of that
/// name hides in the folder the command runs in, rather than act on that
/// other one. Codex has one config, where a name is one server.
fn check_name_reaches(list: &ConnectorList, target: &Connector) -> Result<(), String> {
    if target.server.client != Client::Claude {
        return Ok(());
    }
    let home = pons_platform::home_dir().map(|h| h.to_string_lossy().into_owned());
    let folder = target.server.project.clone().or(home);
    let rank = |s: &ConfiguredServer| match s.scope.as_str() {
        "local" | "project" if s.project.is_none() || s.project != folder => None,
        "local" => Some(0),
        "project" => Some(1),
        "user" => Some(2),
        _ => Some(3),
    };
    let Some(mine) = rank(&target.server) else {
        return Ok(());
    };
    let hiding = list.connectors.iter().find(|c| {
        c.server.client == Client::Claude
            && c.server.name == target.server.name
            && rank(&c.server).is_some_and(|r| r < mine)
    });
    match hiding {
        Some(c) => Err(format!(
            "Claude Code signs in and out by name only, and there {:?} is its {} server, not this {} one: sign in to that one, or rename one of them",
            target.server.name,
            place(&c.server),
            place(&target.server)
        )),
        None => Ok(()),
    }
}

/// A name taken from a request: one the CLIs have (checked by
/// [`find_server`]), and never an option.
fn check_listed_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name.starts_with('-')
        || name.len() > 128
        || name.chars().any(char::is_control)
    {
        return Err(format!("{name:?} isn't a server name"));
    }
    Ok(())
}

/// The clients a request names (default: every installed one).
fn clients_of(names: &[String]) -> Result<Vec<Client>, String> {
    if names.is_empty() {
        return Ok(Client::ALL
            .into_iter()
            .filter(|&c| program(c).is_some())
            .collect());
    }
    let mut out: Vec<Client> = names
        .iter()
        .map(|n| Client::parse(n))
        .collect::<Result<_, _>>()?;
    out.sort();
    out.dedup();
    Ok(out)
}

// ---------- adding, removing, signing out ----------

/// Add an HTTP server by URL to each client's user config.
pub fn add_local(name: &str, url: &str, clients: &[String]) -> Result<Changed, String> {
    let name = name.trim();
    let url = url.trim();
    core::check_name(name)?;
    core::check_url(url)?;
    let clients = clients_of(clients)?;
    if clients.is_empty() {
        return Err("neither Claude Code nor Codex is installed on this computer".into());
    }
    let mut results = Vec::new();
    for client in &clients {
        let args: Vec<&str> = match client {
            Client::Claude => vec![
                "mcp",
                "add",
                "--transport",
                "http",
                "--scope",
                "user",
                name,
                url,
            ],
            Client::Codex => vec!["mcp", "add", name, "--url", url],
        };
        results.push(result(*client, run(*client, &args, None), "add the server"));
    }
    refresh_one(name);
    Ok(Changed {
        name: name.to_owned(),
        results,
        list: list_local(false),
    })
}

fn result(client: Client, ran: Result<Ran, String>, what: &str) -> ClientResult {
    match ran {
        Ok(ran) if ran.ok => ClientResult {
            client,
            ok: true,
            error: None,
        },
        Ok(ran) => ClientResult {
            client,
            ok: false,
            error: Some(ran.why(client, what)),
        },
        Err(e) => ClientResult {
            client,
            ok: false,
            error: Some(e),
        },
    }
}

/// Re-check one server's status with every client (in the background of
/// nothing: a few seconds).
fn refresh_one(name: &str) {
    let configured = core::configured(&registered_repos());
    refresh_statuses(&configured, None, Some(name));
}

/// Remove a server from a client's config (its scope, and for a local one
/// its project), or from every client that has it in user or local scope.
/// A client with more than one server by that name (in `scope` and
/// `project`, when given) is refused, not guessed.
pub fn remove_local(
    name: &str,
    client: Option<&str>,
    scope: Option<&str>,
    project: Option<&str>,
) -> Result<Changed, String> {
    check_listed_name(name)?;
    let list = list_local(false);
    let clients = match client {
        Some(c) => vec![Client::parse(c)?],
        None => Client::ALL.to_vec(),
    };
    let mut targets: Vec<Connector> = Vec::new();
    for &c in &clients {
        let has = list.connectors.iter().any(|s| {
            s.server.client == c
                && s.server.name == name
                && scope.is_none_or(|sc| s.server.scope == sc)
                && project.is_none_or(|p| s.server.project.as_deref() == Some(p))
        });
        if has {
            targets.push(find_server(&list, c, name, scope, project)?);
        }
    }
    targets.retain(|c| c.can_remove);
    if targets.is_empty() {
        return Err(format!(
            "no MCP server named {name:?} that Pons can remove (user or local scope){}",
            client.map(|c| format!(" for {c}")).unwrap_or_default()
        ));
    }
    let mut results = Vec::new();
    for target in &targets {
        let client = target.server.client;
        let ran = match client {
            Client::Claude => run(
                client,
                &["mcp", "remove", "--scope", &target.server.scope, name],
                target.server.project.as_deref().map(Path::new),
            ),
            Client::Codex => run(client, &["mcp", "remove", name], None),
        };
        results.push(result(client, ran, "remove the server"));
    }
    refresh_one(name);
    Ok(Changed {
        name: name.to_owned(),
        results,
        list: list_local(false),
    })
}

/// Sign out of a server: the CLI deletes its stored sign-in.
pub fn sign_out_local(
    name: &str,
    client: &str,
    scope: Option<&str>,
    project: Option<&str>,
) -> Result<Changed, String> {
    check_listed_name(name)?;
    let client = Client::parse(client)?;
    let list = list_local(false);
    let server = find_server(&list, client, name, scope, project)?;
    check_name_reaches(&list, &server)?;
    let ran = run(
        client,
        &["mcp", "logout", name],
        server.server.project.as_deref().map(Path::new),
    );
    let results = vec![result(client, ran, "sign out")];
    let configured = core::configured(&registered_repos());
    refresh_statuses(&configured, Some(client), Some(name));
    Ok(Changed {
        name: name.to_owned(),
        results,
        list: list_local(false),
    })
}

// ---------- signing in (in ponsd) ----------

/// Where a sign-in stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    /// The CLI is waiting for the browser.
    Running,
    SignedIn,
    Failed,
    Cancelled,
    TimedOut,
}

/// A sign-in `ponsd` started. Fixed words only: nothing the CLI printed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignIn {
    pub id: u64,
    pub client: Client,
    pub name: String,
    /// The server's scope (`user`, `local`, `project`, `other`).
    #[serde(default)]
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub state: SignInState,
    /// Unix ms.
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    /// Why it didn't work, in fixed words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The chat card it answers, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// The person who started it.
    pub by: String,
}

/// How a sign-in's child ended.
enum Ended {
    /// It exited; whether it succeeded.
    Exited(bool),
    Cancelled,
    TimedOut,
}

struct Running {
    info: SignIn,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct SignIns {
    last_id: u64,
    all: Vec<Running>,
}

fn registry() -> &'static Mutex<SignIns> {
    static SIGN_INS: OnceLock<Mutex<SignIns>> = OnceLock::new();
    SIGN_INS.get_or_init(Mutex::default)
}

/// The sign-ins this process ran lately, newest first.
pub fn sign_ins() -> Vec<SignIn> {
    let reg = registry().lock().unwrap_or_else(PoisonError::into_inner);
    reg.all.iter().rev().map(|r| r.info.clone()).collect()
}

/// What `ponsd` does when a sign-in ends: an event for the apps, and the
/// chat whose card it answered woken to hear about it.
pub struct Hooks {
    pub emit: fn(Value),
    pub wake: Box<dyn Fn(&Path) + Send + Sync>,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// Set by `ponsd` at start.
pub fn set_hooks(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

fn emit(sign_in: &SignIn) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.emit)(serde_json::json!({
            "type": "connector",
            "event": "sign_in",
            "sign_in": sign_in,
        }));
    }
}

/// Start signing in to a server, in `ponsd`: the CLI opens the owner's
/// browser and waits for the callback; poll [`sign_ins`] (or the list).
/// One already running for the same server is returned as it is.
pub fn sign_in_start(
    name: &str,
    client: &str,
    scope: Option<&str>,
    project: Option<&str>,
    request: Option<u64>,
    by: &str,
) -> Result<SignIn, String> {
    check_listed_name(name)?;
    let client = Client::parse(client)?;
    let list = list_local(false);
    let server = find_server(&list, client, name, scope, project)?;
    check_name_reaches(&list, &server)?;
    if !server.can_sign_in {
        return Err(format!(
            "{name} is a {} server: it doesn't sign in in the browser",
            server.server.transport
        ));
    }
    let project = server.server.project.clone();
    let scope = server.server.scope.clone();
    let mut reg = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(running) = reg.all.iter_mut().find(|r| {
        r.info.state == SignInState::Running
            && r.info.client == client
            && r.info.name == name
            && r.info.scope == scope
            && r.info.project == project
    }) {
        if running.info.request.is_none() {
            running.info.request = request;
        }
        return Ok(running.info.clone());
    }
    let mut cmd = command(
        client,
        &["mcp", "login", name],
        project.as_deref().map(Path::new),
    )?;
    // Claude Code refuses login unless stdin is a terminal. The private
    // PTY stays open but unanswered; only the CLI handles the browser and
    // callback. Codex's browser login works with pipes (0.159).
    let (mut tree, terminal) = if client == Client::Claude {
        let (tree, output) = pons_platform::process::Tree::spawn_pty(cmd)
            .map_err(|_| "Claude Code couldn't start sign-in (terminal unavailable)".to_owned())?;
        (tree, Some(output))
    } else {
        let tree = pons_platform::process::Tree::spawn(&mut cmd)
            .map_err(|_| "Codex couldn't start sign-in".to_owned())?;
        (tree, None)
    };
    let mut stdout = if let Some(terminal) = terminal {
        drain(Some(terminal))
    } else {
        drain(tree.child_mut().stdout.take())
    };
    let mut stderr = drain(tree.child_mut().stderr.take());
    reg.last_id += 1;
    let info = SignIn {
        id: reg.last_id,
        client,
        name: name.to_owned(),
        scope,
        project,
        state: SignInState::Running,
        started_at: now(),
        finished_at: None,
        error: None,
        request,
        by: by.to_owned(),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    reg.all.push(Running {
        info: info.clone(),
        cancel: cancel.clone(),
    });
    let excess = reg.all.len().saturating_sub(KEEP_SIGN_INS);
    if excess > 0 {
        let mut dropped = 0;
        reg.all.retain(|r| {
            let drop = dropped < excess && r.info.state != SignInState::Running;
            dropped += usize::from(drop);
            !drop
        });
    }
    drop(reg);
    emit(&info);
    let id = info.id;
    let timeout = sign_in_timeout();
    std::thread::spawn(move || {
        let start = Instant::now();
        let ended = loop {
            if cancel.load(Ordering::SeqCst) {
                break Ended::Cancelled;
            }
            match tree.try_wait() {
                Ok(Some(status)) => break Ended::Exited(status.success()),
                Ok(None) if start.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => break Ended::TimedOut,
            }
        };
        // However it ended (signed in too), end what the CLI left running in
        // its group, then let go of its output: only then is it over.
        end_tree(&mut tree);
        // Read only to tell how it ended; dropped here.
        let mut output = take(&mut stdout);
        output.push('\n');
        output.push_str(&take(&mut stderr));
        let (state, error) = match ended {
            Ended::Exited(true) => (SignInState::SignedIn, None),
            Ended::Exited(false) => (
                SignInState::Failed,
                Some(
                    // Unrecognised: it may have failed before or after the
                    // browser step, so claim neither.
                    core::login_failure(&output)
                        .unwrap_or("the CLI's sign-in didn't finish")
                        .to_owned(),
                ),
            ),
            Ended::Cancelled => (SignInState::Cancelled, Some("cancelled".to_owned())),
            Ended::TimedOut => (
                SignInState::TimedOut,
                Some("nobody finished signing in in the browser in time".to_owned()),
            ),
        };
        drop(output);
        finish(id, state, error);
    });
    Ok(info)
}

/// A sign-in ended: check the server's status again, answer its card,
/// then record it and tell the apps. In that order, so whoever sees it
/// ended sees the status and the card as they are now.
fn finish(id: u64, state: SignInState, error: Option<String>) {
    let Some(mut info) = registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .all
        .iter()
        .find(|r| r.info.id == id)
        .map(|r| r.info.clone())
    else {
        return;
    };
    info.state = state;
    info.error = error;
    info.finished_at = Some(now());
    let configured = core::configured(&registered_repos());
    refresh_statuses(&configured, Some(info.client), Some(&info.name));
    // The card it was started from (or one given while it ran).
    let request = registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .all
        .iter()
        .find(|r| r.info.id == id)
        .and_then(|r| r.info.request);
    info.request = request;
    let wake = request
        .and_then(|request| crate::chat::connector_requests::settle(request, &info).ok())
        .flatten();
    if let Some(r) = registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .all
        .iter_mut()
        .find(|r| r.info.id == id)
    {
        r.info = info.clone();
    }
    if let (Some(root), Some(hooks)) = (wake, HOOKS.get()) {
        (hooks.wake)(&root);
    }
    emit(&info);
}

/// Stop a running sign-in: `client`'s for `name`, in `scope` and
/// `project` when given. More than one running that match is refused.
pub fn sign_in_cancel(
    name: &str,
    client: &str,
    scope: Option<&str>,
    project: Option<&str>,
) -> Result<SignIn, String> {
    let client = Client::parse(client)?;
    let reg = registry().lock().unwrap_or_else(PoisonError::into_inner);
    let running: Vec<&Running> = reg
        .all
        .iter()
        .filter(|r| {
            r.info.state == SignInState::Running
                && r.info.client == client
                && r.info.name == name
                && scope.is_none_or(|s| r.info.scope == s)
                && project.is_none_or(|p| r.info.project.as_deref() == Some(p))
        })
        .collect();
    let running = match running.as_slice() {
        [one] => *one,
        [] => {
            return Err(format!(
                "no sign-in to {name} for {} to cancel",
                client.label()
            ));
        }
        many => {
            return Err(format!(
                "{} sign-ins to {name} for {} are running ({}): say which with its scope (and project)",
                many.len(),
                client.label(),
                many.iter()
                    .map(|r| match &r.info.project {
                        Some(p) => format!("{} in {p}", r.info.scope),
                        None => r.info.scope.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    };
    running.cancel.store(true, Ordering::SeqCst);
    Ok(running.info.clone())
}

// ---------- requests ----------

/// Signing in and out are the owner's: refused inside a run (the same
/// check secret fills and decision answers make: `PONS_CHAT`, `PONS_LANE`
/// or an agent `PONS_ACTOR` in this process's environment) and for an
/// agent actor, before anything is sent.
fn owners_only(what: &str, by: &str) -> Result<(), String> {
    if by.trim().starts_with("agent:") {
        return Err(format!(
            "{what} is the owner's; refused for {} (an agent asks with pons_connector_signin, which shows the owner a card)",
            by.trim()
        ));
    }
    crate::chat::approvals::refuse_owner_only_in_runs(what)
}

/// The person a sign-in, cancel or sign-out is for, as ponsd takes it:
/// named (`human:<name>`), never assumed. A caller that leaves it out isn't
/// the owner, and an agent isn't a person. What a same-user program claims
/// can't be checked here (L130).
fn person(by: Option<&str>, what: &str) -> Result<String, String> {
    let Some(by) = by.map(str::trim).filter(|b| !b.is_empty()) else {
        return Err(format!(
            "say who is {what} (by: human:<name>); Pons doesn't assume it's the owner"
        ));
    };
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "{what} is the owner's, not {by}'s (an agent asks with pons_connector_signin, which shows the owner a card)"
        ));
    }
    Ok(by.to_owned())
}

fn json<T: Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// A connector request, in `ponsd` (`in_ponsd`) or in this process. Signing
/// in and cancelling need `ponsd`, which outlives whoever asked.
pub fn serve(request: Request, in_ponsd: bool) -> Result<Value, String> {
    match request {
        Request::Connectors { refresh } => json(&list_local(refresh)),
        Request::ConnectorAdd { name, url, clients } => json(&add_local(&name, &url, &clients)?),
        Request::ConnectorRemove {
            name,
            client,
            scope,
            project,
        } => json(&remove_local(
            &name,
            client.as_deref(),
            scope.as_deref(),
            project.as_deref(),
        )?),
        Request::ConnectorSignOut {
            name,
            client,
            scope,
            project,
            by,
        } => {
            person(by.as_deref(), "signing out of a connector")?;
            json(&sign_out_local(
                &name,
                &client,
                scope.as_deref(),
                project.as_deref(),
            )?)
        }
        Request::ConnectorSignIn { .. } | Request::ConnectorSignInCancel { .. } if !in_ponsd => {
            Err(NEEDS_PONSD.into())
        }
        Request::ConnectorSignIn {
            name,
            client,
            scope,
            project,
            request,
            by,
        } => {
            let by = person(by.as_deref(), "signing in to a connector")?;
            let parsed = Client::parse(&client)?;
            if let Some(id) = request {
                crate::chat::connector_requests::check_open(
                    id,
                    &name,
                    parsed,
                    scope.as_deref(),
                    project.as_deref(),
                )?;
            }
            json(&sign_in_start(
                &name,
                &client,
                scope.as_deref(),
                project.as_deref(),
                request,
                &by,
            )?)
        }
        Request::ConnectorSignInCancel {
            name,
            client,
            scope,
            project,
            by,
        } => {
            person(by.as_deref(), "cancelling a connector sign-in")?;
            json(&sign_in_cancel(
                &name,
                &client,
                scope.as_deref(),
                project.as_deref(),
            )?)
        }
        other => Err(format!("not a connector request: {other:?}")),
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| e.to_string())
}

async fn ask(request: Request) -> Result<Value, String> {
    crate::dispatch(Path::new("/"), request).await
}

/// `pons connector list`.
pub async fn list(refresh: bool) -> Result<ConnectorList, String> {
    decode(ask(Request::Connectors { refresh }).await?)
}

/// `pons connector add`: the caller checks it may (a run asks the owner).
pub async fn add(name: &str, url: &str, clients: Vec<String>) -> Result<Changed, String> {
    decode(
        ask(Request::ConnectorAdd {
            name: name.to_owned(),
            url: url.to_owned(),
            clients,
        })
        .await?,
    )
}

/// `pons connector rm`: the caller checks it may (a run asks the owner).
pub async fn remove(
    name: &str,
    client: Option<String>,
    scope: Option<String>,
    project: Option<String>,
) -> Result<Changed, String> {
    decode(
        ask(Request::ConnectorRemove {
            name: name.to_owned(),
            client,
            scope,
            project,
        })
        .await?,
    )
}

/// Which server, for signing in, cancelling and signing out: a client's
/// name, in a scope and project when given.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub name: String,
    pub client: String,
    pub scope: Option<String>,
    pub project: Option<String>,
}

/// Start signing in, as the person `by` (`human:<name>`; `ponsd` runs it).
pub async fn sign_in(target: Target, request: Option<u64>, by: &str) -> Result<SignIn, String> {
    owners_only("signing in to a connector", by)?;
    decode(
        ask(Request::ConnectorSignIn {
            name: target.name,
            client: target.client,
            scope: target.scope,
            project: target.project,
            request,
            by: Some(by.to_owned()),
        })
        .await?,
    )
}

/// Stop a sign-in `ponsd` is running, as the person `by`.
pub async fn cancel(target: Target, by: &str) -> Result<SignIn, String> {
    owners_only("cancelling a connector sign-in", by)?;
    decode(
        ask(Request::ConnectorSignInCancel {
            name: target.name,
            client: target.client,
            scope: target.scope,
            project: target.project,
            by: Some(by.to_owned()),
        })
        .await?,
    )
}

/// Sign out of a server, as the person `by`.
pub async fn sign_out(target: Target, by: &str) -> Result<Changed, String> {
    owners_only("signing out of a connector", by)?;
    decode(
        ask(Request::ConnectorSignOut {
            name: target.name,
            client: target.client,
            scope: target.scope,
            project: target.project,
            by: Some(by.to_owned()),
        })
        .await?,
    )
}

fn same_folder(stored: &str, folder: &Path) -> bool {
    let canon = |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    Path::new(stored) == folder || canon(Path::new(stored)) == canon(folder)
}

/// The server each CLI means by `name` in `folder` (a chat's project):
/// Claude Code's local server there first, then the project's, then the
/// user's (or a listed-only one); Codex's one config. `None` when that CLI
/// has no such server signing in in the browser that the folder sees.
fn server_in(list: &ConnectorList, client: Client, name: &str, folder: &Path) -> Option<ServerRef> {
    let rank = |s: &ConfiguredServer| match s.scope.as_str() {
        "local" | "project" => s
            .project
            .as_deref()
            .filter(|p| same_folder(p, folder))
            .map(|_| if s.scope == "local" { 0 } else { 1 }),
        "user" => Some(2),
        _ => Some(3),
    };
    list.connectors
        .iter()
        .filter(|c| c.server.client == client && c.server.name == name)
        .filter_map(|c| rank(&c.server).map(|r| (r, c)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, c)| c)
        .filter(|c| c.can_sign_in)
        .map(|c| ServerRef::of(&c.server))
}

/// The servers a chat's card names for `name`: for each client that has
/// it (or each of `clients`, checked against those), the one that CLI
/// means in the chat's folder `folder`, with its scope and project, so the
/// card's Sign in acts on exactly that one. An error when none has it.
pub fn servers_for_card(
    name: &str,
    clients: &[String],
    folder: &Path,
) -> Result<Vec<ServerRef>, String> {
    check_listed_name(name)?;
    let list = list_local(false);
    let have: BTreeMap<Client, ServerRef> = Client::ALL
        .into_iter()
        .filter_map(|c| server_in(&list, c, name, folder).map(|s| (c, s)))
        .collect();
    if have.is_empty() {
        return Err(format!(
            "neither Claude Code nor Codex has an MCP server named {name:?} that signs in in the browser here; add it first (pons_connector_add)"
        ));
    }
    if clients.is_empty() {
        return Ok(have.into_values().collect());
    }
    let wanted = clients_of(clients)?;
    let missing: Vec<&str> = wanted
        .iter()
        .filter(|c| !have.contains_key(c))
        .map(|c| c.label())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} {} no MCP server named {name:?} that signs in in the browser here",
            missing.join(" and "),
            if missing.len() == 1 { "has" } else { "have" }
        ));
    }
    Ok(wanted.iter().filter_map(|c| have.get(c).cloned()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // L143 review: missing caller identity cannot establish an owner action.
    #[test]
    fn missing_signin_actor_must_not_become_a_human_claim() {
        assert!(
            person(None, "signing in").is_err(),
            "the daemon must not infer owner authorization from a missing actor"
        );
        assert!(person(Some("  "), "signing in").is_err());
        assert!(person(Some("agent:claude@opus"), "signing in").is_err());
        assert_eq!(
            person(Some("human:aron"), "signing in").as_deref(),
            Ok("human:aron")
        );
        // ponsd refuses all three owner actions without a person, before
        // starting anything.
        for request in [
            Request::ConnectorSignIn {
                name: "docs".into(),
                client: "claude".into(),
                scope: None,
                project: None,
                request: None,
                by: None,
            },
            Request::ConnectorSignInCancel {
                name: "docs".into(),
                client: "claude".into(),
                scope: None,
                project: None,
                by: None,
            },
            Request::ConnectorSignOut {
                name: "docs".into(),
                client: "claude".into(),
                scope: None,
                project: None,
                by: Some("agent:main-chat".into()),
            },
        ] {
            let refused = serve(request, true).unwrap_err();
            assert!(refused.contains("owner"), "{refused}");
        }
    }

    #[test]
    fn connector_mutations_need_settings_and_owner_approval() {
        for (tool, request) in [
            (
                "pons_connector_add",
                Request::ConnectorAdd {
                    name: "docs".into(),
                    url: "https://docs.example/mcp".into(),
                    clients: vec![],
                },
            ),
            (
                "pons_connector_remove",
                Request::ConnectorRemove {
                    name: "docs".into(),
                    client: None,
                    scope: None,
                    project: None,
                },
            ),
        ] {
            assert_eq!(request.action(), pons_core::permissions::Action::Settings);
            assert!(crate::chat::approvals::asks_owner(
                tool,
                &serde_json::json!({})
            ));
        }
        assert!(!crate::chat::approvals::ASK_OWNER.contains(&"pons_connector_signin"));
        assert!(crate::chat::approvals::PONS_LANE_TOOLS.contains(&"pons_connector_signin"));
    }

    #[test]
    fn command_errors_never_copy_output() {
        let ran = Ran {
            ok: false,
            code: Some(1),
            stdout: "https://auth.example/authorize?code=example credentials: short-secret alphabeticonlysecret".into(),
        };
        assert_eq!(
            ran.why(Client::Codex, "sign out"),
            "Codex couldn't sign out (exit 1)"
        );
    }

    #[test]
    fn listed_only_servers_are_other() {
        let configured = vec![ConfiguredServer {
            name: "github".into(),
            client: Client::Claude,
            scope: "user".into(),
            project: None,
            transport: "http".into(),
            url: None,
            command: None,
            enabled: true,
        }];
        let cache = vec![
            CachedStatus {
                client: Client::Claude,
                name: "github".into(),
                project: None,
                status: ServerStatus::Connected,
                checked_at: 1,
            },
            CachedStatus {
                client: Client::Claude,
                name: "claude.ai Figma".into(),
                project: None,
                status: ServerStatus::NeedsSignIn,
                checked_at: 1,
            },
        ];
        let other = listed_only(&configured, &cache);
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].scope, "other");
        let c = connector(other[0].clone(), &cache);
        assert_eq!(c.status, ServerStatus::NeedsSignIn);
        assert!(c.can_sign_in);
        assert!(!c.can_remove);
        let g = connector(configured[0].clone(), &cache);
        assert_eq!(g.status, ServerStatus::Connected);
        assert!(g.can_remove);
    }

    #[test]
    fn listed_names_are_never_options() {
        assert!(check_listed_name("claude.ai Figma").is_ok());
        assert!(check_listed_name("--scope").is_err());
        assert!(check_listed_name("").is_err());
        assert!(check_listed_name("a\nb").is_err());
    }

    // L143 review: a request names the row the owner clicked by client,
    // scope and project; a name that matches more than one is refused.
    #[test]
    fn ambiguous_scopes_must_not_select_the_first_server() {
        let connectors = ["local", "project", "user"]
            .into_iter()
            .map(|scope| {
                connector(
                    ConfiguredServer {
                        name: "docs".into(),
                        client: Client::Claude,
                        scope: scope.into(),
                        project: (scope != "user").then(|| "/work/app".into()),
                        transport: "http".into(),
                        url: Some(format!("https://{scope}.example/mcp")),
                        command: None,
                        enabled: true,
                    },
                    &[],
                )
            })
            .collect();
        let list = ConnectorList {
            connectors,
            ..Default::default()
        };
        assert!(
            find_server(&list, Client::Claude, "docs", None, Some("/work/app")).is_err(),
            "an ambiguous selection must be refused, not silently resolved to a different scope"
        );
        assert!(find_server(&list, Client::Claude, "docs", None, None).is_err());
        for scope in ["local", "project", "user"] {
            let project = (scope != "user").then_some("/work/app");
            let found = find_server(&list, Client::Claude, "docs", Some(scope), project).unwrap();
            assert_eq!(found.server.scope, scope);
        }
        // `claude mcp login docs` in /work/app means the local one: the
        // project's and the user's can't be signed in to by name there.
        let pick = |scope| find_server(&list, Client::Claude, "docs", Some(scope), None).unwrap();
        assert!(check_name_reaches(&list, &pick("local")).is_ok());
        assert!(check_name_reaches(&list, &pick("project")).is_err());
        // The user's runs in the home folder, where /work/app's don't count.
        assert!(check_name_reaches(&list, &pick("user")).is_ok());
        // A card in /work/app names the local one, with its scope.
        assert_eq!(
            server_in(&list, Client::Claude, "docs", Path::new("/work/app")),
            Some(ServerRef {
                client: Client::Claude,
                scope: "local".into(),
                project: Some("/work/app".into()),
            })
        );
        assert_eq!(
            server_in(&list, Client::Claude, "docs", Path::new("/elsewhere")).map(|s| s.scope),
            Some("user".into())
        );
    }
}
