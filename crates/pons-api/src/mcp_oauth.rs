//! OAuth sign-in for MCP connections (L127, step 2), run by `ponsd`.
//!
//! The owner starts a sign-in ([`start`]): `ponsd` discovers the server's
//! authorization server, registers Pons as a public client, listens on a
//! loopback port and hands back the URL to open in the browser. The owner
//! signs in there; the authorization server sends the browser back to the
//! loopback port, where `ponsd` checks `state`, trades the code (with the
//! PKCE verifier) for tokens and keeps them in the keychain. The caller
//! polls [`progress`] (the CLI does; the app's page will).
//!
//! - **Discovery** follows the MCP authorization spec: the server's 401
//!   (`WWW-Authenticate: Bearer resource_metadata="…"`, and its `scope`),
//!   else `/.well-known/oauth-protected-resource` (path-inserted first),
//!   then the authorization server's metadata in the spec's order
//!   ([`server_metadata_urls`]: for an issuer with a path, OAuth's and then
//!   OpenID's path-inserted, then OpenID's path-appended; the root's only
//!   for an issuer without one). A server with no protected-resource
//!   metadata at all is taken to be its own authorization server, as the
//!   2025-03-26 spec had it. The metadata's `resource` must be the server's
//!   URL (or a parent of it) and the authorization server's `issuer`
//!   exactly the one asked for (RFC 8414), as must the `iss` the browser
//!   brings back (RFC 9207), checked before anything else in that answer.
//!   PKCE with `S256` is required.
//! - **Registration** is dynamic (RFC 7591), per sign-in, as a public
//!   client (`token_endpoint_auth_method: none`) with the redirect
//!   `http://127.0.0.1:<random port>/callback`. Every authorization and
//!   token request carries `resource` (RFC 8707).
//! - **Tokens** go in one keychain item with the client and the endpoints
//!   ([`store::OAuthTokens`]); the store keeps only the status. They're
//!   never in a file, a log, argv or a reply.
//! - **Refresh** ([`authorization`], [`refresh`]): a minute before the
//!   access token expires, and when a server answers 401. Refreshes are
//!   serialized, and a refresh another call already made is reused. If the
//!   authorization server refuses the refresh, the connection is marked
//!   expired: "sign in again". With nothing to refresh with, the token is
//!   used until it has expired or a server refuses it, and only then
//!   marked expired.
//! - **Binding**: a sign-in, a refresh and a removal's cleanup are bound to
//!   the connection's generation and URL ([`store::OAuthBinding`]) and
//!   checked under the store's lock when kept, with a sign-in's
//!   cancellation: a result for a connection removed, replaced or signed
//!   in again meanwhile is dropped.
//! - **Removal** revokes the tokens (RFC 7009) when the server offers a
//!   revocation endpoint, then deletes them ([`forget`]).
//!
//! What a server sends is never passed on: errors are fixed text, plus an
//! OAuth error code from a fixed list (RFC 6749 and 7591's, else
//! `unknown_error`; [`error_code`]) or an HTTP status. An
//! `error_description` or `error_uri` is never read.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pons_core::mcp_connections::{
    self as store, Auth, Authorization, Connection, OAuthBinding, OAuthSave, OAuthTokens,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How long one request to a server or an authorization server may take.
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a revocation may take (removal waits for it).
const REVOKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the owner has to finish signing in, in seconds.
pub const SIGN_IN_SECS: i64 = 600;
/// Refresh this many seconds before the access token expires.
const REFRESH_EARLY: i64 = 60;
/// The most read of one metadata, registration or token answer.
const MAX_ANSWER: u64 = 1024 * 1024;
/// Where the browser comes back to.
const CALLBACK_PATH: &str = "/callback";
/// The MCP version the discovery probe says it speaks.
const PROTOCOL_VERSION: &str = "2025-06-18";

// ---------- a sign-in's progress, for the CLI and the app ----------

/// Where a connection's sign-in stands, as `ponsd` knows it. What
/// [`start`] returns (with the URL to open) and [`progress`] polls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInProgress {
    pub name: String,
    /// `pending` (waiting for the browser), `connected`, `failed`, or
    /// `none` (no sign-in since `ponsd` started).
    pub sign_in: String,
    /// While pending: the address to open in the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// While pending: when it stops waiting (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// When failed: why (fixed text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Pending,
    Connected,
    Failed(String),
}

struct Pending {
    /// The generation of the connection it's for.
    generation: String,
    url: String,
    expires_at: i64,
    outcome: Arc<Mutex<Outcome>>,
    cancel: Arc<AtomicBool>,
}

/// The sign-ins `ponsd` has started, by connection: the latest for each.
fn sign_ins() -> &'static Mutex<HashMap<String, Pending>> {
    static SIGN_INS: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    SIGN_INS.get_or_init(Default::default)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where `name`'s sign-in stands.
pub fn progress(name: &str) -> SignInProgress {
    let sign_ins = lock(sign_ins());
    let Some(pending) = sign_ins.get(name) else {
        return SignInProgress {
            name: name.to_owned(),
            sign_in: "none".into(),
            url: None,
            expires_at: None,
            error: None,
        };
    };
    let outcome = lock(&pending.outcome).clone();
    let (sign_in, url, expires_at, error) = match outcome {
        Outcome::Pending => (
            "pending",
            Some(pending.url.clone()),
            Some(pending.expires_at),
            None,
        ),
        Outcome::Connected => ("connected", None, None, None),
        Outcome::Failed(why) => ("failed", None, None, Some(why)),
    };
    SignInProgress {
        name: name.to_owned(),
        sign_in: sign_in.into(),
        url,
        expires_at,
        error,
    }
}

/// Stop waiting for the browser of `name`'s sign-in, if one is waiting
/// and it's for `generation`'s connection. Its result, if it has one by
/// now, is dropped when it's saved ([`OAuthSave::SignIn`]).
fn cancel(name: &str, generation: &str) {
    let mut sign_ins = lock(sign_ins());
    if sign_ins
        .get(name)
        .is_some_and(|p| p.generation == generation)
        && let Some(old) = sign_ins.remove(name)
    {
        old.cancel.store(true, Ordering::SeqCst);
    }
}

// ---------- starting a sign-in ----------

/// Why a sign-in start is dropped when its connection was removed or
/// added again while it discovered and registered.
const CHANGED: &str = "the MCP connection changed while the sign-in started; start again";

/// The fixed text for a URL a server supplied that Pons won't use: never
/// the URL or [`store::check_url`]'s text, which quotes it (and it may
/// hold a credential).
fn unusable_url(name: &str, field: &str) -> String {
    format!("the MCP connection {name}'s server's metadata has an unusable {field} URL")
}

/// Start signing in to `name` (an OAuth connection): discover, register,
/// listen on a loopback port. The URL to open comes back; poll
/// [`progress`]. A sign-in already waiting for `name` is dropped. The
/// owner's: callers check.
pub fn start(name: &str) -> Result<SignInProgress, String> {
    let connection = store::get(name)?;
    if connection.auth != Auth::OAuth {
        return Err(format!(
            "the MCP connection {name} signs in with {}, not OAuth",
            connection.auth
        ));
    }
    let found = discover(&connection)?;
    // Port 0: the system picks a free one, a different one each time.
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("couldn't listen on 127.0.0.1 for the browser: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("couldn't listen on 127.0.0.1 for the browser: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let client = register(&found.metadata, &redirect_uri)?;
    let verifier = random_text()?;
    let state = random_text()?;
    let mut url = found.metadata.authorization_endpoint.clone();
    url.push(if url.contains('?') { '&' } else { '?' });
    let mut params = vec![
        ("response_type", "code".to_owned()),
        ("client_id", client.client_id.clone()),
        ("redirect_uri", redirect_uri.clone()),
        ("code_challenge", pkce_challenge(&verifier)),
        ("code_challenge_method", "S256".to_owned()),
        ("state", state.clone()),
        ("resource", found.resource.clone()),
    ];
    if let Some(scope) = &found.scope {
        params.push(("scope", scope.clone()));
    }
    url.push_str(&form_encode(&params));

    let draft = OAuthTokens {
        access_token: String::new(),
        refresh_token: None,
        expires_at: None,
        scope: found.scope.clone(),
        issuer: found.metadata.issuer.clone(),
        token_endpoint: found.metadata.token_endpoint.clone(),
        revocation_endpoint: found.metadata.revocation_endpoint.clone(),
        resource: found.resource.clone(),
        client_id: client.client_id,
        client_secret: client.client_secret,
        token_endpoint_auth_method: client.auth_method,
        generation: connection.generation.clone(),
        url: connection.url.clone(),
    };
    let flow = Flow {
        binding: connection.binding(),
        state,
        verifier,
        redirect_uri,
        iss_required: found
            .metadata
            .authorization_response_iss_parameter_supported,
        draft,
    };
    let expires_at = store::now() + SIGN_IN_SECS;
    let outcome = Arc::new(Mutex::new(Outcome::Pending));
    let stop = Arc::new(AtomicBool::new(false));
    // Replace the sign-in waiting for `name`, if any, in one step: its
    // result is dropped when it comes to be saved. Only if the connection
    // is still the one this began for: discovery and registration take a
    // while, and if it was removed (and maybe added again, with a sign-in
    // of its own started) meanwhile, this one is stale and mustn't replace
    // or cancel anything. Checked under the lock, so a removal's
    // [`cancel`] either comes after (and stops this one) or was seen here.
    {
        let mut sign_ins = lock(sign_ins());
        let current = store::get(name).ok().map(|c| c.generation);
        if current.as_deref() != Some(connection.generation.as_str()) {
            return Err(CHANGED.into());
        }
        let replaced = sign_ins.insert(
            name.to_owned(),
            Pending {
                generation: connection.generation.clone(),
                url: url.clone(),
                expires_at,
                outcome: outcome.clone(),
                cancel: stop.clone(),
            },
        );
        if let Some(old) = replaced {
            old.cancel.store(true, Ordering::SeqCst);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(SIGN_IN_SECS as u64);
    std::thread::Builder::new()
        .name(format!("mcp-sign-in-{name}"))
        .spawn(move || {
            let result = wait_for_browser(listener, &flow, deadline, &stop);
            let mut outcome = lock(&outcome);
            *outcome = match result {
                Ok(()) => Outcome::Connected,
                Err(why) => {
                    eprintln!(
                        "ponsd: signing in to the MCP connection {}: {why}",
                        flow.binding.name
                    );
                    Outcome::Failed(why)
                }
            };
        })
        .map_err(|e| format!("couldn't start waiting for the browser: {e}"))?;
    Ok(SignInProgress {
        name: name.to_owned(),
        sign_in: "pending".into(),
        url: Some(url),
        expires_at: Some(expires_at),
        error: None,
    })
}

/// One sign-in, waiting for the browser.
struct Flow {
    /// The connection it's for, as it was when it began.
    binding: OAuthBinding,
    state: String,
    verifier: String,
    redirect_uri: String,
    /// The authorization server says it sends `iss` back (RFC 9207).
    iss_required: bool,
    /// What the keychain will keep, without the tokens yet.
    draft: OAuthTokens,
}

/// Wait for the browser to come back with the code, and trade it for
/// tokens. Requests that aren't the callback, or carry another `state`,
/// are answered and passed over: only this sign-in's browser can end it.
fn wait_for_browser(
    listener: TcpListener,
    flow: &Flow,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("couldn't wait for the browser: {e}"))?;
    let (arrived, requests) = std::sync::mpsc::channel::<(TcpStream, String)>();
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err("a newer sign-in replaced this one".into());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "nobody finished signing in within {} minutes; start again",
                SIGN_IN_SECS / 60
            ));
        }
        // Each connection is read on its own thread: a browser may open
        // one and send nothing for a while, which mustn't hold up the rest.
        match listener.accept() {
            Ok((stream, _)) => {
                let arrived = arrived.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                    if let Some(target) = read_request_target(&mut stream) {
                        let _ = arrived.send((stream, target));
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => {}
        }
        let Ok((mut stream, target)) = requests.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        if path != CALLBACK_PATH {
            page(&mut stream, "404 Not Found", "Not found.");
            continue;
        }
        let params = parse_query(query);
        let code = match read_callback(&params, flow) {
            Callback::NotOurs => {
                page(
                    &mut stream,
                    "400 Bad Request",
                    "This isn't the sign-in Pons is waiting for. Go back to Pons and start the sign-in again.",
                );
                continue;
            }
            Callback::NoCode => {
                page(
                    &mut stream,
                    "400 Bad Request",
                    "The authorization server sent no code. Go back to Pons and start again.",
                );
                continue;
            }
            Callback::Failed(why) => {
                page(&mut stream, "200 OK", &format!("Sign-in failed: {why}."));
                return Err(why);
            }
            Callback::Code(code) => code,
        };
        let result = exchange(flow, &code, stop);
        match &result {
            Ok(()) => page(
                &mut stream,
                "200 OK",
                &format!(
                    "Signed in to {}. You can close this tab and go back to Pons.",
                    flow.binding.name
                ),
            ),
            Err(why) => page(&mut stream, "200 OK", &format!("Sign-in failed: {why}.")),
        }
        return result;
    }
}

/// What a request to the callback means for the sign-in.
#[derive(Debug, PartialEq, Eq)]
enum Callback {
    /// Not this sign-in's browser (no `state`, or another): turned away,
    /// and the sign-in keeps waiting.
    NotOurs,
    /// This sign-in's, but with no code: turned away, still waiting.
    NoCode,
    /// The sign-in failed: why (fixed text).
    Failed(String),
    /// The code to trade for tokens.
    Code(String),
}

/// Read the callback's parameters: `state` first, then `iss` (RFC 9207:
/// exactly the issuer asked, and present if the server said it sends it),
/// before anything else in the answer, an error as much as a code.
fn read_callback(params: &HashMap<String, String>, flow: &Flow) -> Callback {
    let param = |k: &str| params.get(k).map(String::as_str);
    if !param("state").is_some_and(|s| same(s, &flow.state)) {
        return Callback::NotOurs;
    }
    let issuer_ok = match param("iss") {
        Some(iss) => iss == flow.draft.issuer,
        None => !flow.iss_required,
    };
    if !issuer_ok {
        return Callback::Failed(
            "the answer came from another authorization server than the one Pons asked; nothing was kept".into(),
        );
    }
    if let Some(error) = param("error") {
        return Callback::Failed(format!(
            "the authorization server didn't sign you in ({})",
            error_code(error)
        ));
    }
    match param("code").filter(|c| !c.is_empty()) {
        Some(code) => Callback::Code(code.to_owned()),
        None => Callback::NoCode,
    }
}

/// The target (`/path?query`) of a `GET`, or None for anything else.
fn read_request_target(stream: &mut TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?.take(16 * 1024));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next()?, words.next()?.to_owned());
    // The headers, to the blank line, so the browser isn't cut off.
    for _ in 0..200 {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            break;
        }
    }
    (method == "GET").then_some(target)
}

/// Answer the browser with a short page.
fn page(stream: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Pons</title></head>\
         <body style=\"font-family: system-ui, sans-serif; margin: 3em\"><p>{}</p></body></html>",
        html_escape(message)
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Trade the code for tokens and keep them, unless the sign-in was
/// cancelled or the connection removed or replaced meanwhile (checked
/// when they're kept).
fn exchange(flow: &Flow, code: &str, cancelled: &AtomicBool) -> Result<(), String> {
    let form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("redirect_uri", flow.redirect_uri.clone()),
        ("code_verifier", flow.verifier.clone()),
        ("resource", flow.draft.resource.clone()),
    ];
    let tokens = token_request(&flow.draft, form).map_err(|e| match e {
        TokenError::Refused(code) => {
            format!("the authorization server refused to issue tokens ({code})")
        }
        TokenError::Failed(why) => why,
    })?;
    let tokens = with_tokens(&flow.draft, tokens, None);
    store::save_oauth(&flow.binding, &tokens, OAuthSave::SignIn { cancelled })?;
    Ok(())
}

// ---------- discovery ----------

/// What a sign-in needs to know about a server.
struct Discovered {
    /// The `resource` its tokens are for.
    resource: String,
    scope: Option<String>,
    metadata: ServerMetadata,
}

/// An authorization server's metadata (RFC 8414), the parts Pons uses.
#[derive(Debug, Deserialize)]
struct ServerMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    revocation_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

/// A protected resource's metadata (RFC 9728), the parts Pons uses.
#[derive(Debug, Deserialize)]
struct ResourceMetadata {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
}

fn discover(connection: &Connection) -> Result<Discovered, String> {
    let name = &connection.name;
    let url = connection.url.as_str();
    let (metadata_url, challenge_scope) = probe(connection)?;
    let mut candidates = Vec::new();
    if let Some(url) = metadata_url {
        store::check_url(&url).map_err(|_| unusable_url(name, "resource_metadata"))?;
        candidates.push(url);
    }
    candidates.extend(well_known(url, "oauth-protected-resource"));
    let mut resource_metadata = None;
    for candidate in &candidates {
        if let Some(found) = get_json(candidate, "its protected-resource metadata", name)? {
            let found: ResourceMetadata = serde_json::from_value(found).map_err(|_| {
                format!("the MCP connection {name}'s protected-resource metadata isn't usable")
            })?;
            resource_metadata = Some(found);
            break;
        }
    }
    let (resource, issuer, scope) = match resource_metadata {
        Some(found) => {
            let resource = match found.resource {
                Some(resource) if resource_matches(&resource, url) => resource,
                Some(_) => {
                    return Err(format!(
                        "the MCP connection {name}'s protected-resource metadata is for another server than {url}; Pons won't sign in with it"
                    ));
                }
                None => url.to_owned(),
            };
            let issuer = found
                .authorization_servers
                .into_iter()
                .next()
                .ok_or_else(|| {
                    format!("the MCP connection {name}'s server names no authorization server")
                })?;
            let scope = challenge_scope.or_else(|| {
                found
                    .scopes_supported
                    .filter(|s| !s.is_empty())
                    .map(|s| s.join(" "))
            });
            (resource, issuer, scope)
        }
        // No protected-resource metadata: the server is its own
        // authorization server (the 2025-03-26 spec).
        None => {
            let (origin, _) = split_url(url).ok_or_else(|| format!("invalid URL {url:?}"))?;
            (url.to_owned(), origin, challenge_scope)
        }
    };
    store::check_url(&issuer).map_err(|_| unusable_url(name, "authorization_servers"))?;
    let metadata = server_metadata(&issuer, name)?;
    Ok(Discovered {
        resource,
        scope,
        metadata,
    })
}

/// Ask the server without a token, as the spec has it: its 401 says where
/// its metadata is and what scope to ask for.
fn probe(connection: &Connection) -> Result<(Option<String>, Option<String>), String> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "pons", "version": env!("CARGO_PKG_VERSION") },
        },
    });
    let response = agent(HTTP_TIMEOUT)
        .post(&connection.url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .send(body.to_string())
        .map_err(|e| crate::mcp_connections::transport_failure(&connection.name, &e))?;
    let mut metadata = None;
    let mut scope = None;
    for value in response.headers().get_all("www-authenticate") {
        let Ok(value) = value.to_str() else { continue };
        let params = challenge_params(value);
        metadata = metadata.or_else(|| params.get("resource_metadata").cloned());
        scope = scope.or_else(|| params.get("scope").cloned().filter(|s| !s.is_empty()));
    }
    Ok((metadata, scope))
}

/// The parameters of a `WWW-Authenticate: Bearer …` challenge (keys
/// lowercased). Other schemes' parameters are passed over.
fn challenge_params(header: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = header.trim();
    let mut bearer = false;
    while !rest.is_empty() {
        // A token: a scheme, or a parameter's name.
        let end = rest
            .find(|c: char| c == '=' || c == ',' || c.is_whitespace())
            .unwrap_or(rest.len());
        let word = &rest[..end];
        rest = rest[end..].trim_start();
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let (value, left) = if let Some(quoted) = after.strip_prefix('"') {
                let mut value = String::new();
                let mut chars = quoted.char_indices();
                let mut close = quoted.len();
                while let Some((i, c)) = chars.next() {
                    match c {
                        '\\' => {
                            if let Some((_, next)) = chars.next() {
                                value.push(next);
                            }
                        }
                        '"' => {
                            close = i + 1;
                            break;
                        }
                        c => value.push(c),
                    }
                }
                (value, &quoted[close.min(quoted.len())..])
            } else {
                let end = after.find(',').unwrap_or(after.len());
                (after[..end].trim().to_owned(), &after[end..])
            };
            if bearer {
                out.entry(word.to_ascii_lowercase()).or_insert(value);
            }
            rest = left.trim_start();
        } else if !word.is_empty() {
            bearer = word.eq_ignore_ascii_case("bearer");
        }
        rest = rest.trim_start_matches(',').trim_start();
        if word.is_empty() && !rest.is_empty() && !rest.starts_with('=') {
            // Nothing consumed: skip a character so this ends.
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }
    out
}

/// The well-known URLs of `url`'s `suffix` metadata, path-inserted first.
fn well_known(url: &str, suffix: &str) -> Vec<String> {
    let Some((origin, path)) = split_url(url) else {
        return Vec::new();
    };
    let path = path.trim_end_matches('/');
    let mut out = Vec::new();
    if !path.is_empty() {
        out.push(format!("{origin}/.well-known/{suffix}{path}"));
    }
    out.push(format!("{origin}/.well-known/{suffix}"));
    out
}

/// Where an authorization server's metadata may be, in the order the MCP
/// authorization spec gives. For an issuer with a path: OAuth's
/// (RFC 8414) path-inserted, OpenID's path-inserted, then OpenID's
/// path-appended. For one without: OAuth's, then OpenID's, at the root.
/// The root's is never tried for an issuer with a path: it would be
/// another issuer's.
fn server_metadata_urls(issuer: &str) -> Vec<String> {
    let Some((origin, path)) = split_url(issuer) else {
        return Vec::new();
    };
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ];
    }
    vec![
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{origin}/.well-known/openid-configuration{path}"),
        format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        ),
    ]
}

/// Whether metadata's `issuer` is the one asked for: exactly, as RFC 8414
/// (and RFC 9207 for `iss`) has it. No case folding, no trailing `/`.
fn same_issuer(found: &str, asked: &str) -> bool {
    found == asked
}

/// The authorization server's metadata, checked.
fn server_metadata(issuer: &str, name: &str) -> Result<ServerMetadata, String> {
    for candidate in server_metadata_urls(issuer) {
        let Some(found) = get_json(&candidate, "its authorization server's metadata", name)? else {
            continue;
        };
        let metadata: ServerMetadata = serde_json::from_value(found).map_err(|_| {
            format!("the MCP connection {name}'s authorization server metadata isn't usable")
        })?;
        if !same_issuer(&metadata.issuer, issuer) {
            return Err(format!(
                "the MCP connection {name}'s authorization server metadata names another issuer; Pons won't sign in with it"
            ));
        }
        for (field, endpoint) in [
            (
                "authorization_endpoint",
                Some(&metadata.authorization_endpoint),
            ),
            ("token_endpoint", Some(&metadata.token_endpoint)),
            (
                "registration_endpoint",
                metadata.registration_endpoint.as_ref(),
            ),
            ("revocation_endpoint", metadata.revocation_endpoint.as_ref()),
        ] {
            if let Some(endpoint) = endpoint {
                store::check_url(endpoint).map_err(|_| unusable_url(name, field))?;
            }
        }
        let s256 = metadata
            .code_challenge_methods_supported
            .as_ref()
            .is_some_and(|m| m.iter().any(|m| m == "S256"));
        if !s256 {
            return Err(format!(
                "the MCP connection {name}'s authorization server doesn't offer PKCE with S256, which sign-in needs"
            ));
        }
        if metadata.registration_endpoint.is_none() {
            return Err(format!(
                "the MCP connection {name}'s authorization server doesn't offer dynamic client registration, so Pons can't sign in to it. If it takes a static token, keep that as a Pons secret and add the connection with --auth secret:<NAME>"
            ));
        }
        return Ok(metadata);
    }
    Err(format!(
        "the MCP connection {name}'s authorization server has no metadata Pons can find (/.well-known/oauth-authorization-server)"
    ))
}

/// A JSON document, or None when there's none there (any answer but a 200
/// with JSON).
fn get_json(url: &str, what: &str, name: &str) -> Result<Option<Value>, String> {
    let response = agent(HTTP_TIMEOUT)
        .get(url)
        .header("Accept", "application/json")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .call()
        .map_err(|e| {
            format!(
                "couldn't read the MCP connection {name}'s {what}: {}",
                crate::mcp_connections::transport_why(&e)
            )
        })?;
    if response.status().as_u16() != 200 {
        return Ok(None);
    }
    // Not JSON (a catch-all page, say): not there either.
    Ok(read_json(response).ok())
}

// ---------- registration ----------

struct Client {
    client_id: String,
    client_secret: Option<String>,
    auth_method: String,
}

/// Register Pons as a public client for this sign-in's redirect (RFC 7591).
fn register(metadata: &ServerMetadata, redirect_uri: &str) -> Result<Client, String> {
    let endpoint = metadata
        .registration_endpoint
        .as_deref()
        .ok_or("no registration endpoint")?;
    let body = json!({
        "client_name": "Pons",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let response = agent(HTTP_TIMEOUT)
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body.to_string())
        .map_err(|e| {
            format!(
                "couldn't register Pons with the authorization server: {}",
                crate::mcp_connections::transport_why(&e)
            )
        })?;
    let status = response.status().as_u16();
    let answer = read_json(response).ok();
    if !(200..300).contains(&status) {
        let code = answer
            .as_ref()
            .and_then(|a| a["error"].as_str())
            .map(|c| error_code(c).to_owned())
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!(
            "the authorization server refused to register Pons ({code})"
        ));
    }
    let answer = answer.ok_or("the authorization server's registration answer isn't JSON")?;
    let client_id = answer["client_id"]
        .as_str()
        .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
        .ok_or("the authorization server's registration answer has no client_id")?
        .to_owned();
    let client_secret = answer["client_secret"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let auth_method = match (
        answer["token_endpoint_auth_method"].as_str(),
        &client_secret,
    ) {
        (Some(m @ ("client_secret_post" | "client_secret_basic")), Some(_)) => m.to_owned(),
        _ => "none".to_owned(),
    };
    Ok(Client {
        client_id,
        client_secret,
        auth_method,
    })
}

// ---------- the token endpoint ----------

enum TokenError {
    /// The authorization server said no (an OAuth error, a 4xx): its code.
    Refused(String),
    /// It couldn't be asked, or answered something else. Fixed text.
    Failed(String),
}

/// What a token endpoint gave.
struct Issued {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
    scope: Option<String>,
}

/// POST `form` to the token endpoint, with the client's credentials.
fn token_request(
    client: &OAuthTokens,
    mut form: Vec<(&str, String)>,
) -> Result<Issued, TokenError> {
    let mut request = agent(HTTP_TIMEOUT)
        .post(&client.token_endpoint)
        .header("Accept", "application/json");
    match (
        client.token_endpoint_auth_method.as_str(),
        &client.client_secret,
    ) {
        ("client_secret_basic", Some(secret)) => {
            let pair = format!("{}:{}", form_value(&client.client_id), form_value(secret));
            request = request.header(
                "Authorization",
                format!("Basic {}", b64(pair.as_bytes(), STANDARD, true)),
            );
        }
        ("client_secret_post", Some(secret)) => {
            form.push(("client_id", client.client_id.clone()));
            form.push(("client_secret", secret.clone()));
        }
        _ => form.push(("client_id", client.client_id.clone())),
    }
    let response = request
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(form_encode(&form))
        .map_err(|e| {
            TokenError::Failed(format!(
                "couldn't reach the authorization server: {}",
                crate::mcp_connections::transport_why(&e)
            ))
        })?;
    let status = response.status().as_u16();
    let answer = read_json(response).ok();
    if !(200..300).contains(&status) {
        let code = answer
            .as_ref()
            .and_then(|a| a["error"].as_str())
            .map(|c| error_code(c).to_owned());
        return Err(match (status, code) {
            (400..=499, Some(code)) => TokenError::Refused(code),
            (400..=499, None) => TokenError::Refused(format!("HTTP {status}")),
            _ => TokenError::Failed(format!("the authorization server answered HTTP {status}")),
        });
    }
    let answer = answer.ok_or_else(|| {
        TokenError::Failed("the authorization server's token answer isn't JSON".into())
    })?;
    let bad =
        |why: &str| TokenError::Failed(format!("the authorization server's token answer {why}"));
    let access_token = answer["access_token"]
        .as_str()
        .filter(|t| !t.trim().is_empty() && !t.chars().any(char::is_control))
        .ok_or_else(|| bad("has no usable access_token"))?
        .to_owned();
    if let Some(kind) = answer["token_type"].as_str()
        && !kind.eq_ignore_ascii_case("bearer")
    {
        return Err(bad("isn't a bearer token"));
    }
    let expires_in = match &answer["expires_in"] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    let expires_at = expires_in
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(|s| store::now().saturating_add(s.min(10.0 * 365.0 * 86400.0) as i64));
    let refresh_token = answer["refresh_token"]
        .as_str()
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .map(str::to_owned);
    let scope = answer["scope"].as_str().map(str::to_owned);
    Ok(Issued {
        access_token,
        refresh_token,
        expires_at,
        scope,
    })
}

/// `base` with what was just issued; a refresh token not reissued is kept.
fn with_tokens(base: &OAuthTokens, issued: Issued, old_refresh: Option<&str>) -> OAuthTokens {
    OAuthTokens {
        access_token: issued.access_token,
        refresh_token: issued
            .refresh_token
            .or_else(|| old_refresh.map(str::to_owned)),
        expires_at: issued.expires_at,
        scope: issued.scope.or_else(|| base.scope.clone()),
        ..base.clone()
    }
}

// ---------- using and refreshing the tokens ----------

/// Refreshes, one at a time: two at once would spend the same refresh
/// token, and a server that rotates them would refuse the second.
fn refresh_lock() -> &'static Mutex<()> {
    static REFRESH: Mutex<()> = Mutex::new(());
    &REFRESH
}

/// The `Authorization` header for `connection`, for `ponsd` to send to its
/// server: an OAuth connection's access token, refreshed first when it
/// expires within a minute; a `secret:` connection's secret.
pub fn authorization(connection: &Connection) -> Result<Option<Authorization>, String> {
    if connection.auth != Auth::OAuth {
        return store::authorization(connection);
    }
    let Some(state) = &connection.oauth else {
        return Ok(None);
    };
    if state.expired {
        return Err(store::expired_error(&connection.name));
    }
    if state
        .expires_at
        .is_some_and(|t| t - REFRESH_EARLY <= store::now())
    {
        return refresh(&connection.binding(), None).map(Some);
    }
    store::authorization(connection)
}

/// What to do with the stored tokens.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// Use the access token as it is.
    Use,
    /// Refresh it with this refresh token.
    Refresh(String),
    /// It's unusable and can't be refreshed: sign in again.
    Expired,
}

/// Whether to refresh: when the access token expires within a minute, or a
/// server just refused it (`rejected`, if it's still the stored one).
/// With no refresh token, it's used until it has actually expired or a
/// server refuses it: only then is the sign-in expired.
fn plan(tokens: &OAuthTokens, rejected: Option<&str>, now: i64) -> Plan {
    let refused = rejected.is_some_and(|r| r == tokens.access_token);
    let due = tokens.expires_at.is_some_and(|t| t - REFRESH_EARLY <= now);
    if !due && !refused {
        return Plan::Use;
    }
    match &tokens.refresh_token {
        Some(refresh) => Plan::Refresh(refresh.clone()),
        None if refused || tokens.expires_at.is_some_and(|t| t <= now) => Plan::Expired,
        None => Plan::Use,
    }
}

/// Refresh the access token of the connection `binding` names (if it's
/// still that connection: not removed or replaced), and the new header.
/// `rejected`: the token a server just answered 401 to; when another call
/// has already replaced it, or it isn't due, the current one is used as
/// it is (see [`plan`]).
///
/// When the authorization server refuses (or the token is unusable and
/// there's no refresh token), the connection is marked expired: the owner
/// signs in again. When it can't be reached, nothing changes and the call
/// fails. A refresh overtaken by a new sign-in isn't kept.
pub fn refresh(binding: &OAuthBinding, rejected: Option<&str>) -> Result<Authorization, String> {
    let name = &binding.name;
    let _one_at_a_time = lock(refresh_lock());
    let connection = store::get(name)?;
    if connection.binding() != *binding {
        return Err(format!(
            "the MCP connection {name} was removed or changed; try again"
        ));
    }
    let state = connection
        .oauth
        .as_ref()
        .ok_or_else(|| format!("nobody has signed in to the MCP connection {name}"))?;
    if state.expired {
        return Err(store::expired_error(name));
    }
    let Some(tokens) = store::oauth_tokens(&connection)? else {
        // Signed in, but the keychain has nothing: sign in again.
        let _ = store::mark_oauth_expired(binding, None);
        return Err(store::expired_error(name));
    };
    let bearer = |token: &str| {
        Authorization::bearer(token, || {
            format!("the access token of MCP connection {name}")
        })
    };
    let expire = || -> Result<Authorization, String> {
        if store::mark_oauth_expired(binding, Some(&tokens.access_token))? {
            Err(store::expired_error(name))
        } else {
            Err(format!(
                "the MCP connection {name}'s sign-in changed while it was being refreshed; try again"
            ))
        }
    };
    let refresh_token = match plan(&tokens, rejected, store::now()) {
        Plan::Use => return bearer(&tokens.access_token),
        Plan::Expired => return expire(),
        Plan::Refresh(refresh_token) => refresh_token,
    };
    let form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh_token.clone()),
        ("resource", tokens.resource.clone()),
    ];
    match token_request(&tokens, form) {
        Ok(issued) => {
            let fresh = with_tokens(&tokens, issued, Some(&refresh_token));
            store::save_oauth(
                binding,
                &fresh,
                OAuthSave::Refresh {
                    from: &tokens.access_token,
                },
            )?;
            bearer(&fresh.access_token)
        }
        Err(TokenError::Refused(code)) => {
            // `code` is from the fixed list, or an HTTP status.
            eprintln!(
                "ponsd: the authorization server refused to refresh the MCP connection {name}'s sign-in ({code})"
            );
            expire()
        }
        Err(TokenError::Failed(why)) => Err(format!(
            "couldn't refresh the MCP connection {name}'s sign-in: {why}"
        )),
    }
}

// ---------- removal ----------

/// What [`forget`] did with a removed connection's tokens.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Forgotten {
    /// `revoked` (the server was told, then they were deleted), `deleted`
    /// (deleted only) or `none` (there were none).
    pub tokens: String,
    /// Why they weren't revoked, when they weren't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// After a connection is removed: stop its sign-in if one is waiting,
/// take its tokens out of the keychain, then revoke them where the server
/// offers that (RFC 7009). Bound to the removed connection's `generation`:
/// refused while a connection of that generation exists, and a new
/// connection of the same name (its sign-in, its tokens) is left alone.
pub fn forget(name: &str, generation: &str) -> Result<Forgotten, String> {
    store::check_name(name)?;
    cancel(name, generation);
    let _one_at_a_time = lock(refresh_lock());
    // Taken (deleted) under the store's lock, then revoked.
    let tokens = store::take_oauth_tokens(name, generation)?;
    let (outcome, note) = match &tokens {
        None => ("none", None),
        Some(tokens) => match revoke(tokens) {
            Ok(()) => ("revoked", None),
            Err(why) => ("deleted", Some(why)),
        },
    };
    Ok(Forgotten {
        tokens: outcome.to_owned(),
        note,
    })
}

/// Revoke the refresh token, then the access token.
fn revoke(tokens: &OAuthTokens) -> Result<(), String> {
    let endpoint = tokens.revocation_endpoint.as_deref().ok_or(
        "the authorization server offers no revocation endpoint; they were deleted, and stop working when they expire",
    )?;
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(refresh) = &tokens.refresh_token {
        pairs.push((refresh, "refresh_token"));
    }
    pairs.push((&tokens.access_token, "access_token"));
    for (token, hint) in pairs {
        let mut form = vec![
            ("token", token.to_owned()),
            ("token_type_hint", hint.to_owned()),
        ];
        let mut request = agent(REVOKE_TIMEOUT).post(endpoint);
        match (
            tokens.token_endpoint_auth_method.as_str(),
            &tokens.client_secret,
        ) {
            ("client_secret_basic", Some(secret)) => {
                let pair = format!("{}:{}", form_value(&tokens.client_id), form_value(secret));
                request = request.header(
                    "Authorization",
                    format!("Basic {}", b64(pair.as_bytes(), STANDARD, true)),
                );
            }
            ("client_secret_post", Some(secret)) => {
                form.push(("client_id", tokens.client_id.clone()));
                form.push(("client_secret", secret.clone()));
            }
            _ => form.push(("client_id", tokens.client_id.clone())),
        }
        let response = request
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send(form_encode(&form))
            .map_err(|e| {
                format!(
                    "couldn't reach the authorization server to revoke them ({}); they were deleted",
                    crate::mcp_connections::transport_why(&e)
                )
            })?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!(
                "the authorization server answered HTTP {status} to revoking them; they were deleted"
            ));
        }
    }
    Ok(())
}

// ---------- small parts ----------

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        // Codes and tokens go to the endpoint named, nowhere else.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .into()
}

fn read_json(response: ureq::http::Response<ureq::Body>) -> Result<Value, ()> {
    let reader = response
        .into_body()
        .into_with_config()
        .limit(MAX_ANSWER)
        .reader();
    serde_json::from_reader(reader).map_err(|_| ())
}

/// The OAuth error codes Pons shows as they are.
const ERROR_CODES: &[&str] = &[
    // RFC 6749 4.1.2.1 (the authorization endpoint) and 5.2 (the token endpoint).
    "invalid_request",
    "unauthorized_client",
    "access_denied",
    "unsupported_response_type",
    "invalid_scope",
    "server_error",
    "temporarily_unavailable",
    "invalid_client",
    "invalid_grant",
    "unsupported_grant_type",
    // RFC 7591 3.2.2 (registration).
    "invalid_redirect_uri",
    "invalid_client_metadata",
    "invalid_software_statement",
    "unapproved_software_statement",
    // RFC 8707 (`resource`, which Pons always sends).
    "invalid_target",
];

/// An OAuth error code as it may be shown or logged: one from the fixed
/// list, else `unknown_error`. A server's own text (another code, an
/// `error_description`) is never shown or logged: it could hold anything.
fn error_code(code: &str) -> &'static str {
    ERROR_CODES
        .iter()
        .find(|known| **known == code)
        .copied()
        .unwrap_or("unknown_error")
}

/// `(scheme://authority, path)`, lowercased scheme and host, no query.
fn split_url(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        return None;
    }
    let after = &rest[end..];
    let path = after.split(['?', '#']).next().unwrap_or("");
    Some((
        format!(
            "{}://{}",
            scheme.to_ascii_lowercase(),
            authority.to_ascii_lowercase()
        ),
        path.to_owned(),
    ))
}

/// Whether protected-resource metadata's `resource` is for `server`: the
/// same origin, and the server's path is the resource's or under it.
fn resource_matches(resource: &str, server: &str) -> bool {
    let (Some((ro, rp)), Some((so, sp))) = (split_url(resource), split_url(server)) else {
        return false;
    };
    let rp = rp.trim_end_matches('/');
    let sp = sp.trim_end_matches('/');
    ro == so && (sp == rp || sp.starts_with(&format!("{rp}/")))
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.entry(crate::mcp_connections::percent_decode(k))
            .or_insert_with(|| crate::mcp_connections::percent_decode(v));
    }
    out
}

/// `k=v&…`, each part percent-encoded.
fn form_encode(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_value(k), form_value(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-encoded: all but RFC 3986's unreserved characters.
fn form_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        if pad {
            out.push_str(&"=".repeat(3 - chunk.len()));
        }
    }
    out
}

/// 32 random bytes, base64url: a PKCE verifier (43 characters) or a state.
fn random_text() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    pons_platform::random(&mut bytes).map_err(|e| format!("no randomness: {e}"))?;
    Ok(b64(&bytes, URL_SAFE, false))
}

/// PKCE's S256 challenge for `verifier` (RFC 7636).
fn pkce_challenge(verifier: &str) -> String {
    use sha2::Digest as _;
    b64(&sha2::Sha256::digest(verifier.as_bytes()), URL_SAFE, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pkce_challenge_is_rfc_7636s() {
        // RFC 7636, appendix B.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let verifier = random_text().unwrap();
        assert_eq!(verifier.len(), 43);
        assert_ne!(verifier, random_text().unwrap());
    }

    #[test]
    fn challenges_are_read_from_bearer_only() {
        let p = challenge_params(
            r#"Bearer error="invalid_token", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp", scope="read write""#,
        );
        assert_eq!(
            p["resource_metadata"],
            "https://mcp.example.com/.well-known/oauth-protected-resource/mcp"
        );
        assert_eq!(p["scope"], "read write");
        assert_eq!(p["error"], "invalid_token");
        let p = challenge_params(
            r#"Basic realm="x", resource_metadata="https://evil.example.com/", Bearer realm=mcp,scope=a"#,
        );
        assert!(!p.contains_key("resource_metadata"), "{p:?}");
        assert_eq!(p["scope"], "a");
        assert_eq!(p["realm"], "mcp");
        let p = challenge_params(r#"bearer RESOURCE_METADATA="a\"b""#);
        assert_eq!(p["resource_metadata"], "a\"b");
        assert!(challenge_params("Bearer").is_empty());
        assert!(challenge_params("").is_empty());
        assert!(challenge_params("== ,, =\"").is_empty());
    }

    #[test]
    fn well_known_urls_insert_the_path_first() {
        assert_eq!(
            well_known(
                "https://mcp.example.com/v1/mcp/",
                "oauth-protected-resource"
            ),
            [
                "https://mcp.example.com/.well-known/oauth-protected-resource/v1/mcp",
                "https://mcp.example.com/.well-known/oauth-protected-resource",
            ]
        );
        assert_eq!(
            well_known("https://auth.example.com", "oauth-authorization-server"),
            ["https://auth.example.com/.well-known/oauth-authorization-server"]
        );
    }

    #[test]
    fn a_resource_must_be_the_server_or_above_it() {
        let server = "https://mcp.example.com/v1/mcp";
        assert!(resource_matches("https://mcp.example.com/v1/mcp", server));
        assert!(resource_matches("https://MCP.example.com/v1/mcp/", server));
        assert!(resource_matches("https://mcp.example.com", server));
        assert!(resource_matches("https://mcp.example.com/v1", server));
        assert!(!resource_matches("https://mcp.example.com/v1/m", server));
        assert!(!resource_matches("https://mcp.example.com/other", server));
        assert!(!resource_matches("https://evil.example.com/v1/mcp", server));
        assert!(!resource_matches("http://mcp.example.com/v1/mcp", server));
    }

    #[test]
    fn forms_are_encoded_and_queries_read() {
        assert_eq!(
            form_encode(&[
                ("a b", "c&d=e/f~".into()),
                ("u", "http://127.0.0.1:1/cb".into())
            ]),
            "a%20b=c%26d%3De%2Ff~&u=http%3A%2F%2F127.0.0.1%3A1%2Fcb"
        );
        let q = parse_query("code=a%2Bb&state=x+y&state=second&empty");
        assert_eq!(q["code"], "a+b");
        assert_eq!(q["state"], "x y", "the first one counts");
        assert_eq!(q["empty"], "");
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
        assert_eq!(b64(b"user:pass", STANDARD, true), "dXNlcjpwYXNz");
    }

    fn draft(refresh: Option<&str>, expires_at: Option<i64>) -> OAuthTokens {
        OAuthTokens {
            access_token: "at_SYNTHETIC".into(),
            refresh_token: refresh.map(str::to_owned),
            expires_at,
            scope: None,
            issuer: "https://auth.example.com/tenant".into(),
            token_endpoint: "https://auth.example.com/tenant/token".into(),
            revocation_endpoint: None,
            resource: "https://mcp.example.com/mcp".into(),
            client_id: "client-1".into(),
            client_secret: None,
            token_endpoint_auth_method: "none".into(),
            generation: "g1".into(),
            url: "https://mcp.example.com/mcp".into(),
        }
    }

    fn flow(iss_required: bool) -> Flow {
        Flow {
            binding: OAuthBinding {
                name: "docs".into(),
                generation: "g1".into(),
                url: "https://mcp.example.com/mcp".into(),
            },
            state: "the-state".into(),
            verifier: "v".into(),
            redirect_uri: "http://127.0.0.1:1/callback".into(),
            iss_required,
            draft: draft(None, None),
        }
    }

    fn callback(flow: &Flow, query: &str) -> Callback {
        read_callback(&parse_query(query), flow)
    }

    /// Review P2: only known OAuth error codes are shown or logged.
    #[test]
    fn error_codes_come_from_a_fixed_list() {
        for known in [
            "invalid_request",
            "access_denied",
            "invalid_grant",
            "invalid_client",
            "unsupported_grant_type",
            "invalid_redirect_uri",
            "invalid_client_metadata",
            "unapproved_software_statement",
        ] {
            assert_eq!(error_code(known), known);
        }
        for unknown in [
            "bad <b>token</b> tok_SYNTHETIC",
            "tok_SYNTHETIC_0123456789",
            "invalid_grant ",
            "INVALID_GRANT",
            "invalid_grant\u{202E}",
            "",
            &"x".repeat(100),
        ] {
            assert_eq!(error_code(unknown), "unknown_error", "{unknown:?}");
        }
        // Through the callback too: the description never shows.
        let f = flow(false);
        let Callback::Failed(why) = callback(
            &f,
            "state=the-state&error=tok_SYNTHETIC&error_description=see%20tok_SYNTHETIC",
        ) else {
            panic!("an error ends the sign-in")
        };
        assert!(
            why.contains("(unknown_error)") && !why.contains("tok_"),
            "{why}"
        );
    }

    /// Review P3: issuers compare exactly, and `iss` is checked before an
    /// error or a code is looked at.
    #[test]
    fn issuers_compare_exactly_and_iss_comes_first() {
        let issuer = "https://auth.example.com/tenant";
        assert!(same_issuer(issuer, issuer));
        for other in [
            "https://auth.example.com/tenant/",
            "https://AUTH.example.com/tenant",
            "HTTPS://auth.example.com/tenant",
            "https://auth.example.com/Tenant",
            "https://auth.example.com:443/tenant",
            "https://auth.example.com",
        ] {
            assert!(!same_issuer(other, issuer), "{other}");
        }

        let required = flow(true);
        let optional = flow(false);
        let another = |c: Callback| matches!(c, Callback::Failed(why) if why.contains("another authorization server"));
        // Not this sign-in's: turned away, whatever else it says.
        assert_eq!(callback(&required, "state=x&code=c"), Callback::NotOurs);
        assert_eq!(callback(&required, "code=c"), Callback::NotOurs);
        // An error from another issuer is that, not the server's error.
        for query in [
            "state=the-state&error=access_denied&iss=https%3A%2F%2Fevil.example.com",
            "state=the-state&error=access_denied&iss=https%3A%2F%2Fauth.example.com%2Ftenant%2F",
            "state=the-state&error=access_denied",
        ] {
            assert!(another(callback(&required, query)), "{query}");
        }
        // A code with an iss that's only nearly the issuer.
        for iss in [
            "https%3A%2F%2Fauth.example.com%2Ftenant%2F",
            "https%3A%2F%2FAUTH.example.com%2Ftenant",
        ] {
            let query = format!("state=the-state&code=c&iss={iss}");
            assert!(another(callback(&required, &query)), "{query}");
            assert!(
                another(callback(&optional, &query)),
                "present: checked anyway"
            );
        }
        assert!(another(callback(&required, "state=the-state&code=c")));
        let exact = "iss=https%3A%2F%2Fauth.example.com%2Ftenant";
        assert_eq!(
            callback(&required, &format!("state=the-state&code=c&{exact}")),
            Callback::Code("c".into())
        );
        assert_eq!(
            callback(&optional, "state=the-state&code=c"),
            Callback::Code("c".into())
        );
        assert_eq!(
            callback(&required, &format!("state=the-state&{exact}")),
            Callback::NoCode
        );
        assert!(matches!(
            callback(&required, &format!("state=the-state&error=access_denied&{exact}")),
            Callback::Failed(why) if why.contains("didn't sign you in (access_denied)")
        ));
    }

    /// Review P4: the MCP spec's order, and the root's metadata only for an
    /// issuer without a path.
    #[test]
    fn authorization_server_metadata_is_looked_for_in_the_specs_order() {
        assert_eq!(
            server_metadata_urls("https://auth.example.com/tenant1"),
            [
                "https://auth.example.com/.well-known/oauth-authorization-server/tenant1",
                "https://auth.example.com/.well-known/openid-configuration/tenant1",
                "https://auth.example.com/tenant1/.well-known/openid-configuration",
            ]
        );
        assert_eq!(
            server_metadata_urls("https://auth.example.com/a/b/"),
            [
                "https://auth.example.com/.well-known/oauth-authorization-server/a/b",
                "https://auth.example.com/.well-known/openid-configuration/a/b",
                "https://auth.example.com/a/b/.well-known/openid-configuration",
            ]
        );
        for root in ["https://auth.example.com", "https://auth.example.com/"] {
            assert_eq!(
                server_metadata_urls(root),
                [
                    "https://auth.example.com/.well-known/oauth-authorization-server",
                    "https://auth.example.com/.well-known/openid-configuration",
                ]
            );
        }
    }

    /// Review P5: with nothing to refresh with, a token due for refreshing
    /// is still used until it has expired or a server refuses it.
    #[test]
    fn without_a_refresh_token_a_token_is_used_until_it_expires() {
        let now = 1_000_000;
        let soon = draft(None, Some(now + 30));
        assert_eq!(plan(&soon, None, now), Plan::Use, "due, but not expired");
        assert_eq!(
            plan(&soon, Some("at_other"), now),
            Plan::Use,
            "another token was refused"
        );
        assert_eq!(
            plan(&soon, Some("at_SYNTHETIC"), now),
            Plan::Expired,
            "refused"
        );
        assert_eq!(plan(&draft(None, Some(now)), None, now), Plan::Expired);
        assert_eq!(plan(&draft(None, Some(now - 5)), None, now), Plan::Expired);
        assert_eq!(plan(&draft(None, None), None, now), Plan::Use);
        // With a refresh token: refreshed when due or refused, else used.
        let refreshable = draft(Some("rt"), Some(now + 30));
        assert_eq!(plan(&refreshable, None, now), Plan::Refresh("rt".into()));
        let later = draft(Some("rt"), Some(now + 3600));
        assert_eq!(plan(&later, None, now), Plan::Use);
        assert_eq!(
            plan(&later, Some("at_SYNTHETIC"), now),
            Plan::Refresh("rt".into())
        );
    }

    #[test]
    fn progress_is_none_before_any_sign_in() {
        let p = progress("never-started");
        assert_eq!(p.sign_in, "none");
        assert!(p.url.is_none() && p.error.is_none());
    }
}
